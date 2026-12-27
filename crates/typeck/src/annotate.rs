//! 类型标注回填：把类型检查得到的最终类型写回 HIR 的 `HirExpr.ty` 与 `Bind.ty`，
//! 供 IDE（悬停/跳转）与后端直接读取。

use std::collections::HashMap;

use crate::hir::*;
use crate::type_::Ty;

pub fn annotate_program(
    program: &mut HirProgram,
    expr_types: &HashMap<ExprId, Ty>,
    bind_types: &HashMap<BindId, Ty>,
) {
    for item in &mut program.items {
        match item {
            HirItem::Function(f) => {
                for p in &mut f.params {
                    if let Some(t) = bind_types.get(&p.id) {
                        p.ty = Some(t.clone());
                    }
                }
                annotate_expr(&mut f.body, expr_types, bind_types);
            }
            HirItem::Const(c) => annotate_expr(&mut c.value, expr_types, bind_types),
            _ => {}
        }
    }
}

fn annotate_expr(
    e: &mut HirExpr,
    expr_types: &HashMap<ExprId, Ty>,
    bind_types: &HashMap<BindId, Ty>,
) {
    if let Some(t) = expr_types.get(&e.id) {
        e.ty = Some(t.clone());
    }
    match &mut e.kind {
        HirExprKind::Lit(_) | HirExprKind::Var(_) | HirExprKind::GenericFn { .. }
        | HirExprKind::Break | HirExprKind::Continue | HirExprKind::Error => {}
        HirExprKind::Call { callee, args } => {
            annotate_expr(callee, expr_types, bind_types);
            for a in args {
                annotate_expr(a, expr_types, bind_types);
            }
        }
        HirExprKind::Closure { params, body } => {
            for p in params {
                if let Some(t) = bind_types.get(&p.id) {
                    p.ty = Some(t.clone());
                }
            }
            annotate_expr(body, expr_types, bind_types);
        }
        HirExprKind::Let { bind, value, body, .. } => {
            // 沿 `Let` 链迭代，避免长函数按语句数递归（见 infer_let 的说明）。
            if let Some(t) = bind_types.get(&bind.id) {
                bind.ty = Some(t.clone());
            }
            annotate_expr(value, expr_types, bind_types);
            let mut cur: &mut HirExpr = body;
            loop {
                match cur {
                    HirExpr {
                        kind: HirExprKind::Let { bind, value, body: next, .. },
                        ..
                    } => {
                        if let Some(t) = bind_types.get(&bind.id) {
                            bind.ty = Some(t.clone());
                        }
                        annotate_expr(value, expr_types, bind_types);
                        cur = next;
                    }
                    other => {
                        annotate_expr(other, expr_types, bind_types);
                        break;
                    }
                }
            }
        }
        HirExprKind::If { cond, then, els } => {
            annotate_expr(cond, expr_types, bind_types);
            annotate_expr(then, expr_types, bind_types);
            if let Some(e) = els {
                annotate_expr(e, expr_types, bind_types);
            }
        }
        HirExprKind::Match { scrutinee, arms } => {
            annotate_expr(scrutinee, expr_types, bind_types);
            for arm in arms {
                annotate_pat(&mut arm.pat, bind_types);
                if let Some(g) = &mut arm.guard {
                    annotate_expr(g, expr_types, bind_types);
                }
                annotate_expr(&mut arm.body, expr_types, bind_types);
            }
        }
        HirExprKind::Binary { lhs, rhs, .. } => {
            annotate_expr(lhs, expr_types, bind_types);
            annotate_expr(rhs, expr_types, bind_types);
        }
        HirExprKind::Unary { expr, .. } => annotate_expr(expr, expr_types, bind_types),
        HirExprKind::Field { base, .. } => annotate_expr(base, expr_types, bind_types),
        HirExprKind::Index { base, index } => {
            annotate_expr(base, expr_types, bind_types);
            annotate_expr(index, expr_types, bind_types);
        }
        HirExprKind::Try(inner) | HirExprKind::Loop(inner) | HirExprKind::Await(inner) => {
            annotate_expr(inner, expr_types, bind_types)
        }
        HirExprKind::Tuple(items) | HirExprKind::Array(items) | HirExprKind::Block(items) => {
            for i in items {
                annotate_expr(i, expr_types, bind_types);
            }
        }
        HirExprKind::StructLit { fields, .. } => {
            for (_, v) in fields {
                annotate_expr(v, expr_types, bind_types);
            }
        }
        HirExprKind::Return(v) => {
            if let Some(v) = v {
                annotate_expr(v, expr_types, bind_types);
            }
        }
        HirExprKind::Cast { expr, .. } => annotate_expr(expr, expr_types, bind_types),
    }
}

fn annotate_pat(pat: &mut HirPat, bind_types: &HashMap<BindId, Ty>) {
    match &mut pat.kind {
        HirPatKind::Wildcard | HirPatKind::Lit(_) => {}
        HirPatKind::Bind(b) => {
            if let Some(t) = bind_types.get(&b.id) {
                b.ty = Some(t.clone());
            }
        }
        HirPatKind::Tuple(ps) | HirPatKind::Or(ps) => {
            for p in ps {
                annotate_pat(p, bind_types);
            }
        }
        HirPatKind::Variant { args, .. } => {
            for p in args {
                annotate_pat(p, bind_types);
            }
        }
        HirPatKind::Struct { fields, .. } => {
            for (_, p) in fields {
                annotate_pat(p, bind_types);
            }
        }
        HirPatKind::Ref(p) => annotate_pat(p, bind_types),
    }
}
