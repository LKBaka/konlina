//! Konlina 词法分析器。
//!
//! 设计要点：
//! - `TokenKind` 只标记种类，数字/字符串原文留在 `Token.lexeme`，由 parser 解析。
//! - 以 `Vec<char>` 遍历，天然支持 Unicode 标识符与字符串，行列定位准确。
//! - 多字符运算符按最长匹配：`??` / `?.` / `=>` / `..=` / `::` 等。
//! - 注释：行注释 `//`，可嵌套块注释 `/* ... */`。

use crate::token::{Span, Token, TokenKind};

#[derive(Debug, Clone, PartialEq)]
pub struct LexError {
    pub message: String,
    pub span: Span,
}

pub type LexResult<T> = std::result::Result<T, LexError>;

pub struct Lexer<'a> {
    chars: Vec<char>,
    pos: usize,
    line: usize,
    col: usize,
    _source: &'a str,
}

impl<'a> Lexer<'a> {
    pub fn new(src: &'a str) -> Self {
        Self {
            chars: src.chars().collect(),
            pos: 0,
            line: 1,
            col: 1,
            _source: src,
        }
    }

    /// 把整个源码切分为 token 序列（末尾总是带一个 `Eof`）。
    pub fn tokenize(mut self) -> LexResult<Vec<Token>> {
        let mut out = Vec::new();
        loop {
            self.skip_trivia()?;

            let start = self.pos;
            let sl = self.line;
            let sc = self.col;

            let c = match self.peek() {
                Some(c) => c,
                None => {
                    out.push(Token::new(
                        TokenKind::Eof,
                        String::new(),
                        Span::new(start, start, sl, sc),
                    ));
                    break;
                }
            };

            let kind = match c {
                '0'..='9' => self.lex_number()?,
                'a'..='z' | 'A'..='Z' | '_' => self.lex_ident_or_keyword(),
                '"' => self.lex_string()?,
                '\'' => self.lex_char()?,
                _ => self.lex_operator()?,
            };

            let end = self.pos;
            let lexeme: String = self.chars[start..end].iter().collect();
            out.push(Token::new(kind, lexeme, Span::new(start, end, sl, sc)));
        }
        Ok(out)
    }

    // ------------------------------------------------------------------
    // 游标
    // ------------------------------------------------------------------

    fn peek(&self) -> Option<char> {
        self.chars.get(self.pos).copied()
    }

    fn peek2(&self) -> Option<char> {
        self.chars.get(self.pos + 1).copied()
    }

    fn bump(&mut self) -> Option<char> {
        let c = self.peek()?;
        self.pos += 1;
        if c == '\n' {
            self.line += 1;
            self.col = 1;
        } else {
            self.col += 1;
        }
        Some(c)
    }

    fn err<T>(&self, msg: impl Into<String>) -> LexResult<T> {
        Err(LexError {
            message: msg.into(),
            span: Span::new(self.pos, self.pos, self.line, self.col),
        })
    }

    // ------------------------------------------------------------------
    // 空白与注释
    // ------------------------------------------------------------------

    fn skip_trivia(&mut self) -> LexResult<()> {
        loop {
            match (self.peek(), self.peek2()) {
                (Some(c), _) if c.is_whitespace() => {
                    self.bump();
                }
                (Some('/'), Some('/')) => {
                    while let Some(c) = self.peek() {
                        if c == '\n' {
                            break;
                        }
                        self.bump();
                    }
                }
                (Some('/'), Some('*')) => {
                    self.bump(); // /
                    self.bump(); // *
                    let mut depth = 1usize;
                    while depth > 0 {
                        match (self.peek(), self.peek2()) {
                            (Some('/'), Some('*')) => {
                                self.bump();
                                self.bump();
                                depth += 1;
                            }
                            (Some('*'), Some('/')) => {
                                self.bump();
                                self.bump();
                                depth -= 1;
                            }
                            (Some(_), _) => {
                                self.bump();
                            }
                            (None, _) => return self.err("unterminated block comment"),
                        }
                    }
                }
                _ => break,
            }
        }
        Ok(())
    }

    // ------------------------------------------------------------------
    // 数字：只分类，不解析值
    // ------------------------------------------------------------------

    fn lex_number(&mut self) -> LexResult<TokenKind> {
        if self.peek() == Some('0') {
            let radix = match self.peek2() {
                Some('x') | Some('X') => Some(16),
                Some('b') | Some('B') => Some(2),
                Some('o') | Some('O') => Some(8),
                _ => None,
            };
            if let Some(r) = radix {
                self.bump(); // 0
                self.bump(); // x/b/o
                let mut any = false;
                while let Some(c) = self.peek() {
                    if c == '_' {
                        self.bump();
                    } else if c.to_digit(r).is_some() {
                        any = true;
                        self.bump();
                    } else {
                        break;
                    }
                }
                if !any {
                    return self.err("empty number literal");
                }
                return Ok(TokenKind::Int);
            }
        }

        while matches!(self.peek(), Some(c) if c.is_ascii_digit() || c == '_') {
            self.bump();
        }

        let mut is_float = false;
        // 只有后面跟数字时才把 `.` 当作小数点，保证 `1.foo()` / `1..2` 正确切分。
        if self.peek() == Some('.')
            && self.peek2().map(|c| c.is_ascii_digit()).unwrap_or(false)
        {
            is_float = true;
            self.bump(); // .
            while matches!(self.peek(), Some(c) if c.is_ascii_digit() || c == '_') {
                self.bump();
            }
        }

        if matches!(self.peek(), Some('e') | Some('E')) {
            is_float = true;
            self.bump();
            if matches!(self.peek(), Some('+') | Some('-')) {
                self.bump();
            }
            while matches!(self.peek(), Some(c) if c.is_ascii_digit() || c == '_') {
                self.bump();
            }
        }

        Ok(if is_float { TokenKind::Float } else { TokenKind::Int })
    }

    fn lex_ident_or_keyword(&mut self) -> TokenKind {
        let mut s = String::new();
        while let Some(c) = self.peek() {
            if c.is_alphanumeric() || c == '_' {
                s.push(c);
                self.bump();
            } else {
                break;
            }
        }
        match s.as_str() {
            "_" => TokenKind::Underscore,
            _ => TokenKind::keyword(&s).unwrap_or(TokenKind::Ident),
        }
    }

    // ------------------------------------------------------------------
    // 字符串 / 字符：保留原文，转义由 parser 解码
    // ------------------------------------------------------------------

    fn lex_string(&mut self) -> LexResult<TokenKind> {
        self.bump(); // "
        loop {
            match self.bump() {
                None => return self.err("unterminated string literal"),
                Some('"') => break,
                Some('\\') => self.skip_escape()?,
                Some(_) => {}
            }
        }
        Ok(TokenKind::Str)
    }

    fn lex_char(&mut self) -> LexResult<TokenKind> {
        self.bump(); // '
        let mut content = 0usize;
        loop {
            match self.bump() {
                None => return self.err("unterminated char literal"),
                Some('\'') => break,
                Some('\\') => {
                    self.skip_escape()?;
                    content += 1;
                }
                Some('\n') => return self.err("newline in char literal"),
                Some(_) => content += 1,
            }
        }
        if content == 0 {
            return self.err("empty char literal");
        }
        Ok(TokenKind::Char)
    }

    /// 跳过反斜杠之后的转义序列，只做语法校验，不解码。
    fn skip_escape(&mut self) -> LexResult<()> {
        match self.bump() {
            Some('\n') => Ok(()), // 行继续
            Some('x') => {
                for _ in 0..2 {
                    match self.bump() {
                        Some(c) if c.is_ascii_hexdigit() => {}
                        Some(c) => return self.err(format!("invalid hex digit `{}`", c)),
                        None => return self.err("unterminated \\x escape"),
                    }
                }
                Ok(())
            }
            Some('u') => {
                if self.bump() != Some('{') {
                    return self.err("expected `{` after \\u");
                }
                let mut any = false;
                loop {
                    match self.peek() {
                        Some('}') => {
                            self.bump();
                            break;
                        }
                        Some(c) if c.is_ascii_hexdigit() => {
                            any = true;
                            self.bump();
                        }
                        Some(c) => return self.err(format!("invalid hex digit in \\u escape: `{}`", c)),
                        None => return self.err("unterminated \\u escape"),
                    }
                }
                if !any {
                    return self.err("empty \\u escape");
                }
                Ok(())
            }
            Some(_) => Ok(()),
            None => self.err("unterminated escape sequence"),
        }
    }

    // ------------------------------------------------------------------
    // 运算符与分隔符（最长匹配）
    // ------------------------------------------------------------------

    fn lex_operator(&mut self) -> LexResult<TokenKind> {
        let a = self.bump().unwrap();
        let b = self.peek();
        let c = self.peek2();

        macro_rules! two {
            ($ch:expr, $kind:expr) => {
                if b == Some($ch) {
                    self.bump();
                    return Ok($kind);
                }
            };
        }

        let kind = match a {
            '+' => TokenKind::Plus,
            '-' => {
                two!('>', TokenKind::Arrow);
                TokenKind::Minus
            }
            '*' => TokenKind::Star,
            '/' => TokenKind::Slash,
            '%' => TokenKind::Percent,
            '=' => {
                two!('=', TokenKind::EqEq);
                two!('>', TokenKind::FatArrow);
                TokenKind::Eq
            }
            '!' => {
                two!('=', TokenKind::NotEq);
                TokenKind::Bang
            }
            '<' => {
                two!('=', TokenKind::Le);
                TokenKind::Lt
            }
            '>' => {
                two!('=', TokenKind::Ge);
                TokenKind::Gt
            }
            '&' => {
                two!('&', TokenKind::AndAnd);
                TokenKind::Amp
            }
            '|' => {
                two!('|', TokenKind::OrOr);
                TokenKind::Pipe
            }
            '?' => match b {
                Some('?') => {
                    self.bump();
                    TokenKind::QuestionQuestion
                }
                Some('.') => {
                    self.bump();
                    TokenKind::QuestionDot
                }
                _ => TokenKind::Question,
            },
            ':' => {
                two!(':', TokenKind::ColonColon);
                TokenKind::Colon
            }
            '.' => {
                if b == Some('.') && c == Some('=') {
                    self.bump();
                    self.bump();
                    TokenKind::DotDotEq
                } else if b == Some('.') {
                    self.bump();
                    TokenKind::DotDot
                } else {
                    TokenKind::Dot
                }
            }
            '(' => TokenKind::LParen,
            ')' => TokenKind::RParen,
            '{' => TokenKind::LBrace,
            '}' => TokenKind::RBrace,
            '[' => TokenKind::LBracket,
            ']' => TokenKind::RBracket,
            ';' => TokenKind::Semicolon,
            ',' => TokenKind::Comma,
            '@' => TokenKind::At,
            other => return self.err(format!("unexpected character `{}`", other)),
        };
        Ok(kind)
    }
}
