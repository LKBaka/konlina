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
fn rejects_unsupported_types_with_span() {
    let err = mir("fn main() -> i32 { let t = (1, 2); 0 }").unwrap_err();
    assert!(err.message.contains("不支持类型"), "{}", err.message);
    assert!(err.span.line >= 1);
}

#[test]
fn string_ops_and_gc_builtins_lower_to_runtime_calls() {
    let src = "fn main() -> i32 { let a = \"x\"; let b = a + a; print(b == \"xx\"); gc_collect(); gc_live() }";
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
    assert!(calls.contains(&"konlina_rt_gc_collect".to_string()), "{:?}", calls);
    assert!(calls.contains(&"konlina_rt_gc_live".to_string()), "{:?}", calls);
}

#[test]
fn rejects_struct_literal() {
    let err = mir("struct P { x: i32 }\nfn main() -> i32 { let p = P { x: 1 }; 0 }").unwrap_err();
    assert!(err.message.contains("代码生成尚不支持"), "{}", err.message);
}

#[test]
fn rejects_closure() {
    let err = mir("fn main() -> i32 { let f = |x: i32| x + 1; 0 }").unwrap_err();
    assert!(err.message.contains("代码生成尚不支持"), "{}", err.message);
}

#[test]
fn rejects_generic_function_call() {
    let err = mir("fn id<T>(x: T) -> T { x }\nfn main() -> i32 { id(1) }").unwrap_err();
    assert!(err.message.contains("泛型函数"), "{}", err.message);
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
