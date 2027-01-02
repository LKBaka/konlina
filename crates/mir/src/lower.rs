//! HIR → MIR 降级。
//!
//! 输入是 HIR（名字已解析）与类型检查产物（`CheckedProgram`，含每个表达式/绑定的最终类型）。
//! 输出是显式控制流 MIR：
//! - 标量走 SSA 局部变量；
//! - struct / enum / List / 元组 / String 统一是 GC 堆对象指针（`MirTy` 中的复合变体）；
//! - 值语义的字段/下标写入经 `CowFieldSet` / `ListSet { cow: true }` 写时复制；
//! - 通过 `&T` 引用写入走 `FieldSet` / `ListSet { cow: false }` 直接共享修改。

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::fmt;

use konlina_syntax::ast::{BinOp, Literal, UnOp};
use konlina_syntax::token::Span;
use konlina_typeck::{
    Bind, CheckedFunction, CheckedProgram, HType, HirArm, HirExpr, HirExprKind, HirFunction,
    HirItem, HirPat, HirPatKind, HirProgram, HirTrait, Resolved, Scheme, Ty,
};

use crate::ir::*;

#[derive(Debug, Clone, PartialEq)]
pub struct MirError {
    pub message: String,
    pub span: Span,
}

impl fmt::Display for MirError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} (at {})", self.message, self.span)
    }
}

impl std::error::Error for MirError {}

pub type MResult<T> = Result<T, MirError>;

fn err(message: impl Into<String>, span: Span) -> MirError {
    MirError { message: message.into(), span }
}

// ======================================================================
// 声明表与类型映射
// ======================================================================

#[derive(Debug, Clone)]
struct FnSig {
    params: Vec<MirTy>,
    ret: MirTy,
    param_tys: Vec<Ty>,
}

#[derive(Debug, Clone)]
struct ExternSig {
    symbol: String,
    params: Vec<MirTy>,
    ret: MirTy,
    param_tys: Vec<Ty>,
}

#[derive(Debug, Clone)]
struct StructDecl {
    generics: Vec<String>,
    fields: Vec<(String, HType)>,
}

#[derive(Debug, Clone)]
struct VariantDeclM {
    name: String,
    tuple_fields: Vec<HType>,
    named_fields: Vec<(String, HType)>,
}

#[derive(Debug, Clone)]
struct EnumDeclM {
    generics: Vec<String>,
    variants: Vec<VariantDeclM>,
}

/// 变体规范键 `Enum::Variant` 对应的布局信息。
#[derive(Debug, Clone)]
struct VariantRef {
    enum_name: String,
    tag: usize,
    tuple_fields: Vec<HType>,
    named_fields: Vec<(String, HType)>,
}

#[derive(Debug, Clone)]
struct ImplAssocEntry {
    trait_name: Option<String>,
    generics: Vec<String>,
    assoc: HashMap<String, HType>,
}

/// dyn trait 的一个 vtable 槽位（trait 方法声明；`params[0]` 为 `&Self` 接收者）。
#[derive(Debug, Clone)]
struct DynSlot {
    method: String,
    params: Vec<HType>,
    ret: Option<HType>,
}

fn collect_dyn_slots(
    tn: &str,
    decls: &HashMap<String, &HirTrait>,
    visited: &mut HashSet<String>,
    out: &mut Vec<DynSlot>,
) {
    if !visited.insert(tn.to_string()) {
        return;
    }
    let Some(t) = decls.get(tn) else {
        return;
    };
    for m in &t.methods {
        // `where Self: Sized` 方法不进入 dyn vtable（与 typeck 的对象安全规则一致）。
        if m.self_bounds.iter().any(|b| b == "Sized") {
            continue;
        }
        out.push(DynSlot {
            method: m.name.clone(),
            params: m.param_types.clone(),
            ret: m.ret.clone(),
        });
    }
    for st in &t.supertraits {
        collect_dyn_slots(st, decls, visited, out);
    }
}

struct ModuleCtx<'a> {
    checked: &'a CheckedProgram,
    /// 所有已检查函数的类型产物（按规范名索引）。
    checked_by_name: HashMap<String, &'a CheckedFunction>,
    /// 所有 HIR 函数（含泛型模板，按规范名索引）。借用而非克隆：
    /// 函数体是随语句数变深的 `Let` 链，克隆整棵 HIR 会按语句数递归。
    functions: HashMap<String, &'a HirFunction>,
    /// 已生成签名的函数（非泛型函数 + 单态化实例）。
    sigs: RefCell<HashMap<String, FnSig>>,
    /// 泛型函数模板名（调用时按类型实参单态化）。
    generic_fns: HashSet<String>,
    /// 按需生成并缓存的单态化函数体。
    bodies: RefCell<Vec<MirFunction>>,
    /// 外部函数声明：语言规范名 → 链接符号与机器签名。
    extern_fns: HashMap<String, ExternSig>,
    /// 实际被调用到的外部函数规范名（只导入用到的符号）。
    used_externs: RefCell<HashSet<String>>,
    structs: HashMap<String, StructDecl>,
    enums: HashMap<String, EnumDeclM>,
    variants: HashMap<String, VariantRef>,
    /// 闭包函数模板（降级闭包表达式时动态注册）：规范名 → HIR 函数。
    extra_hir: RefCell<HashMap<String, HirFunction>>,
    /// 闭包函数模板的类型检查结果。
    extra_checked: RefCell<HashMap<String, CheckedFunction>>,
    /// 闭包函数的捕获列表（模板名 → [(被捕获绑定 id, 捕获类型)]，按下标即 env 槽位 - 1）。
    extra_captures: RefCell<HashMap<String, Vec<(u32, Ty)>>>,
    /// 被闭包按引用/可变捕获的绑定 id：其局部槽位存放 GC 堆单元指针，读写都经该单元。
    boxed_binds: HashSet<u32>,
    /// impl 关联类型绑定：目标类型名 → impl 条目（单态化时解析 `T::Item` 投影）。
    impl_assocs: HashMap<String, Vec<ImplAssocEntry>>,
    /// trait 侧关联类型默认值：trait 规范名 → { 关联类型名 → 默认类型 }。
    trait_assoc_defaults: HashMap<String, HashMap<String, HType>>,
    /// 每个 trait 的 dyn vtable 槽位布局（trait 规范名 → 方法列表，声明顺序 + 超 trait）。
    dyn_layouts: HashMap<String, Vec<DynSlot>>,
    /// 已生成（或正在生成）的静态 vtable。
    vtables: RefCell<Vec<MirVtable>>,
    /// 已登记的 vtable 符号名（防递归生成重复表）。
    vtable_names: RefCell<HashSet<String>>,
}

/// 递归剥掉类型检查期的 `Constrained(...)` 约束外壳（单态化后约束已满足）。
fn strip_constrained(ty: &Ty) -> Ty {
    match ty {
        Ty::Constrained(inner, _) => strip_constrained(inner),
        Ty::App(n, args) => Ty::App(
            n.clone(),
            args.iter().map(strip_constrained).collect(),
        ),
        Ty::Tuple(es) => Ty::Tuple(es.iter().map(strip_constrained).collect()),
        Ty::Fun(ps, r) => Ty::Fun(
            ps.iter().map(strip_constrained).collect(),
            Box::new(strip_constrained(r)),
        ),
        Ty::Ref(inner) => Ty::Ref(Box::new(strip_constrained(inner))),
        Ty::Ptr(inner, m) => Ty::Ptr(Box::new(strip_constrained(inner)), *m),
        other => other.clone(),
    }
}

/// 去掉 `&` / `T?` / 约束外壳。
fn strip_refs_ty(ty: &Ty) -> &Ty {
    match ty {
        Ty::Ref(inner) | Ty::Constrained(inner, _) => strip_refs_ty(inner),
        other => other,
    }
}

/// 复合类型的机器表示（均为 GC 堆对象指针）。
fn is_composite_mir(m: MirTy) -> bool {
    matches!(
        m,
        MirTy::Str | MirTy::List | MirTy::Struct | MirTy::Enum | MirTy::Tuple
    )
}

/// 标量类型（可作为 `as` 转换的操作数/目标）。
fn is_scalar_mir(m: MirTy) -> bool {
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
            | MirTy::F64
            | MirTy::Bool
            | MirTy::Char
    )
}

/// 指针指向类型的字节宽度（用于 offset 的元素步长）。
/// 标量按宽度；指针与堆复合类型（String/struct/enum/List/元组）在机器层都是一个 8 字节槽。
impl<'a> ModuleCtx<'a> {
    fn ptr_elem_size(&self, ty: &Ty, span: Span) -> MResult<i32> {
        match ty {
            Ty::Con(n) => match n.as_str() {
                "u8" | "i8" | "bool" => Ok(1),
                "u16" | "i16" => Ok(2),
                "u32" | "i32" | "char" => Ok(4),
                "u64" | "i64" | "f64" | "f32" => Ok(8),
                "String" => Ok(8),
                other => Err(err(
                    format!("指针算术暂不支持指向类型 `{}`（仅支持标量/指针/堆对象）", other),
                    span,
                )),
            },
            Ty::Ptr(..) | Ty::Fun(..) | Ty::Ref(_) => Ok(8),
            other => {
                let m = self.mir_ty(other, span)?;
                if is_composite_mir(m) {
                    Ok(8)
                } else {
                    Err(err(
                        format!("指针算术暂不支持指向类型 {:?}（仅支持标量/指针/堆对象）", other),
                        span,
                    ))
                }
            }
        }
    }

    /// 指针解引用读取信息：结果机器类型、字节宽度、是否有符号。
    fn ptr_load_info(&self, ty: &Ty, span: Span) -> MResult<(MirTy, u8, bool)> {
        match ty {
            Ty::Con(n) => match n.as_str() {
                "u8" => Ok((MirTy::U8, 1, false)),
                "i8" => Ok((MirTy::I8, 1, true)),
                "u16" => Ok((MirTy::U16, 2, false)),
                "i16" => Ok((MirTy::I16, 2, true)),
                "u32" => Ok((MirTy::U32, 4, false)),
                "i32" => Ok((MirTy::I32, 4, true)),
                "u64" => Ok((MirTy::U64, 8, false)),
                "i64" => Ok((MirTy::I64, 8, true)),
                "bool" => Ok((MirTy::Bool, 1, false)),
                "char" => Ok((MirTy::Char, 4, false)),
                "f32" | "f64" => Ok((MirTy::F64, 8, true)),
                "String" => Ok((MirTy::Str, 8, false)),
                other => Err(err(
                    format!("指针解引用暂不支持指向类型 `{}`", other),
                    span,
                )),
            },
            Ty::Ptr(..) => Ok((MirTy::I64, 8, false)),
            Ty::Fun(..) => Ok((MirTy::Fn, 8, false)),
            Ty::Ref(_) => Ok((MirTy::I64, 8, false)),
            other => {
                let m = self.mir_ty(other, span)?;
                if is_composite_mir(m) {
                    Ok((m, 8, false))
                } else {
                    Err(err(
                        format!("指针解引用暂不支持指向类型 {:?}", other),
                        span,
                    ))
                }
            }
        }
    }

    /// 指针写入信息：写入值机器类型、字节宽度。
    fn ptr_store_info(&self, ty: &Ty, span: Span) -> MResult<(MirTy, u8)> {
        match ty {
            Ty::Con(n) => match n.as_str() {
                "u8" => Ok((MirTy::U8, 1)),
                "i8" => Ok((MirTy::I8, 1)),
                "u16" => Ok((MirTy::U16, 2)),
                "i16" => Ok((MirTy::I16, 2)),
                "u32" => Ok((MirTy::U32, 4)),
                "i32" => Ok((MirTy::I32, 4)),
                "u64" => Ok((MirTy::U64, 8)),
                "i64" => Ok((MirTy::I64, 8)),
                "bool" => Ok((MirTy::Bool, 1)),
                "char" => Ok((MirTy::Char, 4)),
                "f32" | "f64" => Ok((MirTy::F64, 8)),
                "String" => Ok((MirTy::Str, 8)),
                other => Err(err(
                    format!("指针写入暂不支持指向类型 `{}`", other),
                    span,
                )),
            },
            Ty::Ptr(..) => Ok((MirTy::I64, 8)),
            Ty::Fun(..) => Ok((MirTy::Fn, 8)),
            Ty::Ref(_) => Ok((MirTy::I64, 8)),
            other => {
                let m = self.mir_ty(other, span)?;
                if is_composite_mir(m) {
                    Ok((m, 8))
                } else {
                    Err(err(
                        format!("指针写入暂不支持指向类型 {:?}", other),
                        span,
                    ))
                }
            }
        }
    }
}

fn is_unit_ty(ty: &Ty) -> bool {
    match ty {
        Ty::Never => true,
        Ty::Con(n) => n == "Unit" || n == "Never",
        Ty::Tuple(v) => v.is_empty(),
        Ty::Constrained(inner, _) => is_unit_ty(inner),
        _ => false,
    }
}

fn generics_map(generics: &[String], args: &[Ty], span: Span) -> MResult<HashMap<String, Ty>> {
    if args.len() != generics.len() {
        return Err(err(
            format!(
                "泛型实参个数不匹配：期待 {}，实际 {}",
                generics.len(),
                args.len()
            ),
            span,
        ));
    }
    Ok(generics
        .iter()
        .cloned()
        .zip(args.iter().cloned())
        .collect())
}

impl<'a> ModuleCtx<'a> {
    fn new(hir: &'a HirProgram, checked: &'a CheckedProgram) -> MResult<Self> {
        let mut checked_by_name: HashMap<String, &'a CheckedFunction> = HashMap::new();
        for cf in &checked.functions {
            checked_by_name.insert(cf.name.clone(), cf);
        }
        let mut functions: HashMap<String, &'a HirFunction> = HashMap::new();
        for item in &hir.items {
            if let HirItem::Function(f) = item {
                functions.insert(f.name.clone(), f);
            }
        }
        let mut ctx = Self {
            checked,
            checked_by_name,
            functions,
            sigs: RefCell::new(HashMap::new()),
            generic_fns: HashSet::new(),
            bodies: RefCell::new(Vec::new()),
            extern_fns: HashMap::new(),
            used_externs: RefCell::new(HashSet::new()),
            structs: HashMap::new(),
            enums: HashMap::new(),
            variants: HashMap::new(),
            extra_hir: RefCell::new(HashMap::new()),
            extra_checked: RefCell::new(HashMap::new()),
            extra_captures: RefCell::new(HashMap::new()),
            boxed_binds: collect_boxed_binds(hir, &checked.bind_types),
            impl_assocs: HashMap::new(),
            trait_assoc_defaults: HashMap::new(),
            dyn_layouts: HashMap::new(),
            vtables: RefCell::new(Vec::new()),
            vtable_names: RefCell::new(HashSet::new()),
        };

        // `Option` / `Result` 已迁到 std::option / std::result，
        // 作为普通泛型枚举随标准库 HIR 项在此注册。

        // trait 侧关联类型默认值（`type Item = ...;`），impl 省略绑定时可回退使用。
        for item in &hir.items {
            if let HirItem::Trait(t) = item {
                let mut defaults = HashMap::new();
                for (an, def, _bounds) in &t.assoc_types {
                    if let Some(h) = def {
                        defaults.insert(an.clone(), h.clone());
                    }
                }
                if !defaults.is_empty() {
                    ctx.trait_assoc_defaults.insert(t.name.clone(), defaults);
                }
            }
        }

        // dyn trait 的 vtable 槽位布局（声明顺序 + 超 trait 深度优先，去重）。
        let mut trait_decls: HashMap<String, &HirTrait> = HashMap::new();
        for item in &hir.items {
            if let HirItem::Trait(t) = item {
                trait_decls.insert(t.name.clone(), t);
            }
        }
        for t in trait_decls.values() {
            let mut slots = Vec::new();
            let mut visited = HashSet::new();
            collect_dyn_slots(&t.name, &trait_decls, &mut visited, &mut slots);
            ctx.dyn_layouts.insert(t.name.clone(), slots);
        }

        for item in &hir.items {
            if let HirItem::Impl(im) = item {
                let mut assoc: HashMap<String, HType> = im
                    .trait_name
                    .as_ref()
                    .and_then(|tn| ctx.trait_assoc_defaults.get(tn).cloned())
                    .unwrap_or_default();
                for (k, v) in &im.assoc_types {
                    assoc.insert(k.clone(), v.clone());
                }
                if !assoc.is_empty() {
                    ctx.impl_assocs
                        .entry(im.target.clone())
                        .or_default()
                        .push(ImplAssocEntry {
                            trait_name: im.trait_name.clone(),
                            generics: im.generics.clone(),
                            assoc,
                        });
                }
            }
        }
        for item in &hir.items {
            match item {
                HirItem::Struct(s) => {
                    ctx.structs.insert(
                        s.name.clone(),
                        StructDecl {
                            generics: s.generics.clone(),
                            fields: s.fields.clone(),
                        },
                    );
                }
                HirItem::Enum(e) => {
                    let variants = e
                        .variants
                        .iter()
                        .map(|v| VariantDeclM {
                            name: v.name.clone(),
                            tuple_fields: v.fields.clone(),
                            named_fields: v.named_fields.clone(),
                        })
                        .collect();
                    ctx.add_enum_decl(
                        &e.name,
                        EnumDeclM { generics: e.generics.clone(), variants },
                    );
                }
                _ => {}
            }
        }

        // extern "C" 外部函数声明
        for item in &hir.items {
            if let HirItem::Extern(e) = item {
                let params = e
                    .params
                    .iter()
                    .map(|h| ctx.resolve_htype(h, &HashMap::new()))
                    .collect::<Vec<_>>();
                let mut param_mirs = Vec::with_capacity(params.len());
                for t in &params {
                    param_mirs.push(ctx.mir_ty(t, e.span)?);
                }
                let ret_ty = match &e.ret {
                    Some(h) => ctx.resolve_htype(h, &HashMap::new()),
                    None => Ty::unit(),
                };
                let ret = ctx.mir_ty(&ret_ty, e.span)?;
                ctx.extern_fns.insert(
                    e.name.clone(),
                    ExternSig {
                        symbol: e.symbol.clone(),
                        params: param_mirs,
                        ret,
                        param_tys: params,
                    },
                );
            }
        }

        // 非泛型函数预生成签名；泛型函数留待调用点单态化。
        for item in &hir.items {
            if let HirItem::Function(f) = item {
                if !f.generics.is_empty() {
                    ctx.generic_fns.insert(f.name.clone());
                    continue;
                }
                let cf = *ctx.checked_by_name.get(&f.name).ok_or_else(|| {
                    err(format!("内部错误：函数 `{}` 缺少类型检查结果", f.name), f.span)
                })?;
                let mut params = Vec::with_capacity(cf.params.len());
                for t in &cf.params {
                    params.push(ctx.mir_ty(t, f.span)?);
                }
                let ret = ctx.mir_ty(&cf.ret, f.span)?;
                ctx.sigs.borrow_mut().insert(
                    f.name.clone(),
                    FnSig {
                        params,
                        ret,
                        param_tys: cf.params.clone(),
                    },
                );
            }
        }
        Ok(ctx)
    }

    fn lookup_sig(&self, name: &str) -> Option<FnSig> {
        self.sigs.borrow().get(name).cloned()
    }

    /// 取得泛型函数的单态化实例：不存在时生成签名并递归降级函数体。
    /// 用 `RefCell` 缓存（先登记签名再降级函数体，递归调用同一实例会直接命中缓存）。
    fn ensure_instance(
        &self,
        name: &str,
        type_args: Vec<Ty>,
        span: Span,
    ) -> MResult<(String, FnSig)> {
        let extra = if self.functions.contains_key(name) {
            None
        } else {
            self.extra_hir.borrow().get(name).cloned()
        };
        let f: &HirFunction = match self.functions.get(name) {
            Some(f) => *f,
            None => extra
                .as_ref()
                .ok_or_else(|| err(format!("未知泛型函数 `{}`", name), span))?,
        };
        if type_args.len() != f.generics.len() {
            return Err(err(
                format!(
                    "泛型函数 `{}` 类型实参个数不匹配：期待 {}，实际 {}",
                    name,
                    f.generics.len(),
                    type_args.len()
                ),
                span,
            ));
        }
        let inst_name = if type_args.is_empty() {
            name.to_string()
        } else {
            format!("{}__mono__{}", name, mangle_type_args(&type_args, span)?)
        };
        if let Some(sig) = self.sigs.borrow().get(&inst_name).cloned() {
            return Ok((inst_name, sig));
        }
        let cf: CheckedFunction = if let Some(c) = self.checked_by_name.get(name) {
            (*c).clone()
        } else {
            self.extra_checked.borrow().get(name).cloned().ok_or_else(|| {
                err(format!("内部错误：函数 `{}` 缺少类型检查结果", name), span)
            })?
        };
        let mut params = Vec::with_capacity(cf.params.len());
        let mut param_tys = Vec::with_capacity(cf.params.len());
        for t in &cf.params {
            let ct = subst_rigid(t, &type_args);
            let ct = self.resolve_projections(&ct, &f.generics, &type_args, &f.bounds);
            params.push(self.mir_ty(&ct, span)?);
            param_tys.push(ct);
        }
        let ret_ty = subst_rigid(&cf.ret, &type_args);
        let ret_ty = self.resolve_projections(&ret_ty, &f.generics, &type_args, &f.bounds);
        let ret = self.mir_ty(&ret_ty, span)?;
        let sig = FnSig { params, ret, param_tys };
        self.sigs.borrow_mut().insert(inst_name.clone(), sig.clone());

        // 先登记签名再降级函数体：递归调用同一实例时直接命中缓存。
        let func = lower_function_instance(
            &f,
            &cf,
            self,
            inst_name.clone(),
            Some(type_args),
        )?;
        self.bodies.borrow_mut().push(func);
        Ok((inst_name, sig))
    }

    /// 取得 `(具体类型, trait)` 的静态 vtable 符号名；首次请求时生成各槽位的函数实例。
    /// 递归场景（方法体内部再次强制到同一 dyn trait）先登记符号名，避免重复建表。
    fn vtable_for(&self, concrete: &Ty, trait_name: &str, span: Span) -> MResult<String> {
        let slots = self.dyn_layouts.get(trait_name).cloned().ok_or_else(|| {
            err(format!("未知 trait `{}`（无法生成 dyn vtable）", trait_name), span)
        })?;
        let sym = format!(
            "konlina_vtable_{}__{}",
            sanitize_symbol(trait_name),
            mangle_ty(concrete, span)?
        );
        if self.vtable_names.borrow().contains(&sym) {
            return Ok(sym);
        }
        self.vtable_names.borrow_mut().insert(sym.clone());
        let (target_name, type_args) = match concrete {
            Ty::Con(n) => (n.clone(), Vec::new()),
            Ty::App(n, args) => (n.clone(), args.clone()),
            _ => {
                return Err(err(
                    format!("无法为类型 {:?} 生成 dyn vtable", concrete),
                    span,
                ))
            }
        };
        let mut funcs = Vec::with_capacity(slots.len());
        for slot in &slots {
            let fn_name = format!("{}::{}", target_name, slot.method);
            let inst = if self.generic_fns.contains(&fn_name) {
                let arity = self
                    .functions
                    .get(&fn_name)
                    .map(|f| f.generics.len())
                    .ok_or_else(|| {
                        err(
                            format!(
                                "trait 方法 `{}` 在类型 `{}` 上缺少实现",
                                slot.method, target_name
                            ),
                            span,
                        )
                    })?;
                if arity != type_args.len() {
                    return Err(err(
                        format!(
                            "trait 方法 `{}` 的泛型实参个数不匹配（期待 {}，实际 {}）",
                            fn_name,
                            arity,
                            type_args.len()
                        ),
                        span,
                    ));
                }
                let (inst_name, _sig) =
                    self.ensure_instance(&fn_name, type_args.clone(), span)?;
                inst_name
            } else if self.functions.contains_key(&fn_name) {
                fn_name
            } else {
                return Err(err(
                    format!(
                        "trait 方法 `{}` 在类型 `{}` 上缺少实现函数 `{}`",
                        slot.method, target_name, fn_name
                    ),
                    span,
                ));
            };
            funcs.push(inst);
        }
        self.vtables.borrow_mut().push(MirVtable { name: sym.clone(), funcs });
        Ok(sym)
    }

    fn add_enum_decl(&mut self, name: &str, decl: EnumDeclM) {
        for (tag, v) in decl.variants.iter().enumerate() {
            let key = format!("{}::{}", name, v.name);
            self.variants.insert(
                key,
                VariantRef {
                    enum_name: name.to_string(),
                    tag,
                    tuple_fields: v.tuple_fields.clone(),
                    named_fields: v.named_fields.clone(),
                },
            );
        }
        self.enums.insert(name.to_string(), decl);
    }

    fn con_mir_ty(&self, name: &str, span: Span) -> MResult<MirTy> {
        match name {
            "i8" => Ok(MirTy::I8),
            "i16" => Ok(MirTy::I16),
            "i32" => Ok(MirTy::I32),
            "i64" => Ok(MirTy::I64),
            "u8" => Ok(MirTy::U8),
            "u16" => Ok(MirTy::U16),
            "u32" => Ok(MirTy::U32),
            "u64" => Ok(MirTy::U64),
            "f32" | "f64" => Ok(MirTy::F64),
            "bool" => Ok(MirTy::Bool),
            "char" => Ok(MirTy::Char),
            "Unit" | "Never" => Ok(MirTy::Unit),
            "String" => Ok(MirTy::Str),
            n if self.structs.contains_key(n) => Ok(MirTy::Struct),
            n if self.enums.contains_key(n) => Ok(MirTy::Enum),
            other => Err(err(
                format!("代码生成尚不支持类型 `{}`", other),
                span,
            )),
        }
    }

    /// 语义类型 → 后端机器类型。
    fn mir_ty(&self, ty: &Ty, span: Span) -> MResult<MirTy> {
        match ty {
            Ty::Constrained(inner, _) => self.mir_ty(inner, span),
            Ty::Ptr(_, _) => Ok(MirTy::I64),
            Ty::Ref(inner) => {
                let m = self.mir_ty(inner, span)?;
                // 复合引用就是对象指针本身；标量引用（目前仅来自按引用捕获的 cell）为机器指针。
                if is_composite_mir(m) { Ok(m) } else { Ok(MirTy::I64) }
            }
            Ty::Con(name) => self.con_mir_ty(name, span),
            Ty::App(name, _args) => match name.as_str() {
                "List" => Ok(MirTy::List),
                n if self.structs.contains_key(n) => Ok(MirTy::Struct),
                n if self.enums.contains_key(n) => Ok(MirTy::Enum),
                other => Err(err(
                    format!("代码生成尚不支持类型 `{}`", other),
                    span,
                )),
            },
            Ty::Tuple(elems) => {
                if elems.is_empty() {
                    Ok(MirTy::Unit)
                } else {
                    Ok(MirTy::Tuple)
                }
            }
            Ty::Never => Ok(MirTy::Unit),
            Ty::Var(v) => Err(err(
                format!("无法确定表达式类型（未求解的类型变量 ?{}）", v),
                span,
            )),
            Ty::Rigid(v) => Err(err(
                format!("代码生成不支持未单态化的泛型参数（?{}）", v),
                span,
            )),
            Ty::Fun(..) => Ok(MirTy::Fn),
            // `&dyn Trait` 机器层是指向 16 字节 `(data, vtable)` GC cell 的指针。
            Ty::Dyn { .. } => Ok(MirTy::I64),
            Ty::Error => Err(err("内部错误：类型检查失败的表达式进入代码生成", span)),
        }
    }

    /// 把源码位置上的 `HType` 解析为语义 `Ty`（用具体泛型实参替换类型参数）。
    fn resolve_htype(&self, h: &HType, vars: &HashMap<String, Ty>) -> Ty {
        match h {
            HType::Named { path, args } => {
                let name = path.join("::");
                if args.is_empty() {
                    if let Some(t) = vars.get(&name) {
                        return t.clone();
                    }
                    // 泛型参数上的关联类型投影（`I::Item`）：与 typeck 一致编码为
                    // `__proj__Item(I 的实际类型)`，由 resolve_projections 继续归约。
                    if path.len() >= 2 {
                        if let Some(root_ty) = vars.get(&path[0]) {
                            let assoc = path[1..].join("::");
                            return Ty::App(
                                format!("__proj__{}", assoc),
                                vec![root_ty.clone()],
                            );
                        }
                    }
                }
                let args: Vec<Ty> = args
                    .iter()
                    .map(|a| self.resolve_htype(a, vars))
                    .collect();
                match name.as_str() {
                    "i8" | "i16" | "i32" | "i64" | "u8" | "u16" | "u32" | "u64" | "f32"
                    | "f64" | "bool" | "char" | "String" | "Unit" => Ty::Con(name),
                    _ => Ty::App(name, args),
                }
            }
            HType::Ref(inner) => Ty::Ref(Box::new(self.resolve_htype(inner, vars))),
            HType::Dyn { trait_name, bindings } => Ty::Dyn {
                trait_name: trait_name.clone(),
                bindings: bindings
                    .iter()
                    .map(|(n, h)| (n.clone(), self.resolve_htype(h, vars)))
                    .collect(),
            },
            HType::Ptr { mutable, inner } => Ty::Ptr(
                Box::new(self.resolve_htype(inner, vars)),
                *mutable,
            ),
            HType::Tuple(elems) => {
                Ty::Tuple(elems.iter().map(|e| self.resolve_htype(e, vars)).collect())
            }
            HType::Slice(inner) | HType::Array(inner) => {
                Ty::App("List".into(), vec![self.resolve_htype(inner, vars)])
            }
            HType::Fn { params, ret } => Ty::Fun(
                params.iter().map(|p| self.resolve_htype(p, vars)).collect(),
                Box::new(self.resolve_htype(ret, vars)),
            ),
            HType::Never => Ty::Never,
            HType::Infer => Ty::Error,
            HType::Var(name) => vars
                .get(name)
                .cloned()
                .unwrap_or(Ty::Var(0)),
        }
    }

    /// 解析关联类型投影：把 `T::Item`（T 为泛型参数）或 `C::Item`（具体 impl 目标）
    /// 按当前单态化实参替换成 impl 中绑定的具体类型。
    fn resolve_projections(
        &self,
        ty: &Ty,
        gen_names: &[String],
        gen_args: &[Ty],
        bounds: &[Vec<String>],
    ) -> Ty {
        match ty {
            Ty::App(name, args) => {
                let new_args: Vec<Ty> = args
                    .iter()
                    .map(|a| self.resolve_projections(a, gen_names, gen_args, bounds))
                    .collect();
                if let Some(assoc) = name.strip_prefix("__proj__") {
                    if new_args.len() == 1 {
                        if let Some(t) =
                            self.lookup_assoc(&new_args[0], assoc, &[], gen_names, gen_args, bounds)
                        {
                            return t;
                        }
                    }
                }
                if new_args.is_empty() {
                    if let Some((root, assoc)) = name.rsplit_once("::") {
                        if let Some(idx) = gen_names.iter().position(|g| g == root) {
                            if let Some(concrete) = gen_args.get(idx) {
                                let bnds: &[String] =
                                    bounds.get(idx).map(|v| v.as_slice()).unwrap_or(&[]);
                                if let Some(t) = self.lookup_assoc(
                                    concrete, assoc, bnds, gen_names, gen_args, bounds,
                                ) {
                                    return t;
                                }
                            }
                        } else if let Some(t) = self.lookup_assoc(
                            &Ty::App(root.to_string(), Vec::new()),
                            assoc,
                            &[],
                            gen_names,
                            gen_args,
                            bounds,
                        ) {
                            return t;
                        }
                    }
                }
                Ty::App(name.clone(), new_args)
            }
            Ty::Con(_) | Ty::Var(_) | Ty::Rigid(_) | Ty::Never | Ty::Error => ty.clone(),
            Ty::Dyn { trait_name, bindings } => Ty::Dyn {
                trait_name: trait_name.clone(),
                bindings: bindings
                    .iter()
                    .map(|(n, t)| {
                        (
                            n.clone(),
                            self.resolve_projections(t, gen_names, gen_args, bounds),
                        )
                    })
                    .collect(),
            },
            Ty::Tuple(es) => Ty::Tuple(
                es.iter()
                    .map(|e| self.resolve_projections(e, gen_names, gen_args, bounds))
                    .collect(),
            ),
            Ty::Fun(ps, r) => Ty::Fun(
                ps.iter()
                    .map(|p| self.resolve_projections(p, gen_names, gen_args, bounds))
                    .collect(),
                Box::new(self.resolve_projections(r, gen_names, gen_args, bounds)),
            ),
            Ty::Ref(inner) => Ty::Ref(Box::new(
                self.resolve_projections(inner, gen_names, gen_args, bounds),
            )),
            Ty::Ptr(inner, m) => Ty::Ptr(
                Box::new(self.resolve_projections(inner, gen_names, gen_args, bounds)),
                *m,
            ),
            Ty::Constrained(inner, b) => Ty::Constrained(
                Box::new(self.resolve_projections(inner, gen_names, gen_args, bounds)),
                b.clone(),
            ),
        }
    }

    fn lookup_assoc(
        &self,
        concrete: &Ty,
        assoc: &str,
        bound_names: &[String],
        gen_names: &[String],
        gen_args: &[Ty],
        bounds: &[Vec<String>],
    ) -> Option<Ty> {
        let base = strip_refs_ty(concrete);
        // `dyn Trait<Item = T>`：投影取绑定类型；未绑定时回退 trait 关联类型默认值。
        if let Ty::Dyn { trait_name, bindings } = &base {
            if let Some((_, t)) = bindings.iter().find(|(n, _)| n == assoc) {
                return Some(t.clone());
            }
            if let Some(defaults) = self.trait_assoc_defaults.get(trait_name) {
                if let Some(h) = defaults.get(assoc) {
                    let mut vars: HashMap<String, Ty> = HashMap::new();
                    vars.insert("Self".into(), base.clone());
                    return Some(self.resolve_htype(h, &vars));
                }
            }
            return None;
        }
        let (target, args) = match &base {
            Ty::App(n, a) => (n.as_str(), a.clone()),
            Ty::Con(n) => (n.as_str(), Vec::new()),
            _ => return None,
        };
        let entries = self.impl_assocs.get(target)?;
        let trait_matches = |e: &ImplAssocEntry| -> bool {
            let Some(tn) = &e.trait_name else { return false };
            if bound_names.is_empty() {
                return true;
            }
            bound_names.iter().any(|b| {
                b == tn
                    || tn.rsplit("::").next() == Some(b.as_str())
                    || b.rsplit("::").next() == Some(tn.as_str())
            })
        };
        let entry = entries
            .iter()
            .find(|e| e.assoc.contains_key(assoc) && trait_matches(e))
            .or_else(|| entries.iter().find(|e| e.assoc.contains_key(assoc)))?;
        let ht = entry.assoc.get(assoc)?;
        let mut vars: HashMap<String, Ty> = entry
            .generics
            .iter()
            .cloned()
            .zip(args.iter().cloned())
            .collect();
        // trait 侧默认值可能引用 `Self`，映射到具体目标类型。
        vars.insert("Self".into(), Ty::App(target.to_string(), args.clone()));
        let resolved = self.resolve_htype(ht, &vars);
        Some(self.resolve_projections(&resolved, gen_names, gen_args, bounds))
    }

    fn enum_concrete_args(
        &self,
        enum_name: &str,
        generics: &[String],
        ty: &Ty,
        span: Span,
    ) -> MResult<Vec<Ty>> {
        match strip_refs_ty(ty) {
            Ty::App(n, args) if n == enum_name => {
                if args.len() != generics.len() {
                    return Err(err(
                        format!(
                            "枚举 `{}` 泛型实参个数不匹配：期待 {}，实际 {}",
                            enum_name,
                            generics.len(),
                            args.len()
                        ),
                        span,
                    ));
                }
                Ok(args.clone())
            }
            Ty::Con(n) if n == enum_name && generics.is_empty() => Ok(Vec::new()),
            _ => Err(err(
                format!("期望枚举类型 `{}`", enum_name),
                span,
            )),
        }
    }

    /// 解析变体的具体字段类型（tuple_fields, named_fields）。
    fn variant_concrete(
        &self,
        vref: &VariantRef,
        scrut_ty: &Ty,
        span: Span,
    ) -> MResult<(Vec<Ty>, Vec<(String, Ty)>)> {
        let decl = self
            .enums
            .get(&vref.enum_name)
            .ok_or_else(|| err(format!("未知枚举 `{}`", vref.enum_name), span))?;
        let args = self.enum_concrete_args(&vref.enum_name, &decl.generics, scrut_ty, span)?;
        let vars = generics_map(&decl.generics, &args, span)?;
        let tuple_fields = vref
            .tuple_fields
            .iter()
            .map(|h| self.resolve_htype(h, &vars))
            .collect();
        let named_fields = vref
            .named_fields
            .iter()
            .map(|(n, h)| (n.clone(), self.resolve_htype(h, &vars)))
            .collect();
        Ok((tuple_fields, named_fields))
    }

    fn struct_field(
        &self,
        struct_name: &str,
        field: &str,
        args: &[Ty],
        span: Span,
    ) -> MResult<(usize, Ty)> {
        let decl = self
            .structs
            .get(struct_name)
            .ok_or_else(|| err(format!("未知结构体 `{}`", struct_name), span))?;
        let idx = decl
            .fields
            .iter()
            .position(|(n, _)| n == field)
            .ok_or_else(|| {
                err(
                    format!("结构体 `{}` 没有字段 `{}`", struct_name, field),
                    span,
                )
            })?;
        let vars = generics_map(&decl.generics, args, span)?;
        let fty = self.resolve_htype(&decl.fields[idx].1, &vars);
        Ok((idx, fty))
    }

    /// 元组字段下标解析：`t.0` 的字段名是数字，越界/非数字报错。
    fn tuple_field(&self, elems: &[Ty], name: &str, span: Span) -> MResult<(usize, Ty)> {
        let idx = name
            .parse::<usize>()
            .map_err(|_| err(format!("元组没有字段 `{}`", name), span))?;
        let fty = elems.get(idx).cloned().ok_or_else(|| {
            err(
                format!("元组索引 `{}` 超出范围（元组有 {} 个元素）", idx, elems.len()),
                span,
            )
        })?;
        Ok((idx, fty))
    }
}

/// 把整个程序降级为 MIR：非泛型函数全部生成，泛型函数在调用点按具体类型单态化生成。
pub fn lower_module(hir: &HirProgram, checked: &CheckedProgram) -> MResult<MirModule> {
    let ctx = ModuleCtx::new(hir, checked)?;
    let mut functions = Vec::new();
    for item in &hir.items {
        if let HirItem::Function(f) = item {
            if !f.generics.is_empty() {
                continue;
            }
            // `Self` 约束不满足的合成默认方法（如未实现 Clone 的迭代器的 `cycle`）不生成代码。
            if checked.skipped_fns.contains(&f.name) {
                continue;
            }
            let cf: &CheckedFunction = *ctx.checked_by_name.get(&f.name).ok_or_else(|| {
                err(format!("内部错误：函数 `{}` 缺少类型检查结果", f.name), f.span)
            })?;
            functions.push(lower_function_instance(
                f,
                cf,
                &ctx,
                f.name.clone(),
                None,
            )?);
        }
    }
    // 降级期间按需生成的泛型单态化实例
    functions.extend(ctx.bodies.borrow_mut().drain(..));

    // 只把实际调用到的外部符号交给后端导入（按符号名去重、排序保证确定性）
    let mut keys: Vec<String> = ctx.used_externs.borrow().iter().cloned().collect();
    keys.sort();
    let mut externs = Vec::new();
    let mut seen_symbols: HashSet<String> = HashSet::new();
    for key in keys {
        if let Some(e) = ctx.extern_fns.get(&key) {
            if seen_symbols.insert(e.symbol.clone()) {
                externs.push(MirExtern {
                    symbol: e.symbol.clone(),
                    params: e.params.clone(),
                    ret: e.ret,
                });
            }
        }
    }
    let vtables = ctx.vtables.borrow().clone();
    Ok(MirModule {
        functions,
        externs,
        vtables,
    })
}

struct LoopCtx {
    break_block: BlockId,
    continue_block: BlockId,
    used_break: bool,
}

struct FnLower<'a> {
    ctx: &'a ModuleCtx<'a>,
    locals: Vec<MirLocal>,
    blocks: Vec<MirBlock>,
    cur: Option<BlockId>,
    bind_map: HashMap<u32, LocalId>,
    /// 通过 `&T` 共享引用访问（或曾被取引用）的局部变量：写入时不克隆。
    alias_locals: HashSet<LocalId>,
    /// 函数体内被 `&x` 取过引用的绑定 id（预先扫描）。
    borrowed_binds: HashSet<u32>,
    /// 当前正在降级的泛型实例的类型实参（用于替换标注中的 `Rigid(i)`）。
    generic_args: Option<Vec<Ty>>,
    loops: Vec<LoopCtx>,
    /// 所属函数的规范模板名（闭包函数命名前缀）。
    fn_name: String,
    /// 所属函数模板的泛型参数名与约束（闭包函数继承）。
    owner_generics: Vec<String>,
    owner_bounds: Vec<Vec<String>>,
}

impl<'a> FnLower<'a> {
    // ------------------------------------------------------------------
    // 结构体辅助
    // ------------------------------------------------------------------

    fn new_block(&mut self) -> BlockId {
        let id = self.blocks.len() as BlockId;
        self.blocks.push(MirBlock { stmts: Vec::new(), term: MirTerminator::Unreachable });
        id
    }

    fn new_local(&mut self, name: &str, ty: MirTy) -> LocalId {
        let id = self.locals.len() as LocalId;
        self.locals.push(MirLocal { name: name.to_string(), ty });
        id
    }

    fn temp(&mut self, ty: MirTy) -> LocalId {
        self.new_local("_tmp", ty)
    }

    fn emit_stmt(&mut self, stmt: MirStmt) {
        if let Some(b) = self.cur {
            self.blocks[b as usize].stmts.push(stmt);
        }
    }

    fn emit_term(&mut self, term: MirTerminator) {
        if let Some(b) = self.cur.take() {
            self.blocks[b as usize].term = term;
        }
    }

    /// 把类型检查阶段的类型具体化：替换 Rigid 泛型并解析关联类型投影（`T::Item`）。
    fn concrete_ty(&self, raw: &Ty) -> Ty {
        let t = subst_opt(raw, &self.generic_args);
        let args = self.generic_args.clone().unwrap_or_default();
        let t = self
            .ctx
            .resolve_projections(&t, &self.owner_generics, &args, &self.owner_bounds);
        strip_constrained(&t)
    }

    fn expr_ty(&self, e: &HirExpr) -> MResult<Ty> {
        let raw = self
            .ctx
            .checked
            .expr_types
            .get(&e.id)
            .cloned()
            .ok_or_else(|| err("内部错误：表达式缺少类型标注", e.span))?;
        Ok(self.concrete_ty(&raw))
    }

    fn bind_ty(&self, id: u32, span: Span) -> MResult<Ty> {
        let raw = self
            .ctx
            .checked
            .bind_types
            .get(&id)
            .cloned()
            .ok_or_else(|| err("内部错误：绑定缺少类型标注", span))?;
        Ok(self.concrete_ty(&raw))
    }

    fn lookup_local(&self, id: u32, span: Span) -> MResult<LocalId> {
        self.bind_map
            .get(&id)
            .copied()
            .ok_or_else(|| err("内部错误：局部变量未分配 MIR 槽位", span))
    }

    fn field_get(&mut self, base: &MirOperand, ty: MirTy, offset: u32) -> MirOperand {
        if ty == MirTy::Unit {
            return MirOperand::Const(MirConst::Unit);
        }
        let d = self.temp(ty);
        self.emit_stmt(MirStmt::Assign {
            dest: d,
            value: MirRvalue::FieldGet {
                base: base.clone(),
                ty,
                offset,
            },
        });
        MirOperand::Copy(d)
    }

    fn emit_alloc(
        &mut self,
        kind: i64,
        aux: i64,
        fields: Vec<(MirTy, MirOperand)>,
        result_ty: MirTy,
    ) -> LocalId {
        let d = self.temp(result_ty);
        self.emit_stmt(MirStmt::Assign {
            dest: d,
            value: MirRvalue::Alloc { kind, aux, fields },
        });
        d
    }

    fn raw_call(&mut self, func: &str, args: Vec<MirOperand>, ret: Option<MirTy>) -> MirOperand {
        match ret {
            Some(rt) => {
                let d = self.temp(rt);
                self.emit_stmt(MirStmt::Assign {
                    dest: d,
                    value: MirRvalue::Call { func: func.to_string(), args },
                });
                MirOperand::Copy(d)
            }
            None => {
                self.emit_stmt(MirStmt::Call { func: func.to_string(), args });
                MirOperand::Const(MirConst::Unit)
            }
        }
    }

    fn finish_call(&mut self, func: &str, sig: &FnSig, args: Vec<MirOperand>) -> MirOperand {
        if sig.ret == MirTy::Unit {
            self.emit_stmt(MirStmt::Call { func: func.to_string(), args });
            MirOperand::Const(MirConst::Unit)
        } else {
            let d = self.temp(sig.ret);
            self.emit_stmt(MirStmt::Assign {
                dest: d,
                value: MirRvalue::Call { func: func.to_string(), args },
            });
            MirOperand::Copy(d)
        }
    }

    /// 值语义拷贝：从「被借用的别名局部」按值复制复合对象时立即克隆，避免别名原地写入波及副本。
    fn maybe_clone_copy(
        &mut self,
        op: MirOperand,
        mir: MirTy,
        src_expr: &HirExpr,
        dest_ty: &Ty,
    ) -> MResult<MirOperand> {
        if matches!(dest_ty, Ty::Ref(_)) || !is_composite_mir(mir) {
            return Ok(op);
        }
        if let HirExprKind::Var(Resolved::Local(id)) = &src_expr.kind {
            if let Some(lid) = self.bind_map.get(id).copied() {
                if self.alias_locals.contains(&lid) {
                    return Ok(self.raw_call("konlina_rt_cow_clone", vec![op], Some(mir)));
                }
            }
        }
        Ok(op)
    }

    fn is_boxed(&self, id: u32) -> bool {
        self.ctx.boxed_binds.contains(&id)
    }

    /// 读取绑定：被闭包可变捕获的绑定实际存的是 cell 指针，需经 cell 取值。
    fn read_bind(&mut self, id: u32, span: Span) -> MResult<MirOperand> {
        let lid = self.lookup_local(id, span)?;
        if !self.is_boxed(id) {
            return Ok(MirOperand::Copy(lid));
        }
        let ty = self.bind_ty(id, span)?;
        let (mty, size, signed) = self.ctx.ptr_load_info(&ty, span)?;
        let d = self.temp(mty);
        self.emit_stmt(MirStmt::Assign {
            dest: d,
            value: MirRvalue::Load { ptr: MirOperand::Copy(lid), size, signed },
        });
        Ok(MirOperand::Copy(d))
    }

    /// 写入绑定：boxed 绑定写进 cell 而不是覆盖局部槽位。
    fn write_bind(&mut self, id: u32, value: MirOperand, span: Span) -> MResult<()> {
        let lid = self.lookup_local(id, span)?;
        if !self.is_boxed(id) {
            self.emit_stmt(MirStmt::Assign {
                dest: lid,
                value: MirRvalue::Use(value),
            });
            return Ok(());
        }
        let ty = self.bind_ty(id, span)?;
        let (mty, size) = self.ctx.ptr_store_info(&ty, span)?;
        self.emit_stmt(MirStmt::PtrSet {
            ptr: MirOperand::Copy(lid),
            size,
            ty: mty,
            value,
        });
        Ok(())
    }

    /// 取得绑定对应的对象槽位：boxed 绑定先经 cell 读出对象指针并标记为共享别名。
    fn bind_slot(&mut self, id: u32, span: Span) -> MResult<LocalId> {
        let lid = self.lookup_local(id, span)?;
        if !self.is_boxed(id) {
            return Ok(lid);
        }
        let op = self.read_bind(id, span)?;
        let MirOperand::Copy(obj) = op else {
            return Err(err("内部错误：boxed 复合绑定未读出指针", span));
        };
        self.alias_locals.insert(obj);
        Ok(obj)
    }

    /// 把值装进 GC 堆上的单槽 cell，返回 cell 指针局部。
    fn box_value(&mut self, value: MirOperand, ty: &Ty, span: Span) -> MResult<LocalId> {
        let cell = self.raw_call(
            "konlina_rt_raw_alloc_traced",
            vec![MirOperand::Const(MirConst::Int(8))],
            Some(MirTy::I64),
        );
        let cell_lid = match cell {
            MirOperand::Copy(l) => l,
            _ => return Err(err("内部错误：cell 分配未返回指针", span)),
        };
        let (mty, size) = self.ctx.ptr_store_info(ty, span)?;
        self.emit_stmt(MirStmt::PtrSet {
            ptr: MirOperand::Copy(cell_lid),
            size,
            ty: mty,
            value,
        });
        Ok(cell_lid)
    }

    fn lower_one_arg(
        &mut self,
        arg: &HirExpr,
        pty: &Ty,
        pm: MirTy,
    ) -> MResult<Option<MirOperand>> {
        let op = self.lower_expr(arg)?;
        let op = self.maybe_clone_copy(op, pm, arg, pty)?;
        if pm == MirTy::Unit {
            Ok(None)
        } else {
            Ok(Some(op))
        }
    }

    // ------------------------------------------------------------------
    // 表达式降级
    // ------------------------------------------------------------------

    fn lower_expr(&mut self, e: &HirExpr) -> MResult<MirOperand> {
        // 已终止块之后的代码不可达，直接跳过（也避免为死代码报不支持）。
        if self.cur.is_none() {
            return Ok(MirOperand::Const(MirConst::Unit));
        }
        // `&Concrete → &dyn Trait` 强制：在原值外包一层 `(data, vtable)` cell。
        if let Some((raw_concrete, trait_name)) =
            self.ctx.checked.dyn_coerces.get(&e.id).cloned()
        {
            return self.lower_dyn_coerce(e, &raw_concrete, &trait_name);
        }
        self.lower_expr_inner(e)
    }

    /// 把已降级的 `&Concrete` 值包装成 `&dyn Trait`：分配两槽 GC 对象
    /// `[data, vtable]`（kind=7 元组对象，偏移 16/24，GC 追踪两槽）。
    fn lower_dyn_coerce(
        &mut self,
        e: &HirExpr,
        raw_concrete: &Ty,
        trait_name: &str,
    ) -> MResult<MirOperand> {
        let span = e.span;
        let concrete = self.concrete_ty(raw_concrete);
        let data = self.lower_expr_inner(e)?;
        let vt_name = self.ctx.vtable_for(&concrete, trait_name, span)?;
        let vt = self.temp(MirTy::I64);
        self.emit_stmt(MirStmt::Assign {
            dest: vt,
            value: MirRvalue::VtableAddr { vtable: vt_name },
        });
        let d = self.emit_alloc(
            7,
            0,
            vec![(MirTy::I64, data), (MirTy::I64, MirOperand::Copy(vt))],
            MirTy::Tuple,
        );
        Ok(MirOperand::Copy(d))
    }

    fn lower_expr_inner(&mut self, e: &HirExpr) -> MResult<MirOperand> {
        let span = e.span;
        match &e.kind {
            HirExprKind::Error => Err(err("内部错误：类型检查失败的表达式进入代码生成", span)),

            HirExprKind::Lit(lit) => {
                if let Literal::Str(s) = lit {
                    // 字符串字面量在运行时分配为 String 堆对象（GC 管理）
                    let d = self.temp(MirTy::Str);
                    self.emit_stmt(MirStmt::Assign {
                        dest: d,
                        value: MirRvalue::StrLit { value: s.clone() },
                    });
                    return Ok(MirOperand::Copy(d));
                }
                Ok(MirOperand::Const(match lit {
                    Literal::Int(v) => MirConst::Int(*v),
                    Literal::Float(v) => MirConst::Float(*v),
                    Literal::Bool(b) => MirConst::Bool(*b),
                    Literal::Char(c) => MirConst::Char(*c),
                    Literal::Str(_) => unreachable!("handled above"),
                }))
            }

            HirExprKind::Var(Resolved::Local(id)) => self.read_bind(*id, span),

            HirExprKind::Var(Resolved::Global(path)) => {
                let key = path.join("::");
                // 单元枚举变体构造（如 `Shape::Empty`、`None`）
                if let Some(vref) = self.ctx.variants.get(&key).cloned() {
                    if !vref.tuple_fields.is_empty() || !vref.named_fields.is_empty() {
                        return Err(err(
                            format!("枚举变体 `{}` 需要构造参数", key),
                            span,
                        ));
                    }
                    let d = self.emit_alloc(
                        3,
                        vref.tag as i64,
                        vec![(
                            MirTy::I64,
                            MirOperand::Const(MirConst::Int(vref.tag as i64)),
                        )],
                        MirTy::Enum,
                    );
                    return Ok(MirOperand::Copy(d));
                }
                // 具名函数引用：包装为闭包对象（槽 0 = 代码地址），与闭包统一调用约定
                if self.ctx.functions.contains_key(&key)
                    || self.ctx.extra_hir.borrow().contains_key(&key)
                {
                    if self.ctx.generic_fns.contains(&key) {
                        return Err(err(
                            format!("泛型函数 `{}` 需先单态化，暂不能直接作为值引用", key),
                            span,
                        ));
                    }
                    let orig = self
                        .ctx
                        .checked_by_name
                        .get(&key)
                        .copied()
                        .ok_or_else(|| err(format!("具名函数 `{}` 缺少类型检查结果", key), span))?;
                    let ret_ty = orig.ret.clone();
                    return self.make_named_fn_value(&key, path, ret_ty, span);
                }
                Err(err(
                    format!("代码生成暂不支持把全局符号 `{}` 当作值使用", key),
                    span,
                ))
            }

            HirExprKind::GenericFn { target, type_args } => {
                // 显式类型实参的泛型函数值：`max::<i32>`。先按当前实例解析实参并单态化，
                // 再把生成的实例包装成与闭包统一调用约定的函数值。
                let path = match target {
                    Resolved::Global(p) => p.clone(),
                    _ => {
                        return Err(err("代码生成暂不支持该形式的泛型函数引用", span))
                    }
                };
                let name = path.join("::");
                let vars: HashMap<String, Ty> = self
                    .owner_generics
                    .iter()
                    .enumerate()
                    .map(|(i, g)| {
                        let t = match &self.generic_args {
                            Some(args) => {
                                args.get(i).cloned().unwrap_or(Ty::Rigid(i as u32))
                            }
                            None => Ty::Rigid(i as u32),
                        };
                        (g.clone(), t)
                    })
                    .collect();
                let targs: Vec<Ty> = type_args
                    .iter()
                    .map(|ht| self.ctx.resolve_htype(ht, &vars))
                    .collect();
                let (inst_name, _sig) = self.ctx.ensure_instance(&name, targs, span)?;
                let fty = self.expr_ty(e)?;
                let ret_ty = match strip_refs_ty(&fty) {
                    Ty::Fun(_, r) => (**r).clone(),
                    other => {
                        return Err(err(
                            format!("内部错误：泛型函数值类型不是函数类型：{:?}", other),
                            span,
                        ))
                    }
                };
                let inst_path = vec![inst_name.clone()];
                self.make_named_fn_value(&inst_name, &inst_path, ret_ty, span)
            }

            HirExprKind::Var(Resolved::External(path)) => Err(err(
                format!("代码生成暂不支持外部库符号 `{}`", path.join("::")),
                span,
            )),

            HirExprKind::Block(exprs) => {
                let mut last = MirOperand::Const(MirConst::Unit);
                for ex in exprs {
                    last = self.lower_expr(ex)?;
                }
                Ok(last)
            }

            HirExprKind::Let { bind, value, body, .. } => {
                // 沿 `Let` 链迭代降级，避免长函数按语句数递归（HIR 把块展开成右嵌套的 `Let`）。
                let mut cur_bind: &Bind = bind;
                let mut cur_value: &HirExpr = value;
                let mut cur_body: &HirExpr = body;
                loop {
                    let bty = self.bind_ty(cur_bind.id, span)?;
                    let local_ty = self.ctx.mir_ty(&bty, cur_bind.span)?;
                    let op = self.lower_expr(cur_value)?;
                    let op = self.maybe_clone_copy(op, local_ty, cur_value, &bty)?;
                    let lid = if self.is_boxed(cur_bind.id) {
                        self.box_value(op, &bty, cur_bind.span)?
                    } else {
                        let l = self.new_local(&cur_bind.name, local_ty);
                        self.emit_stmt(MirStmt::Assign {
                            dest: l,
                            value: MirRvalue::Use(op),
                        });
                        l
                    };
                    self.bind_map.insert(cur_bind.id, lid);
                    if matches!(bty, Ty::Ref(_)) || self.borrowed_binds.contains(&cur_bind.id) {
                        self.alias_locals.insert(lid);
                    }
                    let next = match &cur_body.kind {
                        HirExprKind::Let { bind, value, body, .. } => {
                            Some((bind, value.as_ref(), body.as_ref()))
                        }
                        _ => None,
                    };
                    match next {
                        Some((b, v, bd)) => {
                            cur_bind = b;
                            cur_value = v;
                            cur_body = bd;
                        }
                        None => return self.lower_expr(cur_body),
                    }
                }
            }

            HirExprKind::If { cond, then, els } => {
                self.lower_if(e, cond, then, els.as_deref())
            }

            HirExprKind::Match { scrutinee, arms } => self.lower_match(e, scrutinee, arms),

            HirExprKind::Binary { op, lhs, rhs } => self.lower_binary(e, op, lhs, rhs),

            HirExprKind::Unary { op, expr: inner } => self.lower_unary(e, op, inner),

            HirExprKind::Call { callee, args } => self.lower_call(e, callee, args),

            HirExprKind::Field { base, name, safe } => {
                if *safe {
                    return Err(err("代码生成暂不支持 `?.` 安全调用", span));
                }
                let bty = self.expr_ty(base)?;
                let bare = strip_refs_ty(&bty).clone();
                let (idx, fty) = match &bare {
                    Ty::App(struct_name, args) if self.ctx.structs.contains_key(struct_name) => {
                        self.ctx.struct_field(struct_name, name, args, span)?
                    }
                    Ty::Tuple(elems) => self.ctx.tuple_field(elems, name, span)?,
                    _ => {
                        return Err(err(
                            format!(
                                "代码生成暂不支持在类型 {:?} 上访问字段 `{}`",
                                bare, name
                            ),
                            span,
                        ))
                    }
                };
                let fm = self.ctx.mir_ty(&fty, span)?;
                let bop = self.lower_expr(base)?;
                Ok(self.field_get(&bop, fm, (16 + idx * 8) as u32))
            }

            HirExprKind::Index { base, index } => {
                let bty = self.expr_ty(base)?;
                let bare = strip_refs_ty(&bty).clone();
                let elem_ty = match &bare {
                    Ty::App(n, a) if n == "List" => {
                        a.first().cloned().unwrap_or(Ty::Error)
                    }
                    _ => {
                        return Err(err(
                            "代码生成只支持对 `List` 使用下标访问",
                            span,
                        ))
                    }
                };
                let em = self.ctx.mir_ty(&elem_ty, span)?;
                let bop = self.lower_expr(base)?;
                let iop = self.lower_expr(index)?;
                if em == MirTy::Unit {
                    return Ok(MirOperand::Const(MirConst::Unit));
                }
                let d = self.temp(em);
                self.emit_stmt(MirStmt::Assign {
                    dest: d,
                    value: MirRvalue::ListGet {
                        base: bop,
                        index: iop,
                        elem_ty: em,
                    },
                });
                Ok(MirOperand::Copy(d))
            }

            HirExprKind::Return(value) => {
                match value {
                    Some(v) => {
                        let op = self.lower_expr(v)?;
                        self.emit_term(MirTerminator::Return(Some(op)));
                    }
                    None => self.emit_term(MirTerminator::Return(None)),
                }
                Ok(MirOperand::Const(MirConst::Unit))
            }

            HirExprKind::Break => self.emit_loop_jump(true, span),
            HirExprKind::Continue => self.emit_loop_jump(false, span),

            HirExprKind::Loop(body) => self.lower_loop(body),

            HirExprKind::Tuple(items) => {
                if items.is_empty() {
                    return Ok(MirOperand::Const(MirConst::Unit));
                }
                let ty = self.expr_ty(e)?;
                let elems = match strip_refs_ty(&ty) {
                    Ty::Tuple(es) => es.clone(),
                    _ => Vec::new(),
                };
                let mut fs = Vec::with_capacity(items.len());
                for (i, it) in items.iter().enumerate() {
                    let ety = elems.get(i).cloned().unwrap_or(Ty::Error);
                    let op = self.lower_expr(it)?;
                    let fm = self.ctx.mir_ty(&ety, it.span)?;
                    fs.push((fm, op));
                }
                // kind=7 对应运行时 `KIND_TUPLE`（可扫描；不能再用 5，5 是 KIND_RAW）。
                let d = self.emit_alloc(7, 0, fs, MirTy::Tuple);
                Ok(MirOperand::Copy(d))
            }

            HirExprKind::Array(items) => {
                let ty = self.expr_ty(e)?;
                let bare = strip_refs_ty(&ty).clone();
                let elem_ty = match &bare {
                    Ty::App(n, a) if n == "List" => {
                        a.first().cloned().unwrap_or(Ty::Error)
                    }
                    _ => Ty::Error,
                };
                let em = if items.is_empty() {
                    MirTy::I64
                } else {
                    self.ctx.mir_ty(&elem_ty, span)?
                };
                let mut fs = Vec::with_capacity(items.len());
                for it in items {
                    let op = self.lower_expr(it)?;
                    fs.push((em, op));
                }
                let d = self.emit_alloc(4, items.len() as i64, fs, MirTy::List);
                Ok(MirOperand::Copy(d))
            }

            HirExprKind::StructLit { path, fields } => self.lower_struct_lit(e, path, fields),

            HirExprKind::Cast { expr: inner, ty: _ } => {
                let from_ty = self.expr_ty(inner)?;
                // 转换目标类型直接取类型检查回填的结果（泛型体内 `as T` 已替换为具体类型）。
                let to_ty = self.expr_ty(e)?;
                let from_mir = self.ctx.mir_ty(&from_ty, inner.span)?;
                let to_mir = self.ctx.mir_ty(&to_ty, span)?;
                let op = self.lower_expr(inner)?;
                // 小整数截断/符号扩展、无符号宽化等都由 codegen 的 Cast 按 MirTy 处理。
                if from_mir == to_mir {
                    return Ok(op);
                }
                // String 值在机器层就是指向 NUL 结尾字节块的指针：与原始指针同为 8 字节字，
                // 允许 `String <-> *T` 位转换（std::string 用它将原始指针包装/拆解为 String）。
                let is_str_word = |m: MirTy| matches!(m, MirTy::I64 | MirTy::Str);
                if is_str_word(from_mir) && is_str_word(to_mir) {
                    return Ok(op);
                }
                if !(is_scalar_mir(from_mir) && is_scalar_mir(to_mir)) {
                    return Err(err(
                        format!("`as` 类型转换暂只支持标量之间的转换：{:?} -> {:?}", from_ty, to_ty),
                        span,
                    ));
                }
                let d = self.temp(to_mir);
                self.emit_stmt(MirStmt::Assign {
                    dest: d,
                    value: MirRvalue::Cast {
                        from: from_mir,
                        to: to_mir,
                        operand: op,
                    },
                });
                Ok(MirOperand::Copy(d))
            }

            HirExprKind::Closure { params, body } => self.lower_closure(e, params, body),
            HirExprKind::Try(_) => Err(err("代码生成暂不支持 `?` 错误传播", span)),
            HirExprKind::Await(_) => Err(err("代码生成暂不支持 `await`", span)),
        }
    }

    fn lower_struct_lit(
        &mut self,
        e: &HirExpr,
        path: &[String],
        fields: &[(String, HirExpr)],
    ) -> MResult<MirOperand> {
        let span = e.span;
        let key = path.join("::");
        let ty = self.expr_ty(e)?;

        // 具名字段枚举变体：`Shape::Rect { w: 1.0, h: 2.0 }`
        if let Some(vref) = self.ctx.variants.get(&key).cloned() {
            let (_, named) = self.ctx.variant_concrete(&vref, &ty, span)?;
            if named.is_empty() {
                return Err(err(format!("变体 `{}` 没有具名字段", key), span));
            }
            let mut evaluated: HashMap<String, (Ty, MirOperand)> = HashMap::new();
            for (fname, fexpr) in fields {
                let fty = named
                    .iter()
                    .find(|(n, _)| n == fname)
                    .map(|(_, t)| t.clone())
                    .ok_or_else(|| {
                        err(format!("变体 `{}` 没有字段 `{}`", key, fname), span)
                    })?;
                let op = self.lower_expr(fexpr)?;
                evaluated.insert(fname.clone(), (fty, op));
            }
            let mut alloc_fields = vec![(
                MirTy::I64,
                MirOperand::Const(MirConst::Int(vref.tag as i64)),
            )];
            for (fname, fty) in &named {
                let (_, op) = evaluated
                    .remove(fname)
                    .ok_or_else(|| err(format!("变体 `{}` 缺少字段 `{}`", key, fname), span))?;
                let fm = self.ctx.mir_ty(fty, span)?;
                alloc_fields.push((fm, op));
            }
            let d = self.emit_alloc(3, vref.tag as i64, alloc_fields, MirTy::Enum);
            return Ok(MirOperand::Copy(d));
        }

        // 结构体字面量
        let decl = self
            .ctx
            .structs
            .get(&key)
            .cloned()
            .ok_or_else(|| err(format!("未声明的结构体 `{}`", key), span))?;
        let args = match strip_refs_ty(&ty) {
            Ty::App(_, a) => a.clone(),
            Ty::Con(_) => Vec::new(),
            _ => Vec::new(),
        };
        let vars = generics_map(&decl.generics, &args, span)?;
        let mut slots: Vec<Option<(Ty, MirOperand)>> = vec![None; decl.fields.len()];
        for (fname, fexpr) in fields {
            let idx = decl
                .fields
                .iter()
                .position(|(n, _)| n == fname)
                .ok_or_else(|| {
                    err(format!("结构体 `{}` 没有字段 `{}`", key, fname), span)
                })?;
            let op = self.lower_expr(fexpr)?;
            let fty = self.ctx.resolve_htype(&decl.fields[idx].1, &vars);
            slots[idx] = Some((fty, op));
        }
        let mut alloc_fields = Vec::with_capacity(decl.fields.len());
        for (i, (fname, _)) in decl.fields.iter().enumerate() {
            let (fty, op) = slots[i].take().ok_or_else(|| {
                err(format!("结构体 `{}` 缺少字段 `{}`", key, fname), span)
            })?;
            let fm = self.ctx.mir_ty(&fty, span)?;
            alloc_fields.push((fm, op));
        }
        let d = self.emit_alloc(2, 0, alloc_fields, MirTy::Struct);
        Ok(MirOperand::Copy(d))
    }

    fn lower_if(
        &mut self,
        e: &HirExpr,
        cond: &HirExpr,
        then: &HirExpr,
        els: Option<&HirExpr>,
    ) -> MResult<MirOperand> {
        let cv = self.lower_expr(cond)?;
        let then_bb = self.new_block();
        let else_bb = self.new_block();
        let join_bb = self.new_block();
        self.emit_term(MirTerminator::Branch {
            cond: cv,
            then_block: then_bb,
            else_block: else_bb,
        });

        let ty = self.expr_ty(e)?;
        let result = if is_unit_ty(&ty) {
            None
        } else {
            let rmir = self.ctx.mir_ty(&ty, e.span)?;
            Some((self.temp(rmir), ty))
        };

        // then 分支
        self.cur = Some(then_bb);
        let tv = self.lower_expr(then)?;
        if let Some((res, _)) = &result {
            self.emit_stmt(MirStmt::Assign {
                dest: *res,
                value: MirRvalue::Use(tv),
            });
        }
        let then_falls = self.cur.is_some();
        if then_falls {
            self.emit_term(MirTerminator::Goto(join_bb));
        }

        // else 分支
        self.cur = Some(else_bb);
        if let Some(els) = els {
            let ev = self.lower_expr(els)?;
            if let Some((res, _)) = &result {
                self.emit_stmt(MirStmt::Assign {
                    dest: *res,
                    value: MirRvalue::Use(ev),
                });
            }
        }
        let else_falls = self.cur.is_some();
        if else_falls {
            self.emit_term(MirTerminator::Goto(join_bb));
        }

        if then_falls || else_falls {
            self.cur = Some(join_bb);
        } else {
            self.cur = None;
        }

        Ok(match result {
            Some((res, _)) => MirOperand::Copy(res),
            None => MirOperand::Const(MirConst::Unit),
        })
    }

    fn lower_loop(&mut self, body: &HirExpr) -> MResult<MirOperand> {
        let header = self.new_block();
        let after = self.new_block();
        if self.cur.is_some() {
            self.emit_term(MirTerminator::Goto(header));
        }
        self.cur = Some(header);
        self.loops.push(LoopCtx {
            break_block: after,
            continue_block: header,
            used_break: false,
        });
        let _ = self.lower_expr(body)?;
        let frame = self.loops.pop().expect("loop stack is pushed above");
        if self.cur.is_some() {
            self.emit_term(MirTerminator::Goto(header));
        }
        if frame.used_break {
            self.cur = Some(after);
        } else {
            self.blocks[after as usize].term = MirTerminator::Unreachable;
            self.cur = None;
        }
        Ok(MirOperand::Const(MirConst::Unit))
    }

    fn emit_loop_jump(&mut self, is_break: bool, span: Span) -> MResult<MirOperand> {
        let Some(frame) = self.loops.last_mut() else {
            return Err(err(
                if is_break { "`break` 不在循环内" } else { "`continue` 不在循环内" },
                span,
            ));
        };
        let target = if is_break {
            frame.used_break = true;
            frame.break_block
        } else {
            frame.continue_block
        };
        self.emit_term(MirTerminator::Goto(target));
        Ok(MirOperand::Const(MirConst::Unit))
    }

    /// 用户类型运算符重载：查找 `Type::add` 等方法并降级为函数调用。
    fn try_operator_overload(
        &mut self,
        op: &BinOp,
        lty: &Ty,
        l: MirOperand,
        r: MirOperand,
        span: Span,
    ) -> MResult<Option<MirOperand>> {
        let base = strip_refs_ty(lty);
        let tname = match base {
            Ty::App(n, _) | Ty::Con(n) => n.clone(),
            _ => return Ok(None),
        };
        let (mname, want_bool) = match op {
            BinOp::Add => ("add", false),
            BinOp::Sub => ("sub", false),
            BinOp::Mul => ("mul", false),
            BinOp::Div => ("div", false),
            BinOp::Mod => ("rem", false),
            BinOp::Eq => ("eq", true),
            BinOp::Ne => ("ne", true),
            BinOp::Lt => ("lt", true),
            BinOp::Le => ("le", true),
            BinOp::Gt => ("gt", true),
            BinOp::Ge => ("ge", true),
            _ => return Ok(None),
        };
        let method_fn = format!("{}::{}", tname, mname);
        if !self.ctx.functions.contains_key(&method_fn) {
            // `!=` 可以只实现 `eq`，结果取反。
            if matches!(op, BinOp::Ne) {
                let eq_fn = format!("{}::eq", tname);
                if self.ctx.functions.contains_key(&eq_fn) {
                    let eq = self.call_operator_method(&eq_fn, lty, l, r, true, span)?;
                    let d = self.temp(MirTy::Bool);
                    self.emit_stmt(MirStmt::Assign {
                        dest: d,
                        value: MirRvalue::Unary {
                            op: MirUnOp::Not,
                            ty: MirTy::Bool,
                            operand: eq,
                        },
                    });
                    return Ok(Some(MirOperand::Copy(d)));
                }
            }
            return Ok(None);
        }
        Ok(Some(self.call_operator_method(&method_fn, lty, l, r, want_bool, span)?))
    }

    fn call_operator_method(
        &mut self,
        method_fn: &str,
        recv_ty: &Ty,
        l: MirOperand,
        r: MirOperand,
        want_bool: bool,
        span: Span,
    ) -> MResult<MirOperand> {
        if self.ctx.generic_fns.contains(method_fn) {
            let f = self.ctx.functions.get(method_fn).cloned().ok_or_else(|| {
                err(format!("未定义的运算符方法 `{}`", method_fn), span)
            })?;
            let ret_actual = if want_bool { Ty::bool() } else { recv_ty.clone() };
            let arg_tys = vec![recv_ty.clone(), recv_ty.clone()];
            let type_args = infer_generic_call_args(&f, &arg_tys, &ret_actual, span)?;
            let (inst_name, sig) = self.ctx.ensure_instance(method_fn, type_args, span)?;
            if sig.params.len() != 2 {
                return Err(err(
                    format!("运算符方法 `{}` 需要 2 个参数（self 与 other）", method_fn),
                    span,
                ));
            }
            return Ok(self.finish_call(&inst_name, &sig, vec![l, r]));
        }
        let sig = self.ctx.lookup_sig(method_fn).ok_or_else(|| {
            err(format!("未定义的运算符方法 `{}`", method_fn), span)
        })?;
        if sig.params.len() != 2 {
            return Err(err(
                format!("运算符方法 `{}` 需要 2 个参数（self 与 other）", method_fn),
                span,
            ));
        }
        Ok(self.finish_call(method_fn, &sig, vec![l, r]))
    }

    fn lower_binary(
        &mut self,
        e: &HirExpr,
        op: &BinOp,
        lhs: &HirExpr,
        rhs: &HirExpr,
    ) -> MResult<MirOperand> {
        let span = e.span;
        if matches!(op, BinOp::Assign) {
            return self.lower_assign(lhs, rhs, span);
        }

        let l = self.lower_expr(lhs)?;

        // 短路逻辑：右侧只在需要时求值
        if matches!(op, BinOp::And | BinOp::Or) {
            let is_and = matches!(op, BinOp::And);
            let res = self.temp(MirTy::Bool);
            let rhs_bb = self.new_block();
            let short_bb = self.new_block();
            let join_bb = self.new_block();
            let (then_bb, else_bb) = if is_and { (rhs_bb, short_bb) } else { (short_bb, rhs_bb) };
            self.emit_term(MirTerminator::Branch {
                cond: l,
                then_block: then_bb,
                else_block: else_bb,
            });
            self.cur = Some(short_bb);
            self.emit_stmt(MirStmt::Assign {
                dest: res,
                value: MirRvalue::Use(MirOperand::Const(MirConst::Bool(!is_and))),
            });
            self.emit_term(MirTerminator::Goto(join_bb));
            self.cur = Some(rhs_bb);
            let r = self.lower_expr(rhs)?;
            self.emit_stmt(MirStmt::Assign {
                dest: res,
                value: MirRvalue::Use(r),
            });
            if self.cur.is_some() {
                self.emit_term(MirTerminator::Goto(join_bb));
            }
            self.cur = Some(join_bb);
            return Ok(MirOperand::Copy(res));
        }

        let r = self.lower_expr(rhs)?;
        let lty = self.expr_ty(lhs)?;
        let operand_ty = self.ctx.mir_ty(&lty, lhs.span)?;

        // 元组相等：逐元素结构化比较（元素可为标量、String、元组或实现了 Eq 的复合类型）
        if matches!(op, BinOp::Eq | BinOp::Ne) {
            if let Ty::Tuple(elems) = strip_refs_ty(&lty).clone() {
                let neg = matches!(op, BinOp::Ne);
                return self.lower_tuple_eq(&elems, l, r, neg, span);
            }
        }

        // String 运算调用 std::string 中 `impl String` 的实现（内容拼接/逐字节比较）
        if operand_ty == MirTy::Str {
            return match op {
                BinOp::Add => Ok(self.raw_call(
                    "String::concat",
                    vec![l, r],
                    Some(MirTy::Str),
                )),
                BinOp::Eq | BinOp::Ne => {
                    let eq = self.raw_call("String::equals", vec![l, r], Some(MirTy::Bool));
                    if matches!(op, BinOp::Ne) {
                        let ne = self.temp(MirTy::Bool);
                        self.emit_stmt(MirStmt::Assign {
                            dest: ne,
                            value: MirRvalue::Unary {
                                op: MirUnOp::Not,
                                ty: MirTy::Bool,
                                operand: eq,
                            },
                        });
                        Ok(MirOperand::Copy(ne))
                    } else {
                        Ok(eq)
                    }
                }
                _ => Err(err("String 只支持 `+` 拼接与 `==`/`!=` 比较", span)),
            };
        }

        // 复合类型（struct/enum 等）的运算符：分派到 impl 中约定的 trait 方法
        // （`add/sub/mul/div/rem`、`eq/ne`、`lt/le/gt/ge`），实现用户自定义运算符。
        if is_composite_mir(operand_ty) {
            if let Some(res) = self.try_operator_overload(op, &lty, l.clone(), r.clone(), span)? {
                return Ok(res);
            }
            return Err(err(
                format!(
                    "类型 {:?} 不支持运算符 {:?}（需要在 impl 中提供对应方法：add/sub/mul/div/rem、eq/ne、lt/le/gt/ge）",
                    strip_refs_ty(&lty),
                    op
                ),
                span,
            ));
        }

        let (mop, is_cmp) = match op {
            BinOp::Add => (MirBinOp::Add, false),
            BinOp::Sub => (MirBinOp::Sub, false),
            BinOp::Mul => (MirBinOp::Mul, false),
            BinOp::Div => (MirBinOp::Div, false),
            BinOp::Mod => (MirBinOp::Rem, false),
            BinOp::BitAnd => (MirBinOp::BitAnd, false),
            BinOp::BitOr => (MirBinOp::BitOr, false),
            BinOp::Eq => (MirBinOp::Eq, true),
            BinOp::Ne => (MirBinOp::Ne, true),
            BinOp::Lt => (MirBinOp::Lt, true),
            BinOp::Le => (MirBinOp::Le, true),
            BinOp::Gt => (MirBinOp::Gt, true),
            BinOp::Ge => (MirBinOp::Ge, true),
            BinOp::Coalesce => return Err(err("代码生成暂不支持 `??`", span)),
            BinOp::Range | BinOp::RangeInclusive => {
                return Err(err("代码生成暂不支持区间表达式", span))
            }
            BinOp::And | BinOp::Or | BinOp::Assign => unreachable!("handled above"),
        };

        let res_ty = if is_cmp { MirTy::Bool } else { operand_ty };
        let res = self.temp(res_ty);
        self.emit_stmt(MirStmt::Assign {
            dest: res,
            value: MirRvalue::Binary {
                op: mop,
                ty: operand_ty,
                lhs: l,
                rhs: r,
            },
        });
        Ok(MirOperand::Copy(res))
    }

    /// 元组 `==` / `!=`：逐元素比较并短路（首个不相等的元素决定结果）。
    /// 元组是原语（无法在 std 里写 `impl Eq`），因此由编译器降级为逐槽位比较。
    fn lower_tuple_eq(
        &mut self,
        elems: &[Ty],
        l: MirOperand,
        r: MirOperand,
        negate: bool,
        span: Span,
    ) -> MResult<MirOperand> {
        if elems.is_empty() {
            return Ok(MirOperand::Const(MirConst::Bool(!negate)));
        }
        let res = self.temp(MirTy::Bool);
        let fail_bb = self.new_block();
        let done_bb = self.new_block();
        let elem_bbs: Vec<BlockId> = (0..elems.len()).map(|_| self.new_block()).collect();
        self.emit_stmt(MirStmt::Assign {
            dest: res,
            value: MirRvalue::Use(MirOperand::Const(MirConst::Bool(true))),
        });
        self.emit_term(MirTerminator::Goto(elem_bbs[0]));
        for (i, ety) in elems.iter().enumerate() {
            self.cur = Some(elem_bbs[i]);
            let em = self.ctx.mir_ty(ety, span)?;
            let li = self.field_get(&l, em, (16 + i * 8) as u32);
            let ri = self.field_get(&r, em, (16 + i * 8) as u32);
            let eq_i = self.lower_value_eq(ety, li, ri, span)?;
            let next = if i + 1 < elems.len() { elem_bbs[i + 1] } else { done_bb };
            self.emit_term(MirTerminator::Branch {
                cond: eq_i,
                then_block: next,
                else_block: fail_bb,
            });
        }
        self.cur = Some(fail_bb);
        self.emit_stmt(MirStmt::Assign {
            dest: res,
            value: MirRvalue::Use(MirOperand::Const(MirConst::Bool(false))),
        });
        self.emit_term(MirTerminator::Goto(done_bb));
        self.cur = Some(done_bb);
        if negate {
            let d = self.temp(MirTy::Bool);
            self.emit_stmt(MirStmt::Assign {
                dest: d,
                value: MirRvalue::Unary {
                    op: MirUnOp::Not,
                    ty: MirTy::Bool,
                    operand: MirOperand::Copy(res),
                },
            });
            Ok(MirOperand::Copy(d))
        } else {
            Ok(MirOperand::Copy(res))
        }
    }

    /// 单值相等：标量直接比较；String 调 `String::equals`；元组递归；其余复合类型调 `eq` 方法。
    fn lower_value_eq(
        &mut self,
        ty: &Ty,
        l: MirOperand,
        r: MirOperand,
        span: Span,
    ) -> MResult<MirOperand> {
        let base = strip_refs_ty(ty).clone();
        if let Ty::Tuple(elems) = &base {
            let elems = elems.clone();
            return self.lower_tuple_eq(&elems, l, r, false, span);
        }
        let m = self.ctx.mir_ty(&base, span)?;
        if m == MirTy::Str {
            return Ok(self.raw_call("String::equals", vec![l, r], Some(MirTy::Bool)));
        }
        if is_scalar_mir(m) {
            let d = self.temp(MirTy::Bool);
            self.emit_stmt(MirStmt::Assign {
                dest: d,
                value: MirRvalue::Binary {
                    op: MirBinOp::Eq,
                    ty: m,
                    lhs: l,
                    rhs: r,
                },
            });
            return Ok(MirOperand::Copy(d));
        }
        if is_composite_mir(m) {
            if let Some(res) = self.try_operator_overload(&BinOp::Eq, &base, l, r, span)? {
                return Ok(res);
            }
        }
        Err(err(
            format!("类型 {:?} 不支持相等比较（需要提供 `eq` 方法）", base),
            span,
        ))
    }

    /// 把 `a.b.c` 形式的左值拆成根局部绑定与逐级字段段（偏移、字段类型、机器类型）。
    fn field_chain(&self, e: &HirExpr, span: Span) -> MResult<(u32, Vec<(u32, Ty, MirTy)>)> {
        match &e.kind {
            HirExprKind::Var(Resolved::Local(id)) => Ok((*id, Vec::new())),
            HirExprKind::Field { base, name, safe } => {
                if *safe {
                    return Err(err("代码生成暂不支持 `?.` 安全调用", span));
                }
                let (root, mut segs) = self.field_chain(base, span)?;
                let bty = self.expr_ty(base)?;
                let bare = strip_refs_ty(&bty).clone();
                let (idx, fty) = match &bare {
                    Ty::App(struct_name, args) if self.ctx.structs.contains_key(struct_name) => {
                        self.ctx.struct_field(struct_name, name, args, span)?
                    }
                    Ty::Tuple(elems) => self.ctx.tuple_field(elems, name, span)?,
                    _ => {
                        return Err(err(
                            format!(
                                "代码生成暂不支持在类型 {:?} 上写字段 `{}`",
                                bare, name
                            ),
                            span,
                        ))
                    }
                };
                let fm = self.ctx.mir_ty(&fty, span)?;
                segs.push(((16 + idx * 8) as u32, fty, fm));
                Ok((root, segs))
            }
            _ => Err(err(
                "字段赋值暂只支持以局部变量为基对象",
                span,
            )),
        }
    }

    fn lower_assign(&mut self, lhs: &HirExpr, rhs: &HirExpr, span: Span) -> MResult<MirOperand> {
        match &lhs.kind {
            // `*ptr = value`：通过原始指针写入
            HirExprKind::Unary { op: UnOp::Deref, expr: inner } => {
                let ptr_ty = self.expr_ty(inner)?;
                // 只剥 `T?` / 约束外壳；不能剥 `&`（解引用赋值需区分引用与值）。
                let mut bare = &ptr_ty;
                while let Ty::Constrained(inner, _) = bare {
                    bare = inner;
                }
                let bare = bare.clone();
                let pointee = match bare {
                    Ty::Ptr(inner, mutable) => {
                        if !mutable {
                            return Err(err("不能通过 `*const` 指针写入", span));
                        }
                        *inner
                    }
                    // `&T` 引用（当前仅 boxed 标量捕获会产生标量引用）可写入
                    Ty::Ref(inner) => *inner,
                    _ => return Err(err("赋值左侧解引用需要原始指针或引用", span)),
                };
                let (ty, size) = self.ctx.ptr_store_info(&pointee, span)?;
                let ptr_op = self.lower_expr(inner)?;
                let value = self.lower_expr(rhs)?;
                self.emit_stmt(MirStmt::PtrSet {
                    ptr: ptr_op,
                    size,
                    ty,
                    value,
                });
                Ok(MirOperand::Const(MirConst::Unit))
            }
            HirExprKind::Var(Resolved::Local(id)) => {
                let lty = self.expr_ty(lhs)?;
                let lm = self.ctx.mir_ty(&lty, lhs.span)?;
                let rv = self.lower_expr(rhs)?;
                let rv = self.maybe_clone_copy(rv, lm, rhs, &lty)?;
                self.write_bind(*id, rv, lhs.span)?;
                Ok(MirOperand::Const(MirConst::Unit))
            }
            HirExprKind::Field { .. } => {
                let (root_id, segs) = self.field_chain(lhs, span)?;
                if segs.is_empty() {
                    return Err(err("字段赋值缺少目标字段", span));
                }
                let root_local = self.bind_slot(root_id, lhs.span)?;
                let last = segs.last().cloned().expect("non-empty checked above");
                let rhs_op = self.lower_expr(rhs)?;
                let rhs_op = self.maybe_clone_copy(rhs_op, last.2, rhs, &last.1)?;
                if segs.len() == 1 {
                    if self.alias_locals.contains(&root_local) {
                        self.emit_stmt(MirStmt::FieldSet {
                            slot: root_local,
                            offset: last.0,
                            ty: last.2,
                            value: rhs_op,
                        });
                    } else {
                        self.emit_stmt(MirStmt::CowFieldSet {
                            slot: root_local,
                            offset: last.0,
                            ty: last.2,
                            value: rhs_op,
                        });
                    }
                    return Ok(MirOperand::Const(MirConst::Unit));
                }

                // 嵌套字段写：沿路径逐级克隆对象并回写指针（值语义 CoW）。
                let mut cur_local = if self.alias_locals.contains(&root_local) {
                    root_local
                } else {
                    let old = MirOperand::Copy(root_local);
                    let cloned = self.raw_call(
                        "konlina_rt_cow_clone",
                        vec![old],
                        Some(MirTy::Struct),
                    );
                    let new_root = match cloned {
                        MirOperand::Copy(d) => d,
                        _ => return Err(err("内部错误：cow_clone 未返回对象", span)),
                    };
                    self.emit_stmt(MirStmt::Assign {
                        dest: root_local,
                        value: MirRvalue::Use(MirOperand::Copy(new_root)),
                    });
                    new_root
                };
                for seg in &segs[..segs.len() - 1] {
                    let (offset, _, fm) = *seg;
                    let child = self.field_get(&MirOperand::Copy(cur_local), fm, offset);
                    let cloned = self.raw_call(
                        "konlina_rt_cow_clone",
                        vec![child],
                        Some(fm),
                    );
                    let new_child = match &cloned {
                        MirOperand::Copy(d) => *d,
                        _ => return Err(err("内部错误：cow_clone 未返回对象", span)),
                    };
                    self.emit_stmt(MirStmt::FieldSet {
                        slot: cur_local,
                        offset,
                        ty: fm,
                        value: cloned,
                    });
                    cur_local = new_child;
                }
                self.emit_stmt(MirStmt::FieldSet {
                    slot: cur_local,
                    offset: last.0,
                    ty: last.2,
                    value: rhs_op,
                });
                Ok(MirOperand::Const(MirConst::Unit))
            }
            HirExprKind::Index { base, index } => {
                let base_local = match &base.kind {
                    HirExprKind::Var(Resolved::Local(id)) => {
                        self.bind_slot(*id, base.span)?
                    }
                    _ => {
                        return Err(err(
                            "下标赋值暂只支持以局部变量为基对象",
                            span,
                        ))
                    }
                };
                let bty = self.expr_ty(base)?;
                let bare = strip_refs_ty(&bty).clone();
                let elem_ty = match &bare {
                    Ty::App(n, a) if n == "List" => {
                        a.first().cloned().unwrap_or(Ty::Error)
                    }
                    _ => {
                        return Err(err(
                            "代码生成只支持 `List` 的下标赋值",
                            span,
                        ))
                    }
                };
                let em = self.ctx.mir_ty(&elem_ty, span)?;
                let iop = self.lower_expr(index)?;
                let rhs_op = self.lower_expr(rhs)?;
                let rhs_op = self.maybe_clone_copy(rhs_op, em, rhs, &elem_ty)?;
                let cow = !self.alias_locals.contains(&base_local);
                self.emit_stmt(MirStmt::ListSet {
                    slot: base_local,
                    index: iop,
                    elem_ty: em,
                    value: rhs_op,
                    cow,
                });
                Ok(MirOperand::Const(MirConst::Unit))
            }
            _ => Err(err(
                "赋值目标暂只支持局部变量、结构体字段或 List 下标",
                span,
            )),
        }
    }

    fn lower_unary(&mut self, e: &HirExpr, op: &UnOp, inner: &HirExpr) -> MResult<MirOperand> {
        let span = e.span;
        match op {
            UnOp::Neg | UnOp::Not => {
                let v = self.lower_expr(inner)?;
                let ity = self.expr_ty(inner)?;
                let operand_ty = self.ctx.mir_ty(&ity, inner.span)?;
                let mop = if matches!(op, UnOp::Neg) { MirUnOp::Neg } else { MirUnOp::Not };
                let res = self.temp(operand_ty);
                self.emit_stmt(MirStmt::Assign {
                    dest: res,
                    value: MirRvalue::Unary {
                        op: mop,
                        ty: operand_ty,
                        operand: v,
                    },
                });
                Ok(MirOperand::Copy(res))
            }
            UnOp::Ref => {
                // 被闭包按引用捕获的标量已装箱：直接返回 cell 指针作为 `&T`。
                if let HirExprKind::Var(Resolved::Local(id)) = &inner.kind {
                    if self.is_boxed(*id) {
                        let lid = self.lookup_local(*id, span)?;
                        return Ok(MirOperand::Copy(lid));
                    }
                }
                // `&T` 与堆对象使用同一指针表示；取引用会把局部标记为别名（写入改为原地修改）。
                let ity = self.expr_ty(inner)?;
                let m = self.ctx.mir_ty(&ity, span)?;
                if !is_composite_mir(m) {
                    // 标量取引用：把值装入临时 cell，引用即 cell 指针（与按引用捕获的标量一致）。
                    let v = self.lower_expr(inner)?;
                    let cell = self.box_value(v, &ity, span)?;
                    return Ok(MirOperand::Copy(cell));
                }
                if let HirExprKind::Var(Resolved::Local(id)) = &inner.kind {
                    if let Some(lid) = self.bind_map.get(id).copied() {
                        self.alias_locals.insert(lid);
                    }
                }
                self.lower_expr(inner)
            }
            UnOp::Deref => {
                // 原始指针 / 引用解引用：标量按指向类型宽度从内存读取；
                // 复合类型的 `&T` 机器层就是对象指针本身，解引用是恒等操作（不能按头字段加载）。
                let ity = self.expr_ty(inner)?;
                let mut bare = &ity;
                while let Ty::Constrained(inner, _) = bare {
                    bare = inner;
                }
                match bare.clone() {
                    Ty::Ptr(pointee, _) => {
                        let (res_mir, size, signed) = self.ctx.ptr_load_info(&pointee, span)?;
                        let ptr_op = self.lower_expr(inner)?;
                        let d = self.temp(res_mir);
                        self.emit_stmt(MirStmt::Assign {
                            dest: d,
                            value: MirRvalue::Load {
                                ptr: ptr_op,
                                size,
                                signed,
                            },
                        });
                        Ok(MirOperand::Copy(d))
                    }
                    Ty::Ref(pointee) => {
                        let pm = self.ctx.mir_ty(&pointee, span)?;
                        if is_composite_mir(pm) {
                            return self.lower_expr(inner);
                        }
                        // 标量引用（按引用捕获装箱的 cell）：从 cell 指针加载值。
                        let (res_mir, size, signed) = self.ctx.ptr_load_info(&pointee, span)?;
                        let ptr_op = self.lower_expr(inner)?;
                        let d = self.temp(res_mir);
                        self.emit_stmt(MirStmt::Assign {
                            dest: d,
                            value: MirRvalue::Load {
                                ptr: ptr_op,
                                size,
                                signed,
                            },
                        });
                        Ok(MirOperand::Copy(d))
                    }
                    _ => Err(err("解引用目标不是指针或引用", span)),
                }
            }
            UnOp::Try => Err(err("代码生成暂不支持 `?` 错误传播", span)),
        }
    }

    fn lower_call(
        &mut self,
        e: &HirExpr,
        callee: &HirExpr,
        args: &[HirExpr],
    ) -> MResult<MirOperand> {
        let span = e.span;

        // 方法调用 / 内建方法：`base.name(args...)`
        if let HirExprKind::Field { base, name, safe } = &callee.kind {
            if *safe {
                return Err(err("代码生成暂不支持 `?.` 安全调用", span));
            }
            // 只有真实结构体字段（字段类型为函数）才走函数值调用；
            // 方法调用在 HIR 中同样是 `Field(base, name)`，其类型也是 `Fun`，必须继续走方法派发。
            let is_field = match strip_refs_ty(&self.expr_ty(base)?) {
                Ty::App(struct_name, _) | Ty::Con(struct_name) => self
                    .ctx
                    .structs
                    .get(struct_name)
                    .map_or(false, |d| d.fields.iter().any(|(n, _)| n == name)),
                Ty::Tuple(_) => name.parse::<usize>().is_ok(),
                _ => false,
            };
            if is_field && matches!(strip_refs_ty(&self.expr_ty(callee)?), Ty::Fun(..)) {
                return self.lower_call_value(e, callee, args, span);
            }
            return self.lower_method_call(e, base, name, args, span);
        }

        let path = match &callee.kind {
            HirExprKind::Var(Resolved::Global(path)) => path.clone(),
            HirExprKind::Var(Resolved::External(path)) => {
                return Err(err(
                    format!("代码生成暂不支持外部库函数 `{}`", path.join("::")),
                    span,
                ))
            }
            // 函数值（闭包/函数引用）调用：`f(args...)`
            _ => {
                let callee_ty = self.expr_ty(callee)?;
                if matches!(strip_refs_ty(&callee_ty), Ty::Fun(..)) {
                    return self.lower_call_value(e, callee, args, span);
                }
                return Err(err("代码生成暂只支持直接函数调用与方法调用", span));
            }
        };
        let name = path.join("::");

        // extern "C" 外部函数调用：按原符号名透传
        if let Some(ext) = self.ctx.extern_fns.get(&name).cloned() {
            self.ctx.used_externs.borrow_mut().insert(name.clone());
            if args.len() != ext.params.len() {
                return Err(err(
                    format!(
                        "外部函数 `{}` 参数个数不匹配：期待 {}，实际 {}",
                        name,
                        ext.params.len(),
                        args.len()
                    ),
                    span,
                ));
            }
            let mut ops = Vec::new();
            for ((a, pty), pm) in args
                .iter()
                .zip(ext.param_tys.iter())
                .zip(ext.params.iter())
            {
                if let Some(op) = self.lower_one_arg(a, pty, *pm)? {
                    ops.push(op);
                }
            }
            let sig = FnSig {
                params: ext.params,
                ret: ext.ret,
                param_tys: ext.param_tys,
            };
            return Ok(self.finish_call(&ext.symbol, &sig, ops));
        }

        if path.len() == 1 && name == "print" {
            if args.len() != 1 {
                return Err(err("`print` 期待 1 个参数", span));
            }
            return self.lower_print(&args[0]);
        }
        // 枚举元组变体构造：`Shape::Circle(2.0)`、`Some(x)`、`Ok(v)`
        if let Some(vref) = self.ctx.variants.get(&name).cloned() {
            if vref.tuple_fields.is_empty() {
                return Err(err(
                    format!("枚举变体 `{}` 不是元组变体或不需要构造参数", name),
                    span,
                ));
            }
            let ty = self.expr_ty(e)?;
            let (tuple_fields, _) = self.ctx.variant_concrete(&vref, &ty, span)?;
            if args.len() != tuple_fields.len() {
                return Err(err(
                    format!(
                        "变体 `{}` 参数个数不匹配：期待 {}，实际 {}",
                        name,
                        tuple_fields.len(),
                        args.len()
                    ),
                    span,
                ));
            }
            let mut alloc_fields = vec![(
                MirTy::I64,
                MirOperand::Const(MirConst::Int(vref.tag as i64)),
            )];
            for (a, fty) in args.iter().zip(tuple_fields.iter()) {
                let op = self.lower_expr(a)?;
                let fm = self.ctx.mir_ty(fty, a.span)?;
                alloc_fields.push((fm, op));
            }
            let d = self.emit_alloc(3, vref.tag as i64, alloc_fields, MirTy::Enum);
            return Ok(MirOperand::Copy(d));
        }

        if self.ctx.generic_fns.contains(&name) {
            return self.lower_generic_call(e, &name, args, span);
        }
        let sig = self.ctx.lookup_sig(&name).ok_or_else(|| {
            err(format!("未定义的函数 `{}`", name), span)
        })?;
        if args.len() != sig.params.len() {
            return Err(err(
                format!(
                    "调用 `{}` 参数个数不匹配：期待 {}，实际 {}",
                    name,
                    sig.params.len(),
                    args.len()
                ),
                span,
            ));
        }
        let mut ops = Vec::new();
        for ((a, pty), pm) in args
            .iter()
            .zip(sig.param_tys.iter())
            .zip(sig.params.iter())
        {
            if let Some(op) = self.lower_one_arg(a, pty, *pm)? {
                ops.push(op);
            }
        }
        Ok(self.finish_call(&name, &sig, ops))
    }

    // ------------------------------------------------------------------
    // 闭包与函数值
    // ------------------------------------------------------------------

    /// 降级闭包表达式：生成独立闭包函数（env 指针 + 用户参数），创建闭包对象。
    fn lower_closure(
        &mut self,
        e: &HirExpr,
        params: &[Bind],
        body: &HirExpr,
    ) -> MResult<MirOperand> {
        let span = e.span;
        // 闭包类型：Fun(参数, 返回)（泛型体内为 Rigid 占位，按当前实例替换）
        let fty = self.expr_ty(e)?;
        let (param_tys, ret_ty) = match strip_refs_ty(&fty) {
            Ty::Fun(ps, r) => (ps.clone(), (**r).clone()),
            other => {
                return Err(err(
                    format!("内部错误：闭包表达式类型不是函数类型：{:?}", other),
                    span,
                ))
            }
        };
        let param_tys: Vec<Ty> = param_tys
            .iter()
            .map(|t| subst_opt(t, &self.generic_args))
            .collect();
        let ret_ty = subst_opt(&ret_ty, &self.generic_args);
        for pt in &param_tys {
            self.ctx.mir_ty(pt, span)?;
        }
        self.ctx.mir_ty(&ret_ty, span)?;

        // 自由变量捕获（按值复制进 env 对象；按首次出现顺序）
        let mut bound: HashSet<u32> = params.iter().map(|p| p.id).collect();
        let mut caps: Vec<u32> = Vec::new();
        collect_free_binds(body, &mut bound, &mut caps);
        let cap_tys: Vec<Ty> = caps
            .iter()
            .map(|id| {
                self.ctx
                    .checked
                    .bind_types
                    .get(id)
                    .cloned()
                    .ok_or_else(|| err("内部错误：捕获绑定缺少类型", span))
            })
            .collect::<MResult<Vec<_>>>()?;

        // 注册闭包函数模板（规范名 = 所属函数 __closure__ 表达式 id）
        let base_name = format!("{}__closure__{}", self.fn_name, e.id);
        let env_ty = Ty::Ptr(Box::new(Ty::Con("u8".into())), true);
        let mut cf_params = vec![env_ty.clone()];
        cf_params.extend(param_tys.iter().cloned());
        let cf = CheckedFunction {
            name: base_name.clone(),
            scheme: Scheme::mono(fty.clone()),
            body_ty: ret_ty.clone(),
            params: cf_params,
            ret: ret_ty.clone(),
        };
        let mut hir_params = vec![Bind::new(0, "__env".to_string(), span)];
        hir_params.extend(params.iter().cloned());
        let hirf = HirFunction {
            name: base_name.clone(),
            generics: self.owner_generics.clone(),
            bounds: self.owner_bounds.clone(),
            self_bounds: Vec::new(),
            params: hir_params,
            param_types: vec![HType::Infer; params.len() + 1],
            ret: Some(HType::Infer),
            body: body.clone(),
            span,
        };
        let caps_with_tys: Vec<(u32, Ty)> =
            caps.iter().cloned().zip(cap_tys.iter().cloned()).collect();
        self.ctx
            .extra_hir
            .borrow_mut()
            .insert(base_name.clone(), hirf);
        self.ctx
            .extra_checked
            .borrow_mut()
            .insert(base_name.clone(), cf);
        self.ctx
            .extra_captures
            .borrow_mut()
            .insert(base_name.clone(), caps_with_tys);

        // 非泛型闭包：空实参单态化即本名；泛型闭包：按所属实例的类型实参单态化
        let type_args = self.generic_args.clone().unwrap_or_default();
        let (inst_name, _sig) = self.ctx.ensure_instance(&base_name, type_args, span)?;

        self.make_closure_value(&inst_name, &caps)
    }

    /// 具名函数作为函数值：生成与闭包统一调用约定（首位 env 指针）的转发 thunk，
    /// 忽略 env，直接调用原函数。这样 `r.for_each(show)` 与传闭包行为一致。
    fn make_named_fn_value(
        &mut self,
        key: &str,
        path: &[String],
        ret_ty: Ty,
        span: Span,
    ) -> MResult<MirOperand> {
        let sig = self.ctx.lookup_sig(key).ok_or_else(|| {
            err(format!("具名函数 `{}` 缺少调用签名", key), span)
        })?;
        let thunk = format!("__fnval__{}", key);
        if !self.ctx.extra_hir.borrow().contains_key(&thunk) {
            let mut hir_params = vec![Bind::new(0, "__env".to_string(), span)];
            let mut args = Vec::new();
            for (i, _) in sig.param_tys.iter().enumerate() {
                let bid = (i + 1) as u32;
                hir_params.push(Bind::new(bid, format!("a{}", i), span));
                args.push(HirExpr {
                    id: 0,
                    span,
                    ty: None,
                    kind: HirExprKind::Var(Resolved::Local(bid)),
                });
            }
            let callee = HirExpr {
                id: 0,
                span,
                ty: None,
                kind: HirExprKind::Var(Resolved::Global(path.to_vec())),
            };
            let body = HirExpr {
                id: 0,
                span,
                ty: None,
                kind: HirExprKind::Call { callee: Box::new(callee), args },
            };
            let env_ty = Ty::Ptr(Box::new(Ty::Con("u8".into())), true);
            let mut params = vec![env_ty];
            params.extend(sig.param_tys.iter().cloned());
            let cf = CheckedFunction {
                name: thunk.clone(),
                scheme: Scheme::mono(Ty::Fun(sig.param_tys.clone(), Box::new(ret_ty.clone()))),
                body_ty: ret_ty.clone(),
                params,
                ret: ret_ty.clone(),
            };
            let hirf = HirFunction {
                name: thunk.clone(),
                generics: Vec::new(),
                bounds: Vec::new(),
                self_bounds: Vec::new(),
                params: hir_params,
                param_types: vec![HType::Infer; sig.param_tys.len() + 1],
                ret: None,
                body,
                span,
            };
            self.ctx.extra_hir.borrow_mut().insert(thunk.clone(), hirf);
            self.ctx.extra_checked.borrow_mut().insert(thunk.clone(), cf);
        }
        let (inst_name, _) = self.ctx.ensure_instance(&thunk, Vec::new(), span)?;
        self.make_closure_value(&inst_name, &[])
    }

    /// 创建闭包对象：`env = raw_alloc_traced(8*(n+1))`；槽 0 存代码地址，
    /// 槽 1..n 存按值捕获的变量。返回 env 指针（机器层 I64 / 语义 Fn）。
    fn make_closure_value(&mut self, func: &str, caps: &[u32]) -> MResult<MirOperand> {
        let span = Span::dummy();
        let size = 8 * (caps.len() as i64 + 1);
        let env = self.raw_call(
            "konlina_rt_raw_alloc_traced",
            vec![MirOperand::Const(MirConst::Int(size))],
            Some(MirTy::I64),
        );
        let faddr = self.temp(MirTy::I64);
        self.emit_stmt(MirStmt::Assign {
            dest: faddr,
            value: MirRvalue::FuncAddr { func: func.to_string() },
        });
        self.emit_stmt(MirStmt::PtrSet {
            ptr: env.clone(),
            size: 8,
            ty: MirTy::I64,
            value: MirOperand::Copy(faddr),
        });
        for (i, cap_id) in caps.iter().enumerate() {
            let cap_ty = self
                .ctx
                .checked
                .bind_types
                .get(cap_id)
                .cloned()
                .ok_or_else(|| err("内部错误：捕获绑定缺少类型", span))?;
            let cap_ty = subst_opt(&cap_ty, &self.generic_args);
            let cap_local = self.lookup_local(*cap_id, span)?;
            // 可变捕获传递 cell 指针本身（而非值副本），外层与闭包共享同一槽。
            let boxed = self.is_boxed(*cap_id);
            let (mty, width) = if boxed {
                (MirTy::I64, 8)
            } else {
                self.ctx.ptr_store_info(&cap_ty, span)?
            };
            let cap_op = if mty == MirTy::Unit {
                MirOperand::Const(MirConst::Unit)
            } else {
                MirOperand::Copy(cap_local)
            };
            let slot = self.temp(MirTy::I64);
            self.emit_stmt(MirStmt::Assign {
                dest: slot,
                value: MirRvalue::PtrOffset {
                    base: env.clone(),
                    index: MirOperand::Const(MirConst::Int(8 * (i as i64 + 1))),
                    scale: 1,
                },
            });
            self.emit_stmt(MirStmt::PtrSet {
                ptr: MirOperand::Copy(slot),
                size: width,
                ty: mty,
                value: cap_op,
            });
        }
        Ok(env)
    }

    /// 调用函数值：`code = env[0]`，`call_indirect(code, env, args...)`。
    fn lower_call_value(
        &mut self,
        _e: &HirExpr,
        callee: &HirExpr,
        args: &[HirExpr],
        span: Span,
    ) -> MResult<MirOperand> {
        let callee_ty = self.expr_ty(callee)?;
        let (param_tys, ret_ty) = match strip_refs_ty(&callee_ty) {
            Ty::Fun(ps, r) => (ps.clone(), (**r).clone()),
            other => {
                return Err(err(
                    format!("内部错误：被调表达式类型不是函数类型：{:?}", other),
                    span,
                ))
            }
        };
        let param_tys: Vec<Ty> = param_tys
            .iter()
            .map(|t| subst_opt(t, &self.generic_args))
            .collect();
        let ret_ty = subst_opt(&ret_ty, &self.generic_args);

        let env = self.lower_expr(callee)?;
        let code = self.temp(MirTy::I64);
        self.emit_stmt(MirStmt::Assign {
            dest: code,
            value: MirRvalue::Load { ptr: env.clone(), size: 8, signed: false },
        });

        // 签名：首位为 env 指针参数
        let mut mir_params = vec![MirTy::I64];
        for pt in &param_tys {
            mir_params.push(self.ctx.mir_ty(pt, span)?);
        }
        let mir_ret = self.ctx.mir_ty(&ret_ty, span)?;

        let mut ops = vec![env.clone()];
        for ((a, pty), pm) in args.iter().zip(param_tys.iter()).zip(mir_params[1..].iter()) {
            if let Some(op) = self.lower_one_arg(a, pty, *pm)? {
                ops.push(op);
            }
        }

        if mir_ret == MirTy::Unit {
            let d = self.temp(MirTy::Unit);
            self.emit_stmt(MirStmt::Assign {
                dest: d,
                value: MirRvalue::CallIndirect {
                    func: MirOperand::Copy(code),
                    args: ops,
                    params: mir_params,
                    ret: mir_ret,
                },
            });
            Ok(MirOperand::Const(MirConst::Unit))
        } else {
            let d = self.temp(mir_ret);
            self.emit_stmt(MirStmt::Assign {
                dest: d,
                value: MirRvalue::CallIndirect {
                    func: MirOperand::Copy(code),
                    args: ops,
                    params: mir_params,
                    ret: mir_ret,
                },
            });
            Ok(MirOperand::Copy(d))
        }
    }

    /// 降级方法接收者：标量 `&Self` 接收者（如 `impl Show for i32 { fn show(self: &Self) }`）
    /// 需要把标量值装入临时 cell，并把 cell 指针作为引用传入（与 `&局部标量` 的装箱一致）。
    fn lower_receiver(
        &mut self,
        base: &HirExpr,
        pty: &Ty,
        pm: MirTy,
        span: Span,
    ) -> MResult<Option<MirOperand>> {
        let pty_c = strip_constrained(pty);
        if let Ty::Ref(inner) = &pty_c {
            let base_ty = self.expr_ty(base)?;
            let base_c = strip_constrained(&base_ty);
            let inner_m = self.ctx.mir_ty(inner, span)?;
            if !matches!(base_c, Ty::Ref(_)) && !is_composite_mir(inner_m) && !is_composite_mir(pm) {
                let op = self.lower_expr(base)?;
                let cell = self.box_value(op, &base_c, span)?;
                return Ok(Some(MirOperand::Copy(cell)));
            }
        }
        self.lower_one_arg(base, pty, pm)
    }

    fn lower_method_call(
        &mut self,
        e: &HirExpr,
        base: &HirExpr,
        name: &str,
        args: &[HirExpr],
        span: Span,
    ) -> MResult<MirOperand> {
        let bty = self.expr_ty(base)?;
        let bare = strip_refs_ty(&bty).clone();

        // 内建方法（String 的 len/as_str_ptr 已由 std::string 的 `impl String` 提供）
        match &bare {
            Ty::Con(s) if (s == "f64" || s == "f32") && name == "sqrt" && args.is_empty() => {
                let b = self.lower_expr(base)?;
                return Ok(self.raw_call("konlina_rt_sqrt", vec![b], Some(MirTy::F64)));
            }
            Ty::App(t, _) if t == "List" && name == "len" && args.is_empty() => {
                let b = self.lower_expr(base)?;
                return Ok(self.field_get(&b, MirTy::I32, 8));
            }
            _ => {}
        }

        // 原始指针方法：offset / is_null
        if let Ty::Ptr(inner, _) = &bare {
            match name {
                "offset" => {
                    if args.len() != 1 {
                        return Err(err("`ptr.offset(n)` 期待 1 个参数", span));
                    }
                    let base_op = self.lower_expr(base)?;
                    let idx = self.lower_expr(&args[0])?;
                    let scale = self.ctx.ptr_elem_size(inner, span)?;
                    let d = self.temp(MirTy::I64);
                    self.emit_stmt(MirStmt::Assign {
                        dest: d,
                        value: MirRvalue::PtrOffset {
                            base: base_op,
                            index: idx,
                            scale,
                        },
                    });
                    return Ok(MirOperand::Copy(d));
                }
                "is_null" => {
                    if !args.is_empty() {
                        return Err(err("`ptr.is_null()` 不接受参数", span));
                    }
                    let base_op = self.lower_expr(base)?;
                    let d = self.temp(MirTy::Bool);
                    self.emit_stmt(MirStmt::Assign {
                        dest: d,
                        value: MirRvalue::PtrIsNull { base: base_op },
                    });
                    return Ok(MirOperand::Copy(d));
                }
                _ => {
                    return Err(err(format!("原始指针没有方法 `{}`", name), span));
                }
            }
        }

        // `&dyn Trait` 动态派发：从 cell 取 (data, vtable)，按槽位间接调用。
        if let Ty::Dyn { trait_name, bindings } = &bare {
            return self.lower_dyn_call(base, trait_name, bindings, name, args, span);
        }

        let target_name = match &bare {
            Ty::App(n, _) | Ty::Con(n) => n.clone(),
            _ => {
                return Err(err(
                    format!("代码生成暂不支持在类型 {:?} 上调用方法 `{}`", bare, name),
                    span,
                ))
            }
        };
        let method_fn = format!("{}::{}", target_name, name);
        if self.ctx.generic_fns.contains(&method_fn) {
            return self.lower_generic_method_call(e, base, &method_fn, args, span);
        }
        let sig = self.ctx.lookup_sig(&method_fn).ok_or_else(|| {
            err(
                format!("代码生成暂不支持方法 `{}.{}()`", target_name, name),
                span,
            )
        })?;
        if 1 + args.len() != sig.params.len() {
            return Err(err(
                format!(
                    "方法 `{}` 参数个数不匹配：期待 {}，实际 {}",
                    method_fn,
                    sig.params.len(),
                    1 + args.len()
                ),
                span,
            ));
        }
        let mut ops = Vec::new();
        // 接收者
        if let Some(op) = self.lower_receiver(base, &sig.param_tys[0], sig.params[0], span)? {
            ops.push(op);
        }
        for ((a, pty), pm) in args
            .iter()
            .zip(sig.param_tys.iter().skip(1))
            .zip(sig.params.iter().skip(1))
        {
            if let Some(op) = self.lower_one_arg(a, pty, *pm)? {
                ops.push(op);
            }
        }
        let _ = e;
        Ok(self.finish_call(&method_fn, &sig, ops))
    }

    /// 动态方法调用：接收者为 `&dyn Trait` 的 cell 指针，读 `[data, vtable]`，
    /// 按 trait 方法声明顺序取 vtable 第 slot 个函数地址，以 data 为首参间接调用。
    fn lower_dyn_call(
        &mut self,
        base: &HirExpr,
        trait_name: &str,
        bindings: &[(String, Ty)],
        name: &str,
        args: &[HirExpr],
        span: Span,
    ) -> MResult<MirOperand> {
        let slots = self.ctx.dyn_layouts.get(trait_name).cloned().ok_or_else(|| {
            err(format!("未知 trait `{}`（dyn 调用）", trait_name), span)
        })?;
        let slot_idx = slots.iter().position(|s| s.method == name).ok_or_else(|| {
            err(format!("trait `{}` 没有方法 `{}`", trait_name, name), span)
        })?;
        let slot = &slots[slot_idx];
        let mut vars: HashMap<String, Ty> = HashMap::new();
        let dyn_ty = Ty::Dyn {
            trait_name: trait_name.to_string(),
            bindings: bindings.to_vec(),
        };
        vars.insert("Self".into(), dyn_ty);
        // `Self::Item` 等投影按绑定类型/默认值归约（`__proj__Item(dyn ...)`）。
        let param_tys: Vec<Ty> = slot
            .params
            .iter()
            .skip(1)
            .map(|h| {
                let t = self.ctx.resolve_htype(h, &vars);
                self.ctx.resolve_projections(&t, &[], &[], &[])
            })
            .collect();
        let ret_ty = slot
            .ret
            .as_ref()
            .map(|h| {
                let t = self.ctx.resolve_htype(h, &vars);
                self.ctx.resolve_projections(&t, &[], &[], &[])
            })
            .unwrap_or_else(Ty::unit);
        let mut params = vec![MirTy::I64]; // 首位：data 指针
        let mut arg_plan: Vec<(usize, Ty, MirTy)> = Vec::new();
        for (i, p) in param_tys.iter().enumerate() {
            let pm = self.ctx.mir_ty(p, span)?;
            if pm != MirTy::Unit {
                params.push(pm);
                arg_plan.push((i, p.clone(), pm));
            }
        }
        let ret_m = self.ctx.mir_ty(&ret_ty, span)?;

        let cell = self.lower_expr(base)?;
        let data = self.field_get(&cell, MirTy::I64, 16);
        let vt = self.field_get(&cell, MirTy::I64, 24);
        let fptr = self.field_get(&vt, MirTy::I64, (8 * slot_idx) as u32);

        let mut ops = vec![data];
        for (i, pty, pm) in arg_plan {
            if let Some(op) = self.lower_one_arg(&args[i], &pty, pm)? {
                ops.push(op);
            }
        }
        let d = self.temp(ret_m);
        self.emit_stmt(MirStmt::Assign {
            dest: d,
            value: MirRvalue::CallIndirect {
                func: fptr,
                args: ops,
                params,
                ret: ret_m,
            },
        });
        if ret_m == MirTy::Unit {
            Ok(MirOperand::Const(MirConst::Unit))
        } else {
            Ok(MirOperand::Copy(d))
        }
    }

    fn lower_generic_call(
        &mut self,
        e: &HirExpr,
        name: &str,
        args: &[HirExpr],
        span: Span,
    ) -> MResult<MirOperand> {
        let f = self.ctx.functions.get(name).cloned().ok_or_else(|| {
            err(format!("未定义的泛型函数 `{}`", name), span)
        })?;
        if args.len() != f.param_types.len() {
            return Err(err(
                format!(
                    "调用泛型函数 `{}` 参数个数不匹配：期待 {}，实际 {}",
                    name,
                    f.param_types.len(),
                    args.len()
                ),
                span,
            ));
        }
        let mut arg_tys = Vec::with_capacity(args.len());
        for a in args {
            arg_tys.push(self.expr_ty(a)?);
        }
        let ret_actual = self.expr_ty(e)?;
        let type_args = infer_generic_call_args(&f, &arg_tys, &ret_actual, span)?;
        let (inst_name, sig) = self.ctx.ensure_instance(name, type_args, span)?;
        let mut ops = Vec::new();
        for ((a, pty), pm) in args
            .iter()
            .zip(sig.param_tys.iter())
            .zip(sig.params.iter())
        {
            if let Some(op) = self.lower_one_arg(a, pty, *pm)? {
                ops.push(op);
            }
        }
        Ok(self.finish_call(&inst_name, &sig, ops))
    }

    fn lower_generic_method_call(
        &mut self,
        e: &HirExpr,
        base: &HirExpr,
        method_fn: &str,
        args: &[HirExpr],
        span: Span,
    ) -> MResult<MirOperand> {
        let f = self.ctx.functions.get(method_fn).cloned().ok_or_else(|| {
            err(format!("未定义的泛型方法 `{}`", method_fn), span)
        })?;
        if 1 + args.len() != f.param_types.len() {
            return Err(err(
                format!(
                    "泛型方法 `{}` 参数个数不匹配：期待 {}，实际 {}",
                    method_fn,
                    f.param_types.len(),
                    1 + args.len()
                ),
                span,
            ));
        }
        let mut arg_tys = Vec::with_capacity(1 + args.len());
        arg_tys.push(self.expr_ty(base)?);
        for a in args {
            arg_tys.push(self.expr_ty(a)?);
        }
        let ret_actual = self.expr_ty(e)?;
        let type_args = infer_generic_call_args(&f, &arg_tys, &ret_actual, span)?;
        let (inst_name, sig) = self.ctx.ensure_instance(method_fn, type_args, span)?;
        if 1 + args.len() != sig.params.len() {
            return Err(err(
                format!(
                    "泛型方法 `{}` 参数个数不匹配：期待 {}，实际 {}",
                    method_fn,
                    sig.params.len(),
                    1 + args.len()
                ),
                span,
            ));
        }
        let mut ops = Vec::new();
        if let Some(op) = self.lower_receiver(base, &sig.param_tys[0], sig.params[0], span)? {
            ops.push(op);
        }
        for ((a, pty), pm) in args
            .iter()
            .zip(sig.param_tys.iter().skip(1))
            .zip(sig.params.iter().skip(1))
        {
            if let Some(op) = self.lower_one_arg(a, pty, *pm)? {
                ops.push(op);
            }
        }
        Ok(self.finish_call(&inst_name, &sig, ops))
    }

    fn lower_print(&mut self, arg: &HirExpr) -> MResult<MirOperand> {
        let span = arg.span;
        let aty = self.expr_ty(arg)?;
        let op = self.lower_expr(arg)?;
        let mty = self.ctx.mir_ty(&aty, span)?;
        let func = match mty {
            MirTy::I8 | MirTy::I16 | MirTy::I32 => "konlina_rt_print_i32",
            MirTy::I64 => "konlina_rt_print_i64",
            MirTy::U8 | MirTy::U16 | MirTy::U32 => "konlina_rt_print_u32",
            MirTy::U64 => "konlina_rt_print_u64",
            MirTy::F64 => "konlina_rt_print_f64",
            MirTy::Bool => "konlina_rt_print_bool",
            MirTy::Char => "konlina_rt_print_char",
            MirTy::Unit => "konlina_rt_print_unit",
            MirTy::Str => "konlina_rt_print_cstr",
            _ => return Err(err("代码生成暂不支持打印该复合类型", span)),
        };
        let args = if mty == MirTy::Unit { Vec::new() } else { vec![op] };
        self.emit_stmt(MirStmt::Call {
            func: func.into(),
            args,
        });
        Ok(MirOperand::Const(MirConst::Unit))
    }

    // ------------------------------------------------------------------
    // 模式匹配
    // ------------------------------------------------------------------

    fn branch_continue_or_fail(&mut self, cond: LocalId, fail_bb: BlockId) {
        let cont = self.new_block();
        self.emit_term(MirTerminator::Branch {
            cond: MirOperand::Copy(cond),
            then_block: cont,
            else_block: fail_bb,
        });
        self.cur = Some(cont);
    }

    fn emit_enum_tag_test(&mut self, scrut: &MirOperand, tag: i64, fail_bb: BlockId) {
        let tv = self.temp(MirTy::I64);
        self.emit_stmt(MirStmt::Assign {
            dest: tv,
            value: MirRvalue::EnumTag { base: scrut.clone() },
        });
        let cmp = self.temp(MirTy::Bool);
        self.emit_stmt(MirStmt::Assign {
            dest: cmp,
            value: MirRvalue::Binary {
                op: MirBinOp::Eq,
                ty: MirTy::I64,
                lhs: MirOperand::Copy(tv),
                rhs: MirOperand::Const(MirConst::Int(tag)),
            },
        });
        self.branch_continue_or_fail(cmp, fail_bb);
    }

    fn emit_literal_test(
        &mut self,
        scrut: &MirOperand,
        sty: MirTy,
        lit: &Literal,
    ) -> LocalId {
        if sty == MirTy::Str {
            if let Literal::Str(s) = lit {
                let sd = self.temp(MirTy::Str);
                self.emit_stmt(MirStmt::Assign {
                    dest: sd,
                    value: MirRvalue::StrLit { value: s.clone() },
                });
                let eq = self.temp(MirTy::Bool);
                self.emit_stmt(MirStmt::Assign {
                    dest: eq,
                    value: MirRvalue::Call {
                        func: "String::equals".into(),
                        args: vec![scrut.clone(), MirOperand::Copy(sd)],
                    },
                });
                return eq;
            }
        }
        let cmp = self.temp(MirTy::Bool);
        self.emit_stmt(MirStmt::Assign {
            dest: cmp,
            value: MirRvalue::Binary {
                op: MirBinOp::Eq,
                ty: sty,
                lhs: scrut.clone(),
                rhs: MirOperand::Const(lit_to_const(lit)),
            },
        });
        cmp
    }

    /// 在当前基本块上生成模式测试与绑定：
    /// 测试失败跳 `fail_bb`，全部成功时 `self.cur` 落在一个新的成功块上。
    fn lower_pattern_test(
        &mut self,
        pat: &HirPat,
        scrut: MirOperand,
        scrut_ty: &Ty,
        fail_bb: BlockId,
    ) -> MResult<()> {
        match &pat.kind {
            HirPatKind::Wildcard => Ok(()),
            HirPatKind::Bind(b) => {
                let bty = self.bind_ty(b.id, b.span)?;
                let lty = self.ctx.mir_ty(&bty, b.span)?;
                let lid = if self.is_boxed(b.id) {
                    self.box_value(scrut, &bty, b.span)?
                } else {
                    let l = self.new_local(&b.name, lty);
                    self.emit_stmt(MirStmt::Assign {
                        dest: l,
                        value: MirRvalue::Use(scrut),
                    });
                    l
                };
                self.bind_map.insert(b.id, lid);
                if matches!(bty, Ty::Ref(_)) || self.borrowed_binds.contains(&b.id) {
                    self.alias_locals.insert(lid);
                }
                Ok(())
            }
            HirPatKind::Lit(lit) => {
                let sty = self.ctx.mir_ty(strip_refs_ty(scrut_ty), pat.span)?;
                let cmp = self.emit_literal_test(&scrut, sty, lit);
                self.branch_continue_or_fail(cmp, fail_bb);
                Ok(())
            }
            HirPatKind::Tuple(ps) => {
                let elems = match strip_refs_ty(scrut_ty) {
                    Ty::Tuple(es) => es.clone(),
                    _ => {
                        return Err(err(
                            "元组模式只能匹配元组类型",
                            pat.span,
                        ))
                    }
                };
                if ps.len() != elems.len() {
                    return Err(err(
                        format!(
                            "元组模式元素个数不匹配：期待 {}，实际 {}",
                            elems.len(),
                            ps.len()
                        ),
                        pat.span,
                    ));
                }
                for (i, sub) in ps.iter().enumerate() {
                    if matches!(sub.kind, HirPatKind::Wildcard) {
                        continue;
                    }
                    let ety = &elems[i];
                    let fm = self.ctx.mir_ty(ety, sub.span)?;
                    let val = self.field_get(&scrut, fm, (16 + i * 8) as u32);
                    self.lower_pattern_test(sub, val, ety, fail_bb)?;
                }
                Ok(())
            }
            HirPatKind::Variant { path, args } => {
                let key = path.join("::");
                let vref = self.ctx.variants.get(&key).cloned().ok_or_else(|| {
                    err(format!("未知枚举变体 `{}`", key), pat.span)
                })?;
                let (tuple_fields, _) = self.ctx.variant_concrete(&vref, scrut_ty, pat.span)?;
                if args.len() != tuple_fields.len() {
                    return Err(err(
                        format!(
                            "变体 `{}` 模式参数个数不匹配：期待 {}，实际 {}",
                            key,
                            tuple_fields.len(),
                            args.len()
                        ),
                        pat.span,
                    ));
                }
                self.emit_enum_tag_test(&scrut, vref.tag as i64, fail_bb);
                for (i, sub) in args.iter().enumerate() {
                    if matches!(sub.kind, HirPatKind::Wildcard) {
                        continue;
                    }
                    let fty = &tuple_fields[i];
                    let fm = self.ctx.mir_ty(fty, sub.span)?;
                    let val = self.field_get(&scrut, fm, (24 + i * 8) as u32);
                    self.lower_pattern_test(sub, val, fty, fail_bb)?;
                }
                Ok(())
            }
            HirPatKind::Struct { path, fields } => {
                let key = path.join("::");
                // 具名变体模式
                if let Some(vref) = self.ctx.variants.get(&key).cloned() {
                    let (_, named) = self.ctx.variant_concrete(&vref, scrut_ty, pat.span)?;
                    if named.is_empty() {
                        return Err(err(
                            format!("变体 `{}` 没有具名字段", key),
                            pat.span,
                        ));
                    }
                    self.emit_enum_tag_test(&scrut, vref.tag as i64, fail_bb);
                    for (fname, sub) in fields {
                        if matches!(sub.kind, HirPatKind::Wildcard) {
                            continue;
                        }
                        let idx = named
                            .iter()
                            .position(|(n, _)| n == fname)
                            .ok_or_else(|| {
                                err(format!("变体 `{}` 没有字段 `{}`", key, fname), pat.span)
                            })?;
                        let fty = &named[idx].1;
                        let fm = self.ctx.mir_ty(fty, sub.span)?;
                        let val = self.field_get(&scrut, fm, (24 + idx * 8) as u32);
                        self.lower_pattern_test(sub, val, fty, fail_bb)?;
                    }
                    return Ok(());
                }
                // 结构体模式
                let decl = self.ctx.structs.get(&key).cloned().ok_or_else(|| {
                    err(format!("未知结构体 `{}`", key), pat.span)
                })?;
                let args = match strip_refs_ty(scrut_ty) {
                    Ty::App(n, a) if n == &key => a.clone(),
                    Ty::Con(n) if n == &key => Vec::new(),
                    _ => {
                        return Err(err(
                            format!("结构体模式 `{}` 与 scrutinee 类型不匹配", key),
                            pat.span,
                        ))
                    }
                };
                let vars = generics_map(&decl.generics, &args, pat.span)?;
                for (fname, sub) in fields {
                    if matches!(sub.kind, HirPatKind::Wildcard) {
                        continue;
                    }
                    let idx = decl
                        .fields
                        .iter()
                        .position(|(n, _)| n == fname)
                        .ok_or_else(|| {
                            err(format!("结构体 `{}` 没有字段 `{}`", key, fname), pat.span)
                        })?;
                    let fty = self.ctx.resolve_htype(&decl.fields[idx].1, &vars);
                    let fm = self.ctx.mir_ty(&fty, sub.span)?;
                    let val = self.field_get(&scrut, fm, (16 + idx * 8) as u32);
                    self.lower_pattern_test(sub, val, &fty, fail_bb)?;
                }
                Ok(())
            }
            HirPatKind::Ref(inner) => {
                let inner_ty = match scrut_ty {
                    Ty::Ref(t) => (**t).clone(),
                    other => other.clone(),
                };
                self.lower_pattern_test(inner, scrut, &inner_ty, fail_bb)
            }
            HirPatKind::Or(ps) => {
                for p in ps {
                    let mut binds = Vec::new();
                    p.binds(&mut binds);
                    if !binds.is_empty() {
                        return Err(err("代码生成暂不支持含绑定的 or 模式", pat.span));
                    }
                }
                if ps.is_empty() {
                    self.emit_term(MirTerminator::Goto(fail_bb));
                    return Ok(());
                }
                let matched = self.new_block();
                let n = ps.len();
                for (i, alt) in ps.iter().enumerate() {
                    let alt_fail = if i + 1 < n { self.new_block() } else { fail_bb };
                    self.lower_pattern_test(alt, scrut.clone(), scrut_ty, alt_fail)?;
                    self.emit_term(MirTerminator::Goto(matched));
                    if i + 1 < n {
                        self.cur = Some(alt_fail);
                    }
                }
                self.cur = Some(matched);
                Ok(())
            }
        }
    }

    /// 模式是否不可反驳（不会失败）：具名枚举变体不是；结构体模式看子模式。
    fn pat_is_irrefutable(&self, pat: &HirPat) -> bool {
        match &pat.kind {
            HirPatKind::Wildcard | HirPatKind::Bind(_) => true,
            HirPatKind::Lit(_) | HirPatKind::Variant { .. } => false,
            HirPatKind::Tuple(ps) => ps.iter().all(|p| self.pat_is_irrefutable(p)),
            HirPatKind::Struct { path, fields } => {
                if self.ctx.variants.contains_key(&path.join("::")) {
                    false
                } else {
                    fields.iter().all(|(_, p)| self.pat_is_irrefutable(p))
                }
            }
            HirPatKind::Ref(inner) => self.pat_is_irrefutable(inner),
            HirPatKind::Or(ps) => ps.iter().any(|p| self.pat_is_irrefutable(p)),
        }
    }

    fn lower_match(
        &mut self,
        e: &HirExpr,
        scrutinee: &HirExpr,
        arms: &[HirArm],
    ) -> MResult<MirOperand> {
        let scrut = self.lower_expr(scrutinee)?;
        let scrut_ty = self.expr_ty(scrutinee)?;
        let _sty = self.ctx.mir_ty(&scrut_ty, scrutinee.span)?;
        let ty = self.expr_ty(e)?;
        let result = if is_unit_ty(&ty) {
            None
        } else {
            let rmir = self.ctx.mir_ty(&ty, e.span)?;
            Some((self.temp(rmir), ty))
        };

        let end_bb = self.new_block();
        let mut end_reached = false;
        let mut last_fail: Option<BlockId> = None;

        for arm in arms {
            if self.cur.is_none() {
                break;
            }
            let body_bb = self.new_block();
            let next_bb = self.new_block();

            self.lower_pattern_test(&arm.pat, scrut.clone(), &scrut_ty, next_bb)?;
            self.emit_term(MirTerminator::Goto(body_bb));

            // 命中分支
            self.cur = Some(body_bb);
            if let Some(g) = &arm.guard {
                let gv = self.lower_expr(g)?;
                let pass_bb = self.new_block();
                self.emit_term(MirTerminator::Branch {
                    cond: gv,
                    then_block: pass_bb,
                    else_block: next_bb,
                });
                self.cur = Some(pass_bb);
            }
            let body_val = self.lower_expr(&arm.body)?;
            if let Some((res, _)) = &result {
                self.emit_stmt(MirStmt::Assign {
                    dest: *res,
                    value: MirRvalue::Use(body_val),
                });
            }
            if self.cur.is_some() {
                self.emit_term(MirTerminator::Goto(end_bb));
                end_reached = true;
            }

            if self.pat_is_irrefutable(&arm.pat) && arm.guard.is_none() {
                // 后续分支不可达
                self.blocks[next_bb as usize].term = MirTerminator::Unreachable;
                self.cur = None;
                last_fail = None;
                break;
            } else {
                self.cur = Some(next_bb);
                last_fail = Some(next_bb);
            }
        }

        if let Some(b) = last_fail {
            if self.cur == Some(b) {
                self.blocks[b as usize].term = MirTerminator::Unreachable;
                self.cur = None;
            }
        }

        if end_reached {
            self.cur = Some(end_bb);
        } else {
            self.cur = None;
        }

        Ok(match result {
            Some((res, _)) => MirOperand::Copy(res),
            None => MirOperand::Const(MirConst::Unit),
        })
    }
}


fn lit_to_const(lit: &Literal) -> MirConst {
    match lit {
        Literal::Int(v) => MirConst::Int(*v),
        Literal::Float(v) => MirConst::Float(*v),
        Literal::Bool(b) => MirConst::Bool(*b),
        Literal::Char(c) => MirConst::Char(*c),
        Literal::Str(s) => MirConst::Str(s.clone()),
    }
}

/// 扫描所有函数体里的闭包：被闭包体内赋值或 `&` 取址的自由绑定必须按引用捕获，
/// 使用 GC 堆上的单槽 cell 让外层与闭包共享同一份存储。
fn collect_boxed_binds(hir: &HirProgram, bind_types: &HashMap<u32, Ty>) -> HashSet<u32> {
    let mut out = HashSet::new();
    for item in &hir.items {
        let HirItem::Function(f) = item else { continue };
        // 函数参数相对闭包是自由绑定，因此这里从空 bound 开始扫描。
        let mut bound: HashSet<u32> = HashSet::new();
        scan_boxed_in(&f.body, &mut bound, &mut out, bind_types);
    }
    out
}

/// 标量绑定（数值 / bool / char）：其 `&T` 需要装箱成 cell 才能取地址。
fn is_scalar_bind_ty(ty: &Ty) -> bool {
    match ty {
        Ty::Constrained(inner, _) => is_scalar_bind_ty(inner),
        Ty::Con(name) => name != "String",
        _ => false,
    }
}

fn scan_boxed_in(
    e: &HirExpr,
    bound: &mut HashSet<u32>,
    out: &mut HashSet<u32>,
    bind_types: &HashMap<u32, Ty>,
) {
    match &e.kind {
        HirExprKind::Lit(_)
        | HirExprKind::Var(_)
        | HirExprKind::GenericFn { .. }
        | HirExprKind::Break
        | HirExprKind::Continue
        | HirExprKind::Error => {}
        HirExprKind::Closure { params, body } => {
            // 自由绑定相对闭包计算：仅闭包自身参数被屏蔽，外层局部变量属于捕获。
            let mut inner: HashSet<u32> = params.iter().map(|p| p.id).collect();
            let mut free: Vec<u32> = Vec::new();
            let mut written: HashSet<u32> = HashSet::new();
            collect_free_binds(body, &mut inner, &mut free);
            collect_written_binds(body, &mut written);
            for id in free {
                if written.contains(&id) {
                    out.insert(id);
                }
            }
            scan_boxed_in(body, bound, out, bind_types);
        }
        HirExprKind::Let { bind, value, body, .. } => {
            // 沿 `Let` 链迭代，避免长函数按语句数递归。
            scan_boxed_in(value, bound, out, bind_types);
            bound.insert(bind.id);
            let mut inserted = vec![bind.id];
            let mut cur: &HirExpr = body;
            loop {
                match &cur.kind {
                    HirExprKind::Let { bind, value, body, .. } => {
                        scan_boxed_in(value, bound, out, bind_types);
                        bound.insert(bind.id);
                        inserted.push(bind.id);
                        cur = body;
                    }
                    _ => {
                        scan_boxed_in(cur, bound, out, bind_types);
                        break;
                    }
                }
            }
            for id in inserted {
                bound.remove(&id);
            }
        }
        HirExprKind::Match { scrutinee, arms } => {
            scan_boxed_in(scrutinee, bound, out, bind_types);
            for arm in arms {
                let mut pats: Vec<Bind> = Vec::new();
                arm.pat.binds(&mut pats);
                let inserted: Vec<u32> = pats.iter().map(|b| b.id).collect();
                for id in &inserted {
                    bound.insert(*id);
                }
                if let Some(g) = &arm.guard {
                    scan_boxed_in(g, bound, out, bind_types);
                }
                scan_boxed_in(&arm.body, bound, out, bind_types);
                for id in inserted {
                    bound.remove(&id);
                }
            }
        }
        HirExprKind::If { cond, then, els } => {
            scan_boxed_in(cond, bound, out, bind_types);
            scan_boxed_in(then, bound, out, bind_types);
            if let Some(e) = els {
                scan_boxed_in(e, bound, out, bind_types);
            }
        }
        HirExprKind::Binary { lhs, rhs, .. } => {
            scan_boxed_in(lhs, bound, out, bind_types);
            scan_boxed_in(rhs, bound, out, bind_types);
        }
        // 对局部标量取引用（`&x`）：把该绑定装箱成 cell，`&x` 才能得到稳定地址。
        HirExprKind::Unary { op: UnOp::Ref, expr } => {
            if let HirExprKind::Var(Resolved::Local(id)) = &expr.kind {
                if bind_types.get(id).map_or(false, is_scalar_bind_ty) {
                    out.insert(*id);
                }
            }
            scan_boxed_in(expr, bound, out, bind_types);
        }
        HirExprKind::Unary { expr, .. }
        | HirExprKind::Field { base: expr, .. }
        | HirExprKind::Try(expr)
        | HirExprKind::Loop(expr)
        | HirExprKind::Await(expr) => scan_boxed_in(expr, bound, out, bind_types),
        HirExprKind::Index { base, index } => {
            scan_boxed_in(base, bound, out, bind_types);
            scan_boxed_in(index, bound, out, bind_types);
        }
        HirExprKind::Call { callee, args } => {
            scan_boxed_in(callee, bound, out, bind_types);
            for a in args {
                scan_boxed_in(a, bound, out, bind_types);
            }
        }
        HirExprKind::Tuple(items) | HirExprKind::Array(items) | HirExprKind::Block(items) => {
            for i in items {
                scan_boxed_in(i, bound, out, bind_types);
            }
        }
        HirExprKind::StructLit { fields, .. } => {
            for (_, v) in fields {
                scan_boxed_in(v, bound, out, bind_types);
            }
        }
        HirExprKind::Return(Some(v)) => scan_boxed_in(v, bound, out, bind_types),
        HirExprKind::Return(None) => {}
        HirExprKind::Cast { expr, .. } => scan_boxed_in(expr, bound, out, bind_types),
    }
}

/// 收集闭包体内被赋值（局部变量/字段/下标根）或 `&` 取址的局部绑定 id。
fn collect_written_binds(e: &HirExpr, out: &mut HashSet<u32>) {
    match &e.kind {
        HirExprKind::Lit(_)
        | HirExprKind::Var(_)
        | HirExprKind::GenericFn { .. }
        | HirExprKind::Break
        | HirExprKind::Continue
        | HirExprKind::Error => {}
        HirExprKind::Binary { op: BinOp::Assign, lhs, rhs } => {
            collect_assign_root(lhs, out);
            collect_written_binds(rhs, out);
        }
        HirExprKind::Unary { op: UnOp::Ref, expr } => {
            if let HirExprKind::Var(Resolved::Local(id)) = &expr.kind {
                out.insert(*id);
            }
            collect_written_binds(expr, out);
        }
        HirExprKind::Closure { body, .. } => collect_written_binds(body, out),
        HirExprKind::Let { value, body, .. } => {
            collect_written_binds(value, out);
            let mut cur: &HirExpr = body;
            loop {
                match &cur.kind {
                    HirExprKind::Let { value, body, .. } => {
                        collect_written_binds(value, out);
                        cur = body;
                    }
                    _ => {
                        collect_written_binds(cur, out);
                        break;
                    }
                }
            }
        }
        HirExprKind::If { cond, then, els } => {
            collect_written_binds(cond, out);
            collect_written_binds(then, out);
            if let Some(e) = els {
                collect_written_binds(e, out);
            }
        }
        HirExprKind::Match { scrutinee, arms } => {
            collect_written_binds(scrutinee, out);
            for arm in arms {
                if let Some(g) = &arm.guard {
                    collect_written_binds(g, out);
                }
                collect_written_binds(&arm.body, out);
            }
        }
        HirExprKind::Binary { lhs, rhs, .. } => {
            collect_written_binds(lhs, out);
            collect_written_binds(rhs, out);
        }
        HirExprKind::Unary { expr, .. }
        | HirExprKind::Field { base: expr, .. }
        | HirExprKind::Try(expr)
        | HirExprKind::Loop(expr)
        | HirExprKind::Await(expr) => collect_written_binds(expr, out),
        HirExprKind::Index { base, index } => {
            collect_written_binds(base, out);
            collect_written_binds(index, out);
        }
        HirExprKind::Call { callee, args } => {
            collect_written_binds(callee, out);
            for a in args {
                collect_written_binds(a, out);
            }
        }
        HirExprKind::Tuple(items) | HirExprKind::Array(items) | HirExprKind::Block(items) => {
            for i in items {
                collect_written_binds(i, out);
            }
        }
        HirExprKind::StructLit { fields, .. } => {
            for (_, v) in fields {
                collect_written_binds(v, out);
            }
        }
        HirExprKind::Return(v) => {
            if let Some(v) = v {
                collect_written_binds(v, out);
            }
        }
        HirExprKind::Cast { expr, .. } => collect_written_binds(expr, out),
    }
}

fn collect_assign_root(e: &HirExpr, out: &mut HashSet<u32>) {
    match &e.kind {
        HirExprKind::Var(Resolved::Local(id)) => {
            out.insert(*id);
        }
        HirExprKind::Field { base, .. } | HirExprKind::Index { base, .. } => {
            collect_assign_root(base, out)
        }
        HirExprKind::Unary { expr, .. } => collect_assign_root(expr, out),
        _ => {}
    }
}

/// 收集闭包体中自由引用的局部绑定 id（按首次出现顺序；值语义下按值捕获）。
/// `bound` 为闭包参数与体内新引入的绑定（let/模式/嵌套闭包参数），遍历结束恢复原状。
fn collect_free_binds(body: &HirExpr, bound: &mut HashSet<u32>, out: &mut Vec<u32>) {
    match &body.kind {
        HirExprKind::Lit(_)
        | HirExprKind::GenericFn { .. }
        | HirExprKind::Break
        | HirExprKind::Continue
        | HirExprKind::Error => {}
        HirExprKind::Var(Resolved::Local(id)) => {
            if !bound.contains(id) && !out.contains(id) {
                out.push(*id);
            }
        }
        HirExprKind::Var(Resolved::Global(_)) | HirExprKind::Var(Resolved::External(_)) => {}
        HirExprKind::Closure { params, body } => {
            let inserted: Vec<u32> = params.iter().map(|p| p.id).collect();
            for id in &inserted {
                bound.insert(*id);
            }
            collect_free_binds(body, bound, out);
            for id in inserted {
                bound.remove(&id);
            }
        }
        HirExprKind::Let { bind, value, body, .. } => {
            collect_free_binds(value, bound, out);
            bound.insert(bind.id);
            let mut inserted = vec![bind.id];
            let mut cur: &HirExpr = body;
            loop {
                match &cur.kind {
                    HirExprKind::Let { bind, value, body, .. } => {
                        collect_free_binds(value, bound, out);
                        bound.insert(bind.id);
                        inserted.push(bind.id);
                        cur = body;
                    }
                    _ => {
                        collect_free_binds(cur, bound, out);
                        break;
                    }
                }
            }
            for id in inserted {
                bound.remove(&id);
            }
        }
        HirExprKind::Match { scrutinee, arms } => {
            collect_free_binds(scrutinee, bound, out);
            for arm in arms {
                let mut pats: Vec<Bind> = Vec::new();
                arm.pat.binds(&mut pats);
                let inserted: Vec<u32> = pats.iter().map(|b| b.id).collect();
                for id in &inserted {
                    bound.insert(*id);
                }
                if let Some(g) = &arm.guard {
                    collect_free_binds(g, bound, out);
                }
                collect_free_binds(&arm.body, bound, out);
                for id in inserted {
                    bound.remove(&id);
                }
            }
        }
        HirExprKind::If { cond, then, els } => {
            collect_free_binds(cond, bound, out);
            collect_free_binds(then, bound, out);
            if let Some(e) = els {
                collect_free_binds(e, bound, out);
            }
        }
        HirExprKind::Binary { lhs, rhs, .. } => {
            collect_free_binds(lhs, bound, out);
            collect_free_binds(rhs, bound, out);
        }
        HirExprKind::Unary { expr, .. }
        | HirExprKind::Field { base: expr, .. }
        | HirExprKind::Try(expr)
        | HirExprKind::Loop(expr)
        | HirExprKind::Await(expr) => collect_free_binds(expr, bound, out),
        HirExprKind::Index { base, index } => {
            collect_free_binds(base, bound, out);
            collect_free_binds(index, bound, out);
        }
        HirExprKind::Call { callee, args } => {
            collect_free_binds(callee, bound, out);
            for a in args {
                collect_free_binds(a, bound, out);
            }
        }
        HirExprKind::Tuple(items) | HirExprKind::Array(items) | HirExprKind::Block(items) => {
            for i in items {
                collect_free_binds(i, bound, out);
            }
        }
        HirExprKind::StructLit { fields, .. } => {
            for (_, v) in fields {
                collect_free_binds(v, bound, out);
            }
        }
        HirExprKind::Return(Some(v)) => collect_free_binds(v, bound, out),
        HirExprKind::Return(None) => {}
        HirExprKind::Cast { expr, .. } => collect_free_binds(expr, bound, out),
    }
}

fn collect_borrowed(e: &HirExpr, out: &mut HashSet<u32>) {
    match &e.kind {
        HirExprKind::Lit(_)
        | HirExprKind::Var(_)
        | HirExprKind::GenericFn { .. }
        | HirExprKind::Break
        | HirExprKind::Continue
        | HirExprKind::Error => {}
        HirExprKind::Call { callee, args } => {
            collect_borrowed(callee, out);
            for a in args {
                collect_borrowed(a, out);
            }
        }
        HirExprKind::Closure { body, .. } => collect_borrowed(body, out),
        HirExprKind::Let { value, body, .. } => {
            collect_borrowed(value, out);
            let mut cur: &HirExpr = body;
            loop {
                match &cur.kind {
                    HirExprKind::Let { value, body, .. } => {
                        collect_borrowed(value, out);
                        cur = body;
                    }
                    _ => {
                        collect_borrowed(cur, out);
                        break;
                    }
                }
            }
        }
        HirExprKind::If { cond, then, els } => {
            collect_borrowed(cond, out);
            collect_borrowed(then, out);
            if let Some(el) = els {
                collect_borrowed(el, out);
            }
        }
        HirExprKind::Match { scrutinee, arms } => {
            collect_borrowed(scrutinee, out);
            for arm in arms {
                if let Some(g) = &arm.guard {
                    collect_borrowed(g, out);
                }
                collect_borrowed(&arm.body, out);
            }
        }
        HirExprKind::Binary { lhs, rhs, .. } => {
            collect_borrowed(lhs, out);
            collect_borrowed(rhs, out);
        }
        HirExprKind::Unary { op, expr } => {
            if matches!(op, UnOp::Ref) {
                if let HirExprKind::Var(Resolved::Local(id)) = &expr.kind {
                    out.insert(*id);
                }
            }
            collect_borrowed(expr, out);
        }
        HirExprKind::Field { base, .. } => collect_borrowed(base, out),
        HirExprKind::Index { base, index } => {
            collect_borrowed(base, out);
            collect_borrowed(index, out);
        }
        HirExprKind::Try(inner) | HirExprKind::Await(inner) | HirExprKind::Loop(inner) => {
            collect_borrowed(inner, out)
        }
        HirExprKind::Tuple(items) | HirExprKind::Array(items) | HirExprKind::Block(items) => {
            for it in items {
                collect_borrowed(it, out);
            }
        }
        HirExprKind::StructLit { fields, .. } => {
            for (_, v) in fields {
                collect_borrowed(v, out);
            }
        }
        HirExprKind::Return(v) => {
            if let Some(v) = v {
                collect_borrowed(v, out);
            }
        }
        HirExprKind::Cast { expr, .. } => collect_borrowed(expr, out),
    }
}

fn lower_function_instance(
    f: &HirFunction,
    cf: &CheckedFunction,
    ctx: &ModuleCtx,
    name: String,
    generic_args: Option<Vec<Ty>>,
) -> MResult<MirFunction> {
    let mut borrowed_binds = HashSet::new();
    collect_borrowed(&f.body, &mut borrowed_binds);

    let mut lw = FnLower {
        ctx,
        locals: Vec::new(),
        blocks: Vec::new(),
        cur: None,
        bind_map: HashMap::new(),
        alias_locals: HashSet::new(),
        borrowed_binds,
        generic_args,
        loops: Vec::new(),
        fn_name: f.name.clone(),
        owner_generics: f.generics.clone(),
        owner_bounds: f.bounds.clone(),
    };

    let mut params = Vec::new();
    for (i, bind) in f.params.iter().enumerate() {
        let raw_ty = cf.params.get(i).cloned().unwrap_or_else(Ty::unit);
        let ty = lw.concrete_ty(&raw_ty);
        let mt = lw.ctx.mir_ty(&ty, bind.span)?;
        let lid = lw.new_local(&bind.name, mt);
        lw.bind_map.insert(bind.id, lid);
        if matches!(ty, Ty::Ref(_)) || lw.borrowed_binds.contains(&bind.id) {
            lw.alias_locals.insert(lid);
        }
        params.push(lid);
    }
    // 被闭包可变捕获的参数在函数入口装箱：后续读写经 cell，签名仍用原参数槽位。
    let param_specs: Vec<(u32, Ty, Span)> = f
        .params
        .iter()
        .enumerate()
        .map(|(i, b)| {
            let raw = cf.params.get(i).cloned().unwrap_or_else(Ty::unit);
            (b.id, lw.concrete_ty(&raw), b.span)
        })
        .collect();
    let entry = lw.new_block();
    lw.cur = Some(entry);
    for (id, ty, span) in param_specs {
        if !lw.is_boxed(id) {
            continue;
        }
        let src = MirOperand::Copy(lw.lookup_local(id, span)?);
        let cell = lw.box_value(src, &ty, span)?;
        lw.bind_map.insert(id, cell);
    }
    let ret_ty = lw.concrete_ty(&cf.ret);
    let ret = lw.ctx.mir_ty(&ret_ty, f.span)?;

    // 闭包函数：从 env 对象槽位加载捕获值（槽 0 为代码地址，捕获从槽 1 起）。
        if let Some(caps) = ctx.extra_captures.borrow().get(&f.name).cloned() {
        let env_lid = params[0];
        for (i, (cap_id, cap_ty)) in caps.iter().enumerate() {
            let cty = subst_opt(cap_ty, &lw.generic_args);
            // boxed 捕获槽存的是 cell 指针：加载为 I64，read_bind/write_bind 会解引用。
            let (mty, size, signed) = if lw.is_boxed(*cap_id) {
                (MirTy::I64, 8, false)
            } else {
                lw.ctx.ptr_load_info(&cty, f.span)?
            };
            let lid = lw.new_local(&format!("__cap_{}", i), mty);
            lw.bind_map.insert(*cap_id, lid);
            if matches!(cty, Ty::Ref(_)) || lw.borrowed_binds.contains(cap_id) {
                lw.alias_locals.insert(lid);
            }
            let slot = lw.temp(MirTy::I64);
            lw.emit_stmt(MirStmt::Assign {
                dest: slot,
                value: MirRvalue::PtrOffset {
                    base: MirOperand::Copy(env_lid),
                    index: MirOperand::Const(MirConst::Int(8 * (i as i64 + 1))),
                    scale: 1,
                },
            });
            lw.emit_stmt(MirStmt::Assign {
                dest: lid,
                value: MirRvalue::Load {
                    ptr: MirOperand::Copy(slot),
                    size,
                    signed,
                },
            });
        }
    }

    let body = lw.lower_expr(&f.body)?;
    if lw.cur.is_some() {
        if ret == MirTy::Unit {
            lw.emit_term(MirTerminator::Return(None));
        } else {
            lw.emit_term(MirTerminator::Return(Some(body)));
        }
    }

    Ok(MirFunction {
        name,
        params,
        locals: lw.locals,
        ret,
        blocks: lw.blocks,
        entry,
    })
}

// ======================================================================
// 泛型单态化辅助
// ======================================================================

/// 把类型中的刚性泛型占位 `Rigid(i)` 替换为具体类型实参。
fn subst_rigid(ty: &Ty, args: &[Ty]) -> Ty {
    match ty {
        Ty::Rigid(v) => args
            .get(*v as usize)
            .cloned()
            .unwrap_or_else(|| ty.clone()),
        Ty::Con(_) | Ty::Var(_) | Ty::Never | Ty::Error => ty.clone(),
        Ty::Dyn { trait_name, bindings } => Ty::Dyn {
            trait_name: trait_name.clone(),
            bindings: bindings
                .iter()
                .map(|(n, t)| (n.clone(), subst_rigid(t, args)))
                .collect(),
        },
        Ty::App(name, a) => Ty::App(
            name.clone(),
            a.iter().map(|x| subst_rigid(x, args)).collect(),
        ),
        Ty::Tuple(es) => Ty::Tuple(es.iter().map(|x| subst_rigid(x, args)).collect()),
        Ty::Fun(ps, r) => Ty::Fun(
            ps.iter().map(|x| subst_rigid(x, args)).collect(),
            Box::new(subst_rigid(r, args)),
        ),
        Ty::Ref(inner) => Ty::Ref(Box::new(subst_rigid(inner, args))),
        Ty::Ptr(inner, m) => Ty::Ptr(Box::new(subst_rigid(inner, args)), *m),
        Ty::Constrained(inner, bounds) => {
            Ty::Constrained(Box::new(subst_rigid(inner, args)), bounds.clone())
        }
    }
}

fn subst_opt(ty: &Ty, args: &Option<Vec<Ty>>) -> Ty {
    match args {
        Some(a) => subst_rigid(ty, a),
        None => ty.clone(),
    }
}

fn sanitize_symbol(s: &str) -> String {
    s.chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .collect()
}

/// 类型实参 → 链接符号安全的唯一后缀。
fn mangle_ty(ty: &Ty, span: Span) -> MResult<String> {
    Ok(match ty {
        Ty::Con(n) => sanitize_symbol(n),
        Ty::App(n, args) => {
            let mut out = sanitize_symbol(n);
            for a in args {
                out.push('_');
                out.push_str(&mangle_ty(a, span)?);
            }
            out
        }
        Ty::Tuple(es) => {
            if es.is_empty() {
                "unit".to_string()
            } else {
                let mut out = "tuple".to_string();
                for e in es {
                    out.push('_');
                    out.push_str(&mangle_ty(e, span)?);
                }
                out
            }
        }
        Ty::Ref(inner) => format!("ref_{}", mangle_ty(inner, span)?),
        Ty::Ptr(inner, m) => format!("ptr{}_{}", if *m { "m" } else { "c" }, mangle_ty(inner, span)?),
        Ty::Constrained(inner, _) => mangle_ty(inner, span)?,
        Ty::Dyn { trait_name, bindings } => {
            let mut out = format!("dyn_{}", sanitize_symbol(trait_name));
            for (n, t) in bindings {
                out.push_str("__");
                out.push_str(&sanitize_symbol(n));
                out.push('_');
                out.push_str(&mangle_ty(t, span)?);
            }
            out
        }
        Ty::Never => "never".to_string(),
        Ty::Rigid(_) | Ty::Var(_) => {
            return Err(err("无法单态化：存在未具体化的类型变量或泛型参数", span))
        }
        Ty::Fun(ps, r) => {
            let mut out = "fn".to_string();
            for p in ps {
                out.push('_');
                out.push_str(&mangle_ty(p, span)?);
            }
            out.push_str("_to_");
            out.push_str(&mangle_ty(r, span)?);
            out
        }
        Ty::Error => return Err(err("无法单态化：类型推导失败的类型", span)),
    })
}

fn mangle_type_args(args: &[Ty], span: Span) -> MResult<String> {
    let mut out = String::new();
    for (i, a) in args.iter().enumerate() {
        if i > 0 {
            out.push_str("__");
        }
        out.push_str(&mangle_ty(a, span)?);
    }
    Ok(out)
}

/// 从调用点的实参/返回类型反推泛型函数的类型实参。
fn infer_generic_call_args(
    f: &HirFunction,
    arg_types: &[Ty],
    ret_ty: &Ty,
    span: Span,
) -> MResult<Vec<Ty>> {
    if arg_types.len() != f.param_types.len() {
        return Err(err(
            format!(
                "调用泛型函数 `{}` 参数个数不匹配：期待 {}，实际 {}",
                f.name,
                f.param_types.len(),
                arg_types.len()
            ),
            span,
        ));
    }
    let generics: HashSet<&str> = f.generics.iter().map(|s| s.as_str()).collect();
    let mut bindings: HashMap<String, Ty> = HashMap::new();
    for (ht, at) in f.param_types.iter().zip(arg_types.iter()) {
        bind_htype(ht, at, &generics, &mut bindings);
    }
    if let Some(ht) = &f.ret {
        bind_htype(ht, ret_ty, &generics, &mut bindings);
    }
    let mut out = Vec::with_capacity(f.generics.len());
    for g in &f.generics {
        let ty = bindings.get(g).cloned().ok_or_else(|| {
            err(
                format!(
                    "无法从调用点推导泛型函数 `{}` 的类型参数 `{}`",
                    f.name, g
                ),
                span,
            )
        })?;
        if matches!(ty, Ty::Rigid(_) | Ty::Var(_)) {
            return Err(err(
                format!(
                    "泛型函数 `{}` 的类型参数 `{}` 未被具体化",
                    f.name, g
                ),
                span,
            ));
        }
        out.push(ty);
    }
    Ok(out)
}

fn bind_htype(
    h: &HType,
    actual: &Ty,
    generics: &HashSet<&str>,
    out: &mut HashMap<String, Ty>,
) {
    match h {
        HType::Infer | HType::Never | HType::Dyn { .. } => {}
        HType::Var(name) => {
            if generics.contains(name.as_str()) {
                out.entry(name.clone()).or_insert_with(|| actual.clone());
            }
        }
        HType::Named { path, args } => {
            if args.is_empty() && path.len() == 1 && generics.contains(path[0].as_str()) {
                out.entry(path[0].clone()).or_insert_with(|| actual.clone());
                return;
            }
            if args.is_empty() {
                return;
            }
            let name = path.join("::");
            if let Ty::App(n, a) = actual {
                if n == &name && a.len() == args.len() {
                    for (ha, ta) in args.iter().zip(a.iter()) {
                        bind_htype(ha, ta, generics, out);
                    }
                }
            }
        }
        HType::Ref(inner) => match actual {
            Ty::Ref(t) => bind_htype(inner, t, generics, out),
            other => bind_htype(inner, other, generics, out),
        },
        HType::Ptr { inner, .. } => match actual {
            Ty::Ptr(t, _) => bind_htype(inner, t, generics, out),
            other => bind_htype(inner, other, generics, out),
        },
        HType::Tuple(es) => {
            if let Ty::Tuple(at) = actual {
                for (he, te) in es.iter().zip(at.iter()) {
                    bind_htype(he, te, generics, out);
                }
            }
        }
        HType::Slice(inner) | HType::Array(inner) => {
            if let Ty::App(n, a) = actual {
                if n == "List" {
                    if let Some(elem) = a.first() {
                        bind_htype(inner, elem, generics, out);
                    }
                }
            }
        }
        HType::Fn { params, ret } => {
            // 函数值/闭包暂不走代码生成；这里只做结构匹配为后续预留。
            if let Ty::Fun(ap, ar) = actual {
                for (hp, tp) in params.iter().zip(ap.iter()) {
                    bind_htype(hp, tp, generics, out);
                }
                bind_htype(ret, ar, generics, out);
            }
        }
    }
}
