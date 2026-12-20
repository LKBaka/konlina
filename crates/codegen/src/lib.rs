//! Konlina 代码生成后端：MIR → Cranelift IR → 目标文件字节。
//!
//! - 每个 Konlina 函数导出为 `konlina_fn_<name>`，`main` 导出为 `konlina_main`（供入口 shim 调用）；
//! - 运行时函数以 `konlina_rt_*` 导入符号形式引用，最终由 `konlina-runtime` 静态库解析；
//! - 字符串字面量放进只读数据段，打印时传指针 + 长度。

use std::collections::HashMap;
use std::fmt;

use cranelift_codegen::ir::condcodes::{FloatCC, IntCC};
use cranelift_codegen::ir::{types, AbiParam, InstBuilder, Signature, TrapCode, Type, Value};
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
    CodegenError::new(format!("cranelift 模块错误：{}", e))
}

/// 运行时导出的函数表：`(符号名, 机器参数类型, 返回类型)`。
const RUNTIME_FNS: &[(&str, &[MirTy], MirTy)] = &[
    ("konlina_rt_print_i32", &[MirTy::I32], MirTy::Unit),
    ("konlina_rt_print_i64", &[MirTy::I64], MirTy::Unit),
    ("konlina_rt_print_f64", &[MirTy::F64], MirTy::Unit),
    ("konlina_rt_print_bool", &[MirTy::Bool], MirTy::Unit),
    ("konlina_rt_print_char", &[MirTy::Char], MirTy::Unit),
    ("konlina_rt_print_unit", &[], MirTy::Unit),
    ("konlina_rt_print_str", &[MirTy::I64, MirTy::I64], MirTy::Unit),
    ("konlina_rt_sqrt", &[MirTy::F64], MirTy::F64),
];

fn cl_ty(t: MirTy) -> Option<Type> {
    match t {
        MirTy::I32 => Some(types::I32),
        MirTy::I64 => Some(types::I64),
        MirTy::F64 => Some(types::F64),
        MirTy::Bool => Some(types::I8),
        MirTy::Char => Some(types::I32),
        MirTy::Unit => None,
    }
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
        prog.insert(f.name.clone(), CallTarget { id, params });
    }

    // 2. 声明运行时导入符号
    let mut rt: HashMap<String, CallTarget> = HashMap::new();
    for (name, params, ret) in RUNTIME_FNS {
        let sig = make_signature(call_conv, params, *ret);
        let id = obj.declare_function(name, Linkage::Import, &sig).map_err(me)?;
        rt.insert((*name).to_string(), CallTarget { id, params: params.to_vec() });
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
                module: &mut obj,
                prog: &prog,
                rt: &rt,
                data: &data,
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
        obj.define_function(target.id, &mut ctx).map_err(me)?;
        obj.clear_context(&mut ctx);
    }

    let product = obj.finish();
    product.emit().map_err(|e| CodegenError::new(format!("生成目标文件失败：{}", e)))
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
            MirRvalue::Use(op) | MirRvalue::Unary { operand: op, .. } => {
                collect_strings_operand(op, out)
            }
            MirRvalue::Binary { lhs, rhs, .. } => {
                collect_strings_operand(lhs, out);
                collect_strings_operand(rhs, out);
            }
            MirRvalue::Call { args, .. } => {
                for a in args {
                    collect_strings_operand(a, out);
                }
            }
        },
        MirStmt::Call { args, .. } => {
            for a in args {
                collect_strings_operand(a, out);
            }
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
    module: &'a mut ObjectModule,
    prog: &'a HashMap<String, CallTarget>,
    rt: &'a HashMap<String, CallTarget>,
    data: &'a HashMap<String, (DataId, usize)>,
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
                MirTy::I64 => self.b.ins().iconst(types::I64, *v),
                MirTy::F64 => self.b.ins().f64const(*v as f64),
                _ => self.b.ins().iconst(types::I32, *v as i32 as i64),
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
                let v = match value {
                    MirRvalue::Use(op) => self.value(op, expected),
                    MirRvalue::Binary { op, ty, lhs, rhs } => self.binary(*op, *ty, lhs, rhs)?,
                    MirRvalue::Unary { op, ty, operand } => self.unary(*op, *ty, operand)?,
                    MirRvalue::Call { func, args } => {
                        self.call(Some(*dest), func, args)?;
                        return Ok(());
                    }
                };
                self.b.def_var(self.vars[*dest as usize], v);
                Ok(())
            }
            MirStmt::Call { func, args } => self.call(None, func, args),
        }
    }

    fn unary(&mut self, op: MirUnOp, ty: MirTy, operand: &MirOperand) -> CResult<Value> {
        let v = self.value(operand, ty);
        match op {
            MirUnOp::Neg => match cl_ty(ty) {
                Some(types::F64) => Ok(self.b.ins().fneg(v)),
                Some(t) if t.is_int() => Ok(self.b.ins().ineg(v)),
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
            MirTy::I32 | MirTy::I64 | MirTy::Char | MirTy::Bool => match op {
                Add => Ok(self.b.ins().iadd(l, r)),
                Sub => Ok(self.b.ins().isub(l, r)),
                Mul => Ok(self.b.ins().imul(l, r)),
                Div => Ok(self.b.ins().sdiv(l, r)),
                Rem => Ok(self.b.ins().srem(l, r)),
                BitAnd => Ok(self.b.ins().band(l, r)),
                BitOr => Ok(self.b.ins().bor(l, r)),
                Eq | Ne | Lt | Le | Gt | Ge => {
                    let unsigned = ty == MirTy::Char;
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
                    Ok(self.b.ins().icmp(cc, l, r))
                }
            },
            MirTy::Unit => Err(CodegenError::new("Unit 不支持二元运算")),
        }
    }

    fn call(&mut self, dest: Option<LocalId>, func: &str, args: &[MirOperand]) -> CResult<()> {
        let target = if let Some(t) = self.rt.get(func) {
            t.clone()
        } else if let Some(t) = self.prog.get(func) {
            t.clone()
        } else {
            return Err(CodegenError::new(format!("未知的调用目标 `{}`", func)));
        };

        if func == "konlina_rt_print_str" {
            let s = match args.first() {
                Some(MirOperand::Const(MirConst::Str(s))) => s,
                _ => return Err(CodegenError::new("print_str 只接受字符串字面量")),
            };
            let (data_id, len) = self
                .data
                .get(s)
                .copied()
                .ok_or_else(|| CodegenError::new("字符串常量在数据段中缺失"))?;
            let gv = self.module.declare_data_in_func(data_id, self.b.func);
            let ptr = self.b.ins().symbol_value(self.ptr_ty, gv);
            let lenv = self.b.ins().iconst(types::I64, len as i64);
            let fref = self.module.declare_func_in_func(target.id, self.b.func);
            self.b.ins().call(fref, &[ptr, lenv]);
            return Ok(());
        }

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
        let fref = self.module.declare_func_in_func(target.id, self.b.func);
        let call = self.b.ins().call(fref, &vals);
        if let Some(d) = dest {
            let res = self.b.inst_results(call)[0];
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
