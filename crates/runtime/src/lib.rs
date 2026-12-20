//! Konlina 运行时：由 `konlinac` 在链接阶段静态并入最终可执行文件。
//!
//! - 标量打印与数学函数；
//! - 堆对象（String / struct / enum / List）与分代理念兼容的非移动标记-清除 GC（见 [`gc`]）；
//! - 写时复制克隆入口、字符串拼接/比较等对象操作。
//! 所有导出符号以 `konlina_rt_` 为前缀，ABI 为 `extern "C"`。

pub mod gc;

use std::io::{Read, Write};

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

#[no_mangle]
pub extern "C" fn konlina_rt_sqrt(v: f64) -> f64 {
    v.sqrt()
}

/// FFI 示例：整数绝对值（`extern "C"` 可声明调用）。
#[no_mangle]
pub extern "C" fn konlina_rt_abs_i32(v: i32) -> i32 {
    v.saturating_abs()
}

/// FFI 示例：浮点线性插值 `a + (b - a) * t`。
#[no_mangle]
pub extern "C" fn konlina_rt_lerp(a: f64, b: f64, t: f64) -> f64 {
    a + (b - a) * t
}

// ----------------------------------------------------------------------
// 堆对象分配与 GC
// ----------------------------------------------------------------------

/// 分配一个堆对象：`kind` 为对象种类，`aux` 为长度/标签，`words` 为载荷槽位数。
#[no_mangle]
pub extern "C" fn konlina_rt_alloc(kind: u64, aux: u64, words: u64) -> *mut u8 {
    gc::alloc_object(kind, aux, (words as usize).saturating_mul(8))
}

#[no_mangle]
pub extern "C" fn konlina_rt_cow_clone(ptr: *mut u8) -> *mut u8 {
    gc::clone_object(ptr)
}

#[no_mangle]
pub extern "C" fn konlina_rt_gc_collect() {
    gc::collect_now();
}

#[no_mangle]
pub extern "C" fn konlina_rt_gc_live() -> i32 {
    gc::live_count() as i32
}

// ----------------------------------------------------------------------
// 字符串/字节字面量原语（String 本身由 std::string 在 Konlina 中实现）
// ----------------------------------------------------------------------

/// 从只读字面量数据分配一个 NUL 结尾的 GC 原始字节块，返回载荷起始地址。
/// `String` 值就是指向该字节块的指针；内容不可变，其余操作（长度/拼接/比较）
/// 由 `std::string` 中的 Konlina 代码实现。
#[no_mangle]
pub extern "C" fn konlina_rt_lit_bytes(ptr: *const u8, len: usize) -> *mut u8 {
    let obj = gc::alloc_object(gc::KIND_RAW, len as u64, len + 1);
    if len > 0 && !ptr.is_null() {
        unsafe {
            std::ptr::copy_nonoverlapping(ptr, obj.add(gc::HEADER_SIZE), len);
        }
    }
    unsafe {
        *obj.add(gc::HEADER_SIZE + len) = 0;
        obj.add(gc::HEADER_SIZE)
    }
}

/// 打印 NUL 结尾的字节缓冲区（`print(String)` 的最小运行时分派）。
#[no_mangle]
pub extern "C" fn konlina_rt_print_cstr(ptr: *const u8) {
    if ptr.is_null() {
        write_out("null");
        return;
    }
    let mut len = 0usize;
    unsafe {
        while *ptr.add(len) != 0 {
            len += 1;
        }
        let bytes = std::slice::from_raw_parts(ptr, len);
        write_out(&String::from_utf8_lossy(bytes));
    }
}

/// 控制台输入：读取一行（去掉行尾 `\n` / `\r\n`），EOF 或读取失败返回空字节块。
#[no_mangle]
pub extern "C" fn konlina_rt_input_line() -> *mut u8 {
    let mut line = String::new();
    let _ = std::io::stdin().read_line(&mut line);
    let bytes = line.trim_end_matches(['\r', '\n']).as_bytes();
    konlina_rt_lit_bytes(bytes.as_ptr(), bytes.len())
}

/// 控制台输入：读取 stdin 剩余的全部内容到 EOF。
#[no_mangle]
pub extern "C" fn konlina_rt_read_all() -> *mut u8 {
    let mut buf = String::new();
    let _ = std::io::stdin().read_to_string(&mut buf);
    let bytes = buf.as_bytes();
    konlina_rt_lit_bytes(bytes.as_ptr(), bytes.len())
}

// ----------------------------------------------------------------------
// 原始字节分配原语（std 的 Bytes / RawBuf 在 Konlina 里基于它实现）
// ----------------------------------------------------------------------

/// 分配一块由 GC 管理的原始字节块，返回载荷起始地址（`*mut u8` 可直接解引用/偏移）。
/// 载荷不扫描指针；只要有任何根（栈/寄存器/堆字段）指向该载荷内部或对象头，整块保活。
#[no_mangle]
pub extern "C" fn konlina_rt_raw_alloc(size: i64) -> *mut u8 {
    let n = if size <= 0 { 1 } else { size as usize };
    let obj = gc::alloc_object(gc::KIND_RAW, n as u64, n);
    unsafe { obj.add(gc::HEADER_SIZE) }
}

/// 分配一块已追踪的原始槽位块（如 `Vec<T>` 的元素缓冲区）：载荷按 8 字节槽扫描，
/// 槽位里存的堆对象指针会保持其存活；其余与 `konlina_rt_raw_alloc` 相同。
#[no_mangle]
pub extern "C" fn konlina_rt_raw_alloc_traced(size: i64) -> *mut u8 {
    let n = if size <= 0 { 1 } else { size as usize };
    let obj = gc::alloc_object(gc::KIND_RAW_TRACED, n as u64, n);
    unsafe { obj.add(gc::HEADER_SIZE) }
}

/// 强制链接器把全部运行时导出符号拉入最终可执行文件（供入口 shim 调用）。
#[allow(function_casts_as_integer)]
pub fn force_link() {
    let refs: [usize; 19] = [
        konlina_rt_print_i32 as usize,
        konlina_rt_print_i64 as usize,
        konlina_rt_print_f64 as usize,
        konlina_rt_print_bool as usize,
        konlina_rt_print_char as usize,
        konlina_rt_print_unit as usize,
        konlina_rt_sqrt as usize,
        konlina_rt_alloc as usize,
        konlina_rt_cow_clone as usize,
        konlina_rt_gc_collect as usize,
        konlina_rt_gc_live as usize,
        konlina_rt_lit_bytes as usize,
        konlina_rt_print_cstr as usize,
        konlina_rt_abs_i32 as usize,
        konlina_rt_lerp as usize,
        konlina_rt_input_line as usize,
        konlina_rt_read_all as usize,
        konlina_rt_raw_alloc as usize,
        konlina_rt_raw_alloc_traced as usize,
    ];
    std::hint::black_box(refs);
}
