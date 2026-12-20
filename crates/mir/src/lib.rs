//! Konlina MIR：HIR 降级后的显式控制流中间表示。

mod ir;
mod lower;

pub use ir::*;
pub use lower::{lower_module, MirError, MResult};
