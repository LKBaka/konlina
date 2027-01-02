//! Konlina 语法分析器。
//!
//! - 顶层 / 语句 / 模式：递归下降
//! - 表达式：Pratt，前缀 / 中缀解析函数以 `TokenKind` 为键存进 HashMap 分派表，
//!   维护优先；中缀优先级表单独放在 `precedence.rs`。
//! - 结构体字面量在 `if` / `while` / `match` 条件位置禁用，避免与语句块歧义

mod infix;
mod literal;
mod precedence;
mod prefix;

use std::collections::HashMap;

use crate::ast::*;
use crate::token::{Span, Token, TokenKind};
use literal::{decode_char, decode_float, decode_int, decode_str};
use precedence::{BP_UNARY, InfixEntry};

#[derive(Debug, Clone, PartialEq)]
pub struct ParseError {
    pub message: String,
    pub span: Span,
}

pub type PResult<T> = std::result::Result<T, ParseError>;

type PrefixFn = fn(&mut Parser) -> PResult<Expr>;

pub struct Parser {
    tokens: Vec<Token>,
    pos: usize,
    allow_struct_lit: bool,
    prefix: HashMap<TokenKind, PrefixFn>,
    infix: HashMap<TokenKind, InfixEntry>,
    /// 恢复模式：收集错误并同步到下一项/下一语句，而不是遇到首个错误即停。
    recover: bool,
    errors: Vec<ParseError>,
}

impl Parser {
    pub fn new(tokens: Vec<Token>) -> Self {
        use TokenKind::*;

        // 前缀：每种 token 对应一个独立小函数
        let mut prefix: HashMap<TokenKind, PrefixFn> = HashMap::new();
        prefix.insert(Int, Self::parse_int_lit);
        prefix.insert(Float, Self::parse_float_lit);
        prefix.insert(Str, Self::parse_str_lit);
        prefix.insert(Char, Self::parse_char_lit);
        prefix.insert(True, Self::parse_bool_lit);
        prefix.insert(False, Self::parse_bool_lit);
        prefix.insert(Ident, Self::parse_path);
        prefix.insert(SelfKw, Self::parse_path);
        prefix.insert(SelfType, Self::parse_path);
        prefix.insert(Minus, Self::parse_unary);
        prefix.insert(Bang, Self::parse_unary);
        prefix.insert(Amp, Self::parse_unary);
        prefix.insert(Star, Self::parse_unary);
        prefix.insert(Question, Self::parse_unary);
        prefix.insert(Await, Self::parse_await);
        prefix.insert(LParen, Self::parse_group);
        prefix.insert(LBracket, Self::parse_array);
        prefix.insert(LBrace, Self::parse_block_expr);
        prefix.insert(If, Self::parse_if_expr);
        prefix.insert(Match, Self::parse_match_expr);
        prefix.insert(Loop, Self::parse_loop_expr);
        prefix.insert(While, Self::parse_while_expr);
        prefix.insert(For, Self::parse_for_expr);
        prefix.insert(Return, Self::parse_return_expr);
        prefix.insert(Break, Self::parse_break_expr);
        prefix.insert(Continue, Self::parse_continue_expr);
        prefix.insert(Pipe, Self::parse_closure);
        prefix.insert(OrOr, Self::parse_closure);

        Self {
            tokens,
            pos: 0,
            allow_struct_lit: true,
            prefix,
            infix: precedence::table(),
            recover: false,
            errors: Vec::new(),
        }
    }

    // ------------------------------------------------------------------
    // 游标工具
    // ------------------------------------------------------------------

    fn cur(&self) -> &Token {
        &self.tokens[self.pos]
    }

    fn check(&self, k: TokenKind) -> bool {
        self.cur().kind == k
    }

    fn advance(&mut self) -> Token {
        let t = self.tokens[self.pos].clone();
        if self.pos + 1 < self.tokens.len() {
            self.pos += 1;
        }
        t
    }

    fn eat(&mut self, k: TokenKind) -> bool {
        if self.check(k) {
            self.advance();
            true
        } else {
            false
        }
    }

    fn expect(&mut self, k: TokenKind) -> PResult<Token> {
        if self.check(k) {
            Ok(self.advance())
        } else {
            self.err(format!("expected {:?}, found {:?}", k, self.cur().kind))
        }
    }

    /// 字段名：标识符，或元组下标（`.0`、`.1`）。
    /// 注意 `t.0.1` 会被词法切成 `t` `.` `0.1`（Float），这里拆成两段下标。
    fn parse_field_names(&mut self) -> PResult<Vec<String>> {
        if self.check(TokenKind::Float) {
            let lex = self.cur().lexeme.clone();
            if let Some((a, b)) = lex.split_once('.') {
                let ok = !a.is_empty()
                    && !b.is_empty()
                    && a.bytes().all(|c| c.is_ascii_digit())
                    && b.bytes().all(|c| c.is_ascii_digit());
                if ok {
                    self.advance();
                    return Ok(vec![a.to_string(), b.to_string()]);
                }
            }
        }
        if self.check(TokenKind::Int) {
            return Ok(vec![self.advance().lexeme]);
        }
        Ok(vec![self.expect_ident()?])
    }

    fn expect_ident(&mut self) -> PResult<String> {
        if self.check(TokenKind::Ident) {
            Ok(self.advance().lexeme)
        } else {
            self.err(format!("expected identifier, found {:?}", self.cur().kind))
        }
    }

    fn err<T>(&self, msg: impl Into<String>) -> PResult<T> {
        Err(ParseError { message: msg.into(), span: self.cur().span })
    }

    fn prev_span(&self) -> Span {
        self.tokens[self.pos.saturating_sub(1)].span
    }

    fn expr_start(&self) -> bool {
        !matches!(
            self.cur().kind,
            TokenKind::Semicolon
                | TokenKind::RBrace
                | TokenKind::RParen
                | TokenKind::RBracket
                | TokenKind::Comma
                | TokenKind::Eof
                | TokenKind::FatArrow
        )
    }

    /// 在禁止结构体字面量的上下文（if/while/match 条件）中解析表达式。
    fn parse_no_struct_expr(&mut self) -> PResult<Expr> {
        let old = self.allow_struct_lit;
        self.allow_struct_lit = false;
        let result = self.parse_expr(0);
        self.allow_struct_lit = old;
        result
    }

    /// 分隔上下文（括号组、参数列表、数组、索引）里解析表达式：恢复允许结构体字面量。
    /// 限制只在非分隔符链上传播（与 Rust 的 NO_STRUCT_LITERAL 一致），
    /// 否则 `match m.get(P { x: 1 }) { ... }` 会因条件里置 false 而报错。
    fn parse_struct_expr(&mut self) -> PResult<Expr> {
        let old = self.allow_struct_lit;
        self.allow_struct_lit = true;
        let result = self.parse_expr(0);
        self.allow_struct_lit = old;
        result
    }

    /// 在允许结构体字面量的状态下执行解析闭包（块体、match 分支等）。
    fn with_struct_lit<T>(&mut self, f: impl FnOnce(&mut Self) -> PResult<T>) -> PResult<T> {
        let old = self.allow_struct_lit;
        self.allow_struct_lit = true;
        let result = f(self);
        self.allow_struct_lit = old;
        result
    }

    // ==================================================================
    // 程序与顶层项
    // ==================================================================

    pub fn parse_program(&mut self) -> PResult<Program> {
        let prev = self.recover;
        self.recover = false;
        self.errors.clear();
        let result = self.parse_program_loop();
        self.recover = prev;
        result
    }

    fn parse_program_loop(&mut self) -> PResult<Program> {
        let start = self.cur().span;
        let mut items = Vec::new();
        while !self.check(TokenKind::Eof) {
            if self.eat(TokenKind::Semicolon) {
                continue;
            }
            let before = self.pos;
            match self.parse_item() {
                Ok(item) => items.push(item),
                Err(e) => {
                    if !self.recover {
                        return Err(e);
                    }
                    self.errors.push(e);
                    self.recover_item();
                    if self.pos == before && !self.check(TokenKind::Eof) {
                        self.advance();
                    }
                }
            }
        }
        Ok(Program { items, span: Span::join(start, self.prev_span()) })
    }

    /// 容错解析：遇到错误时同步到下一项 / 下一语句后继续，返回已解析部分与全部错误。
    pub fn parse_program_recovering(&mut self) -> (Program, Vec<ParseError>) {
        self.recover = true;
        self.errors.clear();
        let result = self.parse_program_loop();
        self.recover = false;
        let errors = std::mem::take(&mut self.errors);
        let program = match result {
            Ok(p) => p,
            Err(e) => {
                // 理论上 recover 分支不会让错误逃逸出来；兜底也收集起来。
                let mut all = errors;
                all.push(e);
                let span = Span::join(self.cur().span, self.prev_span());
                return (Program { items: Vec::new(), span }, all);
            }
        };
        (program, errors)
    }

    /// 顶层项同步：跳过直到花括号深度为 0 且位于下一个项起始关键字。
    fn recover_item(&mut self) {
        let mut depth: i32 = 0;
        while !self.check(TokenKind::Eof) {
            let k = self.cur().kind;
            match k {
                TokenKind::LBrace => depth += 1,
                TokenKind::RBrace => {
                    if depth > 0 {
                        depth -= 1;
                    } else {
                        // 多余的右花括号：跳过它（可能是外层块恢复场景）
                        self.advance();
                        continue;
                    }
                }
                _ => {}
            }
            if depth == 0 && is_item_starter(k) {
                return;
            }
            if depth == 0 && k == TokenKind::RBrace {
                return;
            }
            self.advance();
        }
    }

    /// 块内语句同步：跳过直到同层的 `;`（消费）或 `}`（不消费）或 EOF。
    fn recover_stmt(&mut self) {
        let mut depth: i32 = 0;
        while !self.check(TokenKind::Eof) {
            match self.cur().kind {
                TokenKind::LBrace => {
                    depth += 1;
                    self.advance();
                }
                TokenKind::RBrace => {
                    if depth == 0 {
                        return;
                    }
                    depth -= 1;
                    self.advance();
                }
                TokenKind::Semicolon if depth == 0 => {
                    self.advance();
                    return;
                }
                TokenKind::Semicolon => {
                    self.advance();
                }
                _ => {
                    self.advance();
                }
            }
        }
    }

    fn parse_item(&mut self) -> PResult<Item> {
        let is_pub = self.eat(TokenKind::Pub);
        // 容忍 `pub(crate)` / `pub(super)`
        if is_pub && self.eat(TokenKind::LParen) {
            while !self.check(TokenKind::RParen) && !self.check(TokenKind::Eof) {
                self.advance();
            }
            self.expect(TokenKind::RParen)?;
        }

        let item = if self.check(TokenKind::Fn) {
            Item::Function(self.parse_function(is_pub)?)
        } else if self.check(TokenKind::Struct) {
            Item::Struct(self.parse_struct(is_pub)?)
        } else if self.check(TokenKind::Enum) {
            Item::Enum(self.parse_enum(is_pub)?)
        } else if self.check(TokenKind::Impl) {
            Item::Impl(self.parse_impl(is_pub)?)
        } else if self.check(TokenKind::Use) {
            Item::Use(self.parse_use(is_pub)?)
        } else if self.check(TokenKind::Type) {
            Item::TypeAlias(self.parse_type_alias(is_pub)?)
        } else if self.check(TokenKind::Const) || self.check(TokenKind::Static) {
            Item::Const(self.parse_const(is_pub)?)
        } else if self.check(TokenKind::Mod) {
            Item::Mod(self.parse_mod(is_pub)?)
        } else if self.check(TokenKind::Trait) {
            Item::Trait(self.parse_trait(is_pub)?)
        } else if self.check(TokenKind::Extern) {
            Item::Extern(self.parse_extern(is_pub)?)
        } else {
            return self.err(format!("expected item, found {:?}", self.cur().kind));
        };
        Ok(item)
    }

    /// `mod name;`（外部文件）或 `mod name { items }`（内联模块）。
    fn parse_mod(&mut self, is_pub: bool) -> PResult<ModDecl> {
        let start = self.expect(TokenKind::Mod)?.span;
        let name = self.expect_ident()?;
        if self.eat(TokenKind::Semicolon) {
            return Ok(ModDecl {
                name,
                items: Vec::new(),
                is_pub,
                external: true,
                span: Span::join(start, self.prev_span()),
            });
        }
        self.expect(TokenKind::LBrace)?;
        let mut items = Vec::new();
        while !self.check(TokenKind::RBrace) && !self.check(TokenKind::Eof) {
            if self.eat(TokenKind::Semicolon) {
                continue;
            }
            let before = self.pos;
            match self.parse_item() {
                Ok(item) => items.push(item),
                Err(e) => {
                    if !self.recover {
                        return Err(e);
                    }
                    self.errors.push(e);
                    self.recover_item();
                    if self.pos == before && !self.check(TokenKind::RBrace) && !self.check(TokenKind::Eof) {
                        self.advance();
                    }
                }
            }
        }
        let end = self.expect(TokenKind::RBrace)?.span;
        Ok(ModDecl { name, items, is_pub, external: false, span: Span::join(start, end) })
    }

    /// `extern "C" { fn name(args) -> ret; ... }` 或 `extern "C" fn name(...) -> ret;`
    fn parse_extern(&mut self, is_pub: bool) -> PResult<ExternBlock> {
        let start = self.expect(TokenKind::Extern)?.span;
        let abi_tok = self.cur().clone();
        let abi = if abi_tok.kind == TokenKind::Str {
            self.advance();
            decode_str(&abi_tok.lexeme, abi_tok.span)?
        } else {
            return self.err("`extern` 后需要 ABI 字符串，例如 `extern \"C\"`");
        };

        let mut functions = Vec::new();
        if self.eat(TokenKind::LBrace) {
            while !self.check(TokenKind::RBrace) && !self.check(TokenKind::Eof) {
                if self.eat(TokenKind::Semicolon) {
                    continue;
                }
                let fs = self.cur().span;
                self.eat(TokenKind::Pub);
                self.expect(TokenKind::Fn)?;
                let name = self.expect_ident()?;
                let params = self.parse_param_list()?;
                let ret = if self.eat(TokenKind::Arrow) {
                    Some(self.parse_type()?)
                } else {
                    None
                };
                self.expect(TokenKind::Semicolon)?;
                functions.push(ExternFn {
                    name,
                    params,
                    ret,
                    span: Span::join(fs, self.prev_span()),
                });
            }
            let end = self.expect(TokenKind::RBrace)?.span;
            Ok(ExternBlock {
                abi,
                functions,
                is_pub,
                span: Span::join(start, end),
            })
        } else if self.check(TokenKind::Fn) {
            let fs = self.cur().span;
            self.advance();
            let name = self.expect_ident()?;
            let params = self.parse_param_list()?;
            let ret = if self.eat(TokenKind::Arrow) {
                Some(self.parse_type()?)
            } else {
                None
            };
            self.expect(TokenKind::Semicolon)?;
            let end = self.prev_span();
            functions.push(ExternFn {
                name,
                params,
                ret,
                span: Span::join(fs, end),
            });
            Ok(ExternBlock {
                abi,
                functions,
                is_pub,
                span: Span::join(start, end),
            })
        } else {
            self.err("`extern \"C\"` 后需要 `{ ... }` 或 `fn ...;`")
        }
    }

    /// `trait Name<...> [: Super + ...] [where ...] { type Item; fn m(...) -> R; ... }`
    fn parse_trait(&mut self, is_pub: bool) -> PResult<TraitDef> {
        let start = self.expect(TokenKind::Trait)?.span;
        let name = self.expect_ident()?;
        let mut generics = self.parse_generics()?;
        self.parse_where_clause(&mut generics)?;
        let mut supertraits = Vec::new();
        if self.eat(TokenKind::Colon) {
            loop {
                supertraits.push(self.parse_type()?);
                if !self.eat(TokenKind::Plus) {
                    break;
                }
            }
        }
        // 标准位置：超 trait 之后的 `where` 子句
        self.parse_where_clause(&mut generics)?;
        self.expect(TokenKind::LBrace)?;
        let mut assoc_types = Vec::new();
        let mut methods = Vec::new();
        while !self.check(TokenKind::RBrace) && !self.check(TokenKind::Eof) {
            if self.eat(TokenKind::Semicolon) {
                continue;
            }
            if self.check(TokenKind::Type) {
                let ts = self.advance().span;
                let tname = self.expect_ident()?;
                let mut bounds = Vec::new();
                if self.eat(TokenKind::Colon) {
                    loop {
                        bounds.push(self.parse_type()?);
                        if !self.eat(TokenKind::Plus) {
                            break;
                        }
                    }
                }
                let default = if self.eat(TokenKind::Eq) {
                    Some(self.parse_type()?)
                } else {
                    None
                };
                self.eat(TokenKind::Semicolon);
                assoc_types.push(AssocTypeDecl {
                    name: tname,
                    bounds,
                    default,
                    span: Span::join(ts, self.prev_span()),
                });
                continue;
            }
            self.eat(TokenKind::Pub);
            let ms = self.expect(TokenKind::Fn)?.span;
            let mname = self.expect_ident()?;
            let mut mgenerics = self.parse_generics()?;
            let params = self.parse_param_list()?;
            let ret = if self.eat(TokenKind::Arrow) {
                Some(self.parse_type()?)
            } else {
                None
            };
            let mut mself_bounds = Vec::new();
            self.parse_method_where_clause(&mut mgenerics, &mut mself_bounds)?;
            let body = if self.check(TokenKind::LBrace) {
                Some(self.parse_block()?)
            } else {
                self.expect(TokenKind::Semicolon)?;
                None
            };
            methods.push(TraitMethod {
                name: mname,
                generics: mgenerics,
                params,
                ret,
                self_bounds: mself_bounds,
                body,
                span: Span::join(ms, self.prev_span()),
            });
        }
        let end = self.expect(TokenKind::RBrace)?.span;
        Ok(TraitDef {
            name,
            generics,
            supertraits,
            assoc_types,
            methods,
            is_pub,
            span: Span::join(start, end),
        })
    }

    fn parse_function(&mut self, is_pub: bool) -> PResult<Function> {
        let start = self.expect(TokenKind::Fn)?.span;
        let name = self.expect_ident()?;
        let mut generics = self.parse_generics()?;
        self.parse_where_clause(&mut generics)?;
        let params = self.parse_param_list()?;
        let ret = if self.eat(TokenKind::Arrow) {
            Some(self.parse_type()?)
        } else {
            None
        };
        // 标准位置：返回类型之后的 `where` 子句
        self.parse_where_clause(&mut generics)?;
        let body = self.parse_block()?;
        let end = body.span;
        Ok(Function {
            name,
            generics,
            params,
            ret,
            body,
            is_pub,
            span: Span::join(start, end),
        })
    }

    fn parse_struct(&mut self, is_pub: bool) -> PResult<StructDef> {
        let start = self.expect(TokenKind::Struct)?.span;
        let name = self.expect_ident()?;
        let mut generics = self.parse_generics()?;
        self.parse_where_clause(&mut generics)?;
        self.expect(TokenKind::LBrace)?;
        let fields = self.parse_fields()?;
        let end = self.expect(TokenKind::RBrace)?.span;
        self.eat(TokenKind::Semicolon);
        Ok(StructDef { name, generics, fields, is_pub, span: Span::join(start, end) })
    }

    fn parse_enum(&mut self, is_pub: bool) -> PResult<EnumDef> {
        let start = self.expect(TokenKind::Enum)?.span;
        let name = self.expect_ident()?;
        let mut generics = self.parse_generics()?;
        self.parse_where_clause(&mut generics)?;
        self.expect(TokenKind::LBrace)?;
        let mut variants = Vec::new();

        while !self.check(TokenKind::RBrace) && !self.check(TokenKind::Eof) {
            let vs = self.cur().span;
            let vname = self.expect_ident()?;

            if self.check(TokenKind::LBrace) {
                self.advance();
                let fields = self.parse_fields()?;
                self.expect(TokenKind::RBrace)?;
                variants.push(Variant::Struct {
                    name: vname,
                    fields,
                    span: Span::join(vs, self.prev_span()),
                });
            } else if self.eat(TokenKind::LParen) {
                let mut fields = Vec::new();
                while !self.check(TokenKind::RParen) {
                    fields.push(self.parse_type()?);
                    if !self.eat(TokenKind::Comma) {
                        break;
                    }
                }
                self.expect(TokenKind::RParen)?;
                variants.push(Variant::Tuple {
                    name: vname,
                    fields,
                    span: Span::join(vs, self.prev_span()),
                });
            } else {
                variants.push(Variant::Unit { name: vname, span: vs });
            }

            if !self.eat(TokenKind::Comma) {
                break;
            }
        }

        let end = self.expect(TokenKind::RBrace)?.span;
        Ok(EnumDef { name, generics, variants, is_pub, span: Span::join(start, end) })
    }

    fn parse_impl(&mut self, is_pub: bool) -> PResult<ImplDef> {
        let start = self.expect(TokenKind::Impl)?.span;
        let mut generics = self.parse_generics()?;
        self.parse_where_clause(&mut generics)?;
        let first = self.parse_type()?;
        let (trait_path, target) = if self.eat(TokenKind::For) {
            (Some(first), self.parse_type()?)
        } else {
            (None, first)
        };
        // 标准位置：目标类型之后的 `where` 子句
        self.parse_where_clause(&mut generics)?;

        self.expect(TokenKind::LBrace)?;
        let mut assoc_types = Vec::new();
        let mut methods = Vec::new();
        while !self.check(TokenKind::RBrace) && !self.check(TokenKind::Eof) {
            if self.eat(TokenKind::Semicolon) {
                continue;
            }
            if self.check(TokenKind::Type) {
                let ts = self.advance().span;
                let tname = self.expect_ident()?;
                self.expect(TokenKind::Eq)?;
                let ty = self.parse_type()?;
                self.eat(TokenKind::Semicolon);
                assoc_types.push((tname, ty, Span::join(ts, self.prev_span())));
                continue;
            }
            self.eat(TokenKind::Pub);
            methods.push(self.parse_function(false)?);
        }
        let end = self.expect(TokenKind::RBrace)?.span;
        Ok(ImplDef {
            generics,
            trait_path,
            target,
            assoc_types,
            methods,
            is_pub,
            span: Span::join(start, end),
        })
    }

    /// `use a::b::c;` / `use a::b as c;` / `use a::b::{c, d as e};` / `use a::b::*;`
    fn parse_use(&mut self, is_pub: bool) -> PResult<UseDecl> {
        let start = self.expect(TokenKind::Use)?.span;
        let mut path: Vec<String> = Vec::new();
        let mut items: Vec<UseItem> = Vec::new();

        // 根限定前缀本身不是路径段语义，保留在 path 中由解析器处理（crate/self/super）。
        let first_span = self.cur().span;
        let first = self.expect_ident()?;
        if first == "crate" || first == "self" || first == "super" {
            path.push(first);
        } else {
            // 暂存：若后面还有 :: 则是前缀段，否则是唯一导入项
            let mut current = first;
            let mut current_span = first_span;
            loop {
                if self.eat(TokenKind::ColonColon) {
                    if self.eat(TokenKind::LBrace) {
                        path.push(current);
                        self.parse_use_group(&mut items)?;
                        self.eat(TokenKind::Semicolon);
                        return Ok(UseDecl {
                            path,
                            items,
                            is_pub,
                            span: Span::join(start, self.prev_span()),
                        });
                    }
                    if self.eat(TokenKind::Star) {
                        path.push(current);
                        items.push(UseItem {
                            name: "*".to_string(),
                            alias: None,
                            span: Span::join(start, self.prev_span()),
                        });
                        self.eat(TokenKind::Semicolon);
                        return Ok(UseDecl {
                            path,
                            items,
                            is_pub,
                            span: Span::join(start, self.prev_span()),
                        });
                    }
                    path.push(current);
                    current_span = self.cur().span;
                    current = self.expect_ident()?;
                    continue;
                }
                if self.eat(TokenKind::As) {
                    let alias = self.expect_ident()?;
                    items.push(UseItem { name: current, alias: Some(alias), span: current_span });
                } else {
                    items.push(UseItem { name: current, alias: None, span: current_span });
                }
                break;
            }
            self.eat(TokenKind::Semicolon);
            return Ok(UseDecl {
                path,
                items,
                is_pub,
                span: Span::join(start, self.prev_span()),
            });
        }

        // crate:: / self:: / super:: 前缀路径
        while self.eat(TokenKind::ColonColon) {
            if self.eat(TokenKind::LBrace) {
                self.parse_use_group(&mut items)?;
                self.eat(TokenKind::Semicolon);
                return Ok(UseDecl {
                    path,
                    items,
                    is_pub,
                    span: Span::join(start, self.prev_span()),
                });
            }
            if self.eat(TokenKind::Star) {
                items.push(UseItem {
                    name: "*".to_string(),
                    alias: None,
                    span: Span::join(start, self.prev_span()),
                });
                self.eat(TokenKind::Semicolon);
                return Ok(UseDecl {
                    path,
                    items,
                    is_pub,
                    span: Span::join(start, self.prev_span()),
                });
            }
            let seg = self.expect_ident()?;
            if self.check(TokenKind::ColonColon) {
                path.push(seg);
                continue;
            }
            let seg_span = self.prev_span();
            if self.eat(TokenKind::As) {
                let alias = self.expect_ident()?;
                items.push(UseItem { name: seg, alias: Some(alias), span: seg_span });
            } else {
                items.push(UseItem { name: seg, alias: None, span: seg_span });
            }
            break;
        }
        if items.is_empty() {
            return self.err("invalid use declaration");
        }
        self.eat(TokenKind::Semicolon);
        Ok(UseDecl { path, items, is_pub, span: Span::join(start, self.prev_span()) })
    }

    fn parse_use_group(&mut self, items: &mut Vec<UseItem>) -> PResult<()> {
        while !self.check(TokenKind::RBrace) && !self.check(TokenKind::Eof) {
            let s = self.cur().span;
            let name = self.expect_ident()?;
            let alias = if self.eat(TokenKind::As) { Some(self.expect_ident()?) } else { None };
            items.push(UseItem { name, alias, span: s });
            if !self.eat(TokenKind::Comma) {
                break;
            }
        }
        self.expect(TokenKind::RBrace)?;
        Ok(())
    }

    fn parse_type_alias(&mut self, is_pub: bool) -> PResult<TypeAlias> {
        let start = self.expect(TokenKind::Type)?.span;
        let name = self.expect_ident()?;
        let mut generics = self.parse_generics()?;
        self.parse_where_clause(&mut generics)?;
        self.expect(TokenKind::Eq)?;
        let ty = self.parse_type()?;
        self.eat(TokenKind::Semicolon);
        Ok(TypeAlias { name, generics, ty, is_pub, span: Span::join(start, self.prev_span()) })
    }

    fn parse_const(&mut self, is_pub: bool) -> PResult<ConstDef> {
        let start = self.advance().span; // const / static
        let name = self.expect_ident()?;
        let ty = if self.eat(TokenKind::Colon) {
            Some(self.parse_type()?)
        } else {
            None
        };
        self.expect(TokenKind::Eq)?;
        let value = self.parse_expr(0)?;
        self.eat(TokenKind::Semicolon);
        Ok(ConstDef { name, ty, value, is_pub, span: Span::join(start, self.prev_span()) })
    }

    // ==================================================================
    // 声明辅助
    // ==================================================================

    /// 解析以 `name: Type` 形式出现的字段列表，不消费结束符。
    fn parse_fields(&mut self) -> PResult<Vec<Field>> {
        let mut fields = Vec::new();
        while !self.check(TokenKind::RBrace) && !self.check(TokenKind::Eof) {
            let fs = self.cur().span;
            let name = self.expect_ident()?;
            self.expect(TokenKind::Colon)?;
            let ty = self.parse_type()?;
            fields.push(Field { name, ty, span: fs });
            if !self.eat(TokenKind::Comma) {
                break;
            }
        }
        Ok(fields)
    }

    fn parse_generics(&mut self) -> PResult<Vec<GenericParam>> {
        if !self.eat(TokenKind::Lt) {
            return Ok(Vec::new());
        }
        let mut generics = Vec::new();
        while !self.check(TokenKind::Gt) && !self.check(TokenKind::Eof) {
            let gs = self.cur().span;
            let name = self.expect_ident()?;
            let mut bounds = Vec::new();
            if self.eat(TokenKind::Colon) {
                loop {
                    bounds.push(self.parse_type()?);
                    if !self.eat(TokenKind::Plus) {
                        break;
                    }
                }
            }
            generics.push(GenericParam { name, bounds, span: gs });
            if !self.eat(TokenKind::Comma) {
                break;
            }
        }
        self.expect(TokenKind::Gt)?;
        Ok(generics)
    }

    fn parse_where_clause(&mut self, generics: &mut Vec<GenericParam>) -> PResult<()> {
        if !self.eat(TokenKind::Where) {
            return Ok(());
        }
        while !self.check(TokenKind::LParen)
            && !self.check(TokenKind::LBrace)
            && !self.check(TokenKind::Semicolon)
            && !self.check(TokenKind::Eof)
        {
            let name = self.expect_ident()?;
            self.expect(TokenKind::Colon)?;
            let mut bounds = Vec::new();
            loop {
                bounds.push(self.parse_type()?);
                if !self.eat(TokenKind::Plus) {
                    break;
                }
            }
            if let Some(g) = generics.iter_mut().find(|g| g.name == name) {
                g.bounds.extend(bounds);
            }
            if !self.eat(TokenKind::Comma) {
                break;
            }
        }
        Ok(())
    }

    /// trait 方法级 `where`：`Self: Clone` 收进 `self_bounds`，其余泛型参数约束并入 `generics`。
    fn parse_method_where_clause(
        &mut self,
        generics: &mut Vec<GenericParam>,
        self_bounds: &mut Vec<Type>,
    ) -> PResult<()> {
        if !self.eat(TokenKind::Where) {
            return Ok(());
        }
        while !self.check(TokenKind::LParen)
            && !self.check(TokenKind::LBrace)
            && !self.check(TokenKind::Semicolon)
            && !self.check(TokenKind::Eof)
        {
            let name = if self.check(TokenKind::SelfType) || self.check(TokenKind::SelfKw) {
                self.advance().lexeme
            } else {
                self.expect_ident()?
            };
            self.expect(TokenKind::Colon)?;
            let mut bounds = Vec::new();
            loop {
                bounds.push(self.parse_type()?);
                if !self.eat(TokenKind::Plus) {
                    break;
                }
            }
            if name == "Self" {
                self_bounds.extend(bounds);
            } else if let Some(g) = generics.iter_mut().find(|g| g.name == name) {
                g.bounds.extend(bounds);
            }
            if !self.eat(TokenKind::Comma) {
                break;
            }
        }
        Ok(())
    }

    fn parse_param_list(&mut self) -> PResult<Vec<Param>> {
        self.expect(TokenKind::LParen)?;
        let mut params = Vec::new();
        while !self.check(TokenKind::RParen) && !self.check(TokenKind::Eof) {
            let ps = self.cur().span;
            let is_ref = self.eat(TokenKind::Amp);
            self.eat(TokenKind::Mut); // 首版容忍 `mut`，语义上 &T 已默认可变

            let name = if self.check(TokenKind::SelfKw) || self.check(TokenKind::SelfType) {
                self.advance().lexeme
            } else {
                self.expect_ident()?
            };

            let ty = if self.eat(TokenKind::Colon) {
                let t = self.parse_type()?;
                if is_ref {
                    Type::Ref { inner: Box::new(t), span: ps }
                } else {
                    t
                }
            } else if is_ref {
                Type::Ref {
                    inner: Box::new(Type::Named {
                        path: vec!["Self".to_string()],
                        args: Vec::new(),
                        span: ps,
                    }),
                    span: ps,
                }
            } else if name == "self" {
                // `self` 接收者：等价于 `self: Self`
                Type::Named { path: vec!["Self".to_string()], args: Vec::new(), span: ps }
            } else {
                return self.err("expected `:` in parameter");
            };

            params.push(Param { name, ty, span: ps });
            if !self.eat(TokenKind::Comma) {
                break;
            }
        }
        self.expect(TokenKind::RParen)?;
        Ok(params)
    }

    // ==================================================================
    // 类型
    // ==================================================================

    fn parse_type(&mut self) -> PResult<Type> {
        let start = self.cur().span;

        if self.eat(TokenKind::Amp) {
            self.eat(TokenKind::Mut); // 容忍 `&mut`，按 `&T` 处理
            let inner = self.parse_type()?;
            return Ok(Type::Ref { inner: Box::new(inner), span: Span::join(start, self.prev_span()) });
        }

        if self.eat(TokenKind::Star) {
            let mutable = if self.eat(TokenKind::Mut) {
                true
            } else if self.eat(TokenKind::Const) {
                false
            } else {
                // 裸 `*T` 按可变指针处理（等价 `*mut T`）
                true
            };
            let inner = self.parse_type()?;
            return Ok(Type::Ptr {
                mutable,
                inner: Box::new(inner),
                span: Span::join(start, self.prev_span()),
            });
        }

        if self.eat(TokenKind::Bang) {
            return Ok(Type::Never { span: start });
        }

        if self.eat(TokenKind::Underscore) {
            return Ok(Type::Infer { span: start });
        }

        let mut base = if self.check(TokenKind::LParen) {
            self.advance();
            if self.eat(TokenKind::RParen) {
                Type::Tuple { elems: Vec::new(), span: Span::join(start, self.prev_span()) }
            } else {
                let first = self.parse_type()?;
                let had_comma = self.eat(TokenKind::Comma);
                let mut elems = vec![first];
                if had_comma {
                    while !self.check(TokenKind::RParen) && !self.check(TokenKind::Eof) {
                        elems.push(self.parse_type()?);
                        if !self.eat(TokenKind::Comma) {
                            break;
                        }
                    }
                }
                let end = self.expect(TokenKind::RParen)?.span;
                if had_comma {
                    Type::Tuple { elems, span: Span::join(start, end) }
                } else {
                    elems.pop().unwrap()
                }
            }
        } else if self.check(TokenKind::LBracket) {
            self.advance();
            let inner = self.parse_type()?;
            if self.eat(TokenKind::Semicolon) {
                let len = self.parse_expr(0)?;
                let end = self.expect(TokenKind::RBracket)?.span;
                Type::Array { inner: Box::new(inner), len: Box::new(len), span: Span::join(start, end) }
            } else {
                let end = self.expect(TokenKind::RBracket)?.span;
                Type::Slice { inner: Box::new(inner), span: Span::join(start, end) }
            }
        } else if self.check(TokenKind::Fn) {
            self.advance();
            let params = self.parse_type_list()?;
            let ret = if self.eat(TokenKind::Arrow) {
                self.parse_type()?
            } else {
                Type::Tuple { elems: Vec::new(), span: self.prev_span() }
            };
            Type::Fn { params, ret: Box::new(ret), span: Span::join(start, self.prev_span()) }
        } else if self.check(TokenKind::Ident) && self.cur().lexeme == "dyn" {
            // `dyn Trait` / `dyn mod::Trait` / `dyn Trait<Item = i32, ...>`：trait 对象类型。
            self.advance();
            let first = self.expect_ident()?;
            let mut path = vec![first];
            while self.eat(TokenKind::ColonColon) {
                path.push(self.expect_ident()?);
            }
            let mut bindings = Vec::new();
            if self.eat(TokenKind::Lt) {
                if !self.check(TokenKind::Gt) {
                    loop {
                        let name = self.expect_ident()?;
                        if !self.eat(TokenKind::Eq) {
                            return self.err("`dyn Trait` 的泛型实参需写成 `关联类型 = 类型`");
                        }
                        let ty = self.parse_type()?;
                        bindings.push((name, ty));
                        if !self.eat(TokenKind::Comma) || self.check(TokenKind::Gt) {
                            break;
                        }
                    }
                }
                self.expect(TokenKind::Gt)?;
            }
            Type::DynTrait { path, bindings, span: Span::join(start, self.prev_span()) }
        } else {
            let first = if self.check(TokenKind::SelfType) || self.check(TokenKind::SelfKw) {
                self.advance().lexeme
            } else {
                self.expect_ident()?
            };
            let mut path = vec![first];
            while self.eat(TokenKind::ColonColon) {
                path.push(self.expect_ident()?);
            }
            let args = self.parse_type_args()?;
            Type::Named { path, args, span: Span::join(start, self.prev_span()) }
        };

        if self.eat(TokenKind::Question) {
            base = Type::Nullable { inner: Box::new(base), span: Span::join(start, self.prev_span()) };
        }
        Ok(base)
    }

    fn parse_type_args(&mut self) -> PResult<Vec<Type>> {
        if !self.check(TokenKind::Lt) {
            return Ok(Vec::new());
        }
        self.advance();
        let mut args = Vec::new();
        while !self.check(TokenKind::Gt) && !self.check(TokenKind::Eof) {
            args.push(self.parse_type()?);
            if !self.eat(TokenKind::Comma) {
                break;
            }
        }
        self.expect(TokenKind::Gt)?;
        Ok(args)
    }

    fn parse_type_list(&mut self) -> PResult<Vec<Type>> {
        self.expect(TokenKind::LParen)?;
        let mut out = Vec::new();
        while !self.check(TokenKind::RParen) && !self.check(TokenKind::Eof) {
            out.push(self.parse_type()?);
            if !self.eat(TokenKind::Comma) {
                break;
            }
        }
        self.expect(TokenKind::RParen)?;
        Ok(out)
    }

    // ==================================================================
    // 语句与语句块
    // ==================================================================

    fn parse_block(&mut self) -> PResult<Block> {
        self.with_struct_lit(|p| p.parse_block_body())
    }

    fn parse_block_body(&mut self) -> PResult<Block> {
        let start = self.expect(TokenKind::LBrace)?.span;
        let mut stmts = Vec::new();
        while !self.check(TokenKind::RBrace) && !self.check(TokenKind::Eof) {
            if self.eat(TokenKind::Semicolon) {
                continue;
            }
            let before = self.pos;
            match self.parse_stmt() {
                Ok(s) => stmts.push(s),
                Err(e) => {
                    if !self.recover {
                        return Err(e);
                    }
                    self.errors.push(e);
                    self.recover_stmt();
                    if self.pos == before
                        && !self.check(TokenKind::RBrace)
                        && !self.check(TokenKind::Eof)
                    {
                        self.advance();
                    }
                }
            }
        }
        let end = self.expect(TokenKind::RBrace)?.span;
        Ok(Block { stmts, span: Span::join(start, end) })
    }

    fn parse_stmt(&mut self) -> PResult<Stmt> {
        if self.check(TokenKind::Let) {
            return self.parse_let_stmt();
        }
        if matches!(
            self.cur().kind,
            TokenKind::Fn
                | TokenKind::Struct
                | TokenKind::Enum
                | TokenKind::Impl
                | TokenKind::Use
                | TokenKind::Type
                | TokenKind::Const
                | TokenKind::Static
                | TokenKind::Mod
                | TokenKind::Trait
                | TokenKind::Extern
                | TokenKind::Pub
        ) {
            return Ok(Stmt::Item(self.parse_item()?));
        }

        let expr = self.parse_expr(0)?;
        let terminated = self.eat(TokenKind::Semicolon);
        let span = if terminated { Span::join(expr.span, self.prev_span()) } else { expr.span };
        Ok(Stmt::Expr { expr, terminated, span })
    }

    fn parse_let_stmt(&mut self) -> PResult<Stmt> {
        let start = self.expect(TokenKind::Let)?.span;
        self.eat(TokenKind::Mut); // 容忍
        let name = self.expect_ident()?;
        let ty = if self.eat(TokenKind::Colon) {
            Some(self.parse_type()?)
        } else {
            None
        };
        let value = if self.eat(TokenKind::Eq) {
            Some(self.parse_expr(0)?)
        } else {
            None
        };
        self.eat(TokenKind::Semicolon);
        Ok(Stmt::Let { name, ty, value, span: Span::join(start, self.prev_span()) })
    }

    // ==================================================================
    // 表达式：Pratt + 分派表
    // ==================================================================

    fn parse_expr(&mut self, min_bp: u8) -> PResult<Expr> {
        let mut lhs = self.parse_prefix()?;
        loop {
            let kind = self.cur().kind;
            let Some(entry) = self.infix.get(&kind).copied() else { break };
            if entry.lbp < min_bp {
                break;
            }
            // 当前 token 就是运算符，中缀函数自己消费它
            lhs = (entry.parse)(self, lhs)?;
        }
        Ok(lhs)
    }

    fn parse_prefix(&mut self) -> PResult<Expr> {
        let kind = self.cur().kind;
        let Some(&f) = self.prefix.get(&kind) else {
            return self.err(format!("unexpected token {:?} in expression", kind));
        };
        let e = f(self)?;
        self.parse_postfix(e)
    }

    fn parse_postfix(&mut self, mut e: Expr) -> PResult<Expr> {
        loop {
            if self.eat(TokenKind::Question) {
                let span = Span::join(e.span, self.prev_span());
                e = Expr { kind: ExprKind::Try(Box::new(e)), span };
            } else if self.eat(TokenKind::Dot) {
                let names = self.parse_field_names()?;
                for name in names {
                    let span = Span::join(e.span, self.prev_span());
                    e = Expr { kind: ExprKind::Field { base: Box::new(e), name, safe: false }, span };
                }
            } else if self.eat(TokenKind::QuestionDot) {
                let names = self.parse_field_names()?;
                for (i, name) in names.into_iter().enumerate() {
                    let span = Span::join(e.span, self.prev_span());
                    e = Expr {
                        kind: ExprKind::Field { base: Box::new(e), name, safe: i == 0 },
                        span,
                    };
                }
            } else if self.eat(TokenKind::LParen) {
                let args = self.parse_arg_list()?;
                let span = Span::join(e.span, self.prev_span());
                e = Expr { kind: ExprKind::Call { callee: Box::new(e), args }, span };
            } else if self.eat(TokenKind::LBracket) {
                let index = self.parse_struct_expr()?;
                let end = self.expect(TokenKind::RBracket)?.span;
                let base_span = e.span;
                e = Expr {
                    kind: ExprKind::Index { base: Box::new(e), index: Box::new(index) },
                    span: Span::join(base_span, end),
                };
            } else if self.check(TokenKind::LBrace)
                && self.allow_struct_lit
                && expr_path(&e).is_some()
            {
                let path = expr_path(&e).unwrap();
                self.advance(); // {
                let mut fields = Vec::new();
                let mut spread = None;
                while !self.check(TokenKind::RBrace) && !self.check(TokenKind::Eof) {
                    if self.eat(TokenKind::DotDot) {
                        spread = Some(Box::new(self.parse_expr(0)?));
                    } else {
                        let fs = self.cur().span;
                        let name = self.expect_ident()?;
                        let value = if self.eat(TokenKind::Colon) {
                            self.parse_expr(0)?
                        } else {
                            Expr { kind: ExprKind::Ident(name.clone()), span: fs }
                        };
                        fields.push(FieldInit { name, value, span: fs });
                    }
                    if !self.eat(TokenKind::Comma) {
                        break;
                    }
                }
                let end = self.expect(TokenKind::RBrace)?.span;
                e = Expr {
                    kind: ExprKind::StructLit { path, fields, spread },
                    span: Span::join(e.span, end),
                };
            } else {
                break;
            }
        }
        Ok(e)
    }

    fn parse_path(&mut self) -> PResult<Expr> {
        let start = self.cur().span;
        let first = self.advance().lexeme;
        let mut path = vec![first];
        let mut type_args: Vec<Type> = Vec::new();
        let mut has_generic = false;
        while self.eat(TokenKind::ColonColon) {
            // turbofish：`path::<T, U>`
            if self.check(TokenKind::Lt) {
                type_args = self.parse_type_args()?;
                has_generic = true;
                break;
            }
            path.push(self.expect_ident()?);
        }
        let span = Span::join(start, self.prev_span());
        let kind = if has_generic {
            ExprKind::GenericPath { path, args: type_args }
        } else if path.len() == 1 {
            ExprKind::Ident(path.pop().unwrap())
        } else {
            ExprKind::Path(path)
        };
        Ok(Expr { kind, span })
    }

    fn parse_arg_list(&mut self) -> PResult<Vec<Expr>> {
        let mut args = Vec::new();
        while !self.check(TokenKind::RParen) && !self.check(TokenKind::Eof) {
            args.push(self.parse_struct_expr()?);
            if !self.eat(TokenKind::Comma) {
                break;
            }
        }
        self.expect(TokenKind::RParen)?;
        Ok(args)
    }

    fn parse_group(&mut self) -> PResult<Expr> {
        let start = self.expect(TokenKind::LParen)?.span;
        if self.eat(TokenKind::RParen) {
            return Ok(Expr {
                kind: ExprKind::Tuple(Vec::new()),
                span: Span::join(start, self.prev_span()),
            });
        }
        let first = self.parse_struct_expr()?;
        let had_comma = self.eat(TokenKind::Comma);
        if !had_comma {
            self.expect(TokenKind::RParen)?;
            return Ok(first);
        }
        let mut items = vec![first];
        while !self.check(TokenKind::RParen) && !self.check(TokenKind::Eof) {
            items.push(self.parse_struct_expr()?);
            if !self.eat(TokenKind::Comma) {
                break;
            }
        }
        let end = self.expect(TokenKind::RParen)?.span;
        Ok(Expr { kind: ExprKind::Tuple(items), span: Span::join(start, end) })
    }

    fn parse_array(&mut self) -> PResult<Expr> {
        let start = self.expect(TokenKind::LBracket)?.span;
        let mut items = Vec::new();
        while !self.check(TokenKind::RBracket) && !self.check(TokenKind::Eof) {
            items.push(self.parse_struct_expr()?);
            if !self.eat(TokenKind::Comma) {
                break;
            }
        }
        let end = self.expect(TokenKind::RBracket)?.span;
        Ok(Expr { kind: ExprKind::Array(items), span: Span::join(start, end) })
    }

    fn parse_block_expr(&mut self) -> PResult<Expr> {
        let b = self.parse_block()?;
        let span = b.span;
        Ok(Expr { kind: ExprKind::Block(b), span })
    }

    fn parse_closure(&mut self) -> PResult<Expr> {
        let start = self.cur().span;
        let mut params = Vec::new();

        if self.eat(TokenKind::OrOr) {
            // 空参数闭包 `|| expr`
        } else {
            self.expect(TokenKind::Pipe)?;
            while !self.check(TokenKind::Pipe) && !self.check(TokenKind::Eof) {
                let ps = self.cur().span;
                let is_ref = self.eat(TokenKind::Amp);
                self.eat(TokenKind::Mut); // 容忍 `mut`
                let name = self.expect_ident()?;
                let ty = if self.eat(TokenKind::Colon) {
                    self.parse_type()?
                } else {
                    Type::Infer { span: ps }
                };
                let ty = if is_ref {
                    Type::Ref { inner: Box::new(ty), span: ps }
                } else {
                    ty
                };
                params.push(Param { name, ty, span: ps });
                if !self.eat(TokenKind::Comma) {
                    break;
                }
            }
            self.expect(TokenKind::Pipe)?;
        }

        let body = if self.check(TokenKind::LBrace) {
            self.parse_block_expr()?
        } else {
            self.parse_expr(0)?
        };
        let span = Span::join(start, body.span);
        Ok(Expr { kind: ExprKind::Closure { params, body: Box::new(body) }, span })
    }

    // ==================================================================
    // 控制流表达式
    // ==================================================================

    fn parse_if_expr(&mut self) -> PResult<Expr> {
        let start = self.expect(TokenKind::If)?.span;

        if self.eat(TokenKind::Let) {
            let pat = self.with_struct_lit(|p| p.parse_pattern())?;
            self.expect(TokenKind::Eq)?;
            let scrutinee = self.parse_no_struct_expr()?;
            let then_branch = self.parse_block()?;
            let else_branch = self.parse_else()?;
            let span = Span::join(start, self.prev_span());
            return Ok(Expr {
                kind: ExprKind::IfLet {
                    pat,
                    expr: Box::new(scrutinee),
                    then_branch,
                    else_branch,
                },
                span,
            });
        }

        let cond = self.parse_no_struct_expr()?;
        let then_branch = self.parse_block()?;
        let else_branch = self.parse_else()?;
        let span = Span::join(start, self.prev_span());
        Ok(Expr {
            kind: ExprKind::If { cond: Box::new(cond), then_branch, else_branch },
            span,
        })
    }

    fn parse_else(&mut self) -> PResult<Option<Box<ElseBranch>>> {
        if !self.eat(TokenKind::Else) {
            return Ok(None);
        }
        if self.check(TokenKind::If) {
            let e = self.parse_if_expr()?;
            Ok(Some(Box::new(ElseBranch::If(Box::new(e)))))
        } else {
            let b = self.parse_block()?;
            Ok(Some(Box::new(ElseBranch::Block(b))))
        }
    }

    fn parse_match_expr(&mut self) -> PResult<Expr> {
        let start = self.expect(TokenKind::Match)?.span;
        let scrutinee = self.parse_no_struct_expr()?;
        self.expect(TokenKind::LBrace)?;
        // 分支体不受条件位置的结构体字面量限制（`if match x { _ => P { .. } } { }`）。
        let arms = self.with_struct_lit(|p| p.parse_match_arms())?;
        let end = self.expect(TokenKind::RBrace)?.span;
        Ok(Expr {
            kind: ExprKind::Match { scrutinee: Box::new(scrutinee), arms },
            span: Span::join(start, end),
        })
    }

    fn parse_match_arms(&mut self) -> PResult<Vec<MatchArm>> {
        let mut arms = Vec::new();
        while !self.check(TokenKind::RBrace) && !self.check(TokenKind::Eof) {
            if self.eat(TokenKind::Comma) {
                continue;
            }
            let arms_start = self.cur().span;
            let pattern = self.parse_pattern()?;
            let guard = if self.eat(TokenKind::If) {
                Some(self.parse_expr(0)?)
            } else {
                None
            };
            self.expect(TokenKind::FatArrow)?;
            let body = if self.check(TokenKind::LBrace) {
                ArmBody::Block(self.parse_block()?)
            } else {
                ArmBody::Expr(self.parse_expr(0)?)
            };
            arms.push(MatchArm {
                pattern,
                guard,
                body,
                span: Span::join(arms_start, self.prev_span()),
            });
            if !self.eat(TokenKind::Comma) {
                break;
            }
        }
        Ok(arms)
    }

    fn parse_loop_expr(&mut self) -> PResult<Expr> {
        let start = self.expect(TokenKind::Loop)?.span;
        let body = self.parse_block()?;
        let end = body.span;
        Ok(Expr { kind: ExprKind::Loop(body), span: Span::join(start, end) })
    }

    fn parse_while_expr(&mut self) -> PResult<Expr> {
        let start = self.expect(TokenKind::While)?.span;
        if self.eat(TokenKind::Let) {
            let pat = self.with_struct_lit(|p| p.parse_pattern())?;
            self.expect(TokenKind::Eq)?;
            let expr = self.parse_no_struct_expr()?;
            let body = self.parse_block()?;
            let end = body.span;
            return Ok(Expr {
                kind: ExprKind::WhileLet { pat, expr: Box::new(expr), body },
                span: Span::join(start, end),
            });
        }
        let cond = self.parse_no_struct_expr()?;
        let body = self.parse_block()?;
        let end = body.span;
        Ok(Expr {
            kind: ExprKind::While { cond: Box::new(cond), body },
            span: Span::join(start, end),
        })
    }

    fn parse_for_expr(&mut self) -> PResult<Expr> {
        let start = self.expect(TokenKind::For)?.span;
        let pat = self.with_struct_lit(|p| p.parse_pattern())?;
        self.expect(TokenKind::In)?;
        let iter = self.parse_no_struct_expr()?;
        let body = self.parse_block()?;
        let end = body.span;
        Ok(Expr {
            kind: ExprKind::For { pat, iter: Box::new(iter), body },
            span: Span::join(start, end),
        })
    }

    // ==================================================================
    // 模式
    // ==================================================================

    fn parse_pattern(&mut self) -> PResult<Pattern> {
        let mut p = self.parse_pattern_atom()?;
        while self.eat(TokenKind::Pipe) {
            let rhs = self.parse_pattern_atom()?;
            let span = Span::join(p.span, rhs.span);
            p = Pattern { kind: PatternKind::Or(vec![p, rhs]), span };
        }
        Ok(p)
    }

    fn parse_pattern_atom(&mut self) -> PResult<Pattern> {
        let start = self.cur().span;

        if self.eat(TokenKind::Amp) {
            let inner = self.parse_pattern_atom()?;
            return Ok(Pattern {
                kind: PatternKind::Ref(Box::new(inner)),
                span: Span::join(start, self.prev_span()),
            });
        }

        let tok = self.cur().clone();
        let pattern = match tok.kind {
            TokenKind::Underscore | TokenKind::DotDot => {
                self.advance();
                Pattern { kind: PatternKind::Wildcard, span: start }
            }
            TokenKind::LParen => {
                // 元组模式：`(a, b)` / `(1, x)` / `()`。
                self.advance();
                let mut elems = Vec::new();
                while !self.check(TokenKind::RParen) && !self.check(TokenKind::Eof) {
                    elems.push(self.parse_pattern()?);
                    if !self.eat(TokenKind::Comma) {
                        break;
                    }
                }
                let end = self.expect(TokenKind::RParen)?.span;
                Pattern {
                    kind: PatternKind::Tuple(elems),
                    span: Span::join(start, end),
                }
            }
            TokenKind::Int | TokenKind::Float | TokenKind::Str | TokenKind::Char => {
                self.advance();
                let lit = match tok.kind {
                    TokenKind::Int => Literal::Int(decode_int(&tok.lexeme, tok.span)?),
                    TokenKind::Float => Literal::Float(decode_float(&tok.lexeme, tok.span)?),
                    TokenKind::Str => Literal::Str(decode_str(&tok.lexeme, tok.span)?),
                    _ => Literal::Char(decode_char(&tok.lexeme, tok.span)?),
                };
                Pattern { kind: PatternKind::Literal(lit), span: start }
            }
            TokenKind::True => {
                self.advance();
                Pattern { kind: PatternKind::Literal(Literal::Bool(true)), span: start }
            }
            TokenKind::False => {
                self.advance();
                Pattern { kind: PatternKind::Literal(Literal::Bool(false)), span: start }
            }
            TokenKind::Minus => {
                self.advance();
                let num = self.cur().clone();
                let lit = match num.kind {
                    TokenKind::Int => Literal::Int(-decode_int(&num.lexeme, num.span)?),
                    TokenKind::Float => Literal::Float(-decode_float(&num.lexeme, num.span)?),
                    other => {
                        return self.err(format!("expected number after `-`, found {:?}", other))
                    }
                };
                self.advance();
                Pattern { kind: PatternKind::Literal(lit), span: Span::join(start, self.prev_span()) }
            }
            TokenKind::Ident => {
                let first = self.expect_ident()?;
                let mut path = vec![first];
                while self.eat(TokenKind::ColonColon) {
                    path.push(self.expect_ident()?);
                }

                if self.eat(TokenKind::LParen) {
                    let mut args = Vec::new();
                    while !self.check(TokenKind::RParen) && !self.check(TokenKind::Eof) {
                        args.push(self.parse_pattern()?);
                        if !self.eat(TokenKind::Comma) {
                            break;
                        }
                    }
                    self.expect(TokenKind::RParen)?;
                    Pattern {
                        kind: PatternKind::Variant { path, args },
                        span: Span::join(start, self.prev_span()),
                    }
                } else if self.check(TokenKind::LBrace) && self.allow_struct_lit {
                    self.advance();
                    let mut fields = Vec::new();
                    while !self.check(TokenKind::RBrace) && !self.check(TokenKind::Eof) {
                        let name = self.expect_ident()?;
                        let pat = if self.eat(TokenKind::Colon) {
                            self.parse_pattern()?
                        } else {
                            Pattern { kind: PatternKind::Binding(name.clone()), span: self.prev_span() }
                        };
                        fields.push((name, pat));
                        if !self.eat(TokenKind::Comma) {
                            break;
                        }
                    }
                    self.expect(TokenKind::RBrace)?;
                    Pattern {
                        kind: PatternKind::Struct { path, fields },
                        span: Span::join(start, self.prev_span()),
                    }
                } else if path.len() > 1 {
                    Pattern {
                        kind: PatternKind::Variant { path, args: Vec::new() },
                        span: Span::join(start, self.prev_span()),
                    }
                } else {
                    Pattern {
                        kind: PatternKind::Binding(path.pop().unwrap()),
                        span: Span::join(start, self.prev_span()),
                    }
                }
            }
            other => return self.err(format!("unexpected token {:?} in pattern", other)),
        };
        Ok(pattern)
    }
}

// ----------------------------------------------------------------------
// 工具
// ----------------------------------------------------------------------

fn expr_path(e: &Expr) -> Option<Vec<String>> {
    match &e.kind {
        ExprKind::Ident(s) => Some(vec![s.clone()]),
        ExprKind::Path(p) => Some(p.clone()),
        _ => None,
    }
}

/// 顶层项起始 token：同步恢复时作为安全停靠点。
fn is_item_starter(k: TokenKind) -> bool {
    matches!(
        k,
        TokenKind::Fn
            | TokenKind::Struct
            | TokenKind::Enum
            | TokenKind::Impl
            | TokenKind::Use
            | TokenKind::Type
            | TokenKind::Const
            | TokenKind::Static
            | TokenKind::Mod
            | TokenKind::Trait
            | TokenKind::Extern
            | TokenKind::Pub
    )
}
