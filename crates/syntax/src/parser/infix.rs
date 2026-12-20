//! 中缀解析：所有二元运算符共用一个小函数，运算符种类由 token 决定。

use super::{PResult, ParseError, Parser};
use crate::ast::{BinOp, Expr, ExprKind};
use crate::token::{Span, TokenKind};

impl Parser {
    pub(crate) fn parse_binary(&mut self, left: Expr) -> PResult<Expr> {
        let tok = self.cur().clone(); // 当前是运算符
        let rbp = self
            .infix
            .get(&tok.kind)
            .map(|e| e.rbp)
            .ok_or_else(|| ParseError {
                message: format!("no infix parser for {:?}", tok.kind),
                span: tok.span,
            })?;

        self.advance();
        let right = self.parse_expr(rbp)?;
        let op = bin_op(tok.kind).ok_or_else(|| ParseError {
            message: format!("{:?} is not a binary operator", tok.kind),
            span: tok.span,
        })?;
        let span = Span::join(left.span, right.span);
        Ok(Expr {
            kind: ExprKind::Binary { op, lhs: Box::new(left), rhs: Box::new(right) },
            span,
        })
    }

    /// `expr as Type`：类型转换表达式。
    pub(crate) fn parse_cast(&mut self, lhs: Expr) -> PResult<Expr> {
        self.advance(); // 当前 token 是 `as`，中缀函数自行消费
        let ty = self.parse_type()?;
        let span = Span::join(lhs.span, ty.span());
        Ok(Expr { kind: ExprKind::Cast { expr: Box::new(lhs), ty }, span })
    }
}

fn bin_op(kind: TokenKind) -> Option<BinOp> {
    Some(match kind {
        TokenKind::Eq => BinOp::Assign,
        TokenKind::OrOr => BinOp::Or,
        TokenKind::Pipe => BinOp::BitOr,
        TokenKind::AndAnd => BinOp::And,
        TokenKind::Amp => BinOp::BitAnd,
        TokenKind::QuestionQuestion => BinOp::Coalesce,
        TokenKind::EqEq => BinOp::Eq,
        TokenKind::NotEq => BinOp::Ne,
        TokenKind::Lt => BinOp::Lt,
        TokenKind::Le => BinOp::Le,
        TokenKind::Gt => BinOp::Gt,
        TokenKind::Ge => BinOp::Ge,
        TokenKind::DotDot => BinOp::Range,
        TokenKind::DotDotEq => BinOp::RangeInclusive,
        TokenKind::Plus => BinOp::Add,
        TokenKind::Minus => BinOp::Sub,
        TokenKind::Star => BinOp::Mul,
        TokenKind::Slash => BinOp::Div,
        TokenKind::Percent => BinOp::Mod,
        _ => return None,
    })
}
