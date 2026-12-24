//! Konlina 语义层：HIR、名字解析降级、Hindley-Milner 类型推导、
//! trait 约束求解、模式穷尽性检查与类型标注回填。
//!
//! 分层：
//! - `hir`：名字已解析的语义骨架
//! - `lower`：AST / 模块树 → HIR（严格名字解析 + 模块/use/可见性）
//! - `type_`：类型项、方案、替换
//! - `unify`：合一（含 occurs check 与 rigid 变量）
//! - `infer`：算法 W + trait/impl 注册与求解
//! - `exhaust`：模式穷尽性 / 不可达臂
//! - `annotate`：最终类型回填 HIR 节点

mod annotate;
mod desugar;
mod exhaust;
mod hir;
mod infer;
mod lower;
mod type_;
mod unify;

pub use hir::*;
pub use infer::{
    check, check_annotated, check_detailed, CheckedFunction, CheckedProgram, InferError,
    Inferencer, IResult, Warning,
};
pub use lower::{lower_program, LowerError, LResult};
pub use type_::{apply_deep, apply_env, compose, env_ftv, Env, Scheme, Subst, Ty, TyVar};
pub use unify::{schemes_unifiable, unify, UnifyError, UResult};
