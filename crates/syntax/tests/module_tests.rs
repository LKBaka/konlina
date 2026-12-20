use konlina_syntax::ast::*;
use konlina_syntax::module::{load_program, ModuleTable, ResolveOutcome};
use konlina_syntax::{parse, parse_with_recovery};
use std::fs;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

fn temp_dir(tag: &str) -> PathBuf {
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
    let dir = std::env::temp_dir().join(format!(
        "konlina_modtest_{}_{}_{}",
        tag,
        std::process::id(),
        nanos
    ));
    fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn parses_mod_inline_and_external() {
    let p = parse("mod a { fn f() -> i32 { 1 } } mod b;").unwrap();
    assert_eq!(p.items.len(), 2);
    match &p.items[0] {
        Item::Mod(m) => {
            assert_eq!(m.name, "a");
            assert!(!m.external);
            assert_eq!(m.items.len(), 1);
        }
        other => panic!("{:?}", other),
    }
    match &p.items[1] {
        Item::Mod(m) => {
            assert_eq!(m.name, "b");
            assert!(m.external);
            assert!(m.items.is_empty());
        }
        other => panic!("{:?}", other),
    }
}

#[test]
fn parses_trait_and_impl_members() {
    let src = r#"
trait Show: Eq + Clone {
    type Output;
    fn show(&self) -> String;
    fn debug(&self) -> i32 { 0 }
}
struct Point { x: i32 }
impl Show for Point {
    type Output = i32;
    fn show(&self) -> String { "p" }
}
"#;
    let p = parse(src).unwrap();
    let t = match &p.items[0] {
        Item::Trait(t) => t,
        other => panic!("{:?}", other),
    };
    assert_eq!(t.name, "Show");
    assert_eq!(t.supertraits.len(), 2);
    assert_eq!(t.assoc_types.len(), 1);
    assert_eq!(t.assoc_types[0].name, "Output");
    assert_eq!(t.methods.len(), 2);
    assert!(t.methods[0].body.is_none());
    assert!(t.methods[1].body.is_some());
    assert_eq!(t.methods[0].params.len(), 1);
    assert!(matches!(t.methods[0].params[0].ty, Type::Ref { .. }));

    let im = match &p.items[2] {
        Item::Impl(im) => im,
        other => panic!("{:?}", other),
    };
    assert_eq!(im.assoc_types.len(), 1);
    assert_eq!(im.assoc_types[0].0, "Output");
    assert_eq!(im.methods.len(), 1);
}

#[test]
fn parses_use_forms() {
    let p = parse(
        "use a::b::c;\nuse a::b::{c, d as e};\nuse a::b::*;\nuse x as y;",
    )
    .unwrap();
    let uses: Vec<&UseDecl> = p
        .items
        .iter()
        .map(|i| match i {
            Item::Use(u) => u,
            other => panic!("{:?}", other),
        })
        .collect();
    assert_eq!(uses[0].path, vec!["a", "b"]);
    assert_eq!(uses[0].items[0].name, "c");

    assert_eq!(uses[1].path, vec!["a", "b"]);
    assert_eq!(uses[1].items.len(), 2);
    assert_eq!(uses[1].items[0].name, "c");
    assert_eq!(uses[1].items[1].name, "d");
    assert_eq!(uses[1].items[1].alias.as_deref(), Some("e"));

    assert_eq!(uses[2].path, vec!["a", "b"]);
    assert_eq!(uses[2].items[0].name, "*");

    assert!(uses[3].path.is_empty());
    assert_eq!(uses[3].items[0].name, "x");
    assert_eq!(uses[3].items[0].alias.as_deref(), Some("y"));
}

#[test]
fn parser_collects_multiple_errors_and_recovers() {
    let src = r#"
fn a() -> i32 { let x = ; 1 }
fn b() -> i32 { let y = ; 2 }
fn c() -> i32 { 3 }
"#;
    let (program, errors) = parse_with_recovery(src).unwrap();
    assert!(errors.len() >= 2, "应收集到多个语法错误: {:?}", errors);
    let names: Vec<String> = program
        .items
        .iter()
        .filter_map(|i| match i {
            Item::Function(f) => Some(f.name.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(names, vec!["a", "b", "c"], "出错后仍应恢复出后续函数");
}

#[test]
fn loader_expands_external_module_files() {
    let dir = temp_dir("loader");
    fs::write(
        dir.join("main.kon"),
        "mod util;\nmod inline { pub fn two() -> i32 { 2 } }\nfn main() -> i32 { util::one() }\n",
    )
    .unwrap();
    fs::write(dir.join("util.kon"), "pub fn one() -> i32 { 1 }\n").unwrap();

    let program = load_program(&dir.join("main.kon")).unwrap();
    assert_eq!(program.items.len(), 3);
    match &program.items[0] {
        Item::Mod(m) => {
            assert_eq!(m.name, "util");
            assert!(!m.external);
            assert_eq!(m.items.len(), 1);
            assert!(matches!(m.items[0], Item::Function(ref f) if f.name == "one"));
        }
        other => panic!("{:?}", other),
    }

    // 目录式模块 `sub/mod.kon`
    let sub = dir.join("pkg");
    fs::create_dir_all(&sub).unwrap();
    fs::write(sub.join("mod.kon"), "pub fn f() -> i32 { 3 }\n").unwrap();
    fs::write(dir.join("main2.kon"), "mod pkg;\n").unwrap();
    let p2 = load_program(&dir.join("main2.kon")).unwrap();
    match &p2.items[0] {
        Item::Mod(m) => assert_eq!(m.items.len(), 1),
        other => panic!("{:?}", other),
    }

    // 缺失模块报错含查找路径提示
    fs::write(dir.join("bad.kon"), "mod nope;\n").unwrap();
    let err = load_program(&dir.join("bad.kon")).unwrap_err();
    assert!(err.message.contains("找不到模块 `nope`"), "{}", err.message);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn module_table_resolves_imports_and_visibility() {
    let src = r#"
mod math {
    pub fn add(a: i32, b: i32) -> i32 { a + b }
    fn secret() -> i32 { 0 }
    pub struct Vec2 { x: i32 }
}
mod app {
    use crate::math::add as sum;
    use crate::math::*;
    pub fn run() -> i32 { sum(1, 2) }
}
"#;
    let program = parse(src).unwrap();
    let table = ModuleTable::build(&program).unwrap();
    let app = vec!["app".to_string()];
    let math = vec!["math".to_string()];
    let root: Vec<String> = Vec::new();

    // 别名导入 + 通配导入
    match table.resolve_path(&app, &["sum".to_string()]) {
        ResolveOutcome::Found(e) => assert_eq!(e.canonical, vec!["math", "add"]),
        other => panic!("{:?}", other),
    }
    match table.resolve_path(&app, &["add".to_string()]) {
        ResolveOutcome::Found(e) => assert_eq!(e.canonical, vec!["math", "add"]),
        other => panic!("glob 导入应可用: {:?}", other),
    }
    // 私有项不会被 glob 导入
    assert!(!matches!(
        table.resolve_path(&app, &["secret".to_string()]),
        ResolveOutcome::Found(_)
    ));
    // 私有项在声明模块内可见，外部访问被拒绝
    assert!(matches!(
        table.resolve_path(&math, &["secret".to_string()]),
        ResolveOutcome::Found(_)
    ));
    assert!(matches!(
        table.resolve_path(&app, &["math".to_string(), "secret".to_string()]),
        ResolveOutcome::Private(_)
    ));
    // 未知多段路径视为外部库
    let ext = table.resolve_path(&root, &["std".to_string(), "fs".to_string(), "read".to_string()]);
    assert!(matches!(ext, ResolveOutcome::External(p) if p.join("::") == "std::fs::read"));
}

#[test]
fn module_table_pub_use_reexports_and_import_errors() {
    let ok_src = r#"
mod a { pub fn f() -> i32 { 1 } }
mod b { pub use crate::a::f; }
mod c {
    use crate::b::f;
    fn g() -> i32 { f() }
}
"#;
    let program = parse(ok_src).unwrap();
    let table = ModuleTable::build(&program).unwrap();
    match table.resolve_path(&["c".to_string()], &["f".to_string()]) {
        ResolveOutcome::Found(e) => assert_eq!(e.canonical, vec!["a", "f"]),
        other => panic!("pub use 重导出应可解析: {:?}", other),
    }

    // 导入私有项报错
    let priv_src = r#"
mod a { fn hidden() -> i32 { 1 } }
mod b { use crate::a::hidden; }
"#;
    let err = ModuleTable::build(&parse(priv_src).unwrap()).unwrap_err();
    assert!(err.message.contains("私有"), "{}", err.message);

    // 成员不存在报错（已知模块前缀）
    let missing_src = r#"
mod a { pub fn f() -> i32 { 1 } }
mod b { use crate::a::nope; }
"#;
    let err = ModuleTable::build(&parse(missing_src).unwrap()).unwrap_err();
    assert!(err.message.contains("成员不存在"), "{}", err.message);

    // 重名冲突
    let dup_src = "fn f() -> i32 { 1 }\nfn f() -> i32 { 2 }\n";
    let err = ModuleTable::build(&parse(dup_src).unwrap()).unwrap_err();
    assert!(err.message.contains("重复定义"), "{}", err.message);
}

#[test]
fn std_tree_loads_from_search_root_and_only_when_referenced() {
    let dir = temp_dir("stdload");
    let std_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../std");
    let cfg = konlina_syntax::LoaderConfig { std_dir: Some(std_dir) };

    let main_path = dir.join("main.kon");
    fs::write(
        &main_path,
        "use std::math::abs_i32 as abs;\nfn main() -> i32 { abs(-3) }\n",
    )
    .unwrap();
    let program = konlina_syntax::load_program_with_config(&main_path, &cfg).unwrap();
    let std_mod = program
        .items
        .iter()
        .find_map(|i| match i {
            Item::Mod(m) if m.name == "std" => Some(m),
            _ => None,
        })
        .expect("引用 std:: 后应自动注入 std 根模块");
    assert!(std_mod.is_pub);
    assert!(!std_mod.external);
    assert!(std_mod
        .items
        .iter()
        .any(|i| matches!(i, Item::Mod(m) if m.name == "math" && !m.external)));

    // 未引用 std 的程序不注入标准库
    let plain = dir.join("plain.kon");
    fs::write(&plain, "fn main() -> i32 { 0 }\n").unwrap();
    let p2 = konlina_syntax::load_program_with_config(&plain, &cfg).unwrap();
    assert_eq!(p2.items.len(), 1);
    assert!(!p2.items.iter().any(|i| matches!(i, Item::Mod(m) if m.name == "std")));

    // 显式 `mod std;` 也能从标准库搜索根定位
    let explicit = dir.join("explicit.kon");
    fs::write(
        &explicit,
        "mod std;\nuse std::math::max_i32 as max_i32;\nfn main() -> i32 { max_i32(1, 2) }\n",
    )
    .unwrap();
    let p3 = konlina_syntax::load_program_with_config(&explicit, &cfg).unwrap();
    assert!(p3.items.iter().any(|i| matches!(
        i,
        Item::Mod(m) if m.name == "std" && !m.external && !m.items.is_empty()
    )));

    // 显式指定无效 std 目录应报错
    let bad = konlina_syntax::LoaderConfig { std_dir: Some(dir.join("missing_std")) };
    let err = konlina_syntax::load_program_with_config(&explicit, &bad).unwrap_err();
    assert!(err.message.contains("mod.kon"), "{}", err.message);
    let _ = fs::remove_dir_all(&dir);
}
