//! Hindley-Milner 算法 W（含泛型签名刚性检查、trait 约束求解、穷尽性检查入口）。
//!
//! `infer(env, expr) -> (Subst, Ty)`：在当前环境下推导表达式类型，
//! 返回本次推导产生的替换与该表达式的类型。let 绑定做泛化，
//! 变量引用做实例化，二元/调用等通过 unify 约束。

use std::collections::{HashMap, HashSet};
use std::fmt;

use konlina_syntax::ast::{BinOp, Literal, UnOp};
use konlina_syntax::token::Span;

use crate::exhaust::{analyze_match, CtorInfo};
use crate::hir::*;
use std::rc::Rc;

use crate::type_::{apply_deep, apply_env, apply_env_live, compose, Env, Scheme, Subst, Ty, TyVar};
use crate::unify::{unify, UnifyError};

/// fresh 变量从高位开始，避免与全局方案中量化的低位变量冲突。
const FRESH_BASE: TyVar = 100_000;

/// 内建 trait：允许出现在 bound 与 impl 中，但无需程序内声明。
const BUILTIN_TRAITS: &[&str] = &[
    "Ord", "PartialOrd", "Eq", "PartialEq", "Clone", "Copy", "Debug", "Display", "Hash", "Num",
    "Default",
];

#[derive(Debug, Clone, PartialEq)]
pub enum InferError {
    Unify(UnifyError, Span),
    Unbound(String, Span),
    NotAFunction(Ty, Span),
    BadField { ty: Ty, field: String, span: Span },
    InvalidPattern(Span),
    NonExhaustive { witness: String, span: Span },
    Custom(String, Span),
}

pub type IResult<T> = Result<T, InferError>;

impl fmt::Display for InferError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            InferError::Unify(e, span) => write!(f, "{} at {}", e, span),
            InferError::Unbound(name, span) => write!(f, "unbound name `{}` at {}", name, span),
            InferError::NotAFunction(ty, span) => write!(f, "not a function: {:?} at {}", ty, span),
            InferError::BadField { ty, field, span } => {
                write!(f, "no field `{}` on {:?} at {}", field, ty, span)
            }
            InferError::InvalidPattern(span) => write!(f, "invalid pattern at {}", span),
            InferError::NonExhaustive { witness, span } => {
                write!(f, "non-exhaustive match: missing pattern `{}` at {}", witness, span)
            }
            InferError::Custom(msg, span) => write!(f, "{} at {}", msg, span),
        }
    }
}

impl std::error::Error for InferError {}

/// 类型检查阶段产生的非致命诊断（不可达分支等）。
#[derive(Debug, Clone, PartialEq)]
pub struct Warning {
    pub message: String,
    pub span: Span,
}

impl fmt::Display for Warning {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "warning: {} at {}", self.message, self.span)
    }
}

/// 顶层函数推导结果。
#[derive(Debug, Clone, PartialEq)]
pub struct CheckedFunction {
    pub name: String,
    /// 泛化后的顶层签名。
    pub scheme: Scheme,
    pub body_ty: Ty,
    /// 实例化并求解后的参数类型（供后端使用，与 HIR params 一一对应）。
    pub params: Vec<Ty>,
    /// 实例化并求解后的返回类型（供后端使用）。
    pub ret: Ty,
}

/// 类型检查的完整产物：函数签名 + 表达式/绑定类型标注 + 警告。
#[derive(Debug, Clone, Default)]
pub struct CheckedProgram {
    pub functions: Vec<CheckedFunction>,
    /// 每个表达式节点推导出的最终类型。
    pub expr_types: HashMap<ExprId, Ty>,
    /// 每个局部绑定（参数 / let / 模式绑定）的最终类型。
    pub bind_types: HashMap<BindId, Ty>,
    /// 不可达分支等非致命警告。
    pub warnings: Vec<Warning>,
    /// `Self` 约束不满足而跳过函数体检查的合成默认方法名（MIR 不为其生成代码）。
    pub skipped_fns: HashSet<String>,
    /// `&Concrete → &dyn Trait` 强制转换记录：表达式 id → (具体类型, trait 规范名)。
    /// 该表达式在 `expr_types` 中的类型已是强制后的 `&dyn Trait`；MIR 降级时据此包一层
    /// `(data, vtable)` cell。
    pub dyn_coerces: HashMap<ExprId, (Ty, String)>,
}

/// 便捷入口：从 AST 程序直接推导所有函数的类型。
pub fn check(program: &HirProgram) -> IResult<Vec<CheckedFunction>> {
    Ok(check_detailed(program)?.functions)
}

/// 完整检查：同时返回表达式与绑定的类型标注，供 MIR 降级与后端使用。
pub fn check_detailed(program: &HirProgram) -> IResult<CheckedProgram> {
    let mut inf = Inferencer::new(program);
    let functions = inf.check_program(program)?;
    Ok(CheckedProgram {
        functions,
        expr_types: inf.expr_types,
        bind_types: inf.bind_types,
        warnings: inf.warnings,
        skipped_fns: inf.skipped_fns,
        dyn_coerces: inf.dyn_coerces,
    })
}

/// 类型检查并把最终类型回填到 HIR 节点（`HirExpr.ty` / `Bind.ty`）。
pub fn check_annotated(program: &mut HirProgram) -> IResult<CheckedProgram> {
    let mut checked = check_detailed(program)?;
    crate::annotate::annotate_program(program, &checked.expr_types, &checked.bind_types);
    // 类型已知后把 `?` / `??` / `?.` 脱糖为基于 std Option/Result 的 match/return。
    crate::desugar::desugar_program(
        program,
        &checked.functions,
        &mut checked.expr_types,
        &mut checked.bind_types,
    );
    Ok(checked)
}

/// 枚举变体的静态信息，供模式检查还原字段类型。
#[derive(Debug, Clone)]
struct VariantInfo {
    enum_name: String,
    generics: Vec<String>,
    tuple_fields: Vec<HType>,
    named_fields: Vec<(String, HType)>,
}

#[derive(Debug, Clone)]
struct VariantDecl {
    name: String,
    tuple_fields: Vec<HType>,
    named_fields: Vec<(String, HType)>,
}

#[derive(Debug, Clone)]
struct EnumDecl {
    generics: Vec<String>,
    variants: Vec<VariantDecl>,
}

#[derive(Debug, Clone)]
struct TraitMethodInfo {
    generics: Vec<String>,
    /// 含接收者 `self`（若有）。
    params: Vec<HType>,
    ret: Option<HType>,
    /// 方法级 `where Self: ...` 约束（如 `cycle` 的 `where Self: Clone`）。
    self_bounds: Vec<String>,
    has_default: bool,
}

#[derive(Debug, Clone)]
struct TraitInfo {
    supertraits: Vec<String>,
    generics: Vec<String>,
    assoc_types: Vec<(String, Option<HType>, Vec<String>)>,
    methods: HashMap<String, TraitMethodInfo>,
}

#[derive(Debug, Clone)]
struct ImplInfo {
    trait_name: Option<String>,
    target: String,
    target_args: Vec<HType>,
    /// impl 块的泛型参数名（如 `impl<T> ...` 的 `["T"]`）。
    generics: Vec<String>,
    /// impl 块泛型参数的 trait 约束（与 `generics` 一一对应）。
    generic_bounds: Vec<(String, Vec<String>)>,
    in_std: bool,
    assoc_types: Vec<(String, HType)>,
    methods: Vec<String>,
    span: Span,
}

/// 函数原始 HIR 签名（trait 方法一致性校验与默认方法派发用）。
#[derive(Debug, Clone)]
struct FnHirSig {
    generics: Vec<String>,
    params: Vec<HType>,
    ret: Option<HType>,
    span: Span,
}

/// 类型检查器：持有 fresh 计数器、全局符号表、类型声明、trait/impl 注册表。
pub struct Inferencer {
    fresh: TyVar,
    globals: HashMap<String, Scheme>,
    /// 结构体规范名 -> 字段（类型中的声明泛型为 Var(i)）。
    struct_fields: HashMap<String, Vec<(String, Ty)>>,
    /// 结构体规范名 -> (泛型名, 字段声明)，供字面量校验并推导泛型实参。
    struct_decls: HashMap<String, (Vec<String>, Vec<(String, HType)>)>,
    /// 枚举规范名 -> (变体名, 字段个数)。
    enum_variants: HashMap<String, Vec<(String, usize)>>,
    /// 变体规范键 `Enum::Variant` -> 字段类型信息（供模式检查）。
    variant_info: HashMap<String, VariantInfo>,
    /// 枚举规范名 -> 声明（穷尽性检查用）。
    enum_defs: HashMap<String, EnumDecl>,
    /// 全局函数名 -> 泛型约束模板 `(量化变量, trait 名列表)`。
    fn_bounds: HashMap<String, Vec<(TyVar, Vec<String>)>>,
    /// 函数名 -> 方法级 `where Self: ...` 约束（trait 默认方法合成体）。
    fn_self_bounds: HashMap<String, Vec<String>>,
    /// 因 `Self` 约束不满足而跳过函数体检查的合成默认方法名（MIR 也不同步生成）。
    skipped_fns: HashSet<String>,
    /// trait 规范名 -> 信息。
    traits: HashMap<String, TraitInfo>,
    /// 所有 impl 块。
    impls: Vec<ImplInfo>,
    /// 目标类型 -> (方法短名 -> 方法函数规范名)。
    impl_methods: HashMap<String, HashMap<String, String>>,
    /// 函数规范名 -> 原始 HIR 签名。
    fn_htypes: HashMap<String, FnHirSig>,
    /// 用户 impl：类型名 -> 实现的 trait 名列表。
    user_impls: HashMap<String, Vec<String>>,
    /// 当前函数的声明返回类型；`return` 用它约束返回值。
    current_ret: Option<Ty>,
    /// 当前泛型函数的各泛型参数边界（按泛型下标）。
    current_generics: Vec<Vec<String>>,
    /// 当前泛型函数的泛型参数名（按下标）；用于把函数体内类型标注里的 `T` 解析成 `Rigid(i)`。
    current_generic_names: Vec<String>,
    /// 待判定的 trait 约束 `(trait 名, 类型, span)`；在函数末尾用最终替换解析。
    pending_preds: Vec<(String, Ty, Span)>,
    /// 非致命警告。
    pub warnings: Vec<Warning>,
    /// 表达式 id → 推导出的类型（含未求解变量，函数结束时统一应用最终替换）。
    pub expr_types: HashMap<ExprId, Ty>,
    /// 绑定 id → 推导出的类型（同上）。
    pub bind_types: HashMap<BindId, Ty>,
    /// `&Concrete → &dyn Trait` 强制转换记录（表达式 id → (具体类型, trait 名)）。
    pub dyn_coerces: HashMap<ExprId, (Ty, String)>,
    /// 记录顺序（check_function 末尾按函数区间把最终替换应用到新记录上）。
    dyn_coerce_log: Vec<ExprId>,
}

impl Inferencer {
    /// 从 HIR 程序构建检查器：内建符号、全局函数签名、struct/enum/trait/impl 注册表。
    pub fn new(program: &HirProgram) -> Self {
        let mut inf = Inferencer {
            fresh: FRESH_BASE,
            globals: HashMap::new(),
            struct_fields: HashMap::new(),
            struct_decls: HashMap::new(),
            enum_variants: HashMap::new(),
            variant_info: HashMap::new(),
            enum_defs: HashMap::new(),
            fn_bounds: HashMap::new(),
            fn_self_bounds: HashMap::new(),
            skipped_fns: HashSet::new(),
            traits: HashMap::new(),
            impls: Vec::new(),
            impl_methods: HashMap::new(),
            fn_htypes: HashMap::new(),
            user_impls: HashMap::new(),
            current_ret: None,
            current_generics: Vec::new(),
            current_generic_names: Vec::new(),
            pending_preds: Vec::new(),
            warnings: Vec::new(),
            expr_types: HashMap::new(),
            bind_types: HashMap::new(),
            dyn_coerces: HashMap::new(),
            dyn_coerce_log: Vec::new(),
        };
        inf.register_builtins();
        inf.register_program(program);
        inf
    }

    fn register_builtins(&mut self) {
        // 唯一保留的语言内建：`print`（需按实参类型分派到不同运行时打印函数）。
        // 其余原 std 能力（sqrt/gc/error/输入等）已迁到 std/ 模块，经 extern "C" 或普通函数实现。
        let t = Ty::Var(0);
        self.globals.insert(
            "print".into(),
            Scheme { vars: vec![0], ty: Ty::Fun(vec![t], Box::new(Ty::unit())) },
        );
        // `Option` / `Result` 已迁到 std::option / std::result，作为普通泛型枚举
        // 随标准库 HIR 注册；裸构造器名 `Some/None/Ok/Err` 由前端路径规范化映射。
    }

    fn register_enum(&mut self, name: &str, generics: &[String], variants: Vec<VariantDecl>) {
        let gen_names: Vec<String> = generics.to_vec();
        let var_map: HashMap<String, Ty> = gen_names
            .iter()
            .enumerate()
            .map(|(i, g)| (g.clone(), Ty::Var(i as TyVar)))
            .collect();
        let result_generics: Vec<Ty> =
            (0..gen_names.len() as TyVar).map(Ty::Var).collect();
        let scheme_vars: Vec<TyVar> = (0..gen_names.len() as TyVar).collect();

        let mut enum_variants = Vec::new();
        for v in &variants {
            let key = format!("{}::{}", name, v.name);
            self.variant_info.insert(
                key.clone(),
                VariantInfo {
                    enum_name: name.to_string(),
                    generics: gen_names.clone(),
                    tuple_fields: v.tuple_fields.clone(),
                    named_fields: v.named_fields.clone(),
                },
            );
            let fields: Vec<Ty> = if !v.tuple_fields.is_empty() {
                v.tuple_fields.iter().map(|t| resolve_hty(t, &var_map)).collect()
            } else {
                v.named_fields.iter().map(|(_, t)| resolve_hty(t, &var_map)).collect()
            };
            let result = Ty::App(name.to_string(), result_generics.clone());
            let ty = if fields.is_empty() {
                result
            } else {
                Ty::Fun(fields, Box::new(result))
            };
            self.globals
                .insert(key, Scheme { vars: scheme_vars.clone(), ty });
            enum_variants.push((v.name.clone(), v.tuple_fields.len().max(v.named_fields.len())));
        }
        self.enum_variants.insert(name.to_string(), enum_variants);
        self.enum_defs
            .insert(name.to_string(), EnumDecl { generics: gen_names, variants });
    }

    fn register_program(&mut self, program: &HirProgram) {
        let mut fresh = self.fresh;

        for item in &program.items {
            match item {
                HirItem::Function(f) => {
                    let (scheme, next) = function_scheme(f, fresh);
                    fresh = next;
                    let bounds = f
                        .bounds
                        .iter()
                        .enumerate()
                        .filter(|(_, bs)| !bs.is_empty())
                        .map(|(i, bs)| (i as TyVar, bs.clone()))
                        .collect();
                    self.fn_bounds.insert(f.name.clone(), bounds);
                    if !f.self_bounds.is_empty() {
                        self.fn_self_bounds.insert(f.name.clone(), f.self_bounds.clone());
                    }
                    self.fn_htypes.insert(
                        f.name.clone(),
                        FnHirSig {
                            generics: f.generics.clone(),
                            params: f.param_types.clone(),
                            ret: f.ret.clone(),
                            span: f.span,
                        },
                    );
                    self.globals.insert(f.name.clone(), scheme);
                }
                HirItem::Const(c) => {
                    let ty = match &c.ty {
                        Some(t) => hir_ty_to_ty(t, &[]),
                        None => {
                            let v = fresh;
                            fresh += 1;
                            Ty::Var(v)
                        }
                    };
                    self.globals.insert(c.name.clone(), Scheme::mono(ty));
                }
                HirItem::Struct(s) => {
                    let fields = s
                        .fields
                        .iter()
                        .map(|(n, t)| (n.clone(), hir_ty_to_ty(t, &s.generics)))
                        .collect();
                    self.struct_fields.insert(s.name.clone(), fields);
                    self.struct_decls
                        .insert(s.name.clone(), (s.generics.clone(), s.fields.clone()));
                }
                HirItem::Enum(e) => {
                    let vds: Vec<VariantDecl> = e
                        .variants
                        .iter()
                        .map(|v| VariantDecl {
                            name: v.name.clone(),
                            tuple_fields: v.fields.clone(),
                            named_fields: v.named_fields.clone(),
                        })
                        .collect();
                    self.register_enum(&e.name, &e.generics, vds);
                }
                HirItem::Trait(t) => {
                    let mut methods = HashMap::new();
                    for m in &t.methods {
                        methods.insert(
                            m.name.clone(),
                            TraitMethodInfo {
                                generics: m.generics.clone(),
                                params: m.param_types.clone(),
                                ret: m.ret.clone(),
                                self_bounds: m.self_bounds.clone(),
                                has_default: m.has_default,
                            },
                        );
                    }
                    self.traits.insert(
                        t.name.clone(),
                        TraitInfo {
                            supertraits: t.supertraits.clone(),
                            generics: t.generics.clone(),
                            assoc_types: t.assoc_types.clone(),
                            methods,
                        },
                    );
                }
                HirItem::Impl(im) => {
                    self.impls.push(ImplInfo {
                        trait_name: im.trait_name.clone(),
                        target: im.target.clone(),
                        target_args: im.target_args.clone(),
                        generics: im.generics.clone(),
                        generic_bounds: im.generic_bounds.clone(),
                        in_std: im.in_std,
                        assoc_types: im.assoc_types.clone(),
                        methods: im.methods.clone(),
                        span: im.span,
                    });
                }
                HirItem::Extern(e) => {
                    let params: Vec<Ty> = e
                        .params
                        .iter()
                        .map(|t| hir_ty_to_ty(t, &[]))
                        .collect();
                    let ret = match &e.ret {
                        Some(t) => hir_ty_to_ty(t, &[]),
                        None => Ty::unit(),
                    };
                    self.globals.insert(
                        e.name.clone(),
                        Scheme::mono(Ty::Fun(params, Box::new(ret))),
                    );
                }
                HirItem::Use(_) => {}
            }
        }
        self.fresh = fresh;

        // impl 方法索引与 trait 关系表
        let impls = self.impls.clone();
        for im in &impls {
            let prefix = format!("{}::", im.target);
            for m in &im.methods {
                let short = m.strip_prefix(&prefix).unwrap_or(m).to_string();
                self.impl_methods
                    .entry(im.target.clone())
                    .or_default()
                    .insert(short, m.clone());
            }
            if let Some(tr) = &im.trait_name {
                self.user_impls.entry(im.target.clone()).or_default().push(tr.clone());
            }
        }
    }

    /// 校验 trait 声明与 impl 块：supertrait、方法集合与签名、关联类型。
    fn validate_declarations(&self) -> IResult<()> {
        // 一致性校验：
        // - orphan 规则：用户代码不能为外部类型（std/内建）实现外部 trait（std 自身 impl 放行）；
        // - overlap 规则：同一 trait 对同一目标类型的多个 impl 若泛型实参模式可相交即重叠报错；
        // - 同一目标上方法名不能重复（代码生成按 `Target::method` 生成符号，会撞符号）。
        let mut trait_impls: HashMap<(String, String), (Span, Ty)> = HashMap::new();
        let mut method_owners: HashMap<(String, String), Span> = HashMap::new();
        for (idx, im) in self.impls.iter().enumerate() {
            if let Some(tn) = &im.trait_name {
                let trait_external =
                    tn.starts_with("std::") || BUILTIN_TRAITS.contains(&tn.as_str());
                let target_external = is_external_type_name(&im.target);
                if trait_external && target_external && !im.in_std {
                    return Err(InferError::Custom(
                        format!(
                            "孤儿规则：不能为外部类型 `{}` 实现外部 trait `{}`",
                            im.target, tn
                        ),
                        im.span,
                    ));
                }
                let pat = self.impl_target_pattern(im, idx);
                if let Some((_prev_span, prev_pat)) =
                    trait_impls.insert((im.target.clone(), tn.clone()), (im.span, pat.clone()))
                {
                    let overlap = unify(&prev_pat, &pat).is_ok();
                    let msg = if overlap {
                        format!(
                            "泛型 impl 重叠（重复实现 trait `{}` for `{}`）：存在可相交的 impl",
                            tn, im.target
                        )
                    } else {
                        format!(
                            "重复实现 trait `{}` for `{}`（同一泛型目标暂不支持特化/多个 impl）",
                            tn, im.target
                        )
                    };
                    return Err(InferError::Custom(msg, im.span));
                }
                // 同一 impl 内关联类型绑定不得重复
                let mut seen_assoc: HashSet<&str> = HashSet::new();
                for (an, _) in &im.assoc_types {
                    if !seen_assoc.insert(an.as_str()) {
                        return Err(InferError::Custom(
                            format!("重复绑定关联类型 `{}`", an),
                            im.span,
                        ));
                    }
                }
            }
            let prefix = format!("{}::", im.target);
            for m in &im.methods {
                let short = m.strip_prefix(&prefix).unwrap_or(m).to_string();
                if method_owners
                    .insert((im.target.clone(), short.clone()), im.span)
                    .is_some()
                {
                    return Err(InferError::Custom(
                        format!("类型 `{}` 上重复定义方法 `{}`", im.target, short),
                        im.span,
                    ));
                }
            }
        }
        // trait 声明的 supertrait 必须存在
        for (tname, tinfo) in &self.traits {
            for st in &tinfo.supertraits {
                if !self.traits.contains_key(st) && !BUILTIN_TRAITS.contains(&st.as_str()) {
                    return Err(InferError::Custom(
                        format!("trait `{}` 的超 trait `{}` 未定义", tname, st),
                        Span::dummy(),
                    ));
                }
            }
        }

        for im in &self.impls {
            let Some(tn) = &im.trait_name else {
                continue;
            };
            if let Some(tinfo) = self.traits.get(tn) {
                // 1) supertrait 必须已实现（要求显式 impl 或内建实现，不能借当前 impl 自证）
                for st in &tinfo.supertraits {
                    if !self.has_explicit_impl(&im.target, st) {
                        return Err(InferError::Custom(
                            format!(
                                "`impl {} for {}` 缺少 supertrait `{}` 的实现",
                                tn, im.target, st
                            ),
                            im.span,
                        ));
                    }
                }

                // 3) 关联类型（含 trait 声明的 bounds 校验）
                let mut im_vars: HashMap<String, Ty> = im
                    .generics
                    .iter()
                    .enumerate()
                    .map(|(i, g)| (g.clone(), Ty::Var(i as TyVar)))
                    .collect();
                // trait 侧默认值里可能引用 `Self`，映射到目标类型（泛型实参与 impl_vars 同号）。
                im_vars.insert("Self".into(), impl_self_ty(im, 0));
                for (an, default, bounds) in &tinfo.assoc_types {
                    let bound_ht = im
                        .assoc_types
                        .iter()
                        .find(|(n, _)| n == an)
                        .map(|(_, h)| h.clone())
                        .or_else(|| default.clone());
                    let Some(h) = bound_ht else {
                        return Err(InferError::Custom(
                            format!(
                                "`impl {} for {}` 缺少关联类型 `{}`",
                                tn, im.target, an
                            ),
                            im.span,
                        ));
                    };
                    let bound_ty = resolve_hty(&h, &im_vars);
                    for btr in bounds {
                        if !self.satisfies(&bound_ty, btr) {
                            return Err(InferError::Custom(
                                format!(
                                    "`impl {} for {}` 的关联类型 `{} = {:?}` 不满足约束 `{}`",
                                    tn, im.target, an, bound_ty, btr
                                ),
                                im.span,
                            ));
                        }
                    }
                }
                for (an, _) in &im.assoc_types {
                    if !tinfo.assoc_types.iter().any(|(n, ..)| n == an) {
                        return Err(InferError::Custom(
                            format!("关联类型 `{}` 不在 trait `{}` 的声明中", an, tn),
                            im.span,
                        ));
                    }
                }

                // 2) 方法集合与方法签名
                let prefix = format!("{}::", im.target);
                let mut impl_short: HashMap<String, String> = HashMap::new();
                for m in &im.methods {
                    let short = m.strip_prefix(&prefix).unwrap_or(m).to_string();
                    impl_short.insert(short, m.clone());
                }
                for (mname, expected) in &tinfo.methods {
                    match impl_short.get(mname) {
                        Some(fn_name) => {
                            self.check_method_conformance(tn, tinfo, mname, expected, im, fn_name)?;
                        }
                        None if expected.has_default => {}
                        None => {
                            return Err(InferError::Custom(
                                format!(
                                    "`impl {} for {}` 缺少必需方法 `{}`",
                                    tn, im.target, mname
                                ),
                                im.span,
                            ))
                        }
                    }
                }
                for short in impl_short.keys() {
                    if !tinfo.methods.contains_key(short) {
                        return Err(InferError::Custom(
                            format!(
                                "方法 `{}` 不在 trait `{}` 的声明中",
                                short, tn
                            ),
                            im.span,
                        ));
                    }
                }

            } else if !BUILTIN_TRAITS.contains(&tn.as_str()) {
                return Err(InferError::Custom(
                    format!("未知 trait `{}`", tn),
                    im.span,
                ));
            }
        }
        Ok(())
    }

    fn check_method_conformance(
        &self,
        tname: &str,
        tinfo: &TraitInfo,
        mname: &str,
        expected: &TraitMethodInfo,
        im: &ImplInfo,
        fn_name: &str,
    ) -> IResult<()> {
        let Some(sig) = self.fn_htypes.get(fn_name) else {
            return Ok(());
        };
        let mut tvars: HashMap<String, Ty> = HashMap::new();
        for (i, g) in tinfo.generics.iter().enumerate() {
            tvars.insert(g.clone(), Ty::Var(i as TyVar));
        }
        for (i, g) in expected.generics.iter().enumerate() {
            tvars.insert(g.clone(), Ty::Var(8000 + i as TyVar));
        }
        tvars.insert("Self".into(), impl_self_ty(im, 7000));
        // 关联类型绑定里的 impl 泛型参数（如 `type Item = I::Item`）必须映射到与 `Self`
        // 相同的 7000 号变量，否则 `I::Item` 会退化成未知具名类型而无法与方法签名统一。
        let assoc_map: HashMap<String, Ty> = im
            .generics
            .iter()
            .enumerate()
            .map(|(i, g)| (g.clone(), Ty::Var(7000 + i as TyVar)))
            .collect();
        for (an, default, _bounds) in &tinfo.assoc_types {
            let own = im
                .assoc_types
                .iter()
                .find(|(n, _)| n == an)
                .map(|(_, h)| h.clone());
            let resolved = if let Some(h) = own {
                resolve_hty(&h, &assoc_map)
            } else if let Some(h) = default {
                // trait 侧默认值可能引用 `Self` / trait 泛型，用完整的 tvars 解析。
                resolve_hty(h, &tvars)
            } else {
                continue;
            };
            tvars.insert(format!("Self::{}", an), resolved);
        }
        let exp_params: Vec<Ty> = expected.params.iter().map(|h| resolve_hty(h, &tvars)).collect();
        let exp_ret = expected
            .ret
            .as_ref()
            .map(|h| resolve_hty(h, &tvars))
            .unwrap_or_else(Ty::unit);

        let mut ivars: HashMap<String, Ty> = HashMap::new();
        for (i, g) in sig.generics.iter().enumerate() {
            ivars.insert(g.clone(), Ty::Var(9000 + i as TyVar));
        }
        let act_params: Vec<Ty> = sig.params.iter().map(|h| resolve_hty(h, &ivars)).collect();
        let act_ret = sig
            .ret
            .as_ref()
            .map(|h| resolve_hty(h, &ivars))
            .unwrap_or_else(Ty::unit);

        if act_params.len() != exp_params.len() {
            return Err(InferError::Custom(
                format!(
                    "方法 `{}` 参数个数与 trait `{}` 声明不一致：期待 {}，实际 {}",
                    mname,
                    tname,
                    exp_params.len(),
                    act_params.len()
                ),
                sig.span,
            ));
        }
        for (i, (a, e)) in act_params.iter().zip(exp_params.iter()).enumerate() {
            if unify(a, e).is_err() {
                return Err(InferError::Custom(
                    format!(
                        "方法 `{}` 第 {} 个参数类型与 trait `{}` 声明不一致",
                        mname,
                        i + 1,
                        tname
                    ),
                    sig.span,
                ));
            }
        }
        if unify(&act_ret, &exp_ret).is_err() {
            return Err(InferError::Custom(
                format!(
                    "方法 `{}` 返回类型与 trait `{}` 声明不一致（实际 {:?}，声明 {:?}）",
                    mname, tname, act_ret, exp_ret
                ),
                sig.span,
            ));
        }
        Ok(())
    }

    /// 把 impl 目标类型表示为带专属类型变量的模式（每个 impl 用互不相同的变量段），
    /// 用于 overlap 检测：两个模式可合一即存在共同实例（重叠）。
    fn impl_target_pattern(&self, im: &ImplInfo, idx: usize) -> Ty {
        let base = 100_000u32 + (idx as u32) * 64;
        let vars: HashMap<String, Ty> = im
            .generics
            .iter()
            .enumerate()
            .map(|(i, g)| (g.clone(), Ty::Var(base + i as TyVar)))
            .collect();
        let args: Vec<Ty> = im
            .target_args
            .iter()
            .map(|h| resolve_hty(h, &vars))
            .collect();
        Ty::App(im.target.clone(), args)
    }

    /// 目标类型是否显式实现了某 trait（自身有对应 impl，或内建实现）。
    fn has_explicit_impl(&self, target: &str, tr: &str) -> bool {
        if let Some(ts) = self.user_impls.get(target) {
            if ts.iter().any(|t| t == tr) {
                return true;
            }
        }
        let last = target.rsplit("::").next().unwrap_or(target);
        self.user_impls
            .get(last)
            .map(|ts| ts.iter().any(|t| t == tr))
            .unwrap_or(false)
            || is_builtin_impl(last, tr)
    }

    /// 把类型标注解析为推导类型：当前泛型参数名映射为刚性占位 `Rigid(i)`，
    /// 这样泛型体里的 `let x: T` / `0 as *mut T` 等标注不会被当成未知的具名类型。
    fn resolve_current_ht(&self, ht: &HType) -> Ty {
        let vars: HashMap<String, Ty> = self
            .current_generic_names
            .iter()
            .enumerate()
            .map(|(i, g)| (g.clone(), Ty::Rigid(i as TyVar)))
            .collect();
        resolve_hty(ht, &vars)
    }

    /// 递归归约关联类型投影：把 `__proj__Item(具体类型)` 解析为对应 impl 的关联类型绑定。
    fn normalize_ty(&self, ty: &Ty) -> Ty {
        match ty {
            Ty::App(name, args) => {
                let new_args: Vec<Ty> = args.iter().map(|a| self.normalize_ty(a)).collect();
                if let Some(assoc) = name.strip_prefix("__proj__") {
                    if new_args.len() == 1 {
                        if let Some(t) = self.lookup_assoc_type(&new_args[0], assoc) {
                            return self.normalize_ty(&t);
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
                    .map(|(n, t)| (n.clone(), self.normalize_ty(t)))
                    .collect(),
            },
            Ty::Tuple(es) => Ty::Tuple(es.iter().map(|e| self.normalize_ty(e)).collect()),
            Ty::Fun(ps, r) => Ty::Fun(
                ps.iter().map(|p| self.normalize_ty(p)).collect(),
                Box::new(self.normalize_ty(r)),
            ),
            Ty::Ref(inner) => Ty::Ref(Box::new(self.normalize_ty(inner))),
            Ty::Ptr(inner, m) => Ty::Ptr(Box::new(self.normalize_ty(inner)), *m),
            Ty::Constrained(inner, b) => {
                Ty::Constrained(Box::new(self.normalize_ty(inner)), b.clone())
            }
        }
    }

    /// 在 impl 表中查找目标类型的关联类型绑定（如 `impl It for C { type Item = i32; }`）。
    fn lookup_assoc_type(&self, concrete: &Ty, assoc: &str) -> Option<Ty> {
        let base = strip_refs(concrete);
        // `dyn Trait<Item = T>`：投影直接取绑定类型；未绑定时回退 trait 默认值。
        if let Ty::Dyn { trait_name, bindings } = &base {
            if let Some((_, t)) = bindings.iter().find(|(n, _)| n == assoc) {
                return Some(t.clone());
            }
            if let Some(tinfo) = self.traits.get(trait_name) {
                if let Some((_, Some(def), _)) = tinfo.assoc_types.iter().find(|(n, ..)| n == assoc)
                {
                    let mut vars: HashMap<String, Ty> = HashMap::new();
                    vars.insert("Self".into(), base.clone());
                    return Some(self.normalize_ty(&resolve_hty(def, &vars)));
                }
            }
            return None;
        }
        let (target, args) = match &base {
            Ty::App(n, a) => (n.as_str(), a.clone()),
            Ty::Con(n) => (n.as_str(), Vec::new()),
            _ => return None,
        };
        for im in &self.impls {
            if im.target != target {
                continue;
            }
            let mut vars: HashMap<String, Ty> = im
                .generics
                .iter()
                .cloned()
                .zip(args.iter().cloned())
                .collect();
            if let Some((_, ht)) = im.assoc_types.iter().find(|(n, _)| n == assoc) {
                let t = resolve_hty(ht, &vars);
                return Some(self.normalize_ty(&t));
            }
            // impl 未显式绑定：回退到 trait 声明的关联类型默认值（`type Item = ...;`）。
            if let Some(tr) = &im.trait_name {
                if let Some(tinfo) = self.traits.get(tr) {
                    if let Some((_, Some(def), _)) =
                        tinfo.assoc_types.iter().find(|(n, ..)| n == assoc)
                    {
                        vars.insert("Self".into(), base.clone());
                        let t = resolve_hty(def, &vars);
                        return Some(self.normalize_ty(&t));
                    }
                }
            }
        }
        None
    }

    /// 按指定 trait 查找具体类型的关联类型绑定（用于 `dyn Trait<Item = ...>` 一致性校验）。
    fn lookup_assoc_for_trait(&self, concrete: &Ty, trait_name: &str, assoc: &str) -> Option<Ty> {
        let base = strip_refs(concrete);
        let (target, args) = match &base {
            Ty::App(n, a) => (n.as_str(), a.clone()),
            Ty::Con(n) => (n.as_str(), Vec::new()),
            _ => return None,
        };
        for im in &self.impls {
            if im.target != target {
                continue;
            }
            let Some(tr) = &im.trait_name else { continue };
            // trait 自身或其超 trait 的 impl 都算（关联类型可声明在超 trait 上、由单独的 impl 绑定）。
            if !self.trait_implies(trait_name, tr) {
                continue;
            }
            let vars: HashMap<String, Ty> = im
                .generics
                .iter()
                .cloned()
                .zip(args.iter().cloned())
                .collect();
            if let Some((_, ht)) = im.assoc_types.iter().find(|(n, _)| n == assoc) {
                return Some(self.normalize_ty(&resolve_hty(ht, &vars)));
            }
            if let Some(tinfo) = self.traits.get(tr) {
                if let Some((_, Some(def), _)) =
                    tinfo.assoc_types.iter().find(|(n, ..)| n == assoc)
                {
                    let mut vars = vars.clone();
                    vars.insert("Self".into(), base.clone());
                    return Some(self.normalize_ty(&resolve_hty(def, &vars)));
                }
            }
        }
        None
    }

    fn fresh_ty(&mut self) -> Ty {
        let v = self.fresh;
        self.fresh += 1;
        Ty::Var(v)
    }

    fn require_trait(&mut self, ty: &Ty, tr: &str, span: Span) {
        self.pending_preds.push((tr.to_string(), ty.clone(), span));
    }

    /// 推导整个程序，返回每个函数的签名与函数体类型。
    pub fn check_program(&mut self, program: &HirProgram) -> IResult<Vec<CheckedFunction>> {
        self.validate_declarations()?;
        self.check_dyn_annotations(program)?;
        let mut out = Vec::new();
        for item in &program.items {
            match item {
                HirItem::Function(f) => out.push(self.check_function(f)?),
                HirItem::Const(c) => self.check_const(c)?,
                _ => {}
            }
        }
        Ok(out)
    }

    /// 检查常量：推导初值类型，并与可选注解合一。
    fn check_const(&mut self, c: &HirConst) -> IResult<()> {
        let env = Env::default();
        let annotated = c.ty.as_ref().map(|ht| self.resolve_current_ht(ht));
        // 常量标注类型同样作为初值表达式的期望类型（如 `const N: i64 = 10;`）。
        let (sub, value_ty) = match &annotated {
            Some(ann) => self.infer_expect(&env, &c.value, Some(ann.clone()))?,
            None => self.infer(&env, &c.value)?,
        };
        let value_ty = value_ty.apply(&sub);
        if let Some(annotated) = annotated {
            unify(&value_ty, &annotated).map_err(|e| InferError::Unify(e, c.span))?;
        }
        Ok(())
    }

    /// 推导单个函数体：声明泛型用 Rigid（skolem）检查，`_` 推导变量仍用 fresh。
    fn check_function(&mut self, f: &HirFunction) -> IResult<CheckedFunction> {
        let scheme = self.globals.get(&f.name).cloned().unwrap_or_else(|| {
            let (s, _) = function_scheme(f, self.fresh);
            s
        });

        let generic_count = f.generics.len() as TyVar;
        let mut inst_sub = Subst::new();
        for &v in &scheme.vars {
            if v < generic_count {
                inst_sub.insert(v, Ty::Rigid(v));
            } else {
                let fv = self.fresh_ty();
                inst_sub.insert(v, fv);
            }
        }
        let instantiated = scheme.ty.apply(&inst_sub);
        let param_tys = match &instantiated {
            Ty::Fun(ps, _) => ps.clone(),
            _ => Vec::new(),
        };
        let ret_ty = match &instantiated {
            Ty::Fun(_, r) => (**r).clone(),
            _ => self.fresh_ty(),
        };

        let mut env = Env::default();
        for (bind, ty) in f.params.iter().zip(param_tys.iter()) {
            Rc::make_mut(&mut env).insert(bind.id, Scheme::mono(ty.clone()));
            self.bind_types.insert(bind.id, ty.clone());
        }

        let prev_ret = self.current_ret.replace(ret_ty.clone());
        let prev_generics = std::mem::replace(&mut self.current_generics, f.bounds.clone());
        let prev_generic_names =
            std::mem::replace(&mut self.current_generic_names, f.generics.clone());
        let prev_preds = std::mem::take(&mut self.pending_preds);
        let dyn_log_start = self.dyn_coerce_log.len();

        // 带方法级 `where Self: ...` 的 trait 默认方法（合成到每个 impl 目标上）：
        // 若目标类型不满足这些约束（如 `Iterator::cycle` 的 `Self: Clone` 而 `Map` 未实现 Clone），
        // 该方法本来就不可调用，跳过函数体检查与后续代码生成。
        if !f.self_bounds.is_empty() {
            let self_ty = param_tys
                .first()
                .map(|t| strip_refs(t))
                .unwrap_or(Ty::Error);
            let satisfied = f.self_bounds.iter().all(|b| self.satisfies(&self_ty, b));
            // 泛型 impl 目标（如 `Map<I, Out>`）：若类型名本身有该 trait 的 impl，
            // 某个具体实例化可能满足约束，仍需检查方法体；完全没有该 impl 的（如自定义
            // 未实现 Clone 的迭代器）任何实例化都不满足，直接跳过。
            let could_satisfy = satisfied
                || (!f.generics.is_empty()
                    && match &self_ty {
                        Ty::App(n, _) | Ty::Con(n) => f.self_bounds.iter().all(|b| {
                            // `Sized` 对所有具体/泛型目标恒成立（仅 `dyn Trait` 不满足）。
                            b == "Sized"
                                || self
                                    .user_impls
                                    .get(n)
                                    .map(|ts| ts.iter().any(|t| self.trait_implies(t, b)))
                                    .unwrap_or(false)
                                || is_builtin_impl(n, b)
                        }),
                        _ => false,
                    });
            if !could_satisfy {
                self.current_ret = prev_ret;
                self.current_generics = prev_generics;
                self.current_generic_names = prev_generic_names;
                self.pending_preds = prev_preds;
                self.skipped_fns.insert(f.name.clone());
                return Ok(CheckedFunction {
                    name: f.name.clone(),
                    scheme,
                    body_ty: ret_ty.clone(),
                    params: param_tys,
                    ret: ret_ty,
                });
            }
        }

        let (sub, body_ty) = self.infer_expect(&env, &f.body, Some(ret_ty.clone()))?;
        let body_ty = body_ty.apply(&sub);
        // 函数体类型与声明返回类型合一；注解为 `_` 时 ret_ty 本身是变量，自然接受。
        // 若函数体是 Never（全部分支 return/loop），仍以声明返回类型作为有效结果。
        let s_ret = unify(&body_ty, &ret_ty).map_err(|e| InferError::Unify(e, f.span))?;
        let mut final_ty = body_ty.apply(&s_ret);
        if final_ty.is_never() {
            final_ty = ret_ty.apply(&s_ret);
        }
        let total = compose(&sub, &s_ret);
        self.solve_predicates(&total)?;
        self.pending_preds = prev_preds;
        self.current_ret = prev_ret;

        // 把最终替换应用到本函数记录的全部类型标注上（深度展开变量链），
        // 并把已具体化的关联类型投影（`__proj__Item`）归约为 impl 中的真实类型。
        let expr_ids: Vec<ExprId> = self.expr_types.keys().cloned().collect();
        for id in expr_ids {
            if let Some(t) = self.expr_types.get(&id).cloned() {
                let n = self.normalize_ty(&apply_deep(&t, &total));
                self.expr_types.insert(id, n);
            }
        }
        let bind_ids: Vec<BindId> = self.bind_types.keys().cloned().collect();
        for id in bind_ids {
            if let Some(t) = self.bind_types.get(&id).cloned() {
                let n = self.normalize_ty(&apply_deep(&t, &total));
                self.bind_types.insert(id, n);
            }
        }
        // 强制转换记录里的具体类型同样应用最终替换（泛型实例化后才确定具体类型）。
        let coerced_ids: Vec<ExprId> = self.dyn_coerce_log[dyn_log_start..].to_vec();
        for id in coerced_ids {
            if let Some((t, tr)) = self.dyn_coerces.get(&id).cloned() {
                let n = self.normalize_ty(&apply_deep(&t, &total));
                self.dyn_coerces.insert(id, (n, tr));
            }
        }
        let params: Vec<Ty> = param_tys
            .iter()
            .map(|t| self.normalize_ty(&apply_deep(t, &total)))
            .collect();
        let ret = self.normalize_ty(&apply_deep(&ret_ty, &total));
        let final_ty = apply_deep(&final_ty, &total);

        // 穷尽性与不可达臂检查（依赖最终化的表达式类型）。
        self.check_body_matches(&f.body)?;

        self.current_generics = prev_generics;
        self.current_generic_names = prev_generic_names;

        Ok(CheckedFunction {
            name: f.name.clone(),
            scheme,
            body_ty: final_ty,
            params,
            ret,
        })
    }

    // ------------------------------------------------------------------
    // 穷尽性检查遍历
    // ------------------------------------------------------------------

    fn check_body_matches(&mut self, expr: &HirExpr) -> IResult<()> {
        match &expr.kind {
            HirExprKind::Match { scrutinee, arms } => {
                self.check_body_matches(scrutinee)?;
                for arm in arms {
                    if let Some(g) = &arm.guard {
                        self.check_body_matches(g)?;
                    }
                    self.check_body_matches(&arm.body)?;
                }
                let scrut_ty =
                    self.expr_types.get(&scrutinee.id).cloned().unwrap_or(Ty::Error);
                // 归约关联类型投影：`for p in xs` 脱糖出的 `Some(p)` 中 p 的类型是
                // `__proj__Item(iter)`，不归约会把元组/枚举模式误判为非穷尽。
                let scrut_ty = self.normalize_ty(&scrut_ty);
                let analysis = analyze_match(&scrut_ty, arms, &|ty| self.constructors_of(ty));
                if let Err(witness) = analysis.completeness {
                    return Err(InferError::NonExhaustive { witness, span: expr.span });
                }
                for idx in analysis.unreachable_arms {
                    let span = arms.get(idx).map(|a| a.span).unwrap_or(expr.span);
                    self.warnings.push(Warning {
                        message: "不可达的 match 分支：模式已被前面的分支覆盖".into(),
                        span,
                    });
                }
            }
            HirExprKind::Call { callee, args } => {
                self.check_body_matches(callee)?;
                for a in args {
                    self.check_body_matches(a)?;
                }
            }
            HirExprKind::Closure { body, .. } => self.check_body_matches(body)?,
            HirExprKind::Let { value, body, .. } => {
                // 沿 `Let` 链迭代，避免长函数按语句数递归（见 infer_let 的说明）。
                self.check_body_matches(value)?;
                let mut cur: &HirExpr = body;
                loop {
                    match &cur.kind {
                        HirExprKind::Let { value, body, .. } => {
                            self.check_body_matches(value)?;
                            cur = body;
                        }
                        _ => {
                            self.check_body_matches(cur)?;
                            break;
                        }
                    }
                }
            }
            HirExprKind::If { cond, then, els } => {
                self.check_body_matches(cond)?;
                self.check_body_matches(then)?;
                if let Some(e) = els {
                    self.check_body_matches(e)?;
                }
            }
            HirExprKind::Binary { lhs, rhs, .. } => {
                self.check_body_matches(lhs)?;
                self.check_body_matches(rhs)?;
            }
            HirExprKind::Unary { expr, .. }
            | HirExprKind::Field { base: expr, .. }
            | HirExprKind::Try(expr)
            | HirExprKind::Loop(expr)
            | HirExprKind::Await(expr) => self.check_body_matches(expr)?,
            HirExprKind::Index { base, index } => {
                self.check_body_matches(base)?;
                self.check_body_matches(index)?;
            }
            HirExprKind::Tuple(items) | HirExprKind::Array(items) | HirExprKind::Block(items) => {
                for i in items {
                    self.check_body_matches(i)?;
                }
            }
            HirExprKind::StructLit { fields, .. } => {
                for (_, v) in fields {
                    self.check_body_matches(v)?;
                }
            }
            HirExprKind::Return(Some(v)) | HirExprKind::Cast { expr: v, .. } => {
                self.check_body_matches(v)?
            }
            _ => {}
        }
        Ok(())
    }

    /// 某类型在模式匹配中的构造子签名；`None` 表示无限/不可枚举类型。
    fn constructors_of(&self, ty: &Ty) -> Option<Vec<CtorInfo>> {
        match ty {
            Ty::Ref(inner) => self.constructors_of(inner),
            Ty::Con(name) if name == "bool" => Some(vec![
                CtorInfo {
                    key: "true".into(),
                    display: "true".into(),
                    fields: vec![],
                    field_names: vec![],
                },
                CtorInfo {
                    key: "false".into(),
                    display: "false".into(),
                    fields: vec![],
                    field_names: vec![],
                },
            ]),
            Ty::Tuple(elems) => Some(vec![CtorInfo {
                key: "()".into(),
                display: "()".into(),
                fields: elems.clone(),
                field_names: vec![],
            }]),
            Ty::App(name, args) => {
                if let Some(decl) = self.enum_defs.get(name) {
                    let var_map: HashMap<String, Ty> = decl
                        .generics
                        .iter()
                        .enumerate()
                        .map(|(i, g)| (g.clone(), args.get(i).cloned().unwrap_or(Ty::Error)))
                        .collect();
                    let ctors = decl
                        .variants
                        .iter()
                        .map(|v| {
                            let key = format!("{}::{}", name, v.name);
                            let fields = if !v.tuple_fields.is_empty() {
                                v.tuple_fields.iter().map(|t| resolve_hty(t, &var_map)).collect()
                            } else {
                                v.named_fields.iter().map(|(_, t)| resolve_hty(t, &var_map)).collect()
                            };
                            let field_names =
                                v.named_fields.iter().map(|(n, _)| n.clone()).collect();
                            CtorInfo {
                                display: key.clone(),
                                key,
                                fields,
                                field_names,
                            }
                        })
                        .collect();
                    return Some(ctors);
                }
                if let Some((generics, fields)) = self.struct_decls.get(name) {
                    let var_map: HashMap<String, Ty> = generics
                        .iter()
                        .enumerate()
                        .map(|(i, g)| (g.clone(), args.get(i).cloned().unwrap_or(Ty::Error)))
                        .collect();
                    let f_tys: Vec<Ty> =
                        fields.iter().map(|(_, t)| resolve_hty(t, &var_map)).collect();
                    let f_names: Vec<String> = fields.iter().map(|(n, _)| n.clone()).collect();
                    return Some(vec![CtorInfo {
                        key: format!("struct:{}", name),
                        display: name.clone(),
                        fields: f_tys,
                        field_names: f_names,
                    }]);
                }
                None
            }
            _ => None,
        }
    }

    // ------------------------------------------------------------------
    // 算法 W 主体
    // ------------------------------------------------------------------

    fn infer(&mut self, env: &Env, expr: &HirExpr) -> IResult<(Subst, Ty)> {
        let (sub, ty) = self.infer_inner(env, expr, None)?;
        self.finish_infer(expr, sub, ty)
    }

    /// 带期望类型推导表达式：期望类型只作用于 `expr` 这个节点本身
    /// （如字面量按期望类型定型、`let`/实参/返回值上下文传播），不自动下渗到子表达式。
    fn infer_expect(
        &mut self,
        env: &Env,
        expr: &HirExpr,
        expected: Option<Ty>,
    ) -> IResult<(Subst, Ty)> {
        let (sub, ty) = self.infer_inner(env, expr, expected.as_ref())?;
        let (sub, ty) = self.finish_infer(expr, sub, ty)?;
        // 隐式强制：期望 `&dyn Trait`、实际 `&Concrete` 且 Concrete 实现了 Trait。
        if let Some(exp) = &expected {
            if let Some(coerced) = self.try_dyn_coerce(expr, &ty, exp)? {
                self.expr_types.insert(expr.id, coerced.clone());
                return Ok((sub, coerced));
            }
        }
        Ok((sub, ty))
    }

    /// `&Concrete → &dyn Trait` 强制：记录到 `dyn_coerces` 并返回强制后的类型；
    /// 不适用（非 dyn 期望、已是 `&dyn`、非引用实际类型）时返回 `None`。
    fn try_dyn_coerce(
        &mut self,
        expr: &HirExpr,
        actual: &Ty,
        expected: &Ty,
    ) -> IResult<Option<Ty>> {
        let Ty::Ref(exp_inner) = expected else {
            return Ok(None);
        };
        let Ty::Dyn { trait_name, bindings } = exp_inner.as_ref() else {
            return Ok(None);
        };
        let Ty::Ref(act_inner) = actual else {
            return Ok(None);
        };
        // 已经是 dyn 对象（`&dyn A` → `&dyn A`）或嵌套引用（`&&T`）不做强制。
        let act_inner = match act_inner.as_ref() {
            Ty::Dyn { .. } => return Ok(None),
            Ty::Ref(_) => {
                return Err(InferError::Custom(
                    "嵌套引用（`&&T`）暂不支持转换为 `&dyn Trait`".into(),
                    expr.span,
                ))
            }
            other => other.clone(),
        };
        let trait_name = trait_name.clone();
        let bindings = bindings.clone();
        self.check_dyn_safe_ty(&trait_name, &bindings, expr.span)?;
        let base = strip_constrained_ty(&act_inner);
        if !self.satisfies(&base, &trait_name) {
            let short = trait_name.rsplit("::").next().unwrap_or(&trait_name);
            return Err(InferError::Custom(
                format!(
                    "类型 `{}` 未实现 trait `{}`，无法转换为 `&dyn {}`",
                    ty_display(&base),
                    short,
                    short
                ),
                expr.span,
            ));
        }
        // 关联类型绑定一致性：具体类型实现 trait 的关联类型必须与 `dyn Trait<Item = ...>` 一致
        // （未绑定时取 trait 声明的默认值比对）。
        if self.ty_is_known_concrete(&base) {
            let short = trait_name.rsplit("::").next().unwrap_or(&trait_name);
            let decls = self.dyn_assoc_decls(&trait_name);
            for (an, has_default, _) in &decls {
                let (expected_ty, label) =
                    if let Some((_, bt)) = bindings.iter().find(|(n, _)| n == an) {
                        (
                            bt.clone(),
                            format!("`dyn {}<{} = {}>`", short, an, ty_display(bt)),
                        )
                    } else if *has_default {
                        let Some(d) = self.trait_assoc_default(&trait_name, &bindings, an) else {
                            continue;
                        };
                        (
                            d.clone(),
                            format!("`dyn {}` 的默认绑定 `{} = {}`", short, an, ty_display(&d)),
                        )
                    } else {
                        continue;
                    };
                let actual = self
                    .lookup_assoc_for_trait(&base, &trait_name, an)
                    .ok_or_else(|| {
                        InferError::Custom(
                            format!(
                                "类型 `{}` 实现 trait `{}` 时缺少关联类型 `{}`",
                                ty_display(&base),
                                short,
                                an
                            ),
                            expr.span,
                        )
                    })?;
                if self.ty_is_known_concrete(&actual)
                    && self.ty_is_known_concrete(&expected_ty)
                    && unify(&actual, &expected_ty).is_err()
                {
                    return Err(InferError::Custom(
                        format!(
                            "类型 `{}` 实现 trait `{}` 的关联类型 `{}` 为 `{}`，与 {} 不符",
                            ty_display(&base),
                            short,
                            an,
                            ty_display(&actual),
                            label
                        ),
                        expr.span,
                    ));
                }
            }
        }
        // 具体类型若仍含未定变量，延迟到函数末尾再校验约束是否成立。
        if matches!(base, Ty::Var(_)) {
            self.require_trait(&base, &trait_name, expr.span);
        }
        self.dyn_coerces.insert(expr.id, (base, trait_name));
        self.dyn_coerce_log.push(expr.id);
        Ok(Some(expected.clone()))
    }

    /// 类型是否完全具体（不含未定变量/刚性泛型参数、且构造子均为已知类型）：
    /// 用于关联类型绑定一致性/约束校验，未完全具体时跳过检查。
    fn ty_is_known_concrete(&self, ty: &Ty) -> bool {
        match ty {
            Ty::Con(_) => true,
            Ty::Var(_) | Ty::Rigid(_) | Ty::Never | Ty::Error => false,
            Ty::App(n, args) => {
                (is_builtin_con_name(n)
                    || self.struct_fields.contains_key(n)
                    || self.enum_defs.contains_key(n))
                    && args.iter().all(|a| self.ty_is_known_concrete(a))
            }
            Ty::Ref(i) | Ty::Ptr(i, _) | Ty::Constrained(i, _) => self.ty_is_known_concrete(i),
            Ty::Tuple(es) => es.iter().all(|e| self.ty_is_known_concrete(e)),
            Ty::Fun(ps, r) => {
                ps.iter().all(|p| self.ty_is_known_concrete(p)) && self.ty_is_known_concrete(r)
            }
            Ty::Dyn { bindings, .. } => {
                bindings.iter().all(|(_, t)| self.ty_is_known_concrete(t))
            }
        }
    }

    /// 收集 trait 与超 trait 闭包声明的关联类型：`(名字, 是否有默认值, 约束列表)`。
    fn dyn_assoc_decls(&self, trait_name: &str) -> Vec<(String, bool, Vec<String>)> {
        let mut out = Vec::new();
        let mut visited = HashSet::new();
        let mut stack = vec![trait_name.to_string()];
        while let Some(tn) = stack.pop() {
            if !visited.insert(tn.clone()) {
                continue;
            }
            let Some(tinfo) = self.traits.get(&tn) else {
                continue;
            };
            for (an, def, bounds) in &tinfo.assoc_types {
                out.push((an.clone(), def.is_some(), bounds.clone()));
            }
            for st in &tinfo.supertraits {
                stack.push(st.clone());
            }
        }
        out
    }

    /// trait（含超 trait）某关联类型的默认绑定解析结果（`Self` 指向该 dyn 类型）。
    fn trait_assoc_default(
        &self,
        trait_name: &str,
        bindings: &[(String, Ty)],
        assoc: &str,
    ) -> Option<Ty> {
        let mut visited = HashSet::new();
        let mut stack = vec![trait_name.to_string()];
        while let Some(tn) = stack.pop() {
            if !visited.insert(tn.clone()) {
                continue;
            }
            let Some(tinfo) = self.traits.get(&tn) else {
                continue;
            };
            if let Some((_, Some(def), _)) = tinfo.assoc_types.iter().find(|(n, ..)| n == assoc) {
                let mut vars: HashMap<String, Ty> = HashMap::new();
                vars.insert(
                    "Self".into(),
                    Ty::Dyn {
                        trait_name: trait_name.to_string(),
                        bindings: bindings.to_vec(),
                    },
                );
                return Some(self.normalize_ty(&resolve_hty(def, &vars)));
            }
            for st in &tinfo.supertraits {
                stack.push(st.clone());
            }
        }
        None
    }

    /// `dyn Trait` 头部与绑定名校验（trait 存在、无泛型参数、绑定名合法且无缺失/重复）。
    fn check_dyn_binding_names(
        &self,
        trait_name: &str,
        names: &[String],
        span: Span,
    ) -> IResult<Vec<(String, bool, Vec<String>)>> {
        let short = trait_name.rsplit("::").next().unwrap_or(trait_name);
        let Some(tinfo) = self.traits.get(trait_name) else {
            return Err(InferError::Custom(
                format!(
                    "`dyn {}`：trait `{}` 不存在或为内建 trait，暂不支持作为 dyn Trait",
                    short, trait_name
                ),
                span,
            ));
        };
        if !tinfo.generics.is_empty() {
            return Err(InferError::Custom(
                format!("trait `{}` 含泛型参数，暂不支持 `dyn {}`", short, short),
                span,
            ));
        }
        let decls = self.dyn_assoc_decls(trait_name);
        for (i, bn) in names.iter().enumerate() {
            if !decls.iter().any(|(n, ..)| n == bn) {
                return Err(InferError::Custom(
                    format!(
                        "trait `{}` 没有关联类型 `{}`，`dyn {}` 的绑定非法",
                        short, bn, short
                    ),
                    span,
                ));
            }
            if names[..i].iter().any(|n| n == bn) {
                return Err(InferError::Custom(
                    format!("`dyn {}` 重复绑定关联类型 `{}`", short, bn),
                    span,
                ));
            }
        }
        for (an, has_default, _) in &decls {
            if !has_default && !names.iter().any(|n| n == an) {
                return Err(InferError::Custom(
                    format!(
                        "`dyn {}` 缺少关联类型绑定 `{} = ...`（trait `{}` 声明了关联类型 `{}`）",
                        short, an, short, an
                    ),
                    span,
                ));
            }
        }
        Ok(decls)
    }

    /// 对象安全 + 绑定校验（HIR 绑定，用于类型注解扫描）。
    fn check_dyn_safe_ht(
        &self,
        trait_name: &str,
        bindings: &[(String, HType)],
        span: Span,
    ) -> IResult<()> {
        let short = trait_name.rsplit("::").next().unwrap_or(trait_name);
        let names: Vec<String> = bindings.iter().map(|(n, _)| n.clone()).collect();
        let decls = self.check_dyn_binding_names(trait_name, &names, span)?;
        for (bn, bty) in bindings {
            if htype_mentions_self(bty) {
                return Err(InferError::Custom(
                    format!(
                        "`dyn {}` 的关联类型绑定 `{}` 的类型不能包含 `Self`",
                        short, bn
                    ),
                    span,
                ));
            }
            if let Some((_, _, bounds)) = decls.iter().find(|(n, ..)| n == bn) {
                if !bounds.is_empty() {
                    let resolved = self.resolve_current_ht(bty);
                    if self.ty_is_known_concrete(&resolved) {
                        for b in bounds {
                            if !self.satisfies(&resolved, b) {
                                return Err(InferError::Custom(
                                    format!(
                                        "`dyn {}` 的关联类型绑定 `{} = {}` 不满足约束 `{}`",
                                        short,
                                        bn,
                                        ty_display(&resolved),
                                        b
                                    ),
                                    span,
                                ));
                            }
                        }
                    }
                }
            }
        }
        let mut visited = HashSet::new();
        self.check_dyn_trait_methods(trait_name, span, &mut visited)
    }

    /// 对象安全 + 绑定校验（`Ty` 绑定，用于强制转换点）。
    fn check_dyn_safe_ty(
        &self,
        trait_name: &str,
        bindings: &[(String, Ty)],
        span: Span,
    ) -> IResult<()> {
        let short = trait_name.rsplit("::").next().unwrap_or(trait_name);
        let names: Vec<String> = bindings.iter().map(|(n, _)| n.clone()).collect();
        let decls = self.check_dyn_binding_names(trait_name, &names, span)?;
        for (bn, bty) in bindings {
            if let Some((_, _, bounds)) = decls.iter().find(|(n, ..)| n == bn) {
                if !bounds.is_empty() && self.ty_is_known_concrete(bty) {
                    for b in bounds {
                        if !self.satisfies(bty, b) {
                            return Err(InferError::Custom(
                                format!(
                                    "`dyn {}` 的关联类型绑定 `{} = {}` 不满足约束 `{}`",
                                    short,
                                    bn,
                                    ty_display(bty),
                                    b
                                ),
                                span,
                            ));
                        }
                    }
                }
            }
        }
        let mut visited = HashSet::new();
        self.check_dyn_trait_methods(trait_name, span, &mut visited)
    }

    fn check_dyn_trait_methods(
        &self,
        tn: &str,
        span: Span,
        visited: &mut HashSet<String>,
    ) -> IResult<()> {
        if !visited.insert(tn.to_string()) {
            return Ok(());
        }
        // 内建 supertrait（如 Clone）无声明方法，跳过；其方法不进入 dyn vtable。
        let Some(tinfo) = self.traits.get(tn) else {
            return Ok(());
        };
        let short = tn.rsplit("::").next().unwrap_or(tn);
        for (mname, mi) in &tinfo.methods {
            // `where Self: Sized` 方法不进入 dyn vtable（与 Rust 一致）：`dyn Trait` 上不可调用。
            if mi.self_bounds.iter().any(|b| b == "Sized") {
                continue;
            }
            if !mi.generics.is_empty() {
                return Err(InferError::Custom(
                    format!(
                        "trait `{}` 非对象安全：方法 `{}` 含泛型参数，无法用于 `dyn {}`",
                        short, mname, short
                    ),
                    span,
                ));
            }
            if !mi.self_bounds.is_empty() {
                return Err(InferError::Custom(
                    format!(
                        "trait `{}` 非对象安全：方法 `{}` 含 `where Self:` 约束，无法用于 `dyn {}`",
                        short, mname, short
                    ),
                    span,
                ));
            }
            let recv_ok = match mi.params.first() {
                Some(HType::Ref(inner)) => matches!(
                    inner.as_ref(),
                    HType::Named { path, args }
                        if args.is_empty() && path.len() == 1 && path[0] == "Self"
                ),
                _ => false,
            };
            if !recv_ok {
                return Err(InferError::Custom(
                    format!(
                        "trait `{}` 非对象安全：方法 `{}` 的接收者必须是 `self: &Self`，无法用于 `dyn {}`",
                        short, mname, short
                    ),
                    span,
                ));
            }
            for p in mi.params.iter().skip(1) {
                if htype_mentions_self(p) {
                    return Err(InferError::Custom(
                        format!(
                            "trait `{}` 非对象安全：方法 `{}` 的参数类型含 `Self`，无法用于 `dyn {}`",
                            short, mname, short
                        ),
                        span,
                    ));
                }
            }
            if let Some(r) = &mi.ret {
                if htype_mentions_self(r) {
                    return Err(InferError::Custom(
                        format!(
                            "trait `{}` 非对象安全：方法 `{}` 返回类型含 `Self`，无法用于 `dyn {}`",
                            short, mname, short
                        ),
                        span,
                    ));
                }
            }
        }
        for st in &tinfo.supertraits {
            self.check_dyn_trait_methods(st, span, visited)?;
        }
        Ok(())
    }

    /// 扫描整个程序的类型注解，校验所有 `dyn Trait` 的对象安全性（即使未被强制转换使用）。
    fn check_dyn_annotations(&self, program: &HirProgram) -> IResult<()> {
        for item in &program.items {
            match item {
                HirItem::Function(f) => {
                    for t in &f.param_types {
                        self.check_htype_dyn(t, f.span)?;
                    }
                    if let Some(r) = &f.ret {
                        self.check_htype_dyn(r, f.span)?;
                    }
                }
                HirItem::Struct(s) => {
                    for (_, t) in &s.fields {
                        self.check_htype_dyn(t, s.span)?;
                    }
                }
                HirItem::Enum(e) => {
                    for v in &e.variants {
                        for t in &v.fields {
                            self.check_htype_dyn(t, v.span)?;
                        }
                        for (_, t) in &v.named_fields {
                            self.check_htype_dyn(t, v.span)?;
                        }
                    }
                }
                HirItem::Trait(t) => {
                    for (_, def, _) in &t.assoc_types {
                        if let Some(d) = def {
                            self.check_htype_dyn(d, t.span)?;
                        }
                    }
                    for m in &t.methods {
                        for p in &m.param_types {
                            self.check_htype_dyn(p, m.span)?;
                        }
                        if let Some(r) = &m.ret {
                            self.check_htype_dyn(r, m.span)?;
                        }
                    }
                }
                HirItem::Impl(im) => {
                    for (_, t) in &im.assoc_types {
                        self.check_htype_dyn(t, im.span)?;
                    }
                }
                HirItem::Const(c) => {
                    if let Some(t) = &c.ty {
                        self.check_htype_dyn(t, c.span)?;
                    }
                }
                HirItem::Extern(e) => {
                    for p in &e.params {
                        self.check_htype_dyn(p, e.span)?;
                    }
                    if let Some(r) = &e.ret {
                        self.check_htype_dyn(r, e.span)?;
                    }
                }
                HirItem::Use(_) => {}
            }
        }
        Ok(())
    }

    fn check_htype_dyn(&self, h: &HType, span: Span) -> IResult<()> {
        match h {
            HType::Dyn { trait_name, bindings } => {
                self.check_dyn_safe_ht(trait_name, bindings, span)?;
                for (_, b) in bindings {
                    self.check_htype_dyn(b, span)?;
                }
                Ok(())
            }
            HType::Ref(i) | HType::Ptr { inner: i, .. } | HType::Slice(i) | HType::Array(i) => {
                self.check_htype_dyn(i, span)
            }
            HType::Named { args, .. } => {
                for a in args {
                    self.check_htype_dyn(a, span)?;
                }
                Ok(())
            }
            HType::Tuple(es) => {
                for e in es {
                    self.check_htype_dyn(e, span)?;
                }
                Ok(())
            }
            HType::Fn { params, ret } => {
                for p in params {
                    self.check_htype_dyn(p, span)?;
                }
                self.check_htype_dyn(ret, span)
            }
            _ => Ok(()),
        }
    }

    /// 收尾：先应用本次替换并归约关联类型投影，避免具体化后的投影继续参与合一；
    /// 同时回填表达式类型。
    #[inline(always)]
    fn finish_infer(
        &mut self,
        expr: &HirExpr,
        sub: Subst,
        ty: Ty,
    ) -> IResult<(Subst, Ty)> {
        let ty = self.normalize_ty(&ty.apply(&sub));
        self.expr_types.insert(expr.id, ty.clone());
        Ok((sub, ty))
    }

    fn infer_inner(
        &mut self,
        env: &Env,
        expr: &HirExpr,
        expected: Option<&Ty>,
    ) -> IResult<(Subst, Ty)> {
        let span = expr.span;
        match &expr.kind {
            HirExprKind::Error => Ok((Subst::new(), Ty::Error)),

            HirExprKind::Lit(lit) => {
                let ty = self.literal_ty_expected(lit, expected, span)?;
                Ok((Subst::new(), ty))
            }

            HirExprKind::Var(Resolved::Local(id)) => {
                let scheme = env.get(id).cloned().ok_or_else(|| {
                    InferError::Custom(format!("unbound local #{}", id), span)
                })?;
                let ty = scheme.instantiate(&mut || {
                    let v = self.fresh;
                    self.fresh += 1;
                    v
                });
                Ok((Subst::new(), ty))
            }

            HirExprKind::Var(Resolved::Global(path)) => {
                let name = path.join("::");
                let Some(s) = self.globals.get(&name).cloned() else {
                    return Err(InferError::Unbound(name, span));
                };
                let bounds = self.fn_bounds.get(&name).cloned().unwrap_or_default();
                if bounds.is_empty() {
                    let ty = s.instantiate(&mut || {
                        let v = self.fresh;
                        self.fresh += 1;
                        v
                    });
                    Ok((Subst::new(), ty))
                } else {
                    // 带约束的泛型函数：实例化时记录量化变量 → fresh 的映射，
                    // 以便把约束挂到本次调用的具体类型变量上。
                    let mut sub = Subst::new();
                    let mut map: HashMap<TyVar, Ty> = HashMap::new();
                    for &v in &s.vars {
                        let fv = self.fresh_ty();
                        sub.insert(v, fv.clone());
                        map.insert(v, fv);
                    }
                    for (qv, traits) in bounds {
                        if let Some(t) = map.get(&qv) {
                            for tr in traits {
                                self.pending_preds.push((tr, t.clone(), span));
                            }
                        }
                    }
                    Ok((Subst::new(), s.ty.apply(&sub)))
                }
            }

            HirExprKind::Var(Resolved::External(_path)) => {
                // 外部库符号：首版按未知多态值处理，由使用处约束。
                Ok((Subst::new(), self.fresh_ty()))
            }

            HirExprKind::GenericFn { target, type_args } => {
                // 带显式类型实参的函数引用：`max::<i32>`。
                let path = match target {
                    Resolved::Global(p) => p.clone(),
                    Resolved::External(p) => return Err(InferError::Unbound(p.join("::"), span)),
                    Resolved::Local(_) => {
                        return Err(InferError::Custom(
                            "本地绑定不能带类型实参".into(),
                            span,
                        ))
                    }
                };
                let name = path.join("::");
                let Some(s) = self.globals.get(&name).cloned() else {
                    return Err(InferError::Unbound(name, span));
                };
                let Some(fh) = self.fn_htypes.get(&name).cloned() else {
                    return Err(InferError::Custom(
                        format!("`{}` 不是泛型函数，不能带类型实参", name),
                        span,
                    ));
                };
                let n = fh.generics.len();
                if type_args.len() != n {
                    let msg = if n == 0 {
                        format!("`{}` 不是泛型函数，不能带类型实参", name)
                    } else {
                        format!(
                            "泛型函数 `{}` 需要 {} 个类型实参，实际 {}",
                            name,
                            n,
                            type_args.len()
                        )
                    };
                    return Err(InferError::Custom(msg, span));
                }
                let mut sub = Subst::new();
                for (i, ht) in type_args.iter().enumerate() {
                    let t = self.resolve_current_ht(ht);
                    sub.insert(i as TyVar, t);
                }
                // 签名里由 `_` 引入的其余推导变量仍按普通实例化给 fresh。
                for &v in &s.vars {
                    if !sub.contains_key(&v) {
                        let fv = self.fresh_ty();
                        sub.insert(v, fv);
                    }
                }
                let bounds = self.fn_bounds.get(&name).cloned().unwrap_or_default();
                for (qv, traits) in bounds {
                    if let Some(t) = sub.get(&qv).cloned() {
                        for tr in traits {
                            self.pending_preds.push((tr, t.clone(), span));
                        }
                    }
                }
                Ok((Subst::new(), s.ty.apply(&sub)))
            }

            HirExprKind::Closure { params, body } => {
                self.infer_closure(env, params, body, expected)
            }

            HirExprKind::Let { bind, ty, value, body } => {
                self.infer_let(env, bind, ty.as_ref(), value, body, expected)
            }

            HirExprKind::Call { callee, args } => {
                // 可选链方法调用：`base?.method(args)`，base 为 Option<T>，结果包一层 Option。
                if let HirExprKind::Field { base, name, safe: true } = &callee.kind {
                    let (s0, t_base) = self.infer(env, base)?;
                    let inner = self.fresh_ty();
                    let base_ty = t_base.apply(&s0);
                    let option_ty = Ty::App("std::option::Option".into(), vec![inner.clone()]);
                    let su = unify(&base_ty, &option_ty).map_err(|_| {
                        InferError::Custom(
                            format!("`?.` 左侧必须是 Option<T>，实际为 {:?}", base_ty),
                            span,
                        )
                    })?;
                    let mut sub = compose(&s0, &su);
                    let inner_ty = inner.apply(&su);
                    let mut arg_tys = Vec::new();
                    let mut cur_env = apply_env(env, &sub);
                    for arg in args {
                        let (s, t) = self.infer(&cur_env, arg)?;
                        sub = compose(&sub, &s);
                        cur_env = apply_env(&cur_env, &s);
                        arg_tys.push(t.apply(&sub));
                    }
                    let receiver_ty = inner_ty.apply(&sub);
                    let method_ty = self.lookup_field(&receiver_ty, name, span).map_err(|_| {
                        InferError::BadField {
                            ty: receiver_ty.clone(),
                            field: name.clone(),
                            span,
                        }
                    })?;
                    let result = self.fresh_ty();
                    let expected_fn = Ty::Fun(arg_tys, Box::new(result.clone()));
                    let s_fn = unify(&method_ty.apply(&sub), &expected_fn)
                        .map_err(|e| InferError::Unify(e, span))?;
                    let total = compose(&sub, &s_fn);
                    let u = result.apply(&total);
                    return Ok((
                        total,
                        Ty::App("std::option::Option".into(), vec![u]),
                    ));
                }
                // 字段与方法同名（如 `Error::message()` 与字段 `message`）：
                // 被调为 `Field` 形态时先按字段/方法混合查一次（结果记作 callee 类型，
                // 与 MIR lower_call 的 is_field 判定一致）；字段类型不是函数值则回退到同名方法。
                let (mut s1, t_callee) = match &callee.kind {
                    HirExprKind::Field { base, name, safe: false } => {
                        self.infer_field_callee(env, callee, base, name, span)?
                    }
                    _ => self.infer(env, callee)?,
                };
                // 调用结果的期望类型先与返回类型合一，让泛型构造器/泛型函数的类型变量先确定
                // （如 `let o: Option<i64> = Some(10);`、`let z: i64 = id(10);`）。
                if let Some(exp) = expected {
                    let ret = match &t_callee {
                        Ty::Fun(_, r) => Some((**r).apply(&s1)),
                        _ => None,
                    };
                    if let Some(ret) = ret {
                        if let Ok(su) = unify(&ret, exp) {
                            s1 = compose(&s1, &su);
                        }
                    }
                }
                let env1 = apply_env(env, &s1);
                let (mut sub, arg_tys) = self.infer_call_args(env1, &t_callee, args, s1)?;

                let result = self.fresh_ty();
                let expected_fn = Ty::Fun(arg_tys, Box::new(result.clone()));
                let s_fn = unify(&t_callee.apply(&sub), &expected_fn)
                    .map_err(|e| InferError::Unify(e, span))?;
                sub = compose(&sub, &s_fn);
                let result_ty = result.apply(&sub);
                Ok((sub, result_ty))
            }

            HirExprKind::If { cond, then, els } => {
                let (s1, t_cond) = self.infer(env, cond)?;
                let s_bool = unify(&t_cond, &Ty::bool())
                    .map_err(|e| InferError::Unify(e, cond.span))?;
                let sub = compose(&s1, &s_bool);
                let env1 = apply_env(env, &sub);

                let (s2, t_then) = self.infer_expect(&env1, then, expected.cloned())?;
                let env2 = apply_env(&env1, &s2);
                match els {
                    Some(e) => {
                        // 无外部期望时，用 then 分支已定型的类型作为 else 的期望
                        // （如 `if c { u32值 } else { 0 }` 中的字面量按 u32 定型）。
                        let else_exp = expected.cloned().or_else(|| {
                            if t_then.is_never() || t_then.is_error() {
                                None
                            } else {
                                Some(t_then.clone())
                            }
                        });
                        let (s3, t_else) = self.infer_expect(&env2, e, else_exp)?;
                        let then_ty = t_then.apply(&s3);
                        let else_ty = t_else.apply(&s3);
                        let (s_join, joined) = self.join_branches(&then_ty, &else_ty, span)?;
                        let total = compose(&sub, &compose(&compose(&s2, &s3), &s_join));
                        let ty = joined.apply(&total);
                        Ok((total, ty))
                    }
                    None => Ok((compose(&sub, &s2), Ty::unit())),
                }
            }

            HirExprKind::Match { scrutinee, arms } => {
                let (s0, t_scrut) = self.infer(env, scrutinee)?;
                let mut sub = s0;
                let scrut_ty = t_scrut.apply(&sub);
                // `match self`（self: &T）自动解引用一层，与字段访问/方法调用的透明引用一致。
                let pat_ty = match scrut_ty.apply(&sub) {
                    Ty::Ref(inner) => *inner,
                    other => other,
                };
                let mut result_ty: Option<Ty> = None;
                for arm in arms {
                    let (sp, binds) = self.check_pattern(&arm.pat, &pat_ty.apply(&sub), arm.span)?;
                    sub = compose(&sub, &sp);
                    let mut env_arm = apply_env(env, &sub);
                    for (id, ty) in binds {
                        Rc::make_mut(&mut env_arm).insert(id, Scheme::mono(ty.apply(&sub)));
                    }
                    if let Some(g) = &arm.guard {
                        let (sg, tg) = self.infer(&env_arm, g)?;
                        let sb = unify(&tg, &Ty::bool())
                            .map_err(|e| InferError::Unify(e, g.span))?;
                        sub = compose(&sub, &compose(&sg, &sb));
                        env_arm = apply_env(&env_arm, &sb);
                    }
                    // 无外部期望时，用前面分支已合并出的类型作为本臂的期望
                    // （如 `match o { Some(v) => v / (2 as u32), None => 0 }` 中字面量 0 按 u32 定型）。
                    let arm_exp = expected.cloned().or_else(|| {
                        result_ty.as_ref().and_then(|t| {
                            if t.is_never() || t.is_error() {
                                None
                            } else {
                                Some(t.clone())
                            }
                        })
                    });
                    let (sa, ta) = self.infer_expect(&env_arm, &arm.body, arm_exp)?;
                    sub = compose(&sub, &sa);
                    let ta = ta.apply(&sub);
                    match &result_ty {
                        None => result_ty = Some(ta),
                        Some(rt) => {
                            let (sj, joined) = self.join_branches(rt, &ta, arm.span)?;
                            result_ty = Some(joined);
                            sub = compose(&sub, &sj);
                        }
                    }
                }
                let ty = result_ty.unwrap_or_else(Ty::unit);
                Ok((sub.clone(), ty.apply(&sub)))
            }

            HirExprKind::Block(exprs) => {
                let mut sub = Subst::new();
                let mut env1 = env.clone();
                let mut ty = Ty::unit();
                let n = exprs.len();
                for (i, e) in exprs.iter().enumerate() {
                    // 期望类型只作用于块尾表达式（块的求值结果）。
                    let (s, t) = if i + 1 == n {
                        match expected {
                            Some(exp) => self.infer_expect(&env1, e, Some(exp.clone()))?,
                            None => self.infer(&env1, e)?,
                        }
                    } else {
                        self.infer(&env1, e)?
                    };
                    sub = compose(&sub, &s);
                    env1 = apply_env(&env1, &s);
                    ty = t.apply(&sub);
                }
                Ok((sub, ty))
            }

            HirExprKind::Binary { op, lhs, rhs } => {
                self.infer_binary(env, op, lhs, rhs, span, expected)
            }

            HirExprKind::Unary { op, expr: inner } => match op {
                UnOp::Neg => {
                    // 整数字面量取负：按取负后的值做范围检查（`-2147483648` 可存入 i32），
                    // 并直接记录内层字面量的目标类型（MIR 常量按目标槽位宽度落位）。
                    if let HirExprKind::Lit(Literal::Int(v)) = &inner.kind {
                        let target = expected.and_then(int_type_name).unwrap_or("i32");
                        let neg_v = if *v == i64::MIN { i64::MIN } else { -*v };
                        if !int_fits(neg_v, target) {
                            return Err(InferError::Custom(
                                format!("整数字面量 -{} 超出 {} 的范围", v, target),
                                span,
                            ));
                        }
                        let ty = Ty::Con(target.to_string());
                        self.expr_types.insert(inner.id, ty.clone());
                        self.require_trait(&ty, "Num", span);
                        return Ok((Subst::new(), ty));
                    }
                    let inner_exp =
                        expected.and_then(num_type_name).map(|n| Ty::Con(n.to_string()));
                    let (s, t) = match inner_exp {
                        Some(e) => self.infer_expect(env, inner, Some(e))?,
                        None => self.infer(env, inner)?,
                    };
                    let a = self.fresh_ty();
                    let su = unify(&t, &a).map_err(|e| InferError::Unify(e, span))?;
                    let ty = a.apply(&su);
                    self.require_trait(&ty, "Num", span);
                    Ok((compose(&s, &su), ty))
                }
                UnOp::Not => {
                    let (s, t) = self.infer(env, inner)?;
                    let su = unify(&t, &Ty::bool())
                        .map_err(|e| InferError::Unify(e, span))?;
                    Ok((compose(&s, &su), Ty::bool()))
                }
                UnOp::Ref => {
                    let inner_exp = match expected {
                        Some(Ty::Ref(t)) => Some((**t).clone()),
                        _ => None,
                    };
                    let (s, t) = match inner_exp {
                        Some(e) => self.infer_expect(env, inner, Some(e))?,
                        None => self.infer(env, inner)?,
                    };
                    Ok((s, Ty::Ref(Box::new(t))))
                }
                UnOp::Deref => {
                    let (s, t) = self.infer(env, inner)?;
                    if let Ty::Ptr(inner, _) = &t {
                        return Ok((s, (**inner).clone()));
                    }
                    let a = self.fresh_ty();
                    let su = unify(&t, &Ty::Ref(Box::new(a.clone())))
                        .map_err(|e| InferError::Unify(e, span))?;
                    Ok((compose(&s, &su), a.apply(&su)))
                }
                UnOp::Try => {
                    let (s, t) = self.infer(env, inner)?;
                    self.infer_try(s, t, span)
                }
            },

            HirExprKind::Try(inner) => {
                let (s, t) = self.infer(env, inner)?;
                self.infer_try(s, t, span)
            }

            HirExprKind::Field { base, name, safe } => {
                let (s, t) = self.infer(env, base)?;
                let base_ty = t.apply(&s);
                if *safe {
                    // 可选链字段访问：`base?.field`，base 为 Option<T>，结果 `Option<FieldTy>`。
                    let inner = self.fresh_ty();
                    let option_ty = Ty::App("std::option::Option".into(), vec![inner.clone()]);
                    let su = unify(&base_ty, &option_ty).map_err(|_| {
                        InferError::Custom(
                            format!("`?.` 左侧必须是 Option<T>，实际为 {:?}", base_ty),
                            span,
                        )
                    })?;
                    let inner_ty = inner.apply(&su);
                    let field_ty = self.lookup_field(&inner_ty, name, span).map_err(|_| {
                        InferError::BadField {
                            ty: inner_ty.clone(),
                            field: name.clone(),
                            span,
                        }
                    })?;
                    return Ok((
                        compose(&s, &su),
                        Ty::App("std::option::Option".into(), vec![field_ty]),
                    ));
                }
                let field_ty = self
                    .lookup_field(&base_ty, name, span)
                    .map_err(|_| InferError::BadField {
                        ty: base_ty.clone(),
                        field: name.clone(),
                        span,
                    })?;
                Ok((s, field_ty))
            }

            HirExprKind::Index { base, index } => {
                let (s1, t_base) = self.infer(env, base)?;
                let (s2, t_idx) = self.infer(&apply_env(env, &s1), index)?;
                let sub = compose(&s1, &s2);
                let elem = self.fresh_ty();
                let expected = Ty::App("List".into(), vec![elem.clone()]);
                // 与字段访问一致：`&List<T>` 上的下标自动解引用（MIR 侧本就剥离引用）。
                let base_ty = strip_refs(&t_base.apply(&sub));
                let su = unify(&base_ty, &expected)
                    .map_err(|e| InferError::Unify(e, span))?;
                let si = unify(&t_idx.apply(&sub), &Ty::int())
                    .map_err(|e| InferError::Unify(e, span))?;
                Ok((compose(&sub, &compose(&su, &si)), elem))
            }

            HirExprKind::StructLit { path, fields } => {
                self.infer_struct_lit(env, path, fields, span)
            }

            HirExprKind::Tuple(items) => {
                let mut sub = Subst::new();
                let mut tys = Vec::new();
                let mut env1 = env.clone();
                let exp_elems: Option<Vec<Ty>> = match expected {
                    Some(Ty::Tuple(es)) if es.len() == items.len() => Some(es.clone()),
                    _ => None,
                };
                for (i, item) in items.iter().enumerate() {
                    let exp = exp_elems.as_ref().map(|es| es[i].clone());
                    let (s, t) = match exp {
                        Some(e) => self.infer_expect(&env1, item, Some(e))?,
                        None => self.infer(&env1, item)?,
                    };
                    sub = compose(&sub, &s);
                    env1 = apply_env(&env1, &s);
                    tys.push(t.apply(&sub));
                }
                Ok((sub, Ty::Tuple(tys)))
            }

            HirExprKind::Array(items) => {
                let mut sub = Subst::new();
                // 期望为 List<T> 时，用元素类型作为各元素的期望类型。
                let exp_elem: Option<Ty> = match expected {
                    Some(Ty::App(n, args)) if args.len() == 1 && n == "List" => {
                        Some(args[0].clone())
                    }
                    _ => None,
                };
                let mut elem: Option<Ty> = exp_elem.clone();
                let mut env1 = env.clone();
                for item in items {
                    let (s, t) = match &elem {
                        Some(e) => {
                            let e = self.normalize_ty(&e.apply(&sub));
                            self.infer_expect(&env1, item, Some(e))?
                        }
                        None => self.infer(&env1, item)?,
                    };
                    sub = compose(&sub, &s);
                    env1 = apply_env(&env1, &s);
                    let t = t.apply(&sub);
                    match &elem {
                        None => elem = Some(t),
                        Some(e) => {
                            let su = unify(e, &t).map_err(|err| InferError::Unify(err, span))?;
                            elem = Some(e.apply(&su));
                            sub = compose(&sub, &su);
                        }
                    }
                }
                let e = elem.unwrap_or_else(|| self.fresh_ty()).apply(&sub);
                Ok((sub, Ty::App("List".into(), vec![e])))
            }

            HirExprKind::Cast { expr: inner, ty } => {
                let target = self.resolve_current_ht(ty);
                // `x as &dyn Trait`：与隐式强制同一路径（在 x 上记录强制，类型变为 &dyn Trait）。
                if matches!(&target, Ty::Ref(t) if matches!(t.as_ref(), Ty::Dyn { .. })) {
                    let (s, t) = self.infer_expect(env, inner, Some(target.clone()))?;
                    let t = self.normalize_ty(&t.apply(&s));
                    let ok =
                        matches!(&t, Ty::Ref(it) if matches!(it.as_ref(), Ty::Dyn { .. }));
                    if !ok {
                        return Err(InferError::Custom(
                            format!(
                                "`as` 转换为 `&dyn Trait` 需要 `&具体类型` 表达式，实际为 `{}`",
                                ty_display(&t)
                            ),
                            span,
                        ));
                    }
                    return Ok((s, target));
                }
                // 超出 i32 范围的整数字面量先按 i64 定型（再由 `as` 截断/转换），
                // 不能按目标类型定型，否则 `5000000000 as u8` 会误报超出 u8 范围；
                // 范围内的字面量（如 `200 as i8`、`-1 as u16`）仍按默认 i32 定型再由 `as` 截断。
                let out_of_i32 = |e: &HirExpr| -> bool {
                    match &e.kind {
                        HirExprKind::Lit(Literal::Int(v)) => {
                            *v < i32::MIN as i64 || *v > i32::MAX as i64
                        }
                        HirExprKind::Unary { op: UnOp::Neg, expr: lit } => {
                            matches!(&lit.kind, HirExprKind::Lit(Literal::Int(v))
                                if *v < i32::MIN as i64 || *v > i32::MAX as i64)
                        }
                        _ => false,
                    }
                };
                let (s, _) = if out_of_i32(inner) {
                    self.infer_expect(env, inner, Some(Ty::Con("i64".into())))?
                } else {
                    self.infer(env, inner)?
                };
                Ok((s, target))
            }

            HirExprKind::Await(inner) => {
                let (s, t) = self.infer(env, inner)?;
                let a = self.fresh_ty();
                let su = unify(&t, &Ty::App("Future".into(), vec![a.clone()]))
                    .map_err(|e| InferError::Unify(e, span))?;
                Ok((compose(&s, &su), a.apply(&su)))
            }

            HirExprKind::Return(value) => {
                let expected_ret = self.current_ret.clone().unwrap_or_else(Ty::unit);
                match value {
                    Some(v) => {
                        let (s, t) =
                            self.infer_expect(env, v, Some(expected_ret.clone()))?;
                        let su = unify(&t.apply(&s), &expected_ret)
                            .map_err(|e| InferError::Unify(e, span))?;
                        Ok((compose(&s, &su), Ty::Never))
                    }
                    None => {
                        let su = unify(&Ty::unit(), &expected_ret)
                            .map_err(|e| InferError::Unify(e, span))?;
                        Ok((su, Ty::Never))
                    }
                }
            }

            HirExprKind::Break | HirExprKind::Continue => Ok((Subst::new(), Ty::Never)),

            HirExprKind::Loop(body) => {
                let (s, t) = self.infer(env, body)?;
                let diverging = t.apply(&s).is_never();
                Ok((s, if diverging { Ty::Never } else { Ty::unit() }))
            }
        }
    }

    // ------------------------------------------------------------------
    // 子推导辅助：trait 求解
    // ------------------------------------------------------------------

    fn trait_closure(&self, start: &str) -> HashSet<String> {
        let mut out = HashSet::new();
        let mut stack = vec![start.to_string()];
        while let Some(cur) = stack.pop() {
            if cur == start && !out.insert(cur.clone()) {
                continue;
            }
            if let Some(info) = self.traits.get(&cur) {
                for st in &info.supertraits {
                    if out.insert(st.clone()) {
                        stack.push(st.clone());
                    }
                }
            }
            for st in builtin_supertraits(&cur) {
                if out.insert(st.to_string()) {
                    stack.push(st.to_string());
                }
            }
        }
        out
    }

    fn trait_implies(&self, bound: &str, tr: &str) -> bool {
        if bound == tr {
            return true;
        }
        self.trait_closure(bound).contains(tr)
    }

    fn generic_bound_implies(&self, idx: usize, tr: &str) -> bool {
        self.current_generics
            .get(idx)
            .map(|bs| bs.iter().any(|b| self.trait_implies(b, tr)))
            .unwrap_or(false)
    }

    /// 判断类型是否满足 trait 约束（含内建表、容器传递、泛型边界与用户 impl）。
    fn satisfies(&self, ty: &Ty, tr: &str) -> bool {
        if tr == "Cmp" {
            return self.satisfies_cmp(ty);
        }
        // `Sized`：`dyn Trait`（按值 unsized）不满足；其余类型（含泛型参数）默认满足。
        if tr == "Sized" {
            return !ty_is_unsized_dyn(ty);
        }
        match ty {
            Ty::Var(v) => {
                if (*v as usize) < self.current_generics.len() {
                    self.generic_bound_implies(*v as usize, tr)
                } else {
                    true // 未定推导变量：留待具体化后再判
                }
            }
            Ty::Rigid(v) => self.generic_bound_implies(*v as usize, tr),
            Ty::Error | Ty::Never => true,
            Ty::Constrained(inner, bounds) => {
                bounds.iter().any(|b| self.trait_implies(b, tr)) || self.satisfies(inner, tr)
            }
            Ty::Ref(inner) => self.satisfies(inner, tr),
            Ty::App(name, args) => {
                // 显式 impl（如 std 为 Option<T> 实现的 Eq）：还需按实际类型实参校验 impl 的
                // 泛型约束（`impl<T: Eq> Eq for Option<T>` 仅当实参类型满足 Eq 时才成立）。
                if self
                    .user_impls
                    .get(name)
                    .map(|ts| ts.iter().any(|t| self.trait_implies(t, tr)))
                    .unwrap_or(false)
                {
                    let ok = self.impls.iter().enumerate().any(|(idx, im)| {
                        im.target == *name
                            && im
                                .trait_name
                                .as_deref()
                                .map(|tn| self.trait_implies(tn, tr))
                                .unwrap_or(false)
                            && self.impl_bounds_hold(idx, im, args)
                    });
                    if ok {
                        return true;
                    }
                }
                is_builtin_impl(name, tr)
            }
            Ty::Con(name) => {
                if self
                    .user_impls
                    .get(name)
                    .map(|ts| ts.iter().any(|t| self.trait_implies(t, tr)))
                    .unwrap_or(false)
                {
                    return true;
                }
                is_builtin_impl(name, tr)
            }
            Ty::Ptr(..) => matches!(
                tr,
                "Eq" | "PartialEq" | "Clone" | "Copy" | "Ord" | "PartialOrd" | "Hash" | "Debug"
            ),
            Ty::Fun(..) => false,
            // 元组：元素都满足 `Eq`/`PartialEq` 时元组也满足（MIR 逐元素结构化比较）
            Ty::Tuple(elems) => {
                matches!(tr, "Eq" | "PartialEq")
                    && elems.iter().all(|e| self.satisfies(e, tr))
            }
            Ty::Dyn { trait_name, .. } => self.trait_implies(trait_name, tr),
        }
    }

    /// impl 的泛型约束在实际类型实参下是否全部满足（无约束直接放行）。
    fn impl_bounds_hold(&self, idx: usize, im: &ImplInfo, args: &[Ty]) -> bool {
        if im.generic_bounds.iter().all(|(_, bs)| bs.is_empty()) {
            return true;
        }
        let pattern = self.impl_target_pattern(im, idx);
        let actual = Ty::App(im.target.clone(), args.to_vec());
        let Ok(sub) = unify(&pattern, &actual) else {
            return false;
        };
        let base = 100_000u32 + (idx as u32) * 64;
        for (g, bounds) in &im.generic_bounds {
            let Some(vi) = im.generics.iter().position(|x| x == g) else {
                continue;
            };
            let ty = Ty::Var(base + vi as TyVar).apply(&sub);
            for b in bounds {
                if !self.satisfies(&ty, b) {
                    return false;
                }
            }
        }
        true
    }

    /// 比较运算符（`< <= > >=`）的约束：数值与字符可比较；泛型要求 `Ord`/`Num` 边界。
    fn satisfies_cmp(&self, ty: &Ty) -> bool {
        match ty {
            Ty::Var(v) => {
                if (*v as usize) < self.current_generics.len() {
                    let idx = *v as usize;
                    self.generic_bound_implies(idx, "Ord")
                        || self.generic_bound_implies(idx, "Num")
                } else {
                    true
                }
            }
            Ty::Rigid(v) => {
                let idx = *v as usize;
                self.generic_bound_implies(idx, "Ord") || self.generic_bound_implies(idx, "Num")
            }
            Ty::Error | Ty::Never => true,
            Ty::Constrained(inner, bounds) => {
                bounds.iter().any(|b| self.trait_implies(b, "Ord") || self.trait_implies(b, "Num"))
                    || self.satisfies_cmp(inner)
            }
            Ty::Ref(inner) => self.satisfies_cmp(inner),
            Ty::Con(name) => is_numeric_name(name) || name == "char",
            Ty::App(name, _) => self
                .user_impls
                .get(name)
                .map(|ts| ts.iter().any(|t| t == "Ord" || t == "Num"))
                .unwrap_or(false),
            Ty::Ptr(..) | Ty::Fun(..) | Ty::Tuple(_) | Ty::Dyn { .. } => false,
        }
    }

    /// 在函数末尾解析所有待检查约束。
    fn solve_predicates(&mut self, sub: &Subst) -> IResult<()> {
        let preds = std::mem::take(&mut self.pending_preds);
        for (tr, ty, span) in preds {
            let resolved = apply_deep(&ty, sub);
            if !self.satisfies(&resolved, &tr) {
                return Err(InferError::Custom(
                    format!("类型 {:?} 不满足约束 `{}`", resolved, tr),
                    span,
                ));
            }
        }
        Ok(())
    }

    /// 检查模式与 scrutinee 类型的结构一致性，返回引入的绑定及其类型。
    fn check_pattern(
        &mut self,
        pat: &HirPat,
        scrut: &Ty,
        span: Span,
    ) -> IResult<(Subst, Vec<(BindId, Ty)>)> {
        match &pat.kind {
            HirPatKind::Wildcard => Ok((Subst::new(), Vec::new())),

            HirPatKind::Bind(b) => {
                self.bind_types.insert(b.id, scrut.clone());
                Ok((Subst::new(), vec![(b.id, scrut.clone())]))
            }

            HirPatKind::Lit(lit) => {
                let lt = self.literal_ty_expected(lit, Some(scrut), span)?;
                let s = unify(scrut, &lt)
                    .map_err(|e| InferError::Unify(e, span))?;
                Ok((s.clone(), Vec::new()))
            }

            HirPatKind::Ref(inner) => {
                let elem = self.fresh_ty();
                let s = unify(scrut, &Ty::Ref(Box::new(elem.clone())))
                    .map_err(|e| InferError::Unify(e, span))?;
                let (s2, binds) = self.check_pattern(inner, &elem.apply(&s), span)?;
                Ok((compose(&s, &s2), binds))
            }

            HirPatKind::Tuple(ps) => {
                let elems: Vec<Ty> = (0..ps.len()).map(|_| self.fresh_ty()).collect();
                let s = unify(scrut, &Ty::Tuple(elems.clone()))
                    .map_err(|e| InferError::Unify(e, span))?;
                let mut sub = s;
                let mut binds = Vec::new();
                for (p, e) in ps.iter().zip(elems) {
                    let (sp, b) = self.check_pattern(p, &e.apply(&sub), span)?;
                    sub = compose(&sub, &sp);
                    binds.extend(b);
                }
                Ok((sub, binds))
            }

            HirPatKind::Variant { path, args } => {
                let key = path.join("::");
                let Some(info) = self.variant_info.get(&key).cloned() else {
                    // 未知变体（外部枚举）：fresh 字段，宽容处理。
                    let mut sub = Subst::new();
                    let mut binds = Vec::new();
                    for p in args {
                        let fresh = self.fresh_ty();
                        let (sp, b) = self.check_pattern(p, &fresh, span)?;
                        sub = compose(&sub, &sp);
                        binds.extend(b);
                    }
                    return Ok((sub, binds));
                };
                if !info.named_fields.is_empty() && args.is_empty() {
                    return Err(InferError::InvalidPattern(span));
                }
                if info.tuple_fields.len() != args.len() {
                    return Err(InferError::InvalidPattern(span));
                }
                let generics: Vec<Ty> = (0..info.generics.len())
                    .map(|_| self.fresh_ty())
                    .collect();
                let vars: HashMap<String, Ty> = info
                    .generics
                    .iter()
                    .cloned()
                    .zip(generics.iter().cloned())
                    .collect();
                let enum_ty = Ty::App(info.enum_name.clone(), generics);
                let s = unify(scrut, &enum_ty).map_err(|e| InferError::Unify(e, span))?;
                let mut sub = s;
                let mut binds = Vec::new();
                for (p, ht) in args.iter().zip(info.tuple_fields.iter()) {
                    let ft = self.normalize_ty(&resolve_hty(ht, &vars).apply(&sub));
                    let (sp, b) = self.check_pattern(p, &ft, span)?;
                    sub = compose(&sub, &sp);
                    binds.extend(b);
                }
                Ok((sub, binds))
            }

            HirPatKind::Struct { path, fields } => {
                let key = path.join("::");
                if let Some(info) = self.variant_info.get(&key).cloned() {
                    if info.named_fields.is_empty() {
                        return Err(InferError::InvalidPattern(span));
                    }
                    let generics: Vec<Ty> = (0..info.generics.len())
                        .map(|_| self.fresh_ty())
                        .collect();
                    let vars: HashMap<String, Ty> = info
                        .generics
                        .iter()
                        .cloned()
                        .zip(generics.iter().cloned())
                        .collect();
                    let enum_ty = Ty::App(info.enum_name.clone(), generics);
                    let s = unify(scrut, &enum_ty).map_err(|e| InferError::Unify(e, span))?;
                    let mut sub = s;
                    let mut binds = Vec::new();
                    for (fname, p) in fields {
                        let (_, ht) = info
                            .named_fields
                            .iter()
                            .find(|(n, _)| n == fname)
                            .ok_or_else(|| InferError::BadField {
                                ty: enum_ty.clone(),
                                field: fname.clone(),
                                span,
                            })?;
                        let ft = self.normalize_ty(&resolve_hty(ht, &vars).apply(&sub));
                        let (sp, b) = self.check_pattern(p, &ft, span)?;
                        sub = compose(&sub, &sp);
                        binds.extend(b);
                    }
                    return Ok((sub, binds));
                }
                let Some(fs) = self.struct_fields.get(&key).cloned() else {
                    // 未知结构体：宽容处理。
                    let mut sub = Subst::new();
                    let mut binds = Vec::new();
                    for (_, p) in fields {
                        let fresh = self.fresh_ty();
                        let (sp, b) = self.check_pattern(p, &fresh, span)?;
                        sub = compose(&sub, &sp);
                        binds.extend(b);
                    }
                    return Ok((sub, binds));
                };
                let struct_ty = Ty::App(key.clone(), Vec::new());
                let s = unify(scrut, &struct_ty).map_err(|e| InferError::Unify(e, span))?;
                let mut sub = s;
                let mut binds = Vec::new();
                for (fname, p) in fields {
                    let (_, ht) = fs
                        .iter()
                        .find(|(n, _)| n == fname)
                        .ok_or_else(|| InferError::BadField {
                            ty: struct_ty.clone(),
                            field: fname.clone(),
                            span,
                        })?;
                    let (sp, b) = self.check_pattern(p, ht, span)?;
                    sub = compose(&sub, &sp);
                    binds.extend(b);
                }
                Ok((sub, binds))
            }

            HirPatKind::Or(ps) => {
                let mut sub = Subst::new();
                let mut binds: Vec<(BindId, Ty)> = Vec::new();
                for p in ps {
                    let (sp, b) = self.check_pattern(p, &scrut.apply(&sub), span)?;
                    sub = compose(&sub, &sp);
                    for (id, ty) in b {
                        if let Some((_, existing)) = binds.iter_mut().find(|(i, _)| *i == id) {
                            let sj = unify(existing, &ty)
                                .map_err(|e| InferError::Unify(e, span))?;
                            *existing = existing.apply(&sj);
                            sub = compose(&sub, &sj);
                        } else {
                            binds.push((id, ty));
                        }
                    }
                }
                Ok((sub, binds))
            }
        }
    }

    /// 合并两个分支的类型：Never 分支被吸收；否则要求二者合一。
    fn join_branches(&self, a: &Ty, b: &Ty, span: Span) -> IResult<(Subst, Ty)> {
        if a.is_never() {
            return Ok((Subst::new(), b.clone()));
        }
        if b.is_never() {
            return Ok((Subst::new(), a.clone()));
        }
        let s = unify(a, b).map_err(|e| InferError::Unify(e, span))?;
        Ok((s.clone(), a.apply(&s)))
    }

    /// 闭包：期望为函数类型时（如 `let f: fn(i64) -> i64 = |x| x + 1;`），形参/返回类型取期望。
    fn infer_closure(
        &mut self,
        env: &Env,
        params: &[Bind],
        body: &HirExpr,
        expected: Option<&Ty>,
    ) -> IResult<(Subst, Ty)> {
        let mut env2 = env.clone();
        let mut param_tys = Vec::new();
        let exp_fun: Option<(Vec<Ty>, Ty)> = match expected {
            Some(Ty::Fun(ps, r)) if ps.len() == params.len() => Some((ps.clone(), (**r).clone())),
            _ => None,
        };
        for (i, p) in params.iter().enumerate() {
            let tv = match &exp_fun {
                Some((ps, _)) => ps[i].clone(),
                None => self.fresh_ty(),
            };
            param_tys.push(tv.clone());
            Rc::make_mut(&mut env2).insert(p.id, Scheme::mono(tv.clone()));
            self.bind_types.insert(p.id, tv);
        }
        let (sub, body_ty) = match &exp_fun {
            Some((_, r)) => self.infer_expect(&env2, body, Some(r.clone()))?,
            None => self.infer(&env2, body)?,
        };
        let tys: Vec<Ty> = param_tys.iter().map(|t| t.apply(&sub)).collect();
        let ret = body_ty.apply(&sub);
        Ok((sub, Ty::Fun(tys, Box::new(ret))))
    }

    /// `let`：先解析标注，把标注类型作为初值表达式的期望类型（如 `let x: i64 = 10;`）。
    /// `let` 绑定链：沿 `Let` 链**迭代**处理，不按语句数递归。
    /// HIR 把块展开成右嵌套的 `Let { value, body }`；逐条递归遍历会让栈随函数语句数
    /// 线性增长（调试构建下一层推导帧可达几十 KB，几十条语句就能把默认线程栈打爆）。
    fn infer_let(
        &mut self,
        env: &Env,
        bind: &Bind,
        ty: Option<&HType>,
        value: &HirExpr,
        body: &HirExpr,
        expected: Option<&Ty>,
    ) -> IResult<(Subst, Ty)> {
        let mut cur_env: Env = env.clone();
        let mut total = Subst::new();
        // 环境里含类型变量的绑定 id：只有它们会被后续替换改写；单态绑定（如 `i32`/`String`）
        // 对任何替换都不变，无需每条语句都扫一遍，否则每条语句 O(env) → 整体 O(n²)。
        let mut live: Vec<u32> = env
            .iter()
            .filter(|(_, s)| !s.ty.ftv().is_empty())
            .map(|(id, _)| *id)
            .collect();
        let mut cur_bind: &Bind = bind;
        let mut cur_ty: Option<&HType> = ty;
        let mut cur_value: &HirExpr = value;
        let mut cur_body: &HirExpr = body;
        loop {
            let annotated = cur_ty.map(|ht| self.resolve_current_ht(ht));
            let (s1, t1) = match &annotated {
                Some(ann) => self.infer_expect(&cur_env, cur_value, Some(ann.clone()))?,
                None => self.infer(&cur_env, cur_value)?,
            };
            // 就地推进环境：`s1` 为空时直接沿用（不克隆整表）；否则只原地改写 live 绑定。
            let env1 = apply_env_live(cur_env, &s1, &live);

            let mut sub_ann = Subst::new();
            let (value_ty, env_ann) = match annotated {
                Some(annotated) => {
                    let s = unify(&t1.apply(&s1), &annotated)
                        .map_err(|e| InferError::Unify(e, cur_value.span))?;
                    // 标注上的合一替换必须并回整体替换，否则初值表达式内部的类型变量
                    // （如 `let v: Vec<i32> = Vec::new();` 中构造器返回的类型变量）不会被具体化。
                    let env_ann = apply_env_live(env1, &s, &live);
                    sub_ann = s;
                    (annotated.apply(&sub_ann), env_ann)
                }
                None => (t1.apply(&s1), env1),
            };

            // 单态值直接 mono（`generalize` 对无自由变量的类型也走这条快路径，省一次扫描）。
            let value_is_mono = value_ty.ftv().is_empty();
            let scheme = if value_is_mono {
                Scheme::mono(value_ty.clone())
            } else {
                Scheme::generalize(&env_ann, &value_ty)
            };
            self.bind_types.insert(cur_bind.id, value_ty);
            let mut env2 = env_ann;
            Rc::make_mut(&mut env2).insert(cur_bind.id, scheme);
            if !value_is_mono {
                live.push(cur_bind.id);
            }
            let s_step = compose(&s1, &sub_ann);
            if !s_step.is_empty() {
                // 等价于 `total = compose(&total, &s_step)`，但原地并入、不整表克隆累计替换：
                // s_step 的值按旧 total 展开后插入。
                let applied: Vec<(TyVar, Ty)> =
                    s_step.iter().map(|(k, v)| (*k, v.apply(&total))).collect();
                for (k, v) in applied {
                    total.insert(k, v);
                }
            }

            // 下一条语句仍是 `let` 时继续迭代；否则尾表达式按期望类型推导并收尾
            // （let 表达式的结果就是 body 的结果，期望类型继续传给 body）。
            let next = match &cur_body.kind {
                HirExprKind::Let { bind, ty, value, body } => {
                    Some((bind, ty.as_ref(), value.as_ref(), body.as_ref()))
                }
                _ => None,
            };
            match next {
                Some((b, t, v, bd)) => {
                    cur_env = env2;
                    cur_bind = b;
                    cur_ty = t;
                    cur_value = v;
                    cur_body = bd;
                }
                None => {
                    let (s2, t2) = self.infer_expect(&env2, cur_body, expected.cloned())?;
                    return Ok((
                        if s2.is_empty() { total } else { compose(&total, &s2) },
                        t2,
                    ));
                }
            }
        }
    }

    /// 调用实参：已具形的被调类型（具体函数/方法）用形参类型作为实参的期望类型；
    /// 泛型函数的形参可能是未定变量，此时字面量按默认 i32 推导。
    /// `Field` 形态的被调（`base.name(args)`）类型推导：先按字段/方法混合查一次，
    /// 结果记作 callee 节点类型（与 MIR `lower_call` 的 `is_field` 判定一致）；
    /// 字段类型不是函数值时回退到同名方法（方法优先于非函数同名字段，如 `Error::message()`）。
    fn infer_field_callee(
        &mut self,
        env: &Env,
        callee: &HirExpr,
        base: &HirExpr,
        name: &str,
        span: Span,
    ) -> IResult<(Subst, Ty)> {
        let (s0, t_base) = self.infer(env, base)?;
        let base_ty = self.normalize_ty(&t_base.apply(&s0));
        let field_ty = self.lookup_field(&base_ty, name, span).map_err(|e| match e {
            // 方法存在但方法级 `where Self: ...` 约束不满足：保留具体原因。
            InferError::Custom(_, _) => e,
            _ => InferError::BadField {
                ty: base_ty.clone(),
                field: name.to_string(),
                span,
            },
        })?;
        let field_ty = self.normalize_ty(&field_ty);
        // 只调用 `infer(callee)` 会写入该类型；手动记录，供 MIR 判定 is_field。
        self.expr_types.insert(callee.id, field_ty.clone());
        let call_ty = if matches!(strip_refs(&field_ty), Ty::Fun(..)) {
            field_ty
        } else {
            match self.lookup_method_only(&base_ty, name, span)? {
                Some(mt) => self.normalize_ty(&mt),
                None => field_ty,
            }
        };
        Ok((s0, call_ty))
    }

    fn infer_call_args(
        &mut self,
        env: Env,
        callee_ty: &Ty,
        args: &[HirExpr],
        mut sub: Subst,
    ) -> IResult<(Subst, Vec<Ty>)> {
        let mut arg_tys = Vec::new();
        let mut current_env = env;
        let callee_cur = callee_ty.apply(&sub);
        let param_expects: Option<Vec<Ty>> = match &callee_cur {
            Ty::Fun(ps, _) if ps.len() == args.len() => Some(ps.clone()),
            _ => None,
        };
        for (i, arg) in args.iter().enumerate() {
            let exp = param_expects.as_ref().map(|ps| ps[i].apply(&sub));
            let (s, t) = match exp {
                Some(e) => self.infer_expect(&current_env, arg, Some(e))?,
                None => self.infer(&current_env, arg)?,
            };
            sub = compose(&sub, &s);
            current_env = apply_env(&current_env, &s);
            arg_tys.push(t.apply(&sub));
        }
        Ok((sub, arg_tys))
    }

    /// 结构体/具名变体字面量：先按声明算出字段期望类型，再据此推导字段值
    /// （字面量按字段类型定型）。
    fn infer_struct_lit(
        &mut self,
        env: &Env,
        path: &[String],
        fields: &[(String, HirExpr)],
        span: Span,
    ) -> IResult<(Subst, Ty)> {
        let name = path.join("::");

        // 具名结构体字面量
        if let Some((generics, decls)) = self.struct_decls.get(&name).cloned() {
            let gargs: Vec<Ty> = (0..generics.len()).map(|_| self.fresh_ty()).collect();
            let vars: HashMap<String, Ty> =
                generics.iter().cloned().zip(gargs.iter().cloned()).collect();
            if fields.len() != decls.len() {
                return Err(InferError::Custom(
                    format!(
                        "struct {} expects {} fields, got {}",
                        name,
                        decls.len(),
                        fields.len()
                    ),
                    span,
                ));
            }
            let mut sub = Subst::new();
            for (fname, e) in fields {
                let (_, ht) = decls.iter().find(|(n, _)| n == fname).ok_or_else(|| {
                    InferError::BadField {
                        ty: Ty::App(name.clone(), gargs.clone()),
                        field: fname.clone(),
                        span,
                    }
                })?;
                let declared = self.normalize_ty(&resolve_hty(ht, &vars).apply(&sub));
                let (s, t) =
                    self.infer_expect(&apply_env(env, &sub), e, Some(declared.clone()))?;
                sub = compose(&sub, &s);
                let vty = t.apply(&sub);
                let declared = self.normalize_ty(&declared.apply(&sub));
                let su = unify(&vty, &declared).map_err(|e| InferError::Unify(e, span))?;
                sub = compose(&sub, &su);
            }
            let ty = Ty::App(name, gargs.iter().map(|t| t.apply(&sub)).collect());
            return Ok((sub, ty));
        }

        // 枚举具名变体构造：`Shape::Rect { w: 1.0, h: 2.0 }`
        if let Some(info) = self.variant_info.get(&name).cloned() {
            if info.named_fields.is_empty() {
                return Err(InferError::BadField {
                    ty: Ty::App(info.enum_name.clone(), vec![]),
                    field: name.clone(),
                    span,
                });
            }
            let gargs: Vec<Ty> = (0..info.generics.len()).map(|_| self.fresh_ty()).collect();
            let vars: HashMap<String, Ty> = info
                .generics
                .iter()
                .cloned()
                .zip(gargs.iter().cloned())
                .collect();
            if fields.len() != info.named_fields.len() {
                return Err(InferError::Custom(
                    format!(
                        "变体 {} 期待 {} 个字段，实际 {}",
                        name,
                        info.named_fields.len(),
                        fields.len()
                    ),
                    span,
                ));
            }
            let mut sub = Subst::new();
            for (fname, e) in fields {
                let (_, ht) = info
                    .named_fields
                    .iter()
                    .find(|(n, _)| n == fname)
                    .ok_or_else(|| InferError::BadField {
                        ty: Ty::App(info.enum_name.clone(), gargs.clone()),
                        field: fname.clone(),
                        span,
                    })?;
                let declared = self.normalize_ty(&resolve_hty(ht, &vars).apply(&sub));
                let (s, t) =
                    self.infer_expect(&apply_env(env, &sub), e, Some(declared.clone()))?;
                sub = compose(&sub, &s);
                let vty = t.apply(&sub);
                let declared = self.normalize_ty(&declared.apply(&sub));
                let su = unify(&vty, &declared).map_err(|e| InferError::Unify(e, span))?;
                sub = compose(&sub, &su);
            }
            let ty = Ty::App(
                info.enum_name.clone(),
                gargs.iter().map(|t| t.apply(&sub)).collect(),
            );
            return Ok((sub, ty));
        }

        // 外部未知类型：按具名类型宽容构造
        let mut sub = Subst::new();
        for (_, e) in fields {
            let (s, _t) = self.infer(&apply_env(env, &sub), e)?;
            sub = compose(&sub, &s);
        }
        Ok((sub, Ty::App(name, Vec::new())))
    }

    fn infer_binary(
        &mut self,
        env: &Env,
        op: &BinOp,
        lhs: &HirExpr,
        rhs: &HirExpr,
        span: Span,
        expected: Option<&Ty>,
    ) -> IResult<(Subst, Ty)> {
        let is_arith = matches!(
            op,
            BinOp::Add
                | BinOp::Sub
                | BinOp::Mul
                | BinOp::Div
                | BinOp::Mod
                | BinOp::BitAnd
                | BinOp::BitOr
        );
        // 算术运算在期望为数值类型时，把期望传给首个操作数（如 `let x: i64 = 1 + 2;`）。
        let first_exp: Option<Ty> = if is_arith {
            expected.and_then(num_type_name).map(|n| Ty::Con(n.to_string()))
        } else {
            None
        };
        // 右侧是比较/算术/赋值对象且左侧只是数值字面量时，先推右侧，
        // 再用右侧类型定型左侧字面量（如 `10 == x` / `1 + x`，x: i64）。
        let cmp_or_arith = is_arith
            || matches!(
                op,
                BinOp::Eq | BinOp::Ne | BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge
            );
        let swap = cmp_or_arith
            && is_numeric_literal_expr(lhs)
            && !is_numeric_literal_expr(rhs);
        let (first, second) = if swap { (rhs, lhs) } else { (lhs, rhs) };

        let (sf, tf) = match &first_exp {
            Some(e) if !swap => self.infer_expect(env, first, Some(e.clone()))?,
            _ => self.infer(env, first)?,
        };
        let envf = apply_env(env, &sf);
        let tf0 = tf.apply(&sf);

        // `a ?? b`：先约束 a 为 Option<T>，再用 T 作为 b 的期望类型（字面量按 T 定型）。
        if matches!(op, BinOp::Coalesce) {
            let t = match expected {
                Some(e) if matches!(e, Ty::Con(_) | Ty::App(..) | Ty::Tuple(_)) => e.clone(),
                _ => self.fresh_ty(),
            };
            let opt = Ty::App("std::option::Option".into(), vec![t.clone()]);
            let su1 = unify(&tf0, &opt).map_err(|_| {
                InferError::Custom(
                    format!("`??` 左侧必须是 Option<T>，实际为 {:?}", tf0),
                    span,
                )
            })?;
            let env2 = apply_env(&envf, &su1);
            let t_res = t.apply(&su1);
            let (s2, t2) = self.infer_expect(&env2, rhs, Some(t_res.clone()))?;
            let sub = compose(&compose(&sf, &su1), &s2);
            let t_final = t_res.apply(&sub);
            let su2 = unify(&t2.apply(&sub), &t_final)
                .map_err(|e| InferError::Unify(e, span))?;
            return Ok((compose(&sub, &su2), t_final.apply(&su2)));
        }

        // 其余二元运算：用首个操作数的类型作为第二个操作数的期望类型
        // （如 `x == 10`、`x + 1`、`x = 10` 中 x: i64）。
        let second_exp: Option<Ty> = if matches!(op, BinOp::Assign) || cmp_or_arith {
            Some(tf0.clone())
        } else {
            None
        };
        let (ss, ts) = match &second_exp {
            Some(e) => self.infer_expect(&envf, second, Some(e.clone()))?,
            None => self.infer(&envf, second)?,
        };
        let sub = compose(&sf, &ss);
        let (t1, t2) = if swap { (ts, tf) } else { (tf, ts) };
        let a = t1.apply(&sub);
        let b = t2.apply(&sub);

        match op {
            BinOp::Assign => {
                if let HirExprKind::Field { safe: true, .. } = &lhs.kind {
                    return Err(InferError::Custom(
                        "不能给 `?.` 可选链结果赋值".into(),
                        span,
                    ));
                }
                let su = unify(&a, &b).map_err(|e| InferError::Unify(e, span))?;
                Ok((compose(&sub, &su), Ty::unit()))
            }
            BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::Div | BinOp::Mod => {
                let su = unify(&a, &b).map_err(|e| InferError::Unify(e, span))?;
                let ty = a.apply(&su);
                // `String + String` 为拼接，不要求 Num
                if matches!(op, BinOp::Add) && ty == Ty::string() {
                    return Ok((compose(&sub, &su), ty));
                }
                self.require_trait(&ty, "Num", span);
                Ok((compose(&sub, &su), ty))
            }
            BinOp::Eq | BinOp::Ne => {
                let su = unify(&a, &b).map_err(|e| InferError::Unify(e, span))?;
                let ty = a.apply(&su);
                self.require_trait(&ty, "Eq", span);
                Ok((compose(&sub, &su), Ty::bool()))
            }
            BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge => {
                let su = unify(&a, &b).map_err(|e| InferError::Unify(e, span))?;
                let ty = a.apply(&su);
                self.require_trait(&ty, "Cmp", span);
                Ok((compose(&sub, &su), Ty::bool()))
            }
            BinOp::And | BinOp::Or => {
                let su1 = unify(&a, &Ty::bool()).map_err(|e| InferError::Unify(e, span))?;
                let su2 = unify(&b.apply(&su1), &Ty::bool())
                    .map_err(|e| InferError::Unify(e, span))?;
                Ok((compose(&sub, &compose(&su1, &su2)), Ty::bool()))
            }
            BinOp::BitAnd | BinOp::BitOr => {
                // 位运算要求两侧为同一整数类型（不再硬编码 i32）。
                let su = unify(&a, &b).map_err(|e| InferError::Unify(e, span))?;
                let ty = a.apply(&su);
                let ok = int_type_name(&ty).is_some()
                    || matches!(ty, Ty::Var(_) | Ty::Rigid(_) | Ty::Error | Ty::Never);
                if !ok {
                    return Err(InferError::Custom(
                        format!("位运算 `&`/`|` 只支持整数类型，实际为 {:?}", ty),
                        span,
                    ));
                }
                Ok((compose(&sub, &su), ty))
            }
            BinOp::Coalesce => unreachable!("handled above"),
            BinOp::Range | BinOp::RangeInclusive => {
                let su1 = unify(&a, &Ty::int()).map_err(|e| InferError::Unify(e, span))?;
                let su2 = unify(&b.apply(&su1), &Ty::int())
                    .map_err(|e| InferError::Unify(e, span))?;
                Ok((compose(&sub, &compose(&su1, &su2)), Ty::App("List".into(), vec![Ty::int()])))
            }
        }
    }

    /// `expr?`：从 `Result<T, E>` / `Option<T>` 中取出 T，并校验外层函数返回类型：
    /// - Option 上的 `?` 要求外层返回 `Option<_>`；
    /// - Result 上的 `?` 要求外层返回 `Result<_, E>`（错误类型必须一致）。
    fn infer_try(&mut self, sub: Subst, t: Ty, span: Span) -> IResult<(Subst, Ty)> {
        let a = self.fresh_ty();
        let e = self.fresh_ty();
        let result = Ty::App("std::result::Result".into(), vec![a.clone(), e.clone()]);
        let option = Ty::App("std::option::Option".into(), vec![a.clone()]);
        let t_sub = t.apply(&sub);
        let (su, is_result) = match unify(&t_sub, &result) {
            Ok(su) => (su, true),
            Err(_) => match unify(&t_sub, &option) {
                Ok(su) => (su, false),
                Err(_) => {
                    return Err(InferError::Custom(
                        format!(
                            "`?` 只能用于 Result<T, E> 或 Option<T>，实际类型为 {:?}",
                            t_sub
                        ),
                        span,
                    ))
                }
            },
        };
        let total = compose(&sub, &su);
        let ret = self
            .current_ret
            .clone()
            .ok_or_else(|| InferError::Custom("`?` 只能出现在函数体内".into(), span))?;
        let ret_sub = ret.apply(&total);
        let ret_ok = self.fresh_ty();
        let (expected, kind_name, detail) = if is_result {
            let err_ty = e.apply(&total);
            (
                Ty::App("std::result::Result".into(), vec![ret_ok, err_ty.clone()]),
                "Result",
                format!("错误类型 {:?}", err_ty),
            )
        } else {
            (
                Ty::App("std::option::Option".into(), vec![ret_ok]),
                "Option",
                "Option".to_string(),
            )
        };
        let s_ret = unify(&ret_sub, &expected).map_err(|_| {
            InferError::Custom(
                format!(
                    "`?` 用于 {} 时要求外层函数返回 {}（{}），实际返回 {:?}",
                    kind_name, kind_name, detail, ret_sub
                ),
                span,
            )
        })?;
        let final_sub = compose(&total, &s_ret);
        Ok((final_sub.clone(), a.apply(&final_sub)))
    }

    /// 查找字段/方法类型：结构体字段、impl 方法派发、trait 默认方法、内建方法。
    fn lookup_field(&mut self, base: &Ty, name: &str, span: Span) -> IResult<Ty> {
        let bare = strip_refs(base);

        match &bare {
            Ty::App(type_name, args) => {
                let args = args.clone();
                // 1) 用户 struct 字段（泛型字段按实参替换）
                if let Some(fields) = self.struct_fields.get(type_name).cloned() {
                    if let Some((_, ty)) = fields.iter().find(|(n, _)| n == name) {
                        return Ok(self.normalize_ty(&subst_vars(ty, &args)));
                    }
                }
                // 2) impl 方法派发（含 trait impl 方法）
                if let Some(fn_name) = self
                    .impl_methods
                    .get(type_name)
                    .and_then(|m| m.get(name))
                    .cloned()
                {
                    if let Some(ty) =
                        self.impl_method_callable(&fn_name, &Ty::App(type_name.clone(), args.clone()), span)?
                    {
                        return Ok(ty);
                    }
                }
                // 3) trait 默认方法
                if let Some(ty) = self.trait_default_method(type_name, &Ty::App(type_name.clone(), args.clone()), name)? {
                    return Ok(ty);
                }
                // 4) 内建容器方法
                if let Some(ty) = self.builtin_app_method(type_name, &args, name) {
                    return Ok(ty);
                }
                if self.struct_fields.contains_key(type_name)
                    || self.enum_defs.contains_key(type_name)
                {
                    return Err(InferError::BadField {
                        ty: Ty::App(type_name.clone(), args.clone()),
                        field: name.to_string(),
                        span,
                    });
                }
                Ok(self.fresh_ty())
            }
            Ty::Con(type_name) => {
                // 用户/std 在原始/内建类型上声明的 impl 方法（如 `impl String { fn len ... }`）
                if let Some(fn_name) = self
                    .impl_methods
                    .get(type_name)
                    .and_then(|m| m.get(name))
                    .cloned()
                {
                    if let Some(ty) =
                        self.impl_method_callable(&fn_name, &Ty::Con(type_name.clone()), span)?
                    {
                        return Ok(ty);
                    }
                }
                if let Some(ty) = self.builtin_con_method(type_name, name) {
                    return Ok(ty);
                }
                if let Some(ty) =
                    self.trait_default_method(type_name, &Ty::Con(type_name.clone()), name)?
                {
                    return Ok(ty);
                }
                Err(InferError::BadField {
                    ty: Ty::Con(type_name.clone()),
                    field: name.to_string(),
                    span,
                })
            }
            Ty::Tuple(elems) => {
                let idx = name.parse::<usize>().map_err(|_| InferError::BadField {
                    ty: Ty::Tuple(elems.clone()),
                    field: name.to_string(),
                    span,
                })?;
                match elems.get(idx) {
                    Some(ty) => Ok(self.normalize_ty(ty)),
                    None => Err(InferError::BadField {
                        ty: Ty::Tuple(elems.clone()),
                        field: name.to_string(),
                        span,
                    }),
                }
            }
            Ty::Ptr(inner, mutable) => {
                match name {
                    "offset" => {
                        return Ok(Ty::Fun(
                            vec![Ty::int()],
                            Box::new(Ty::Ptr(inner.clone(), *mutable)),
                        ));
                    }
                    "is_null" => return Ok(Ty::Fun(Vec::new(), Box::new(Ty::bool()))),
                    _ => {}
                }
                Err(InferError::BadField {
                    ty: bare.clone(),
                    field: name.to_string(),
                    span,
                })
            }
            Ty::Rigid(v) | Ty::Var(v) => {
                if let Some(ty) = self.generic_bound_method(*v, name, span)? {
                    return Ok(ty);
                }
                Ok(self.fresh_ty())
            }
            Ty::Constrained(inner, bounds) => {
                if let Some(ty) = self.bounds_method(inner, bounds, name, span)? {
                    return Ok(ty);
                }
                return self.lookup_field(inner, name, span);
            }
            // `&dyn Trait`：按 trait 声明（含超 trait）查方法签名，`Self` 绑定到 `dyn Trait`，
            // `Self::Assoc` 经 `__proj__` 归约到 `dyn Trait<Assoc = ...>` 的绑定类型。
            Ty::Dyn { trait_name, .. } => {
                let tr = trait_name.clone();
                if let Some(ty) = self.bounds_method(&bare, &[tr], name, span)? {
                    return Ok(ty);
                }
                Err(InferError::BadField {
                    ty: bare.clone(),
                    field: name.to_string(),
                    span,
                })
            }
            _ => Ok(self.fresh_ty()),
        }
    }

    /// 仅按方法查找（impl 方法、trait 默认方法、内建方法），不含结构体字段。
    /// 用于 `e.message()` 这类字段与方法同名的调用：字段类型不是函数值时方法优先。
    fn lookup_method_only(&mut self, base: &Ty, name: &str, span: Span) -> IResult<Option<Ty>> {
        let bare = strip_refs(base);
        match &bare {
            Ty::App(type_name, args) => {
                let args = args.clone();
                if let Some(fn_name) =
                    self.impl_methods.get(type_name).and_then(|m| m.get(name)).cloned()
                {
                    if let Some(ty) = self.impl_method_callable(
                        &fn_name,
                        &Ty::App(type_name.clone(), args.clone()),
                        span,
                    )? {
                        return Ok(Some(ty));
                    }
                }
                if let Some(ty) = self.trait_default_method(
                    type_name,
                    &Ty::App(type_name.clone(), args.clone()),
                    name,
                )? {
                    return Ok(Some(ty));
                }
                if let Some(ty) = self.builtin_app_method(type_name, &args, name) {
                    return Ok(Some(ty));
                }
                Ok(None)
            }
            Ty::Con(type_name) => {
                if let Some(fn_name) =
                    self.impl_methods.get(type_name).and_then(|m| m.get(name)).cloned()
                {
                    if let Some(ty) =
                        self.impl_method_callable(&fn_name, &Ty::Con(type_name.clone()), span)?
                    {
                        return Ok(Some(ty));
                    }
                }
                if let Some(ty) = self.builtin_con_method(type_name, name) {
                    return Ok(Some(ty));
                }
                Ok(None)
            }
            Ty::Ptr(inner, mutable) => {
                match name {
                    "offset" => {
                        return Ok(Some(Ty::Fun(
                            vec![Ty::int()],
                            Box::new(Ty::Ptr(inner.clone(), *mutable)),
                        )));
                    }
                    "is_null" => return Ok(Some(Ty::Fun(Vec::new(), Box::new(Ty::bool())))),
                    _ => {}
                }
                Ok(None)
            }
            Ty::Rigid(v) | Ty::Var(v) => self.generic_bound_method(*v, name, span),
            Ty::Constrained(inner, bounds) => {
                if let Some(ty) = self.bounds_method(inner, bounds, name, span)? {
                    return Ok(Some(ty));
                }
                self.lookup_method_only(inner, name, span)
            }
            Ty::Dyn { trait_name, .. } => {
                let tr = trait_name.clone();
                self.bounds_method(&bare, &[tr], name, span)
            }
            _ => Ok(None),
        }
    }

    /// 泛型参数上的 trait 方法派发：按边界（含超 trait）查方法签名，`Self` 绑定到该参数。
    fn generic_bound_method(&mut self, v: TyVar, name: &str, span: Span) -> IResult<Option<Ty>> {
        let idx = v as usize;
        let Some(bounds) = self.current_generics.get(idx).cloned() else {
            return Ok(None);
        };
        self.bounds_method(&Ty::Rigid(v), &bounds, name, span)
    }

    /// 在已知 `self_ty` 满足 `bounds` 的前提下查 trait 方法（含超 trait 闭包）。
    /// 关联类型 `Self::Assoc` 编码为 `Constrained(__proj__Assoc(self_ty), assoc_bounds)`，
    /// 从而让 `T::Iter` 在泛型体内继承 `type Iter: Iterator;` 声明的约束。
    fn bounds_method(
        &mut self,
        self_ty: &Ty,
        bounds: &[String],
        name: &str,
        span: Span,
    ) -> IResult<Option<Ty>> {
        let mut unmet: Option<String> = None;
        for b in bounds {
            let mut candidates = vec![b.clone()];
            let mut closure: Vec<String> = self.trait_closure(b).into_iter().collect();
            closure.sort();
            candidates.extend(closure);
            for tn in candidates {
                let Some(tinfo) = self.traits.get(&tn).cloned() else {
                    continue;
                };
                let Some(mi) = tinfo.methods.get(name) else {
                    continue;
                };
                if !mi.self_bounds.iter().all(|b| self.satisfies(self_ty, b)) {
                    // 方法存在但方法级 `where Self: ...` 不满足（如 `Iterator::cycle` 要求 `Self: Clone`）。
                    // 继续看其他约束里是否还有同名且满足的方法，全部失败后再报错。
                    if unmet.is_none() {
                        unmet = Some(format!(
                            "method `{}` requires `Self: {}` (trait `{}`)",
                            name,
                            mi.self_bounds.join(" + "),
                            tn
                        ));
                    }
                    continue;
                }
                let mut vars: HashMap<String, Ty> = HashMap::new();
                for g in &tinfo.generics {
                    vars.insert(g.clone(), self.fresh_ty());
                }
                vars.insert("Self".into(), self_ty.clone());
                for (an, _, abounds) in &tinfo.assoc_types {
                    // 关联类型一律编码为投影 `__proj__Assoc(Self)`：具体化后归约为真实类型；
                    // 声明了约束的（如 `type Iter: Iterator;`）再包一层 `Constrained` 以继承方法派发。
                    let proj = Ty::App(format!("__proj__{}", an), vec![self_ty.clone()]);
                    let ty = if abounds.is_empty() {
                        proj
                    } else {
                        Ty::Constrained(Box::new(proj), abounds.clone())
                    };
                    vars.insert(format!("Self::{}", an), ty);
                }
                let params: Vec<Ty> = mi
                    .params
                    .iter()
                    .map(|h| self.normalize_ty(&resolve_hty(h, &vars)))
                    .collect();
                let ret = self.normalize_ty(
                    &mi.ret
                        .as_ref()
                        .map(|h| resolve_hty(h, &vars))
                        .unwrap_or_else(Ty::unit),
                );
                if params.is_empty() {
                    return Ok(Some(Ty::Fun(Vec::new(), Box::new(ret))));
                }
                return Ok(Some(Ty::Fun(params[1..].to_vec(), Box::new(ret))));
            }
        }
        if let Some(msg) = unmet {
            return Err(InferError::Custom(msg, span));
        }
        Ok(None)
    }

    /// impl 方法作为可调用值（去掉接收者参数）。
    /// 同时把方法签名里的接收者类型（如 `&Vec<T>`）与实参类型（如 `&Vec<i32>`）合一，
    /// 从而把 impl 的泛型参数绑定到实际接收者上；返回的参数/返回类型已应用该替换。
    fn impl_method_callable(
        &mut self,
        fn_name: &str,
        receiver: &Ty,
        span: Span,
    ) -> IResult<Option<Ty>> {
        // 带方法级 `where Self: ...` 的方法（如 `Iterator::cycle`）：接收者类型必须满足约束。
        if let Some(bounds) = self.fn_self_bounds.get(fn_name).cloned() {
            let base = strip_refs(receiver);
            if !bounds.iter().all(|b| self.satisfies(&base, b)) {
                let method = fn_name.rsplit("::").next().unwrap_or(fn_name);
                return Err(InferError::Custom(
                    format!("method `{}` requires `Self: {}`", method, bounds.join(" + ")),
                    span,
                ));
            }
        }
        let Some(scheme) = self.globals.get(fn_name).cloned() else {
            return Ok(None);
        };
        let ty = scheme.instantiate(&mut || {
            let v = self.fresh;
            self.fresh += 1;
            v
        });
        match ty {
            Ty::Fun(params, ret) if !params.is_empty() => {
                let target_name = match strip_refs(receiver) {
                    Ty::App(n, _) | Ty::Con(n) => n,
                    _ => return Ok(None),
                };
                if !receiver_matches(&params[0], &target_name) {
                    return Ok(None);
                }
                let recv_bare = strip_refs(&params[0]);
                let base_bare = strip_refs(receiver);
                let su = unify(&recv_bare, &base_bare)
                    .map_err(|e| InferError::Unify(e, span))?;
                let rest: Vec<Ty> = params[1..].iter().map(|p| p.apply(&su)).collect();
                let ret = ret.apply(&su);
                Ok(Some(Ty::Fun(rest, Box::new(ret))))
            }
            _ => Ok(None),
        }
    }

    /// 查找由 trait 默认实现提供的实例方法。
    fn trait_default_method(&mut self, target: &str, receiver: &Ty, name: &str) -> IResult<Option<Ty>> {
        let impls = self.impls.clone();
        for im in &impls {
            if im.target != target {
                continue;
            }
            let Some(tr) = &im.trait_name else { continue };
            let Some(tinfo) = self.traits.get(tr).cloned() else { continue };
            let Some(mi) = tinfo.methods.get(name) else { continue };
            if !mi.has_default {
                continue;
            }
            if !mi.self_bounds.iter().all(|b| self.satisfies(&strip_refs(receiver), b)) {
                continue;
            }
            let mut vars: HashMap<String, Ty> = HashMap::new();
            for g in &tinfo.generics {
                vars.insert(g.clone(), self.fresh_ty());
            }
            vars.insert("Self".into(), impl_self_ty(im, 7000));
            let assoc_map: HashMap<String, Ty> = im
                .generics
                .iter()
                .enumerate()
                .map(|(i, g)| (g.clone(), Ty::Var(7000 + i as TyVar)))
                .collect();
            for (an, default, _bounds) in &tinfo.assoc_types {
                let own = im
                    .assoc_types
                    .iter()
                    .find(|(n, _)| n == an)
                    .map(|(_, h)| h.clone());
                let resolved = if let Some(h) = own {
                    resolve_hty(&h, &assoc_map)
                } else if let Some(h) = default {
                    resolve_hty(h, &vars)
                } else {
                    continue;
                };
                vars.insert(format!("Self::{}", an), resolved);
            }
            let params: Vec<Ty> = mi.params.iter().map(|h| resolve_hty(h, &vars)).collect();
            let ret = mi.ret.as_ref().map(|h| resolve_hty(h, &vars)).unwrap_or_else(Ty::unit);
            // 把 impl 的泛型变量（7000 段）与真实接收者类型合一，使默认方法也能在泛型目标上
            // （如 `Map<Range, i32>.map(...)`）得到正确的 `Self` 替换。
            let su = unify(&impl_self_ty(im, 7000), &strip_refs(receiver))
                .unwrap_or_else(|_| Subst::new());
            let rest: Vec<Ty> = if params.is_empty() {
                Vec::new()
            } else {
                params[1..].iter().map(|p| p.apply(&su)).collect()
            };
            return Ok(Some(Ty::Fun(rest, Box::new(ret.apply(&su)))));
        }
        Ok(None)
    }

    fn builtin_app_method(&mut self, type_name: &str, args: &[Ty], name: &str) -> Option<Ty> {
        if type_name == "List" {
            let _ = args;
            if name == "len" {
                return Some(Ty::Fun(Vec::new(), Box::new(Ty::int())));
            }
        }
        None
    }

    fn builtin_con_method(&mut self, type_name: &str, name: &str) -> Option<Ty> {
        match (type_name, name) {
            // String 的 len/as_str_ptr 等已迁到 std::string 的 `impl String`
            ("f64", "sqrt") | ("f32", "sqrt") => {
                Some(Ty::Fun(Vec::new(), Box::new(Ty::float())))
            }
            _ => None,
        }
    }
}

/// 去掉 `&` 外壳。
fn strip_refs(ty: &Ty) -> Ty {
    match ty {
        Ty::Ref(inner) => strip_refs(inner),
        other => other.clone(),
    }
}

/// 去掉约束外壳 `T?`。
fn strip_constrained_ty(ty: &Ty) -> Ty {
    match ty {
        Ty::Constrained(inner, _) => strip_constrained_ty(inner),
        other => other.clone(),
    }
}

/// 是否为按值 unsized 的 `dyn Trait`（用于 `Sized` 约束判定）。
fn ty_is_unsized_dyn(ty: &Ty) -> bool {
    match ty {
        Ty::Dyn { .. } => true,
        Ty::Constrained(inner, _) => ty_is_unsized_dyn(inner),
        _ => false,
    }
}

/// 面向报错的简短类型名。
fn ty_display(ty: &Ty) -> String {
    match ty {
        Ty::Con(n) => n.clone(),
        Ty::App(n, args) => {
            if args.is_empty() {
                n.clone()
            } else {
                let inner: Vec<String> = args.iter().map(ty_display).collect();
                format!("{}<{}>", n, inner.join(", "))
            }
        }
        Ty::Ref(inner) => format!("&{}", ty_display(inner)),
        Ty::Dyn { trait_name, bindings } => {
            if bindings.is_empty() {
                format!(
                    "dyn {}",
                    trait_name.rsplit("::").next().unwrap_or(trait_name)
                )
            } else {
                let bs: Vec<String> = bindings
                    .iter()
                    .map(|(n, t)| format!("{} = {}", n, ty_display(t)))
                    .collect();
                format!(
                    "dyn {}<{}>",
                    trait_name.rsplit("::").next().unwrap_or(trait_name),
                    bs.join(", ")
                )
            }
        }
        other => format!("{:?}", other),
    }
}

/// HIR 类型中是否出现 `Self`（用于对象安全校验）。
fn htype_mentions_self(h: &HType) -> bool {
    match h {
        HType::Named { path, args } => {
            (path.len() == 1 && path[0] == "Self") || args.iter().any(htype_mentions_self)
        }
        HType::Ref(i) | HType::Ptr { inner: i, .. } | HType::Slice(i) | HType::Array(i) => {
            htype_mentions_self(i)
        }
        HType::Tuple(es) => es.iter().any(htype_mentions_self),
        HType::Fn { params, ret } => {
            params.iter().any(htype_mentions_self) || htype_mentions_self(ret)
        }
        HType::Dyn { bindings, .. } => bindings.iter().any(|(_, h)| htype_mentions_self(h)),
        _ => false,
    }
}

/// 接收者参数类型是否指向目标类型（忽略引用层）。
fn receiver_matches(param: &Ty, target: &str) -> bool {
    match strip_refs(param) {
        Ty::App(n, _) | Ty::Con(n) => n == target,
        _ => false,
    }
}

fn subst_vars(ty: &Ty, args: &[Ty]) -> Ty {
    if args.is_empty() {
        return ty.clone();
    }
    let mut sub = Subst::new();
    for (i, a) in args.iter().enumerate() {
        sub.insert(i as TyVar, a.clone());
    }
    ty.apply(&sub)
}

fn is_numeric_name(name: &str) -> bool {
    matches!(
        name,
        "i8" | "i16" | "i32" | "i64" | "u8" | "u16" | "u32" | "u64" | "f32" | "f64"
    )
}

/// 内建 trait 之间的蕴含关系（如 `Ord: PartialOrd + Eq`、`Num: Ord + Copy`）。
fn builtin_supertraits(tr: &str) -> &'static [&'static str] {
    match tr {
        "Ord" => &["PartialOrd", "Eq"],
        "PartialOrd" => &["PartialEq"],
        "Eq" => &["PartialEq"],
        "Copy" => &["Clone"],
        "Num" => &["Ord", "Copy", "PartialEq"],
        _ => &[],
    }
}

/// 构建函数签名：泛型参数使用量化变量 0..n，`_` / 缺省返回分配 fresh 变量。
fn function_scheme(f: &HirFunction, fresh: TyVar) -> (Scheme, TyVar) {
    let mut next = fresh;
    let mut sig_vars: Vec<TyVar> = (0..f.generics.len() as TyVar).collect();

    let params: Vec<Ty> = f
        .param_types
        .iter()
        .map(|t| match t {
            HType::Infer => {
                let v = next;
                next += 1;
                sig_vars.push(v);
                Ty::Var(v)
            }
            other => hir_ty_to_ty(other, &f.generics),
        })
        .collect();

    let ret = match &f.ret {
        Some(HType::Infer) | None => {
            let v = next;
            next += 1;
            sig_vars.push(v);
            Ty::Var(v)
        }
        Some(other) => hir_ty_to_ty(other, &f.generics),
    };

    sig_vars.sort_unstable();
    sig_vars.dedup();
    (Scheme { vars: sig_vars, ty: Ty::Fun(params, Box::new(ret)) }, next)
}

/// 把 HIR 类型转成推导类型；泛型参数名映射到量化变量索引。
fn hir_ty_to_ty(t: &HType, generics: &[String]) -> Ty {
    let vars: HashMap<String, Ty> = generics
        .iter()
        .enumerate()
        .map(|(i, g)| (g.clone(), Ty::Var(i as TyVar)))
        .collect();
    resolve_hty(t, &vars)
}

/// 按给定的泛型名 → 类型映射解析 HIR 类型。
fn resolve_hty(t: &HType, vars: &HashMap<String, Ty>) -> Ty {
    match t {
        HType::Var(name) => vars.get(name).cloned().unwrap_or_else(|| Ty::Var(0)),
        HType::Named { path, args } => {
            let name = path.join("::");
            // 关联类型投影（`Self::Item`）与 `Self` 均按映射解析
            if args.is_empty() {
                if let Some(t) = vars.get(&name) {
                    return t.clone();
                }
                // 泛型参数上的关联类型投影（如 `T::Item`）：编码为
                // `App("__proj__Item", [T 的类型])`，待 T 具体化后由 normalize_ty 归约。
                if path.len() >= 2 {
                    if let Some(root_ty) = vars.get(&path[0]) {
                        let assoc = path[1..].join("::");
                        return Ty::App(format!("__proj__{}", assoc), vec![root_ty.clone()]);
                    }
                }
            }
            let args: Vec<Ty> = args.iter().map(|a| resolve_hty(a, vars)).collect();
            if args.is_empty() {
                match name.as_str() {
                    // `()` 与 `Unit` 统一为 Tuple([])，避免 `Ok(())` 与 `Result<Unit, E>` 不一致
                    "Unit" => Ty::unit(),
                    "i8" | "i16" | "i32" | "i64" | "u8" | "u16" | "u32" | "u64" | "f32"
                    | "f64" | "bool" | "char" | "String" => Ty::Con(name),
                    _ => Ty::App(name, Vec::new()),
                }
            } else {
                Ty::App(name, args)
            }
        }
        HType::Ref(inner) => Ty::Ref(Box::new(resolve_hty(inner, vars))),
        HType::Dyn { trait_name, bindings } => Ty::Dyn {
            trait_name: trait_name.clone(),
            bindings: bindings
                .iter()
                .map(|(n, h)| (n.clone(), resolve_hty(h, vars)))
                .collect(),
        },
        HType::Ptr { mutable, inner } => {
            Ty::Ptr(Box::new(resolve_hty(inner, vars)), *mutable)
        }
        HType::Tuple(elems) => Ty::Tuple(elems.iter().map(|e| resolve_hty(e, vars)).collect()),
        HType::Slice(inner) => Ty::App("List".into(), vec![resolve_hty(inner, vars)]),
        HType::Array(inner) => Ty::App("List".into(), vec![resolve_hty(inner, vars)]),
        HType::Fn { params, ret } => Ty::Fun(
            params.iter().map(|p| resolve_hty(p, vars)).collect(),
            Box::new(resolve_hty(ret, vars)),
        ),
        HType::Never => Ty::Never,
        HType::Infer => Ty::Var(0),
    }
}

/// 解析为 `Ty::Con` 的内建类型名（与 `resolve_hty` 的名单一致）。
fn is_builtin_con_name(name: &str) -> bool {
    matches!(
        name,
        "i8" | "i16" | "i32" | "i64" | "u8" | "u16" | "u32" | "u64" | "f32" | "f64" | "bool"
            | "char" | "String"
    )
}

/// 是否为“外部类型”（标准库或内建类型），用于 orphan 规则判断。
fn is_external_type_name(name: &str) -> bool {
    name.starts_with("std::") || is_builtin_con_name(name) || matches!(name, "List" | "Unit")
}

/// 构造 impl 的 `Self` 类型：内建类型为 `Ty::Con`，其余为带 impl 泛型变量的 `Ty::App`。
fn impl_self_ty(im: &ImplInfo, base_var: TyVar) -> Ty {
    if is_builtin_con_name(&im.target) {
        Ty::Con(im.target.clone())
    } else {
        let args = (0..im.generics.len())
            .map(|i| Ty::Var(base_var + i as TyVar))
            .collect();
        Ty::App(im.target.clone(), args)
    }
}

/// 内建类型实现的 trait。
fn is_builtin_impl(type_name: &str, tr: &str) -> bool {
    let numeric = is_numeric_name(type_name);
    let ord_like = matches!(
        tr,
        "Ord" | "PartialOrd" | "Eq" | "PartialEq" | "Clone" | "Copy" | "Debug" | "Display" | "Hash"
            | "Num" | "Default"
    );
    if numeric && ord_like {
        return true;
    }
    match (type_name, tr) {
        ("bool", "Ord" | "PartialOrd" | "Eq" | "PartialEq" | "Clone" | "Copy" | "Debug" | "Hash")
        | ("char", "Ord" | "PartialOrd" | "Eq" | "PartialEq" | "Clone" | "Copy" | "Debug" | "Hash")
        | ("Unit", "Eq" | "PartialEq" | "Clone" | "Copy" | "Debug" | "Default") => true,
        ("String", "Eq" | "PartialEq" | "Clone" | "Debug" | "Display" | "Hash") => true,
        _ => false,
    }
}

/// 表达式是否为数值字面量（含 `-1` 形式），用于二元运算的双向定型换序。
fn is_numeric_literal_expr(e: &HirExpr) -> bool {
    match &e.kind {
        HirExprKind::Lit(Literal::Int(_)) | HirExprKind::Lit(Literal::Float(_)) => true,
        HirExprKind::Unary { op: UnOp::Neg, expr } => matches!(
            expr.kind,
            HirExprKind::Lit(Literal::Int(_)) | HirExprKind::Lit(Literal::Float(_))
        ),
        _ => false,
    }
}

fn literal_ty(lit: &Literal) -> Ty {
    match lit {
        Literal::Int(_) => Ty::int(),
        Literal::Float(_) => Ty::float(),
        Literal::Str(_) => Ty::string(),
        Literal::Char(_) => Ty::Con("char".into()),
        Literal::Bool(_) => Ty::bool(),
    }
}

/// 从期望类型中取出整数类型名（去掉约束外壳；引用/推导变量/其它类型不算）。
fn int_type_name(ty: &Ty) -> Option<&'static str> {
    match ty {
        Ty::Constrained(inner, _) => int_type_name(inner),
        Ty::Con(name) => match name.as_str() {
            "i8" => Some("i8"),
            "i16" => Some("i16"),
            "i32" => Some("i32"),
            "i64" => Some("i64"),
            "u8" => Some("u8"),
            "u16" => Some("u16"),
            "u32" => Some("u32"),
            "u64" => Some("u64"),
            _ => None,
        },
        _ => None,
    }
}

/// 从期望类型中取出浮点类型名。
fn float_type_name(ty: &Ty) -> Option<&'static str> {
    match ty {
        Ty::Constrained(inner, _) => float_type_name(inner),
        Ty::Con(name) => match name.as_str() {
            "f32" => Some("f32"),
            "f64" => Some("f64"),
            _ => None,
        },
        _ => None,
    }
}

/// 从期望类型中取出数值类型名（整数或浮点）。
fn num_type_name(ty: &Ty) -> Option<&'static str> {
    int_type_name(ty).or_else(|| float_type_name(ty))
}

/// 整数字面量值是否落在目标整数类型范围内。
fn int_fits(v: i64, target: &str) -> bool {
    match target {
        "i8" => v >= -128 && v <= 127,
        "i16" => v >= -32768 && v <= 32767,
        "i32" => v >= -2147483648 && v <= 2147483647,
        "i64" => true,
        "u8" => v >= 0 && v <= 255,
        "u16" => v >= 0 && v <= 65535,
        "u32" => v >= 0 && v <= 4294967295,
        "u64" => v >= 0,
        _ => false,
    }
}

impl Inferencer {
    /// 字面量按期望类型定型：整数默认 i32、浮点默认 f64；期望为整数/浮点类型时采用期望类型并做范围检查。
    fn literal_ty_expected(&self, lit: &Literal, expected: Option<&Ty>, span: Span) -> IResult<Ty> {
        match lit {
            Literal::Int(v) => {
                let target = expected.and_then(int_type_name).unwrap_or("i32");
                if !int_fits(*v, target) {
                    return Err(InferError::Custom(
                        format!("整数字面量 {} 超出 {} 的范围", v, target),
                        span,
                    ));
                }
                Ok(Ty::Con(target.to_string()))
            }
            Literal::Float(_) => {
                let target = expected.and_then(float_type_name).unwrap_or("f64");
                Ok(Ty::Con(target.to_string()))
            }
            _ => Ok(literal_ty(lit)),
        }
    }
}
