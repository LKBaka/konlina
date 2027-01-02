//! Konlina 代码生成后端：MIR → Cranelift IR → 目标文件字节。
//!
//! - 每个 Konlina 函数导出为 `konlina_fn_<name>`，`main` 导出为 `konlina_main`（直接链接时作为入口）；
//! - 运行时函数以 `konlina_rt_*` 导入符号形式引用，最终由 `konlina-runtime` staticlib 解析；
//! - 字符串字面量放进只读数据段，打印时传指针 + 长度。

use std::collections::HashMap;
use std::fmt;

use cranelift_codegen::ir::condcodes::{FloatCC, IntCC};
use cranelift_codegen::ir::immediates::Offset32;
use cranelift_codegen::ir::{
    types, AbiParam, InstBuilder, MemFlags, Signature, TrapCode, Type, Value,
};
use cranelift_codegen::isa::CallConv;
use cranelift_codegen::settings::{self, Configurable};
use cranelift_frontend::{FunctionBuilder, FunctionBuilderContext, Variable};
use cranelift_module::{DataDescription, DataId, FuncId, Linkage, Module};
use cranelift_object::{ObjectBuilder, ObjectModule};
use konlina_mir::{
    LocalId, MirBinOp, MirConst, MirModule, MirOperand, MirRvalue, MirStmt, MirTerminator, MirTy,
    MirUnOp,
};

#[derive(Debug, Clone, PartialEq)]
pub struct CodegenError {
    pub message: String,
}

impl CodegenError {
    fn new(message: impl Into<String>) -> Self {
        Self { message: message.into() }
    }
}

impl fmt::Display for CodegenError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for CodegenError {}

type CResult<T> = Result<T, CodegenError>;

fn me(e: cranelift_module::ModuleError) -> CodegenError {
    // `ModuleError::Compilation` 的 Display 只有 “Verifier errors”，
    // 具体违例在 source 里，拼上 Debug 便于定位。
    let mut msg = format!("cranelift 模块错误：{}", e);
    if let Some(src) = std::error::Error::source(&e) {
        msg.push_str(&format!("（{:?}）", src));
    }
    CodegenError::new(msg)
}

/// 运行时导出的函数表：`(符号名, 机器参数类型, 返回类型)`。
const RUNTIME_FNS: &[(&str, &[MirTy], MirTy)] = &[
    ("konlina_rt_print_i32", &[MirTy::I32], MirTy::Unit),
    ("konlina_rt_print_i64", &[MirTy::I64], MirTy::Unit),
    ("konlina_rt_print_u32", &[MirTy::U32], MirTy::Unit),
    ("konlina_rt_print_u64", &[MirTy::U64], MirTy::Unit),
    ("konlina_rt_print_f64", &[MirTy::F64], MirTy::Unit),
    ("konlina_rt_print_bool", &[MirTy::Bool], MirTy::Unit),
    ("konlina_rt_print_char", &[MirTy::Char], MirTy::Unit),
    ("konlina_rt_print_unit", &[], MirTy::Unit),
    ("konlina_rt_sqrt", &[MirTy::F64], MirTy::F64),
    ("konlina_rt_fmod", &[MirTy::F64, MirTy::F64], MirTy::F64),
    ("konlina_rt_lit_bytes", &[MirTy::I64, MirTy::I64], MirTy::I64),
    ("konlina_rt_print_cstr", &[MirTy::I64], MirTy::Unit),
    ("konlina_rt_alloc", &[MirTy::I64, MirTy::I64, MirTy::I64], MirTy::I64),
    ("konlina_rt_cow_clone", &[MirTy::I64], MirTy::I64),
    ("konlina_rt_raw_alloc_traced", &[MirTy::I64], MirTy::I64),
];

fn cl_ty(t: MirTy) -> Option<Type> {
    match t {
        MirTy::I8 | MirTy::I16 | MirTy::I32 | MirTy::U8 | MirTy::U16 | MirTy::U32
        | MirTy::Char => Some(types::I32),
        MirTy::I64 | MirTy::U64 => Some(types::I64),
        MirTy::F64 => Some(types::F64),
        MirTy::Bool => Some(types::I8),
        MirTy::Unit => None,
        // 堆对象统一为指针
        MirTy::Str | MirTy::List | MirTy::Struct | MirTy::Enum | MirTy::Tuple | MirTy::Fn => {
            Some(types::I64)
        }
    }
}

/// 是否为无符号整数类（含 char / bool；bool 的 0/1 视为无符号）。
fn is_unsigned_int(t: MirTy) -> bool {
    matches!(
        t,
        MirTy::U8 | MirTy::U16 | MirTy::U32 | MirTy::U64 | MirTy::Char | MirTy::Bool
    )
}

fn link_name(name: &str) -> String {
    if name == "main" {
        "konlina_main".to_string()
    } else {
        // 模块规范名 `mod::fn` 中的 `::` 不是合法链接符号字符，替换掉。
        let safe = name.replace("::", "__");
        format!("konlina_fn_{}", safe)
    }
}

fn make_signature(call_conv: CallConv, params: &[MirTy], ret: MirTy) -> Signature {
    let mut sig = Signature::new(call_conv);
    for p in params {
        if let Some(t) = cl_ty(*p) {
            sig.params.push(AbiParam::new(t));
        }
    }
    if let Some(t) = cl_ty(ret) {
        sig.returns.push(AbiParam::new(t));
    }
    sig
}

#[derive(Clone)]
struct CallTarget {
    id: FuncId,
    params: Vec<MirTy>,
    ret: MirTy,
}

/// 把 MIR 模块编译为目标文件字节（COFF/ELF 取决于宿主平台）。
pub fn emit_object(module: &MirModule) -> CResult<Vec<u8>> {
    let mut flags = settings::builder();
    flags
        .set("use_colocated_libcalls", "false")
        .map_err(|e| CodegenError::new(e.to_string()))?;
    flags
        .set("is_pic", "false")
        .map_err(|e| CodegenError::new(e.to_string()))?;
    flags
        .set("opt_level", "speed")
        .map_err(|e| CodegenError::new(e.to_string()))?;

    let isa = cranelift_native::builder()
        .map_err(|e| CodegenError::new(format!("无法初始化本机目标架构：{}", e)))?
        .finish(settings::Flags::new(flags))
        .map_err(|e| CodegenError::new(format!("无法初始化目标架构：{}", e)))?;
    let call_conv = isa.default_call_conv();

    let mut obj = ObjectModule::new(
        ObjectBuilder::new(isa, "konlina_prog", cranelift_module::default_libcall_names())
            .map_err(me)?,
    );
    let ptr_ty = obj.target_config().pointer_type();

    // 1. 声明所有 Konlina 函数
    let mut prog: HashMap<String, CallTarget> = HashMap::new();
    for f in &module.functions {
        let params: Vec<MirTy> = f
            .params
            .iter()
            .map(|&p| f.locals[p as usize].ty)
            .filter(|t| *t != MirTy::Unit)
            .collect();
        let sig = make_signature(call_conv, &params, f.ret);
        let id = obj.declare_function(&link_name(&f.name), Linkage::Export, &sig).map_err(me)?;
        prog.insert(f.name.clone(), CallTarget { id, params, ret: f.ret });
    }

    // 2. 声明运行时导入符号
    let mut rt: HashMap<String, CallTarget> = HashMap::new();
    for (name, params, ret) in RUNTIME_FNS {
        let sig = make_signature(call_conv, params, *ret);
        let id = obj.declare_function(name, Linkage::Import, &sig).map_err(me)?;
        rt.insert((*name).to_string(), CallTarget { id, params: params.to_vec(), ret: *ret });
    }

    // 2.5 声明 extern "C" 外部函数导入符号（与运行时表去重：若已由运行时导出则复用）
    for e in &module.externs {
        if let Some(existing) = rt.get(&e.symbol) {
            if existing.params != e.params || existing.ret != e.ret {
                return Err(CodegenError::new(format!(
                    "外部符号 `{}` 的签名与内建运行时导出冲突",
                    e.symbol
                )));
            }
            continue;
        }
        let sig = make_signature(call_conv, &e.params, e.ret);
        let id = obj.declare_function(&e.symbol, Linkage::Import, &sig).map_err(me)?;
        rt.insert(
            e.symbol.clone(),
            CallTarget { id, params: e.params.clone(), ret: e.ret },
        );
    }

    // 3. 字符串字面量放入只读数据段
    let mut strings: Vec<String> = Vec::new();
    for f in &module.functions {
        for block in &f.blocks {
            for stmt in &block.stmts {
                collect_strings_stmt(stmt, &mut strings);
            }
            collect_strings_term(&block.term, &mut strings);
        }
    }
    let mut data: HashMap<String, (DataId, usize)> = HashMap::new();
    for (i, s) in strings.iter().enumerate() {
        let name = format!("konlina_str_{}", i);
        let id = obj.declare_data(&name, Linkage::Local, false, false).map_err(me)?;
        let mut desc = DataDescription::new();
        let bytes = s.as_bytes().to_vec();
        let len = bytes.len();
        if bytes.is_empty() {
            desc.define_zeroinit(1);
        } else {
            desc.define(bytes.into_boxed_slice());
        }
        desc.set_align(1);
        obj.define_data(id, &desc).map_err(me)?;
        data.insert(s.clone(), (id, len));
    }

    // 3.5 静态 vtable：只读数据段中的函数地址数组
    let mut vtable_data: HashMap<String, DataId> = HashMap::new();
    for vt in &module.vtables {
        let id = obj.declare_data(&vt.name, Linkage::Local, false, false).map_err(me)?;
        let mut desc = DataDescription::new();
        // 用显式零字节（而非 define_zeroinit）：带重定位的只读数据必须落在 .rdata 段，
        // 零初始化会进 BSS，函数地址重定位在 BSS 上不可靠。
        desc.define(vec![0u8; vt.funcs.len().max(1) * 8].into_boxed_slice());
        desc.set_align(8);
        for (i, fname) in vt.funcs.iter().enumerate() {
            let target = prog.get(fname).ok_or_else(|| {
                CodegenError::new(format!(
                    "vtable `{}` 引用了未知函数 `{}`",
                    vt.name, fname
                ))
            })?;
            let fref = obj.declare_func_in_data(target.id, &mut desc);
            desc.write_function_addr((i * 8) as u32, fref);
        }
        obj.define_data(id, &desc).map_err(me)?;
        vtable_data.insert(vt.name.clone(), id);
    }

    // 4. 逐个函数生成函数体
    for f in &module.functions {
        let target = prog.get(&f.name).cloned().expect("declared above");
        let sig = make_signature(call_conv, &target.params, f.ret);
        let mut ctx = obj.make_context();
        ctx.func.signature = sig;
        let mut bcx = FunctionBuilderContext::new();
        {
            let mut b = FunctionBuilder::new(&mut ctx.func, &mut bcx);
            let blocks: Vec<_> = (0..f.blocks.len()).map(|_| b.create_block()).collect();
            let vars: Vec<Variable> = (0..f.locals.len())
                .map(|i| Variable::from_u32(i as u32))
                .collect();
            for (v, l) in vars.iter().zip(&f.locals) {
                // Unit 局部没有机器值，用 I32 占位；它们不会被实际读写。
                b.declare_var(*v, cl_ty(l.ty).unwrap_or(types::I32));
            }
            let entry_block = blocks[f.entry as usize];
            b.append_block_params_for_function_params(entry_block);
            let entry_params: Vec<Value> = b.func.dfg.block_params(entry_block).to_vec();
            b.switch_to_block(entry_block);
            let mut pi = 0;
            for &pid in &f.params {
                if cl_ty(f.locals[pid as usize].ty).is_some() {
                    let val = entry_params[pi];
                    pi += 1;
                    b.def_var(vars[pid as usize], val);
                }
            }

            let mut gen = BodyGen {
                b,
                call_conv,
                module: &mut obj,
                prog: &prog,
                rt: &rt,
                data: &data,
                vtables: &vtable_data,
                vars: &vars,
                locals: &f.locals,
                blocks: &blocks,
                ptr_ty,
                ret_ty: f.ret,
            };
            for (i, mb) in f.blocks.iter().enumerate() {
                let cl = blocks[i];
                if cl != entry_block {
                    gen.b.switch_to_block(cl);
                }
                for stmt in &mb.stmts {
                    gen.stmt(stmt)?;
                }
                gen.term(&mb.term)?;
            }
            gen.finish();
        }
        obj.define_function(target.id, &mut ctx).map_err(|e| {
            let m = me(e);
            CodegenError::new(format!("函数 `{}` 代码生成失败：{}", f.name, m.message))
        })?;
        obj.clear_context(&mut ctx);
    }

    let product = obj.finish();
    product.emit().map_err(|e| CodegenError::new(format!("生成目标文件失败：{}", e)))
}

/// 生成仅含 C 入口桩 `main() -> i32` 的目标文件：调用 `konlina_main` 并返回其结果。
/// 供直接链接使用（Linux 等通过 CRT `crt1.o` 启动、需要 `main` 符号的平台）。
pub fn emit_entry_stub() -> CResult<Vec<u8>> {
    let mut flags = settings::builder();
    flags
        .set("use_colocated_libcalls", "false")
        .map_err(|e| CodegenError::new(e.to_string()))?;
    flags
        .set("is_pic", "false")
        .map_err(|e| CodegenError::new(e.to_string()))?;
    flags
        .set("opt_level", "speed")
        .map_err(|e| CodegenError::new(e.to_string()))?;
    let isa = cranelift_native::builder()
        .map_err(|e| CodegenError::new(format!("无法初始化本机目标架构：{}", e)))?
        .finish(settings::Flags::new(flags))
        .map_err(|e| CodegenError::new(format!("无法初始化目标架构：{}", e)))?;
    let call_conv = isa.default_call_conv();

    let mut obj = ObjectModule::new(
        ObjectBuilder::new(isa, "konlina_entry", cranelift_module::default_libcall_names())
            .map_err(me)?,
    );
    let mut sig = Signature::new(call_conv);
    sig.returns.push(AbiParam::new(types::I32));
    let main_id = obj.declare_function("main", Linkage::Export, &sig).map_err(me)?;
    let target_id = obj.declare_function("konlina_main", Linkage::Import, &sig).map_err(me)?;

    let mut ctx = obj.make_context();
    ctx.func.signature = sig;
    let mut fbctx = FunctionBuilderContext::new();
    {
        let mut b = FunctionBuilder::new(&mut ctx.func, &mut fbctx);
        let block = b.create_block();
        b.append_block_params_for_function_params(block);
        b.switch_to_block(block);
        let callee = obj.declare_func_in_func(target_id, b.func);
        let call = b.ins().call(callee, &[]);
        let res = b.inst_results(call)[0];
        b.ins().return_(&[res]);
        b.seal_block(block);
    }
    obj.define_function(main_id, &mut ctx).map_err(me)?;
    obj.clear_context(&mut ctx);
    let product = obj.finish();
    product.emit().map_err(|e| CodegenError::new(format!("生成入口目标文件失败：{}", e)))
}

// ----------------------------------------------------------------------
// 字符串常量扫描
// ----------------------------------------------------------------------

fn collect_strings_operand(op: &MirOperand, out: &mut Vec<String>) {
    if let MirOperand::Const(MirConst::Str(s)) = op {
        if !out.contains(s) {
            out.push(s.clone());
        }
    }
}

fn collect_strings_stmt(stmt: &MirStmt, out: &mut Vec<String>) {
    match stmt {
        MirStmt::Assign { value, .. } => match value {
            MirRvalue::Use(op)
            | MirRvalue::Unary { operand: op, .. }
            | MirRvalue::FieldGet { base: op, .. }
            | MirRvalue::EnumTag { base: op }
            | MirRvalue::Cast { operand: op, .. }
            | MirRvalue::Load { ptr: op, .. }
            | MirRvalue::PtrIsNull { base: op } => collect_strings_operand(op, out),
            MirRvalue::PtrOffset { base, index, .. } => {
                collect_strings_operand(base, out);
                collect_strings_operand(index, out);
            }
            MirRvalue::Binary { lhs, rhs, .. } | MirRvalue::ListGet { base: lhs, index: rhs, .. } => {
                collect_strings_operand(lhs, out);
                collect_strings_operand(rhs, out);
            }
            MirRvalue::Call { args, .. } => {
                for a in args {
                    collect_strings_operand(a, out);
                }
            }
            MirRvalue::CallIndirect { func, args, .. } => {
                collect_strings_operand(func, out);
                for a in args {
                    collect_strings_operand(a, out);
                }
            }
            MirRvalue::FuncAddr { .. } | MirRvalue::VtableAddr { .. } => {}
            MirRvalue::StrLit { value } => {
                if !out.contains(value) {
                    out.push(value.clone());
                }
            }
            MirRvalue::Alloc { fields, .. } => {
                for (_, op) in fields {
                    collect_strings_operand(op, out);
                }
            }
        },
        MirStmt::Call { args, .. } => {
            for a in args {
                collect_strings_operand(a, out);
            }
        }
        MirStmt::CowFieldSet { value, .. } | MirStmt::FieldSet { value, .. } => {
            collect_strings_operand(value, out)
        }
        MirStmt::ListSet { index, value, .. } => {
            collect_strings_operand(index, out);
            collect_strings_operand(value, out);
        }
        MirStmt::PtrSet { ptr, value, .. } => {
            collect_strings_operand(ptr, out);
            collect_strings_operand(value, out);
        }
    }
}

fn collect_strings_term(term: &MirTerminator, out: &mut Vec<String>) {
    match term {
        MirTerminator::Branch { cond, .. } => collect_strings_operand(cond, out),
        MirTerminator::Switch { scrutinee, .. } => collect_strings_operand(scrutinee, out),
        MirTerminator::Return(Some(op)) => collect_strings_operand(op, out),
        _ => {}
    }
}

// ----------------------------------------------------------------------
// 函数体生成
// ----------------------------------------------------------------------

struct BodyGen<'a> {
    b: FunctionBuilder<'a>,
    call_conv: CallConv,
    module: &'a mut ObjectModule,
    prog: &'a HashMap<String, CallTarget>,
    rt: &'a HashMap<String, CallTarget>,
    data: &'a HashMap<String, (DataId, usize)>,
    vtables: &'a HashMap<String, DataId>,
    vars: &'a [Variable],
    locals: &'a [konlina_mir::MirLocal],
    blocks: &'a [cranelift_codegen::ir::Block],
    ptr_ty: Type,
    ret_ty: MirTy,
}

impl<'a> BodyGen<'a> {
    fn finish(mut self) {
        self.b.seal_all_blocks();
        self.b.finalize();
    }

    fn value(&mut self, op: &MirOperand, expected: MirTy) -> Value {
        match op {
            MirOperand::Copy(l) => self.b.use_var(self.vars[*l as usize]),
            MirOperand::Const(c) => self.const_value(c, expected),
        }
    }

    fn const_value(&mut self, c: &MirConst, expected: MirTy) -> Value {
        match c {
            MirConst::Int(v) => match expected {
                MirTy::I64 | MirTy::U64 => self.b.ins().iconst(types::I64, *v),
                MirTy::F64 => self.b.ins().f64const(*v as f64),
                // 负的 i32 常量必须按 u32 位模式零扩展后传入（Cranelift 校验 i32
                // iconst 的立即数须落在 u32 范围，符号扩展的负值会被判越界）。
                _ => self.b.ins().iconst(types::I32, (*v as i32 as u32) as i64),
            },
            MirConst::Float(f) => self.b.ins().f64const(*f),
            MirConst::Bool(b) => self.b.ins().iconst(types::I8, *b as i64),
            MirConst::Char(c) => self.b.ins().iconst(types::I32, *c as u32 as i64),
            MirConst::Unit | MirConst::Str(_) => {
                self.b.ins().iconst(types::I32, 0)
            }
        }
    }

    fn stmt(&mut self, stmt: &MirStmt) -> CResult<()> {
        match stmt {
            MirStmt::Assign { dest, value } => {
                let expected = self.locals[*dest as usize].ty;
                let v = self.rvalue(expected, value)?;
                self.b.def_var(self.vars[*dest as usize], v);
                Ok(())
            }
            MirStmt::Call { func, args } => self.call(None, func, args),
            MirStmt::CowFieldSet { slot, offset, ty, value } => {
                let old = self.b.use_var(self.vars[*slot as usize]);
                let newp = self
                    .invoke("konlina_rt_cow_clone", &[old])?
                    .ok_or_else(|| CodegenError::new("cow_clone 未返回对象"))?;
                self.b.def_var(self.vars[*slot as usize], newp);
                let val = self.value(value, *ty);
                if cl_ty(*ty).is_some() {
                    self.b.ins().store(MemFlags::new(), val, newp, Offset32::new(*offset as i32));
                }
                Ok(())
            }
            MirStmt::FieldSet { slot, offset, ty, value } => {
                let base = self.b.use_var(self.vars[*slot as usize]);
                let val = self.value(value, *ty);
                if cl_ty(*ty).is_some() {
                    self.b.ins().store(
                        MemFlags::new(),
                        val,
                        base,
                        Offset32::new(*offset as i32),
                    );
                }
                Ok(())
            }
            MirStmt::ListSet { slot, index, elem_ty, value, cow } => {
                let cur = self.b.use_var(self.vars[*slot as usize]);
                let base = if *cow {
                    let newp = self
                        .invoke("konlina_rt_cow_clone", &[cur])?
                        .ok_or_else(|| CodegenError::new("cow_clone 未返回对象"))?;
                    self.b.def_var(self.vars[*slot as usize], newp);
                    newp
                } else {
                    cur
                };
                if cl_ty(*elem_ty).is_some() {
                    let idx = self.value(index, MirTy::I32);
                    let idx64 = self.b.ins().uextend(types::I64, idx);
                    let off = self.b.ins().ishl_imm(idx64, 3);
                    let addr = self.b.ins().iadd(base, off);
                    let val = self.value(value, *elem_ty);
                    self.b.ins().store(
                        MemFlags::new(),
                        val,
                        addr,
                        Offset32::new(16),
                    );
                }
                Ok(())
            }
            MirStmt::PtrSet { ptr, size, ty, value } => {
                let p = self.value(ptr, MirTy::I64);
                let v = self.value(value, *ty);
                let vt = cl_ty(*ty).unwrap_or(types::I32);
                let raw = match *size {
                    1 => {
                        if vt == types::I8 {
                            v
                        } else {
                            self.b.ins().ireduce(types::I8, v)
                        }
                    }
                    2 => {
                        if vt == types::I16 {
                            v
                        } else {
                            self.b.ins().ireduce(types::I16, v)
                        }
                    }
                    4 => {
                        if vt == types::I32 {
                            v
                        } else if vt == types::I64 {
                            self.b.ins().ireduce(types::I32, v)
                        } else {
                            return Err(CodegenError::new("指针写入宽度与值类型不匹配"));
                        }
                    }
                    8 => {
                        if vt == types::I64 || vt == types::F64 {
                            v
                        } else if vt == types::I32 {
                            self.b.ins().sextend(types::I64, v)
                        } else {
                            return Err(CodegenError::new("指针写入宽度与值类型不匹配"));
                        }
                    }
                    _ => return Err(CodegenError::new("不支持的指针写入宽度")),
                };
                self.b.ins().store(MemFlags::new(), raw, p, Offset32::new(0));
                Ok(())
            }
        }
    }

    /// 计算右值；`MirRvalue::Call` 的结果直接赋给 dest 由调用方处理。
    fn rvalue(&mut self, expected: MirTy, value: &MirRvalue) -> CResult<Value> {
        match value {
            MirRvalue::Use(op) => Ok(self.value(op, expected)),
            MirRvalue::Binary { op, ty, lhs, rhs } => self.binary(*op, *ty, lhs, rhs),
            MirRvalue::Unary { op, ty, operand } => self.unary(*op, *ty, operand),
            MirRvalue::Call { func, args } => {
                let mut vals = Vec::new();
                let target = self.target(func)?;
                if args.len() != target.params.len() {
                    return Err(CodegenError::new(format!(
                        "调用 `{}` 实参个数不匹配：期待 {}，实际 {}",
                        func, target.params.len(), args.len()
                    )));
                }
                for (a, pty) in args.iter().zip(target.params.iter()) {
                    vals.push(self.value(a, *pty));
                }
                self.invoke(func, &vals)?
                    .ok_or_else(|| CodegenError::new(format!("调用 `{}` 没有返回值", func)))
            }
            MirRvalue::FuncAddr { func } => {
                let target = self.target(func)?;
                let fref = self.module.declare_func_in_func(target.id, self.b.func);
                Ok(self.b.ins().func_addr(types::I64, fref))
            }
            MirRvalue::VtableAddr { vtable } => {
                let id = *self.vtables.get(vtable).ok_or_else(|| {
                    CodegenError::new(format!("vtable `{}` 在数据段中缺失", vtable))
                })?;
                let gv = self.module.declare_data_in_func(id, self.b.func);
                Ok(self.b.ins().symbol_value(self.ptr_ty, gv))
            }
            MirRvalue::CallIndirect { func, args, params, ret } => {
                let fv = self.value(func, MirTy::I64);
                if args.len() != params.len() {
                    return Err(CodegenError::new(
                        "间接调用实参个数与签名不匹配".to_string(),
                    ));
                }
                let mut vals = Vec::with_capacity(args.len());
                for (a, pty) in args.iter().zip(params.iter()) {
                    vals.push(self.value(a, *pty));
                }
                let sig = make_signature(self.call_conv, params, *ret);
                let sig_ref = self.b.func.import_signature(sig);
                let call = self.b.ins().call_indirect(sig_ref, fv, &vals);
                if cl_ty(*ret).is_some() {
                    Ok(self.b.inst_results(call)[0])
                } else {
                    Ok(self.b.ins().iconst(types::I32, 0))
                }
            }
            MirRvalue::StrLit { value } => {
                let (data_id, len) = self
                    .data
                    .get(value)
                    .copied()
                    .ok_or_else(|| CodegenError::new("字符串常量在数据段中缺失"))?;
                let gv = self.module.declare_data_in_func(data_id, self.b.func);
                let ptr = self.b.ins().symbol_value(self.ptr_ty, gv);
                let lenv = self.b.ins().iconst(types::I64, len as i64);
                self.invoke("konlina_rt_lit_bytes", &[ptr, lenv])?
                    .ok_or_else(|| CodegenError::new("lit_bytes 未返回字节块"))
            }
            MirRvalue::Alloc { kind, aux, fields } => {
                let k = self.b.ins().iconst(types::I64, *kind);
                let a = self.b.ins().iconst(types::I64, *aux);
                let words = self.b.ins().iconst(types::I64, fields.len() as i64);
                let ptr = self
                    .invoke("konlina_rt_alloc", &[k, a, words])?
                    .ok_or_else(|| CodegenError::new("alloc 未返回对象"))?;
                for (i, (fty, op)) in fields.iter().enumerate() {
                    if cl_ty(*fty).is_none() {
                        continue;
                    }
                    let v = self.value(op, *fty);
                    self.b.ins().store(
                        MemFlags::new(),
                        v,
                        ptr,
                        Offset32::new((16 + i * 8) as i32),
                    );
                }
                Ok(ptr)
            }
            MirRvalue::FieldGet { base, ty, offset } => {
                let base_v = self.value(base, MirTy::I64);
                let t = cl_ty(*ty).unwrap_or(types::I64);
                Ok(self.b.ins().load(t, MemFlags::new(), base_v, Offset32::new(*offset as i32)))
            }
            MirRvalue::ListGet { base, index, elem_ty } => {
                let base_v = self.value(base, MirTy::I64);
                let idx_ty = match index {
                    MirOperand::Copy(l) => self.locals[*l as usize].ty,
                    _ => MirTy::I32,
                };
                let idx = self.value(index, idx_ty);
                let idx64 = if cl_ty(idx_ty) == Some(types::I32) {
                    self.b.ins().uextend(types::I64, idx)
                } else {
                    idx
                };
                let off = self.b.ins().ishl_imm(idx64, 3);
                let addr = self.b.ins().iadd(base_v, off);
                let t = cl_ty(*elem_ty).unwrap_or(types::I64);
                Ok(self.b.ins().load(t, MemFlags::new(), addr, Offset32::new(16)))
            }
            MirRvalue::EnumTag { base } => {
                let base_v = self.value(base, MirTy::I64);
                Ok(self.b.ins().load(types::I64, MemFlags::new(), base_v, Offset32::new(16)))
            }
            MirRvalue::Cast { from, to, operand } => self.cast(*from, *to, operand),
            MirRvalue::Load { ptr, size, signed } => {
                self.mem_load(ptr, *size, *signed, expected)
            }
            MirRvalue::PtrOffset { base, index, scale } => {
                let base_v = self.value(base, MirTy::I64);
                let idx_ty = match index {
                    MirOperand::Copy(l) => self.locals[*l as usize].ty,
                    _ => MirTy::I32,
                };
                let idx = self.value(index, idx_ty);
                let idx64 = if cl_ty(idx_ty) == Some(types::I32) {
                    self.b.ins().sextend(types::I64, idx)
                } else {
                    idx
                };
                let off = if *scale == 1 {
                    idx64
                } else if *scale == 0 {
                    self.b.ins().iconst(types::I64, 0)
                } else {
                    self.b.ins().imul_imm(idx64, *scale as i64)
                };
                Ok(self.b.ins().iadd(base_v, off))
            }
            MirRvalue::PtrIsNull { base } => {
                let b = self.value(base, MirTy::I64);
                let z = self.b.ins().iconst(types::I64, 0);
                Ok(self.b.ins().icmp(IntCC::Equal, b, z))
            }
        }
    }

    /// 原始指针解引用读取：按 `size` 宽度加载，再按符号/语类型扩展或提升。
    fn mem_load(
        &mut self,
        ptr: &MirOperand,
        size: u8,
        signed: bool,
        expected: MirTy,
    ) -> CResult<Value> {
        let p = self.value(ptr, MirTy::I64);
        let flags = MemFlags::new();
        if expected == MirTy::F64 {
            return match size {
                8 => Ok(self.b.ins().load(types::F64, flags, p, Offset32::new(0))),
                4 => {
                    let v = self.b.ins().load(types::F32, flags, p, Offset32::new(0));
                    Ok(self.b.ins().fpromote(types::F64, v))
                }
                _ => Err(CodegenError::new("浮点指针解引用只支持 4/8 字节宽度")),
            };
        }
        let raw_ty = match size {
            1 => types::I8,
            2 => types::I16,
            4 => types::I32,
            8 => types::I64,
            _ => return Err(CodegenError::new("不支持的指针读取宽度")),
        };
        let v = self.b.ins().load(raw_ty, flags, p, Offset32::new(0));
        let dst = cl_ty(expected)
            .ok_or_else(|| CodegenError::new("无法确定指针解引用的结果类型"))?;
        if raw_ty == dst {
            return Ok(v);
        }
        if dst == types::I32 {
            if raw_ty == types::I8 || raw_ty == types::I16 {
                return Ok(if signed {
                    self.b.ins().sextend(types::I32, v)
                } else {
                    self.b.ins().uextend(types::I32, v)
                });
            }
            if raw_ty == types::I64 {
                return Ok(self.b.ins().ireduce(types::I32, v));
            }
        }
        if dst == types::I64 {
            return Ok(if signed {
                self.b.ins().sextend(types::I64, v)
            } else {
                self.b.ins().uextend(types::I64, v)
            });
        }
        Err(CodegenError::new("指针读取结果的机器类型不匹配"))
    }

    /// 小整数按目标语义宽度规范化：u8/u16 清零高位；i8/i16 符号扩展回 I32。
    fn normalize_int(&mut self, ty: MirTy, v: Value) -> Value {
        match ty {
            MirTy::U8 => {
                let m = self.b.ins().iconst(types::I32, 0xff);
                self.b.ins().band(v, m)
            }
            MirTy::U16 => {
                let m = self.b.ins().iconst(types::I32, 0xffff);
                self.b.ins().band(v, m)
            }
            MirTy::I8 => {
                let t = self.b.ins().ireduce(types::I8, v);
                self.b.ins().sextend(types::I32, t)
            }
            MirTy::I16 => {
                let t = self.b.ins().ireduce(types::I16, v);
                self.b.ins().sextend(types::I32, t)
            }
            _ => v,
        }
    }

    /// 标量 `as` 转换：整数/浮点（含 bool/char 的整数表示）。
    /// 整数间转换按源/目标符号性选择符号扩展或零扩展，并在窄化/小整数目标上做规范化。
    fn cast(&mut self, from: MirTy, to: MirTy, operand: &MirOperand) -> CResult<Value> {
        let v = self.value(operand, from);
        if from == to {
            return Ok(v);
        }
        let int_like = |m: MirTy| {
            matches!(
                m,
                MirTy::I8
                    | MirTy::I16
                    | MirTy::I32
                    | MirTy::I64
                    | MirTy::U8
                    | MirTy::U16
                    | MirTy::U32
                    | MirTy::U64
                    | MirTy::Bool
                    | MirTy::Char
            )
        };
        let Some(src_ty) = cl_ty(from) else {
            return Err(CodegenError::new(format!("无法转换 Unit 类型: {:?}", from)));
        };
        let Some(dst_ty) = cl_ty(to) else {
            return Err(CodegenError::new(format!("无法转换为 Unit 类型: {:?}", to)));
        };
        if int_like(to) {
            if from == MirTy::F64 {
                let wide = if dst_ty == types::I8 { types::I32 } else { dst_ty };
                let r = if is_unsigned_int(to) {
                    self.b.ins().fcvt_to_uint_sat(wide, v)
                } else {
                    self.b.ins().fcvt_to_sint_sat(wide, v)
                };
                let r = if dst_ty == types::I8 {
                    self.b.ins().ireduce(types::I8, r)
                } else {
                    r
                };
                return Ok(self.normalize_int(to, r));
            }
            if int_like(from) {
                let mut x = v;
                if src_ty.bits() > dst_ty.bits() {
                    x = self.b.ins().ireduce(dst_ty, x);
                } else if src_ty.bits() < dst_ty.bits() {
                    x = if is_unsigned_int(from) {
                        self.b.ins().uextend(dst_ty, x)
                    } else {
                        self.b.ins().sextend(dst_ty, x)
                    };
                }
                return Ok(self.normalize_int(to, x));
            }
        } else if to == MirTy::F64 {
            if from == MirTy::F64 {
                return Ok(v);
            }
            if int_like(from) {
                let iv = if src_ty.bits() < 32 {
                    if is_unsigned_int(from) {
                        self.b.ins().uextend(types::I32, v)
                    } else {
                        self.b.ins().sextend(types::I32, v)
                    }
                } else {
                    v
                };
                return Ok(if is_unsigned_int(from) {
                    self.b.ins().fcvt_from_uint(types::F64, iv)
                } else {
                    self.b.ins().fcvt_from_sint(types::F64, iv)
                });
            }
        }
        Err(CodegenError::new(format!(
            "不支持的 `as` 类型转换：{:?} -> {:?}",
            from, to
        )))
    }

    fn target(&self, func: &str) -> CResult<CallTarget> {
        if let Some(t) = self.rt.get(func) {
            Ok(t.clone())
        } else if let Some(t) = self.prog.get(func) {
            Ok(t.clone())
        } else {
            Err(CodegenError::new(format!("未知的调用目标 `{}`", func)))
        }
    }

    fn invoke(&mut self, func: &str, vals: &[Value]) -> CResult<Option<Value>> {
        let target = self.target(func)?;
        let fref = self.module.declare_func_in_func(target.id, self.b.func);
        let call = self.b.ins().call(fref, vals);
        if cl_ty(target.ret).is_some() {
            Ok(Some(self.b.inst_results(call)[0]))
        } else {
            Ok(None)
        }
    }

    fn unary(&mut self, op: MirUnOp, ty: MirTy, operand: &MirOperand) -> CResult<Value> {
        let v = self.value(operand, ty);
        match op {
            MirUnOp::Neg => match cl_ty(ty) {
                Some(types::F64) => Ok(self.b.ins().fneg(v)),
                Some(t) if t.is_int() => {
                    let r = self.b.ins().ineg(v);
                    Ok(self.normalize_int(ty, r))
                }
                _ => Err(CodegenError::new(format!("无法对 {:?} 取负", ty))),
            },
            MirUnOp::Not => {
                let one = self.b.ins().iconst(types::I8, 1);
                Ok(self.b.ins().bxor(v, one))
            }
        }
    }

    fn binary(&mut self, op: MirBinOp, ty: MirTy, lhs: &MirOperand, rhs: &MirOperand) -> CResult<Value> {
        let l = self.value(lhs, ty);
        let r = self.value(rhs, ty);
        use MirBinOp::*;
        match ty {
            MirTy::F64 => match op {
                Add => Ok(self.b.ins().fadd(l, r)),
                Sub => Ok(self.b.ins().fsub(l, r)),
                Mul => Ok(self.b.ins().fmul(l, r)),
                Div => Ok(self.b.ins().fdiv(l, r)),
                Rem => {
                    // Cranelift 没有浮点取余指令，调用运行时 fmod（C 语义）。
                    let res = self.invoke("konlina_rt_fmod", &[l, r])?;
                    res.ok_or_else(|| CodegenError::new("konlina_rt_fmod 未返回结果"))
                }
                Eq | Ne | Lt | Le | Gt | Ge => {
                    let cc = match op {
                        Eq => FloatCC::Equal,
                        Ne => FloatCC::NotEqual,
                        Lt => FloatCC::LessThan,
                        Le => FloatCC::LessThanOrEqual,
                        Gt => FloatCC::GreaterThan,
                        Ge => FloatCC::GreaterThanOrEqual,
                        _ => unreachable!(),
                    };
                    Ok(self.b.ins().fcmp(cc, l, r))
                }
                _ => Err(CodegenError::new(format!("浮点数不支持运算 {:?}", op))),
            },
            MirTy::I8 | MirTy::I16 | MirTy::I32 | MirTy::I64 | MirTy::U8 | MirTy::U16
            | MirTy::U32 | MirTy::U64 | MirTy::Char | MirTy::Bool | MirTy::Fn => {
                let unsigned = is_unsigned_int(ty);
                let cmp = matches!(op, Eq | Ne | Lt | Le | Gt | Ge);
                let res = match op {
                    Add => self.b.ins().iadd(l, r),
                    Sub => self.b.ins().isub(l, r),
                    Mul => self.b.ins().imul(l, r),
                    Div => {
                        if unsigned {
                            self.b.ins().udiv(l, r)
                        } else {
                            self.b.ins().sdiv(l, r)
                        }
                    }
                    Rem => {
                        if unsigned {
                            self.b.ins().urem(l, r)
                        } else {
                            self.b.ins().srem(l, r)
                        }
                    }
                    BitAnd => self.b.ins().band(l, r),
                    BitOr => self.b.ins().bor(l, r),
                    Eq | Ne | Lt | Le | Gt | Ge => {
                        let cc = match (op, unsigned) {
                            (Eq, _) => IntCC::Equal,
                            (Ne, _) => IntCC::NotEqual,
                            (Lt, false) => IntCC::SignedLessThan,
                            (Lt, true) => IntCC::UnsignedLessThan,
                            (Le, false) => IntCC::SignedLessThanOrEqual,
                            (Le, true) => IntCC::UnsignedLessThanOrEqual,
                            (Gt, false) => IntCC::SignedGreaterThan,
                            (Gt, true) => IntCC::UnsignedGreaterThan,
                            (Ge, false) => IntCC::SignedGreaterThanOrEqual,
                            (Ge, true) => IntCC::UnsignedGreaterThanOrEqual,
                            _ => unreachable!(),
                        };
                        self.b.ins().icmp(cc, l, r)
                    }
                };
                if cmp {
                    Ok(res)
                } else {
                    Ok(self.normalize_int(ty, res))
                }
            }
            MirTy::Unit => Err(CodegenError::new("Unit 不支持二元运算")),
            MirTy::Str | MirTy::List | MirTy::Struct | MirTy::Enum | MirTy::Tuple => {
                Err(CodegenError::new("复合类型应通过运行时调用完成二元运算"))
            }
        }
    }

    fn call(&mut self, dest: Option<LocalId>, func: &str, args: &[MirOperand]) -> CResult<()> {
        let target = self.target(func)?;
        if args.len() != target.params.len() {
            return Err(CodegenError::new(format!(
                "调用 `{}` 实参个数不匹配：期待 {}，实际 {}",
                func,
                target.params.len(),
                args.len()
            )));
        }
        let mut vals = Vec::with_capacity(args.len());
        for (a, pty) in args.iter().zip(target.params.iter()) {
            vals.push(self.value(a, *pty));
        }
        let res = self.invoke(func, &vals)?;
        if let Some(d) = dest {
            let res = res.ok_or_else(|| CodegenError::new(format!("调用 `{}` 没有返回值", func)))?;
            self.b.def_var(self.vars[d as usize], res);
        }
        Ok(())
    }

    fn term(&mut self, term: &MirTerminator) -> CResult<()> {
        match term {
            MirTerminator::Goto(b) => {
                let t = self.blocks[*b as usize];
                self.b.ins().jump(t, &[]);
            }
            MirTerminator::Branch { cond, then_block, else_block } => {
                let c = self.value(cond, MirTy::Bool);
                let t = self.blocks[*then_block as usize];
                let e = self.blocks[*else_block as usize];
                self.b.ins().brif(c, t, &[], e, &[]);
            }
            MirTerminator::Switch { scrutinee, cases, default } => {
                let sty = match scrutinee {
                    MirOperand::Copy(l) => self.locals[*l as usize].ty,
                    _ => MirTy::I32,
                };
                let s = self.value(scrutinee, sty);
                let d = self.blocks[*default as usize];
                if cases.is_empty() {
                    self.b.ins().jump(d, &[]);
                    return Ok(());
                }
                for (i, (val, target)) in cases.iter().enumerate() {
                    let cmp = self.b.ins().icmp_imm(IntCC::Equal, s, *val);
                    let tb = self.blocks[*target as usize];
                    if i + 1 == cases.len() {
                        self.b.ins().brif(cmp, tb, &[], d, &[]);
                    } else {
                        let cont = self.b.create_block();
                        self.b.ins().brif(cmp, tb, &[], cont, &[]);
                        self.b.switch_to_block(cont);
                    }
                }
            }
            MirTerminator::Return(op) => match op {
                Some(o) if self.ret_ty != MirTy::Unit => {
                    let v = self.value(o, self.ret_ty);
                    self.b.ins().return_(&[v]);
                }
                _ => {
                    self.b.ins().return_(&[]);
                }
            },
            MirTerminator::Unreachable => {
                self.b.ins().trap(TrapCode::UnreachableCodeReached);
            }
        }
        Ok(())
    }
}
