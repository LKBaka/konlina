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
// String 对象
// ----------------------------------------------------------------------

/// 从只读字面量数据创建 String 堆对象（载荷多留 1 字节并写入 `\0`，方便 `as_str_ptr`）。
#[no_mangle]
pub extern "C" fn konlina_rt_str_from_lit(ptr: *const u8, len: usize) -> *mut u8 {
    let obj = gc::alloc_object(gc::KIND_STRING, len as u64, len + 1);
    if len > 0 && !ptr.is_null() {
        unsafe {
            std::ptr::copy_nonoverlapping(ptr, obj.add(gc::HEADER_SIZE), len);
        }
    }
    unsafe {
        *obj.add(gc::HEADER_SIZE + len) = 0;
    }
    obj
}

/// 返回 String 的 NUL 结尾字节指针（指向对象头之后的载荷起始地址）。
#[no_mangle]
pub extern "C" fn konlina_rt_str_cstr(ptr: *const u8) -> *const u8 {
    if ptr.is_null() {
        return std::ptr::null();
    }
    unsafe { ptr.add(gc::HEADER_SIZE) }
}

/// 打印 String 对象。
#[no_mangle]
pub extern "C" fn konlina_rt_str_print(ptr: *const u8) {
    if ptr.is_null() {
        write_out("null");
        return;
    }
    let len = gc::object_len(ptr);
    let bytes = unsafe { std::slice::from_raw_parts(ptr.add(gc::HEADER_SIZE), len) };
    write_out(&String::from_utf8_lossy(bytes));
}

/// 从任意字节缓冲区创建 String 对象（复制 `len` 字节，尾部补 NUL；供 std::fs 等 FFI 读取使用）。
#[no_mangle]
pub extern "C" fn konlina_rt_str_from_buf(ptr: *const u8, len: i64) -> *mut u8 {
    let len = if len < 0 { 0 } else { len as usize };
    let obj = gc::alloc_object(gc::KIND_STRING, len as u64, len + 1);
    if len > 0 && !ptr.is_null() {
        unsafe {
            std::ptr::copy_nonoverlapping(ptr, obj.add(gc::HEADER_SIZE), len);
        }
    }
    unsafe {
        *obj.add(gc::HEADER_SIZE + len) = 0;
    }
    obj
}

/// 字符串拼接（返回新的 String 对象）。
#[no_mangle]
pub extern "C" fn konlina_rt_str_concat(a: *const u8, b: *const u8) -> *mut u8 {
    gc::push_root(a);
    gc::push_root(b);
    let la = gc::object_len(a);
    let lb = gc::object_len(b);
    let out = gc::alloc_object(gc::KIND_STRING, (la + lb) as u64, la + lb + 1);
    unsafe {
        if la > 0 && !a.is_null() {
            std::ptr::copy_nonoverlapping(a.add(gc::HEADER_SIZE), out.add(gc::HEADER_SIZE), la);
        }
        if lb > 0 && !b.is_null() {
            std::ptr::copy_nonoverlapping(
                b.add(gc::HEADER_SIZE),
                out.add(gc::HEADER_SIZE + la),
                lb,
            );
        }
        *out.add(gc::HEADER_SIZE + la + lb) = 0;
    }
    gc::pop_roots(2);
    out
}

/// 字符串内容相等比较。
#[no_mangle]
pub extern "C" fn konlina_rt_str_eq(a: *const u8, b: *const u8) -> u8 {
    let la = gc::object_len(a);
    let lb = gc::object_len(b);
    if la != lb {
        return 0;
    }
    if la == 0 {
        return 1;
    }
    if a.is_null() || b.is_null() {
        return 0;
    }
    let sa = unsafe { std::slice::from_raw_parts(a.add(gc::HEADER_SIZE), la) };
    let sb = unsafe { std::slice::from_raw_parts(b.add(gc::HEADER_SIZE), lb) };
    if sa == sb { 1 } else { 0 }
}

#[no_mangle]
pub extern "C" fn konlina_rt_str_len(ptr: *const u8) -> i32 {
    gc::object_len(ptr) as i32
}

/// 控制台输入：读取一行（不含行尾 `\n` / `\r\n`），EOF 或读取失败时返回空 String。
#[no_mangle]
pub extern "C" fn konlina_rt_input_line() -> *mut u8 {
    let mut line = String::new();
    let _ = std::io::stdin().read_line(&mut line);
    let bytes = line.trim_end_matches(['\r', '\n']).as_bytes();
    konlina_rt_str_from_buf(bytes.as_ptr(), bytes.len() as i64)
}

/// 控制台输入：读取 stdin 剩余的全部内容到 EOF。
#[no_mangle]
pub extern "C" fn konlina_rt_read_all() -> *mut u8 {
    let mut buf = String::new();
    let _ = std::io::stdin().read_to_string(&mut buf);
    let bytes = buf.as_bytes();
    konlina_rt_str_from_buf(bytes.as_ptr(), bytes.len() as i64)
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
    let refs: [usize; 24] = [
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
        konlina_rt_str_from_lit as usize,
        konlina_rt_str_print as usize,
        konlina_rt_str_concat as usize,
        konlina_rt_str_eq as usize,
        konlina_rt_str_len as usize,
        konlina_rt_abs_i32 as usize,
        konlina_rt_lerp as usize,
        konlina_rt_str_cstr as usize,
        konlina_rt_str_from_buf as usize,
        konlina_rt_input_line as usize,
        konlina_rt_read_all as usize,
        konlina_rt_raw_alloc as usize,
        konlina_rt_raw_alloc_traced as usize,
    ];
    std::hint::black_box(refs);
}
