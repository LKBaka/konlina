use konlina_syntax::lexer::Lexer;
use konlina_syntax::token::TokenKind;

fn kinds(src: &str) -> Vec<TokenKind> {
    Lexer::new(src)
        .tokenize()
        .unwrap()
        .into_iter()
        .map(|t| t.kind)
        .collect()
}

#[test]
fn lexes_keywords_and_identifiers() {
    let k = kinds("fn let match enum struct if else return pub impl use true false point _x");
    assert_eq!(
        k,
        vec![
            TokenKind::Fn,
            TokenKind::Let,
            TokenKind::Match,
            TokenKind::Enum,
            TokenKind::Struct,
            TokenKind::If,
            TokenKind::Else,
            TokenKind::Return,
            TokenKind::Pub,
            TokenKind::Impl,
            TokenKind::Use,
            TokenKind::True,
            TokenKind::False,
            TokenKind::Ident,
            TokenKind::Ident,
            TokenKind::Eof,
        ]
    );
}

#[test]
fn lexes_numbers_without_embedding_values() {
    let k = kinds("0 42 1_000 3.14 1e3 1.5e-2 0xFF 0b1010 0o17");
    assert_eq!(
        k,
        vec![
            TokenKind::Int,
            TokenKind::Int,
            TokenKind::Int,
            TokenKind::Float,
            TokenKind::Float,
            TokenKind::Float,
            TokenKind::Int,
            TokenKind::Int,
            TokenKind::Int,
            TokenKind::Eof,
        ]
    );

    let tokens = Lexer::new("1_000 0xFF 1.5e-2").tokenize().unwrap();
    let lexemes: Vec<&str> = tokens.iter().map(|t| t.lexeme.as_str()).collect();
    assert_eq!(lexemes, vec!["1_000", "0xFF", "1.5e-2", ""]);
}

#[test]
fn dot_is_not_swallowed_by_number() {
    let k = kinds("1.foo() 1..2 1..=3");
    assert_eq!(
        k,
        vec![
            TokenKind::Int,
            TokenKind::Dot,
            TokenKind::Ident,
            TokenKind::LParen,
            TokenKind::RParen,
            TokenKind::Int,
            TokenKind::DotDot,
            TokenKind::Int,
            TokenKind::Int,
            TokenKind::DotDotEq,
            TokenKind::Int,
            TokenKind::Eof,
        ]
    );
}

#[test]
fn lexes_strings_and_chars_as_raw_lexemes() {
    let tokens = Lexer::new(r#" "hi\n\"世界\" " '\n' 'A' '\u{1F600}' "#)
        .tokenize()
        .unwrap();
    let kinds: Vec<TokenKind> = tokens.iter().map(|t| t.kind).collect();
    assert_eq!(
        kinds,
        vec![
            TokenKind::Str,
            TokenKind::Char,
            TokenKind::Char,
            TokenKind::Char,
            TokenKind::Eof,
        ]
    );
    assert_eq!(tokens[0].lexeme, r#""hi\n\"世界\" ""#);
    assert_eq!(tokens[1].lexeme, r"'\n'");
    assert_eq!(tokens[3].lexeme, r"'\u{1F600}'");
}

#[test]
fn lexes_konlina_specific_operators() {
    let k = kinds("? ?? ?. -> => :: .. ..= && || == != <= >= & * ! = + - / %");
    assert_eq!(
        k,
        vec![
            TokenKind::Question,
            TokenKind::QuestionQuestion,
            TokenKind::QuestionDot,
            TokenKind::Arrow,
            TokenKind::FatArrow,
            TokenKind::ColonColon,
            TokenKind::DotDot,
            TokenKind::DotDotEq,
            TokenKind::AndAnd,
            TokenKind::OrOr,
            TokenKind::EqEq,
            TokenKind::NotEq,
            TokenKind::Le,
            TokenKind::Ge,
            TokenKind::Amp,
            TokenKind::Star,
            TokenKind::Bang,
            TokenKind::Eq,
            TokenKind::Plus,
            TokenKind::Minus,
            TokenKind::Slash,
            TokenKind::Percent,
            TokenKind::Eof,
        ]
    );
}

#[test]
fn skips_line_and_nested_block_comments() {
    let k = kinds("a // comment\nb /* outer /* inner */ still */ c");
    assert_eq!(
        k,
        vec![
            TokenKind::Ident,
            TokenKind::Ident,
            TokenKind::Ident,
            TokenKind::Eof,
        ]
    );
}

#[test]
fn tracks_line_and_column() {
    let tokens = Lexer::new("fn x() {\n  let y = 1;\n}").tokenize().unwrap();
    let let_token = tokens.iter().find(|t| t.kind == TokenKind::Let).unwrap();
    assert_eq!((let_token.span.line, let_token.span.col), (2, 3));
    let eof = tokens.last().unwrap();
    assert_eq!(eof.span.line, 3);
}

#[test]
fn reports_unterminated_string() {
    let err = Lexer::new("\"oops").tokenize().unwrap_err();
    assert!(err.message.contains("unterminated string"));
}

#[test]
fn reports_unexpected_character() {
    let err = Lexer::new("let x = #;").tokenize().unwrap_err();
    assert!(err.message.contains("unexpected character"));
}
