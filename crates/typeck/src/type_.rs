//! 类型项、方案（多态类型）与替换。

use std::collections::{BTreeSet, HashMap};
use std::rc::Rc;

/// 类型变量编号，由 infer 阶段的 fresh 分配器产生。
pub type TyVar = u32;

/// Konlina 的类型项。
///
/// HM 推导需要「变量 + 构造子 + 函数」三类核心结构；
/// 语言特有的引用、可空、元组等作为额外的构造子处理。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Ty {
    /// 推导变量。
    Var(TyVar),
    /// 刚性（skolem）类型变量：泛型函数体内检查时代表调用方选择的任意类型，
    /// 只能与自身合一，不能与具体类型统一。
    Rigid(TyVar),
    /// 具名基础类型：`i32`、`f64`、`bool`、`char`、`String`、`Unit`、`Never`。
    Con(String),
    /// 类型构造子应用：`Result<T, E>`、`List<T>`、`Option<T>`。
    App(String, Vec<Ty>),
    /// 函数类型。
    Fun(Vec<Ty>, Box<Ty>),
    /// `&T`。
    Ref(Box<Ty>),
    /// 原始指针 `*T` / `*mut T` / `*const T`（bool = mutable）。
    Ptr(Box<Ty>, bool),
    /// `(A, B)`。
    Tuple(Vec<Ty>),
    /// 底部类型：`return` / `break` / `continue` 等不产生值的表达式。
    /// 与任意类型合一成功（不产生约束），用于终止语句后的不可达代码。
    Never,
    /// 约束类型（来自 `T: Ord` 等），主体 + 约束名列表。
    /// 推导时透明处理；约束是否成立由 trait 求解阶段判定。
    Constrained(Box<Ty>, Vec<String>),
    /// `dyn Trait<Item = T>`：trait 对象类型（`trait_name` 为 trait 规范名，`bindings` 为关联类型绑定）。
    /// 仅通过 `&dyn Trait` 使用；机器层表示为一个 16 字节 `(data, vtable)` GC cell 指针。
    Dyn { trait_name: String, bindings: Vec<(String, Ty)> },
    /// 内部错误类型，避免错误反复传播。
    Error,
}

impl Ty {
    /// 该类型是否为底部类型。
    pub fn is_never(&self) -> bool {
        matches!(self, Ty::Never)
    }

    pub fn is_error(&self) -> bool {
        matches!(self, Ty::Error)
    }
}

impl Ty {
    pub fn unit() -> Self {
        Ty::Tuple(Vec::new())
    }

    pub fn int() -> Self {
        Ty::Con("i32".into())
    }

    pub fn float() -> Self {
        Ty::Con("f64".into())
    }

    pub fn bool() -> Self {
        Ty::Con("bool".into())
    }

    pub fn string() -> Self {
        Ty::Con("String".into())
    }

    /// 收集该类型中的自由类型变量。
    pub fn ftv(&self) -> BTreeSet<TyVar> {
        let mut out = BTreeSet::new();
        self.ftv_into(&mut out);
        out
    }

    fn ftv_into(&self, out: &mut BTreeSet<TyVar>) {
        match self {
            Ty::Var(v) => {
                out.insert(*v);
            }
            Ty::Rigid(_) | Ty::Con(_) | Ty::Error | Ty::Never => {}
            Ty::Dyn { bindings, .. } => {
                for (_, t) in bindings {
                    t.ftv_into(out);
                }
            }
            Ty::App(_, args) | Ty::Tuple(args) => {
                for a in args {
                    a.ftv_into(out);
                }
            }
            Ty::Fun(params, ret) => {
                for p in params {
                    p.ftv_into(out);
                }
                ret.ftv_into(out);
            }
            Ty::Ref(inner) | Ty::Ptr(inner, _) | Ty::Constrained(inner, _) => {
                inner.ftv_into(out)
            }
        }
    }

    /// 应用替换（递归）。
    pub fn apply(&self, sub: &Subst) -> Self {
        match self {
            Ty::Var(v) => sub.get(v).cloned().unwrap_or_else(|| Ty::Var(*v)),
            Ty::Rigid(_) | Ty::Con(_) | Ty::Error | Ty::Never => self.clone(),
            Ty::Dyn { trait_name, bindings } => Ty::Dyn {
                trait_name: trait_name.clone(),
                bindings: bindings.iter().map(|(n, t)| (n.clone(), t.apply(sub))).collect(),
            },
            Ty::App(name, args) => Ty::App(name.clone(), args.iter().map(|a| a.apply(sub)).collect()),
            Ty::Tuple(elems) => Ty::Tuple(elems.iter().map(|e| e.apply(sub)).collect()),
            Ty::Fun(params, ret) => Ty::Fun(
                params.iter().map(|p| p.apply(sub)).collect(),
                Box::new(ret.apply(sub)),
            ),
            Ty::Ref(inner) => Ty::Ref(Box::new(inner.apply(sub))),
            Ty::Ptr(inner, mutable) => Ty::Ptr(Box::new(inner.apply(sub)), *mutable),
            Ty::Constrained(inner, bounds) => {
                Ty::Constrained(Box::new(inner.apply(sub)), bounds.clone())
            }
        }
    }
}

/// 类型方案：`∀ vars. ty`，用于 let 泛化。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Scheme {
    pub vars: Vec<TyVar>,
    pub ty: Ty,
}

impl Scheme {
    /// 单态方案（无量化变量）。
    pub fn mono(ty: Ty) -> Self {
        Self { vars: Vec::new(), ty }
    }

    /// 方案的自由类型变量 = 类型变量减去被量化的变量。
    pub fn ftv(&self) -> BTreeSet<TyVar> {
        let quantified: BTreeSet<TyVar> = self.vars.iter().copied().collect();
        self.ty.ftv().difference(&quantified).copied().collect()
    }

    /// 实例化：把量化变量替换成 fresh 变量。
    pub fn instantiate(&self, fresh: &mut impl FnMut() -> TyVar) -> Ty {
        if self.vars.is_empty() {
            return self.ty.clone();
        }
        let mut sub = Subst::new();
        for &v in &self.vars {
            sub.insert(v, Ty::Var(fresh()));
        }
        self.ty.apply(&sub)
    }

    /// 泛化：把 ty 中不在 env 里的自由变量量化。
    pub fn generalize(env: &Env, ty: &Ty) -> Self {
        let ty_ftv = ty.ftv();
        // 单态类型（如 `i32`/`String`）没有可量化的变量，无需扫描整个环境。
        if ty_ftv.is_empty() {
            return Self { vars: Vec::new(), ty: ty.clone() };
        }
        let env_ftv = env_ftv(env);
        let mut vars: Vec<TyVar> = ty_ftv.difference(&env_ftv).copied().collect();
        vars.sort_unstable();
        Self { vars, ty: ty.clone() }
    }
}

/// 替换：类型变量 → 类型。
pub type Subst = HashMap<TyVar, Ty>;

/// 组合替换：先应用 `s1`，再应用 `s2`（result = s2 ∘ s1）。
pub fn compose(s1: &Subst, s2: &Subst) -> Subst {
    if s1.is_empty() {
        return s2.clone();
    }
    if s2.is_empty() {
        return s1.clone();
    }
    let mut out: Subst = s2.iter().map(|(k, v)| (*k, v.apply(s1))).collect();
    for (k, v) in s1 {
        out.entry(*k).or_insert_with(|| v.clone());
    }
    out
}

/// 深度应用替换：对变量链反复展开直到不再是可替换变量。
///
/// `Ty::apply` 只展开一层，适合推导过程中逐步组合替换；
/// 在推导结束后获取最终类型时必须用本函数，否则可能残留 `Var(a) → Var(b) → i32`。
pub fn apply_deep(ty: &Ty, sub: &Subst) -> Ty {
    match ty {
        Ty::Var(v) => match sub.get(v) {
            Some(t) if t != &Ty::Var(*v) => apply_deep(t, sub),
            _ => Ty::Var(*v),
        },
        Ty::Rigid(_) | Ty::Con(_) | Ty::Error | Ty::Never => ty.clone(),
        Ty::Dyn { trait_name, bindings } => Ty::Dyn {
            trait_name: trait_name.clone(),
            bindings: bindings
                .iter()
                .map(|(n, t)| (n.clone(), apply_deep(t, sub)))
                .collect(),
        },
        Ty::App(name, args) => Ty::App(name.clone(), args.iter().map(|a| apply_deep(a, sub)).collect()),
        Ty::Tuple(elems) => Ty::Tuple(elems.iter().map(|e| apply_deep(e, sub)).collect()),
        Ty::Fun(params, ret) => Ty::Fun(
            params.iter().map(|p| apply_deep(p, sub)).collect(),
            Box::new(apply_deep(ret, sub)),
        ),
        Ty::Ref(inner) => Ty::Ref(Box::new(apply_deep(inner, sub))),
        Ty::Ptr(inner, mutable) => Ty::Ptr(Box::new(apply_deep(inner, sub)), *mutable),
        Ty::Constrained(inner, bounds) => {
            Ty::Constrained(Box::new(apply_deep(inner, sub)), bounds.clone())
        }
    }
}

/// 对环境中所有方案应用替换。
/// 替换为空时直接共享原环境（`Env` 是 `Rc`，O(1)），否则派生新环境。
pub fn apply_env(env: &Env, sub: &Subst) -> Env {
    if sub.is_empty() {
        return env.clone();
    }
    Rc::new(
        env.iter()
            .map(|(k, s)| (k.clone(), Scheme { vars: s.vars.clone(), ty: s.ty.apply(sub) }))
            .collect(),
    )
}

/// 就地应用替换（仅改写 `live` 中的绑定）：`sub` 或 `live` 为空时原样返回传入的环境
/// （不克隆整表），否则只对可能含类型变量的方案改写 `ty`。
/// 不含 `TyVar` 的单态绑定（如 `i32`/`String`）对任何替换都不变，无需扫描；
/// 供 `infer_let` 这类每条语句都推进环境的路径使用，避免每条语句 O(env) 的整表遍历。
pub fn apply_env_live(mut env: Env, sub: &Subst, live: &[u32]) -> Env {
    if !sub.is_empty() && !live.is_empty() {
        let map = Rc::make_mut(&mut env);
        for id in live {
            if let Some(scheme) = map.get_mut(id) {
                scheme.ty = scheme.ty.apply(sub);
            }
        }
    }
    env
}

/// 类型环境：绑定 id → 方案。用 `Rc` 共享，空替换时克隆环境是 O(1) 的引用计数。
pub type Env = Rc<HashMap<u32, Scheme>>;

/// 收集环境中所有方案的自由类型变量。
pub fn env_ftv(env: &Env) -> BTreeSet<TyVar> {
    let mut out = BTreeSet::new();
    for scheme in env.values() {
        out.extend(scheme.ftv());
    }
    out
}
