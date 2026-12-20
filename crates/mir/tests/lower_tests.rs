use konlina_mir::{
    lower_module, MirBinOp, MirModule, MirOperand, MirRvalue, MirStmt, MirTerminator, MirTy,
};
use konlina_syntax::parse;
use konlina_typeck::{check_detailed, lower_program};

fn mir(src: &str) -> Result<MirModule, konlina_mir::MirError> {
    let program = parse(src).unwrap_or_else(|e| panic!("parse failed: {}", e));
    let hir = lower_program(&program).unwrap_or_else(|e| panic!("lower failed: {}", e.message));
    let checked = check_detailed(&hir).unwrap_or_else(|e| panic!("typeck failed: {}", e));
    lower_module(&hir, &checked)
}

#[test]
fn lowers_function_signature_and_arithmetic() {
    let m = mir("fn add(a: i32, b: i32) -> i32 { a + b }").unwrap();
    assert_eq!(m.functions.len(), 1);
    let f = &m.functions[0];
    assert_eq!(f.name, "add");
    assert_eq!(f.params.len(), 2);
    assert_eq!(f.ret, MirTy::I32);
    assert_eq!(f.locals[0].ty, MirTy::I32);
    assert_eq!(f.blocks.len(), 1);
    assert!(matches!(f.blocks[0].term, MirTerminator::Return(Some(_))));

    let has_add = f.blocks[0].stmts.iter().any(|s| {
        matches!(
            s,
            MirStmt::Assign { value: MirRvalue::Binary { op: MirBinOp::Add, ty: MirTy::I32, .. }, .. }
        )
    });
    assert!(has_add, "应生成 i32 加法语句");
}

#[test]
fn lowers_if_to_branch_and_join() {
    let m = mir("fn pick(b: bool) -> i32 { if b { 1 } else { 2 } }").unwrap();
    let f = &m.functions[0];
    // entry + then + else + join
    assert_eq!(f.blocks.len(), 4);
    assert!(matches!(f.blocks[f.entry as usize].term, MirTerminator::Branch { .. }));
    assert_eq!(f.locals[0].ty, MirTy::Bool);
}

#[test]
fn lowers_while_sugar_into_loop_blocks() {
    let src = "fn sum_to(n: i32) -> i32 { let acc = 0; let i = 1; while i <= n { acc = acc + i; i = i + 1; } acc }";
    let m = mir(src).unwrap();
    let f = &m.functions[0];
    assert!(f.blocks.len() >= 5, "while 降级后应包含循环头/分支/回边等基本块");
    // 应出现条件分支与回跳
    assert!(f.blocks.iter().any(|b| matches!(b.term, MirTerminator::Branch { .. })));
    assert!(f.blocks.iter().any(|b| matches!(b.term, MirTerminator::Goto(_))));
    // 循环变量被重新赋值（acc = acc + i）
    let assigns_twice = f
        .blocks
        .iter()
        .flat_map(|b| b.stmts.iter())
        .filter(|s| matches!(s, MirStmt::Assign { value: MirRvalue::Binary { .. }, .. }))
        .count();
    assert!(assigns_twice >= 2);
}

#[test]
fn lowers_literal_match_to_branches() {
    let src = "fn f(n: i32) -> i32 { match n { 0 => 10, 1 | 2 => 20, _ => 30 } }";
    let m = mir(src).unwrap();
    let f = &m.functions[0];
    assert!(f.blocks.len() >= 5);
    // 字面量比较（==）都在比较整数字面量
    let cmps = f
        .blocks
        .iter()
        .flat_map(|b| b.stmts.iter())
        .filter(|s| {
            matches!(
                s,
                MirStmt::Assign { value: MirRvalue::Binary { op: MirBinOp::Eq, .. }, .. }
            )
        })
        .count();
    assert_eq!(cmps, 3, "0 / 1 / 2 三个字面量各需一次比较");
}

#[test]
fn print_lowers_to_runtime_call() {
    let m = mir("fn main() -> i32 { print(\"hi\"); print(1); print(true); 0 }").unwrap();
    let f = &m.functions[0];
    let calls: Vec<String> = f
        .blocks
        .iter()
        .flat_map(|b| b.stmts.iter())
        .filter_map(|s| match s {
            MirStmt::Call { func, .. } => Some(func.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(
        calls,
        vec!["konlina_rt_str_print", "konlina_rt_print_i32", "konlina_rt_print_bool"]
    );
}

#[test]
fn rejects_scalar_reference_with_span() {
    let err = mir("fn main() -> i32 { let x = 1; let r = &x; 0 }").unwrap_err();
    assert!(err.message.contains("标量引用"), "{}", err.message);
    assert!(err.span.line >= 1);
}

#[test]
fn string_ops_lower_to_runtime_calls() {
    let src = "fn main() -> i32 { let a = \"x\"; let b = a + a; print(b == \"xx\"); 0 }";
    let m = mir(src).unwrap();
    let f = &m.functions[0];
    let calls: Vec<String> = f
        .blocks
        .iter()
        .flat_map(|b| b.stmts.iter())
        .filter_map(|s| match s {
            MirStmt::Assign { value: MirRvalue::Call { func, .. }, .. } => Some(func.clone()),
            MirStmt::Call { func, .. } => Some(func.clone()),
            _ => None,
        })
        .collect();
    assert!(calls.contains(&"konlina_rt_str_concat".to_string()), "{:?}", calls);
    assert!(calls.contains(&"konlina_rt_str_eq".to_string()), "{:?}", calls);
}

#[test]
fn lowers_struct_literal_field_access_and_cow_write() {
    let src = "struct P { x: i32, y: i32 }\nfn main() -> i32 { let p = P { y: 2, x: 1 }; let v = p.y; p.x = 5; v }";
    let m = mir(src).unwrap();
    let f = &m.functions[0];
    let stmts: Vec<&MirStmt> = f.blocks.iter().flat_map(|b| b.stmts.iter()).collect();
    assert!(
        stmts.iter().any(|s| matches!(
            s,
            MirStmt::Assign { value: MirRvalue::Alloc { kind: 2, fields, .. }, .. } if fields.len() == 2
        )),
        "结构体字面量应降级为 Alloc(kind=2, 2 字段)"
    );
    assert!(
        stmts.iter().any(|s| matches!(
            s,
            MirStmt::Assign { value: MirRvalue::FieldGet { offset: 24, ty: MirTy::I32, .. }, .. }
        )),
        "p.y 应读取字段偏移 24"
    );
    assert!(
        stmts.iter().any(|s| matches!(
            s,
            MirStmt::CowFieldSet { offset: 16, ty: MirTy::I32, .. }
        )),
        "值语义字段赋值应走 CoW 克隆"
    );
}

#[test]
fn lowers_enum_variants_list_tuple_and_patterns() {
    let src = r#"
enum Shape { Circle(f64), Rect { w: f64, h: f64 }, Empty }
fn main() -> i32 {
    let c = Shape::Circle(2.0);
    let r = Shape::Rect { w: 3.0, h: 4.0 };
    let e = Shape::Empty;
    let l = [1, 2, 3];
    let first = l[0];
    l[1] = 9;
    let t = (1, true);
    match c { Shape::Circle(rad) => print(rad), Shape::Rect { w, h } => print(w + h), Shape::Empty => print(0.0) }
    match r { Shape::Circle(rad) => print(rad), Shape::Rect { w, h } => print(w + h), Shape::Empty => print(0.0) }
    match e { Shape::Circle(rad) => print(rad), Shape::Rect { w, h } => print(w + h), Shape::Empty => print(0.0) }
    match t { (a, b) => print(a) }
    match l { _ => print(l.len()) }
    first
}
"#;
    let m = mir(src).unwrap();
    let f = &m.functions[0];
    let stmts: Vec<&MirStmt> = f.blocks.iter().flat_map(|b| b.stmts.iter()).collect();
    let alloc_kinds: Vec<i64> = stmts
        .iter()
        .filter_map(|s| match s {
            MirStmt::Assign { value: MirRvalue::Alloc { kind, .. }, .. } => Some(*kind),
            _ => None,
        })
        .collect();
    assert!(alloc_kinds.contains(&3), "{:?}", alloc_kinds);
    assert!(alloc_kinds.contains(&4), "{:?}", alloc_kinds);
    assert!(alloc_kinds.contains(&5), "{:?}", alloc_kinds);
    assert!(stmts.iter().any(|s| matches!(
        s,
        MirStmt::Assign { value: MirRvalue::ListGet { elem_ty: MirTy::I32, .. }, .. }
    )));
    assert!(stmts.iter().any(|s| matches!(
        s,
        MirStmt::ListSet { cow: true, elem_ty: MirTy::I32, .. }
    )));
    assert!(stmts.iter().any(|s| matches!(
        s,
        MirStmt::Assign { value: MirRvalue::EnumTag { .. }, .. }
    )));
}

#[test]
fn reference_param_writes_through_without_cow() {
    let src = r#"
struct P { x: i32 }
fn bump(p: &P) { p.x = p.x + 1; }
fn main() -> i32 { let p = P { x: 1 }; bump(&p); p.x }
"#;
    let m = mir(src).unwrap();
    let bump = m.functions.iter().find(|f| f.name == "bump").unwrap();
    let stmts: Vec<&MirStmt> = bump.blocks.iter().flat_map(|b| b.stmts.iter()).collect();
    assert!(
        stmts.iter().any(|s| matches!(s, MirStmt::FieldSet { offset: 16, ty: MirTy::I32, .. })),
        "通过 &T 的字段写入应直接 FieldSet"
    );
    assert!(
        !stmts.iter().any(|s| matches!(s, MirStmt::CowFieldSet { .. })),
        "引用参数不应触发 CoW 克隆"
    );
}

#[test]
fn rejects_closure() {
    let err = mir("fn main() -> i32 { let f = |x: i32| x + 1; 0 }").unwrap_err();
    assert!(err.message.contains("代码生成尚不支持"), "{}", err.message);
}

#[test]
fn monomorphizes_generic_functions_by_call_types() {
    let src = r#"
fn id<T>(x: T) -> T { x }
fn max<T: Ord>(a: T, b: T) -> T { if a > b { a } else { b } }
fn twice<T>(x: T) -> T { id(id(x)) }
struct Wrap<T> { value: T }
fn unwrap_id<T>(w: Wrap<T>) -> T { w.value }
fn main() -> i32 {
    let a = id(1);
    let s = id("x");
    let m = max(1.5, 2.5);
    let t = twice(a);
    let w = Wrap { value: "inner" };
    print(unwrap_id(w));
    0
}
"#;
    let m = mir(src).unwrap();
    let names: Vec<&str> = m.functions.iter().map(|f| f.name.as_str()).collect();
    assert!(names.contains(&"id__mono__i32"), "{:?}", names);
    assert!(names.contains(&"id__mono__String"), "{:?}", names);
    assert!(names.contains(&"max__mono__f64"), "{:?}", names);
    assert!(names.contains(&"twice__mono__i32"), "{:?}", names);
    assert!(names.contains(&"unwrap_id__mono__String"), "{:?}", names);
    assert!(!names.contains(&"id"), "泛型模板不应直接生成代码: {:?}", names);

    let id_i32 = m.functions.iter().find(|f| f.name == "id__mono__i32").unwrap();
    assert_eq!(id_i32.ret, MirTy::I32);
    assert_eq!(id_i32.locals[id_i32.params[0] as usize].ty, MirTy::I32);

    let twice = m.functions.iter().find(|f| f.name == "twice__mono__i32").unwrap();
    let calls: Vec<String> = twice
        .blocks
        .iter()
        .flat_map(|b| b.stmts.iter())
        .filter_map(|s| match s {
            MirStmt::Assign { value: MirRvalue::Call { func, .. }, .. } => Some(func.clone()),
            _ => None,
        })
        .collect();
    assert!(calls.contains(&"id__mono__i32".to_string()), "{:?}", calls);
}

#[test]
fn short_circuit_lowers_rhs_only_on_demand() {
    let m = mir("fn f(a: bool, b: bool) -> bool { a && b }").unwrap();
    let f = &m.functions[0];
    // 短路分支里直接给结果塞常量 true / false
    let const_bool_assigns = f
        .blocks
        .iter()
        .flat_map(|b| b.stmts.iter())
        .filter(|s| {
            matches!(
                s,
                MirStmt::Assign { value: MirRvalue::Use(MirOperand::Const(konlina_mir::MirConst::Bool(_))), .. }
            )
        })
        .count();
    assert_eq!(const_bool_assigns, 1, "短路路径应有一个常量结果赋值");
}


#[test]
fn lowers_extern_c_declarations_and_calls() {
    let src = r#"
extern "C" {
    fn konlina_rt_abs_i32(x: i32) -> i32;
    fn konlina_rt_gc_collect();
    fn never_called(x: i32) -> i32;
}
fn main() -> i32 {
    konlina_rt_gc_collect();
    konlina_rt_abs_i32(-3)
}
"#;
    let m = mir(src).unwrap();
    let syms: Vec<&str> = m.externs.iter().map(|e| e.symbol.as_str()).collect();
    assert!(syms.contains(&"konlina_rt_abs_i32"), "{:?}", syms);
    assert!(syms.contains(&"konlina_rt_gc_collect"), "{:?}", syms);
    assert!(!syms.contains(&"never_called"), "未调用的 extern 不应导入: {:?}", syms);

    let abs = m
        .externs
        .iter()
        .find(|e| e.symbol == "konlina_rt_abs_i32")
        .unwrap();
    assert_eq!(abs.params, vec![MirTy::I32]);
    assert_eq!(abs.ret, MirTy::I32);
    let gc = m
        .externs
        .iter()
        .find(|e| e.symbol == "konlina_rt_gc_collect")
        .unwrap();
    assert!(gc.params.is_empty());
    assert_eq!(gc.ret, MirTy::Unit);

    let f = &m.functions[0];
    let mut called: Vec<String> = Vec::new();
    for b in &f.blocks {
        for s in &b.stmts {
            match s {
                MirStmt::Call { func, .. } => called.push(func.clone()),
                MirStmt::Assign { value: MirRvalue::Call { func, .. }, .. } => {
                    called.push(func.clone())
                }
                _ => {}
            }
        }
    }
    assert!(called.contains(&"konlina_rt_gc_collect".to_string()), "{:?}", called);
    assert!(called.contains(&"konlina_rt_abs_i32".to_string()), "{:?}", called);
}

#[test]
fn lowers_bytes_constructors_methods_and_cow_writes() {
    let src = r#"
fn bump(x: &Bytes) { x.push(1); }
fn main() -> i32 {
    let b = Bytes::new();
    b.push(65);
    let c = Bytes::with_capacity(4);
    c.memcpy(0, b, 0, 1);
    let s = b.slice(0, 1).to_string();
    let f = Bytes::from_string(s);
    bump(&b);
    f.len()
}
"#;
    let m = mir(src).unwrap();
    let calls_of = |fname: &str| -> Vec<String> {
        let f = m.functions.iter().find(|f| f.name == fname).unwrap();
        f.blocks
            .iter()
            .flat_map(|b| b.stmts.iter())
            .filter_map(|s| match s {
                MirStmt::Assign { value: MirRvalue::Call { func, .. }, .. } => Some(func.clone()),
                MirStmt::Call { func, .. } => Some(func.clone()),
                _ => None,
            })
            .collect()
    };

    let main_calls = calls_of("main");
    for expected in [
        "konlina_rt_bytes_new",
        "konlina_rt_bytes_with_capacity",
        "konlina_rt_bytes_memcpy",
        "konlina_rt_bytes_slice",
        "konlina_rt_bytes_to_string",
        "konlina_rt_bytes_from_string",
        "konlina_rt_bytes_push",
        "konlina_rt_bytes_len",
        "konlina_rt_cow_clone",
    ] {
        assert!(
            main_calls.contains(&expected.to_string()),
            "main 缺少调用 {}: {:?}",
            expected,
            main_calls
        );
    }

    // &Bytes 参数本身是别名局部：原地 push，不应先 cow_clone
    let bump_calls = calls_of("bump");
    assert!(bump_calls.contains(&"konlina_rt_bytes_push".to_string()), "{:?}", bump_calls);
    assert!(
        !bump_calls.contains(&"konlina_rt_cow_clone".to_string()),
        "&Bytes 参数上的 push 应原地修改: {:?}",
        bump_calls
    );
}
