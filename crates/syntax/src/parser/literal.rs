//! 字面量解码：lexeme 是原文，这里按需解析成值。

use std::str::Chars;

use super::{PResult, ParseError};
use crate::token::Span;

fn err<T>(msg: impl Into<String>, span: Span) -> PResult<T> {
    Err(ParseError { message: msg.into(), span })
}

pub(super) fn decode_int(lexeme: &str, span: Span) -> PResult<i64> {
    let clean: String = lexeme.chars().filter(|c| *c != '_').collect();
    let (radix, digits) = if let Some(s) = clean.strip_prefix("0x").or_else(|| clean.strip_prefix("0X")) {
        (16, s)
    } else if let Some(s) = clean.strip_prefix("0b").or_else(|| clean.strip_prefix("0B")) {
        (2, s)
    } else if let Some(s) = clean.strip_prefix("0o").or_else(|| clean.strip_prefix("0O")) {
        (8, s)
    } else {
        (10, clean.as_str())
    };
    i64::from_str_radix(digits, radix)
        .map_err(|e| ParseError { message: format!("invalid integer `{}`: {}", lexeme, e), span })
}

pub(super) fn decode_float(lexeme: &str, span: Span) -> PResult<f64> {
    let clean: String = lexeme.chars().filter(|c| *c != '_').collect();
    clean
        .parse::<f64>()
        .map_err(|e| ParseError { message: format!("invalid float `{}`: {}", lexeme, e), span })
}

pub(super) fn decode_str(lexeme: &str, span: Span) -> PResult<String> {
    let inner = lexeme
        .strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .ok_or_else(|| ParseError { message: "malformed string literal".into(), span })?;

    let mut out = String::new();
    let mut chars = inner.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            if let Some(decoded) = decode_escape(&mut chars, span)? {
                out.push(decoded);
            }
        } else {
            out.push(c);
        }
    }
    Ok(out)
}

pub(super) fn decode_char(lexeme: &str, span: Span) -> PResult<char> {
    let inner = lexeme
        .strip_prefix('\'')
        .and_then(|s| s.strip_suffix('\''))
        .ok_or_else(|| ParseError { message: "malformed char literal".into(), span })?;

    let mut chars = inner.chars();
    let c = match chars.next() {
        Some('\\') => decode_escape(&mut chars, span)?.ok_or_else(|| {
            ParseError { message: "line continuation is not a char".into(), span }
        })?,
        Some(c) => c,
        None => return err("empty char literal", span),
    };
    if chars.next().is_some() {
        return err("too many characters in char literal", span);
    }
    Ok(c)
}

/// 返回 `None` 表示行继续（反斜杠 + 换行，不产生字符）。
fn decode_escape(chars: &mut Chars<'_>, span: Span) -> PResult<Option<char>> {
    let e = chars.next().ok_or_else(|| ParseError {
        message: "unterminated escape sequence".into(),
        span,
    })?;
    let c = match e {
        'n' => '\n',
        'r' => '\r',
        't' => '\t',
        '0' => '\0',
        '\\' => '\\',
        '"' => '"',
        '\'' => '\'',
        '\n' => return Ok(None),
        'x' => {
            let v = read_hex(chars, 2, span)?;
            char::from_u32(v).ok_or_else(|| ParseError {
                message: format!("invalid \\x escape U+{:X}", v),
                span,
            })?
        }
        'u' => {
            if chars.next() != Some('{') {
                return err("expected `{` after \\u", span);
            }
            let mut v = 0u32;
            let mut any = false;
            loop {
                match chars.next() {
                    Some('}') => break,
                    Some(c) => {
                        let d = c.to_digit(16).ok_or_else(|| ParseError {
                            message: format!("invalid hex digit `{}` in \\u escape", c),
                            span,
                        })?;
                        v = v.saturating_mul(16).saturating_add(d);
                        any = true;
                    }
                    None => return err("unterminated \\u escape", span),
                }
            }
            if !any {
                return err("empty \\u escape", span);
            }
            char::from_u32(v).ok_or_else(|| ParseError {
                message: format!("invalid unicode escape U+{:X}", v),
                span,
            })?
        }
        other => return err(format!("unknown escape `\\{}`", other), span),
    };
    Ok(Some(c))
}

fn read_hex(chars: &mut Chars<'_>, n: usize, span: Span) -> PResult<u32> {
    let mut v = 0u32;
    for _ in 0..n {
        let c = chars.next().ok_or_else(|| ParseError {
            message: "unterminated hex escape".into(),
            span,
        })?;
        let d = c.to_digit(16).ok_or_else(|| ParseError {
            message: format!("invalid hex digit `{}`", c),
            span,
        })?;
        v = v * 16 + d;
    }
    Ok(v)
}
