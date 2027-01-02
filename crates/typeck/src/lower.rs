//! AST → HIR 降级：模块展开、严格名字解析、绑定编号、语句折叠、语法糖去除。
//!
//! 名字解析接入 [`ModuleTable`]：
//! - 局部作用域 → 内建 → 当前模块项 / `use` 导入 / 根模块 → 外部库路径；
//! - 单段未绑定标识符是错误（严格）；多段路径若前缀是已声明模块/类型则严格检查成员，
//!   若根段未知则视为外部库符号（`Resolved::External`）；
//! - 类型名解析为规范路径（模块内结构体/枚举带模块前缀），外部类型保留原路径；
//! - 项名统一规范化为 `mod::...::name`，方法为 `<Target>::<method>`。

use std::collections::{HashMap, HashSet};

use konlina_syntax::ast::*;
use konlina_syntax::module::{ItemKind, ModuleTable, ResolveOutcome};
use konlina_syntax::token::Span;

use crate::hir::*;

#[derive(Debug, Clone, PartialEq)]
pub struct LowerError {
    pub message: String,
    pub span: Span,
}

impl std::fmt::Display for LowerError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} at {}", self.message, self.span)
    }
}

impl std::error::Error for LowerError {}

pub type LResult<T> = Result<T, LowerError>;

/// 绑定与表达式的编号分配器。
#[derive(Default)]
struct IdGen {
    next_bind: BindId,
    next_expr: ExprId,
}

impl IdGen {
    fn bind(&mut self) -> BindId {
        let id = self.next_bind;
        self.next_bind += 1;
        id
    }

    fn expr(&mut self) -> ExprId {
        let id = self.next_expr;
        self.next_expr += 1;
        id
    }

    fn new_bind(&mut self, name: String, span: Span) -> Bind {
        let id = self.bind();
        Bind::new(id, name, span)
    }
}

/// 语言级内建函数：仅保留需要编译器按实参类型分派的 `print`。
/// 其余标准能力（sqrt/gc/error/输入等）在 `std/` 中实现。
const BUILTIN_FNS: &[&str] = &["print"];

fn is_builtin_type(name: &str) -> bool {
    matches!(
        name,
        "i8" | "i16"
            | "i32"
            | "i64"
            | "u8"
            | "u16"
            | "u32"
            | "u64"
            | "f32"
            | "f64"
            | "bool"
            | "char"
            | "String"
            | "Unit"
            | "Never"
            | "List"
            | "Future"
            | "Self"
    )
}

/// 把 `Option` / `Result` 的裸构造器名或短类型路径规范化为标准库中的完整规范路径。
/// `Option` 与 `Result` 现为 `std::option` / `std::result` 中的普通泛型枚举；
/// 裸名（`Some`、`Ok`、`Option<T>` 等）无需 `use` 即可使用（类似 prelude）。
fn normalize_builtin_variant_path(path: &[String]) -> Option<Vec<String>> {
    fn std_path(root: &[&str], tail: &str) -> Vec<String> {
        let mut v: Vec<String> = root.iter().map(|s| s.to_string()).collect();
        v.extend(tail.split("::").map(|s| s.to_string()));
        v
    }
    const OPTION: [&str; 2] = ["std", "option"];
    const RESULT: [&str; 2] = ["std", "result"];
    match path {
        [one] => match one.as_str() {
            "Some" => Some(std_path(&OPTION, "Option::Some")),
            "None" => Some(std_path(&OPTION, "Option::None")),
            "Ok" => Some(std_path(&RESULT, "Result::Ok")),
            "Err" => Some(std_path(&RESULT, "Result::Err")),
            "Option" => Some(std_path(&OPTION, "Option")),
            "Result" => Some(std_path(&RESULT, "Result")),
            _ => None,
        },
        [r, v] => match (r.as_str(), v.as_str()) {
            ("Option", "Some" | "None") => Some(std_path(&OPTION, &format!("Option::{}", v))),
            ("Result", "Ok" | "Err") => Some(std_path(&RESULT, &format!("Result::{}", v))),
            _ => None,
        },
        _ => None,
    }
}

fn join_path(module: &[String], name: &str) -> String {
    if module.is_empty() {
        name.to_string()
    } else {
        format!("{}::{}", module.join("::"), name)
    }
}

/// Lowering 上下文：作用域栈 + 模块表 + 当前模块。
struct LowerCtx<'a> {
    ids: IdGen,
    /// 局部作用域栈，栈顶为当前作用域。
    scopes: Vec<Vec<Bind>>,
    table: &'a ModuleTable,
    module: Vec<String>,
    /// impl 方法降级时，`Self` 解析到该目标类型规范名及其泛型参数名。
    self_type: Option<(String, Vec<String>)>,
    /// 当前 impl 的关联类型绑定：`Self::Item` 在方法签名/默认方法体中直接替换为绑定类型。
    self_assoc_types: HashMap<String, HType>,
    /// 规范 trait 名 -> AST 定义（用于为未覆盖的默认方法合成 impl 函数）。
    trait_defs: HashMap<String, TraitDef>,
    /// 当前函数（含闭包体）的泛型参数名，供表达式中的类型实参/类型转换解析 `T`。
    current_generics: HashSet<String>,
}

impl<'a> LowerCtx<'a> {
    fn new(table: &'a ModuleTable) -> Self {
        Self {
            ids: IdGen::default(),
            scopes: vec![Vec::new()],
            table,
            module: Vec::new(),
            self_type: None,
            self_assoc_types: HashMap::new(),
            trait_defs: HashMap::new(),
            current_generics: HashSet::new(),
        }
    }

    fn push_scope(&mut self) {
        self.scopes.push(Vec::new());
    }

    fn pop_scope(&mut self) {
        self.scopes.pop();
    }

    fn insert_local(&mut self, bind: Bind) {
        self.scopes.last_mut().expect("scope stack never empty").push(bind);
    }

    fn lookup_local(&self, name: &str) -> Option<BindId> {
        for scope in self.scopes.iter().rev() {
            if let Some(b) = scope.iter().rev().find(|b| b.name == name) {
                return Some(b.id);
            }
        }
        None
    }

    fn expr(&mut self, kind: HirExprKind, span: Span) -> HirExpr {
        let id = self.ids.expr();
        HirExpr { kind, span, id, ty: None }
    }

    fn error_expr(&mut self, span: Span) -> HirExpr {
        self.expr(HirExprKind::Error, span)
    }

    fn err<T>(&self, msg: impl Into<String>, span: Span) -> LResult<T> {
        Err(LowerError { message: msg.into(), span })
    }

    fn private_err<T>(&self, canonical: &[String], span: Span) -> LResult<T> {
        self.err(format!("`{}` 是私有项，当前模块无权访问", canonical.join("::")), span)
    }

    // ------------------------------------------------------------------
    // 名字解析
    // ------------------------------------------------------------------

    /// 值位置的路径解析：返回 Global / External；局部变量由调用方先查找。
    fn resolve_value_path(&self, path: &[String], span: Span) -> LResult<Resolved> {
        let is_single = path.len() == 1;
        match self.table.resolve_path(&self.module, path) {
            ResolveOutcome::Found(e) => Ok(Resolved::Global(e.canonical)),
            ResolveOutcome::Middle(e, rest) => {
                let mut c = e.canonical;
                c.extend(rest);
                Ok(Resolved::Global(c))
            }
            ResolveOutcome::Private(e) => self.private_err(&e.canonical, span),
            ResolveOutcome::External(p) => {
                if let Some(bv) = normalize_builtin_variant_path(&p) {
                    Ok(Resolved::Global(bv))
                } else {
                    Ok(Resolved::External(p))
                }
            }
            ResolveOutcome::NotFound { prefix_resolved: true } => {
                self.err(format!("路径 `{}` 的成员不存在", path.join("::")), span)
            }
            ResolveOutcome::NotFound { prefix_resolved: false } => {
                if is_single {
                    if let Some(bv) = normalize_builtin_variant_path(path) {
                        return Ok(Resolved::Global(bv));
                    }
                    if BUILTIN_FNS.contains(&path[0].as_str()) {
                        return Ok(Resolved::Global(path.to_vec()));
                    }
                    self.err(format!("未绑定标识符 `{}`", path[0]), span)
                } else {
                    Ok(Resolved::External(path.to_vec()))
                }
            }
        }
    }

    /// 类型位置的路径规范化：程序内类型转为规范路径，外部类型保留原路径。
    fn resolve_type_path(&self, path: &[String], span: Span) -> LResult<Vec<String>> {
        if path.len() == 1 {
            if path[0] == "Self" {
                if let Some((st, _)) = &self.self_type {
                    return Ok(st.split("::").map(|s| s.to_string()).collect());
                }
                return Ok(vec!["Self".to_string()]);
            }
            if is_builtin_type(&path[0]) {
                return Ok(path.to_vec());
            }
        }
        match self.table.resolve_path(&self.module, path) {
            ResolveOutcome::Found(e) => Ok(e.canonical),
            ResolveOutcome::Middle(e, rest) => {
                let mut c = e.canonical;
                c.extend(rest);
                Ok(c)
            }
            ResolveOutcome::Private(e) => self.private_err(&e.canonical, span),
            ResolveOutcome::External(p) => Ok(p),
            ResolveOutcome::NotFound { prefix_resolved: true } => {
                self.err(format!("类型路径 `{}` 的成员不存在", path.join("::")), span)
            }
            ResolveOutcome::NotFound { prefix_resolved: false } => {
                Ok(normalize_builtin_variant_path(path).unwrap_or_else(|| path.to_vec()))
            }
        }
    }

    /// trait 路径解析：程序内 trait 用规范名，外部/内建 trait 取末段名。
    fn resolve_trait_path(&self, path: &[String], span: Span) -> LResult<String> {
        match self.table.resolve_path(&self.module, path) {
            ResolveOutcome::Found(e) => Ok(e.canonical.join("::")),
            ResolveOutcome::Middle(e, rest) => {
                let mut c = e.canonical;
                c.extend(rest);
                Ok(c.join("::"))
            }
            ResolveOutcome::Private(e) => self.private_err(&e.canonical, span),
            ResolveOutcome::External(_) | ResolveOutcome::NotFound { .. } => {
                Ok(path.last().cloned().unwrap_or_default())
            }
        }
    }

    /// trait 名解析：程序内 trait 用规范名，外部/内建 trait 取末段名。
    fn resolve_trait_name(&self, ty: &Type) -> LResult<String> {
        match ty {
            Type::Named { path, .. } => self.resolve_trait_path(path, ty.span()),
            other => self.err("约束位置需要 trait 路径", other.span()),
        }
    }

    /// 模式中的路径（枚举变体 / 结构体）：返回规范段。
    fn resolve_pattern_path(&self, path: &[String], span: Span) -> LResult<Vec<String>> {
        if path.len() == 1 {
            if let Some(bv) = normalize_builtin_variant_path(path) {
                return Ok(bv);
            }
        }
        match self.table.resolve_path(&self.module, path) {
            ResolveOutcome::Found(e) => Ok(e.canonical),
            ResolveOutcome::Middle(e, rest) => {
                let mut c = e.canonical;
                c.extend(rest);
                Ok(c)
            }
            ResolveOutcome::Private(e) => self.private_err(&e.canonical, span),
            ResolveOutcome::External(p) => Ok(normalize_builtin_variant_path(&p).unwrap_or(p)),
            ResolveOutcome::NotFound { prefix_resolved: true } => {
                self.err(format!("模式路径 `{}` 的成员不存在", path.join("::")), span)
            }
            ResolveOutcome::NotFound { prefix_resolved: false } => {
                if let Some(bv) = normalize_builtin_variant_path(path) {
                    Ok(bv)
                } else {
                    Ok(path.to_vec())
                }
            }
        }
    }

    // ------------------------------------------------------------------
    // 顶层项
    // ------------------------------------------------------------------

    fn lower_items(
        &mut self,
        items: &[Item],
        module: &[String],
        out: &mut Vec<HirItem>,
    ) -> LResult<()> {
        self.module = module.to_vec();
        for item in items {
            self.module = module.to_vec();
            self.self_type = None;
            match item {
                Item::Function(f) => {
                    let name = join_path(module, &f.name);
                    let hf = self.lower_function(f, name)?;
                    out.push(HirItem::Function(hf));
                }
                Item::Struct(s) => {
                    let name = join_path(module, &s.name);
                    let generics: Vec<String> =
                        s.generics.iter().map(|g| g.name.clone()).collect();
                    let set: HashSet<&str> = generics.iter().map(|x| x.as_str()).collect();
                    let fields = s
                        .fields
                        .iter()
                        .map(|f| Ok((f.name.clone(), self.lower_type(&f.ty, &set)?)))
                        .collect::<LResult<Vec<_>>>()?;
                    out.push(HirItem::Struct(HirStruct { name, generics, fields, span: s.span }));
                }
                Item::Enum(e) => {
                    let name = join_path(module, &e.name);
                    let generics: Vec<String> =
                        e.generics.iter().map(|g| g.name.clone()).collect();
                    let set: HashSet<&str> = generics.iter().map(|x| x.as_str()).collect();
                    let mut variants = Vec::new();
                    for v in &e.variants {
                        match v {
                            Variant::Unit { name: vn, span } => variants.push(HirVariant {
                                name: vn.clone(),
                                fields: Vec::new(),
                                named_fields: Vec::new(),
                                span: *span,
                            }),
                            Variant::Tuple { name: vn, fields, span } => {
                                let fs = fields
                                    .iter()
                                    .map(|t| self.lower_type(t, &set))
                                    .collect::<LResult<Vec<_>>>()?;
                                variants.push(HirVariant {
                                    name: vn.clone(),
                                    fields: fs,
                                    named_fields: Vec::new(),
                                    span: *span,
                                });
                            }
                            Variant::Struct { name: vn, fields, span } => {
                                let fs = fields
                                    .iter()
                                    .map(|f| Ok((f.name.clone(), self.lower_type(&f.ty, &set)?)))
                                    .collect::<LResult<Vec<_>>>()?;
                                variants.push(HirVariant {
                                    name: vn.clone(),
                                    fields: Vec::new(),
                                    named_fields: fs,
                                    span: *span,
                                });
                            }
                        }
                    }
                    out.push(HirItem::Enum(HirEnum { name, generics, variants, span: e.span }));
                }
                Item::Const(c) => {
                    let name = join_path(module, &c.name);
                    let ty = match &c.ty {
                        Some(t) => Some(self.lower_type(t, &HashSet::new())?),
                        None => None,
                    };
                    let value = self.lower_expr(&c.value)?;
                    out.push(HirItem::Const(HirConst { name, ty, value, span: c.span }));
                }
                Item::TypeAlias(_) => {}
                Item::Use(u) => {
                    let mut desc = u.path.clone();
                    desc.push(
                        u.items.iter().map(|i| i.name.clone()).collect::<Vec<_>>().join(","),
                    );
                    out.push(HirItem::Use(desc));
                }
                Item::Mod(m) => {
                    let mut child = module.to_vec();
                    child.push(m.name.clone());
                    self.lower_items(&m.items, &child, out)?;
                    self.module = module.to_vec();
                }
                Item::Trait(t) => {
                    self.self_type = None;
                    let ht = self.lower_trait(t, module)?;
                    out.push(HirItem::Trait(ht));
                }
                Item::Extern(block) => {
                    if block.abi != "C" {
                        return self.err(
                            format!("暂只支持 `extern \"C\"`，遇到 `extern \"{}\"`", block.abi),
                            block.span,
                        );
                    }
                    let empty = HashSet::new();
                    for ef in &block.functions {
                        let name = join_path(module, &ef.name);
                        let params = ef
                            .params
                            .iter()
                            .map(|p| self.lower_type(&p.ty, &empty))
                            .collect::<LResult<Vec<_>>>()?;
                        let ret = match &ef.ret {
                            Some(t) => Some(self.lower_type(t, &empty)?),
                            None => None,
                        };
                        out.push(HirItem::Extern(HirExternFn {
                            name,
                            symbol: ef.name.clone(),
                            params,
                            ret,
                            span: ef.span,
                        }));
                    }
                }
                Item::Impl(im) => {
                    let generics: Vec<String> =
                        im.generics.iter().map(|g| g.name.clone()).collect();
                    let generic_bounds: Vec<(String, Vec<String>)> = im
                        .generics
                        .iter()
                        .map(|g| {
                            let bs = g
                                .bounds
                                .iter()
                                .map(|b| self.resolve_trait_name(b))
                                .collect::<LResult<Vec<_>>>()?;
                            Ok((g.name.clone(), bs))
                        })
                        .collect::<LResult<Vec<_>>>()?;
                    let gset: HashSet<&str> = generics.iter().map(|x| x.as_str()).collect();
                    let (target, target_args) = match &im.target {
                        Type::Named { path, args, .. } => {
                            if path.len() == 1 && gset.contains(path[0].as_str()) {
                                return self.err(
                                    "暂不支持 blanket impl：`impl<...> Trait for T` 的目标不能是类型参数",
                                    im.target.span(),
                                );
                            }
                            let canon =
                                self.resolve_type_path(path, im.target.span())?.join("::");
                            let hargs = args
                                .iter()
                                .map(|a| self.lower_type(a, &gset))
                                .collect::<LResult<Vec<_>>>()?;
                            (canon, hargs)
                        }
                        other => return self.err("impl 目标暂只支持具名类型", other.span()),
                    };
                    let in_std = module.first().map(|s| s == "std").unwrap_or(false);
                    let target_segs: Vec<String> =
                        target.split("::").map(|s| s.to_string()).collect();
                    let trait_name = match &im.trait_path {
                        Some(t) => Some(self.resolve_trait_name(t)?),
                        None => None,
                    };
                    let set: HashSet<&str> = generics.iter().map(|x| x.as_str()).collect();
                    let mut assoc_types = Vec::new();
                    for (n, ty, _span) in &im.assoc_types {
                        let h = self.lower_type(ty, &set)?;
                        assoc_types.push((n.clone(), h.substitute_self(&target_segs)));
                    }
                    self.self_type = Some((target.clone(), generics.clone()));
                    self.self_assoc_types = assoc_types
                        .iter()
                        .map(|(n, h)| (n.clone(), h.clone()))
                        .collect();
                    let mut methods = Vec::new();
                    for m in &im.methods {
                        let mname = format!("{}::{}", target, m.name);
                        // impl<T> 的方法把 impl 的泛型参数并入函数泛型（先 impl 后方法自身，
                        // 同名合并），这样 `Vec<T>` 的方法也会按接收者/实参单态化。
                        let hf = self.lower_function_with_generics(m, mname.clone(), &im.generics)?;
                        methods.push(mname);
                        out.push(HirItem::Function(hf));
                    }
                    // 未覆盖的 trait 默认方法：为当前 impl 目标合成一份函数体，
                    // 使 `p.default_method()` 在 MIR 层有真实函数可调用。
                    if let Some(tn) = &trait_name {
                        if let Some(td) = self.trait_defs.get(tn).cloned() {
                            let implemented: HashSet<&str> =
                                im.methods.iter().map(|m| m.name.as_str()).collect();
                            for tm in &td.methods {
                                if implemented.contains(tm.name.as_str()) {
                                    continue;
                                }
                                let Some(body) = &tm.body else { continue };
                                let synth = Function {
                                    name: tm.name.clone(),
                                    generics: tm.generics.clone(),
                                    params: tm.params.clone(),
                                    ret: tm.ret.clone(),
                                    body: body.clone(),
                                    is_pub: false,
                                    span: tm.span,
                                };
                                let mname = format!("{}::{}", target, tm.name);
                                // 默认方法签名/方法体里的类型（如 `Map`）属于 trait 所在模块，
                                // 合成时临时切到该模块解析，否则用户 impl 会按自己的模块解析失败。
                                let trait_mod: Vec<String> = tn
                                    .rsplit_once("::")
                                    .map(|(m, _)| {
                                        m.split("::").map(|s| s.to_string()).collect()
                                    })
                                    .unwrap_or_default();
                                let saved_mod = std::mem::replace(&mut self.module, trait_mod);
                                let lowered = self.lower_function_with_generics(
                                    &synth,
                                    mname.clone(),
                                    &im.generics,
                                );
                                let mut hf = lowered?;
                                hf.self_bounds = tm
                                    .self_bounds
                                    .iter()
                                    .map(|b| self.resolve_trait_name(b))
                                    .collect::<LResult<Vec<_>>>()?;
                                self.module = saved_mod;
                                methods.push(mname);
                                out.push(HirItem::Function(hf));
                            }
                        }
                    }
                    self.self_type = None;
                    self.self_assoc_types.clear();
                    out.push(HirItem::Impl(HirImpl {
                        trait_name,
                        target,
                        target_args,
                        generics,
                        generic_bounds,
                        in_std,
                        assoc_types,
                        methods,
                        span: im.span,
                    }));
                }
            }
        }
        self.module = module.to_vec();
        self.self_type = None;
        Ok(())
    }

    fn lower_trait(&mut self, t: &TraitDef, module: &[String]) -> LResult<HirTrait> {
        let name = join_path(module, &t.name);
        let generics: Vec<String> = t.generics.iter().map(|g| g.name.clone()).collect();
        let set: HashSet<&str> = generics.iter().map(|x| x.as_str()).collect();
        let supertraits = t
            .supertraits
            .iter()
            .map(|s| self.resolve_trait_name(s))
            .collect::<LResult<Vec<_>>>()?;
        let assoc_types = t
            .assoc_types
            .iter()
            .map(|a| {
                let def = match &a.default {
                    Some(d) => Some(self.lower_type(d, &set)?),
                    None => None,
                };
                let bounds = a
                    .bounds
                    .iter()
                    .map(|b| self.resolve_trait_name(b))
                    .collect::<LResult<Vec<_>>>()?;
                Ok((a.name.clone(), def, bounds))
            })
            .collect::<LResult<Vec<_>>>()?;
        let mut methods = Vec::new();
        for m in &t.methods {
            let mg: Vec<String> = m.generics.iter().map(|g| g.name.clone()).collect();
            let mut mset: HashSet<&str> = set.clone();
            for g in &mg {
                mset.insert(g.as_str());
            }
            let param_types = m
                .params
                .iter()
                .map(|p| self.lower_type(&p.ty, &mset))
                .collect::<LResult<Vec<_>>>()?;
            let ret = match &m.ret {
                Some(r) => Some(self.lower_type(r, &mset)?),
                None => None,
            };
            methods.push(HirTraitMethod {
                name: m.name.clone(),
                generics: mg,
                param_types,
                ret,
                self_bounds: m
                    .self_bounds
                    .iter()
                    .map(|b| self.resolve_trait_name(b))
                    .collect::<LResult<Vec<_>>>()?,
                has_default: m.body.is_some(),
                span: m.span,
            });
        }
        Ok(HirTrait { name, generics, supertraits, assoc_types, methods, span: t.span })
    }

    fn lower_function(&mut self, f: &Function, canonical_name: String) -> LResult<HirFunction> {
        self.lower_function_with_generics(f, canonical_name, &[])
    }

    fn lower_function_with_generics(
        &mut self,
        f: &Function,
        canonical_name: String,
        extra_generics: &[GenericParam],
    ) -> LResult<HirFunction> {
        self.push_scope();

        let mut generics: Vec<String> = Vec::new();
        let mut bounds: Vec<Vec<String>> = Vec::new();
        for g in extra_generics.iter().chain(f.generics.iter()) {
            let bs = g
                .bounds
                .iter()
                .map(|b| self.resolve_trait_name(b))
                .collect::<LResult<Vec<_>>>()?;
            if let Some(pos) = generics.iter().position(|x| x == &g.name) {
                bounds[pos].extend(bs);
            } else {
                generics.push(g.name.clone());
                bounds.push(bs);
            }
        }
        let generic_set: HashSet<&str> = generics.iter().map(|s| s.as_str()).collect();

        let params: Vec<Bind> = f
            .params
            .iter()
            .map(|p| {
                let b = self.ids.new_bind(p.name.clone(), p.span);
                self.insert_local(b.clone());
                b
            })
            .collect();
        let param_types: Vec<HType> = f
            .params
            .iter()
            .map(|p| self.lower_type(&p.ty, &generic_set))
            .collect::<LResult<Vec<_>>>()?;
        let ret = match &f.ret {
            Some(t) => Some(self.lower_type(t, &generic_set)?),
            None => None,
        };
        let prev_generics = std::mem::replace(
            &mut self.current_generics,
            generics.iter().cloned().collect(),
        );
        let body = self.lower_block(&f.body)?;
        self.current_generics = prev_generics;

        self.pop_scope();
        Ok(HirFunction {
            name: canonical_name,
            generics,
            bounds,
            self_bounds: Vec::new(),
            params,
            param_types,
            ret,
            body,
            span: f.span,
        })
    }

    /// 把 AST 类型转成 HIR 类型；泛型参数名转成 `HType::Var`。
    fn lower_type(&self, t: &Type, generics: &HashSet<&str>) -> LResult<HType> {
        Ok(match t {
            Type::Named { path, args, span } => {
                if path.len() == 1 && generics.contains(path[0].as_str()) && args.is_empty() {
                    HType::Var(path[0].clone())
                } else if path.len() == 1 && path[0] == "Self" && args.is_empty() {
                    // `Self` 在 impl 内展开为目标类型并带上 impl 泛型实参：`impl<T> Wrap<T>` 里
                    // 的 `Self` 是 `Wrap<T>` 而不是丢掉实参的 `Wrap`。
                    if let Some((st, gens)) = &self.self_type {
                        let h_args = gens.iter().map(|g| HType::Var(g.clone())).collect();
                        HType::Named {
                            path: st.split("::").map(|s| s.to_string()).collect(),
                            args: h_args,
                        }
                    } else {
                        HType::Named { path: path.clone(), args: Vec::new() }
                    }
                } else if path.len() == 2 && path[0] == "Self" && args.is_empty() {
                    // `Self::Item` 在 impl 内（含合成的默认方法体/签名）替换为该 impl 的关联类型绑定。
                    if self.self_type.is_some() {
                        if let Some(bound) = self.self_assoc_types.get(&path[1]) {
                            return Ok(bound.clone());
                        }
                    }
                    HType::Named { path: path.clone(), args: Vec::new() }
                } else {
                    let canonical = self.resolve_type_path(path, *span)?;
                    let lowered_args = args
                        .iter()
                        .map(|a| self.lower_type(a, generics))
                        .collect::<LResult<Vec<_>>>()?;
                    HType::Named { path: canonical, args: lowered_args }
                }
            }
            Type::Ref { inner, .. } => HType::Ref(Box::new(self.lower_type(inner, generics)?)),
            Type::DynTrait { path, bindings, span } => {
                let trait_name = self.resolve_trait_path(path, *span)?;
                let lowered = bindings
                    .iter()
                    .map(|(n, t)| Ok((n.clone(), self.lower_type(t, generics)?)))
                    .collect::<LResult<Vec<_>>>()?;
                HType::Dyn { trait_name, bindings: lowered }
            }
            Type::Ptr { mutable, inner, .. } => HType::Ptr {
                mutable: *mutable,
                inner: Box::new(self.lower_type(inner, generics)?),
            },
            Type::Nullable { inner, .. } => {
                // `T?` 归一为标准库 `Option<T>`（不再有独立的可空类型）。
                HType::Named {
                    path: vec!["std".into(), "option".into(), "Option".into()],
                    args: vec![self.lower_type(inner, generics)?],
                }
            }
            Type::Tuple { elems, .. } => HType::Tuple(
                elems
                    .iter()
                    .map(|e| self.lower_type(e, generics))
                    .collect::<LResult<Vec<_>>>()?,
            ),
            Type::Slice { inner, .. } => HType::Slice(Box::new(self.lower_type(inner, generics)?)),
            Type::Array { inner, .. } => HType::Array(Box::new(self.lower_type(inner, generics)?)),
            Type::Fn { params, ret, .. } => HType::Fn {
                params: params
                    .iter()
                    .map(|p| self.lower_type(p, generics))
                    .collect::<LResult<Vec<_>>>()?,
                ret: Box::new(self.lower_type(ret, generics)?),
            },
            Type::Never { .. } => HType::Never,
            Type::Infer { .. } => HType::Infer,
        })
    }

    // ------------------------------------------------------------------
    // 语句块与表达式
    // ------------------------------------------------------------------

    fn lower_block(&mut self, block: &Block) -> LResult<HirExpr> {
        self.push_scope();

        let mut lets: Vec<(Bind, Option<HType>, HirExpr, Span)> = Vec::new();
        let mut tail: Option<HirExpr> = None;
        // tail 是否来自「未加分号的非终止表达式」。这类表达式如果后面还有语句，
        // 应按语句处理（如 `if c { ... }` 后仍接着写别的语句），而不是覆盖块尾。
        let mut tail_open = false;

        for stmt in &block.stmts {
            if tail_open {
                if let Some(prev) = tail.take() {
                    let sp = prev.span;
                    lets.push(self.discard_expr(prev, sp));
                }
                tail_open = false;
            }
            match stmt {
                Stmt::Let { name, ty, value, span } => {
                    let bind = self.ids.new_bind(name.clone(), *span);
                    let value_hir = match value {
                        Some(e) => self.lower_expr(e)?,
                        None => self.error_expr(*span),
                    };
                    let hty = match ty {
                        Some(t) => Some(self.lower_type(t, &HashSet::new())?),
                        None => None,
                    };
                    self.insert_local(bind.clone());
                    lets.push((bind, hty, value_hir, *span));
                }
                Stmt::Item(item) => {
                    let _ = item;
                }
                Stmt::Expr { expr, terminated, span } => {
                    let is_diverging = matches!(
                        expr.kind,
                        ExprKind::Return(_) | ExprKind::Break | ExprKind::Continue
                    );
                    let e = self.lower_expr(expr)?;
                    if *terminated && !is_diverging {
                        lets.push(self.discard_expr(e, *span));
                    } else {
                        tail = Some(e);
                        if is_diverging {
                            break;
                        }
                        tail_open = true;
                    }
                }
            }
        }

        let value = tail.unwrap_or_else(|| self.expr(HirExprKind::Tuple(Vec::new()), block.span));

        // 从后往前包 let，使前面的绑定作用域覆盖后面的表达式。
        let mut result = value;
        for (bind, ty, val, span) in lets.into_iter().rev() {
            let body = result;
            result = self.expr(
                HirExprKind::Let { bind, ty, value: Box::new(val), body: Box::new(body) },
                span,
            );
        }

        self.pop_scope();
        Ok(result)
    }

    fn discard_expr(&mut self, e: HirExpr, span: Span) -> (Bind, Option<HType>, HirExpr, Span) {
        let unit = self.expr(HirExprKind::Tuple(Vec::new()), span);
        let seq = self.expr(HirExprKind::Block(vec![e, unit]), span);
        (self.ids.new_bind("_".to_string(), span), None, seq, span)
    }

    fn lower_expr(&mut self, e: &Expr) -> LResult<HirExpr> {
        let span = e.span;
        let kind = match &e.kind {
            ExprKind::Literal(lit) => HirExprKind::Lit(lit.clone()),
            ExprKind::Ident(name) => {
                if let Some(id) = self.lookup_local(name) {
                    HirExprKind::Var(Resolved::Local(id))
                } else {
                    HirExprKind::Var(self.resolve_value_path(std::slice::from_ref(name), span)?)
                }
            }
            ExprKind::Path(path) => HirExprKind::Var(self.resolve_value_path(path, span)?),
            ExprKind::GenericPath { path, args } => {
                let target = self.resolve_value_path(path, span)?;
                let gset: HashSet<&str> =
                    self.current_generics.iter().map(|s| s.as_str()).collect();
                let type_args = args
                    .iter()
                    .map(|a| self.lower_type(a, &gset))
                    .collect::<LResult<Vec<_>>>()?;
                HirExprKind::GenericFn { target, type_args }
            }
            ExprKind::Unary { op, expr } => HirExprKind::Unary {
                op: op.clone(),
                expr: Box::new(self.lower_expr(expr)?),
            },
            ExprKind::Binary { op, lhs, rhs } => match op {
                // `a..b` / `a..=b` 产出标准库迭代器（std::iter::Range / RangeInclusive）
                BinOp::Range | BinOp::RangeInclusive => {
                    let func = if matches!(op, BinOp::Range) { "range" } else { "range_inclusive" };
                    let callee = self.expr(
                        HirExprKind::Var(Resolved::Global(vec![
                            "std".to_string(),
                            "iter".to_string(),
                            func.to_string(),
                        ])),
                        span,
                    );
                    HirExprKind::Call {
                        callee: Box::new(callee),
                        args: vec![self.lower_expr(lhs)?, self.lower_expr(rhs)?],
                    }
                }
                _ => HirExprKind::Binary {
                    op: op.clone(),
                    lhs: Box::new(self.lower_expr(lhs)?),
                    rhs: Box::new(self.lower_expr(rhs)?),
                },
            },
            ExprKind::Call { callee, args } => HirExprKind::Call {
                callee: Box::new(self.lower_expr(callee)?),
                args: args.iter().map(|a| self.lower_expr(a)).collect::<LResult<Vec<_>>>()?,
            },
            ExprKind::Field { base, name, safe } => HirExprKind::Field {
                base: Box::new(self.lower_expr(base)?),
                name: name.clone(),
                safe: *safe,
            },
            ExprKind::Index { base, index } => HirExprKind::Index {
                base: Box::new(self.lower_expr(base)?),
                index: Box::new(self.lower_expr(index)?),
            },
            ExprKind::Try(inner) => HirExprKind::Try(Box::new(self.lower_expr(inner)?)),
            ExprKind::If { cond, then_branch, else_branch } => HirExprKind::If {
                cond: Box::new(self.lower_expr(cond)?),
                then: Box::new(self.lower_block(then_branch)?),
                els: self.lower_else(else_branch.as_deref())?,
            },
            ExprKind::IfLet { pat, expr, then_branch, else_branch } => {
                let scrutinee = self.lower_expr(expr)?;
                self.push_scope();
                let pat = self.lower_pattern(pat)?;
                let mut binds = Vec::new();
                pat.binds(&mut binds);
                for b in binds {
                    self.insert_local(b);
                }
                let then = self.lower_block(then_branch)?;
                self.pop_scope();
                let els = self.lower_else(else_branch.as_deref())?;
                let arm = HirArm { pat, guard: None, body: then, span };
                let match_expr = self.expr(
                    HirExprKind::Match { scrutinee: Box::new(scrutinee), arms: vec![arm] },
                    span,
                );
                return self.lower_iflet_as_match(match_expr, els, span);
            }
            ExprKind::Match { scrutinee, arms } => {
                let scrutinee = self.lower_expr(scrutinee)?;
                let mut hir_arms = Vec::new();
                for arm in arms {
                    self.push_scope();
                    let pat = self.lower_pattern(&arm.pattern)?;
                    let mut binds = Vec::new();
                    pat.binds(&mut binds);
                    for b in binds {
                        self.insert_local(b);
                    }
                    let guard = arm.guard.as_ref().map(|g| self.lower_expr(g)).transpose()?;
                    let body = match &arm.body {
                        ArmBody::Expr(e) => self.lower_expr(e)?,
                        ArmBody::Block(b) => self.lower_block(b)?,
                    };
                    self.pop_scope();
                    hir_arms.push(HirArm { pat, guard, body, span: arm.span });
                }
                HirExprKind::Match { scrutinee: Box::new(scrutinee), arms: hir_arms }
            }
            ExprKind::Block(b) => {
                return self.lower_block(b);
            }
            ExprKind::Return(value) => HirExprKind::Return(
                value.as_ref().map(|v| self.lower_expr(v)).transpose()?.map(Box::new),
            ),
            ExprKind::Break => HirExprKind::Break,
            ExprKind::Continue => HirExprKind::Continue,
            ExprKind::Loop(body) => HirExprKind::Loop(Box::new(self.lower_block(body)?)),
            ExprKind::While { cond, body } => {
                let cond = self.lower_expr(cond)?;
                let body = self.lower_block(body)?;
                let break_e = self.expr(HirExprKind::Break, body.span);
                let if_e = self.expr(
                    HirExprKind::If {
                        cond: Box::new(cond),
                        then: Box::new(body),
                        els: Some(Box::new(break_e)),
                    },
                    span,
                );
                HirExprKind::Loop(Box::new(if_e))
            }
            ExprKind::WhileLet { pat, expr, body } => {
                let scrutinee = self.lower_expr(expr)?;
                // 先建立模式绑定作用域再降级循环体，否则体内引用绑定变量会报“未绑定标识符”。
                self.push_scope();
                let pat = self.lower_pattern(pat)?;
                let mut binds = Vec::new();
                pat.binds(&mut binds);
                for b in binds {
                    self.insert_local(b);
                }
                let body = self.lower_block(body)?;
                self.pop_scope();
                let break_e = self.expr(HirExprKind::Break, body.span);
                // 降级为：loop { match expr { pat => body, _ => break } }
                // 绑定变量必须在 match 臂体（即循环体）作用域内可见。
                let wild = HirPat { kind: HirPatKind::Wildcard, span };
                let arm = HirArm { pat, guard: None, body, span };
                let fallback = HirArm { pat: wild, guard: None, body: break_e, span };
                let match_e = self.expr(
                    HirExprKind::Match {
                        scrutinee: Box::new(scrutinee),
                        arms: vec![arm, fallback],
                    },
                    span,
                );
                HirExprKind::Loop(Box::new(match_e))
            }
            ExprKind::For { pat, iter, body } => {
                // `for pat in expr { body }` 降级为：
                //   let __iter_{id}_it = expr.to_iter();
                //   loop {
                //       match __iter_{id}_it.next() {
                //           Some(pat) => body,
                //           None => break,
                //       }
                //   }
                // 临时迭代器绑定用新分配的 BindId；名字仅作调试标签，引用一律按 ID。
                let iter_expr = self.lower_expr(iter)?;
                let pat = self.lower_pattern(pat)?;
                let mut binds = Vec::new();
                pat.binds(&mut binds);
                self.push_scope();
                for b in binds {
                    self.insert_local(b);
                }
                let body = self.lower_block(body)?;
                self.pop_scope();

                let it_id = self.ids.bind();
                let it_bind = Bind::new(it_id, format!("__iter_{}_it", it_id), span);

                let to_iter_callee = self.expr(
                    HirExprKind::Field {
                        base: Box::new(iter_expr),
                        name: "to_iter".to_string(),
                        safe: false,
                    },
                    span,
                );
                let to_iter_call = self.expr(
                    HirExprKind::Call { callee: Box::new(to_iter_callee), args: Vec::new() },
                    span,
                );

                let it_var = self.expr(HirExprKind::Var(Resolved::Local(it_id)), span);
                let next_callee = self.expr(
                    HirExprKind::Field {
                        base: Box::new(it_var),
                        name: "next".to_string(),
                        safe: false,
                    },
                    span,
                );
                let next_call = self.expr(
                    HirExprKind::Call { callee: Box::new(next_callee), args: Vec::new() },
                    span,
                );

                let some_pat = HirPat {
                    kind: HirPatKind::Variant {
                        path: vec![
                            "std".to_string(),
                            "option".to_string(),
                            "Option".to_string(),
                            "Some".to_string(),
                        ],
                        args: vec![pat],
                    },
                    span,
                };
                let none_pat = HirPat {
                    kind: HirPatKind::Variant {
                        path: vec![
                            "std".to_string(),
                            "option".to_string(),
                            "Option".to_string(),
                            "None".to_string(),
                        ],
                        args: Vec::new(),
                    },
                    span,
                };
                let break_e = self.expr(HirExprKind::Break, span);
                let some_arm = HirArm { pat: some_pat, guard: None, body, span };
                let none_arm = HirArm { pat: none_pat, guard: None, body: break_e, span };
                let match_e = self.expr(
                    HirExprKind::Match {
                        scrutinee: Box::new(next_call),
                        arms: vec![some_arm, none_arm],
                    },
                    span,
                );
                let loop_e = self.expr(HirExprKind::Loop(Box::new(match_e)), span);
                HirExprKind::Let {
                    bind: it_bind,
                    ty: None,
                    value: Box::new(to_iter_call),
                    body: Box::new(loop_e),
                }
            }
            ExprKind::StructLit { path, fields, spread } => {
                let canonical = self.resolve_type_path(path, span)?;
                let _ = spread;
                let hir_fields = fields
                    .iter()
                    .map(|f| Ok((f.name.clone(), self.lower_expr(&f.value)?)))
                    .collect::<LResult<Vec<_>>>()?;
                HirExprKind::StructLit { path: canonical, fields: hir_fields }
            }
            ExprKind::Tuple(items) => HirExprKind::Tuple(
                items.iter().map(|i| self.lower_expr(i)).collect::<LResult<Vec<_>>>()?,
            ),
            ExprKind::Array(items) => HirExprKind::Array(
                items.iter().map(|i| self.lower_expr(i)).collect::<LResult<Vec<_>>>()?,
            ),
            ExprKind::Closure { params, body } => {
                self.push_scope();
                let binds: Vec<Bind> = params
                    .iter()
                    .map(|p| {
                        let b = self.ids.new_bind(p.name.clone(), p.span);
                        self.insert_local(b.clone());
                        b
                    })
                    .collect();
                let body = self.lower_expr(body)?;
                self.pop_scope();
                HirExprKind::Closure { params: binds, body: Box::new(body) }
            }
            ExprKind::Cast { expr, ty } => {
                let lowered = self.lower_expr(expr)?;
                let gset: HashSet<&str> =
                    self.current_generics.iter().map(|s| s.as_str()).collect();
                HirExprKind::Cast {
                    expr: Box::new(lowered),
                    ty: self.lower_type(ty, &gset)?,
                }
            }
            ExprKind::Await(inner) => HirExprKind::Await(Box::new(self.lower_expr(inner)?)),
        };
        Ok(self.expr(kind, span))
    }

    fn lower_else(&mut self, els: Option<&ElseBranch>) -> LResult<Option<Box<HirExpr>>> {
        match els {
            None => Ok(None),
            Some(ElseBranch::Block(b)) => Ok(Some(Box::new(self.lower_block(b)?))),
            Some(ElseBranch::If(e)) => Ok(Some(Box::new(self.lower_expr(e)?))),
        }
    }

    /// 把 if-let 生成的单臂 match 补上通配臂，使 match 类型完整。
    fn lower_iflet_as_match(
        &mut self,
        match_expr: HirExpr,
        els: Option<Box<HirExpr>>,
        span: Span,
    ) -> LResult<HirExpr> {
        let HirExprKind::Match { scrutinee, mut arms } = match_expr.kind else {
            unreachable!("lower_iflet_as_match expects a match")
        };
        let else_expr = match els {
            Some(e) => e,
            None => Box::new(self.expr(HirExprKind::Tuple(Vec::new()), span)),
        };
        let wildcard = HirPat { kind: HirPatKind::Wildcard, span };
        arms.push(HirArm { pat: wildcard, guard: None, body: *else_expr, span });
        Ok(self.expr(HirExprKind::Match { scrutinee, arms }, span))
    }

    fn lower_pattern(&mut self, p: &Pattern) -> LResult<HirPat> {
        let kind = match &p.kind {
            PatternKind::Wildcard => HirPatKind::Wildcard,
            PatternKind::Binding(name) => {
                // 名字若是程序内已知项或内建单元变体（如 None），按单元变体处理；
                // 否则作为新的局部绑定。
                // 只有解析到真正的变体路径（如 `use Color::Red;` 后的 `Red` → `Color::Red`）
                // 才按单元变体处理；模块/函数/类型等同名单段项不能抢占模式绑定
                // （否则用户声明 `mod m` 会让 `Some(m)` 里的绑定 `m` 失效）。
                let table_known = match self.table.resolve_path(&self.module, std::slice::from_ref(name)) {
                    ResolveOutcome::Found(e) => {
                        e.kind != ItemKind::Module && e.canonical.len() >= 2
                    }
                    ResolveOutcome::Middle(_, _) => true,
                    _ => false,
                };
                if table_known
                    || normalize_builtin_variant_path(std::slice::from_ref(name)).is_some()
                {
                    let path = self.resolve_pattern_path(std::slice::from_ref(name), p.span)?;
                    HirPatKind::Variant { path, args: Vec::new() }
                } else {
                    let bind = self.ids.new_bind(name.clone(), p.span);
                    HirPatKind::Bind(bind)
                }
            }
            PatternKind::Literal(lit) => HirPatKind::Lit(lit.clone()),
            PatternKind::Tuple(ps) => HirPatKind::Tuple(
                ps.iter().map(|x| self.lower_pattern(x)).collect::<LResult<Vec<_>>>()?,
            ),
            PatternKind::Variant { path, args } => {
                let canonical = self.resolve_pattern_path(path, p.span)?;
                let args = args
                    .iter()
                    .map(|x| self.lower_pattern(x))
                    .collect::<LResult<Vec<_>>>()?;
                HirPatKind::Variant { path: canonical, args }
            }
            PatternKind::Struct { path, fields } => {
                let canonical = self.resolve_pattern_path(path, p.span)?;
                let fields = fields
                    .iter()
                    .map(|(n, pat)| Ok((n.clone(), self.lower_pattern(pat)?)))
                    .collect::<LResult<Vec<_>>>()?;
                HirPatKind::Struct { path: canonical, fields }
            }
            PatternKind::Ref(inner) => HirPatKind::Ref(Box::new(self.lower_pattern(inner)?)),
            PatternKind::Or(ps) => HirPatKind::Or(
                ps.iter().map(|x| self.lower_pattern(x)).collect::<LResult<Vec<_>>>()?,
            ),
        };
        Ok(HirPat { kind, span: p.span })
    }
}

/// 把整个程序降级为 HIR（含模块展开）。
pub fn lower_program(program: &Program) -> LResult<HirProgram> {
    let table = ModuleTable::build(program).map_err(|e| LowerError {
        message: format!("模块解析失败：{}", e.message),
        span: e.span,
    })?;
    let mut ctx = LowerCtx::new(&table);
    collect_trait_defs(&program.items, &[], &mut ctx.trait_defs);
    let mut items = Vec::new();
    ctx.lower_items(&program.items, &[], &mut items)?;
    Ok(HirProgram { items })
}

/// 递归收集所有模块（含内联模块）中的 trait AST 定义，键为规范名。
fn collect_trait_defs(items: &[Item], module: &[String], out: &mut HashMap<String, TraitDef>) {
    for item in items {
        match item {
            Item::Trait(t) => {
                out.insert(join_path(module, &t.name), t.clone());
            }
            Item::Mod(m) => {
                let mut child = module.to_vec();
                child.push(m.name.clone());
                collect_trait_defs(&m.items, &child, out);
            }
            _ => {}
        }
    }
}
