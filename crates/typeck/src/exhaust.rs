//! 模式穷尽性（exhaustiveness）与不可达臂检查。
//!
//! 采用 Maranget 风格的 usefulness / 缺失模式算法（模式矩阵 + 构造子特化）。
//! 支持：枚举（含内建 Option/Result）、bool、元组、结构体、字面量、`|` 模式、守卫。

use std::collections::HashSet;

use konlina_syntax::ast::Literal;

use crate::hir::{HirArm, HirPat, HirPatKind};
use crate::type_::Ty;

/// 某个类型的构造子签名。
#[derive(Debug, Clone)]
pub struct CtorInfo {
    /// 模式匹配用的键（枚举变体为规范路径 `Enum::Variant`；bool 为 `true`/`false`；
    /// 元组为 `()`；结构体为 `struct:<canonical>`；字面量为 `int:1` 等）。
    pub key: String,
    /// 缺失模式见证里的可读写法。
    pub display: String,
    /// 字段类型（按声明顺序）。
    pub fields: Vec<Ty>,
    /// 字段名（结构体/具名变体；元组与普通变体为空）。
    pub field_names: Vec<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct MatchAnalysis {
    /// `Err(witness)` 表示不穷尽及缺失模式示例。
    pub completeness: Result<(), String>,
    /// 不可达臂的下标。
    pub unreachable_arms: Vec<usize>,
}

#[derive(Debug, Clone)]
enum Pat {
    Wild,
    Ctor { key: String, args: Vec<Pat> },
}

/// 分析一个 match：穷尽性与不可达臂。
pub fn analyze_match(
    scrut_ty: &Ty,
    arms: &[HirArm],
    ctors_of: &dyn Fn(&Ty) -> Option<Vec<CtorInfo>>,
) -> MatchAnalysis {
    let tys = vec![scrut_ty.clone()];
    let mut matrix: Vec<Vec<Pat>> = Vec::new();
    let mut unreachable = Vec::new();

    for (i, arm) in arms.iter().enumerate() {
        let alts = convert_pat(&arm.pat, scrut_ty, ctors_of);
        let rows: Vec<Vec<Pat>> = alts.into_iter().map(|p| vec![p]).collect();
        let any_useful = rows.iter().any(|r| is_useful(&matrix, r, &tys, ctors_of));
        if !any_useful {
            unreachable.push(i);
        }
        // 只有无守卫且可达的臂才参与覆盖
        if arm.guard.is_none() && any_useful {
            matrix.extend(rows);
        }
    }

    let completeness = match missing(&matrix, &tys, ctors_of) {
        Some(w) => Err(w.join(", ")),
        None => Ok(()),
    };
    MatchAnalysis { completeness, unreachable_arms: unreachable }
}

// ----------------------------------------------------------------------
// 模式转换
// ----------------------------------------------------------------------

fn convert_pat(pat: &HirPat, ty: &Ty, ctors_of: &dyn Fn(&Ty) -> Option<Vec<CtorInfo>>) -> Vec<Pat> {
    match &pat.kind {
        HirPatKind::Wildcard | HirPatKind::Bind(_) => vec![Pat::Wild],
        HirPatKind::Lit(lit) => vec![Pat::Ctor { key: lit_key(lit), args: Vec::new() }],
        HirPatKind::Ref(inner) => match ty {
            Ty::Ref(elem) => convert_pat(inner, elem, ctors_of),
            _ => convert_pat(inner, ty, ctors_of),
        },
        HirPatKind::Or(ps) => ps.iter().flat_map(|p| convert_pat(p, ty, ctors_of)).collect(),
        HirPatKind::Tuple(ps) => {
            let elem_tys: Vec<Ty> = match ty {
                Ty::Tuple(es) if es.len() == ps.len() => es.clone(),
                _ => vec![Ty::Error; ps.len()],
            };
            let arg_alts: Vec<Vec<Pat>> = ps
                .iter()
                .zip(elem_tys.iter())
                .map(|(p, t)| convert_pat(p, t, ctors_of))
                .collect();
            combine_args(arg_alts)
                .into_iter()
                .map(|args| Pat::Ctor { key: "()".to_string(), args })
                .collect()
        }
        HirPatKind::Variant { path, args } => {
            let key = path.join("::");
            let field_tys = ctor_fields(ctors_of, ty, &key, args.len());
            let arg_alts: Vec<Vec<Pat>> = args
                .iter()
                .enumerate()
                .map(|(i, p)| {
                    let t = field_tys.get(i).cloned().unwrap_or(Ty::Error);
                    convert_pat(p, &t, ctors_of)
                })
                .collect();
            combine_args(arg_alts)
                .into_iter()
                .map(|args| Pat::Ctor { key: key.clone(), args })
                .collect()
        }
        HirPatKind::Struct { path, fields } => {
            let canonical = path.join("::");
            let struct_key = format!("struct:{}", canonical);
            let ctors = ctors_of(ty).unwrap_or_default();
            let found = ctors
                .iter()
                .find(|c| c.key == canonical)
                .or_else(|| ctors.iter().find(|c| c.key == struct_key));
            let (key, field_tys, field_names) = match found {
                Some(c) => (c.key.clone(), c.fields.clone(), c.field_names.clone()),
                None => (
                    struct_key.clone(),
                    vec![Ty::Error; fields.len()],
                    fields.iter().map(|(n, _)| n.clone()).collect(),
                ),
            };
            let arg_alts: Vec<Vec<Pat>> = if field_names.is_empty() {
                fields
                    .iter()
                    .enumerate()
                    .map(|(i, (_, p))| {
                        let t = field_tys.get(i).cloned().unwrap_or(Ty::Error);
                        convert_pat(p, &t, ctors_of)
                    })
                    .collect()
            } else {
                field_names
                    .iter()
                    .enumerate()
                    .map(|(i, fname)| {
                        let t = field_tys.get(i).cloned().unwrap_or(Ty::Error);
                        match fields.iter().find(|(n, _)| n == fname) {
                            Some((_, p)) => convert_pat(p, &t, ctors_of),
                            None => vec![Pat::Wild],
                        }
                    })
                    .collect()
            };
            combine_args(arg_alts)
                .into_iter()
                .map(|args| Pat::Ctor { key: key.clone(), args })
                .collect()
        }
    }
}

fn ctor_fields(
    ctors_of: &dyn Fn(&Ty) -> Option<Vec<CtorInfo>>,
    ty: &Ty,
    key: &str,
    arity: usize,
) -> Vec<Ty> {
    if let Some(cs) = ctors_of(ty) {
        if let Some(c) = cs.iter().find(|c| c.key == key) {
            return c.fields.clone();
        }
    }
    vec![Ty::Error; arity]
}

fn combine_args(alts: Vec<Vec<Pat>>) -> Vec<Vec<Pat>> {
    let mut out: Vec<Vec<Pat>> = vec![Vec::new()];
    for choices in alts {
        let mut next = Vec::new();
        for prefix in &out {
            for c in &choices {
                let mut row = prefix.clone();
                row.push(c.clone());
                next.push(row);
            }
        }
        out = next;
    }
    out
}

fn lit_key(lit: &Literal) -> String {
    match lit {
        Literal::Bool(b) => {
            if *b {
                "true".to_string()
            } else {
                "false".to_string()
            }
        }
        Literal::Int(v) => format!("int:{}", v),
        Literal::Float(v) => format!("float:{}", v),
        Literal::Char(c) => format!("char:{}", c),
        Literal::Str(s) => format!("str:{}", s),
    }
}

// ----------------------------------------------------------------------
// 矩阵算法
// ----------------------------------------------------------------------

fn specialize(matrix: &[Vec<Pat>], key: &str, arity: usize) -> Vec<Vec<Pat>> {
    let mut out = Vec::new();
    for row in matrix {
        match &row[0] {
            Pat::Wild => {
                let mut new_row = vec![Pat::Wild; arity];
                new_row.extend_from_slice(&row[1..]);
                out.push(new_row);
            }
            Pat::Ctor { key: k, args } if k == key => {
                let mut new_row = args.clone();
                new_row.extend_from_slice(&row[1..]);
                out.push(new_row);
            }
            _ => {}
        }
    }
    out
}

fn default_matrix(matrix: &[Vec<Pat>]) -> Vec<Vec<Pat>> {
    matrix
        .iter()
        .filter(|row| matches!(row[0], Pat::Wild))
        .map(|row| row[1..].to_vec())
        .collect()
}

fn ctor_keys_in_column(matrix: &[Vec<Pat>]) -> HashSet<String> {
    let mut keys = HashSet::new();
    for row in matrix {
        if let Pat::Ctor { key, .. } = &row[0] {
            keys.insert(key.clone());
        }
    }
    keys
}

fn is_useful(
    matrix: &[Vec<Pat>],
    row: &[Pat],
    tys: &[Ty],
    ctors_of: &dyn Fn(&Ty) -> Option<Vec<CtorInfo>>,
) -> bool {
    if row.is_empty() {
        return matrix.is_empty();
    }
    let ty = &tys[0];
    match &row[0] {
        Pat::Ctor { key, args } => {
            let field_tys = ctor_fields(ctors_of, ty, key, args.len());
            let spec = specialize(matrix, key, args.len());
            let mut new_row = args.clone();
            new_row.extend_from_slice(&row[1..]);
            let mut new_tys = field_tys;
            new_tys.extend_from_slice(&tys[1..]);
            is_useful(&spec, &new_row, &new_tys, ctors_of)
        }
        Pat::Wild => match ctors_of(ty) {
            Some(cs) if !cs.is_empty() => {
                let present = ctor_keys_in_column(matrix);
                let complete = cs.iter().all(|c| present.contains(&c.key));
                if complete {
                    for c in &cs {
                        let spec = specialize(matrix, &c.key, c.fields.len());
                        let mut new_row = vec![Pat::Wild; c.fields.len()];
                        new_row.extend_from_slice(&row[1..]);
                        let mut new_tys = c.fields.clone();
                        new_tys.extend_from_slice(&tys[1..]);
                        if is_useful(&spec, &new_row, &new_tys, ctors_of) {
                            return true;
                        }
                    }
                    false
                } else {
                    let def = default_matrix(matrix);
                    is_useful(&def, &row[1..], &tys[1..], ctors_of)
                }
            }
            _ => {
                let def = default_matrix(matrix);
                is_useful(&def, &row[1..], &tys[1..], ctors_of)
            }
        },
    }
}

fn missing(
    matrix: &[Vec<Pat>],
    tys: &[Ty],
    ctors_of: &dyn Fn(&Ty) -> Option<Vec<CtorInfo>>,
) -> Option<Vec<String>> {
    if tys.is_empty() {
        return if matrix.is_empty() { Some(Vec::new()) } else { None };
    }
    let ty = &tys[0];
    let rest = &tys[1..];
    // 第一列存在通配行：该列已被完全覆盖，缺失只可能出现在其余列。
    // 必须先走 default_matrix：否则递归枚举（`enum N { Z, S(N) }`）在 Wild 行上
    // 逐构造子 specialize 会永远展开（`S(_)` 的字段又是 `N`），造成无限递归。
    if matrix.iter().any(|row| matches!(row[0], Pat::Wild)) {
        let def = default_matrix(matrix);
        return missing(&def, rest, ctors_of).map(|w| {
            let mut out = vec!["_".to_string()];
            out.extend(w);
            out
        });
    }
    match ctors_of(ty) {
        Some(cs) if !cs.is_empty() => {
            for c in &cs {
                let spec = specialize(matrix, &c.key, c.fields.len());
                let mut new_tys = c.fields.clone();
                new_tys.extend_from_slice(rest);
                if let Some(w) = missing(&spec, &new_tys, ctors_of) {
                    let arity = c.fields.len();
                    let arg_witnesses = &w[..arity];
                    let first = render_ctor(c, arg_witnesses);
                    let mut out = vec![first];
                    out.extend_from_slice(&w[arity..]);
                    return Some(out);
                }
            }
            None
        }
        _ => {
            let def = default_matrix(matrix);
            missing(&def, rest, ctors_of).map(|w| {
                let mut out = vec!["_".to_string()];
                out.extend(w);
                out
            })
        }
    }
}

fn render_ctor(c: &CtorInfo, args: &[String]) -> String {
    if c.key == "()" {
        return format!("({})", args.join(", "));
    }
    if c.key.starts_with("struct:") {
        if c.field_names.is_empty() {
            return c.display.clone();
        }
        let pairs: Vec<String> = c
            .field_names
            .iter()
            .zip(args.iter())
            .map(|(n, a)| format!("{}: {}", n, a))
            .collect();
        return format!("{} {{ {} }}", c.display, pairs.join(", "));
    }
    if args.is_empty() {
        c.display.clone()
    } else {
        format!("{}({})", c.display, args.join(", "))
    }
}
