use konlina_mir::{
    lower_module, MirBinOp, MirConst, MirModule, MirOperand, MirRvalue, MirStmt, MirTerminator,
    MirTy,
};
use konlina_syntax::parse;
use konlina_typeck::{check_annotated, lower_program};

fn mir(src: &str) -> Result<MirModule, konlina_mir::MirError> {
    let program = with_std(parse(src).unwrap_or_else(|e| panic!("parse failed: {}", e)));
    let mut hir = lower_program(&program).unwrap_or_else(|e| panic!("lower failed: {}", e.message));
    // 与正式管线一致：用 check_annotated（会做 `?`/`??`/`?.` 脱糖），
    // 否则 std 里用了 `?` 的函数会在 MIR 降级时报“不支持 ?”。
    let checked = check_annotated(&mut hir).unwrap_or_else(|e| panic!("typeck failed: {}", e));
    lower_module(&hir, &checked)
}

#[test]
fn lowers_function_signature_and_arithmetic() {
    let m = mir("fn add(a: i32, b: i32) -> i32 { a + b }").unwrap();
    // 标准库模块已注入，函数按名定位
    let f = m.functions.iter().find(|f| f.name == "add").unwrap();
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
        vec!["konlina_rt_print_cstr", "konlina_rt_print_i32", "konlina_rt_print_bool"]
    );
}

#[test]
fn scalar_references_lower_to_boxed_cells() {
    let m = mir("fn main() -> i32 { let x = 1; let r = &x; *r }").unwrap();
    let f = &m.functions[0];
    let has_box = f
        .blocks
        .iter()
        .flat_map(|b| b.stmts.iter())
        .any(|s| matches!(s, MirStmt::PtrSet { .. }));
    assert!(has_box, "标量引用应降级为 cell 装箱 + 指针读写");
}

#[test]
fn string_ops_lower_to_std_string_methods() {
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
    assert!(calls.contains(&"String::concat".to_string()), "{:?}", calls);
    assert!(calls.contains(&"String::equals".to_string()), "{:?}", calls);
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
    // 元组用 kind=7（运行时 KIND_TUPLE，可扫描；kind=5 是 KIND_RAW 不扫描）
    assert!(alloc_kinds.contains(&7), "{:?}", alloc_kinds);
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
fn lowered_mutable_capture_uses_heap_cell() {
    let m = mir("fn main() -> i32 { let n = 0; let f = |x: i32| { n = n + x; n }; f(2) }")
        .unwrap();
    let main = m.functions.iter().find(|f| f.name == "main").unwrap();
    let stmts: Vec<&MirStmt> = main.blocks[main.entry as usize].stmts.iter().collect();
    assert!(
        stmts.iter().any(|s| matches!(
            s,
            MirStmt::Assign { value: MirRvalue::Call { func, args }, .. }
                if func == "konlina_rt_raw_alloc_traced"
                    && matches!(args.first(), Some(MirOperand::Const(MirConst::Int(8))))
        )),
        "可变捕获应分配单槽 cell"
    );
    let cl = m
        .functions
        .iter()
        .find(|f| f.name.starts_with("main__closure__"))
        .expect("应生成闭包函数");
    let cl_stmts: Vec<&MirStmt> = cl.blocks.iter().flat_map(|b| b.stmts.iter()).collect();
    assert!(
        cl_stmts.iter().any(|s| matches!(
            s,
            MirStmt::Assign { value: MirRvalue::Load { size: 4, .. }, .. }
        )),
        "闭包内 boxed 标量读取应经 cell 加载"
    );
    assert!(
        cl_stmts.iter().any(|s| matches!(s, MirStmt::PtrSet { .. })),
        "闭包内对被捕获变量的写入应 PtrSet 到 cell"
    );
}

#[test]
fn lowers_closure_to_env_object_and_indirect_call() {
    let m = mir("fn main() -> i32 { let f = |x: i32| x + 1; f(2) }").unwrap();
    // 闭包函数作为独立函数生成：名为 main__closure__<exprId>
    let cl = m
        .functions
        .iter()
        .find(|f| f.name.starts_with("main__closure__"))
        .expect("应生成闭包函数");
    assert_eq!(cl.params.len(), 2, "闭包函数参数 = env 指针 + 用户参数");
    assert_eq!(cl.locals[0].ty, MirTy::I64, "env 参数为指针");
    // 闭包创建：FuncAddr + raw_alloc_traced
    let main = m.functions.iter().find(|f| f.name == "main").unwrap();
    let stmts: Vec<&MirStmt> = main.blocks[main.entry as usize].stmts.iter().collect();
    assert!(
        stmts.iter().any(|s| matches!(
            s,
            MirStmt::Assign { value: MirRvalue::FuncAddr { func }, .. } if func.starts_with("main__closure__")
        )),
        "应生成 FuncAddr"
    );
    assert!(
        stmts.iter().any(|s| matches!(
            s,
            MirStmt::Assign { value: MirRvalue::Call { func, .. }, .. }
                if func == "konlina_rt_raw_alloc_traced"
        )),
        "应通过 traced raw alloc 分配闭包 env"
    );
    assert!(
        stmts.iter().any(|s| matches!(
            s,
            MirStmt::Assign { value: MirRvalue::CallIndirect { .. }, .. }
        )),
        "函数值调用应降级为 CallIndirect"
    );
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
fn lowers_raw_pointer_alloc_deref_store_and_offset() {
    let src = r#"
extern "C" {
    fn konlina_rt_raw_alloc(size: i64) -> *mut u8;
}
fn main() -> i32 {
    let p: *mut u8 = konlina_rt_raw_alloc(8 as i64);
    *p = 65 as u8;
    let q = p.offset(1);
    *(q) = 66 as u8;
    let v = *q;
    let is_null = p.is_null();
    if is_null { 0 } else { v as i32 }
}
"#;
    let m = mir(src).unwrap();
    let f = m.functions.iter().find(|f| f.name == "main").unwrap();
    let stmts: Vec<&MirStmt> = f.blocks.iter().flat_map(|b| b.stmts.iter()).collect();
    assert!(
        stmts.iter().any(|s| matches!(
            s,
            MirStmt::Assign { value: MirRvalue::Call { func, .. }, .. } if func == "konlina_rt_raw_alloc"
        )),
        "应调用外部原始分配函数"
    );
    assert!(
        stmts.iter().any(|s| matches!(
            s,
            MirStmt::Assign { value: MirRvalue::Load { size: 1, signed: false, .. }, .. }
        )),
        "*u8 应按 1 字节无符号读取"
    );
    assert!(
        stmts.iter().any(|s| matches!(
            s,
            MirStmt::PtrSet { size: 1, ty: MirTy::U8, .. }
        )),
        "*p = ... as u8 应按 1 字节写入"
    );
    assert!(
        stmts.iter().any(|s| matches!(
            s,
            MirStmt::Assign { value: MirRvalue::PtrOffset { scale: 1, .. }, .. }
        )),
        "u8 指针 offset 步长应为 1"
    );
    assert!(
        stmts.iter().any(|s| matches!(
            s,
            MirStmt::Assign { value: MirRvalue::PtrIsNull { .. }, .. }
        )),
        "is_null 应降级为 PtrIsNull"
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

#[test]
fn unsigned_types_are_tracked_in_mir() {
    let src = r#"
fn widen(x: u32) -> i64 { x as i64 }
fn narrow(x: i32) -> u8 { x as u8 }
fn cmp(a: u32, b: u32) -> bool { a < b }
fn div(a: u32, b: u32) -> u32 { a / b }
fn small(a: u8, b: u8) -> u8 { a + b }
"#;
    let m = mir(src).unwrap();
    let find = |name: &str| m.functions.iter().find(|f| f.name == name).unwrap();

    let widen = find("widen");
    assert_eq!(widen.locals[widen.params[0] as usize].ty, MirTy::U32);
    assert!(
        widen.blocks.iter().flat_map(|b| b.stmts.iter()).any(|s| matches!(
            s,
            MirStmt::Assign {
                value: MirRvalue::Cast { from: MirTy::U32, to: MirTy::I64, .. },
                ..
            }
        )),
        "u32 -> i64 应生成 Cast(U32, I64)"
    );

    let narrow = find("narrow");
    assert!(
        narrow.blocks.iter().flat_map(|b| b.stmts.iter()).any(|s| matches!(
            s,
            MirStmt::Assign {
                value: MirRvalue::Cast { from: MirTy::I32, to: MirTy::U8, .. },
                ..
            }
        )),
        "i32 -> u8 应生成 Cast(I32, U8)"
    );

    let cmp = find("cmp");
    assert!(cmp.blocks.iter().flat_map(|b| b.stmts.iter()).any(|s| matches!(
        s,
        MirStmt::Assign {
            value: MirRvalue::Binary { op: MirBinOp::Lt, ty: MirTy::U32, .. },
            ..
        }
    )));
    assert_eq!(cmp.ret, MirTy::Bool);

    let div = find("div");
    assert!(div.blocks.iter().flat_map(|b| b.stmts.iter()).any(|s| matches!(
        s,
        MirStmt::Assign {
            value: MirRvalue::Binary { op: MirBinOp::Div, ty: MirTy::U32, .. },
            ..
        }
    )));
    assert_eq!(div.ret, MirTy::U32);

    let small = find("small");
    assert_eq!(small.locals[small.params[0] as usize].ty, MirTy::U8);
    assert!(small.blocks.iter().flat_map(|b| b.stmts.iter()).any(|s| matches!(
        s,
        MirStmt::Assign {
            value: MirRvalue::Binary { op: MirBinOp::Add, ty: MirTy::U8, .. },
            ..
        }
    )));
}

/// 回归：HIR 把块展开成随语句数变深的右嵌套 `Let` 链，typeck / desugar / MIR
/// 各阶段都必须沿链迭代而不能递归，否则几百条语句（如 `String::replace` 内联的
/// 两层 `while`）在 debug 构建的 2MB 线程栈上就会栈溢出。
#[test]
fn long_function_with_nested_while_compiles_on_small_stack() {
    let mut src = String::from("fn nested(n: i32) -> i32 {\n    let mut x = 0;\n");
    for i in 0..200 {
        src.push_str(&format!("    x = x + {};\n", i));
    }
    src.push_str(
        "    let mut i = 0;\n    while i < n {\n        if i >= 0 {\n            let mut j = 0;\n            while j < 3 {\n                x = x + j;\n                j = j + 1;\n            };\n        };\n        i = i + 1;\n    };\n    x\n}\n",
    );
    let handle = std::thread::Builder::new()
        .stack_size(2 * 1024 * 1024)
        .spawn(move || {
            let m = mir(&src).unwrap();
            assert!(m.functions.iter().any(|f| f.name == "nested"));
        })
        .unwrap();
    handle.join().unwrap();
}
