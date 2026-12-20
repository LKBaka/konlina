//! Konlina 编译器前端：词法分析（lexer）、语法分析（parser，含多错误恢复）、
//! 模块系统（`module`：文件加载、可见性、`use` 解析）。
//!
//! # 快速开始
//!
//! ```
//! use konlina_syntax::{lexer::Lexer, parser::Parser};
//!
//! let src = "fn main() -> i32 { let x = 1 + 2; return x; }";
//! let tokens = Lexer::new(src).tokenize().unwrap();
//! let program = Parser::new(tokens).parse_program().unwrap();
//! assert_eq!(program.items.len(), 1);
//! ```

pub mod ast;
pub mod lexer;
pub mod module;
pub mod parser;
pub mod token;

pub use ast::{Expr, Item, Pattern, Program, Stmt, Type};
pub use lexer::{LexError, Lexer};
pub use module::{
    load_program, load_program_with_config, load_std_module, tokens_need_std, LoaderConfig,
    ModuleError, ModuleTable, ResolveOutcome,
};
pub use parser::{ParseError, Parser};
pub use token::{Span, Token, TokenKind};

/// 一次性完成词法 + 语法分析。
pub fn parse(src: &str) -> Result<Program, FrontError> {
    let tokens = Lexer::new(src).tokenize().map_err(FrontError::Lex)?;
    Parser::new(tokens).parse_program().map_err(FrontError::Parse)
}

/// 容错解析：收集同一个文件里的多个语法错误（词法错误仍为致命错误）。
pub fn parse_with_recovery(src: &str) -> Result<(Program, Vec<ParseError>), LexError> {
    let tokens = Lexer::new(src).tokenize()?;
    Ok(Parser::new(tokens).parse_program_recovering())
}

/// 前端错误：词法错误或语法错误。
#[derive(Debug, Clone, PartialEq)]
pub enum FrontError {
    Lex(LexError),
    Parse(ParseError),
}

impl std::fmt::Display for FrontError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            FrontError::Lex(e) => write!(f, "lex error at {}: {}", e.span, e.message),
            FrontError::Parse(e) => write!(f, "parse error at {}: {}", e.span, e.message),
        }
    }
}

impl std::error::Error for FrontError {}
