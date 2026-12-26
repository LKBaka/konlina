//! 中缀运算符优先级表。
//!
//! 这里只描述「运算符 -> 绑定力 + 解析函数」的映射，不含解析逻辑：
//! - 解析函数在 `infix.rs`
//! - 前缀分派表在 `parser.rs::new()`
//!
//! 用 HashMap 而不是数组索引：增删运算符只改这一处，维护优先。
//! 数值越大结合越紧；`lbp == rbp` 为右结合，`rbp = lbp + 1` 为左结合。

use std::collections::HashMap;

use super::{PResult, Parser};
use crate::ast::Expr;
use crate::token::TokenKind;

/// 一元 / await 等前缀运算符的绑定力。
pub(crate) const BP_UNARY: u8 = 95;

pub(crate) type InfixFn = fn(&mut Parser, Expr) -> PResult<Expr>;

/// 中缀条目：左绑定力、右绑定力、解析函数。
#[derive(Clone, Copy)]
pub(crate) struct InfixEntry {
    pub(crate) lbp: u8,
    pub(crate) rbp: u8,
    pub(crate) parse: InfixFn,
}

/// 构建全部中缀运算符的优先级表。
pub(crate) fn table() -> HashMap<TokenKind, InfixEntry> {
    use TokenKind::*;

    let bin = |lbp: u8, rbp: u8| InfixEntry {
        lbp,
        rbp,
        parse: Parser::parse_binary as InfixFn,
    };

    let mut m = HashMap::new();
    m.insert(Eq, bin(10, 10)); // 右结合
    m.insert(OrOr, bin(30, 31));
    m.insert(Pipe, bin(35, 36)); // 按位或 / or-pattern 分隔符
    m.insert(AndAnd, bin(40, 41));
    m.insert(Amp, bin(45, 46));
    m.insert(QuestionQuestion, bin(50, 50)); // 右结合：`a ?? b ?? c` = `a ?? (b ?? c)`
    for k in [EqEq, NotEq, Lt, Le, Gt, Ge] {
        m.insert(k, bin(60, 61));
    }
    m.insert(DotDot, bin(70, 71));
    m.insert(DotDotEq, bin(70, 71));
    m.insert(Plus, bin(80, 81));
    m.insert(Minus, bin(80, 81));
    for k in [Star, Slash, Percent] {
        m.insert(k, bin(90, 91));
    }
    // `as` 转换：优先级介于一元前缀（BP_UNARY=95）与乘除（90）之间，
    // 这样 `*p as i32` 解析为 `(*p) as i32` 而非 `*(p as i32)`。
    m.insert(
        As,
        InfixEntry { lbp: 92, rbp: 93, parse: Parser::parse_cast },
    );
    m
}
