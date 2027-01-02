//! 端到端测试：源码 → 可执行文件 → 运行，核对输出与退出码。

use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

fn unique_dir(tag: &str) -> PathBuf {
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
    let dir = std::env::temp_dir().join(format!(
        "konlina_e2e_{}_{}_{}",
        tag,
        std::process::id(),
        nanos
    ));
    fs::create_dir_all(&dir).unwrap();
    dir
}

/// 刚链接出的 exe 可能被杀毒软件短暂占用，遇到 PermissionDenied 时重试。
fn run_exe(exe: &std::path::Path) -> std::process::Output {
    let mut last = None;
    for _ in 0..30 {
        match Command::new(exe).output() {
            Ok(out) => return out,
            Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
                last = Some(e);
                std::thread::sleep(Duration::from_millis(150));
            }
            Err(e) => panic!("无法运行 {}: {}", exe.display(), e),
        }
    }
    panic!("无法运行 {}: {:?}", exe.display(), last);
}

fn build_and_run(tag: &str, src: &str) -> (i32, String) {
    let dir = unique_dir(tag);
    let exe = dir.join("prog.exe");
    konlinac::build_executable(src, &exe).unwrap_or_else(|e| panic!("构建失败:\n{}", e));
    let out = run_exe(&exe);
    let _ = fs::remove_dir_all(&dir);
    let code = out.status.code().unwrap_or(-1);
    let stdout = String::from_utf8_lossy(&out.stdout).to_string();
    let stderr = String::from_utf8_lossy(&out.stderr).to_string();
    (code, format!("{}{}", stdout, stderr))
}

/// 写临时入口文件、带仓库 std/ 配置编译并运行。
fn build_and_run_std(tag: &str, src: &str) -> (i32, String) {
    let dir = unique_dir(tag);
    let main_path = dir.join("main.kon");
    let exe = dir.join("prog.exe");
    fs::write(&main_path, src).unwrap();
    let cfg = konlina_syntax::LoaderConfig { std_dir: Some(workspace_std_dir()) };
    konlinac::build_executable_file_with_config(&main_path, &exe, &cfg)
        .unwrap_or_else(|e| panic!("构建失败:\n{}", e));
    let out = run_exe(&exe);
    let _ = fs::remove_dir_all(&dir);
    let code = out.status.code().unwrap_or(-1);
    let stdout = String::from_utf8_lossy(&out.stdout).to_string();
    let stderr = String::from_utf8_lossy(&out.stderr).to_string();
    (code, format!("{}{}", stdout, stderr))
}

#[test]
fn compiles_and_runs_scalar_program() {
    let src = r#"
fn fib(n: i32) -> i32 {
    if n < 2 { n } else { fib(n - 1) + fib(n - 2) }
}

fn classify(n: i32) -> i32 {
    match n {
        0 => 10,
        1 | 2 => 20,
        x if x < 0 => -x,
        _ => n * 100,
    }
}

fn count_down(n: i32) -> i32 {
    let acc = 0;
    let i = n;
    while i > 0 {
        acc = acc + i;
        i = i - 1;
    }
    acc
}

fn main() -> i32 {
    print("fib="); print(fib(10)); print("\n");
    print(classify(2)); print(","); print(classify(-7)); print(","); print(classify(3)); print("\n");
    print(count_down(5)); print("\n");
    print(1.5 * 2.0); print(" "); print(7 / 2); print(" "); print(7 % 2); print("\n");
    print(false && (1 / 0 == 0)); print(" "); print(true || (1 / 0 == 0)); print("\n");
    42
}
"#;
    let (code, out) = build_and_run("scalar", src);
    assert_eq!(
        out,
        "fib=55\n20,7,300\n15\n3 3 1\nfalse true\n",
        "程序输出不符合预期"
    );
    assert_eq!(code, 42, "main 返回值应成为进程退出码");
}

#[test]
fn handles_char_while_continue_and_assignment() {
    let src = r#"
fn main() -> i32 {
    print('K'); print('o'); print('\n');
    let i = 0;
    let total = 0;
    while i < 10 {
        i = i + 1;
        if i % 2 == 0 { continue; }
        total = total + i;
    }
    print(total); print("\n");
    print((16.0).sqrt()); print("\n");
    0
}
"#;
    let (code, out) = build_and_run("loop", src);
    assert_eq!(out, "Ko\n25\n4\n");
    assert_eq!(code, 0);
}

#[test]
fn cli_builds_executable_with_output_flag() {
    let dir = unique_dir("cli");
    let src_path = dir.join("hello.kon");
    fs::write(
        &src_path,
        "fn main() -> i32 { print(\"cli-\"); print(3 + 4); print(\"\\n\"); 7 }",
    )
    .unwrap();
    let exe = dir.join("hello.exe");

    let out = Command::new(env!("CARGO_BIN_EXE_konlinac"))
        .arg(&src_path)
        .arg("-o")
        .arg(&exe)
        .output()
        .expect("无法启动 konlinac");
    assert!(
        out.status.success(),
        "konlinac 失败: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let ran = run_exe(&exe);
    assert_eq!(String::from_utf8_lossy(&ran.stdout), "cli-7\n");
    assert_eq!(ran.status.code(), Some(7));
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn reports_type_error_and_unsupported_feature() {
    let err = konlinac::compile_object("fn main() -> i32 { true }").unwrap_err();
    assert!(err.contains("类型错误"), "{}", err);

    // 闭包现已支持：可正常编译为目标文件
    konlinac::compile_object("fn main() -> i32 { let f = |x: i32| x + 1; 0 }")
        .unwrap_or_else(|e| panic!("闭包编译失败：{}", e));
}

#[test]
fn closures_capture_and_call_as_function_values() {
    let src = r#"
struct Handler {
    f: fn(i32) -> i32,
}

fn apply(f: fn(i32) -> i32, x: i32) -> i32 {
    f(x)
}

fn main() -> i32 {
    let n = 5;
    let add = |x: i32| x + n;
    let h = Handler { f: |x: i32| x * 2 };
    print(add(10)); print(" ");
    print((h.f)(21)); print(" ");
    // 参数类型由使用处推断
    let inferred = |x| x + 7;
    print(apply(inferred, 35)); print("\n");
    // 方法调用的 callee 也是 Field(Fun)，不能误判为函数值字段
    print((16.0).sqrt()); print("\n");
    0
}
"#;
    let (code, out) = build_and_run("closure", src);
    assert_eq!(out, "15 42 42\n4\n");
    assert_eq!(code, 0);
}

#[test]
fn closures_mutate_captured_cells_and_share_with_outer_scope() {
    let src = r#"
struct Counter {
    n: i32,
}

fn make_counter() -> fn(i32) -> i32 {
    let n = 0;
    |x: i32| { n = n + x; n }
}

fn main() -> i32 {
    let n = 0;
    let inc = |x: i32| { n = n + x; n };
    print(inc(1)); print(" ");
    print(inc(2)); print(" ");
    print(n); print("\n");

    // `&` 取址也触发按引用捕获
    let m = 10;
    let add = |x: i32| { let r = &m; *r = *r + x; };
    add(5);
    print(m); print("\n");

    // 复合值字段写入共享
    let c = Counter { n: 0 };
    let bump = |x: i32| { c.n = c.n + x; };
    bump(3); bump(4);
    print(c.n); print("\n");

    // 函数参数被闭包可变捕获
    let g = make_counter();
    print(g(10)); print(" "); print(g(1)); print("\n");
    0
}
"#;
    let (code, out) = build_and_run("closure_mut", src);
    assert_eq!(out, "1 3 3\n15\n7\n10 11\n");
    assert_eq!(code, 0);
}

#[test]
fn nested_closures_share_captured_cell() {
    let src = r#"
fn main() -> i32 {
    let n = 0;
    let outer = |x: i32| {
        let inner = |y: i32| { n = n + y; };
        inner(x);
        n
    };
    print(outer(2)); print(" ");
    print(outer(3)); print(" ");
    print(n); print("\n");

    let a = 7;
    let b = 1;
    let f = |x: i32| { b = b + 1; a + b + x };
    print(f(0)); print(" "); print(f(0)); print(" ");
    print(a); print(" "); print(b); print("\n");
    0
}
"#;
    let (code, out) = build_and_run("closure_nested_mut", src);
    assert_eq!(out, "2 5 5\n9 10 7 3\n");
    assert_eq!(code, 0);
}

#[test]
fn closure_capture_survives_gc() {
    let src = r#"
use std::gc::collect;

fn main() -> i32 {
    let s = "ab" + "cd";
    let f = |x: i32| s.len() + x;
    collect();
    print(f(1)); print("\n");
    0
}
"#;
    let (code, out) = build_and_run_std("closure_gc", src);
    assert_eq!(out, "5\n");
    assert_eq!(code, 0);
}

#[test]
fn example_demo_compiles() {
    let src = include_str!("../../../examples/demo.kon");
    let (_code, out) = build_and_run("demo", src);
    assert!(out.contains("hello from konlina"));
    assert!(out.contains("fact(10) = 3628800"));
    assert!(out.contains("sum_to   = 5050"));
    assert!(out.contains("classify = 100 200 7 50"));
}

#[test]
fn compiles_multi_file_modules_with_use() {
    let dir = unique_dir("modules");
    let main_path = dir.join("main.kon");
    let math_path = dir.join("math.kon");
    fs::write(
        &math_path,
        "pub fn add(a: i32, b: i32) -> i32 { a + b }\n\
         pub fn twice(x: i32) -> i32 { secret() * 0 + x + x }\n\
         fn secret() -> i32 { 1 }\n",
    )
    .unwrap();
    fs::write(
        &main_path,
        "mod math;\nuse math::add as sum;\n\
         fn main() -> i32 {\n\
             print(sum(20, 22)); print(\"\\n\");\n\
             print(math::twice(7)); print(\"\\n\");\n\
             0\n\
         }\n",
    )
    .unwrap();

    let checked = konlinac::check_file(&main_path).unwrap_or_else(|e| panic!("check failed: {}", e));
    let names: Vec<&str> = checked.functions.iter().map(|f| f.name.as_str()).collect();
    assert!(names.contains(&"math::add"), "{:?}", names);
    assert!(names.contains(&"main"), "{:?}", names);

    let exe = dir.join("prog.exe");
    konlinac::build_executable_file(&main_path, &exe)
        .unwrap_or_else(|e| panic!("build failed:/n{}", e));
    let out = run_exe(&exe);
    assert_eq!(String::from_utf8_lossy(&out.stdout), "42\n14\n");
    assert_eq!(out.status.code(), Some(0));
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn reports_multiple_syntax_errors_in_one_file() {
    let src = "fn a() -> i32 { let x = ; 1 }\nfn b() -> i32 { let y = ; 2 }\nfn c() -> i32 { 3 }\n";
    let err = konlinac::compile_object(src).unwrap_err();
    assert!(
        err.matches("语法错误").count() >= 2,
        "应一次性报告多个语法错误:\n{}",
        err
    );
}

#[test]
fn rejects_private_access_and_non_exhaustive_matches() {
    let err = konlinac::check_source(
        "mod m { fn hidden() -> i32 { 1 } }\nfn main() -> i32 { m::hidden() }",
    )
    .unwrap_err();
    assert!(err.contains("私有"), "{}", err);

    let err = konlinac::check_source(
        "enum C { A, B }\nfn main() -> i32 { let c = C::A; match c { C::A => 1 } }",
    )
    .unwrap_err();
    assert!(
        err.contains("non-exhaustive") && err.contains("C::B"),
        "应报告缺失模式: {}",
        err
    );
}

#[test]
fn cli_check_prints_warnings_for_unreachable_arm() {
    let dir = unique_dir("warn");
    let src_path = dir.join("warn.kon");
    fs::write(
        &src_path,
        "fn f(b: bool) -> i32 { match b { _ => 0, true => 1 } }\nfn main() -> i32 { f(true) }\n",
    )
    .unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_konlinac"))
        .arg("--check")
        .arg(&src_path)
        .output()
        .expect("无法启动 konlinac");
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stdout.contains("类型检查通过"), "{}", stdout);
    assert!(stderr.contains("warning:") && stderr.contains("不可达"), "{}", stderr);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn heap_strings_gc_and_concat_work_in_native_exe() {
    let src = r#"
use std::gc::{collect, live};
fn main() -> i32 {
    let a = "hello";
    let b = " world";
    let c = a + b;
    print(c); print("\n");
    print(c == "hello world"); print("\n");
    print(c != "other"); print("\n");

    let i = 0;
    let total = 0;
    while i < 300 {
        let t = "tmp" + "str";
        total = total + 1;
        i = i + 1;
    }
    collect();
    let live_count = live();
    print("live<1000="); print(live_count < 1000); print("\n");
    // 回收后仍存活的字符串必须内容完好
    print(a + "!"); print("\n");
    print(total); print("\n");
    0
}
"#;
    let (code, out) = build_and_run_std("heapstr", src);
    let expected_prefix = "hello world\ntrue\ntrue\nlive<1000=true\nhello!\n300\n";
    assert_eq!(out, expected_prefix, "字符串/GC 输出不符");
    assert_eq!(code, 0);
}

#[test]
fn compiles_composite_values_cow_patterns_lists_and_refs() {
    let src = r#"
use std::gc::{collect, live};
struct Point { x: i32, y: i32 }
struct Boxed { name: String, p: Point }
enum Shape { Circle(f64), Rect { w: f64, h: f64 }, Empty }

impl Point {
    fn new(x: i32, y: i32) -> Point { Point { x: x, y: y } }
    fn sum(self: &Point) -> i32 { self.x + self.y }
}

fn bump(p: &Point) -> i32 {
    p.x = p.x + 10;
    p.sum()
}

fn area(s: Shape) -> f64 {
    match s {
        Shape::Circle(r) => 3.0 * r * r,
        Shape::Rect { w: ww, h: hh } => ww * hh,
        Shape::Empty => 0.0,
    }
}

fn main() -> i32 {
    let p = Point::new(1, 2);
    print(p.sum()); print("\n");
    let q = p;
    q.x = 100;
    print(p.x); print(" "); print(q.x); print("\n");
    p.x = 7;
    print(p.sum()); print("\n");

    let a = bump(&p);
    print(a); print(" "); print(p.x); print("\n");

    let c = Shape::Circle(2.0);
    let r = Shape::Rect { w: 3.0, h: 4.0 };
    let e = Shape::Empty;
    print(area(c)); print(" "); print(area(r)); print(" "); print(area(e)); print("\n");

    let l = [1, 2, 3];
    print(l.len()); print(" "); print(l[0]); print(" ");
    let l2 = l;
    l2[1] = 20;
    print(l[1]); print(" "); print(l2[1]); print("\n");

    let t = (7, true);
    match t {
        (num, flag) => { print(num); print(" "); print(flag); print("\n"); }
    }

    let o = Some(42);
    match o { Some(v) => print(v), None => print(0) }
    print("\n");

    let b = Boxed { name: "hi", p: Point { x: 5, y: 6 } };
    print(b.name); print(" "); print(b.p.x); print(" "); print(b.p.y); print("\n");
    b.p.x = 9;
    print(b.p.x); print(" "); print(b.p.y); print("\n");

    let n = 0;
    let i = 0;
    while i < 200 {
        let x = Point { x: i, y: i + 1 };
        n = n + x.x;
        i = i + 1;
    }
    collect();
    print(n); print(" "); print(live() < 2000); print("\n");
    0
}
"#;
    let (code, out) = build_and_run_std("composite", src);
    let expected = "3\n1 100\n9\n19 17\n12 12 0\n3 1 2 20\n7 true\n42\nhi 5 6\n9 6\n19900 true\n";
    assert_eq!(out, expected, "复合类型/CoW/模式匹配输出不符");
    assert_eq!(code, 0);
}

#[test]
fn match_supports_nested_patterns_and_string_literals() {
    let src = r#"
struct P { x: i32, y: i32 }
enum E { One(i32), Two(P), None }
fn classify(e: E) -> i32 {
    match e {
        E::One(0) => 10,
        E::One(n) => n,
        E::Two(P { x: px, y: py }) => px * 10 + py,
        E::None => -1,
    }
}
fn main() -> i32 {
    let v = "abc";
    match v {
        "abc" => print("str-hit\n"),
        _ => print("str-miss\n"),
    }
    print(classify(E::One(0))); print(" ");
    print(classify(E::One(7))); print(" ");
    print(classify(E::Two(P { x: 3, y: 4 }))); print(" ");
    print(classify(E::None)); print("\n");
    0
}
"#;
    let (code, out) = build_and_run("nestpat", src);
    assert_eq!(out, "str-hit\n10 7 34 -1\n");
    assert_eq!(code, 0);
}

#[test]
fn monomorphizes_generic_functions_structs_and_methods() {
    let src = r#"
struct Wrap<T> { value: T }
struct Box2 { v: i32 }

impl Box2 {
    fn same<T>(self: &Box2, x: T) -> T { x }
}

fn id<T>(x: T) -> T { x }
fn max<T: Ord>(a: T, b: T) -> T { if a > b { a } else { b } }
fn pick<T>(a: T, b: T, first: bool) -> T { if first { a } else { b } }
fn twice<T>(x: T) -> T { id(id(x)) }
fn unwrap_id<T>(w: Wrap<T>) -> T { w.value }
fn count_down<T: Num>(x: T, n: i32) -> T {
    if n <= 0 { x } else { count_down(x + x, n - 1) }
}

fn main() -> i32 {
    print(id(41)); print("\n");
    print(id("ok")); print("\n");
    print(max(3, 9)); print(" "); print(max(2.5, 1.5)); print("\n");
    print(pick("left", "right", false)); print(" ");
    print(pick(7, 8, true)); print("\n");
    print(twice(21)); print(" ");
    print(twice("ha")); print("\n");
    let w = Wrap { value: 55 };
    print(unwrap_id(w)); print("\n");
    let ws = Wrap { value: "str" };
    print(unwrap_id(ws)); print("\n");
    print(count_down(1, 4)); print("\n");
    let b = Box2 { v: 0 };
    print(b.same(99)); print(" "); print(b.same("method")); print("\n");
    0
}
"#;
    let (code, out) = build_and_run("generic", src);
    let expected = "41\nok\n9 2.5\nright 7\n21 ha\n55\nstr\n16\n99 method\n";
    assert_eq!(out, expected, "泛型单态化输出不符");
    assert_eq!(code, 0);
}

#[test]
fn extern_c_calls_resolve_runtime_symbols() {
    let src = r#"
mod ffi {
    pub extern "C" {
        fn konlina_rt_abs_i32(x: i32) -> i32;
    }
}

extern "C" {
    fn konlina_rt_lerp(a: f64, b: f64, t: f64) -> f64;
    fn konlina_rt_gc_collect();
}

use ffi::konlina_rt_abs_i32 as abs;
extern "C" fn konlina_rt_sqrt(x: f64) -> f64;

fn apply(x: i32) -> i32 { abs(x) }

fn main() -> i32 {
    print(abs(-7)); print("\n");
    print(apply(-12)); print("\n");
    print(konlina_rt_lerp(10.0, 20.0, 0.25)); print("\n");
    konlina_rt_gc_collect();
    print(konlina_rt_sqrt(81.0)); print("\n");
    0
}
"#;
    let (code, out) = build_and_run("extern_c", src);
    assert_eq!(out, "7\n12\n12.5\n9\n", "extern C 输出不符");
    assert_eq!(code, 0);
}

#[test]
fn rejects_unsupported_abi_and_extern_arity() {
    let abi_err = konlinac::check_source(
        "extern \"Rust\" { fn f(x: i32) -> i32; }\nfn main() -> i32 { 0 }",
    )
    .unwrap_err();
    assert!(abi_err.contains("extern \"C\""), "{}", abi_err);

    let arity_err = konlinac::compile_object(
        "extern \"C\" { fn konlina_rt_abs_i32(x: i32) -> i32; }\nfn main() -> i32 { konlina_rt_abs_i32(1, 2) }",
    )
    .unwrap_err();
    // 参数个数错误应在类型检查或 MIR 阶段报出
    assert!(
        arity_err.contains("参数") || arity_err.contains("arity") || arity_err.contains("Mismatch"),
        "{}",
        arity_err
    );
}


#[test]
fn extern_c_can_call_default_system_c_library() {
    let src = r#"
extern "C" {
    fn abs(x: i32) -> i32;
    fn floor(x: f64) -> f64;
    fn pow(x: f64, y: f64) -> f64;
}

fn main() -> i32 {
    print(abs(-13)); print("\n");
    print(floor(3.75)); print("\n");
    print(pow(2.0, 10.0)); print("\n");
    0
}
"#;
    let (code, out) = build_and_run("libc", src);
    assert_eq!(out, "13\n3\n1024\n", "默认系统 C 库调用输出不符");
    assert_eq!(code, 0);
}

fn workspace_std_dir() -> std::path::PathBuf {
    // crates/konlinac → 仓库根 std/
    std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../std")
}

#[test]
fn stdlib_modules_compile_and_run() {
    let dir = unique_dir("stdlib");
    let main_path = dir.join("main.kon");
    let data = dir.join("data.txt");
    let missing = dir.join("missing.txt");
    let data_s = data.to_string_lossy().replace('\\', "/");
    let missing_s = missing.to_string_lossy().replace('\\', "/");
    let template = r#"
use std::math::abs_i32 as abs;
use std::math::clamp_i32;
use std::math::sqrt;
use std::string::concat3;
use std::fs::{read, write};
use std::json::Json;

fn main() -> i32 {
    print(abs(-42)); print("\n");
    print(clamp_i32(15, 0, 10)); print("\n");
    print(sqrt(81.0)); print("\n");
    print(concat3("kon", "li", "na")); print("\n");
    match write("__DATA__", "hello std::fs") {
        Ok(_) => { print("write-ok\n"); },
        Err(_) => { print("write-err\n"); },
    }
    match read("__DATA__") {
        Ok(s) => { print(s); print("|\n"); },
        Err(_) => { print("read-err\n"); },
    }
    match read("__MISS__") {
        Ok(_) => { print("unexpected-ok\n"); },
        Err(_) => { print("missing-err\n"); },
    }
    match Json::parse("{\"x\":1}") {
        Ok(j) => { print(j.to_string()); print("\n"); },
        Err(_) => { print("json-err\n"); },
    }
    0
}
"#;
    let src = template
        .replace("__DATA__", &data_s)
        .replace("__MISS__", &missing_s);
    fs::write(&main_path, src).unwrap();
    let exe = dir.join("prog.exe");
    let cfg = konlina_syntax::LoaderConfig { std_dir: Some(workspace_std_dir()) };
    konlinac::build_executable_file_with_config(&main_path, &exe, &cfg)
        .unwrap_or_else(|e| panic!("build failed: {}", e));
    let out = run_exe(&exe);
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert_eq!(
        stdout,
        "42\n10\n9\nkonlina\nwrite-ok\nhello std::fs|\nmissing-err\n{\"x\":1}\n",
        "std 模块输出不符"
    );
    assert_eq!(out.status.code(), Some(0));
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn scalar_casts_between_int_and_float() {
    let src = r#"
fn main() -> i32 {
    print(7 as i64); print("\n");
    print(3.9 as i32); print("\n");
    print((42 as i64) as i32); print("\n");
    print((5 as f64) / (2 as f64)); print("\n");
    let x = 10;
    print((x as i64) + (5 as i64)); print("\n");
    0
}
"#;
    let (code, out) = build_and_run("casts", src);
    assert_eq!(out, "7\n3\n42\n2.5\n15\n", "标量 as 转换输出不符");
    assert_eq!(code, 0);
}

#[test]
fn integer_literals_follow_expected_type_and_stay_64bit() {
    let src = r#"
struct Big { v: i64, tag: i64 }

fn take64(x: i64) -> i64 { x }

fn main() -> i32 {
    let a: i64 = 10;
    print(a); print("\n");
    let b: i64 = 2147483648;
    print(b); print("\n");
    let c: i64 = -2147483648;
    print(c); print("\n");
    print(take64(42)); print("\n");
    print(take64(-7)); print("\n");
    let x: i64 = 10;
    if 10 == x { print("eq\n"); }
    if 1 + x == 11 { print("add\n"); }
    let s: Big = Big { v: 5000000000, tag: 7 };
    print(s.v); print("\n");
    print(s.tag); print("\n");
    let f: fn(i64) -> i64 = |n| n + 1;
    print(f(10)); print("\n");
    print(2654435761 as i64); print("\n");
    let o: Option<i64> = Some(5000000000);
    print(o ?? 0); print("\n");
    let mut y: i64 = 0;
    y = 9000000000;
    print(y); print("\n");
    0
}
"#;
    let (code, out) = build_and_run("lit_expect", src);
    assert_eq!(
        out,
        "10\n2147483648\n-2147483648\n42\n-7\neq\nadd\n5000000000\n7\n11\n2654435761\n5000000000\n9000000000\n",
        "期望类型字面量输出不符"
    );
    assert_eq!(code, 0);
}

#[test]
fn cli_std_flag_checks_program_using_stdlib() {
    let dir = unique_dir("stdcli");
    let main_path = dir.join("main.kon");
    fs::write(
        &main_path,
        "use std::math::abs_i32 as abs;\nfn main() -> i32 { abs(-5) }\n",
    )
    .unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_konlinac"))
        .arg("--check")
        .arg("--std")
        .arg(workspace_std_dir())
        .arg(&main_path)
        .output()
        .expect("无法启动 konlinac");
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("类型检查通过"), "{}", stdout);
    assert!(stdout.contains("std::math::abs_i32"), "{}", stdout);

    let bad = Command::new(env!("CARGO_BIN_EXE_konlinac"))
        .arg("--check")
        .arg("--std")
        .arg(dir.join("no_std"))
        .arg(&main_path)
        .output()
        .expect("无法启动 konlinac");
    assert!(!bad.status.success());
    assert!(String::from_utf8_lossy(&bad.stderr).contains("mod.kon"));
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn string_as_str_ptr_passes_c_strings_to_extern_c() {
    let src = r#"
extern "C" {
    fn strlen(p: i64) -> i64;
}

fn main() -> i32 {
    let s = "hello" + " world";
    print(strlen("abc".as_str_ptr())); print("\n");
    print(strlen(s.as_str_ptr())); print("\n");
    print(strlen("".as_str_ptr())); print("\n");
    let t = s + "!";
    print(strlen(t.as_str_ptr())); print("\n");
    0
}
"#;
    let (code, out) = build_and_run("cstrptr", src);
    assert_eq!(out, "3\n11\n0\n12\n", "as_str_ptr 传给 strlen 的结果不符");
    assert_eq!(code, 0);
}

fn run_exe_with_stdin(exe: &std::path::Path, input: &str) -> std::process::Output {
    use std::io::Write;
    use std::process::Stdio;
    for _ in 0..30 {
        let mut child = match Command::new(exe)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
        {
            Ok(c) => c,
            Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
                std::thread::sleep(Duration::from_millis(150));
                continue;
            }
            Err(e) => panic!("无法运行 {}: {}", exe.display(), e),
        };
        if let Some(mut stdin) = child.stdin.take() {
            let _ = stdin.write_all(input.as_bytes());
        }
        match child.wait_with_output() {
            Ok(out) => return out,
            Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
                std::thread::sleep(Duration::from_millis(150));
            }
            Err(e) => panic!("等待 {} 失败: {}", exe.display(), e),
        }
    }
    panic!("无法运行 {}", exe.display());
}

#[test]
fn reads_console_input_lines_and_rest() {
    let dir = unique_dir("input");
    let main_path = dir.join("main.kon");
    let exe = dir.join("prog.exe");
    fs::write(
        &main_path,
        r#"
use std::io::{read_line, read_rest};
fn main() -> i32 {
    let name = read_line();
    let age = read_line();
    print("hello "); print(name); print("\n");
    print("age="); print(age); print("\n");
    let rest = read_rest();
    print("rest="); print(rest); print("\n");
    let eof = read_line();
    print("eof_len="); print(eof.len()); print("\n");
    0
}
"#,
    )
    .unwrap();
    let cfg = konlina_syntax::LoaderConfig { std_dir: Some(workspace_std_dir()) };
    konlinac::build_executable_file_with_config(&main_path, &exe, &cfg)
        .unwrap_or_else(|e| panic!("构建失败:\n{}", e));
    let out = run_exe_with_stdin(&exe, "Konlina\n42\nlineA\nlineB\n");
    let stdout = String::from_utf8_lossy(&out.stdout).to_string();
    assert_eq!(
        stdout,
        "hello Konlina\nage=42\nrest=lineA\nlineB\n\neof_len=0\n",
        "控制台输入输出不符"
    );
    assert_eq!(out.status.code(), Some(0));
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn console_input_is_std_not_builtin() {
    // 不引入 std 时 `input` 不应作为内建全局存在
    let err = konlinac::check_source("fn main() -> i32 { input(); 0 }").unwrap_err();
    assert!(err.contains("未绑定"), "{}", err);
    let err = konlinac::check_source("fn main() -> i32 { read_all(); 0 }").unwrap_err();
    assert!(err.contains("未绑定"), "{}", err);
}

#[test]
fn std_io_read_line_and_prompt() {
    let dir = unique_dir("stdio");
    let main_path = dir.join("main.kon");
    fs::write(
        &main_path,
        r#"
use std::io::{read_line, prompt};
fn main() -> i32 {
    let a = prompt("name? ");
    let b = read_line();
    print("hi "); print(a); print(" / "); print(b); print("\n");
    0
}
"#,
    )
    .unwrap();
    let exe = dir.join("prog.exe");
    let cfg = konlina_syntax::LoaderConfig { std_dir: Some(workspace_std_dir()) };
    konlinac::build_executable_file_with_config(&main_path, &exe, &cfg)
        .unwrap_or_else(|e| panic!("build failed: {}", e));
    let out = run_exe_with_stdin(&exe, "Ada\nGrace\n");
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "name? hi Ada / Grace\n",
        "std::io 输出不符"
    );
    assert_eq!(out.status.code(), Some(0));
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn std_bytes_buffer_basics_refs_and_cloning() {
    let src = r#"
use std::bytes::Bytes;

fn append_byte(x: &Bytes, v: i32) {
    x.push(v);
}

fn main() -> i32 {
    let b = Bytes::new();
    b.push(104);
    b.push(105);
    print(b.len()); print(" "); print(b.get(0)); print(" "); print(b.get(1)); print(" "); print(b.get(2)); print("\n");

    let c = b.clone();
    c.push(33);
    print(b.to_string()); print(" "); print(c.to_string()); print("\n");

    // 句柄复制共享底层缓冲（可变 buffer handle 语义）
    let shared = b;
    shared.push(63);
    print(b.to_string()); print("\n");

    let d = Bytes::with_capacity(4);
    d.memcpy(0, &c, 0, 3);
    d.memcpy(1, &d, 0, 2);
    print(d.len()); print(" "); print(d.to_string()); print("\n");

    append_byte(&d, 63);
    print(d.len()); print(" "); print(d.to_string()); print("\n");

    let e = d.clone();
    e.push(33);
    print(d.len()); print(" "); print(e.len()); print(" "); print(e.to_string()); print("\n");

    let f = Bytes::from_string("hello world");
    let sl = f.slice(6, 11);
    print(sl.len()); print(" "); print(sl.to_string()); print("\n");
    let bad = f.slice(5, 2);
    print(bad.len()); print(" "); print(f.slice(0, 99).to_string()); print("\n");
    0
}
"#;
    let (code, out) = build_and_run_std("bytes", src);
    let expected = "2 104 105 -1\nhi hi!\nhi?\n3 hhi\n4 hhi?\n4 5 hhi?!\n5 world\n0 hello world\n";
    assert_eq!(out, expected, "std::bytes::Bytes 基础操作输出不符");
    assert_eq!(code, 0);
}

#[test]
fn bytes_grows_and_survives_gc_and_supports_ffi_buffer() {
    let src = r#"
use std::bytes::Bytes;
use std::gc::{collect, live};
extern "C" {
    fn strlen(p: i64) -> i64;
}

fn main() -> i32 {
    let big = Bytes::new();
    let i = 0;
    while i < 3000 {
        big.push(i);
        i = i + 1;
    }
    collect();
    print(big.len()); print(" ");
    print(big.get(0)); print(" "); print(big.get(255)); print(" ");
    print(big.get(2999)); print(" "); print(big.get(3000)); print(" ");
    print(big.capacity() >= 3000); print(" "); print(live() < 2000); print("\n");

    // Bytes -> String 传 C 字符串
    let text = Bytes::from_string("konlina");
    let s = text.to_string();
    print(strlen(s.as_str_ptr())); print("\n");
    0
}
"#;
    let (code, out) = build_and_run_std("bytesgc", src);
    assert_eq!(out, "3000 0 255 183 -1 true true\n7\n", "Bytes 扩容/GC/FFI 输出不符");
    assert_eq!(code, 0);
}


#[test]
fn std_vec_generic_ops_and_heap_elements_survive_gc() {
    let src = r#"
use std::vec::Vec;
use std::gc::{collect, live};

struct Point { x: i32, y: i32 }

fn main() -> i32 {
    let v: Vec<i32> = Vec::with_capacity(2);
    v.push(10); v.push(20); v.push(30);
    print(v.len()); print(" "); print(v.capacity() >= 3); print(" "); print(v.is_empty()); print("\n");

    match v.get(1) { Some(x) => { print(x); }, None => { print(-1); } }; print("\n");
    v.set(0, 7);
    match v.get(0) { Some(x) => { print(x); }, None => { print(-1); } }; print("\n");
    match v.get(99) { Some(x) => { print(x); }, None => { print(-1); } }; print("\n");

    match v.pop() { Some(x) => { print(x); }, None => { print(-1); } }; print(" ");
    match v.pop() { Some(x) => { print(x); }, None => { print(-1); } }; print(" ");
    match v.pop() { Some(x) => { print(x); }, None => { print(-1); } }; print(" ");
    match v.pop() { Some(x) => { print(x); }, None => { print(-1); } }; print("\n");

    let r: Vec<i32> = Vec::new();
    r.reserve(50);
    print(r.capacity() >= 50); print(" "); print(r.len()); print("\n");
    r.push(5); r.clear();
    print(r.len()); print(" "); print(r.is_empty()); print("\n");

    let fs: Vec<f64> = Vec::new();
    fs.push(1.5); fs.push(2.5); fs.set(0, 9.5);
    match fs.get(0) { Some(x) => { print(x); }, None => { print(-1.0); } }; print(" ");
    match fs.get(1) { Some(x) => { print(x); }, None => { print(-1.0); } }; print("\n");

    let ps: Vec<Point> = Vec::new();
    ps.push(Point { x: 1, y: 2 });
    ps.push(Point { x: 3, y: 4 });
    ps.set(0, Point { x: 8, y: 9 });
    match ps.get(0) { Some(p) => { print(p.x); print(","); print(p.y); }, None => { print("none"); } };
    print(" ");
    match ps.get(1) { Some(p) => { print(p.x); print(","); print(p.y); }, None => { print("none"); } };
    print("\n");

    let ss: Vec<String> = Vec::new();
    let i = 0;
    while i < 200 {
        ss.push("item" + "!");
        i = i + 1;
    };
    let k = 0;
    while k < 5000 {
        let junk = "junk" + "?";
        k = k + 1;
    };
    collect();
    print(live() > 150); print(" ");
    match ss.get(199) { Some(s) => { print(s); }, None => { print("none"); } };
    print(" "); print(ss.len()); print("\n");
    0
}
"#;
    let (code, out) = build_and_run_std("vec", src);
    let expected = concat!(
        "3 true false\n",
        "20\n7\n-1\n",
        "30 20 7 -1\n",
        "true 0\n",
        "0 true\n",
        "9.5 2.5\n",
        "8,9 3,4\n",
        "true item! 200\n",
    );
    assert_eq!(out, expected, "std::vec::Vec 泛型操作/GC 输出不符");
    assert_eq!(code, 0);
}

#[test]
fn std_string_methods_operators_and_gc_survival() {
    let src = r#"
use std::string::{concat, concat3, is_empty};
use std::gc::collect;

fn main() -> i32 {
    let s = "hello" + " world";
    print(s.len()); print(" "); print(s.is_empty()); print(" "); print(is_empty("")); print("\n");
    print(s.byte_at(0)); print(" "); print(s.byte_at(4)); print(" "); print(s.byte_at(99)); print("\n");
    print(s.equals("hello world")); print(" "); print(s.equals("hello")); print(" "); print(s != "hello"); print("\n");
    print(concat("ab", "cd")); print(" "); print(concat3("x", "y", "z")); print("\n");

    let i = 0;
    while i < 1000 {
        let tmp = "garbage" + "!";
        i = i + 1;
    };
    collect();
    print(s); print(" "); print(s.len()); print("\n");

    let e = "";
    print(e.len()); print(" "); print(e.is_empty()); print(" "); print(e == ""); print("\n");
    0
}
"#;
    let (code, out) = build_and_run_std("stdstring", src);
    let expected = concat!(
        "11 false true\n",
        "104 111 -1\n",
        "true false true\n",
        "abcd xyz\n",
        "hello world 11\n",
        "0 true true\n",
    );
    assert_eq!(out, expected, "std String 方法/运算符/GC 输出不符");
    assert_eq!(code, 0);
}

#[test]
fn trait_default_methods_generic_impls_and_builtin_impls() {
    let src = r#"
trait Show {
    fn show(self: &Self) -> i32;
    fn doubled(self: &Self) -> i32 { self.show() * 2 }
}
struct P { x: i32 }
impl Show for P { fn show(self: &Self) -> i32 { self.x } }

struct Q { y: i32 }
impl Show for Q {
    fn show(self: &Self) -> i32 { self.y }
    fn doubled(self: &Self) -> i32 { 999 }
}

struct Wrap<T> { v: T }
impl<T: Show> Show for Wrap<T> {
    fn show(self: &Self) -> i32 { self.v.show() + 1 }
}

trait Clone2 { fn clone2(self: Self) -> Self; }
impl Clone2 for i32 { fn clone2(self: Self) -> Self { self } }
impl Clone2 for String {
    fn clone2(self: Self) -> Self {
        std::string::from_buf(self.as_str_ptr() as *const u8, self.len())
    }
}

trait Base { fn b(self: &Self) -> i32; }
trait Sub: Base { fn s(self: &Self) -> i32; }
impl Base for P { fn b(self: &Self) -> i32 { self.x + 10 } }
impl Sub for P { fn s(self: &Self) -> i32 { self.x + 20 } }
fn sum<T: Sub>(x: &T) -> i32 { x.b() + x.s() }

fn main() -> i32 {
    let p = P { x: 3 };
    let q = Q { y: 4 };
    let w = Wrap { v: P { x: 5 } };
    print(p.show()); print(" "); print(p.doubled()); print(" ");
    print(q.doubled()); print(" ");
    print(w.show()); print(" "); print(w.doubled()); print(" ");
    print(sum(&p)); print(" ");
    let n = 5;
    print(n.clone2()); print(" "); print("ab".clone2()); print("\n");
    0
}
"#;
    let (code, out) = build_and_run_std("traitdefault", src);
    assert_eq!(out, "3 6 999 6 12 36 5 ab\n");
    assert_eq!(code, 0);
}

#[test]
fn trait_method_generics_assoc_projection_and_operator_overloading() {
    let src = r#"
trait It { type Item; fn next(self: &Self) -> Self::Item; }
struct C { n: i32 }
impl It for C { type Item = i32; fn next(self: &Self) -> i32 { self.n } }
fn get<T: It>(x: &T) -> T::Item { x.next() }

trait Conv { fn conv<U>(self: &Self) -> U; }
struct P { x: i32 }
impl Conv for P { fn conv<U>(self: &Self) -> U { self.x as U } }

struct Pt { x: i32, y: i32 }
impl Eq for Pt { fn eq(self: &Self, o: &Self) -> bool { self.x == o.x && self.y == o.y } }
impl Ord for Pt {
    fn lt(self: &Self, o: &Self) -> bool { self.x < o.x || (self.x == o.x && self.y < o.y) }
}
impl Num for Pt { fn add(self: &Self, o: &Self) -> Pt { Pt { x: self.x + o.x, y: self.y + o.y } } }
fn less<T: Ord>(a: &T, b: &T) -> bool { a < b }

fn main() -> i32 {
    let c = C { n: 42 };
    print(get(&c)); print(" ");
    let p = P { x: 7 };
    let v: i64 = p.conv();
    print(v); print(" ");
    let a = Pt { x: 1, y: 2 };
    let b = Pt { x: 1, y: 3 };
    print(a == b); print(" "); print(a != b); print(" "); print(less(&a, &b)); print(" ");
    let s = a + b;
    print(s.x); print(","); print(s.y); print("\n");
    0
}
"#;
    let (code, out) = build_and_run_std("traitsugar", src);
    assert_eq!(out, "42 7 false true true 2,5\n");
    assert_eq!(code, 0);
}

#[test]
fn trait_ref_receiver_deref_and_match_auto_deref() {
    let src = r#"
trait Show { fn show(self: &Self) -> i32; }
enum E { A(i32), B }
impl Show for E {
    fn show(self: &Self) -> i32 {
        match *self { E::A(x) => x, E::B => 0 }
    }
}
struct P { x: i32 }
impl P { fn get(self: &P) -> i32 { let q = *self; q.x } }
fn show_ref(e: &E) -> i32 { match e { E::A(x) => x, E::B => 7 } }

fn main() -> i32 {
    let e = E::A(5);
    let b = E::B;
    let p = P { x: 9 };
    print(e.show()); print(" "); print(b.show()); print(" ");
    print(show_ref(&e)); print(" "); print(show_ref(&b)); print(" ");
    print(p.get()); print("\n");
    0
}
"#;
    let (code, out) = build_and_run_std("traitderef", src);
    assert_eq!(out, "5 0 5 7 9\n");
    assert_eq!(code, 0);
}

#[test]
fn std_iter_to_iter_trait_and_defaults() {
    let src = r#"
use std::iter::{ToIter, Iterator, range, range_inclusive};
use std::vec::Vec;
use std::option::Option;

fn is_even(x: i32) -> bool { x % 2 == 0 }
fn gt_three(x: i32) -> bool { x > 3 }
fn show(x: i32) { print(x); print(","); }
fn add(a: i32, b: i32) -> i32 { a + b }

fn count_all<I: Iterator>(it: &I) -> i32 { it.count() }
fn any_even<I: Iterator>(it: &I) -> bool { it.any(is_even) }
fn sum_it<I: Iterator>(it: &I) -> i32 { it.fold(0, add) }

fn main() -> i32 {
    let r = range(0, 5).to_iter();
    print(count_all(&r)); print(" ");
    let r2 = range(0, 5).to_iter();
    match r2.last() { Some(v) => print(v), None => print(-1) };
    print(" ");
    let r3 = range(1, 4).to_iter();
    r3.for_each(show);
    print(" ");
    let r4 = range(1, 6).to_iter();
    print(r4.any(gt_three)); print(" ");
    let r5 = range(1, 6).to_iter();
    print(r5.all(is_even)); print(" ");
    let r6 = range(1, 5).to_iter();
    print(sum_it(&r6)); print(" ");
    let ri = range_inclusive(2, 4).to_iter();
    print(ri.count()); print(" ");

    // Vec<T> 实现 ToIter：to_iter 把 Vec 转成迭代器
    let mut v: Vec<i32> = Vec::new();
    v.push(10); v.push(20); v.push(30);
    let vi = v.to_iter();
    print(vi.count()); print(" ");
    let vi2 = v.to_iter();
    print(sum_it(&vi2)); print(" ");
    let vi3 = v.to_iter();
    match vi3.next() { Some(x) => print(x), None => print(-1) };
    print(" ");

    let sb = "abc".to_iter();
    sb.for_each(show);
    print(" ");
    let li = [10, 20, 30].to_iter();
    print(li.count()); print(" ");
    let li2 = [4, 5, 6].to_iter();
    match li2.next() { Some(v) => print(v), None => print(-1) };
    print("\n");
    0
}
"#;
    let (code, out) = build_and_run_std("stditer", src);
    assert_eq!(out, "5 4 1,2,3, true false 10 3 3 60 10 97,98,99, 3 4\n");
    assert_eq!(code, 0);
}

#[test]
fn generic_to_iter_bound_enables_iterator_methods() {
    let src = r#"
use std::iter::{ToIter, Iterator, range};
use std::vec::Vec;
use std::option::Option;

fn count_of<T: ToIter>(x: T) -> i32 {
    let it = x.to_iter();
    it.count()
}
fn first_of<T: ToIter>(x: T) -> i32 {
    let it = x.to_iter();
    match it.next() { Some(v) => v, None => -1 }
}

fn main() -> i32 {
    let mut v: Vec<i32> = Vec::new();
    v.push(10); v.push(20); v.push(30);
    print(count_of(v)); print(" ");
    print(count_of(range(2, 7))); print(" ");
    print(first_of(v)); print(" ");
    print(first_of(range(9, 12)));
    print("\n");
    0
}
"#;
    let (code, out) = build_and_run_std("iterbound", src);
    assert_eq!(out, "3 5 10 9\n");
    assert_eq!(code, 0);
}

#[test]
fn for_in_desugars_via_to_iter_and_next() {
    // 注意：源码不含任何 `std::` 引用，验证 `for` / `..` 会自动触发标准库注入
    let src = r#"
fn find_first_over(limit: i32) -> i32 {
    for x in 0..10 {
        if x > limit { return x; };
    };
    -1
}

fn main() -> i32 {
    let s = 0;
    for i in 0..5 { s = s + i; };
    print(s); print(" ");

    for x in 1..=3 { print(x); };
    print(" ");

    for _ in 0..3 { print("x"); };
    print(" ");

    // 空区间
    let c = 0;
    for _ in 0..0 { c = c + 1; };
    for _ in 5..2 { c = c + 1; };
    print(c); print(" ");

    // 嵌套 + break/continue
    for a in [1, 2, 3] {
        if a == 2 { continue; };
        for b in 0..2 {
            if b == 1 { break; };
            print(a * 10 + b); print(",");
        };
    };
    print(" ");

    // String 字节迭代
    for ch in "hi" { print(ch); print(","); };
    print(" ");

    // 用户变量与编译器临时迭代器同名也不冲突（身份是 BindId）
    let __iter_0_it = 7;
    let __iter_1_it = 8;
    let total = 0;
    for k in 0..3 { total = total + k; };
    print(total); print(" "); print(__iter_0_it); print(" "); print(__iter_1_it); print(" ");

    // 遮蔽外部同名变量
    let x = 100;
    let inner = 0;
    for x in 0..3 { inner = inner + x; };
    print(x); print(" "); print(inner); print(" ");

    print(find_first_over(4)); print(" ");

    // 变量区间作为迭代源
    let r = 2..5;
    for n in r { print(n); print(","); };
    print("\n");
    0
}
"#;
    let (code, out) = build_and_run("forin", src);
    assert_eq!(out, "10 123 xxx 0 10,30, 104,105, 3 7 8 100 3 5 2,3,4,\n");
    assert_eq!(code, 0);
}

#[test]
fn for_in_over_vec_and_generic_to_iter() {
    let src = r#"
use std::iter::{ToIter, Iterator, range};
use std::vec::Vec;
use std::option::Option;

fn count_loop<T: ToIter>(x: T) -> i32 {
    let n = 0;
    for _ in x { n = n + 1; };
    n
}

struct Pair { a: i32, b: i32 }
struct PairIter { idx: i32 }
impl Iterator for PairIter {
    type Item = (i32, i32);
    fn next(self: &Self) -> Option<(i32, i32)> {
        if self.idx >= 2 { return None; };
        let v = (self.idx, self.idx * 10);
        self.idx = self.idx + 1;
        Some(v)
    }
}
impl ToIter for Pair {
    type Iter = PairIter;
    fn to_iter(self: Self) -> PairIter { PairIter { idx: 0 } }
}

fn main() -> i32 {
    let mut v: Vec<i32> = Vec::new();
    v.push(10); v.push(20); v.push(30);
    let vs = 0;
    for e in v { vs = vs + e; };
    print(vs); print(" ");
    print(v.len()); print(" ");

    print(count_loop(v)); print(" ");
    print(count_loop(range(0, 7))); print(" ");
    print(count_loop([5, 6])); print(" ");
    print(count_loop("abcd")); print(" ");

    let p = Pair { a: 0, b: 0 };
    for (a, b) in p {
        print(a); print(":"); print(b); print(" ");
    };
    print("\n");
    0
}
"#;
    let (code, out) = build_and_run_std("forinvec", src);
    assert_eq!(out, "60 3 3 7 2 4 0:0 1:10 \n");
    assert_eq!(code, 0);
}

#[test]
fn try_coalesce_and_safe_chain_use_std_option_and_result() {
    let src = r#"
use std::error::{new as error, Error};

fn get(x: i32) -> Option<i32> {
    if x > 0 { Some(x) } else { None }
}
fn twice(x: i32) -> Option<i32> {
    let v = get(x)?;
    Some(v * 2)
}
fn maybe_neg(x: i32) -> Option<i32> {
    let v = get(x)?;
    if v > 2 { None } else { Some(v + 10) }
}
fn may_fail(x: i32) -> Result<i32, Error> {
    if x > 0 { Ok(x) } else { Err(error("neg")) }
}
fn caller(x: i32) -> Result<i32, Error> {
    let v = may_fail(x)?;
    let w = may_fail(v + 1)?;
    Ok(w * 10)
}
fn bump() -> i32 {
    print("!");
    9
}
struct Pt { x: i32 }
impl Pt {
    fn sum(self: &Pt, k: i32) -> i32 { self.x + k }
}
fn maybe_pt(b: bool) -> Option<Pt> {
    if b { Some(Pt { x: 5 }) } else { None }
}
fn maybe_double(x: i32) -> i32? {
    if x > 0 { Some(x * 2) } else { None }
}
fn main() -> i32 {
    match twice(3) { Some(v) => print(v), None => print(0) }
    print(" ");
    match twice(-1) { Some(v) => print(v), None => print(-1) }
    print(" ");
    match maybe_neg(1) { Some(v) => print(v), None => print(-9) }
    print(" ");
    match maybe_neg(5) { Some(v) => print(v), None => print(-9) }
    print(" ");
    match caller(2) { Ok(v) => print(v), Err(e) => print(e.message) }
    print(" ");
    match caller(-1) { Ok(v) => print(v), Err(e) => print(e.message) }
    print(" ");
    print(get(7) ?? 0); print(" ");
    print(get(0) ?? 42); print(" ");
    print(Some(1) ?? bump()); print(" ");
    print(maybe_pt(true)?.x ?? 0); print(" ");
    print(maybe_pt(false)?.x ?? 9); print(" ");
    print(maybe_pt(true)?.sum(3) ?? -1); print(" ");
    print(maybe_pt(false)?.sum(bump()) ?? -1); print(" ");
    print(maybe_double(4) ?? -5); print(" ");
    print(maybe_double(-4) ?? -5);
    print("\n");
    0
}
"#;
    let (code, out) = build_and_run_std("tryopt", src);
    assert_eq!(out, "6 -1 11 -9 30 neg 7 42 1 5 9 8 -1 8 -5\n");
    assert_eq!(code, 0);
}

#[test]
fn question_mark_alone_injects_std() {
    // 源码里没有 Option/Some/None 字样，仅靠 `?` / `??` / `?.` 也应自动引入 std。
    let src = r#"
struct Pt { x: i32 }
fn pick(p: Pt?) -> i32 {
    p?.x ?? 0
}
fn main() -> i32 {
    print(pick(Some(Pt { x: 7 })));
    print(" ");
    print(pick(None));
    0
}
"#;
    let (code, out) = build_and_run_std("qstd", src);
    assert_eq!(out, "7 0");
    assert_eq!(code, 0);
}

#[test]
fn generic_function_values_and_turbofish() {
    let src = r#"
fn max<T: Ord>(a: T, b: T) -> T {
    if a >= b { return a; } else { return b; }
}
fn id<T>(x: T) -> T { x }
fn pick<T: Ord>(a: T, b: T) -> T {
    let f = max::<T>;
    f(a, b)
}
mod m {
    pub fn pick2<T: Ord>(a: T, b: T) -> T {
        if a <= b { return a; } else { return b; }
    }
}
fn main() -> i32 {
    let f = max::<i32>;
    print(f(3, 9)); print(" ");
    print(pick(8, 3)); print(" ");
    print(m::pick2::<i32>(9, 4)); print(" ");
    // 函数类型作为泛型实参（`Ty::Fun` 单态化 mangle）
    let g = id::<fn(i32, i32) -> i32>(max::<i32>);
    print(g(2, 5)); print(" ");
    print(max::<i32>(1, 2)); print(" ");
    0
}
"#;
    let (code, out) = build_and_run("genfnval", src);
    assert_eq!(out, "9 8 4 5 2 ");
    assert_eq!(code, 0);
}

#[test]
fn iter_adapters_map_filter_take_skip_enumerate_zip() {
    let src = r#"
use std::iter::{Iterator, ToIter, range, range_inclusive};
use std::vec::Vec;

fn main() -> i32 {
    let v: Vec<i32> = Vec::new();
    v.push(1); v.push(2); v.push(3); v.push(4); v.push(5);
    let it = v.to_iter().map(|x| x * 2).filter(|x| x > 4).take(2);
    let done = false;
    let s = 0;
    while !done {
        match it.next() {
            Some(x) => { s = s + x; print(x); print(" "); },
            None => { done = true; }
        }
    };
    print("| "); print(s); print("\n");

    let it2 = range(0, 6).skip(2).enumerate();
    let done2 = false;
    while !done2 {
        match it2.next() {
            Some((i, x)) => { print(i); print(":"); print(x); print(" "); },
            None => { done2 = true; }
        }
    };
    print("\n");

    let it3 = range(0, 3).zip(range_inclusive(10, 12));
    let done3 = false;
    let acc = 0;
    while !done3 {
        match it3.next() {
            Some((a, b)) => { acc = acc + a * b; },
            None => { done3 = true; }
        }
    };
    print(acc); print("\n");
    0
}
"#;
    let (code, out) = build_and_run_std("iteradapt", src);
    assert_eq!(out, "6 8 | 14\n0:2 1:3 2:4 3:5 \n35\n");
    assert_eq!(code, 0);
}

#[test]
fn option_and_result_convenience_methods() {
    let src = r#"
use std::option::Option;
use std::result::Result;

fn main() -> i32 {
    let o = Some(5);
    let n: Option<i32> = None;
    print(o.is_some()); print(" "); print(o.is_none()); print(" ");
    print(n.is_some()); print(" "); print(n.is_none()); print(" ");
    print(o.unwrap_or(9)); print(" "); print(n.unwrap_or(9)); print(" ");
    print(o.map(|x| x + 1).unwrap_or(0)); print(" ");
    print(n.map(|x| x + 1).unwrap_or(0)); print(" ");
    print(o.and_then(|x| Some(x * 2)).unwrap_or(-1)); print(" ");
    print(n.and_then(|x| Some(x * 2)).unwrap_or(-1)); print("\n");

    let r: Result<i32, String> = Ok(7);
    let e: Result<i32, String> = Err("bad");
    print(r.is_ok()); print(" "); print(r.is_err()); print(" ");
    print(e.is_ok()); print(" "); print(e.is_err()); print(" ");
    print(r.unwrap_or(3)); print(" "); print(e.unwrap_or(3)); print(" ");
    print(r.map(|x| x * 3).unwrap_or(0)); print(" ");
    print(e.map(|x| x * 3).unwrap_or(0)); print(" ");
    match e.map_err(|s| s + "!") { Ok(v) => print(v), Err(m) => print(m) };
    print(" ");
    match r.map_err(|s| s + "!") { Ok(v) => print(v), Err(m) => print(m) };
    print("\n");
    0
}
"#;
    let (code, out) = build_and_run_std("optresmeth", src);
    assert_eq!(
        out,
        "true false false true 5 9 6 0 10 -1\ntrue false false true 7 3 21 0 bad! 7\n"
    );
    assert_eq!(code, 0);
}

#[test]
fn scalar_ref_self_receivers_and_assoc_type_defaults() {
    let src = r#"
trait Show {
    fn show(self: &Self) -> i32;
    fn doubled(self: &Self) -> i32 { self.show() * 2 }
}
impl Show for i32 { fn show(self: &Self) -> i32 { *self } }
impl Show for bool { fn show(self: &Self) -> i32 { if *self { 1 } else { 0 } } }

trait MyIter {
    type Item = i32;
    fn next(self: &Self) -> Option<Self::Item>;
}
struct C { n: i32 }
impl MyIter for C {
    fn next(self: &Self) -> Option<i32> { Some(self.n) }
}

fn inc(x: &i32) -> i32 { *x + 1 }

fn main() -> i32 {
    let x = 5;
    let b = true;
    print(x.show()); print(" "); print(x.doubled()); print(" ");
    print(b.show()); print(" "); print(b.doubled()); print(" ");
    print(inc(&x)); print(" ");
    let c = C { n: 4 };
    match c.next() {
        Some(v) => print(v),
        None => print(0)
    };
    print("\n");
    0
}
"#;
    let (code, out) = build_and_run_std("scalarref", src);
    assert_eq!(out, "5 10 1 2 6 4\n");
    assert_eq!(code, 0);
}

#[test]
fn iter_collect_gathers_elements_into_vec() {
    let src = r#"
use std::iter::{Iterator, ToIter, range};
use std::vec::Vec;

struct PairIter { idx: i32 }
impl Iterator for PairIter {
    type Item = i32;
    fn next(self: &Self) -> Option<i32> {
        if self.idx >= 3 { return None; };
        let v = self.idx * 10;
        self.idx = self.idx + 1;
        Some(v)
    }
}

fn main() -> i32 {
    let v: Vec<i32> = Vec::new();
    v.push(1); v.push(2); v.push(3); v.push(4); v.push(5);
    let evens: Vec<i32> = v.to_iter().filter(|x| x % 2 == 0).collect();
    print(evens.len()); print(" ");
    let i = 0;
    while i < evens.len() { print(evens.get(i).unwrap_or(-1)); print(" "); i = i + 1; };
    print("\n");

    let sq = range(0, 4).map(|x| x * x).collect();
    print(sq.len()); print(" "); print(sq.get(3).unwrap_or(-1)); print("\n");

    let empty: Vec<i32> = range(5, 5).collect();
    print(empty.len()); print(" "); print(empty.is_empty()); print("\n");

    let pairs: Vec<(i32, i32)> = range(0, 3).zip(range(10, 13)).collect();
    print(pairs.len()); print(" ");
    match pairs.get(0) { Some((a, b)) => { print(a); print(":"); print(b); }, None => print("none") };
    print(" ");
    match pairs.get(2) { Some((a, b)) => { print(a); print(":"); print(b); }, None => print("none") };
    print("\n");

    let en: Vec<(i32, i32)> = range(0, 3).enumerate().collect();
    print(en.len()); print(" ");

    let custom: Vec<i32> = PairIter { idx: 0 }.collect();
    print(custom.len()); print(" "); print(custom.get(2).unwrap_or(-1)); print("\n");
    0
}
"#;
    let (code, out) = build_and_run_std("itercollect", src);
    assert_eq!(out, "2 2 4 \n4 9\n0 true\n3 0:10 2:12\n3 3 20\n");
    assert_eq!(code, 0);
}

#[test]
fn std_json_parse_access_and_stringify() {
    let src = r#"
use std::json::Json;
use std::gc::collect;

fn main() -> i32 {
    let text = "{\"name\":\"konlina\",\"ok\":true,\"n\":-42,\"big\":2147483647,\"min\":-2147483648,\"nil\":null,\"arr\":[1,2,3],\"nested\":{\"a\":[true,false,null],\"s\":\"hi\\n\\\"q\\\"\\\\\"}}";
    match Json::parse(text) {
        Ok(j) => {
            collect();
            print(j.len()); print("|");
            match j.get("name") { Some(v) => { match v.as_str() { Some(s) => print(s), None => print("x") }; }, None => print("x") };
            print("|");
            match j.get("ok") { Some(v) => { match v.as_bool() { Some(b) => print(b), None => print("x") }; }, None => print("x") };
            print("|");
            match j.get("n") { Some(v) => { match v.as_i32() { Some(n) => print(n), None => print("x") }; }, None => print("x") };
            print("|");
            match j.get("big") { Some(v) => { match v.as_i32() { Some(n) => print(n), None => print("x") }; }, None => print("x") };
            print("|");
            match j.get("min") { Some(v) => { match v.as_i32() { Some(n) => print(n), None => print("x") }; }, None => print("x") };
            print("|");
            match j.get("nil") { Some(v) => print(v.is_null()), None => print("x") };
            print("|");
            match j.get("missing") { Some(_) => print("some"), None => print("none") };
            print("|");
            match j.get("arr") {
                Some(a) => {
                    print(a.len()); print(":");
                    match a.at(0) { Some(v) => { match v.as_i32() { Some(n) => print(n), None => print("x") }; }, None => print("x") };
                    print(",");
                    match a.at(2) { Some(v) => { match v.as_i32() { Some(n) => print(n), None => print("x") }; }, None => print("x") };
                    print(",");
                    match a.at(5) { Some(_) => print("some"), None => print("none") };
                },
                None => print("x")
            };
            print("|");
            match j.get("nested") {
                Some(n) => {
                    match n.get("s") {
                        Some(v) => { match v.as_str() { Some(s) => { print(s.len()); print(":"); print(s); }, None => print("x") }; },
                        None => print("x")
                    };
                    print("|");
                    match n.get("a") {
                        Some(arr) => {
                            let i = 0;
                            while i < arr.len() {
                                match arr.at(i) { Some(x) => { print(x.to_string()); print(" "); }, None => {} };
                                i = i + 1;
                            };
                        },
                        None => print("x")
                    };
                },
                None => print("x")
            };
            print("|");
            print(j.to_string() == text);
            print("|");
            print(j.to_string());
            print("\n");
        },
        Err(e) => { print("ERR: "); print(e.message); print("\n"); }
    };

    match Json::parse("  { \"a\" : [ ] , \"b\" : { } }  ") {
        Ok(v) => { print(v.to_string()); print("\n"); },
        Err(e) => { print("ERR: "); print(e.message); print("\n"); }
    };
    match Json::parse("\"\\u0041\\u4e2d\"") {
        Ok(v) => { match v.as_str() { Some(s) => { print(s.len()); print(":"); print(s); }, None => print("x") }; print("\n"); },
        Err(e) => { print("ERR: "); print(e.message); print("\n"); }
    };
    match Json::parse("-0") {
        Ok(v) => { match v.as_i32() { Some(n) => print(n), None => print("x") }; print("\n"); },
        Err(e) => { print("ERR: "); print(e.message); print("\n"); }
    };
    0
}
"#;
    let (code, out) = build_and_run_std("jsonok", src);
    let expected = "8|konlina|true|-42|2147483647|-2147483648|true|none|3:1,3,none|7:hi\n\"q\"\\|true false null |true|{\"name\":\"konlina\",\"ok\":true,\"n\":-42,\"big\":2147483647,\"min\":-2147483648,\"nil\":null,\"arr\":[1,2,3],\"nested\":{\"a\":[true,false,null],\"s\":\"hi\\n\\\"q\\\"\\\\\"}}\n{\"a\":[],\"b\":{}}\n4:A中\n0\n";
    assert_eq!(out, expected);
    assert_eq!(code, 0);
}

#[test]
fn std_json_rejects_invalid_input() {
    let src = r#"
use std::json::Json;

fn check(text: String) {
    match Json::parse(text) {
        Ok(v) => { print("OK: "); print(v.to_string()); print("\n"); },
        Err(e) => { print("ERR: "); print(e.message); print("\n"); }
    };
}

fn main() -> i32 {
    check("");
    check("   ");
    check("{\"a\":1} x");
    check("01");
    check("-");
    check("2147483648");
    check("-2147483649");
    check("1.5");
    check("[1,]");
    check("{\"a\":}");
    check("{a:1}");
    check("tru");
    check("\"abc");
    check("\"\\q\"");
    check("\"\\u12\"");
    check("\"\\uD83D\"");
    check("\"\\u0000\"");
    0
}
"#;
    let (code, out) = build_and_run_std("jsonbad", src);
    let expected = "\
ERR: json: empty input at byte 0
ERR: json: empty input at byte 3
ERR: json: trailing characters at byte 8
ERR: json: leading zeros are not allowed at byte 2
ERR: json: invalid number at byte 1
ERR: json: number out of range for i32 at byte 10
ERR: json: number out of range for i32 at byte 11
ERR: json: floating point numbers are not supported at byte 1
ERR: json: unexpected character at byte 3
ERR: json: unexpected character at byte 5
ERR: json: expected string key in object at byte 1
ERR: json: invalid literal at byte 0
ERR: json: unterminated string at byte 4
ERR: json: invalid escape at byte 3
ERR: json: invalid hex digit in \\u escape at byte 5
ERR: json: surrogate pair in \\u escape is not supported at byte 7
ERR: json: NUL character is not supported in strings at byte 7
";
    assert_eq!(out, expected);
    assert_eq!(code, 0);
}

#[test]
fn tuple_fields_survive_gc() {
    let src = r#"
use std::gc::collect;
use std::vec::Vec;

fn main() -> i32 {
    let v: Vec<(String, String)> = Vec::new();
    v.push(("key" + "1", "val" + "1"));
    v.push(("key" + "2", "val" + "2"));
    collect();
    let i = 0;
    while i < v.len() {
        match v.get(i) {
            Some((k, val)) => { print(k); print("="); print(val); print(" "); },
            None => {}
        };
        i = i + 1;
    };
    print("\n");
    0
}
"#;
    let (code, out) = build_and_run_std("tuplegc", src);
    assert_eq!(out, "key1=val1 key2=val2 \n");
    assert_eq!(code, 0);
}

#[test]
fn std_hashmap_basic_ops_grow_remove_and_iterate() {
    let src = r#"
use std::hashmap::HashMap;

fn main() -> i32 {
    let m: HashMap<i32, i32> = HashMap::new();
    print(m.len()); print(" "); print(m.is_empty()); print("\n");
    let i = 0;
    while i < 200 {
        m.insert(i, i * 3);
        i = i + 1;
    };
    print(m.len()); print(" "); print(m.capacity()); print("\n");
    print(m.get(7).unwrap_or(-1)); print(" ");
    print(m.get(199).unwrap_or(-1)); print(" ");
    print(m.get(200).unwrap_or(-1)); print("\n");
    // 覆盖返回旧值且不增长
    match m.insert(7, 700) { Some(old) => print(old), None => print("none") };
    print(" "); print(m.get(7).unwrap_or(-1)); print(" "); print(m.len()); print("\n");
    // 删除偶数键：墓碑不破坏探测链
    let k = 0;
    while k < 200 {
        if k % 2 == 0 { let _r = m.remove(k); };
        k = k + 1;
    };
    print(m.len()); print(" ");
    print(m.contains_key(2)); print(" ");
    print(m.get(3).unwrap_or(-1)); print("\n");
    // 墓碑复用
    let u = 0;
    while u < 100 {
        m.insert(u * 2, u + 500);
        u = u + 1;
    };
    print(m.len()); print(" ");
    print(m.get(0).unwrap_or(-1)); print(" ");
    print(m.get(198).unwrap_or(-1)); print("\n");
    // for-in 遍历（走 ToIter）
    let small: HashMap<i32, i32> = HashMap::new();
    small.insert(1, 10);
    small.insert(2, 20);
    small.insert(3, 30);
    let cnt = 0;
    let sum = 0;
    for (key, val) in small {
        cnt = cnt + 1;
        sum = sum + key + val;
    };
    print(cnt); print(" "); print(sum); print("\n");
    // clear
    m.clear();
    print(m.len()); print(" "); print(m.is_empty()); print("\n");
    0
}
"#;
    let (code, out) = build_and_run_std("hashmap1", src);
    let expected = "0 true\n200 512\n21 597 -1\n21 700 200\n100 false 9\n200 500 599\n3 66\n0 true\n";
    assert_eq!(out, expected);
    assert_eq!(code, 0);
}

#[test]
fn std_hashmap_string_bool_char_and_struct_keys_survive_gc() {
    let src = r#"
use std::hashmap::HashMap;
use std::hash::Hash;
use std::string::from_i32;
use std::gc::collect;

struct P { x: i32, y: i32 }
impl Hash for P {
    fn hash(self: &P) -> i32 {
        let h: i64 = (self.x.hash() as i64) * (31 as i64) + (self.y.hash() as i64);
        (h % (1000000007 as i64)) as i32
    }
}
impl Eq for P {
    fn eq(self: &P, other: P) -> bool { self.x == other.x && self.y == other.y }
}

struct Neg { v: i32 }
impl Hash for Neg {
    fn hash(self: &Neg) -> i32 { -5 }
}
impl Eq for Neg {
    fn eq(self: &Neg, other: Neg) -> bool { self.v == other.v }
}

fn main() -> i32 {
    let sm: HashMap<String, i32> = HashMap::new();
    let s = 0;
    while s < 60 {
        let key = "k" + from_i32(s);
        sm.insert(key, s + 1000);
        s = s + 1;
    };
    collect();
    print(sm.len()); print(" ");
    print(sm.get("k0").unwrap_or(-1)); print(" ");
    print(sm.get("k59").unwrap_or(-1)); print(" ");
    print(sm.get("k60").unwrap_or(-1)); print("\n");

    let bm: HashMap<bool, i32> = HashMap::new();
    bm.insert(true, 1);
    bm.insert(false, 0);
    print(bm.get(true).unwrap_or(-1)); print(" "); print(bm.get(false).unwrap_or(-1)); print("\n");

    let cm: HashMap<char, i32> = HashMap::new();
    cm.insert('a', 1);
    cm.insert('z', 26);
    print(cm.get('a').unwrap_or(-1)); print(" "); print(cm.get('z').unwrap_or(-1)); print(" ");
    print(cm.get('q').unwrap_or(-1)); print("\n");

    // 自定义结构体键：运算符 == 派发到 P::eq，Hash 走 P::hash
    let pm: HashMap<P, i32> = HashMap::new();
    let p = P { x: 1, y: 2 };
    pm.insert(p, 10);
    let q = P { x: 1, y: 2 };
    print(pm.get(q).unwrap_or(-1)); print(" ");
    let r = P { x: 3, y: 4 };
    print(pm.get(r).unwrap_or(-1)); print(" ");
    print(pm.contains_key(q)); print(" ");
    match pm.remove(q) { Some(v) => print(v), None => print("none") };
    print(" "); print(pm.len()); print("\n");

    // 负哈希实现也按归一化后的桶下标存取
    let nm: HashMap<Neg, i32> = HashMap::new();
    let a = Neg { v: 9 };
    nm.insert(a, 7);
    let b = Neg { v: 9 };
    print(nm.get(b).unwrap_or(-1)); print(" ");
    let c = Neg { v: 8 };
    print(nm.get(c).unwrap_or(-1)); print("\n");
    0
}
"#;
    let (code, out) = build_and_run_std("hashmap2", src);
    let expected = "60 1000 1059 -1\n1 0\n1 26 -1\n10 -1 true 10 0\n7 -1\n";
    assert_eq!(out, expected);
    assert_eq!(code, 0);
}

#[test]
fn std_ordmap_preserves_insertion_order_and_updates_in_place() {
    let src = r#"
use std::ordmap::OrdMap;

fn main() -> i32 {
    let m: OrdMap<i32, String> = OrdMap::new();
    print(m.len()); print(" "); print(m.is_empty()); print("\n");
    m.insert(3, "c");
    m.insert(1, "a");
    m.insert(2, "b");
    m.insert(0, "z");
    m.insert(4, "d");
    // 覆盖保持原位置
    match m.insert(2, "B") { Some(old) => print(old), None => print("none") };
    print(" "); print(m.get(2).unwrap_or("x")); print(" "); print(m.get(9).unwrap_or("x")); print(" ");
    print(m.contains_key(4)); print(" "); print(m.len()); print("\n");
    let ks = m.keys();
    let i = 0;
    while i < ks.len() {
        match ks.get(i) { Some(k) => { print(k); print(" "); }, None => {} };
        i = i + 1;
    };
    print("\n");
    let vs = m.values();
    let j = 0;
    while j < vs.len() {
        match vs.get(j) { Some(v) => { print(v); print(" "); }, None => {} };
        j = j + 1;
    };
    print("\n");
    match m.first_key_value() { Some((k, v)) => { print(k); print("="); print(v); }, None => print("none") };
    print(" ");
    match m.last_key_value() { Some((k, v)) => { print(k); print("="); print(v); }, None => print("none") };
    print("\n");
    // 删除中间键，其余保持相对顺序
    match m.remove(2) { Some(v) => print(v), None => print("none") };
    print(" ");
    print(m.contains_key(2)); print(" ");
    match m.remove(2) { Some(v) => print(v), None => print("none") };
    print(" ");
    print(m.len()); print("\n");
    // 重新插入 2 应追加到末尾
    m.insert(2, "new");
    let ks2 = m.keys();
    let t = 0;
    while t < ks2.len() {
        match ks2.get(t) { Some(k) => { print(k); print(" "); }, None => {} };
        t = t + 1;
    };
    print("\n");
    // for-in 按插入顺序
    let sum = 0;
    for (k, v) in m {
        print(k); print(":"); print(v); print(" ");
        sum = sum + k;
    };
    print("| "); print(sum); print("\n");
    m.clear();
    print(m.len()); print(" "); print(m.is_empty()); print("\n");
    match m.first_key_value() { Some((k, v)) => print(k), None => print("none") };
    print("\n");
    0
}
"#;
    let (code, out) = build_and_run_std("ordmap1", src);
    let expected = "0 true\nb B x true 5\n3 1 2 0 4 \nc a B z d \n3=c 4=d\nB false none 4\n3 1 0 4 2 \n3:c 1:a 0:z 4:d 2:new | 10\n0 true\nnone\n";
    assert_eq!(out, expected);
    assert_eq!(code, 0);
}

#[test]
fn std_ordmap_string_keys_gc_and_bulk_remove_rebuilds_index() {
    let src = r#"
use std::ordmap::OrdMap;
use std::gc::collect;

fn main() -> i32 {
    let sm: OrdMap<String, i32> = OrdMap::new();
    sm.insert("banana", 1);
    sm.insert("apple", 2);
    sm.insert("cherry", 3);
    sm.insert("app", 4);
    // 覆盖 apple 位置不变
    match sm.insert("apple", 20) { Some(old) => print(old), None => print("none") };
    print(" ");
    // 删除 banana 后其余保持相对顺序
    match sm.remove("banana") { Some(v) => print(v), None => print("none") };
    print(" ");
    collect();
    let ks = sm.keys();
    let i = 0;
    while i < ks.len() {
        match ks.get(i) { Some(k) => { print(k); print(" "); }, None => {} };
        i = i + 1;
    };
    print("| ");
    print(sm.get("apple").unwrap_or(-1)); print(" ");
    print(sm.get("app").unwrap_or(-1)); print(" ");
    print(sm.get("banana").unwrap_or(-1)); print("\n");

    // 200 键插入顺序 + 删除中间 50 个 + 校验顺序与索引
    let nm: OrdMap<i32, i32> = OrdMap::new();
    let j = 0;
    while j < 200 {
        nm.insert(j, j * 10);
        j = j + 1;
    };
    let d = 50;
    while d < 100 {
        let _r = nm.remove(d);
        d = d + 1;
    };
    print(nm.len()); print(" ");
    let nks = nm.keys();
    print(nks.get(0).unwrap_or(-1)); print(" ");
    print(nks.get(50).unwrap_or(-1)); print(" ");
    print(nks.get(nm.len() - 1).unwrap_or(-1)); print(" ");
    print(nm.get(49).unwrap_or(-1)); print(" ");
    print(nm.get(100).unwrap_or(-1)); print(" ");
    print(nm.get(75).unwrap_or(-1)); print("\n");
    0
}
"#;
    let (code, out) = build_and_run_std("ordmap2", src);
    let expected = "2 1 apple cherry app | 20 4 -1\n150 0 100 199 490 1000 -1\n";
    assert_eq!(out, expected);
    assert_eq!(code, 0);
}

#[test]
fn std_ordmap_struct_keys_with_hash_eq_survive_gc() {
    let src = r#"
use std::ordmap::OrdMap;
use std::hash::Hash;
use std::gc::collect;

struct P { x: i32, y: i32 }
impl Hash for P {
    fn hash(self: &P) -> i32 {
        let h: i64 = (self.x.hash() as i64) * (31 as i64) + (self.y.hash() as i64);
        (h % (1000000007 as i64)) as i32
    }
}
impl Eq for P {
    fn eq(self: &P, other: P) -> bool { self.x == other.x && self.y == other.y }
}
fn main() -> i32 {
    let m: OrdMap<P, i32> = OrdMap::new();
    let a = P { x: 2, y: 1 };
    let b = P { x: 1, y: 2 };
    let c = P { x: 1, y: 1 };
    let d = P { x: 3, y: 0 };
    m.insert(a, 21);
    m.insert(b, 12);
    m.insert(c, 11);
    m.insert(d, 30);
    collect();
    let ks = m.keys();
    let i = 0;
    while i < ks.len() {
        match ks.get(i) {
            Some(k) => { print("("); print(k.x); print(","); print(k.y); print(") "); },
            None => {}
        };
        i = i + 1;
    };
    print("\n");
    let q = P { x: 1, y: 2 };
    print(m.get(q).unwrap_or(-1)); print(" ");
    let r = P { x: 1, y: 3 };
    print(m.get(r).unwrap_or(-1)); print(" ");
    print(m.contains_key(q)); print(" ");
    match m.remove(q) { Some(v) => print(v), None => print("none") };
    print(" "); print(m.len()); print("\n");
    0
}
"#;
    let (code, out) = build_and_run_std("ordmap3", src);
    let expected = "(2,1) (1,2) (1,1) (3,0) \n12 -1 true 12 3\n";
    assert_eq!(out, expected);
    assert_eq!(code, 0);
}

#[test]
fn std_bigint_arithmetic_parse_and_to_string() {
    let src = r#"
use std::bigint::BigInt;

fn bi(s: String) -> BigInt {
    match BigInt::parse(s) { Ok(v) => v, Err(_) => BigInt::zero() }
}

fn fact(n: i32) -> BigInt {
    let r = BigInt::one();
    let i = 2;
    while i <= n { r = r * BigInt::from_i32(i); i = i + 1; };
    r
}

fn main() -> i32 {
    print(fact(20).to_string()); print("\n");
    print(fact(50).to_string()); print("\n");
    print(BigInt::from_i32(2).pow(128).to_string()); print("\n");
    let a = bi("123456789012345678901234567890");
    let b = BigInt::from_i64(9876543210);
    print((a / b).to_string()); print(" ");
    print((a % b).to_string()); print("\n");
    match a.div_rem(&b) {
        Some(d) => { print(d.quot.to_string()); print(" "); print(d.rem.to_string()); print("\n"); },
        None => { print("none\n"); }
    };
    print((a + b).to_string()); print("\n");
    print((a - b).to_string()); print("\n");
    print((a * b).to_string()); print("\n");
    let m7 = BigInt::from_i32(-7);
    let p2 = BigInt::from_i32(2);
    let n2 = BigInt::from_i32(-2);
    print((m7 / p2).to_string()); print(" "); print((m7 % p2).to_string()); print(" ");
    print((BigInt::from_i32(7) / n2).to_string()); print(" "); print((BigInt::from_i32(7) % n2).to_string()); print("\n");
    print((m7 + BigInt::from_i32(7)).to_string()); print(" ");
    print(m7.neg().to_string()); print(" "); print(m7.abs().to_string()); print("\n");
    let minv = BigInt::from_i64(-9223372036854775807 - 1);
    print(minv.to_string()); print(" ");
    match minv.to_i64() { Some(v) => print(v), None => print("none") };
    print("\n");
    let over = bi("9223372036854775808");
    match over.to_i64() { Some(v) => print(v), None => print("none") };
    print("\n");
    print(a > b); print(" "); print(a == b); print(" "); print(a == bi("123456789012345678901234567890")); print("\n");
    match BigInt::parse("12x3") { Ok(_) => print("ok\n"), Err(e) => { print(e.message); print("\n"); } };
    match BigInt::parse("-") { Ok(_) => print("ok\n"), Err(e) => { print(e.message); print("\n"); } };
    let z = BigInt::zero();
    match a.div_rem(&z) { Some(_) => print("some\n"), None => print("none\n") };
    print((a / z).to_string()); print("\n");
    0
}
"#;
    let (code, out) = build_and_run_std("bigint1", src);
    let expected = concat!(
        "2432902008176640000\n",
        "30414093201713378043612608166064768844377641568960512000000000000\n",
        "340282366920938463463374607431768211456\n",
        "12499999887343749990 1562499990\n",
        "12499999887343749990 1562499990\n",
        "123456789012345678911111111100\n",
        "123456789012345678891358024680\n",
        "1219326311248285321124828532111263526900\n",
        "-3 -1 -3 1\n",
        "0 7 7\n",
        "-9223372036854775808 -9223372036854775808\n",
        "none\n",
        "true false true\n",
        "bigint: invalid digit\n",
        "bigint: no digits\n",
        "none\n",
        "0\n",
    );
    assert_eq!(out, expected);
    assert_eq!(code, 0);
}

#[test]
fn std_bigint_hashmap_keys_gc_and_large_division() {
    let src = r#"
use std::bigint::BigInt;
use std::hashmap::HashMap;
use std::gc::collect;

fn bi(s: String) -> BigInt {
    match BigInt::parse(s) { Ok(v) => v, Err(_) => BigInt::zero() }
}

fn fact(n: i32) -> BigInt {
    let r = BigInt::one();
    let i = 2;
    while i <= n { r = r * BigInt::from_i32(i); i = i + 1; };
    r
}

fn main() -> i32 {
    let m: HashMap<BigInt, i32> = HashMap::new();
    m.insert(bi("123456789012345678901234567890"), 1);
    m.insert(bi("-987654321098765432109876543210"), 2);
    m.insert(BigInt::from_i64(42), 3);
    collect();
    print(m.len()); print(" ");
    print(m.get(bi("123456789012345678901234567890")).unwrap_or(-1)); print(" ");
    print(m.get(bi("-987654321098765432109876543210")).unwrap_or(-1)); print(" ");
    print(m.get(BigInt::from_i32(42)).unwrap_or(-1)); print(" ");
    print(m.get(BigInt::from_i32(43)).unwrap_or(-1)); print("\n");

    let vals: HashMap<String, BigInt> = HashMap::new();
    vals.insert("f100", fact(100));
    collect();
    match vals.get("f100") {
        Some(v) => {
            print(v.to_string()); print("\n");
            let f50 = fact(50);
            print((v / f50).to_string()); print(" ");
            print((v % f50).to_string()); print("\n");
            let p = BigInt::parse("1000000000000000000000000000000000000000000000000000000000000");
            match p {
                Ok(ten60) => {
                    print((v / ten60).to_string()); print("\n");
                    print((v % ten60).to_string()); print("\n");
                },
                Err(_) => { print("parse fail\n"); }
            };
        },
        None => { print("missing\n"); }
    };
    // 反复运算 + GC（40!）
    let acc = BigInt::one();
    let i = 1;
    while i <= 40 {
        acc = acc * BigInt::from_i32(i);
        if i % 10 == 0 { collect(); };
        i = i + 1;
    };
    print(acc.to_string()); print("\n");
    0
}
"#;
    let (code, out) = build_and_run_std("bigint2", src);
    let expected = concat!(
        "3 1 2 3 -1\n",
        "93326215443944152681699238856266700490715968264381621468592963895217599993229915608941463976156518286253697920827223758251185210916864000000000000000000000000\n",
        "3068518756254966037202730459529469739228459721684688959447786986982158958772355072000000000000 0\n",
        "93326215443944152681699238856266700490715968264381621468592963895217599993229915608941463976156518\n",
        "286253697920827223758251185210916864000000000000000000000000\n",
        "815915283247897734345611269596115894272000000000\n",
    );
    assert_eq!(out, expected);
    assert_eq!(code, 0);
}

#[test]
fn struct_literal_in_condition_call_args_and_error_message_method() {
    let src = r#"
use std::hashmap::HashMap;
use std::hash::Hash;
use std::error::{new as error, Error};

struct P { x: i32, y: i32 }

impl Hash for P {
    fn hash(self: &P) -> i32 { self.x * 31 + self.y }
}
impl Eq for P {
    fn eq(self: &P, other: P) -> bool { self.x == other.x && self.y == other.y }
}

fn take(p: P) -> i32 { p.x }

fn main() -> i32 {
    let m: HashMap<P, i32> = HashMap::new();
    m.insert(P { x: 1, y: 2 }, 100);
    let a = match m.get(P { x: 1, y: 2 }) { Some(v) => v, None => -1 };
    print(a); print("\n");
    if m.contains_key(P { x: 1, y: 2 }) { print("has\n"); } else { print("no\n"); }
    let arr = [P { x: 1, y: 1 }, P { x: 2, y: 2 }];
    print(arr[1].x); print("\n");
    let d = if match m.get(P { x: 1, y: 2 }) { Some(v) => v > 50, None => false } { 42 } else { 0 };
    print(d); print("\n");
    print(take(P { x: 7, y: 8 })); print("\n");
    let e = error("boom");
    print(e.message()); print("\n");
    print(e.message); print("\n");
    0
}
"#;
    let (code, out) = build_and_run_std("struct_lit_cond", src);
    assert_eq!(out, "100\nhas\n2\n42\n7\nboom\nboom\n");
    assert_eq!(code, 0);
}

#[test]
fn bugfixes_recursive_enum_while_let_coalesce_and_small_int_casts() {
    let src = r#"
use std::vec::Vec;
use std::iter::range;

enum Nat { Z, S(Nat) }

fn to_i32(n: Nat) -> i32 {
    match n {
        Nat::Z => 0,
        Nat::S(p) => 1 + to_i32(p),
    }
}

fn opt(flag: bool) -> Option<i32> { if flag { Some(7) } else { None } }

fn main() -> i32 {
    let n = Nat::S(Nat::S(Nat::S(Nat::Z)));
    print(to_i32(n)); print("\n");

    let xs: Vec<(i32, i32)> = Vec::new();
    xs.push((1, 2));
    xs.push((3, 4));
    let mut acc = 0;
    for p in xs {
        match p { (a, b) => { acc = acc + a * b; } }
    }
    print(acc); print("\n");

    let mut it = range(1, 5);
    let mut sum = 0;
    while let Some(v) = it.next() {
        sum = sum + v;
    }
    print(sum); print("\n");

    let none: Option<i32> = None;
    print((none ?? opt(false) ?? 9)); print("\n");
    print((none ?? opt(true) ?? 9)); print("\n");

    print((300 as u8) as i32); print("\n");
    print((200 as i8) as i32); print("\n");
    print((-1 as u16) as i32); print("\n");
    0
}
"#;
    let (code, out) = build_and_run_std("bugfixes", src);
    assert_eq!(out, "3\n14\n10\n9\n7\n44\n-56\n65535\n");
    assert_eq!(code, 0);
}

#[test]
fn tuple_field_access_and_vec_of_fn_values() {
    let src = r#"
use std::vec::Vec;
use std::gc::collect;

struct Holder { id: i32, pair: (i32, (i32, i32)) }

fn add1(x: i32) -> i32 { x + 1 }
fn mul2(x: i32) -> i32 { x * 2 }
fn sum_pair(p: &(i32, i32)) -> i32 { p.0 + p.1 }

fn main() -> i32 {
    let t = (10, 20, 30);
    print(t.0); print(" "); print(t.2); print("\n");

    let mut p = (1, (2, 3));
    print(p.1.0); print(" "); print(p.1.1); print("\n");
    p.0 = 99;
    p.1.1 = 77;
    print(p.0); print(" "); print(p.1.1); print("\n");

    let pair = (add1, 5);
    print(pair.0(pair.1)); print("\n");

    let s = (4, 5);
    print(sum_pair(&s)); print("\n");

    let mut h = Holder { id: 1, pair: (10, (20, 30)) };
    h.pair.1.0 = 25;
    print(h.pair.1.0); print("\n");

    let n = 100;
    let fs: Vec<fn(i32) -> i32> = Vec::new();
    let i = 0;
    while i < 20 {
        let k = i;
        fs.push(|x: i32| x + k + n);
        i = i + 1;
    }
    fs.push(add1);
    fs.push(mul2);
    let junk: Vec<String> = Vec::new();
    let j = 0;
    while j < 200 {
        junk.push("garbage");
        j = j + 1;
    }
    collect();
    print(fs.len()); print("\n");
    let mut total = 0;
    let idx = 0;
    while idx < 20 {
        match fs.get(idx) { Some(f) => { total = total + f(1); }, None => { total = total - 1; } }
        idx = idx + 1;
    }
    print(total); print("\n");
    match fs.get(20) { Some(f) => print(f(10)), None => print(-1) }; print("\n");
    match fs.get(21) { Some(f) => print(f(10)), None => print(-1) }; print("\n");
    let r = fs.remove(20);
    match r { Some(f) => print(f(5)), None => print(-1) }; print("\n");
    let popped = fs.pop();
    match popped { Some(f) => print(f(6)), None => print(-1) }; print("\n");
    0
}
"#;
    let (code, out) = build_and_run_std("tuple_fnvec", src);
    assert_eq!(out, "10 30\n2 3\n99 77\n6\n9\n25\n22\n2210\n11\n20\n6\n12\n");
    assert_eq!(code, 0);
}

#[test]
fn float_remainder_and_large_int_literal_casts() {
    let src = r#"
fn main() -> i32 {
    print(7.5 % 2.0); print("\n");
    print(-7.5 % 2.0); print("\n");
    print(7.5 % -2.0); print("\n");
    print(7.0 % 2.5); print("\n");
    print(1.0 % 3.0); print("\n");

    print((5000000000 as u8) as i32); print("\n");
    print((5000000001 as u8) as i32); print("\n");
    print((4294967361 as u8) as i32); print("\n");
    print(5000000000 as i64); print("\n");
    print(-5000000000 as i64); print("\n");
    print(5000000000 as i32); print("\n");
    print(5000000000 as u32); print("\n");
    print(5000000000 as f64); print("\n");
    print(2654435761 as i64); print("\n");
    0
}
"#;
    let (code, out) = build_and_run_std("fmod_cast", src);
    assert_eq!(
        out,
        "1.5\n-1.5\n1.5\n2\n1\n0\n1\n65\n5000000000\n-5000000000\n705032704\n705032704\n5000000000\n2654435761\n"
    );
    assert_eq!(code, 0);
}

#[test]
fn unsigned_integer_semantics() {
    let src = r#"
fn main() -> i32 {
    print((3000000000 as u32) as i64); print("\n");
    print((3000000000 as u32) / (2 as u32)); print("\n");
    print((3000000000 as u32) > (1000000000 as u32)); print("\n");
    print(3000000000 as u32); print("\n");
    print((3000000000 as u32) as f64); print("\n");
    print((3000000000 as u32) as i32); print("\n");
    print((-1 as u32) as i64); print("\n");
    print(((200 as u8) + (100 as u8)) as i32); print("\n");
    print(((100 as i8) + (100 as i8)) as i32); print("\n");
    print((0 as u32) - (1 as u32)); print("\n");
    print(((7 as u32) / (2 as u32)) as i32); print("\n");
    print(((7 as u32) % (2 as u32)) as i32); print("\n");
    print((7 as i32) / (2 as i32)); print("\n");
    print((-7 as i32) / (2 as i32)); print("\n");
    print(((200 as u8) as i64)); print("\n");
    print(((200 as i8) as i64)); print("\n");
    print((5000000000 as u8) as i32); print("\n");
    print(255 as u8); print("\n");
    print((0 as u64) - (1 as u64)); print("\n");
    0
}
"#;
    let (code, out) = build_and_run_std("unsigned_sem", src);
    assert_eq!(
        out,
        "3000000000\n1500000000\ntrue\n3000000000\n3000000000\n-1294967296\n4294967295\n44\n-56\n4294967295\n3\n1\n3\n-3\n200\n-56\n0\n255\n18446744073709551615\n"
    );
    assert_eq!(code, 0);
}

#[test]
fn unsigned_containers_fields_enums_and_std_impls() {
    let src = r#"
use std::vec::Vec;
use std::hashmap::HashMap;
use std::ordmap::OrdMap;

struct S { a: u8, b: i8, c: u32 }

enum E { A(u8), B { x: u32 } }

fn same<T: Eq>(a: T, b: T) -> bool { a == b }

fn main() -> i32 {
    let bs: Vec<u8> = Vec::new();
    bs.push(200);
    bs.push(255);
    bs.push(300 as u8);
    let g0 = match bs.get(0) { Some(v) => v as i32, None => -1 };
    print(bs.len()); print(" "); print(g0); print("\n");

    let us: Vec<u32> = Vec::new();
    us.push(3000000000 as u32);
    us.push(4000000000 as u32);
    let g1 = match us.get(1) { Some(v) => v / (2 as u32), None => 0 };
    print(us.len()); print(" "); print(g1); print("\n");

    let mut s = S { a: 250, b: -100, c: 3000000000 as u32 };
    print(s.a as i32); print(" "); print(s.b as i32); print(" "); print(s.c); print("\n");
    s.a = 7;
    s.b = -5;
    s.c = 4000000000 as u32;
    print(s.a as i32); print(" "); print(s.b as i32); print(" "); print(s.c); print("\n");

    let e = E::A(200);
    match e { E::A(v) => { print(v as i32); print("\n"); }, E::B { x } => { print(x); print("\n"); } }
    let e2 = E::B { x: 3500000000 as u32 };
    match e2 { E::A(v) => { print(v as i32); print("\n"); }, E::B { x } => { print(x); print("\n"); } }

    print(same(Some(1), Some(1))); print(" ");
    print(same([1, 2], [1, 2])); print(" ");
    let r1: Result<i32, i32> = Ok(2);
    let r2: Result<i32, i32> = Err(2);
    print(same(r1, r2)); print("\n");

    let hm: HashMap<u64, i32> = HashMap::new();
    hm.insert(9000000000000000000 as u64, 5);
    match hm.get(9000000000000000000 as u64) { Some(v) => print(v), None => print(-1) }; print("\n");

    let om: OrdMap<u32, i32> = OrdMap::new();
    om.insert(7 as u32, 1);
    om.insert(3 as u32, 2);
    for (k, v) in om { print(k); print("="); print(v); print(" "); }
    print("\n");
    0
}
"#;
    let (code, out) = build_and_run_std("unsigned_std", src);
    assert_eq!(
        out,
        "3 200\n2 2000000000\n250 -100 3000000000\n7 -5 4000000000\n200\n3500000000\ntrue true false\n5\n7=1 3=2 \n"
    );
    assert_eq!(code, 0);
}

#[test]
fn match_and_if_branches_inherit_expected_type_from_prior_arm() {
    let src = r#"
fn main() -> i32 {
    let o: Option<u32> = Some(4000000000 as u32);
    let v = match o { Some(x) => x / (2 as u32), None => 0 };
    print(v); print("\n");
    let w = if true { v } else { 0 };
    print(w); print("\n");
    let z: i64 = 10000000000;
    let q = if true { z } else { 0 };
    print(q); print("\n");
    0
}
"#;
    let (code, out) = build_and_run_std("arm_expected", src);
    assert_eq!(out, "2000000000\n2000000000\n10000000000\n");
    assert_eq!(code, 0);
}

#[test]
fn std_time_now_ns_is_monotonic() {
    let src = r#"
use std::time::{now_ns, now_ms};
fn main() -> i32 {
    let a = now_ns();
    let mut i = 0;
    let mut acc = 0;
    while i < 1000 { acc = acc + i; i = i + 1; }
    let b = now_ns();
    if b >= a { print("mono"); } else { print("bad"); }
    print(" ");
    if now_ms() >= (0 as i64) { print("ok"); } else { print("bad"); }
    print(" ");
    print(acc);
    print("\n");
    0
}
"#;
    let (code, out) = build_and_run_std("std_time", src);
    assert_eq!(out, "mono ok 499500\n");
    assert_eq!(code, 0);
}

#[test]
fn std_string_methods_hashset_and_map_iterators() {
    let src = r#"
use std::string::from_i64;
use std::hashset::HashSet;
use std::hashmap::HashMap;
use std::ordmap::OrdMap;
use std::iter::{ToIter, Iterator};
use std::option::Option;

fn main() -> i32 {
    let t = "  hello, world, konlina  ".trim();
    print(t); print("|"); print(t.contains("world")); print("|");
    print(t.starts_with("hello")); print("|"); print(t.ends_with("lina")); print("|");
    print(t.substring(7, 12)); print("|");
    let parts = t.split(", ");
    print(parts.len()); print(":");
    for p in parts { print("["); print(p); print("]"); }
    print("\n");

    print("42".parse_i32().unwrap_or(-1)); print(" ");
    print("-2147483648".parse_i32().unwrap_or(0)); print(" ");
    print("2147483648".parse_i32().unwrap_or(-1)); print(" ");
    print("x".parse_i32().unwrap_or(-1)); print(" ");
    print("-9223372036854775808".parse_i64().unwrap_or(0)); print(" ");
    print("9223372036854775807".parse_i64().unwrap_or(0)); print(" ");
    print("9223372036854775808".parse_i64().unwrap_or(-1)); print("\n");
    print(from_i64(-9223372036854775807 - 1)); print(" ");
    print(from_i64(123)); print("\n");

    let set: HashSet<i32> = HashSet::new();
    print(set.insert(1)); print(" ");
    print(set.insert(2)); print(" ");
    print(set.insert(1)); print(" ");
    print(set.len()); print(" ");
    print(set.contains(2)); print(" ");
    print(set.remove(2)); print(" ");
    print(set.contains(2)); print(" ");
    set.insert(3);
    set.insert(4);
    let mut sum = 0;
    for x in set { sum = sum + x; }
    print(sum); print("\n");

    let hm: HashMap<i32, i32> = HashMap::new();
    hm.insert(1, 10);
    hm.insert(2, 20);
    hm.insert(3, 30);
    let mut acc = 0;
    for (k, v) in hm { acc = acc + k * v; }
    print(acc); print(" ");
    print(hm.to_iter().map(|p| p.0 + p.1).fold(0, |a, b| a + b)); print(" ");
    let om: OrdMap<i32, i32> = OrdMap::new();
    om.insert(2, 5);
    om.insert(1, 7);
    for (k, v) in om { print(k); print(":"); print(v); print(" "); }
    print("\n");
    0
}
"#;
    let (code, out) = build_and_run_std("std_string_hashset", src);
    assert_eq!(
        out,
        "hello, world, konlina|true|true|true|world|3:[hello][world][konlina]\n\
         42 -2147483648 -1 -1 -9223372036854775808 9223372036854775807 -1\n\
         -9223372036854775808 123\n\
         true true false 2 true true false 8\n\
         140 66 2:5 1:7 \n"
    );
    assert_eq!(code, 0);
}

#[test]
fn std_iter_filter_map() {
    let src = r#"
use std::iter::{ToIter, Iterator, range};
use std::vec::Vec;
use std::option::Option;

fn half_even(x: i32) -> Option<i32> {
    if x % 2 == 0 { Some(x / 2) } else { None }
}

fn main() -> i32 {
    let a = range(0, 10).filter_map(|x| if x % 2 == 0 { Some(x * x) } else { None }).collect();
    print(a.len()); print(":");
    for v in a { print(v); print(" "); }
    print("\n");

    let b = range(0, 10).filter_map(half_even).collect();
    for v in b { print(v); print(" "); }
    print("\n");

    let c = range(0, 20).filter_map(|x| if x % 3 == 0 { Some(x) } else { None })
        .map(|x| x + 1).filter(|x| x > 3).take(3).collect();
    for v in c { print(v); print(" "); }
    print("\n");

    let d = range(0, 5).filter_map(|x| if x > 100 { Some(x) } else { None }).collect();
    print(d.len()); print(" "); print(d.is_empty()); print("\n");

    let xs: Vec<i32> = Vec::new();
    xs.push(10); xs.push(-3); xs.push(0); xs.push(7); xs.push(25);
    let pos = xs.to_iter().filter_map(|x| if x > 0 { Some(x * 10) } else { None }).collect();
    for v in pos { print(v); print(" "); }
    print("\n");

    let parsed = "12 x 34 y 56 z".split(" ").to_iter().filter_map(|t| t.parse_i32()).collect();
    for v in parsed { print(v); print(" "); }
    print("\n");

    let mut acc = 0;
    range(1, 7).filter_map(|x| if x % 2 == 1 { Some(x) } else { None }).for_each(|v| { acc = acc + v; });
    print(acc); print(" ");
    print(range(0, 10).filter_map(half_even).count()); print(" ");
    print(range(0, 10).filter_map(half_even).last().unwrap_or(-1)); print(" ");
    print(range(0, 10).filter_map(half_even).fold(0, |a, b| a + b)); print("\n");
    0
}
"#;
    let (code, out) = build_and_run_std("iter_filter_map", src);
    assert_eq!(
        out,
        "5:0 4 16 36 64 \n\
         0 1 2 3 4 \n\
         4 7 10 \n\
         0 true\n\
         100 70 250 \n\
         12 34 56 \n\
         9 5 4 10\n"
    );
    assert_eq!(code, 0);
}

#[test]
fn tuple_structural_equality() {
    let src = r#"
use std::option::Option;

struct P { x: i32, y: i32 }
impl Eq for P {
    fn eq(self: &P, other: P) -> bool {
        if self.x == other.x { self.y == other.y } else { false }
    }
}

fn same<T: Eq>(a: T, b: T) -> bool { a == b }

fn main() -> i32 {
    let a = (1, 2);
    let b = (1, 2);
    let c = (1, 3);
    print(a == b); print(" "); print(a == c); print(" "); print(a != c); print(" "); print(a != b); print("\n");

    let s1 = (1, "hi");
    let s2 = (1, "hi");
    let s3 = (1, "yo");
    print(s1 == s2); print(" "); print(s1 == s3); print(" "); print(s1 != s3); print("\n");

    let n1 = (1, (2, 3));
    let n2 = (1, (2, 3));
    let n3 = (1, (2, 4));
    print(n1 == n2); print(" "); print(n1 == n3); print(" "); print(n1 != n3); print("\n");

    let o1 = (Some(1), [1, 2]);
    let o2 = (Some(1), [1, 2]);
    let o3 = (Some(2), [1, 2]);
    print(o1 == o2); print(" "); print(o1 == o3); print("\n");

    let p1 = (P { x: 1, y: 2 }, 3);
    let p2 = (P { x: 1, y: 2 }, 3);
    let p3 = (P { x: 1, y: 9 }, 3);
    print(p1 == p2); print(" "); print(p1 == p3); print("\n");

    print(same((1, "a"), (1, "a"))); print(" "); print(same((1, "a"), (2, "a"))); print("\n");

    let q1: Option<(i32, i32)> = Some((1, 2));
    let q2: Option<(i32, i32)> = Some((1, 2));
    let q3: Option<(i32, i32)> = Some((1, 3));
    print(q1 == q2); print(" "); print(q1 == q3); print("\n");

    let l1 = [(1, 2), (3, 4)];
    let l2 = [(1, 2), (3, 4)];
    let l3 = [(1, 2), (3, 5)];
    print(l1 == l2); print(" "); print(l1 == l3); print("\n");

    let u1 = ();
    let u2 = ();
    print(u1 == u2); print(" ");
    print((1, (2, 3)) == (1, (2, 3))); print("\n");
    0
}
"#;
    let (code, out) = build_and_run_std("tuple_eq", src);
    assert_eq!(
        out,
        "true false true false\n\
         true false true\n\
         true false true\n\
         true false\n\
         true false\n\
         true false\n\
         true false\n\
         true false\n\
         true true\n"
    );
    assert_eq!(code, 0);
}

#[test]
fn std_string_repeat_replace_and_vec_join() {
    let src = r#"
use std::vec::Vec;

fn main() -> i32 {
    print("ab".repeat(3)); print("|");
    print("x".repeat(0)); print("|");
    print("x".repeat(-2)); print("|");
    print("".repeat(5)); print("|");
    print("abc".repeat(1)); print("\n");

    print("a-b-c".replace("-", "::")); print("|");
    print("hello world".replace("o", "0")); print("|");
    print("aaaa".replace("aa", "b")); print("|");
    print("abc".replace("z", "!")); print("|");
    print("abc".replace("abc", "")); print("|");
    print("abc".replace("", "-")); print("|");
    print("".replace("", "-")); print("|");
    print("abc".replace("", "")); print("|");
    print("a,b,,c".replace(",", ";")); print("\n");

    let parts: Vec<String> = "hello, world, konlina".split(", ");
    print(parts.join("-")); print("|");
    print(parts.join("")); print("|");
    let empty: Vec<String> = Vec::new();
    print("["); print(empty.join(",")); print("]"); print("|");
    let one: Vec<String> = Vec::new();
    one.push("solo");
    print(one.join("--")); print("|");
    print("  a  b  c  ".trim().split(" ").join("_"));
    print("\n");
    0
}
"#;
    let (code, out) = build_and_run_std("str_repeat_replace_join", src);
    assert_eq!(
        out,
        "ababab||||abc\n\
         a::b::c|hell0 w0rld|bb|abc||-a-b-c-|-|abc|a;b;;c\n\
         hello-world-konlina|helloworldkonlina|[]|solo|a__b__c\n"
    );
    assert_eq!(code, 0);
}

#[test]
fn std_regex_is_match_find_replace_split() {
    let src = r##"
use std::regex::{Regex, is_match};
use std::string::from_i32;

fn rx_ok(pat: String, text: String) -> String {
    match Regex::new(pat) {
        Ok(re) => if re.is_match(text) { "T" } else { "F" },
        Err(_) => "E"
    }
}

fn rx_find(pat: String, text: String) -> String {
    match Regex::new(pat) {
        Ok(re) => match re.find(text) {
            Some(m) => from_i32(m.0) + "-" + from_i32(m.1),
            None => "none"
        },
        Err(_) => "err"
    }
}

fn rx_rep(pat: String, text: String, rep: String) -> String {
    match Regex::new(pat) {
        Ok(re) => re.replace_all(text, rep),
        Err(_) => "err"
    }
}

fn rx_rep1(pat: String, text: String, rep: String) -> String {
    match Regex::new(pat) {
        Ok(re) => re.replace_first(text, rep),
        Err(_) => "err"
    }
}

fn rx_split(pat: String, text: String) -> String {
    match Regex::new(pat) {
        Ok(re) => re.split(text).join("|"),
        Err(_) => "err"
    }
}

fn main() -> i32 {
    print(rx_ok("abc", "xxabcyy")); print(",");
    print(rx_ok("^abc$", "abc")); print(",");
    print(rx_ok("^abc$", "xabc")); print(",");
    print(rx_ok("a.c", "abc")); print(",");
    print(rx_ok("a.c", "a\nc")); print(",");
    print(rx_ok("^[a-c]+$", "abcabc")); print(",");
    print(rx_ok("^[^0-9]+$", "abc")); print(",");
    print(rx_ok("^[^0-9]+$", "ab3")); print(",");
    print(rx_ok("^\\d+$", "12345")); print(",");
    print(rx_ok("^\\w+$", "a_1Z")); print(",");
    print(rx_ok("a\\sb", "a b")); print(",");
    print(rx_ok("^(cat|dog)$", "dog")); print(",");
    print(rx_ok("^(cat|dog)$", "cow")); print(",");
    print(rx_ok("^(ab)+$", "ababab")); print(",");
    print(rx_ok("^a*b$", "aaab")); print(",");
    print(rx_ok("^ab?c$", "ac")); print(",");
    print(rx_ok("^ab?c$", "abbc")); print(",");
    print(rx_ok("^a\\.b$", "a.b")); print(",");
    print(rx_ok("^a\\.b$", "axb")); print(",");
    print(rx_ok("^[\\d-]+$", "1-2")); print("|");
    print(rx_ok("(", "")); print(rx_ok("[a-", "")); print(rx_ok("*", ""));
    print(rx_ok("a)", "")); print(rx_ok("\\q", "")); print(rx_ok("[z-a]", "")); print("|");
    print(rx_find("o", "hello world")); print(",");
    print(rx_find("l+", "hello")); print(",");
    print(rx_find("\\d+", "ab123cd")); print(",");
    print(rx_find("^", "abc")); print(",");
    print(rx_find("$", "abc")); print(",");
    print(rx_find("z", "abc")); print("|");
    print(rx_rep("-", "a-b-c", "::")); print(",");
    print(rx_rep("aa", "aaaa", "b")); print(",");
    print(rx_rep("", "abc", "-")); print(",");
    print(rx_rep("abc", "abc", "")); print(",");
    print(rx_rep("\\d+", "a12b345c", "#")); print(",");
    print(rx_rep1("o", "foo boo", "0")); print("|");
    print(rx_split("\\d+", "a12b345c")); print(",");
    print(rx_split("\\s+", "  hello   world  ")); print(",");
    print(rx_split("", "abc")); print(",");
    print(rx_split("z", "abc")); print("|");
    match is_match("^ok$", "ok") {
        Ok(b) => { if b { print("T"); } else { print("F"); }; },
        Err(_) => { print("E"); }
    };
    print("\n");
    0
}
"##;
    let (code, out) = build_and_run_std("std_regex", src);
    assert_eq!(
        out,
        "T,T,F,T,F,T,T,F,T,T,T,T,F,T,T,T,F,T,F,T|EEEEEE|4-5,2-4,2-5,0-0,3-3,none|\
         a::b::c,bb,-a-b-c-,,a#b#c,f0o boo|a|b|c,|hello|world|,,abc|T\n"
    );
    assert_eq!(code, 0);
}

#[test]
fn std_iter_find_position_step_cycle() {
    let src = r#"
use std::iter::{range, ToIter};
use std::string::from_i32;
use std::vec::Vec;

fn join_ints(v: &Vec<i32>) -> String {
    let s = "";
    let i = 0;
    while i < v.len() {
        if i > 0 { s = s + " "; };
        match v.get(i) {
            Some(x) => { s = s + from_i32(x); },
            None => {}
        };
        i = i + 1;
    };
    s
}

fn main() -> i32 {
    let a = range(0, 10);
    match a.find(|x| x > 5) {
        Some(v) => { print(v); },
        None => { print("none"); }
    };
    print("|");
    let b = range(0, 10);
    match b.find(|x| x > 100) {
        Some(_) => { print("some"); },
        None => { print("none"); }
    };
    print("|");
    let c = range(0, 10);
    match c.find_map(|x| if x % 3 == 2 { Some(x * 10) } else { None }) {
        Some(v) => { print(v); },
        None => { print("none"); }
    };
    print("|");
    let d = range(0, 10);
    match d.position(|x| x * x > 30) {
        Some(v) => { print(v); },
        None => { print("none"); }
    };
    print("|");
    let e = range(0, 5);
    match e.position(|x| x > 100) {
        Some(_) => { print("some"); },
        None => { print("none"); }
    };
    print("|");
    let s: Vec<i32> = range(0, 10).step_by(3).collect();
    print(join_ints(&s)); print("|");
    let s2: Vec<i32> = range(0, 7).step_by(2).collect();
    print(join_ints(&s2)); print("|");
    let s3: Vec<i32> = range(0, 3).step_by(0).collect();
    print(join_ints(&s3)); print("|");
    let cyc: Vec<i32> = range(1, 4).cycle().take(7).collect();
    print(join_ints(&cyc)); print("|");
    let v: Vec<i32> = Vec::new();
    v.push(7); v.push(8);
    let vc: Vec<i32> = v.to_iter().cycle().take(5).collect();
    print(join_ints(&vc)); print("|");
    let ec: Vec<i32> = range(0, 0).cycle().take(3).collect();
    print(ec.len()); print("|");
    let f = range(0, 5);
    if f.any(|x| x == 3) { print("T"); } else { print("F"); };
    let g = range(0, 5);
    if g.all(|x| x < 5) { print("T"); } else { print("F"); };
    let h = range(0, 5);
    if h.all(|x| x < 4) { print("T"); } else { print("F"); };
    print("|");
    let vi: Vec<i32> = Vec::new();
    vi.push(4); vi.push(9); vi.push(16);
    let it = vi.to_iter();
    match it.find_map(|x| if x > 10 { Some(x) } else { None }) {
        Some(x) => { print(x); },
        None => { print("none"); }
    };
    print("|");
    let it2 = vi.to_iter();
    match it2.position(|x| x == 9) {
        Some(x) => { print(x); },
        None => { print("none"); }
    };
    print("\n");
    0
}
"#;
    let (code, out) = build_and_run_std("std_iter_more", src);
    assert_eq!(
        out,
        "6|none|20|6|none|0 3 6 9|0 2 4 6|0 1 2|1 2 3 1 2 3 1|7 8 7 8 7|0|TTF|16|1\n"
    );
    assert_eq!(code, 0);
}

#[test]
fn pattern_binding_not_shadowed_by_module_or_item_name() {
    // 用户根模块/项名不得抢占 `match` 模式里的局部绑定名（含标准库合成默认方法体）。
    let src = r#"
use std::iter::{range, ToIter};
use std::option::Option;

mod m { pub fn f() -> i32 { 1 } }
mod v { pub fn g() -> i32 { 2 } }

fn main() -> i32 {
    let o: Option<i32> = Some(7);
    match o {
        Some(m) => { print(m); },
        None => {}
    };
    print(" ");
    let p: Option<i32> = Some(9);
    match p {
        Some(v) => { print(v); },
        None => {}
    };
    print(" ");
    print(m::f() + v::g());
    print(" ");
    let r = range(0, 10);
    match r.find(|x| x > 5) {
        Some(v) => { print(v); },
        None => { print("none"); }
    };
    print(" ");
    let r2 = range(0, 10);
    match r2.find_map(|x| if x > 3 { Some(x * 2) } else { None }) {
        Some(m) => { print(m); },
        None => { print("none"); }
    };
    print("\n");
    0
}
"#;
    let (code, out) = build_and_run_std("pat_bind_mod", src);
    assert_eq!(out, "7 9 3 6 8\n");
    assert_eq!(code, 0);
}

#[test]
fn std_string_chars_iterator_and_index_of() {
    let src = r#"
use std::iter::{Iterator, ToIter};
use std::vec::Vec;
use std::string::from_i32;

fn main() -> i32 {
    // 基础 ASCII
    let a: Vec<char> = "abc".chars().collect();
    print(a.len()); print(":");
    let i = 0;
    while i < a.len() {
        print(a.get(i).unwrap_or('?')); print(" ");
        i = i + 1;
    };
    print("|");
    // Unicode：é(2 字节) 中(3 字节) 😀(4 字节)
    let s = "héllo中😀";
    print(s.len()); print(" "); print(s.chars().count()); print("|");
    let it = s.chars();
    let done = false;
    let cps = "";
    while !done {
        match it.next() {
            Some(c) => { cps = cps + from_i32(c as i32) + ","; },
            None => { done = true; }
        }
    };
    print(cps); print("|");
    // for-in 走 Chars 的 ToIter
    let acc = 0;
    for c in "aé中".chars() {
        acc = acc + (c as i32);
    };
    print(acc); print("|");
    // index_of：字节偏移
    print("hello".index_of("ll").unwrap_or(-1)); print(" ");
    print("hello".index_of("z").unwrap_or(-1)); print(" ");
    print("hello".index_of("").unwrap_or(-1)); print(" ");
    print("hello".index_of("hello").unwrap_or(-1)); print(" ");
    print("héllo".index_of("llo").unwrap_or(-1)); print(" ");
    print("".index_of("a").unwrap_or(-1)); print("|");
    // chars 支持 cycle
    let cyc: Vec<char> = "ab".chars().cycle().take(5).collect();
    let j = 0;
    while j < cyc.len() {
        print(cyc.get(j).unwrap_or('?')); j = j + 1;
    };
    print("\n");
    0
}
"#;
    let (code, out) = build_and_run_std("str_chars_index_of", src);
    assert_eq!(
        out,
        "3:a b c |13 7|104,233,108,108,111,20013,128512,|20343|2 -1 0 0 3 -1|ababa\n"
    );
    assert_eq!(code, 0);
}

#[test]
fn std_iter_cycle_clone_bound_and_chaining() {
    // `Iterator::cycle` 现在是 Rust 风格的 `where Self: Clone` 默认方法：
    // 链式适配器（Map/Filter/Enumerate/Chars 等）在内部迭代器可 Clone 时也可 cycle。
    let src = r#"
use std::iter::{range, ToIter};
use std::string::from_i32;
use std::vec::Vec;

fn join(v: &Vec<i32>) -> String {
    let s = "";
    let i = 0;
    while i < v.len() {
        if i > 0 { s = s + " "; };
        match v.get(i) {
            Some(x) => { s = s + from_i32(x); },
            None => {}
        };
        i = i + 1;
    };
    s
}

fn main() -> i32 {
    let a: Vec<i32> = range(0, 3).map(|x| x * 2).cycle().take(7).collect();
    print(join(&a)); print("|");
    let b: Vec<i32> = range(0, 10).filter(|x| x % 3 == 0).enumerate().cycle().take(8).map(|p| p.0 * 10 + p.1).collect();
    print(join(&b)); print("|");
    let c: Vec<i32> = "ab".chars().cycle().take(5).map(|ch| ch as i32).collect();
    print(join(&c)); print("\n");
    0
}
"#;
    let (code, out) = build_and_run_std("iter_cycle_chain", src);
    assert_eq!(out, "0 2 4 0 2 4 0|0 13 26 39 0 13 26 39|97 98 97 98 97\n");
    assert_eq!(code, 0);

    // 接收者不满足方法级 `where Self: Clone`：类型检查阶段报错（含具体原因）。
    let bad_generic = r#"
use std::iter::{Iterator, range};

fn bad<I: Iterator>(it: I) -> i32 {
    let c = it.cycle();
    0
}

fn main() -> i32 { bad(range(0, 3)) }
"#;
    let bad_concrete = r#"
use std::iter::Iterator;
use std::option::Option;

struct Count { n: i32 }

impl Iterator for Count {
    type Item = i32;
    fn next(self: &Self) -> Option<i32> {
        if self.n > 0 { self.n = self.n - 1; Some(self.n) } else { None }
    }
}

fn main() -> i32 {
    let c = Count { n: 3 };
    let it = c.cycle();
    0
}
"#;
    for (tag, src) in [("iter_cycle_bound_gen", bad_generic), ("iter_cycle_bound_con", bad_concrete)] {
        let dir = unique_dir(tag);
        let main_path = dir.join("main.kon");
        let exe = dir.join("prog.exe");
        fs::write(&main_path, src).unwrap();
        let cfg = konlina_syntax::LoaderConfig { std_dir: Some(workspace_std_dir()) };
        let err = konlinac::build_executable_file_with_config(&main_path, &exe, &cfg)
            .expect_err("缺少 Clone 约束应报类型错误");
        assert!(err.contains("requires `Self: Clone"), "{}", err);
        let _ = fs::remove_dir_all(&dir);
    }
}

#[test]
fn dyn_trait_polymorphic_dispatch_and_coercion() {
    // `&dyn Trait`：`&Concrete → &dyn Trait` 隐式强制（let/实参/返回/字段/元素/赋值/`as`），
    // 16 字节 GC cell `(data, vtable)`，vtable 静态只读函数地址表 + 间接调用。
    // 覆盖：超 trait 方法、默认方法、标量 `&Self` 装箱、Vec<&dyn Trait> 异构集合、
    // 泛型函数体内强制（按单态化实例生成 vtable）、GC 回收后 dyn 值与数据存活。
    let src = r#"
use std::vec::Vec;
use std::option::Option;
use std::gc::collect;

trait Named { fn name(self: &Self) -> i32; }
trait Show: Named {
    fn show(self: &Self) -> i32;
    fn plus(self: &Self, n: i32) -> i32;
    fn twice(self: &Self) -> i32 { self.show() + self.show() }
}

struct P { x: i32 }
struct Q { a: i32, b: i32 }

impl Named for P { fn name(self: &Self) -> i32 { 100 + self.x } }
impl Show for P {
    fn show(self: &Self) -> i32 { self.x }
    fn plus(self: &Self, n: i32) -> i32 { self.x + n }
}
impl Named for Q { fn name(self: &Self) -> i32 { 200 + self.a } }
impl Show for Q {
    fn show(self: &Self) -> i32 { self.a * 10 + self.b }
    fn plus(self: &Self, n: i32) -> i32 { self.a + self.b + n }
}
impl Named for i32 { fn name(self: &Self) -> i32 { *self } }
impl Show for i32 {
    fn show(self: &Self) -> i32 { *self }
    fn plus(self: &Self, n: i32) -> i32 { *self + n }
}

fn total(s: &dyn Show) -> i32 {
    s.show() + s.plus(100)
}

fn pick(flag: bool) -> &dyn Show {
    if flag { &P { x: 7 } } else { &Q { a: 2, b: 3 } }
}

fn twice_generic<T: Show>(x: &T) -> i32 {
    let s: &dyn Show = x;
    s.twice()
}

fn main() -> i32 {
    let p = P { x: 5 };
    let s: &dyn Show = &p;
    print(s.show()); print(" "); print(s.plus(3)); print("|");
    print(total(&p)); print(" ");
    print(total(&Q { a: 1, b: 2 })); print(" ");
    print(total(&42)); print("|");
    print(pick(true).show()); print(" "); print(pick(false).name()); print("|");
    let xs: Vec<&dyn Show> = Vec::new();
    xs.push(&p);
    xs.push(&Q { a: 4, b: 5 });
    xs.push(&7);
    let i = 0;
    while i < xs.len() {
        match xs.get(i) {
            Some(x) => { print(x.show()); print(" "); },
            None => {}
        };
        i = i + 1;
    };
    print("|");
    let e = &p as &dyn Show;
    print(e.twice()); print("|");
    let n = 21;
    let si: &dyn Show = &n;
    print(si.show()); print(" "); print(si.name()); print("|");
    print(twice_generic(&p)); print(" "); print(twice_generic(&9)); print("|");
    let keep: &dyn Show = &P { x: 77 };
    let j = 0;
    while j < 300 {
        let junk = Q { a: j, b: j };
        j = j + 1;
    };
    collect();
    print(keep.show()); print(" ");
    let k: &dyn Show = &Q { a: 8, b: 9 };
    collect();
    print(k.show()); print("\n");
    0
}
"#;
    let (code, out) = build_and_run_std("dyn_trait_poly", src);
    assert_eq!(out, "5 8|110 115 184|7 202|5 45 7 |10|21 21|10 18|77 89\n");
    assert_eq!(code, 0);

    // 对象安全与强制校验的报错用例
    let cases: Vec<(&str, &str, &str)> = vec![
        (
            "dyn_err_assoc",
            r#"
trait It { type Item; fn get(self: &Self) -> i32; }
struct P { x: i32 }
impl It for P { type Item = i32; fn get(self: &Self) -> i32 { self.x } }
fn main() -> i32 { let p = P { x: 1 }; let s: &dyn It = &p; s.get() }
"#,
            "缺少关联类型绑定",
        ),
        (
            "dyn_err_generic",
            r#"
trait G { fn f<T>(self: &Self, x: T) -> i32; }
struct P { x: i32 }
impl G for P { fn f<T>(self: &Self, x: T) -> i32 { self.x } }
fn main() -> i32 { let p = P { x: 1 }; let s: &dyn G = &p; 0 }
"#,
            "含泛型参数",
        ),
        (
            "dyn_err_ret_self",
            r#"
trait C { fn dup(self: &Self) -> Self; }
struct P { x: i32 }
impl C for P { fn dup(self: &Self) -> Self { P { x: self.x } } }
fn main() -> i32 { let p = P { x: 1 }; let s: &dyn C = &p; 0 }
"#,
            "返回类型含 `Self`",
        ),
        (
            "dyn_err_by_value",
            r#"
trait D { fn eat(self: Self) -> i32; }
struct P { x: i32 }
impl D for P { fn eat(self: Self) -> i32 { self.x } }
fn main() -> i32 { let p = P { x: 1 }; let s: &dyn D = &p; 0 }
"#,
            "接收者必须是 `self: &Self`",
        ),
        (
            "dyn_err_unimpl",
            r#"
trait Show { fn show(self: &Self) -> i32; }
struct Z { x: i32 }
fn main() -> i32 { let z = Z { x: 1 }; let s: &dyn Show = &z; 0 }
"#,
            "未实现 trait `Show`",
        ),
        (
            "dyn_err_cast",
            r#"
trait Show { fn show(self: &Self) -> i32; }
struct P { x: i32 }
impl Show for P { fn show(self: &Self) -> i32 { self.x } }
fn main() -> i32 { let p = P { x: 1 }; let s = p as &dyn Show; 0 }
"#,
            "需要 `&具体类型` 表达式",
        ),
        (
            "dyn_err_builtin",
            r#"
fn main() -> i32 { let x = 1; let s: &dyn Clone = &x; 0 }
"#,
            "内建 trait",
        ),
    ];
    for (tag, src, needle) in cases {
        let dir = unique_dir(tag);
        let main_path = dir.join("main.kon");
        let exe = dir.join("prog.exe");
        fs::write(&main_path, src).unwrap();
        let cfg = konlina_syntax::LoaderConfig { std_dir: Some(workspace_std_dir()) };
        let err = konlinac::build_executable_file_with_config(&main_path, &exe, &cfg)
            .expect_err("应报类型错误");
        assert!(err.contains(needle), "tag={} err={}", tag, err);
        let _ = fs::remove_dir_all(&dir);
    }
}

#[test]
fn dyn_trait_assoc_type_bindings_and_mutable_receivers() {
    // `dyn Trait<Item = ...>` 关联类型绑定：方法签名里的 `Self::Item` 归约为绑定类型；
    // 超 trait 的关联类型、trait 默认绑定、标量/异构 `Vec<&dyn Iterator<Item = i32>>` 遍历；
    // 引用默认可变，`&dyn Trait` 上 `self: &Self` 方法可直接改写对象（`&mut dyn Trait` 同义）。
    let src = r#"
use std::vec::Vec;
use std::iter::{range, Iterator, ToIter};

trait Producer {
    type Out;
    fn produce(self: &Self) -> Self::Out;
    fn tag(self: &Self) -> i32;
}

struct A { x: i32 }
struct B { s: String }

impl Producer for A {
    type Out = i32;
    fn produce(self: &Self) -> Self::Out { self.x * 10 }
    fn tag(self: &Self) -> i32 { 1 }
}
impl Producer for B {
    type Out = String;
    fn produce(self: &Self) -> Self::Out { self.s.concat("!") }
    fn tag(self: &Self) -> i32 { 2 }
}

trait Counter {
    fn bump(self: &Self) -> i32;
    fn value(self: &Self) -> i32;
}
struct C { n: i32 }
impl Counter for C {
    fn bump(self: &Self) -> i32 { self.n = self.n + 1; self.n }
    fn value(self: &Self) -> i32 { self.n }
}

trait Base { type Item; fn next_item(self: &Self) -> Option<Self::Item>; }
trait Sub: Base { fn extra(self: &Self) -> i32; }
struct S { n: i32 }
impl Base for S { type Item = i32; fn next_item(self: &Self) -> Option<i32> { Some(self.n) } }
impl Sub for S { fn extra(self: &Self) -> i32 { self.n * 2 } }

trait Def { type Out = i32; fn get(self: &Self) -> Self::Out; }
struct D { v: i32 }
impl Def for D { fn get(self: &Self) -> i32 { self.v + 1 } }

fn take_sum(it: &dyn Iterator<Item = i32>) -> i32 {
    let total = 0;
    let running = true;
    while running {
        match it.next() {
            Some(v) => { total = total + v; },
            None => { running = false; }
        };
    };
    total
}

fn bump_twice(c: &mut dyn Counter) -> i32 {
    c.bump();
    c.bump()
}

fn run_generic<I: Iterator>(it: &I) -> i32 {
    take_sum(it)
}

fn main() -> i32 {
    let a = A { x: 4 };
    let b = B { s: "hi" };
    let pa: &dyn Producer<Out = i32> = &a;
    let pb: &dyn Producer<Out = String> = &b;
    print(pa.produce()); print(" ");
    print(pb.produce()); print(" ");
    print(pa.tag() + pb.tag()); print("|");
    print(take_sum(&range(1, 5))); print(" ");
    print(take_sum(&range(0, 4).map(|x| x * 3))); print(" ");
    let v: Vec<i32> = Vec::new();
    v.push(10);
    v.push(20);
    print(take_sum(&v.to_iter())); print("|");
    let xs: Vec<&dyn Iterator<Item = i32>> = Vec::new();
    xs.push(&range(0, 3));
    xs.push(&range(1, 4).map(|x| x * 100));
    let i = 0;
    while i < xs.len() {
        match xs.get(i) {
            Some(it) => { print(take_sum(it)); print(" "); },
            None => {}
        };
        i = i + 1;
    };
    print("|");
    let c = C { n: 10 };
    let d: &dyn Counter = &c;
    print(d.bump()); print(" ");
    print(bump_twice(&c)); print(" ");
    print(c.value()); print("|");
    let sv = S { n: 7 };
    let su: &dyn Sub<Item = i32> = &sv;
    print(su.next_item() ?? 0); print(" "); print(su.extra()); print("|");
    let dv = D { v: 4 };
    let dd: &dyn Def = &dv;
    print(dd.get()); print("|");
    print(run_generic(&range(2, 5))); print("\n");
    0
}
"#;
    let (code, out) = build_and_run_std("dyn_trait_assoc", src);
    assert_eq!(out, "40 hi! 3|10 18 30|3 600 |11 13 13|7 14|5|9\n");
    assert_eq!(code, 0);

    // 关联类型绑定与对象安全的报错用例
    let cases: Vec<(&str, &str, &str)> = vec![
        (
            "dyn_assoc_missing",
            r#"
trait P { type Out; fn get(self: &Self) -> Self::Out; }
struct A { x: i32 }
impl P for A { type Out = i32; fn get(self: &Self) -> i32 { self.x } }
fn main() -> i32 { let a = A { x: 1 }; let p: &dyn P = &a; 0 }
"#,
            "缺少关联类型绑定",
        ),
        (
            "dyn_assoc_mismatch",
            r#"
trait P { type Out; fn get(self: &Self) -> Self::Out; }
struct A { x: i32 }
impl P for A { type Out = i32; fn get(self: &Self) -> i32 { self.x } }
fn main() -> i32 { let a = A { x: 1 }; let p: &dyn P<Out = String> = &a; 0 }
"#,
            "与 `dyn P<Out = String>` 不符",
        ),
        (
            "dyn_assoc_unknown",
            r#"
trait P { type Out; fn get(self: &Self) -> Self::Out; }
struct A { x: i32 }
impl P for A { type Out = i32; fn get(self: &Self) -> i32 { self.x } }
fn main() -> i32 { let a = A { x: 1 }; let p: &dyn P<Bad = i32> = &a; 0 }
"#,
            "没有关联类型 `Bad`",
        ),
        (
            "dyn_assoc_iter_mismatch",
            r#"
use std::iter::{range, Iterator};
fn main() -> i32 {
    let it = range(0, 3).map(|x| "s");
    let d: &dyn Iterator<Item = i32> = &it;
    0
}
"#,
            "关联类型 `Item` 为 `String`",
        ),
        (
            "dyn_assoc_sized_method",
            r#"
use std::iter::{range, Iterator};
fn main() -> i32 {
    let d: &dyn Iterator<Item = i32> = &range(0, 3);
    let m = d.map(|x| x * 2);
    0
}
"#,
            "requires `Self: Sized`",
        ),
    ];
    for (tag, src, needle) in cases {
        let dir = unique_dir(tag);
        let main_path = dir.join("main.kon");
        let exe = dir.join("prog.exe");
        fs::write(&main_path, src).unwrap();
        let cfg = konlina_syntax::LoaderConfig { std_dir: Some(workspace_std_dir()) };
        let err = konlinac::build_executable_file_with_config(&main_path, &exe, &cfg)
            .expect_err("应报类型错误");
        assert!(err.contains(needle), "tag={} err={}", tag, err);
        let _ = fs::remove_dir_all(&dir);
    }
}
