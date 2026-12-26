use konlina_syntax::ast::*;
use konlina_syntax::parse;

fn program(src: &str) -> Program {
    parse(src).unwrap_or_else(|e| panic!("parse failed: {} — source:\n{}", e, src))
}

fn first_fn(src: &str) -> Function {
    match &program(src).items[0] {
        Item::Function(f) => f.clone(),
        other => panic!("expected function, got {:?}", other),
    }
}

#[test]
fn parses_minimal_function_with_precedence() {
    let f = first_fn(
        "fn main() -> i32 {
             let x = 1 + 2 * 3;
             return x;
         }",
    );
    assert_eq!(f.name, "main");
    assert_eq!(f.ret, Some(Type::Named {
        path: vec!["i32".into()],
        args: vec![],
        span: f.ret.as_ref().unwrap().span(),
    }));
    assert_eq!(f.body.stmts.len(), 2);

    let value = match &f.body.stmts[0] {
        Stmt::Let { value: Some(v), .. } => v,
        other => panic!("expected let with value, got {:?}", other),
    };
    match &value.kind {
        ExprKind::Binary { op: BinOp::Add, lhs, rhs } => {
            assert!(matches!(lhs.kind, ExprKind::Literal(Literal::Int(1))));
            assert!(matches!(
                rhs.kind,
                ExprKind::Binary { op: BinOp::Mul, .. }
            ));
        }
        other => panic!("expected `1 + 2 * 3`, got {:?}", other),
    }
    assert!(matches!(
        &f.body.stmts[1],
        Stmt::Expr { expr: Expr { kind: ExprKind::Return(Some(_)), .. }, .. }
    ));
}

#[test]
fn parses_generics_with_bounds_and_references() {
    let f = first_fn("pub fn max<T: Ord + Clone>(a: T, b: &T) -> T { return a; }");
    assert!(f.is_pub);
    assert_eq!(f.generics.len(), 1);
    assert_eq!(f.generics[0].name, "T");
    assert_eq!(f.generics[0].bounds.len(), 2);
    assert!(matches!(f.generics[0].bounds[1], Type::Named { ref path, .. } if path == &["Clone"]));

    assert!(matches!(f.params[0].ty, Type::Named { ref path, .. } if path == &["T"]));
    assert!(matches!(f.params[1].ty, Type::Ref { .. }));
}

#[test]
fn parses_struct_enum_and_impl() {
    let p = program(
        "struct Point { x: f64, y: f64 }
         enum Shape<T> { Circle(f64), Rect { w: T, h: T }, Empty }
         impl<T> Shape<T> {
             fn area(&self) -> f64 { return 0.0; }
         }",
    );
    assert_eq!(p.items.len(), 3);

    match &p.items[0] {
        Item::Struct(s) => {
            assert_eq!(s.name, "Point");
            assert_eq!(s.fields.len(), 2);
            assert_eq!(s.fields[0].name, "x");
        }
        other => panic!("{:?}", other),
    }

    match &p.items[1] {
        Item::Enum(e) => {
            assert_eq!(e.variants.len(), 3);
            assert!(matches!(e.variants[0], Variant::Tuple { ref name, .. } if name == "Circle"));
            assert!(matches!(e.variants[1], Variant::Struct { ref fields, .. } if fields.len() == 2));
            assert!(matches!(e.variants[2], Variant::Unit { ref name, .. } if name == "Empty"));
        }
        other => panic!("{:?}", other),
    }

    match &p.items[2] {
        Item::Impl(i) => {
            assert_eq!(i.generics.len(), 1);
            assert!(i.trait_path.is_none());
            assert_eq!(i.methods.len(), 1);
            assert_eq!(i.methods[0].name, "area");
            assert_eq!(i.methods[0].params.len(), 1);
            assert!(matches!(i.methods[0].params[0].ty, Type::Ref { .. }));
        }
        other => panic!("{:?}", other),
    }
}

#[test]
fn parses_nullable_and_cow_types() {
    let f = first_fn("fn f(p: Point, r: &Point, n: Point?) -> Point? { return n; }");
    assert!(matches!(f.params[0].ty, Type::Named { ref path, .. } if path == &["Point"]));
    assert!(matches!(f.params[1].ty, Type::Ref { .. }));
    match &f.params[2].ty {
        Type::Nullable { inner, .. } => {
            assert!(matches!(**inner, Type::Named { ref path, .. } if path == &["Point"]));
        }
        other => panic!("{:?}", other),
    }
    assert!(matches!(f.ret, Some(Type::Nullable { .. })));
}

#[test]
fn parses_result_propagation_and_coalescing() {
    let f = first_fn(
        "fn load(path: String) -> Result<String, Error> {
             let cfg = read(path)?.parse()?;
             return Ok(cfg ?? \"default\");
         }",
    );
    let value = match &f.body.stmts[0] {
        Stmt::Let { value: Some(v), .. } => v,
        other => panic!("{:?}", other),
    };
    // 表达式最外层是第二个 `?`
    assert!(matches!(value.kind, ExprKind::Try(_)));

    let call = match &f.body.stmts[1] {
        Stmt::Expr { expr, .. } => match &expr.kind {
            ExprKind::Return(Some(e)) => e,
            other => panic!("{:?}", other),
        },
        other => panic!("{:?}", other),
    };
    assert!(matches!(call.kind, ExprKind::Call { .. }));
}

#[test]
fn parses_match_if_let_and_guards() {
    let p = program(
        "fn describe(o: Option<i32>) -> i32 {
             match o {
                 Some(x) if x > 0 => x,
                 Some(0) | None => 0,
                 _ => -1,
             }
         }
         fn check(o: Option<i32>) -> bool {
             if let Some(x) = o { return x > 0; } else { return false; }
         }",
    );
    let m = match &p.items[0] {
        Item::Function(f) => match &f.body.stmts[0] {
            Stmt::Expr { expr, .. } => match &expr.kind {
                ExprKind::Match { arms, .. } => arms,
                other => panic!("{:?}", other),
            },
            other => panic!("{:?}", other),
        },
        other => panic!("{:?}", other),
    };
    assert_eq!(m.len(), 3);
    assert!(m[0].guard.is_some());
    assert!(matches!(m[1].pattern.kind, PatternKind::Or(_)));
    assert!(matches!(m[2].pattern.kind, PatternKind::Wildcard));

    let f2 = match &p.items[1] {
        Item::Function(f) => f,
        other => panic!("{:?}", other),
    };
    assert!(matches!(
        f2.body.stmts[0],
        Stmt::Expr { expr: Expr { kind: ExprKind::IfLet { .. }, .. }, .. }
    ));
}

#[test]
fn parses_method_chain_closure_and_safe_call() {
    let f = first_fn(
        "fn run(xs: List<i32>) -> i32 {
             let r = xs.map(|x| x * 2).sum();
             return r?.value ?? 0;
         }",
    );
    let rhs = match &f.body.stmts[0] {
        Stmt::Let { value: Some(v), .. } => v,
        other => panic!("{:?}", other),
    };
    // 方法调用链：外层 sum()，其 callee 是 map(闭包) 的字段调用
    let ExprKind::Call { callee, .. } = &rhs.kind else {
        panic!("expected method call, got {:?}", rhs.kind)
    };
    assert!(matches!(callee.kind, ExprKind::Field { .. }));

    // 结构体字面量不像 `if` 的块那样被误吞
    let f2 = first_fn("fn t(x: bool) -> i32 { if x { return 1; } else { return 2; } }");
    assert!(matches!(
        f2.body.stmts[0],
        Stmt::Expr { expr: Expr { kind: ExprKind::If { .. }, .. }, .. }
    ));
}

#[test]
fn parses_struct_literal_array_tuple_and_index() {
    let f = first_fn(
        "fn t() {
             let p = Point { x: 1.0, y: 2.0 };
             let a = [1, 2, 3];
             let t = (1, \"x\");
             let v = a[0];
         }",
    );
    assert_eq!(f.body.stmts.len(), 4);
    let vals: Vec<&Expr> = f
        .body
        .stmts
        .iter()
        .map(|s| match s {
            Stmt::Let { value: Some(v), .. } => v,
            other => panic!("{:?}", other),
        })
        .collect();
    assert!(matches!(vals[0].kind, ExprKind::StructLit { ref fields, .. } if fields.len() == 2));
    assert!(matches!(vals[1].kind, ExprKind::Array(ref a) if a.len() == 3));
    assert!(matches!(vals[2].kind, ExprKind::Tuple(ref t) if t.len() == 2));
    assert!(matches!(vals[3].kind, ExprKind::Index { .. }));
}

#[test]
fn allows_struct_literals_inside_delimited_condition_contexts() {
    // `if`/`match` 条件禁止顶层结构体字面量，但括号组、参数列表、数组、索引等
    // 分隔上下文里要恢复（否则 `match m.get(P { x: 1 }) { .. }` 报 expected RParen）。
    let f = first_fn(
        "fn t(m: Map, xs: List<P>) -> i32 {
             let a = match m.get(P { x: 1 }) { Some(v) => v, None => 0 };
             if m.contains_key(P { x: 1 }) { return 1; }
             let b = [P { x: 1 }, P { x: 2 }];
             let c = xs[P { x: 1 }.x];
             if (P { x: 1 }).x == 1 { return 2; }
             0
         }",
    );
    assert_eq!(f.body.stmts.len(), 6);
    let vals: Vec<&Expr> = f
        .body
        .stmts
        .iter()
        .filter_map(|s| match s {
            Stmt::Let { value: Some(v), .. } => Some(v),
            _ => None,
        })
        .collect();
    // match m.get(P { x: 1 }) { .. }：scrutinee 是调用，实参是结构体字面量
    let ExprKind::Match { scrutinee, .. } = &vals[0].kind else {
        panic!("expected match, got {:?}", vals[0].kind)
    };
    let ExprKind::Call { args, .. } = &scrutinee.kind else {
        panic!("expected call, got {:?}", scrutinee.kind)
    };
    assert!(matches!(args[0].kind, ExprKind::StructLit { .. }));
    // if m.contains_key(P { x: 1 })：条件里调用实参可以是结构体字面量
    let Stmt::Expr { expr, .. } = &f.body.stmts[1] else {
        panic!("expected if expr, got {:?}", f.body.stmts[1])
    };
    let ExprKind::If { cond, .. } = &expr.kind else {
        panic!("expected if, got {:?}", expr.kind)
    };
    let ExprKind::Call { args: cargs, .. } = &cond.kind else {
        panic!("expected call, got {:?}", cond.kind)
    };
    assert!(matches!(cargs[0].kind, ExprKind::StructLit { .. }));
    // 数组元素、索引表达式里的结构体字面量
    assert!(matches!(&vals[1].kind, ExprKind::Array(items) if items.len() == 2
        && matches!(items[0].kind, ExprKind::StructLit { .. })));
    assert!(matches!(vals[2].kind, ExprKind::Index { .. }));
}

#[test]
fn parses_control_flow() {
    let f = first_fn(
        "fn t(xs: List<i32>) {
             for x in xs { print(x); }
             let mut i = 0;
             while i < 10 { i = i + 1; }
             loop { break; }
         }",
    );
    assert_eq!(f.body.stmts.len(), 4);
    assert!(matches!(
        f.body.stmts[0],
        Stmt::Expr { expr: Expr { kind: ExprKind::For { .. }, .. }, .. }
    ));
    assert!(matches!(
        f.body.stmts[2],
        Stmt::Expr { expr: Expr { kind: ExprKind::While { .. }, .. }, .. }
    ));
    assert!(matches!(
        f.body.stmts[3],
        Stmt::Expr { expr: Expr { kind: ExprKind::Loop(_), .. }, .. }
    ));
}

#[test]
fn parses_example_tour_file() {
    let src = include_str!("../../../examples/tour.kon");
    let p = program(src);
    assert_eq!(p.items.len(), 8);
    assert!(p.items.iter().any(|i| matches!(
        i,
        Item::Function(f) if f.name == "main"
    )));
}

#[test]
fn parses_single_segment_struct_pattern() {
    let f = first_fn(
        "fn t(p: Point) -> i32 {
             match p { Point { x, y } => x, _ => 0 }
         }",
    );
    assert!(matches!(
        &f.body.stmts[0],
        Stmt::Expr {
            expr: Expr { kind: ExprKind::Match { arms, .. }, .. },
            ..
        } if matches!(arms[0].pattern.kind, PatternKind::Struct { ref fields, .. } if fields.len() == 2)
    ));
}

#[test]
fn parser_decodes_literal_lexemes() {
    let f = first_fn(
        r#"fn t() {
             let a = 1_000;
             let b = 0xFF;
             let c = 1.5e-2;
             let s = "hi\n\u{1F600}";
             let ch = '\t';
         }"#,
    );
    let vals: Vec<&Expr> = f
        .body
        .stmts
        .iter()
        .map(|s| match s {
            Stmt::Let { value: Some(v), .. } => v,
            other => panic!("{:?}", other),
        })
        .collect();
    assert!(matches!(vals[0].kind, ExprKind::Literal(Literal::Int(1000))));
    assert!(matches!(vals[1].kind, ExprKind::Literal(Literal::Int(255))));
    assert!(matches!(vals[2].kind, ExprKind::Literal(Literal::Float(v)) if (v - 0.015).abs() < 1e-9));
    assert!(matches!(
        vals[3].kind,
        ExprKind::Literal(Literal::Str(ref s)) if s == "hi\n😀"
    ));
    assert!(matches!(vals[4].kind, ExprKind::Literal(Literal::Char('\t'))));
}

#[test]
fn reports_parse_error_with_span() {
    let err = match parse("fn broken( {") {
        Err(konlina_syntax::FrontError::Parse(e)) => e,
        other => panic!("expected parse error, got {:?}", other),
    };
    assert!(err.span.line >= 1);
    assert!(!err.message.is_empty());
}

#[test]
fn parses_tuple_patterns_in_match() {
    let f = first_fn(
        "fn f(t: (i32, bool)) -> i32 { match t { (a, true) => a, (b, _) => -b } }",
    );
    let Stmt::Expr { expr, .. } = &f.body.stmts[0] else {
        panic!("expected expression statement");
    };
    let ExprKind::Match { arms, .. } = &expr.kind else {
        panic!("expected match expression");
    };
    assert_eq!(arms.len(), 2);
    let PatternKind::Tuple(elems) = &arms[0].pattern.kind else {
        panic!("expected tuple pattern, got {:?}", arms[0].pattern.kind);
    };
    assert_eq!(elems.len(), 2);
    assert!(matches!(elems[0].kind, PatternKind::Binding(ref n) if n == "a"));
    assert!(matches!(elems[1].kind, PatternKind::Literal(Literal::Bool(true))));
    let PatternKind::Tuple(elems2) = &arms[1].pattern.kind else {
        panic!("expected tuple pattern");
    };
    assert!(matches!(elems2[1].kind, PatternKind::Wildcard));
}

#[test]
fn parses_extern_c_block_and_single_declaration() {
    let p = program(
        "extern \"C\" {\n    fn abs_i32(x: i32) -> i32;\n    fn log_msg(msg: String);\n}\n\
         extern \"C\" fn sqrt(x: f64) -> f64;",
    );
    let Item::Extern(block) = &p.items[0] else {
        panic!("expected extern block, got {:?}", p.items[0]);
    };
    assert_eq!(block.abi, "C");
    assert!(!block.is_pub);
    assert_eq!(block.functions.len(), 2);
    assert_eq!(block.functions[0].name, "abs_i32");
    assert_eq!(block.functions[0].params.len(), 1);
    assert!(block.functions[0].ret.is_some());
    assert_eq!(block.functions[1].name, "log_msg");
    assert!(block.functions[1].ret.is_none());

    let Item::Extern(single) = &p.items[1] else {
        panic!("expected single extern decl");
    };
    assert_eq!(single.functions.len(), 1);
    assert_eq!(single.functions[0].name, "sqrt");
    assert_eq!(single.functions[0].params.len(), 1);
}


#[test]
fn parses_raw_pointer_type_syntax() {
    let f = first_fn("fn f(p: *mut u8, q: *const u8, r: *u8) -> *mut u8 { p }");
    assert!(matches!(f.params[0].ty, Type::Ptr { mutable: true, .. }));
    assert!(matches!(f.params[1].ty, Type::Ptr { mutable: false, .. }));
    assert!(matches!(f.params[2].ty, Type::Ptr { mutable: true, .. }));
    assert!(matches!(f.ret, Some(Type::Ptr { mutable: true, .. })));
    // `*p as i32` 应解析为 `(*p) as i32`（as 优先级低于一元 *）
    let g = first_fn("fn g(p: *const u8) -> i32 { *p as i32 }");
    let Stmt::Expr { expr, .. } = &g.body.stmts[0] else { panic!("expected expr stmt") };
    let ExprKind::Cast { expr: inner, .. } = &expr.kind else { panic!("expected cast, got {:?}", expr.kind) };
    assert!(matches!(inner.kind, ExprKind::Unary { op: UnOp::Deref, .. }));
}

#[test]
fn coalesce_operator_is_right_associative() {
    let f = first_fn("fn f(a: Option<i32>, b: Option<i32>, c: i32) -> i32 { a ?? b ?? c }");
    let Stmt::Expr { expr, .. } = &f.body.stmts[0] else { panic!("expected expr stmt") };
    match &expr.kind {
        ExprKind::Binary { op: BinOp::Coalesce, lhs, rhs } => {
            assert!(matches!(lhs.kind, ExprKind::Ident(ref n) if n == "a"));
            assert!(matches!(
                rhs.kind,
                ExprKind::Binary { op: BinOp::Coalesce, .. }
            ));
        }
        other => panic!("expected coalesce, got {:?}", other),
    }
}

#[test]
fn parses_tuple_index_field_access() {
    let f = first_fn("fn f(t: (i32, i32), p: ((i32, i32), bool)) -> i32 { t.0 + p.0.1 }");
    let Stmt::Expr { expr, .. } = &f.body.stmts[0] else { panic!("expected expr stmt") };
    let ExprKind::Binary { op: BinOp::Add, lhs, rhs } = &expr.kind else {
        panic!("expected add, got {:?}", expr.kind)
    };
    assert!(matches!(lhs.kind, ExprKind::Field { ref name, .. } if name == "0"));
    match &rhs.kind {
        ExprKind::Field { base, name, .. } => {
            assert_eq!(name, "1");
            assert!(matches!(base.kind, ExprKind::Field { ref name, .. } if name == "0"));
        }
        other => panic!("expected nested tuple field, got {:?}", other),
    }
    // 非数字的 `.name` 仍按字段解析
    let g = first_fn("fn g(s: S) -> i32 { s.x }");
    let Stmt::Expr { expr, .. } = &g.body.stmts[0] else { panic!("expected expr stmt") };
    assert!(matches!(expr.kind, ExprKind::Field { ref name, .. } if name == "x"));
}
