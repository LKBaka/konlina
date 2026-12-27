use konlina_syntax::parse;
use konlina_typeck::{
    check, check_annotated, check_detailed, lower_program, CheckedProgram, HirExprKind, HirItem,
    HirProgram, Ty,
};

fn parse_ok(src: &str) -> konlina_syntax::ast::Program {
    parse(src).unwrap_or_else(|e| panic!("parse failed: {}\nsource:\n{}", e, src))
}

fn lower_ok(src: &str) -> HirProgram {
    let program = with_std(parse_ok(src));
    lower_program(&program).unwrap_or_else(|e| panic!("lower failed: {}\nsource:\n{}", e, src))
}

fn checked_ok(src: &str) -> CheckedProgram {
    let hir = lower_ok(src);
    check_detailed(&hir).unwrap_or_else(|e| panic!("infer failed: {}\nsource:\n{}", e, src))
}

/// 期望在降级或类型检查阶段失败，返回错误文本。
fn check_err(src: &str) -> String {
    let program = with_std(parse_ok(src));
    let hir = match lower_program(&program) {
        Ok(h) => h,
        Err(e) => return format!("lower: {}", e.message),
    };
    match check_detailed(&hir) {
        Ok(_) => panic!("expected error but check passed\nsource:\n{}", src),
        Err(e) => e.to_string(),
    }
}

fn lower_err(src: &str) -> String {
    let program = parse_ok(src);
    match lower_program(&program) {
        Ok(_) => panic!("expected lower error but succeeded\nsource:\n{}", src),
        Err(e) => e.message,
    }
}

// ======================================================================
// 名字解析：严格未绑定 + 外部库路径
// ======================================================================

#[test]
fn strict_unbound_single_identifier_is_error() {
    let msg = lower_err("fn f() -> i32 { not_defined }");
    assert!(msg.contains("未绑定标识符 `not_defined`"), "{}", msg);
}

#[test]
fn std_capabilities_are_not_builtin_globals() {
    // 这些原本被塞进 builtins 的名字现在由 std/ 提供；未引入 std 时应报未绑定。
    for name in [
        "sqrt(1.0)",
        "len(1)",
        "gc_collect()",
        "gc_live()",
        "error(\"x\")",
        "read(\"p\")",
        "map",
        "sum",
    ] {
        let src = format!("fn f() {{ {} }}", name);
        let msg = lower_err(&src);
        assert!(
            msg.contains("未绑定标识符"),
            "`{}` 不应再是 builtin 全局: {}",
            name,
            msg
        );
    }
}

#[test]
fn external_library_paths_are_accepted() {
    let src = r#"
use std::json::Json;
use std::error::Error;
fn load(text: String) -> Result<Json, Error> {
    let parsed = Json::parse(text)?;
    Ok(parsed)
}
"#;
    let checked = checked_ok(src);
    // std 模块已注入；顶层用户函数（规范名不含 `::`）应只有 1 个
    assert_eq!(
        checked.functions.iter().filter(|f| !f.name.contains("::")).count(),
        1
    );
}

#[test]
fn module_typos_and_private_access_are_rejected() {
    let msg = lower_err(
        "mod m { pub fn add() -> i32 { 1 } }\nfn main() -> i32 { m::ad() }",
    );
    assert!(msg.contains("成员不存在"), "{}", msg);

    let msg = lower_err(
        "mod m { fn hidden() -> i32 { 1 } }\nfn main() -> i32 { m::hidden() }",
    );
    assert!(msg.contains("私有"), "{}", msg);

    let msg = check_err("mod m { pub fn add() -> i32 { 1 } }\nfn main() -> i32 { m::add(1) }");
    assert!(msg.contains("arity"), "调用应为类型检查错误: {}", msg);
}

#[test]
fn modules_use_imports_and_canonical_names() {
    let src = r#"
mod math {
    pub fn add(a: i32, b: i32) -> i32 { a + b }
    fn secret() -> i32 { 9 }
    pub fn inside() -> i32 { secret() }
}
mod app {
    use crate::math::add as sum;
    pub fn run() -> i32 { sum(1, 2) }
}
fn main() -> i32 { app::run() + math::inside() }
"#;
    let checked = checked_ok(src);
    let names: Vec<&str> = checked.functions.iter().map(|f| f.name.as_str()).collect();
    assert!(names.contains(&"math::add"), "{:?}", names);
    assert!(names.contains(&"app::run"), "{:?}", names);
    assert!(names.contains(&"main"), "{:?}", names);
}

// ======================================================================
// 泛型签名校验（刚性变量）
// ======================================================================

#[test]
fn generic_body_cannot_specialize_type_parameter() {
    let msg = check_err("fn bad<T>(x: T) -> T { 1 }");
    assert!(msg.contains("Mismatch") || msg.contains("mismatch"), "{}", msg);
    // 丢弃类型参数的写法也不允许
    let msg = check_err("fn bad<T>(x: T) -> i32 { x }");
    assert!(msg.contains("Mismatch") || msg.contains("mismatch"), "{}", msg);
}

#[test]
fn generic_identity_and_underscore_inference_still_work() {
    checked_ok("fn id<T>(x: T) -> T { x }");
    checked_ok("fn inc(x: i32) -> i32 { x + 1 }");
    checked_ok("fn apply_two() { let id = |x| x; id(1) + id(2) }");
    checked_ok("fn pair<T, U>(a: T, b: U) -> (T, U) { (a, b) }");
}

// ======================================================================
// 数值 / 比较运算约束
// ======================================================================

#[test]
fn arithmetic_requires_numeric_trait() {
    let msg = check_err("fn f() { true + false }");
    assert!(msg.contains("Num"), "{}", msg);
    let msg = check_err("fn f() { \"a\" - \"b\" }");
    assert!(msg.contains("Num"), "{}", msg);
    let msg = check_err("fn f() { () * () }");
    assert!(msg.contains("Num"), "{}", msg);
}

#[test]
fn generic_arithmetic_needs_num_bound() {
    let msg = check_err("fn add<T>(a: T, b: T) -> T { a + b }");
    assert!(msg.contains("Num"), "{}", msg);
    checked_ok("fn add<T: Num>(a: T, b: T) -> T { a + b }");
}

#[test]
fn ordering_requires_comparable_and_equality_requires_eq() {
    let msg = check_err("fn f() { true < false }");
    assert!(msg.contains("Cmp"), "{}", msg);
    let msg = check_err("fn f() { \"a\" < \"b\" }");
    assert!(msg.contains("Cmp"), "{}", msg);
    checked_ok("fn f() { \"a\" == \"b\" }");
    checked_ok("fn max<T: Ord>(a: T, b: T) -> T { if a >= b { a } else { b } }");
    // 未约束的泛型比较应报错
    let msg = check_err("fn max<T>(a: T, b: T) -> T { if a >= b { a } else { b } }");
    assert!(msg.contains("Cmp"), "{}", msg);
}

// ======================================================================
// 模式穷尽性与不可达臂
// ======================================================================

#[test]
fn non_exhaustive_enum_reports_missing_variant() {
    let msg = check_err(
        "enum C { R, G, B }\nfn f(c: C) -> i32 { match c { C::R => 1, C::G => 2 } }",
    );
    assert!(msg.contains("non-exhaustive") || msg.contains("不穷尽"), "{}", msg);
    assert!(msg.contains("C::B"), "应指出缺失变体: {}", msg);
    checked_ok("enum C { R, G, B }\nfn f(c: C) -> i32 { match c { C::R => 1, C::G => 2, C::B => 3 } }");
    checked_ok("enum C { R, G, B }\nfn f(c: C) -> i32 { match c { C::R => 1, _ => 0 } }");
}

#[test]
fn non_exhaustive_option_bool_nested_and_guards() {
    let msg = check_err("fn f(o: Option<i32>) -> i32 { match o { Some(x) => x } }");
    assert!(msg.contains("Option::None"), "{}", msg);

    let msg = check_err("fn f(b: bool) -> i32 { match b { true => 1 } }");
    assert!(msg.contains("false"), "{}", msg);
    checked_ok("fn f(b: bool) -> i32 { match b { true => 1, false => 0 } }");

    let msg = check_err(
        "fn f(o: Option<Option<i32>>) -> i32 { match o { Some(Some(x)) => x, None => 0 } }",
    );
    assert!(
        msg.contains("std::option::Option::Some(std::option::Option::None)"),
        "{}",
        msg
    );

    // 带守卫的分支不构成覆盖
    let msg = check_err("fn f(b: bool) -> i32 { match b { true if true => 1, false => 0 } }");
    assert!(msg.contains("true"), "{}", msg);

    // 带 `_` 兜底则穷尽
    checked_ok("fn f(b: bool) -> i32 { match b { true if true => 1, true => 2, false => 0 } }");
}

#[test]
fn unreachable_arm_produces_warning() {
    let checked = checked_ok("fn f(b: bool) -> i32 { match b { _ => 0, true => 1 } }");
    assert_eq!(checked.warnings.len(), 1, "{:?}", checked.warnings);
    assert!(checked.warnings[0].message.contains("不可达"));

    let checked = checked_ok("fn f(n: i32) -> i32 { match n { 0 => 1, 0 => 2, _ => 3 } }");
    assert_eq!(checked.warnings.len(), 1, "{:?}", checked.warnings);

    // 完全穷尽的 match 没有警告
    let checked = checked_ok("enum C { A, B }\nfn f(c: C) -> i32 { match c { C::A => 1, C::B => 2 } }");
    assert!(checked.warnings.is_empty(), "{:?}", checked.warnings);
}

// ======================================================================
// trait 进阶
// ======================================================================

#[test]
fn trait_impl_validates_methods_and_unknown_trait() {
    let ok = r#"
trait Show { fn show(&self) -> String; }
struct P { x: i32 }
impl Show for P { fn show(&self) -> String { "p" } }
"#;
    checked_ok(ok);

    let msg = check_err(
        "trait Show { fn show(&self) -> String; }\nstruct P { x: i32 }\nimpl Show for P {}",
    );
    assert!(msg.contains("缺少必需方法 `show`"), "{}", msg);

    let msg = check_err(
        "trait Show { fn show(&self) -> String; }\nstruct P { x: i32 }\nimpl Show for P { fn show(&self) -> i32 { 1 } }",
    );
    assert!(msg.contains("返回类型"), "{}", msg);

    let msg = check_err(
        "trait Show { fn show(&self) -> String; }\nstruct P { x: i32 }\nimpl Show for P { fn show(&self) -> String { \"p\" } fn extra(&self) -> i32 { 0 } }",
    );
    assert!(msg.contains("不在 trait"), "{}", msg);

    let msg = check_err("struct P { x: i32 }\nimpl NoSuchTrait for P {}");
    assert!(msg.contains("未知 trait"), "{}", msg);

    // 参数个数不一致
    let msg = check_err(
        "trait Add { fn add(self: Self, other: Self) -> i32; }\nstruct P { x: i32 }\nimpl Add for P { fn add(self: P) -> i32 { 0 } }",
    );
    assert!(msg.contains("参数个数"), "{}", msg);
}

#[test]
fn supertraits_are_checked_for_impls_and_bounds() {
    let base = r#"
trait Base {}
trait Sub: Base {}
struct S { x: i32 }
"#;
    // impl Sub for S 但缺少 Base
    let msg = check_err(&format!("{}{}", base, "impl Sub for S {}"));
    assert!(msg.contains("缺少 supertrait `Base`"), "{}", msg);

    // 补上 Base 后通过
    checked_ok(&format!("{}{}{}", base, "impl Base for S {}\n", "impl Sub for S {}"));

    // 泛型边界：T: Sub 蕴含 T: Base
    let ok = format!(
        "{}{}",
        base,
        "fn need_base<T: Base>(x: T) -> i32 { 0 }\n\
         fn need_sub<T: Sub>(x: T) -> i32 { need_base(x) }"
    );
    checked_ok(&ok);
    let bad = format!(
        "trait Base {{}}\ntrait Sub {{}}\nstruct S {{ x: i32 }}\n\
         fn need_base<T: Base>(x: T) -> i32 {{ 0 }}\n\
         fn need_sub<T: Sub>(x: T) -> i32 {{ need_base(x) }}"
    );
    let msg = check_err(&bad);
    assert!(msg.contains("Base"), "{}", msg);
}

#[test]
fn associated_types_and_projection_are_checked() {
    let ok = r#"
trait It {
    type Item;
    fn next(self: Self) -> Self::Item;
}
struct Counter { n: i32 }
impl It for Counter {
    type Item = i32;
    fn next(self: Counter) -> i32 { 1 }
}
"#;
    checked_ok(ok);

    let msg = check_err(
        "trait It { type Item; fn next(self: Self) -> Self::Item; }\n\
         struct Counter { n: i32 }\n\
         impl It for Counter { fn next(self: Counter) -> i32 { 1 } }",
    );
    assert!(msg.contains("缺少关联类型 `Item`"), "{}", msg);

    let msg = check_err(
        "trait It { type Item; fn next(self: Self) -> Self::Item; }\n\
         struct Counter { n: i32 }\n\
         impl It for Counter { type Other = i32; fn next(self: Counter) -> i32 { 1 } }",
    );
    assert!(msg.contains("不在 trait") || msg.contains("关联类型"), "{}", msg);
}

#[test]
fn where_clause_bounds_are_solved() {
    checked_ok(
        "fn pick<T>(a: T, b: T) -> T where T: Ord { if a >= b { a } else { b } }",
    );
    checked_ok(
        "fn pick<T>(a: T, b: T) -> T where T: Ord + Clone { if a >= b { a } else { b } }",
    );
    let msg = check_err("fn pick<T>(a: T, b: T) -> T { if a >= b { a } else { b } }");
    assert!(msg.contains("Cmp"), "{}", msg);
    // struct / impl 上的 where 也能解析
    checked_ok(
        "struct Boxed<T> where T: Ord { v: T }\n\
         fn f<T>(b: Boxed<T>) -> T where T: Ord { b.v }",
    );
}

#[test]
fn trait_default_method_and_impl_method_dispatch() {
    let src = r#"
trait Greet {
    fn name(self: Self) -> i32;
    fn greet(self: Self) -> i32 { 0 }
}
struct P { x: i32 }
impl Greet for P {
    fn name(self: P) -> i32 { self.x }
}
fn use_it(p: P) -> i32 { p.name() + p.greet() }
"#;
    checked_ok(src);
    let checked = checked_ok(src);
    let f = checked.functions.iter().find(|f| f.name == "use_it").unwrap();
    assert_eq!(f.ret, Ty::int());

    // 固有 impl 方法派发与字段访问
    let inherent = r#"
struct Point { x: i32 }
impl Point {
    fn get(self: Point) -> i32 { self.x }
    fn get_twice(self: &Point) -> i32 { self.x + self.x }
}
fn f(p: Point) -> i32 { p.get() + p.get_twice() }
"#;
    let checked = checked_ok(inherent);
    let f = checked.functions.iter().find(|f| f.name == "f").unwrap();
    assert_eq!(f.ret, Ty::int());

    // 方法返回类型参与运算：返回非数值时报错
    let msg = check_err(
        "struct P { x: i32 }\nimpl P { fn flag(self: P) -> bool { true } }\nfn f(p: P) -> bool { p.flag() + p.flag() }",
    );
    assert!(msg.contains("Num"), "{}", msg);
}

#[test]
fn generic_trait_method_dispatch_uses_bounds() {
    let ok = r#"
trait Greet { fn name(self: Self) -> i32; }
struct P { x: i32 }
impl Greet for P { fn name(self: P) -> i32 { self.x } }
fn call<T: Greet>(x: T) -> i32 { x.name() }
"#;
    checked_ok(ok);

    // 边界声明了方法返回 i32：若把结果当 bool 用应报错（证明方法派发生效而非 fresh 占位）
    let bad = r#"
trait Greet { fn name(self: Self) -> i32; }
struct P { x: i32 }
impl Greet for P { fn name(self: P) -> i32 { self.x } }
fn call<T: Greet>(x: T) -> bool { x.name() }
"#;
    let msg = check_err(bad);
    assert!(msg.contains("Mismatch") || msg.contains("mismatch"), "{}", msg);
}

// ======================================================================
// 类型标注回填
// ======================================================================

#[test]
fn check_annotated_backfills_hir_types() {
    let src = "enum C { A(i32), B }\n\
               fn f(c: C) -> i32 {\n\
                   match c { C::A(x) => x, C::B => 0 }\n\
               }";
    let program = parse_ok(src);
    let mut hir = lower_program(&program).unwrap();
    let checked = check_annotated(&mut hir).unwrap();

    let f = match &hir.items.iter().find(|i| matches!(i, HirItem::Function(f) if f.name == "f")) {
        Some(HirItem::Function(f)) => f,
        _ => panic!("missing f"),
    };
    assert!(matches!(f.params[0].ty, Some(Ty::App(ref n, _)) if n == "C"));
    assert_eq!(f.body.ty, Some(Ty::int()), "match 表达式应回填 i32");
    let HirExprKind::Match { arms, .. } = &f.body.kind else {
        panic!("expected match");
    };
    // 模式绑定 x 应回填为 i32
    match &arms[0].pat.kind {
        konlina_typeck::HirPatKind::Variant { args, .. } => match &args[0].kind {
            konlina_typeck::HirPatKind::Bind(b) => {
                assert_eq!(b.ty, Some(Ty::int()), "绑定 x 应回填 i32");
            }
            other => panic!("{:?}", other),
        },
        other => panic!("{:?}", other),
    }
    assert_eq!(checked.expr_types.get(&f.body.id), Some(&Ty::int()));
    // 普通 check() 不修改 HIR 节点
    assert_eq!(check(&lower_program(&program).unwrap()).unwrap().len(), 1);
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

#[test]
fn trait_impl_consistency_and_generic_self() {
    // 同一目标重复实现同一 trait 应在类型检查阶段报错
    let msg = check_err(
        "trait T { fn f(self: &Self) -> i32; }\nstruct P { x: i32 }\n\
         impl T for P { fn f(self: &Self) -> i32 { 1 } }\n\
         impl T for P { fn f(self: &Self) -> i32 { 2 } }",
    );
    assert!(msg.contains("重复实现 trait"), "{}", msg);

    // 固有方法与 trait 方法同名（或同目标方法重名）应报错
    let msg = check_err(
        "trait T { fn f(self: &Self) -> i32; }\nstruct P { x: i32 }\n\
         impl P { fn f(self: &P) -> i32 { 1 } }\n\
         impl T for P { fn f(self: &Self) -> i32 { 2 } }",
    );
    assert!(msg.contains("重复定义方法"), "{}", msg);

    // 泛型 trait impl + 未覆盖默认方法：Self 带泛型实参，默认方法经 impl 派发
    checked_ok(
        "trait Show { fn show(self: &Self) -> i32; fn twice(self: &Self) -> i32 { self.show() * 2 } }\n\
         struct Wrap<T> { v: T }\n\
         impl<T: Show> Show for Wrap<T> { fn show(self: &Self) -> i32 { 1 } }\n\
         fn f(w: &Wrap<i32>) -> i32 { w.twice() }",
    );

    // 内建类型（String/i32）上的 trait impl 签名校验应接受 Self
    checked_ok(
        "trait T { fn f(self: &Self) -> i32; }\n\
         impl T for String { fn f(self: &Self) -> i32 { 1 } }\n\
         impl T for i32 { fn f(self: &Self) -> i32 { *self } }\n\
         fn g(s: &String, n: &i32) -> i32 { s.f() + n.f() }",
    );
}

#[test]
fn std_iter_is_a_plain_trait_with_assoc_types() {
    // std::iter::Iterator 是普通 trait（关联类型 + 默认方法），不是编译器内建。
    checked_ok(
        "use std::iter::{Iterator, range};\n\
         fn f() -> i32 { let r = range(0, 3); r.count() }",
    );
    // 默认方法签名中的 Self::Item 应展开为 impl 的关联类型绑定
    checked_ok(
        "use std::iter::{Iterator, range};\n\
         fn g() -> bool { let r = range(0, 3); r.any(|x| x > 1) }\n\
         fn h() -> i32 { let r = range(0, 3); r.fold(0, |a, b| a + b) }",
    );
    // impl 的 next 返回类型与关联类型不一致应报错
    let msg = check_err(
        "use std::iter::Iterator;\n\
         struct Bad { x: i32 }\n\
         impl Iterator for Bad { type Item = i32; fn next(self: &Self) -> bool { true } }",
    );
    assert!(msg.contains("返回类型与 trait"), "{}", msg);
}

#[test]
fn std_to_iter_trait_on_vec() {
    // Vec<T> 实现 ToIter，to_iter 返回关联类型 Iter（归约为 VecIntoIter<T>）
    checked_ok(
        "use std::iter::{ToIter, Iterator};\n\
         use std::vec::Vec;\n\
         fn f() -> i32 { let v: Vec<i32> = Vec::new(); let it = v.to_iter(); it.count() }",
    );
    // `type Iter: Iterator;` 约束：impl 的 Iter 不满足 Iterator 应报错
    let msg = check_err(
        "use std::iter::ToIter;\n\
         struct Bad { x: i32 }\n\
         impl ToIter for Bad { type Iter = i32; fn to_iter(self: Self) -> i32 { 0 } }",
    );
    assert!(msg.contains("不满足约束"), "{}", msg);
    // 关联类型满足约束但 to_iter 返回类型不一致应报错
    let msg = check_err(
        "use std::iter::{ToIter, range, Range};\n\
         struct Bad { x: i32 }\n\
         impl ToIter for Bad { type Iter = Range; fn to_iter(self: Self) -> bool { true } }",
    );
    assert!(msg.contains("返回类型与 trait"), "{}", msg);
}

#[test]
fn generic_to_iter_associates_iterator_bound() {
    // 泛型体里 `T::Iter` 由 `type Iter: Iterator;` 约束，能直接调 Iterator 方法
    checked_ok(
        "use std::iter::{ToIter, Iterator};\n\
         fn count_of<T: ToIter>(x: T) -> i32 { let it = x.to_iter(); it.count() }",
    );
    // 带 Iterator bound 的关联类型约束能校验 impl：Iter 不是 Iterator 时报错
    let msg = check_err(
        "use std::iter::{ToIter, Iterator};\n\
         struct Weird { x: i32 }\n\
         impl ToIter for Weird { type Iter = i32; fn to_iter(self: Self) -> i32 { 0 } }\n\
         fn main() -> i32 { 0 }",
    );
    assert!(msg.contains("不满足约束"), "{}", msg);
}

// ======================================================================
// `?` / `??` / `?.` 与 std Option / Result
// ======================================================================

#[test]
fn try_requires_matching_enclosing_return_type() {
    // 曾经的漏洞：`fn f() -> i32 { get()? }` 能通过类型检查。
    let msg = check_err("fn get() -> Option<i32> { Some(1) }\nfn f() -> i32 { get()? }");
    assert!(msg.contains("`?` 用于 Option"), "{}", msg);

    let msg = check_err(
        "use std::error::Error;\nfn may() -> Result<i32, Error> { Ok(1) }\nfn f() -> Option<i32> { let v = may()?; Some(v) }",
    );
    assert!(msg.contains("`?` 用于 Result"), "{}", msg);

    let msg = check_err(
        "use std::error::Error;\nfn may() -> Result<i32, Error> { Ok(1) }\nfn f() -> Result<i32, String> { let v = may()?; Ok(v) }",
    );
    assert!(msg.contains("错误类型"), "{}", msg);

    // 正确用法
    checked_ok(
        "use std::error::Error;\nfn may() -> Result<i32, Error> { Ok(1) }\nfn f() -> Result<i32, Error> { let v = may()?; Ok(v + 1) }",
    );
    checked_ok("fn get() -> Option<i32> { Some(1) }\nfn f() -> Option<i32> { let v = get()?; Some(v + 1) }");
}

#[test]
fn safe_chain_and_coalesce_require_option_and_try_aliases_option() {
    let msg = check_err("struct P { x: i32 }\nfn f(p: P) -> i32 { p?.x ?? 0 }");
    assert!(msg.contains("`?.` 左侧必须是 Option<T>"), "{}", msg);

    let msg = check_err("fn f(x: i32) -> i32 { x ?? 0 }");
    assert!(msg.contains("`??` 左侧必须是 Option<T>"), "{}", msg);

    let msg = check_err("struct P { x: i32 }\nfn f(p: Option<P>) -> i32 { p?.x = 1; 0 }");
    assert!(msg.contains("不能给 `?.`"), "{}", msg);

    // `T?` 在 HIR 层直接归一为 `std::option::Option<T>`，不存在独立的可空类型。
    let hir = lower_ok("fn f(x: i32?) -> i32? { x }");
    let f = hir
        .items
        .iter()
        .find_map(|it| match it {
            HirItem::Function(f) if f.name == "f" => Some(f),
            _ => None,
        })
        .unwrap();
    let expect = konlina_typeck::HType::Named {
        path: vec!["std".into(), "option".into(), "Option".into()],
        args: vec![konlina_typeck::HType::Named {
            path: vec!["i32".into()],
            args: vec![],
        }],
    };
    assert_eq!(f.param_types[0], expect);
    assert_eq!(f.ret.as_ref().unwrap(), &expect);
}

#[test]
fn turbofish_validates_generic_arity_and_bounds() {
    let msg = check_err("fn add(a: i32, b: i32) -> i32 { a + b }\nfn main() { let f = add::<i32>; }");
    assert!(msg.contains("不是泛型函数"), "{}", msg);

    let msg = check_err(
        "fn max<T: Ord>(a: T, b: T) -> T { a }\nfn main() { let f = max::<i32, i32>; }",
    );
    assert!(msg.contains("需要 1 个类型实参"), "{}", msg);

    let msg = check_err(
        "struct NoOrd { x: i32 }\nfn max<T: Ord>(a: T, b: T) -> T { a }\nfn main() { let f = max::<NoOrd>; }",
    );
    assert!(msg.contains("不满足约束 `Ord`"), "{}", msg);

    let msg = check_err("fn main() { let f = nope::<i32>; }");
    assert!(msg.contains("未绑定标识符 `nope`"), "{}", msg);

    checked_ok(
        "fn max<T: Ord>(a: T, b: T) -> T { a }\nfn main() { let f = max::<i32>; let x = f(1, 2); }",
    );
}

#[test]
fn trait_coherence_orphan_and_overlap_rules() {
    // orphan 规则：用户代码不能为外部类型（内建/std）实现外部 trait（std/内建 trait）
    let msg = check_err(
        "use std::iter::Iterator;\n\
         struct Foo { x: i32 }\n\
         impl Iterator for i32 { type Item = i32; fn next(self: &Self) -> bool { true } }",
    );
    assert!(msg.contains("孤儿规则"), "{}", msg);
    // 为用户自定义 trait 实现内建类型是允许的
    checked_ok(
        "trait T { fn f(self: &Self) -> i32; }\n\
         impl T for i32 { fn f(self: &Self) -> i32 { *self } }",
    );
    // 为外部 trait 实现用户类型是允许的（受孤儿规则约束的另一半）
    checked_ok(
        "use std::iter::Iterator;\n\
         use std::option::Option;\n\
         struct C { x: i32 }\n\
         impl Iterator for C { type Item = i32; fn next(self: &Self) -> Option<i32> { None } }",
    );

    // overlap：泛型 impl 与具体 impl 可相交 → 报重叠
    let msg = check_err(
        "trait T { fn f(self: &Self) -> i32; }\n\
         struct W<X> { v: X }\n\
         impl<X> T for W<X> { fn f(self: &Self) -> i32 { 1 } }\n\
         impl T for W<i32> { fn f(self: &Self) -> i32 { 2 } }",
    );
    assert!(msg.contains("泛型 impl 重叠"), "{}", msg);
    // 两个不同具体实例的 impl 当前也不支持（同目标只允许一个 impl）
    let msg = check_err(
        "trait T { fn f(self: &Self) -> i32; }\n\
         struct W<X> { v: X }\n\
         impl T for W<i32> { fn f(self: &Self) -> i32 { 1 } }\n\
         impl T for W<bool> { fn f(self: &Self) -> i32 { 2 } }",
    );
    assert!(msg.contains("重复实现 trait"), "{}", msg);
    // 泛型 impl 对非泛型目标（如 Vec 上的 Iterator 适配器）不应误报重叠
    checked_ok(
        "use std::iter::{Iterator, ToIter};\n\
         use std::vec::Vec;\n\
         struct Pair<I> { inner: I }\n\
         impl<I: Iterator> Iterator for Pair<I> {\n\
             type Item = I::Item;\n\
             fn next(self: &Self) -> Option<I::Item> { self.inner.next() }\n\
         }\n\
         fn f(v: Vec<i32>) -> i32 { let p = Pair { inner: v.to_iter() }; p.count() }",
    );

    // blanket impl（目标是类型参数）明确拒绝
    let msg = check_err(
        "trait T { fn f(self: &Self) -> i32; }\n\
         impl<X> T for X { fn f(self: &Self) -> i32 { 1 } }",
    );
    assert!(msg.contains("blanket impl"), "{}", msg);
}

#[test]
fn trait_assoc_type_defaults_and_duplicate_binding() {
    // trait 侧关联类型默认值，impl 可省略 `type Item`
    checked_ok(
        "trait MyIter {\n\
             type Item = i32;\n\
             fn next(self: &Self) -> Option<Self::Item>;\n\
         }\n\
         struct C { n: i32 }\n\
         impl MyIter for C { fn next(self: &Self) -> Option<i32> { Some(self.n) } }\n\
         fn f() -> i32 { let c = C { n: 1 }; c.next().unwrap_or(0) }",
    );
    // 默认值引用 Self
    checked_ok(
        "trait Same { type Item = Self; fn me(self: &Self) -> Self::Item; }\n\
         struct P { x: i32 }\n\
         impl Same for P { fn me(self: &Self) -> P { P { x: 1 } } }",
    );
    // 无默认值时仍要求 impl 绑定
    let msg = check_err(
        "trait MyIter { type Item; fn next(self: &Self) -> Self::Item; }\n\
         struct C { n: i32 }\n\
         impl MyIter for C { fn next(self: &Self) -> i32 { 1 } }",
    );
    assert!(msg.contains("缺少关联类型"), "{}", msg);
    // 同一 impl 重复绑定关联类型应报错
    let msg = check_err(
        "trait MyIter { type Item; fn next(self: &Self) -> Self::Item; }\n\
         struct C { n: i32 }\n\
         impl MyIter for C { type Item = i32; type Item = i32; fn next(self: &Self) -> i32 { 1 } }",
    );
    assert!(msg.contains("重复绑定关联类型"), "{}", msg);
}

#[test]
fn iter_collect_returns_vec_of_item() {
    // 默认方法 `collect` 的返回类型为 `Vec<Self::Item>`，随迭代器单态化解析
    checked_ok(
        "use std::iter::{Iterator, range};\n\
         use std::vec::Vec;\n\
         fn f() -> Vec<i32> { range(0, 3).map(|x| x * 2).collect() }\n\
         fn g(v: Vec<i32>) -> i32 { v.to_iter().filter(|x| x > 1).collect().len() }",
    );
    // 返回类型不匹配应报错
    let msg = check_err(
        "use std::iter::{Iterator, range};\n\
         fn f() -> i32 { range(0, 3).collect() }",
    );
    assert!(msg.contains("type mismatch") || msg.contains("不匹配") || msg.contains("类型"), "{}", msg);
}

#[test]
fn hashmap_generic_methods_typecheck() {
    // 泛型结构体 + 泛型 impl 方法：K: Eq + Hash 约束下调用 insert/get/len
    checked_ok(
        "use std::hashmap::HashMap;\n\
         use std::hash::Hash;\n\
         fn f() -> i32 {\n\
             let m: HashMap<i32, i32> = HashMap::new();\n\
             m.insert(1, 2);\n\
             m.get(1).unwrap_or(0)\n\
         }\n\
         fn g() -> i32 {\n\
             let m: HashMap<String, i32> = HashMap::new();\n\
             m.insert(\"a\", 1);\n\
             m.len()\n\
         }",
    );
    // 泛型函数中使用 HashMap 并返回 Option<V>
    checked_ok(
        "use std::hashmap::HashMap;\n\
         use std::hash::Hash;\n\
         use std::option::Option;\n\
         fn put<K: Eq + Hash, V>(k: K, v: V) -> Option<V> {\n\
             let m: HashMap<K, V> = HashMap::new();\n\
             m.insert(k, v)\n\
         }",
    );
}

#[test]
fn ordmap_generic_methods_typecheck() {
    // 泛型结构体 + Eq + Hash 约束：i32/String 键均可
    checked_ok(
        "use std::ordmap::OrdMap;\n\
         use std::hash::Hash;\n\
         fn f() -> i32 {\n\
             let m: OrdMap<i32, i32> = OrdMap::new();\n\
             m.insert(2, 1);\n\
             m.insert(1, 2);\n\
             m.get(1).unwrap_or(0)\n\
         }\n\
         fn g() -> i32 {\n\
             let m: OrdMap<String, i32> = OrdMap::new();\n\
             m.insert(\"b\", 1);\n\
             m.insert(\"a\", 2);\n\
             m.len()\n\
         }",
    );
    // 泛型函数中使用 OrdMap
    checked_ok(
        "use std::ordmap::OrdMap;\n\
         use std::hash::Hash;\n\
         use std::option::Option;\n\
         fn put<K: Eq + Hash, V>(k: K, v: V) -> Option<V> {\n\
             let m: OrdMap<K, V> = OrdMap::new();\n\
             m.insert(k, v)\n\
         }",
    );
}

// ======================================================================
// 整数字面量按期望类型定型（双向检查）
// ======================================================================

#[test]
fn integer_literals_follow_expected_type() {
    // let 标注 / 返回类型 / 实参 / 结构体字段 / 闭包 / 数组 / 元组
    checked_ok("fn f() -> i64 { let x: i64 = 10; x }");
    checked_ok(
        "fn take(x: i64) -> i64 { x }\n\
         fn f() -> i64 { take(10) + take(-1) + take(2147483648) }",
    );
    checked_ok(
        "struct B { v: i64, t: i64 }\n\
         fn f() -> i64 { let b = B { v: 5000000000, t: 7 }; b.v + b.t }",
    );
    checked_ok("fn f() -> i64 { let g: fn(i64) -> i64 = |n| n + 1; g(10) }");
    checked_ok("fn f() -> i64 { let xs: List<i64> = [1, 2, 3000000000]; xs[2] }");
    checked_ok("fn f() -> (i64, i64) { (1, 2) }");

    // 泛型构造器 / 泛型函数：期望类型先把类型变量定下来（`Some(10)` 的 10 按 i64）
    checked_ok(
        "fn f() -> i64 { let o: Option<i64> = Some(10); o ?? 0 }",
    );
    checked_ok(
        "fn f() -> i64 { let x: Option<i64> = Some(10); match x { Some(v) => v, None => 0 } }",
    );
    checked_ok("fn id<T>(x: T) -> T { x }\nfn f() -> i64 { let z: i64 = id(10); z }");

    // 二元运算两侧、if 分支、赋值：一侧为 i64 时字面量跟随
    checked_ok(
        "fn f() -> i64 {\n\
             let x: i64 = 100;\n\
             let a: i64 = if x == 10 { 1 } else { 2 };\n\
             let b: i64 = if 10 == x { 1 } else { 2 };\n\
             let c: i64 = if 1 + x == 101 { 1 } else { 2 };\n\
             let d: i64 = if 10 < x { 1 } else { 2 };\n\
             x + a + b + c + d\n\
         }",
    );
    checked_ok("fn f() -> i64 { let mut x: i64 = 0; x = 10; x }");

    // `as` 到数值类型时字面量按目标类型定型（大常量不按 i32 截断）
    checked_ok("fn f() -> i64 { 2654435761 as i64 }");
    checked_ok("fn f() -> i32 { (42 as i64) as i32 }");
    checked_ok("fn f() -> f64 { (5 as f64) / (2 as f64) }");

    // 未标注时仍默认 i32
    checked_ok("fn f() -> i32 { let x = 10; x }");
    let msg = check_err("fn f() -> i64 { let x = 10; x }");
    assert!(msg.contains("mismatch") || msg.contains("Mismatch"), "{}", msg);

    // const 标注同样作为期望类型
    checked_ok("const N: i64 = 10;\nfn f() -> i64 { N }");

    // 越界字面量按目标类型报错（默认 i32）
    for (src, needle) in [
        ("fn f() { let x: i8 = 200; }", "超出 i8 的范围"),
        ("fn f() { let x: i8 = -129; }", "超出 i8 的范围"),
        ("fn f() { let x: u8 = -1; }", "超出 u8 的范围"),
        ("fn f() { let x = 2147483648; }", "超出 i32 的范围"),
        ("fn take(x: i8) -> i8 { x }\nfn f() { take(200); }", "超出 i8 的范围"),
    ] {
        let msg = check_err(src);
        assert!(msg.contains(needle), "{} => {}", src, msg);
    }
    // 边界值合法
    checked_ok("fn f() -> i8 { let x: i8 = -128; x }");
    checked_ok("fn f() -> i32 { let x: i32 = -2147483648; x }");
    checked_ok("fn f() -> i64 { let x: i64 = 9223372036854775807; x }");

    // i64 与 i32 仍不混用
    let msg = check_err("fn f() { let x: i64 = 10; let y: i32 = x; }");
    assert!(msg.contains("mismatch") || msg.contains("Mismatch"), "{}", msg);
}

#[test]
fn bigint_operators_and_methods_typecheck() {
    checked_ok(
        "use std::bigint::BigInt;\n\
         fn f() -> String {\n\
             let a = BigInt::from_i32(10);\n\
             let b = BigInt::parse(\"12345678901234567890\").unwrap_or(BigInt::zero());\n\
             let c = a + b * BigInt::from_i64(2) - a;\n\
             let q = c / a;\n\
             let r = c % a;\n\
             let ok = (a == b) || (a != b) || (a < b) || (a <= b) || (a > b) || (a >= b);\n\
             let n = if ok { q.abs() } else { r.neg() };\n\
             let p = n.pow(3);\n\
             let m = match p.div_rem(&a) { Some(d) => d.quot + d.rem, None => BigInt::zero() };\n\
             m.to_string()\n\
         }",
    );
    // 非数值/非 BigInt 类型仍拒绝
    let msg = check_err(
        "use std::bigint::BigInt;\nfn f() -> i32 { let a = BigInt::from_i32(1); a + 1 }",
    );
    assert!(msg.contains("mismatch") || msg.contains("Mismatch"), "{}", msg);
}

#[test]
fn method_call_wins_over_non_function_field() {
    // 字段 `message: String` 与方法 `message()` 同名：调用按方法解析，字段访问仍取字段
    checked_ok(
        "use std::error::{new as error, Error};\n\
         fn f() -> String {\n\
             let e = error(\"x\");\n\
             let a = e.message();\n\
             let b = e.message;\n\
             a + b\n\
         }",
    );
    // 函数类型的结构体字段仍按函数值调用
    checked_ok(
        "struct S { f: fn(i32) -> i32 }\n\
         fn g(x: i32) -> i32 { x + 1 }\n\
         fn h() -> i32 { let s = S { f: g }; s.f(1) }",
    );
}

#[test]
fn exhaustiveness_handles_projected_scrutinee_and_recursive_enums() {
    // for-in 脱糖后的 scrutinee 是关联类型投影，穷尽性检查前需先归约，否则元组模式误报非穷尽
    checked_ok(
        "use std::vec::Vec;\n\
         fn f(xs: Vec<(i32, i32)>) -> i32 {\n\
             let mut s = 0;\n\
             for p in xs { match p { (a, b) => { s = s + a + b; } } }\n\
             s\n\
         }",
    );
    // 递归枚举在穷尽性检查中不能无限展开
    checked_ok(
        "enum Nat { Z, S(Nat) }\n\
         fn f(n: Nat) -> i32 { match n { Nat::Z => 0, Nat::S(p) => 1 + f(p) } }",
    );
    checked_ok(
        "enum Nat { Z, S(Nat) }\n\
         fn f(n: Nat) -> i32 { if let Nat::S(p) = n { 1 + f(p) } else { 0 } }",
    );
    // 真正缺失分支仍需报错
    let msg = check_err(
        "enum Nat { Z, S(Nat) }\n\
         fn f(n: Nat) -> i32 { match n { Nat::S(p) => 1 + f(p) } }",
    );
    assert!(msg.contains("Nat::Z") || msg.contains("non-exhaustive") || msg.contains("不穷尽") || msg.contains("未覆盖"), "{}", msg);
}

#[test]
fn cast_literals_in_small_int_range_and_coalesce_right_assoc() {
    // 范围内字面量按默认 i32 定型再由 `as` 截断，不应报范围错误
    checked_ok("fn f() -> i32 { (200 as i8) as i32 + (300 as u8) as i32 + (-1 as u16) as i32 }");
    // 右结合：a ?? (b ?? c)
    checked_ok(
        "fn f(a: Option<i32>, b: Option<i32>, c: i32) -> i32 { a ?? b ?? c }",
    );
    // 左结合会要求 b ?? c 的结果为 Option<i32>，这里应能通过（右结合语义）
    let msg = check_err("fn f(a: Option<i32>, b: i32, c: i32) -> i32 { a ?? b ?? c }");
    assert!(msg.contains("Option") || msg.contains("??"), "{}", msg);
}

#[test]
fn tuple_field_access_typechecks_and_rejects_out_of_range() {
    checked_ok(
        "struct P { x: i32 }\n\
         fn f(p: &(i32, P), q: ((i32, i32), bool)) -> i32 { p.0 + p.1.x + q.0.1 }",
    );
    let msg = check_err("fn f(t: (i32, i32)) -> i32 { t.5 }");
    assert!(msg.contains("no field `5`") || msg.contains("超出范围"), "{}", msg);
    let msg = check_err("fn f(t: (i32, i32)) -> i32 { t.x }");
    assert!(msg.contains("no field `x`") || msg.contains("元组"), "{}", msg);
}

#[test]
fn float_remainder_and_large_int_literal_casts_typecheck() {
    checked_ok("fn f() -> f64 { 7.5 % 2.0 + (1.0 % 3.0) }");
    checked_ok("fn f() -> i32 { (5000000000 as u8) as i32 + (200 as i8) as i32 }");
    checked_ok("fn f() -> i64 { 5000000000 as i64 + (-5000000000 as i64) }");
    checked_ok("fn f() -> f64 { 5000000000 as f64 }");
    checked_ok("fn f() -> i32 { 5000000000 as i32 }");
}

#[test]
fn bitwise_ops_require_matching_integer_types() {
    // 位运算不再硬编码 i32：要求两侧同一整数类型
    checked_ok("fn f(a: u8, b: u8) -> u8 { a & b }");
    checked_ok("fn f(a: i64, b: i64) -> i64 { a | b }");
    checked_ok("fn f() -> u16 { (7 as u16) & (3 as u16) }");
    let msg = check_err("fn f(a: u8, b: i32) -> i32 { (a & b) as i32 }");
    assert!(msg.contains("mismatch"), "{}", msg);
}

#[test]
fn unknown_field_and_method_on_known_types_are_errors() {
    // 已知结构体缺字段/缺方法不能再静默接受
    let msg = check_err("struct P { x: i32 }\nfn f(p: P) -> i32 { p.y }");
    assert!(msg.contains("no field") || msg.contains("y"), "{}", msg);
    let msg = check_err("struct P { x: i32 }\nfn f(p: P) -> i32 { p.nope() }");
    assert!(msg.contains("nope") || msg.contains("no field") || msg.contains("method"), "{}", msg);
    let msg = check_err("fn f(p: *mut i32) -> i32 { p.whatever() }");
    assert!(msg.contains("whatever") || msg.contains("no field") || msg.contains("method"), "{}", msg);
}

#[test]
fn container_equality_respects_element_bounds() {
    checked_ok("fn f(a: Option<i32>, b: Option<i32>) -> bool { a == b }");
    checked_ok("fn f(a: Result<i32, i32>, b: Result<i32, i32>) -> bool { a == b }");
    checked_ok("fn f(a: List<i32>, b: List<i32>) -> bool { a == b }");
    checked_ok("use std::hashmap::HashMap;\nfn f(m: HashMap<u32, i32>) -> bool { m.contains_key(1 as u32) }");
    checked_ok("use std::hashmap::HashMap;\nuse std::option::Option;\nfn f(m: HashMap<Option<i32>, i32>) -> bool { m.contains_key(Some(1)) }");
    // 元素类型不满足 Eq 时 Option<Q> 不应被当作满足 Eq
    let msg = check_err(
        "struct Q { v: i32 }\nuse std::option::Option;\nfn f(a: Option<Q>, b: Option<Q>) -> bool { a == b }",
    );
    assert!(msg.contains("Eq"), "{}", msg);
}

#[test]
fn match_and_if_arm_literals_inherit_previous_arm_type() {
    checked_ok("use std::option::Option;\nfn f(o: Option<u32>) -> u32 { match o { Some(v) => v / (2 as u32), None => 0 } }");
    checked_ok("fn f(x: u32) -> u32 { if true { x } else { 0 } }");
    checked_ok("fn f(x: i64) -> i64 { match true { true => x, false => 0 } }");
}

#[test]
fn tuple_equality_is_structural_and_respects_element_bounds() {
    checked_ok("fn f(a: (i32, i32), b: (i32, i32)) -> bool { a == b }");
    checked_ok("fn f(a: (i32, String), b: (i32, String)) -> bool { a != b }");
    checked_ok("fn f(a: (i32, (i32, bool))) -> bool { a == (1, (2, true)) }");
    checked_ok("use std::option::Option;\nfn f(a: Option<(i32, i32)>) -> bool { a == Some((1, 2)) }");
    checked_ok("fn f(a: List<(i32, i32)>) -> bool { a == a }");
    let msg = check_err("struct Q { v: i32 }\nfn f(a: (i32, Q), b: (i32, Q)) -> bool { a == b }");
    assert!(msg.contains("Eq"), "{}", msg);
    let msg = check_err("fn f(a: (i32, i32), b: (i32, i32, i32)) -> bool { a == b }");
    assert!(msg.contains("arity") || msg.contains("mismatch"), "{}", msg);
}
