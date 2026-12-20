//! Konlina 编译器流水线（供 CLI 与测试复用）：
//! 源码 / 模块文件 → 词法（含错误恢复）→ 语法（收集多个错误）→ HIR（模块/名字解析）
//! → 类型检查（回填 HIR 类型标注）→ MIR → Cranelift 目标文件 → 链接可执行文件。

pub mod link;

use konlina_mir::lower_module;
use konlina_syntax::ast::{Item, Program};
use konlina_syntax::lexer::Lexer;
use konlina_syntax::parser::Parser;
use konlina_syntax::{load_program_with_config, load_std_module, tokens_need_std, LoaderConfig};
use konlina_typeck::{check_annotated, lower_program, CheckedProgram};
use std::path::{Path, PathBuf};

/// 编译线程栈大小：HIR 的嵌套 `let` 链与推导递归深度随语句数增长，
/// 调试构建下默认栈容易溢出（rustc 也采用大栈工作线程的做法）。
const COMPILE_STACK_SIZE: usize = 64 * 1024 * 1024;

fn run_on_big_stack<T: Send + 'static>(
    f: impl FnOnce() -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    std::thread::Builder::new()
        .stack_size(COMPILE_STACK_SIZE)
        .spawn(f)
        .map_err(|e| format!("无法创建编译线程：{}", e))?
        .join()
        .map_err(|_| "编译线程异常退出".to_string())?
}

/// 解析源码并收集所有语法错误（词法错误为致命错误）。
/// 若源码使用字符串字面量/`String`/`std::`，按标准库搜索路径自动注入 `std` 模块
/// （`String` 的方法与运算实现位于 `std::string`）。
fn parse_source(src: &str) -> Result<Program, String> {
    let tokens = Lexer::new(src)
        .tokenize()
        .map_err(|e| format!("词法错误 at {}: {}", e.span, e.message))?;
    let need_std = tokens_need_std(&tokens);
    let (mut program, errors) = Parser::new(tokens).parse_program_recovering();
    if !errors.is_empty() {
        return Err(errors
            .iter()
            .map(|e| format!("语法错误 at {}: {}", e.span, e.message))
            .collect::<Vec<_>>()
            .join("\n"));
    }
    if need_std && !program.items.iter().any(|i| matches!(i, Item::Mod(m) if m.name == "std")) {
        let Some(std_item) = load_std_module(&LoaderConfig::default())
            .map_err(|e| format!("加载标准库失败：{}", e))?
        else {
            return Err(
                "找不到标准库 `std`：请通过 --std <dir> 或环境变量 KONLINA_STD 指定含 mod.kon 的目录"
                    .into(),
            );
        };
        program.items.push(std_item);
    }
    Ok(program)
}

fn check_program(program: &Program) -> Result<CheckedProgram, String> {
    let mut hir = lower_program(program)
        .map_err(|e| format!("HIR 降级失败 at {}: {}", e.span, e.message))?;
    check_annotated(&mut hir).map_err(|e| format!("类型错误: {}", e))
}

fn compile_program_object(program: &Program) -> Result<Vec<u8>, String> {
    let mut hir = lower_program(program)
        .map_err(|e| format!("HIR 降级失败 at {}: {}", e.span, e.message))?;
    let checked = check_annotated(&mut hir).map_err(|e| format!("类型错误: {}", e))?;
    let mir = lower_module(&hir, &checked).map_err(|e| format!("MIR 降级失败: {}", e))?;
    konlina_codegen::emit_object(&mir).map_err(|e| format!("代码生成失败: {}", e))
}

/// 把源码编译成目标文件字节（不链接）。
pub fn compile_object(src: &str) -> Result<Vec<u8>, String> {
    let owned = src.to_string();
    run_on_big_stack(move || {
        let program = parse_source(&owned)?;
        compile_program_object(&program)
    })
}

/// 从入口文件编译成目标文件字节（支持 `mod foo;` 外部模块文件定位）。
pub fn compile_file_object(path: &Path) -> Result<Vec<u8>, String> {
    compile_file_object_with_config(path, &LoaderConfig::default())
}

/// 带显式标准库配置（`--std` / `LoaderConfig`）编译入口文件。
pub fn compile_file_object_with_config(
    path: &Path,
    config: &LoaderConfig,
) -> Result<Vec<u8>, String> {
    let p: PathBuf = path.to_path_buf();
    let cfg = config.clone();
    run_on_big_stack(move || {
        let program = load_program_with_config(&p, &cfg).map_err(|e| e.to_string())?;
        compile_program_object(&program)
    })
}

/// 对源码做完整类型检查并返回带类型标注的检查产物。
pub fn check_source(src: &str) -> Result<CheckedProgram, String> {
    let owned = src.to_string();
    run_on_big_stack(move || {
        let program = parse_source(&owned)?;
        check_program(&program)
    })
}

/// 对入口文件（含模块）做完整类型检查。
pub fn check_file(path: &Path) -> Result<CheckedProgram, String> {
    check_file_with_config(path, &LoaderConfig::default())
}

/// 带显式标准库配置的类型检查。
pub fn check_file_with_config(
    path: &Path,
    config: &LoaderConfig,
) -> Result<CheckedProgram, String> {
    let p: PathBuf = path.to_path_buf();
    let cfg = config.clone();
    run_on_big_stack(move || {
        let program = load_program_with_config(&p, &cfg).map_err(|e| e.to_string())?;
        check_program(&program)
    })
}

/// 编译并链接出可执行文件（单文件源码 / 内联模块）。
pub fn build_executable(src: &str, out: &Path) -> Result<(), String> {
    let obj = compile_object(src)?;
    link::link_executable(&obj, out)
}

/// 从入口文件编译并链接出可执行文件（支持外部模块文件）。
pub fn build_executable_file(path: &Path, out: &Path) -> Result<(), String> {
    build_executable_file_with_config(path, out, &LoaderConfig::default())
}

/// 带显式标准库配置编译并链接可执行文件。
pub fn build_executable_file_with_config(
    path: &Path,
    out: &Path,
    config: &LoaderConfig,
) -> Result<(), String> {
    let obj = compile_file_object_with_config(path, config)?;
    link::link_executable(&obj, out)
}
