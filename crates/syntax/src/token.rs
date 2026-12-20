//! Token 与源码位置定义。
//!
//! `TokenKind` 是扁平的 `Copy` 枚举，不携带任何值；
//! 字面量的原文放在 `Token.lexeme`，由 parser 按需解析。
//! 这样 token 可哈希、可做 HashMap 的键，也不会让一个枚举被 payload 撑爆。

use std::fmt;

/// 源码位置（字符偏移 + 行列，行列从 1 开始）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Span {
    pub start: usize,
    pub end: usize,
    pub line: usize,
    pub col: usize,
}

impl Span {
    pub fn new(start: usize, end: usize, line: usize, col: usize) -> Self {
        Self { start, end, line, col }
    }

    pub fn dummy() -> Self {
        Self { start: 0, end: 0, line: 0, col: 0 }
    }

    /// 合并两个 span（取前者起点、后者终点）。
    pub fn join(a: Self, b: Self) -> Self {
        Self { start: a.start, end: b.end, line: a.line, col: a.col }
    }
}

impl fmt::Display for Span {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}", self.line, self.col)
    }
}

/// 词法单元种类：纯标记，无内嵌值。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TokenKind {
    // ---------- 字面量 ----------
    Int,
    Float,
    Str,
    Char,

    // ---------- 标识符 / 关键字 ----------
    Ident,
    Fn,
    Let,
    Mut,
    Match,
    If,
    Else,
    Enum,
    Struct,
    Return,
    Use,
    Mod,
    Pub,
    Impl,
    Trait,
    Extern,
    Type,
    As,
    In,
    Loop,
    While,
    For,
    Break,
    Continue,
    True,
    False,
    SelfKw,   // self
    SelfType, // Self
    Where,
    Const,
    Static,
    Async,
    Await,

    // ---------- 运算符 ----------
    Plus,
    Minus,
    Star,
    Slash,
    Percent,
    Eq,
    EqEq,
    NotEq,
    Lt,
    Le,
    Gt,
    Ge,
    AndAnd,
    OrOr,       // ||（也用作空参数闭包）
    Bang,
    Amp,
    Pipe,       // |（按位或 / 闭包参数起止）
    Question,   // ?   Result/Option 传播
    QuestionQuestion, // ?? 空值合并
    QuestionDot,      // ?. 安全调用
    Arrow,      // ->
    FatArrow,   // =>
    Dot,
    DotDot,
    DotDotEq,
    Colon,
    ColonColon,
    At,
    Underscore,

    // ---------- 分隔符 ----------
    LParen,
    RParen,
    LBrace,
    RBrace,
    LBracket,
    RBracket,
    Semicolon,
    Comma,

    Eof,
}

impl TokenKind {
    pub const fn index(self) -> usize {
        self as usize
    }

    /// 字符串是否为 Konlina 关键字。
    pub fn keyword(s: &str) -> Option<Self> {
        Some(match s {
            "fn" => Self::Fn,
            "let" => Self::Let,
            "mut" => Self::Mut,
            "match" => Self::Match,
            "if" => Self::If,
            "else" => Self::Else,
            "enum" => Self::Enum,
            "struct" => Self::Struct,
            "return" => Self::Return,
            "use" => Self::Use,
            "mod" => Self::Mod,
            "pub" => Self::Pub,
            "impl" => Self::Impl,
            "trait" => Self::Trait,
            "extern" => Self::Extern,
            "type" => Self::Type,
            "as" => Self::As,
            "in" => Self::In,
            "loop" => Self::Loop,
            "while" => Self::While,
            "for" => Self::For,
            "break" => Self::Break,
            "continue" => Self::Continue,
            "true" => Self::True,
            "false" => Self::False,
            "self" => Self::SelfKw,
            "Self" => Self::SelfType,
            "where" => Self::Where,
            "const" => Self::Const,
            "static" => Self::Static,
            "async" => Self::Async,
            "await" => Self::Await,
            _ => return None,
        })
    }
}

/// 带位置与原文的词法单元。
#[derive(Debug, Clone, PartialEq)]
pub struct Token {
    pub kind: TokenKind,
    /// 原始词素：数字保留 `_` 与进制前缀，字符串/字符保留引号。
    pub lexeme: String,
    pub span: Span,
}

impl Token {
    pub fn new(kind: TokenKind, lexeme: String, span: Span) -> Self {
        Self { kind, lexeme, span }
    }
}
