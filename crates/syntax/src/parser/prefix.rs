//! 前缀解析函数：每个 token 一个小函数，由 `Parser::new` 注册到分派表。

use super::literal::{decode_char, decode_float, decode_int, decode_str};
use super::{BP_UNARY, PResult, Parser};
use crate::ast::{Expr, ExprKind, Literal, UnOp};
use crate::token::{Span, TokenKind};

impl Parser {
    pub(crate) fn parse_int_lit(&mut self) -> PResult<Expr> {
        let t = self.advance();
        let v = decode_int(&t.lexeme, t.span)?;
        Ok(Expr { kind: ExprKind::Literal(Literal::Int(v)), span: t.span })
    }

    pub(crate) fn parse_float_lit(&mut self) -> PResult<Expr> {
        let t = self.advance();
        let v = decode_float(&t.lexeme, t.span)?;
        Ok(Expr { kind: ExprKind::Literal(Literal::Float(v)), span: t.span })
    }

    pub(crate) fn parse_str_lit(&mut self) -> PResult<Expr> {
        let t = self.advance();
        let v = decode_str(&t.lexeme, t.span)?;
        Ok(Expr { kind: ExprKind::Literal(Literal::Str(v)), span: t.span })
    }

    pub(crate) fn parse_char_lit(&mut self) -> PResult<Expr> {
        let t = self.advance();
        let v = decode_char(&t.lexeme, t.span)?;
        Ok(Expr { kind: ExprKind::Literal(Literal::Char(v)), span: t.span })
    }

    pub(crate) fn parse_bool_lit(&mut self) -> PResult<Expr> {
        let t = self.advance();
        Ok(Expr {
            kind: ExprKind::Literal(Literal::Bool(t.kind == TokenKind::True)),
            span: t.span,
        })
    }

    pub(crate) fn parse_unary(&mut self) -> PResult<Expr> {
        let t = self.advance();
        let op = match t.kind {
            TokenKind::Minus => UnOp::Neg,
            TokenKind::Bang => UnOp::Not,
            TokenKind::Amp => UnOp::Ref,
            TokenKind::Star => UnOp::Deref,
            TokenKind::Question => UnOp::Try,
            _ => unreachable!("parse_unary registered for non-unary token"),
        };
        let inner = self.parse_expr(BP_UNARY)?;
        let span = Span::join(t.span, inner.span);
        Ok(Expr { kind: ExprKind::Unary { op, expr: Box::new(inner) }, span })
    }

    pub(crate) fn parse_await(&mut self) -> PResult<Expr> {
        let t = self.advance();
        let inner = self.parse_expr(BP_UNARY)?;
        let span = Span::join(t.span, inner.span);
        Ok(Expr { kind: ExprKind::Await(Box::new(inner)), span })
    }

    pub(crate) fn parse_return_expr(&mut self) -> PResult<Expr> {
        let start = self.advance().span;
        let value = if self.expr_start() {
            Some(Box::new(self.parse_expr(0)?))
        } else {
            None
        };
        Ok(Expr { kind: ExprKind::Return(value), span: Span::join(start, self.prev_span()) })
    }

    pub(crate) fn parse_break_expr(&mut self) -> PResult<Expr> {
        let t = self.advance();
        Ok(Expr { kind: ExprKind::Break, span: t.span })
    }

    pub(crate) fn parse_continue_expr(&mut self) -> PResult<Expr> {
        let t = self.advance();
        Ok(Expr { kind: ExprKind::Continue, span: t.span })
    }
}
