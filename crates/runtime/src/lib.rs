//! Konlina 运行时：由 `konlinac` 在链接阶段静态并入最终可执行文件。
//!
//! 首版只提供标量打印与数学函数；GC、字符串/集合对象与 CoW 在后续迭代加入。
//! 所有导出符号以 `konlina_rt_` 为前缀，ABI 为 `extern "C"`。

use std::io::Write;

fn write_out(s: &str) {
    let mut out = std::io::stdout().lock();
    let _ = out.write_all(s.as_bytes());
    let _ = out.flush();
}

#[no_mangle]
pub extern "C" fn konlina_rt_print_i32(v: i32) {
    write_out(&v.to_string());
}

#[no_mangle]
pub extern "C" fn konlina_rt_print_i64(v: i64) {
    write_out(&v.to_string());
}

#[no_mangle]
pub extern "C" fn konlina_rt_print_f64(v: f64) {
    write_out(&v.to_string());
}

#[no_mangle]
pub extern "C" fn konlina_rt_print_bool(v: u8) {
    write_out(if v != 0 { "true" } else { "false" });
}

#[no_mangle]
pub extern "C" fn konlina_rt_print_char(v: u32) {
    match char::from_u32(v) {
        Some(c) => write_out(&c.to_string()),
        None => write_out("\u{fffd}"),
    }
}

#[no_mangle]
pub extern "C" fn konlina_rt_print_unit() {
    write_out("()");
}

/// 打印只读字符串数据（由代码生成放在目标文件的只读数据段）。
#[no_mangle]
pub extern "C" fn konlina_rt_print_str(ptr: *const u8, len: usize) {
    if ptr.is_null() {
        return;
    }
    // SAFETY: 指针与长度由编译器生成的只读数据提供，生命周期覆盖整个进程。
    let bytes = unsafe { std::slice::from_raw_parts(ptr, len) };
    write_out(&String::from_utf8_lossy(bytes));
}

#[no_mangle]
pub extern "C" fn konlina_rt_sqrt(v: f64) -> f64 {
    v.sqrt()
}

/// 强制链接器把全部运行时导出符号拉入最终可执行文件（供入口 shim 调用）。
#[allow(function_casts_as_integer)]
pub fn force_link() {
    let refs: [usize; 9] = [
        konlina_rt_print_i32 as usize,
        konlina_rt_print_i64 as usize,
        konlina_rt_print_f64 as usize,
        konlina_rt_print_bool as usize,
        konlina_rt_print_char as usize,
        konlina_rt_print_unit as usize,
        konlina_rt_print_str as usize,
        konlina_rt_sqrt as usize,
        0,
    ];
    std::hint::black_box(refs);
}
