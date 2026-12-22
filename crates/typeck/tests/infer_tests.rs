use konlina_syntax::parse;
use konlina_typeck::{check, lower_program, unify, Scheme, Ty, TyVar};

fn infer(src: &str) -> Vec<konlina_typeck::CheckedFunction> {
    let program = with_std(parse(src).unwrap_or_else(|e| panic!("parse failed: {}", e)));
    let hir = lower_program(&program).unwrap_or_else(|e| panic!("lower failed: {}", e.message));
    check(&hir).unwrap_or_else(|e| panic!("infer failed: {:?}", e))
}

fn body(src: &str) -> Ty {
    let checked = infer(src);
    checked.first().map(|c| c.body_ty.clone()).unwrap_or_else(|| panic!("no function"))
}

// ======================================================================
// unify
// ======================================================================

#[test]
fn unify_rejects_occurs_check() {
    let v = 1u32;
    let err = unify(&Ty::Var(v), &Ty::Fun(vec![Ty::Var(v)], Box::new(Ty::int())));
    assert!(err.is_err(), "infinite type must be rejected");
}

#[test]
fn unify_matches_constructors_and_apps() {
    assert!(unify(&Ty::int(), &Ty::int()).is_ok());
    assert!(unify(&Ty::int(), &Ty::bool()).is_err());
    assert!(unify(
        &Ty::App("Result".into(), vec![Ty::int(), Ty::string()]),
        &Ty::App("Result".into(), vec![Ty::int(), Ty::string()])
    ).is_ok());
    assert!(unify(
        &Ty::App("List".into(), vec![Ty::int()]),
        &Ty::App("List".into(), vec![Ty::bool()])
    ).is_err());
}

#[test]
fn scheme_instantiates_fresh_variables() {
    let scheme = Scheme { vars: vec![0], ty: Ty::Fun(vec![Ty::Var(0)], Box::new(Ty::Var(0))) };
    let mut n: TyVar = 100;
    let mut fresh = || { let v = n; n += 1; v };
    let a = scheme.instantiate(&mut fresh);
    let b = scheme.instantiate(&mut fresh);
    assert_ne!(a, b, "each instantiation should use fresh variables");
}

// ======================================================================
// 算法 W
// ======================================================================

#[test]
fn infers_literals_and_arithmetic() {
    assert_eq!(body("fn f() { 1 + 2 * 3 }"), Ty::int());
    assert_eq!(body("fn f() { 1.5 + 2.0 }"), Ty::float());
    assert_eq!(body("fn f() { true && false }"), Ty::bool());
}

#[test]
fn infers_identity_and_polymorphic_let() {
    // 闭包 id: fn(A) -> A
    let t = body("fn f() { let id = |x| x; id(1) }");
    assert_eq!(t, Ty::int(), "id 被泛化后可分别用于不同参数类型");

    let t2 = body("fn f() { let id = |x| x; (id(1), id(true)) }");
    assert_eq!(
        t2,
        Ty::Tuple(vec![Ty::int(), Ty::bool()]),
        "HM let-polymorphism 应允许同一函数以不同类型实例化"
    );
}

#[test]
fn infers_len_method_on_list_and_string() {
    let t = body("fn f() { [1, 2, 3].len() }");
    assert_eq!(t, Ty::int(), "List.len() 应推导为 i32");
    // std::string 已提供 `impl String { fn len }`，直接派发即可（自定义重复 impl 会被一致性检查拒绝）。
    let t2 = body("fn f() { \"abc\".len() }");
    assert_eq!(t2, Ty::int(), "String 的 impl 方法应可派发并推导为 i32");
}

#[test]
fn infers_if_and_struct_field() {
    let t = body("fn f(b: bool) { if b { 1 } else { 2 } }");
    assert_eq!(t, Ty::int());

    let src = "struct Point { x: f64, y: f64 }\nfn f(p: Point) { p.x }";
    let t2 = body(src);
    assert_eq!(t2, Ty::float(), "struct 字段类型应来自声明");
}

#[test]
fn infers_generic_identity_function() {
    let checked = infer("fn identity<T>(x: T) -> T { return x; }");
    let f = &checked[0];
    // 泛型函数体用刚性（skolem）变量检查：函数体内 T 是 Rigid(0)，不能与具体类型统一。
    assert!(matches!(f.body_ty, Ty::Rigid(0)), "body_ty 应为泛型刚性变量");
    assert!(
        matches!(&f.scheme.ty, Ty::Fun(params, ret) if params == &vec![Ty::Var(0)] && **ret == Ty::Var(0)),
        "泛型签名应保留量化变量 T"
    );
    assert!(f.scheme.vars.contains(&0));
}

#[test]
fn propagates_type_error() {
    let program = parse("fn f() { let x = 1; x(true) }").unwrap();
    let hir = lower_program(&program).unwrap();
    let result = check(&hir);
    assert!(result.is_err(), "把 i32 当函数调用应报错");
}

// ======================================================================
// 完善后的检查能力
// ======================================================================

#[test]
fn pattern_binding_gets_scrutinee_type() {
    // 变体字段类型来自 enum 声明：Circle(f64) 的 r 应为 f64。
    let src = "enum Shape { Circle(f64), Empty }\n\
               fn f(s: Shape) { match s { Shape::Circle(r) => r, Shape::Empty => 0.0 } }";
    let t = body(src);
    assert_eq!(t, Ty::float(), "模式绑定 r 应推导为 f64");
}

#[test]
fn pattern_guard_requires_bool() {
    // match 守卫必须是 bool。
    let src = "enum Shape { Circle(f64) }\n\
               fn f(s: Shape) { match s { Shape::Circle(r) if r => r } }";
    let program = parse(src).unwrap();
    let hir = lower_program(&program).unwrap();
    assert!(check(&hir).is_err(), "守卫类型 f64 应为 bool");
}

#[test]
fn struct_literal_rejects_wrong_field_type() {
    let src = "struct P { x: f64 }\nfn f() { P { x: 1 } }";
    let program = parse(src).unwrap();
    let hir = lower_program(&program).unwrap();
    assert!(check(&hir).is_err(), "f64 字段用 i32 初始化应报错");
}

#[test]
fn struct_literal_rejects_unknown_field() {
    let src = "struct P { x: f64 }\nfn f() { P { y: 1.0 } }";
    let program = parse(src).unwrap();
    let hir = lower_program(&program).unwrap();
    assert!(check(&hir).is_err(), "未知字段应报错");
}

#[test]
fn const_annotation_mismatch_is_rejected() {
    let src = "const N: i32 = 1.5;";
    let program = parse(src).unwrap();
    let hir = lower_program(&program).unwrap();
    assert!(check(&hir).is_err(), "i32 常量用 f64 初始化应报错");
}

#[test]
fn trait_bound_satisfied_by_builtin() {
    let src = "fn pick<T: Ord>(a: T, b: T) -> T { return a; }\n\
               fn f() { pick(1, 2) }";
    let checked = infer(src);
    let f = checked.iter().find(|c| c.name == "f").unwrap();
    assert_eq!(f.body_ty, Ty::int(), "i32 满足 Ord 约束，调用应通过");
}

#[test]
fn trait_bound_violated_by_type() {
    // Unit 不满足 Ord；“调用”用两个单元值触发约束。
    let src = "fn pick<T: Ord>(a: T, b: T) -> T { return a; }\n\
               fn f() { pick((), ()) }";
    let program = parse(src).unwrap();
    let hir = lower_program(&program).unwrap();
    assert!(check(&hir).is_err(), "Unit 不满足 Ord 应报错");
}

#[test]
fn never_arm_joins_with_value_arm() {
    // if 的一个分支 return（Never），另一分支给值：整体取值的类型。
    let src = "fn f(b: bool) -> i32 { if b { return 1; } else { 2 } }";
    let t = body(src);
    assert_eq!(t, Ty::int(), "Never 分支应被值分支吸收");
}

#[test]
fn checks_tour_program_end_to_end() {
    let src = include_str!("../../../examples/tour.kon");
    let program = with_std(parse(src).unwrap_or_else(|e| panic!("parse failed: {}", e)));
    let hir = lower_program(&program).unwrap_or_else(|e| panic!("lower failed: {}", e.message));
    let checked = check(&hir).unwrap_or_else(|e| panic!("infer failed: {:?}", e));
    assert!(!checked.is_empty());
    let names: Vec<&str> = checked.iter().map(|c| c.name.as_str()).collect();
    assert!(names.contains(&"max"), "tour 中的泛型函数应被检查");
    assert!(names.contains(&"main"));
}

#[test]
fn detailed_check_records_expr_and_bind_types() {
    use konlina_typeck::{check_detailed, HirExprKind};
    let src = "fn inc(x: i32) -> i32 { let y = x + 1; y }";
    let program = parse(src).unwrap();
    let hir = lower_program(&program).unwrap();
    let checked = check_detailed(&hir).unwrap();

    let f = &checked.functions[0];
    assert_eq!(f.params, vec![Ty::int()], "参数 type 应最终化为 i32");
    assert_eq!(f.ret, Ty::int(), "返回类型应最终化为 i32");

    // 顶层函数体是 Let：绑定 y 与加法表达式都应有最终类型
    let konlina_typeck::HirItem::Function(hf) = &hir.items[0] else { panic!("expected fn") };
    let HirExprKind::Let { bind, value, .. } = &hf.body.kind else { panic!("expected let body") };
    assert_eq!(checked.bind_types.get(&bind.id), Some(&Ty::int()));
    assert_eq!(checked.expr_types.get(&value.id), Some(&Ty::int()), "x + 1 的记录类型应被最终替换解出");
}


#[test]
fn infers_raw_pointer_types_deref_and_methods() {
    assert_eq!(
        body("fn f(p: *const u8) { *p }"),
        Ty::Con("u8".into()),
        "*const u8 解引用应得到 u8"
    );
    assert_eq!(
        body("fn f(p: *mut u8) -> *mut u8 { p.offset(3) }"),
        Ty::Ptr(Box::new(Ty::Con("u8".into())), true),
        "offset 返回同种指针"
    );
    assert_eq!(
        body("fn f(p: *const u8) -> bool { p.is_null() }"),
        Ty::bool(),
        "is_null 返回 bool"
    );
    assert_eq!(
        body("fn f(x: i64) -> *mut u8 { x as *mut u8 }"),
        Ty::Ptr(Box::new(Ty::Con("u8".into())), true),
        "整数可 as 转指针"
    );
}

/// 注入标准库模块（`Option`/`Result` 等现在由 std 提供）。
fn with_std(mut program: konlina_syntax::ast::Program) -> konlina_syntax::ast::Program {
    if let Ok(Some(std_item)) =
        konlina_syntax::load_std_module(&konlina_syntax::LoaderConfig::default())
    {
        program.items.push(std_item);
    }
    program
}
