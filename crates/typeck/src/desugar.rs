//! 类型检查后的 HIR 脱糖：把 `?` / `??` / `?.` 展开为基于标准库
//! `std::option::Option` / `std::result::Result` 的 `match` / `return` / 枚举构造。
//!
//! 放在类型推导之后，因为 `?` 的展开形状（Option 还是 Result）依赖表达式最终类型。
//! 展开后 MIR 只需处理普通 `match`，不再需要单独实现这些语法糖。

use std::collections::HashMap;

use konlina_syntax::ast::{BinOp, UnOp};
use konlina_syntax::token::Span;

use crate::hir::*;
use crate::infer::CheckedFunction;
use crate::type_::Ty;

const OPTION: &str = "std::option::Option";
const RESULT: &str = "std::result::Result";

pub fn desugar_program(
    program: &mut HirProgram,
    functions: &[CheckedFunction],
    expr_types: &mut HashMap<ExprId, Ty>,
    bind_types: &mut HashMap<BindId, Ty>,
) {
    let ret_tys: HashMap<String, Ty> =
        functions.iter().map(|f| (f.name.clone(), f.ret.clone())).collect();
    let mut next_expr = expr_types.keys().copied().max().map_or(0, |m| m + 1);
    let mut next_bind = bind_types.keys().copied().max().map_or(0, |m| m + 1);
    for item in &mut program.items {
        match item {
            HirItem::Function(f) => {
                let ret_ty = ret_tys.get(&f.name).cloned().unwrap_or_else(Ty::unit);
                let mut d = Desugar {
                    expr_types: &mut *expr_types,
                    bind_types: &mut *bind_types,
                    next_expr,
                    next_bind,
                    ret_ty,
                };
                let body = std::mem::replace(&mut f.body, placeholder_expr());
                f.body = d.rewrite(body);
                next_expr = d.next_expr;
                next_bind = d.next_bind;
            }
            HirItem::Const(c) => {
                let mut d = Desugar {
                    expr_types: &mut *expr_types,
                    bind_types: &mut *bind_types,
                    next_expr,
                    next_bind,
                    ret_ty: Ty::unit(),
                };
                let value = std::mem::replace(&mut c.value, placeholder_expr());
                c.value = d.rewrite(value);
                next_expr = d.next_expr;
                next_bind = d.next_bind;
            }
            _ => {}
        }
    }
}

fn placeholder_expr() -> HirExpr {
    HirExpr { kind: HirExprKind::Error, span: Span::dummy(), id: u32::MAX, ty: None }
}

struct Desugar<'a> {
    expr_types: &'a mut HashMap<ExprId, Ty>,
    bind_types: &'a mut HashMap<BindId, Ty>,
    next_expr: ExprId,
    next_bind: BindId,
    /// 当前函数的返回类型（`?` 提前返回时构造 `None` / `Err(e)` 用）。
    ret_ty: Ty,
}

impl<'a> Desugar<'a> {
    fn expr_ty(&self, e: &HirExpr) -> Ty {
        self.expr_types.get(&e.id).cloned().unwrap_or(Ty::Error)
    }

    fn mk(&mut self, kind: HirExprKind, span: Span, ty: Ty) -> HirExpr {
        let id = self.next_expr;
        self.next_expr += 1;
        self.expr_types.insert(id, ty.clone());
        HirExpr { kind, span, id, ty: Some(ty) }
    }

    fn fresh_bind(&mut self, name: &str, span: Span, ty: Ty) -> Bind {
        let id = self.next_bind;
        self.next_bind += 1;
        self.bind_types.insert(id, ty);
        Bind::new(id, name.to_string(), span)
    }

    fn rewrite(&mut self, e: HirExpr) -> HirExpr {
        let span = e.span;
        let id = e.id;
        let node_ty = self.expr_ty(&e);
        let raw_ty = e.ty;

        match e.kind {
            // ---------- 需要脱糖的三种形状 ----------
            HirExprKind::Try(inner) => {
                let inner = self.rewrite(*inner);
                self.desugar_try(inner, span, node_ty)
            }
            HirExprKind::Unary { op: UnOp::Try, expr: inner } => {
                let inner = self.rewrite(*inner);
                self.desugar_try(inner, span, node_ty)
            }
            HirExprKind::Binary { op: BinOp::Coalesce, lhs, rhs } => {
                let lhs = self.rewrite(*lhs);
                let rhs = self.rewrite(*rhs);
                self.desugar_coalesce(lhs, rhs, span, node_ty)
            }
            HirExprKind::Field { base, name, safe: true } => {
                let base = self.rewrite(*base);
                self.desugar_safe_field(base, name, span, node_ty)
            }
            HirExprKind::Call { callee, args } => {
                if let HirExprKind::Field { base, name, safe: true } = callee.kind {
                    let base = self.rewrite(*base);
                    let args = args.into_iter().map(|a| self.rewrite(a)).collect();
                    self.desugar_safe_call(base, name, args, span, node_ty)
                } else {
                    let callee = self.rewrite(*callee);
                    let args = args.into_iter().map(|a| self.rewrite(a)).collect();
                    HirExpr {
                        kind: HirExprKind::Call { callee: Box::new(callee), args },
                        span,
                        id,
                        ty: raw_ty,
                    }
                }
            }

            // ---------- 其余节点：保留自身，仅递归改写子节点 ----------
            HirExprKind::Lit(_) | HirExprKind::Var(_) | HirExprKind::GenericFn { .. }
            | HirExprKind::Break | HirExprKind::Continue | HirExprKind::Error => HirExpr {
                kind: e.kind,
                span,
                id,
                ty: raw_ty,
            },
            HirExprKind::Closure { params, body } => {
                let body = self.rewrite(*body);
                HirExpr {
                    kind: HirExprKind::Closure { params, body: Box::new(body) },
                    span,
                    id,
                    ty: raw_ty,
                }
            }
            HirExprKind::Let { bind, ty, value, body } => {
                // 沿 `Let` 链迭代展开：值逐个改写，尾表达式改写后自底向上重建，
                // 避免长函数按语句数递归（见 infer_let 的说明）。
                let mut chain: Vec<(Bind, Option<HType>, HirExpr, Span, ExprId, Option<Ty>)> =
                    Vec::new();
                let mut cur = HirExpr {
                    kind: HirExprKind::Let { bind, ty, value, body },
                    span,
                    id,
                    ty: raw_ty,
                };
                let tail = loop {
                    match take_let(cur) {
                        Ok((bind, ty, value, body, nspan, nid, nty)) => {
                            let rv = self.rewrite(value);
                            chain.push((bind, ty, rv, nspan, nid, nty));
                            cur = *body;
                        }
                        Err(other) => break other,
                    }
                };
                let mut result = self.rewrite(tail);
                for (bind, ty, value, nspan, nid, nty) in chain.into_iter().rev() {
                    result = HirExpr {
                        kind: HirExprKind::Let {
                            bind,
                            ty,
                            value: Box::new(value),
                            body: Box::new(result),
                        },
                        span: nspan,
                        id: nid,
                        ty: nty,
                    };
                }
                return result;
            }
            HirExprKind::If { cond, then, els } => {
                let cond = self.rewrite(*cond);
                let then = self.rewrite(*then);
                let els = els.map(|e| self.rewrite(*e));
                HirExpr {
                    kind: HirExprKind::If {
                        cond: Box::new(cond),
                        then: Box::new(then),
                        els: els.map(Box::new),
                    },
                    span,
                    id,
                    ty: raw_ty,
                }
            }
            HirExprKind::Match { scrutinee, arms } => {
                let scrutinee = self.rewrite(*scrutinee);
                let arms = arms
                    .into_iter()
                    .map(|mut arm| {
                        arm.guard = arm.guard.map(|g| self.rewrite(g));
                        arm.body = self.rewrite(arm.body);
                        arm
                    })
                    .collect();
                HirExpr {
                    kind: HirExprKind::Match { scrutinee: Box::new(scrutinee), arms },
                    span,
                    id,
                    ty: raw_ty,
                }
            }
            HirExprKind::Binary { op, lhs, rhs } => {
                let lhs = self.rewrite(*lhs);
                let rhs = self.rewrite(*rhs);
                HirExpr {
                    kind: HirExprKind::Binary {
                        op,
                        lhs: Box::new(lhs),
                        rhs: Box::new(rhs),
                    },
                    span,
                    id,
                    ty: raw_ty,
                }
            }
            HirExprKind::Unary { op, expr } => {
                let expr = self.rewrite(*expr);
                HirExpr {
                    kind: HirExprKind::Unary { op, expr: Box::new(expr) },
                    span,
                    id,
                    ty: raw_ty,
                }
            }
            HirExprKind::Field { base, name, safe } => {
                let base = self.rewrite(*base);
                HirExpr {
                    kind: HirExprKind::Field { base: Box::new(base), name, safe },
                    span,
                    id,
                    ty: raw_ty,
                }
            }
            HirExprKind::Index { base, index } => {
                let base = self.rewrite(*base);
                let index = self.rewrite(*index);
                HirExpr {
                    kind: HirExprKind::Index {
                        base: Box::new(base),
                        index: Box::new(index),
                    },
                    span,
                    id,
                    ty: raw_ty,
                }
            }
            HirExprKind::Tuple(items) => HirExpr {
                kind: HirExprKind::Tuple(items.into_iter().map(|x| self.rewrite(x)).collect()),
                span,
                id,
                ty: raw_ty,
            },
            HirExprKind::Array(items) => HirExpr {
                kind: HirExprKind::Array(items.into_iter().map(|x| self.rewrite(x)).collect()),
                span,
                id,
                ty: raw_ty,
            },
            HirExprKind::Block(items) => HirExpr {
                kind: HirExprKind::Block(items.into_iter().map(|x| self.rewrite(x)).collect()),
                span,
                id,
                ty: raw_ty,
            },
            HirExprKind::StructLit { path, fields } => HirExpr {
                kind: HirExprKind::StructLit {
                    path,
                    fields: fields
                        .into_iter()
                        .map(|(n, v)| (n, self.rewrite(v)))
                        .collect(),
                },
                span,
                id,
                ty: raw_ty,
            },
            HirExprKind::Return(v) => HirExpr {
                kind: HirExprKind::Return(v.map(|v| Box::new(self.rewrite(*v)))),
                span,
                id,
                ty: raw_ty,
            },
            HirExprKind::Loop(inner) => {
                let inner = self.rewrite(*inner);
                HirExpr {
                    kind: HirExprKind::Loop(Box::new(inner)),
                    span,
                    id,
                    ty: raw_ty,
                }
            }
            HirExprKind::Cast { expr, ty } => {
                let expr = self.rewrite(*expr);
                HirExpr {
                    kind: HirExprKind::Cast { expr: Box::new(expr), ty },
                    span,
                    id,
                    ty: raw_ty,
                }
            }
            HirExprKind::Await(inner) => {
                let inner = self.rewrite(*inner);
                HirExpr {
                    kind: HirExprKind::Await(Box::new(inner)),
                    span,
                    id,
                    ty: raw_ty,
                }
            }
        }
    }

    /// `expr?` → `match expr { Some(v) => v, None => return None }`
    /// 或 `match expr { Ok(v) => v, Err(e) => return Err(e) }`。
    fn desugar_try(&mut self, inner: HirExpr, span: Span, result_ty: Ty) -> HirExpr {
        let inner_ty = self.expr_ty(&inner);
        match &inner_ty {
            Ty::App(name, args) if name == OPTION && args.len() == 1 => {
                let t = result_ty.clone();
                let v = self.fresh_bind("__try_v", span, t.clone());
                let var = self.mk(
                    HirExprKind::Var(Resolved::Local(v.id)),
                    span,
                    t.clone(),
                );
                let some_pat = HirPat {
                    kind: HirPatKind::Variant {
                        path: variant_path(OPTION, "Some"),
                        args: vec![HirPat {
                            kind: HirPatKind::Bind(v),
                            span,
                        }],
                    },
                    span,
                };
                let none_ctor = self.mk(
                    HirExprKind::Var(Resolved::Global(variant_path(OPTION, "None"))),
                    span,
                    self.ret_ty.clone(),
                );
                let ret = self.mk(
                    HirExprKind::Return(Some(Box::new(none_ctor))),
                    span,
                    Ty::Never,
                );
                let none_pat = HirPat {
                    kind: HirPatKind::Variant {
                        path: variant_path(OPTION, "None"),
                        args: Vec::new(),
                    },
                    span,
                };
                self.mk(
                    HirExprKind::Match {
                        scrutinee: Box::new(inner),
                        arms: vec![
                            HirArm { pat: some_pat, guard: None, body: var, span },
                            HirArm { pat: none_pat, guard: None, body: ret, span },
                        ],
                    },
                    span,
                    t,
                )
            }
            Ty::App(name, args) if name == RESULT && args.len() == 2 => {
                let t = result_ty.clone();
                let e_ty = args[1].clone();
                let ret_ty = self.ret_ty.clone();
                let v = self.fresh_bind("__try_v", span, t.clone());
                let var = self.mk(HirExprKind::Var(Resolved::Local(v.id)), span, t.clone());
                let ok_pat = HirPat {
                    kind: HirPatKind::Variant {
                        path: variant_path(RESULT, "Ok"),
                        args: vec![HirPat { kind: HirPatKind::Bind(v), span }],
                    },
                    span,
                };
                let err_bind = self.fresh_bind("__try_e", span, e_ty.clone());
                let err_arg = self.mk(
                    HirExprKind::Var(Resolved::Local(err_bind.id)),
                    span,
                    e_ty.clone(),
                );
                let err_ctor_ty =
                    Ty::Fun(vec![e_ty.clone()], Box::new(ret_ty.clone()));
                let err_ctor = self.mk(
                    HirExprKind::Var(Resolved::Global(variant_path(RESULT, "Err"))),
                    span,
                    err_ctor_ty,
                );
                let err_val = self.mk(
                    HirExprKind::Call {
                        callee: Box::new(err_ctor),
                        args: vec![err_arg],
                    },
                    span,
                    ret_ty.clone(),
                );
                let ret = self.mk(
                    HirExprKind::Return(Some(Box::new(err_val))),
                    span,
                    Ty::Never,
                );
                let err_pat = HirPat {
                    kind: HirPatKind::Variant {
                        path: variant_path(RESULT, "Err"),
                        args: vec![HirPat { kind: HirPatKind::Bind(err_bind), span }],
                    },
                    span,
                };
                self.mk(
                    HirExprKind::Match {
                        scrutinee: Box::new(inner),
                        arms: vec![
                            HirArm { pat: ok_pat, guard: None, body: var, span },
                            HirArm { pat: err_pat, guard: None, body: ret, span },
                        ],
                    },
                    span,
                    t,
                )
            }
            _ => self.mk(HirExprKind::Try(Box::new(inner)), span, result_ty),
        }
    }

    /// `lhs ?? rhs` → `match lhs { Some(v) => v, None => rhs }`。
    fn desugar_coalesce(
        &mut self,
        lhs: HirExpr,
        rhs: HirExpr,
        span: Span,
        result_ty: Ty,
    ) -> HirExpr {
        let t = result_ty.clone();
        let v = self.fresh_bind("__co_v", span, t.clone());
        let var = self.mk(HirExprKind::Var(Resolved::Local(v.id)), span, t.clone());
        let some_pat = HirPat {
            kind: HirPatKind::Variant {
                path: variant_path(OPTION, "Some"),
                args: vec![HirPat { kind: HirPatKind::Bind(v), span }],
            },
            span,
        };
        let none_pat = HirPat {
            kind: HirPatKind::Variant {
                path: variant_path(OPTION, "None"),
                args: Vec::new(),
            },
            span,
        };
        self.mk(
            HirExprKind::Match {
                scrutinee: Box::new(lhs),
                arms: vec![
                    HirArm { pat: some_pat, guard: None, body: var, span },
                    HirArm { pat: none_pat, guard: None, body: rhs, span },
                ],
            },
            span,
            t,
        )
    }

    fn some_expr(&mut self, payload: HirExpr, payload_ty: &Ty, opt_ty: &Ty, span: Span) -> HirExpr {
        let ctor_ty = Ty::Fun(vec![payload_ty.clone()], Box::new(opt_ty.clone()));
        let ctor = self.mk(
            HirExprKind::Var(Resolved::Global(variant_path(OPTION, "Some"))),
            span,
            ctor_ty,
        );
        self.mk(
            HirExprKind::Call { callee: Box::new(ctor), args: vec![payload] },
            span,
            opt_ty.clone(),
        )
    }

    fn none_expr(&mut self, opt_ty: &Ty, span: Span) -> HirExpr {
        self.mk(
            HirExprKind::Var(Resolved::Global(variant_path(OPTION, "None"))),
            span,
            opt_ty.clone(),
        )
    }

    fn some_none_arms(
        &mut self,
        v: Bind,
        some_body: HirExpr,
        none_body: HirExpr,
        span: Span,
    ) -> Vec<HirArm> {
        let some_pat = HirPat {
            kind: HirPatKind::Variant {
                path: variant_path(OPTION, "Some"),
                args: vec![HirPat { kind: HirPatKind::Bind(v), span }],
            },
            span,
        };
        let none_pat = HirPat {
            kind: HirPatKind::Variant {
                path: variant_path(OPTION, "None"),
                args: Vec::new(),
            },
            span,
        };
        vec![
            HirArm { pat: some_pat, guard: None, body: some_body, span },
            HirArm { pat: none_pat, guard: None, body: none_body, span },
        ]
    }

    /// `base?.field` → `match base { Some(v) => Some(v.field), None => None }`。
    fn desugar_safe_field(
        &mut self,
        base: HirExpr,
        name: String,
        span: Span,
        result_ty: Ty,
    ) -> HirExpr {
        let base_ty = self.expr_ty(&base);
        let Some(inner_ty) = option_inner(&base_ty) else {
            return self.mk(
                HirExprKind::Field { base: Box::new(base), name, safe: true },
                span,
                result_ty,
            );
        };
        let Some(field_ty) = option_inner(&result_ty) else {
            return self.mk(
                HirExprKind::Field { base: Box::new(base), name, safe: true },
                span,
                result_ty,
            );
        };
        let v = self.fresh_bind("__safe_v", span, inner_ty);
        let v_ty = self
            .bind_types
            .get(&v.id)
            .cloned()
            .unwrap_or(Ty::Error);
        let var = self.mk(HirExprKind::Var(Resolved::Local(v.id)), span, v_ty);
        let field = self.mk(
            HirExprKind::Field { base: Box::new(var), name, safe: false },
            span,
            field_ty.clone(),
        );
        let some = self.some_expr(field, &field_ty, &result_ty, span);
        let none = self.none_expr(&result_ty, span);
        let arms = self.some_none_arms(v, some, none, span);
        self.mk(
            HirExprKind::Match { scrutinee: Box::new(base), arms },
            span,
            result_ty,
        )
    }


    fn rebuild_safe_call(
        &mut self,
        base: HirExpr,
        name: String,
        args: Vec<HirExpr>,
        span: Span,
        result_ty: Ty,
    ) -> HirExpr {
        let field = self.mk(
            HirExprKind::Field { base: Box::new(base), name, safe: true },
            span,
            result_ty.clone(),
        );
        self.mk(
            HirExprKind::Call { callee: Box::new(field), args },
            span,
            result_ty,
        )
    }

    /// `base?.method(args)` → `match base { Some(v) => Some(v.method(args)), None => None }`。
    fn desugar_safe_call(
        &mut self,
        base: HirExpr,
        name: String,
        args: Vec<HirExpr>,
        span: Span,
        result_ty: Ty,
    ) -> HirExpr {
        let base_ty = self.expr_ty(&base);
        let Some(inner_ty) = option_inner(&base_ty) else {
            return self.rebuild_safe_call(base, name, args, span, result_ty);
        };
        let Some(call_ty) = option_inner(&result_ty) else {
            return self.rebuild_safe_call(base, name, args, span, result_ty);
        };
        let v = self.fresh_bind("__safe_v", span, inner_ty);
        let v_ty = self
            .bind_types
            .get(&v.id)
            .cloned()
            .unwrap_or(Ty::Error);
        let var = self.mk(HirExprKind::Var(Resolved::Local(v.id)), span, v_ty);
        let arg_tys: Vec<Ty> = args.iter().map(|a| self.expr_ty(a)).collect();
        let method_ty = Ty::Fun(arg_tys, Box::new(call_ty.clone()));
        let field = self.mk(
            HirExprKind::Field { base: Box::new(var), name, safe: false },
            span,
            method_ty,
        );
        let call = self.mk(
            HirExprKind::Call { callee: Box::new(field), args },
            span,
            call_ty.clone(),
        );
        let some = self.some_expr(call, &call_ty, &result_ty, span);
        let none = self.none_expr(&result_ty, span);
        let arms = self.some_none_arms(v, some, none, span);
        self.mk(
            HirExprKind::Match { scrutinee: Box::new(base), arms },
            span,
            result_ty,
        )
    }
}

fn option_inner(ty: &Ty) -> Option<Ty> {
    match ty {
        Ty::App(name, args) if name == OPTION && args.len() == 1 => Some(args[0].clone()),
        _ => None,
    }
}

fn variant_path(root: &str, variant: &str) -> Vec<String> {
    let mut v: Vec<String> = root.split("::").map(|s| s.to_string()).collect();
    v.push(variant.to_string());
    v
}

/// 拆开一个 `Let` 节点，返回 `(bind, ty, value, body, span, id, ty_标注)`；
/// 非 `Let` 节点原样放回，供 `rewrite` 迭代遍历 `Let` 链。
#[allow(clippy::type_complexity)]
fn take_let(
    e: HirExpr,
) -> Result<(Bind, Option<HType>, HirExpr, Box<HirExpr>, Span, ExprId, Option<Ty>), HirExpr> {
    let span = e.span;
    let id = e.id;
    let ty_ann = e.ty;
    match e.kind {
        HirExprKind::Let { bind, ty, value, body } => {
            Ok((bind, ty, *value, body, span, id, ty_ann))
        }
        kind => Err(HirExpr { kind, span, id, ty: ty_ann }),
    }
}
