//! 合一算法（含 occurs check）。

use std::fmt;

use crate::type_::{compose, Subst, Scheme, Ty, TyVar};

#[derive(Debug, Clone, PartialEq)]
pub enum UnifyError {
    /// 两个构造子不匹配。
    Mismatch(Ty, Ty),
    /// 函数元数不匹配。
    Arity { expected: usize, actual: usize },
    /// 变量出现在自身类型中（无限类型）。
    Occurs(TyVar, Ty),
}

pub type UResult<T> = Result<T, UnifyError>;

impl fmt::Display for UnifyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            UnifyError::Mismatch(a, b) => write!(f, "type mismatch: {:?} vs {:?}", a, b),
            UnifyError::Arity { expected, actual } => {
                write!(f, "arity mismatch: expected {}, got {}", expected, actual)
            }
            UnifyError::Occurs(v, t) => write!(f, "infinite type: ?{} occurs in {:?}", v, t),
        }
    }
}

impl std::error::Error for UnifyError {}

/// 合一两个类型，返回使它们相等的最一般替换。
pub fn unify(t1: &Ty, t2: &Ty) -> UResult<Subst> {
    match (t1, t2) {
        (Ty::Error, _) | (_, Ty::Error) => Ok(Subst::new()),
        // 底部类型：不产生值，可与任意类型合一而不施加约束。
        (Ty::Never, _) | (_, Ty::Never) => Ok(Subst::new()),

        (Ty::Rigid(a), Ty::Rigid(b)) if a == b => Ok(Subst::new()),
        (Ty::Var(a), Ty::Var(b)) if a == b => Ok(Subst::new()),
        (Ty::Var(v), t) | (t, Ty::Var(v)) => bind(*v, t),

        (Ty::Con(a), Ty::Con(b)) if a == b => Ok(Subst::new()),
        (Ty::App(a, xs), Ty::App(b, ys)) if a == b && xs.len() == ys.len() => {
            unify_many(xs, ys)
        }
        (Ty::Tuple(xs), Ty::Tuple(ys)) if xs.len() == ys.len() => unify_many(xs, ys),
        (Ty::Fun(p1, r1), Ty::Fun(p2, r2)) if p1.len() == p2.len() => {
            let s = unify_many(p1, p2)?;
            let s2 = unify(&r1.apply(&s), &r2.apply(&s))?;
            Ok(compose(&s, &s2))
        }
        (
            Ty::Dyn { trait_name: a, bindings: ba },
            Ty::Dyn { trait_name: b, bindings: bb },
        ) if a == b && ba.len() == bb.len() => {
            // 关联类型绑定按名字配对合一（与声明顺序无关）。
            let mut sub = Subst::new();
            for (an, at) in ba {
                let Some((_, bt)) = bb.iter().find(|(n, _)| n == an) else {
                    return Err(UnifyError::Mismatch(t1.clone(), t2.clone()));
                };
                let s = unify(&at.apply(&sub), &bt.apply(&sub))?;
                sub = compose(&sub, &s);
            }
            Ok(sub)
        }
        (Ty::Ref(a), Ty::Ref(b)) => unify(a, b),
        (Ty::Ptr(a, ma), Ty::Ptr(b, mb)) if ma == mb => unify(a, b),
        (Ty::Constrained(a, _), Ty::Constrained(b, _)) => unify(a, b),
        // 约束类型与其主体透明合一，trait 检查留待后续。
        (Ty::Constrained(a, _), b) => unify(a, b),
        (a, Ty::Constrained(b, _)) => unify(a, b),

        // 尚未具体化的关联类型投影（根含泛型参数/推导变量）：具体化后在单态化阶段归约，
        // 这里与任意类型宽松合一，不施加约束；同形投影则继续统一其根类型。
        (a, b) if is_open_projection(a) || is_open_projection(b) => {
            if let (Ty::App(na, xs), Ty::App(nb, ys)) = (a, b) {
                if na == nb && xs.len() == ys.len() {
                    return unify_many(xs, ys);
                }
            }
            Ok(Subst::new())
        }

        (Ty::Fun(p1, _), Ty::Fun(p2, _)) => Err(UnifyError::Arity {
            expected: p1.len(),
            actual: p2.len(),
        }),
        (Ty::App(a, xs), Ty::App(b, ys)) if a == b => Err(UnifyError::Arity {
            expected: xs.len(),
            actual: ys.len(),
        }),
        (Ty::Tuple(xs), Ty::Tuple(ys)) => Err(UnifyError::Arity {
            expected: xs.len(),
            actual: ys.len(),
        }),

        _ => Err(UnifyError::Mismatch(t1.clone(), t2.clone())),
    }
}

/// 是否为根尚未具体化的关联类型投影 `__proj__Assoc(T)`（T 含 Rigid/Var 或嵌套开放投影）。
fn is_open_projection(t: &Ty) -> bool {
    fn open_root(t: &Ty) -> bool {
        match t {
            Ty::Rigid(_) | Ty::Var(_) => true,
            Ty::App(name, args) if name.starts_with("__proj__") => args.iter().any(open_root),
            Ty::Constrained(inner, _) => open_root(inner),
            _ => false,
        }
    }
    matches!(t, Ty::App(name, args) if name.starts_with("__proj__") && args.len() == 1 && open_root(&args[0]))
}

fn unify_many(xs: &[Ty], ys: &[Ty]) -> UResult<Subst> {
    let mut sub = Subst::new();
    for (x, y) in xs.iter().zip(ys) {
        let s = unify(&x.apply(&sub), &y.apply(&sub))?;
        sub = compose(&sub, &s);
    }
    Ok(sub)
}

fn bind(v: TyVar, t: &Ty) -> UResult<Subst> {
    if t == &Ty::Var(v) {
        return Ok(Subst::new());
    }
    if t.ftv().contains(&v) {
        return Err(UnifyError::Occurs(v, t.clone()));
    }
    let mut sub = Subst::new();
    sub.insert(v, t.clone());
    Ok(sub)
}

/// 便捷：检查两个方案在实例化后是否可合一（用于测试与诊断）。
pub fn schemes_unifiable(a: &Scheme, b: &Scheme) -> bool {
    let mut n = 1_000_000;
    let mut fresh = || {
        let v = n;
        n += 1;
        v
    };
    let at = a.instantiate(&mut fresh);
    let bt = b.instantiate(&mut fresh);
    unify(&at, &bt).is_ok()
}
