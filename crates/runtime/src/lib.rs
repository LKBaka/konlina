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
// Bytes：GC 托管的可增长字节缓冲区（Vec/String 的底层存储原语）
// ----------------------------------------------------------------------
// 外层对象 KIND_BYTES 布局（载荷 24 字节）：偏移 16 = len，24 = capacity，32 = data 指针。
// 内层缓冲 KIND_BYTES_BUF 布局：偏移 16 起为 capacity 字节数据（GC 不扫描其载荷）。
// 外层对象地址稳定（push/memcpy 扩容时只替换内层缓冲），GC 通过外层槽位中的缓冲基址保活内层缓冲。

#[inline]
fn bytes_len_raw(b: *const u8) -> usize {
    if b.is_null() {
        return 0;
    }
    unsafe { (b.add(gc::HEADER_SIZE) as *const u64).read() as usize }
}

#[inline]
fn bytes_cap_raw(b: *const u8) -> usize {
    if b.is_null() {
        return 0;
    }
    unsafe { (b.add(gc::HEADER_SIZE + 8) as *const u64).read() as usize }
}

#[inline]
fn bytes_data_raw(b: *const u8) -> *mut u8 {
    if b.is_null() {
        return std::ptr::null_mut();
    }
    unsafe { (b.add(gc::HEADER_SIZE + 16) as *const u64).read() as *mut u8 }
}

fn bytes_alloc_with(cap: usize) -> *mut u8 {
    let buf = gc::alloc_object(gc::KIND_BYTES_BUF, cap as u64, cap);
    gc::push_root(buf);
    let outer = gc::alloc_object(gc::KIND_BYTES, 0, 24);
    unsafe {
        (outer.add(gc::HEADER_SIZE) as *mut u64).write(0);
        (outer.add(gc::HEADER_SIZE + 8) as *mut u64).write(cap as u64);
        (outer.add(gc::HEADER_SIZE + 16) as *mut u64).write(buf as u64);
    }
    gc::pop_roots(1);
    outer
}

/// 从字节指针复制出新的 Bytes（调用方需保证 `ptr` 指向的内存在分配期间可达，例如先 push_root 宿主对象）。
fn bytes_from_ptr(ptr: *const u8, len: usize) -> *mut u8 {
    let buf = gc::alloc_object(gc::KIND_BYTES_BUF, len as u64, len);
    if len > 0 && !ptr.is_null() {
        unsafe {
            std::ptr::copy_nonoverlapping(ptr, buf.add(gc::HEADER_SIZE), len);
        }
    }
    gc::push_root(buf);
    let outer = gc::alloc_object(gc::KIND_BYTES, 0, 24);
    unsafe {
        (outer.add(gc::HEADER_SIZE) as *mut u64).write(len as u64);
        (outer.add(gc::HEADER_SIZE + 8) as *mut u64).write(len as u64);
        (outer.add(gc::HEADER_SIZE + 16) as *mut u64).write(buf as u64);
    }
    gc::pop_roots(1);
    outer
}

fn bytes_ensure(b: *mut u8, need: usize) {
    if b.is_null() {
        return;
    }
    let cap = bytes_cap_raw(b);
    if need <= cap {
        return;
    }
    let len = bytes_len_raw(b);
    let newcap = need.max(cap.saturating_mul(2)).max(8);
    gc::push_root(b);
    let newbuf = gc::alloc_object(gc::KIND_BYTES_BUF, newcap as u64, newcap);
    unsafe {
        let old = bytes_data_raw(b);
        if len > 0 && !old.is_null() {
            std::ptr::copy_nonoverlapping(
                old.add(gc::HEADER_SIZE),
                newbuf.add(gc::HEADER_SIZE),
                len,
            );
        }
        (b.add(gc::HEADER_SIZE + 8) as *mut u64).write(newcap as u64);
        (b.add(gc::HEADER_SIZE + 16) as *mut u64).write(newbuf as u64);
    }
    gc::pop_roots(1);
}

/// 空 Bytes。
#[no_mangle]
pub extern "C" fn konlina_rt_bytes_new() -> *mut u8 {
    bytes_alloc_with(0)
}

/// 预分配 `capacity` 字节容量的空 Bytes。
#[no_mangle]
pub extern "C" fn konlina_rt_bytes_with_capacity(capacity: i32) -> *mut u8 {
    let cap = if capacity < 0 { 0 } else { capacity as usize };
    bytes_alloc_with(cap)
}

/// 从 C 缓冲区创建 Bytes（复制 `len` 字节，负长度按 0）。
#[no_mangle]
pub extern "C" fn konlina_rt_bytes_from_buf(ptr: *const u8, len: i64) -> *mut u8 {
    let len = if len < 0 { 0 } else { len as usize };
    if len == 0 || ptr.is_null() {
        bytes_from_ptr(std::ptr::null(), 0)
    } else {
        bytes_from_ptr(ptr, len)
    }
}

/// 从 String 创建 Bytes（复制其字节内容）。
#[no_mangle]
pub extern "C" fn konlina_rt_bytes_from_string(s: *const u8) -> *mut u8 {
    if s.is_null() {
        return bytes_from_ptr(std::ptr::null(), 0);
    }
    let len = gc::object_len(s);
    if len == 0 {
        return bytes_from_ptr(std::ptr::null(), 0);
    }
    gc::push_root(s);
    let out = unsafe { bytes_from_ptr(s.add(gc::HEADER_SIZE), len) };
    gc::pop_roots(1);
    out
}

/// Bytes 转为 String（复制字节内容，尾部补 NUL）。
#[no_mangle]
pub extern "C" fn konlina_rt_bytes_to_string(b: *const u8) -> *mut u8 {
    if b.is_null() {
        return konlina_rt_str_from_buf(std::ptr::null(), 0);
    }
    let len = bytes_len_raw(b);
    let data = bytes_data_raw(b);
    gc::push_root(b);
    let out = konlina_rt_str_from_buf(unsafe { data.add(gc::HEADER_SIZE) }, len as i64);
    gc::pop_roots(1);
    out
}

#[no_mangle]
pub extern "C" fn konlina_rt_bytes_len(b: *const u8) -> i32 {
    bytes_len_raw(b) as i32
}

#[no_mangle]
pub extern "C" fn konlina_rt_bytes_capacity(b: *const u8) -> i32 {
    bytes_cap_raw(b) as i32
}

/// 读取字节（返回值 0..=255）；越界或空指针返回 -1。
#[no_mangle]
pub extern "C" fn konlina_rt_bytes_get(b: *const u8, index: i32) -> i32 {
    if b.is_null() || index < 0 {
        return -1;
    }
    let len = bytes_len_raw(b);
    if index as usize >= len {
        return -1;
    }
    unsafe {
        let data = bytes_data_raw(b);
        *data.add(gc::HEADER_SIZE + index as usize) as i32
    }
}

/// 原位修改字节（只取低 8 位）；越界忽略。
#[no_mangle]
pub extern "C" fn konlina_rt_bytes_set(b: *mut u8, index: i32, value: i32) {
    if b.is_null() || index < 0 {
        return;
    }
    let len = bytes_len_raw(b);
    if index as usize >= len {
        return;
    }
    unsafe {
        let data = bytes_data_raw(b);
        *data.add(gc::HEADER_SIZE + index as usize) = (value & 0xff) as u8;
    }
}

/// 追加 1 字节（低 8 位），必要时扩容内层缓冲；返回同一个外层 Bytes 指针。
#[no_mangle]
pub extern "C" fn konlina_rt_bytes_push(b: *mut u8, value: i32) -> *mut u8 {
    if b.is_null() {
        return b;
    }
    let len = bytes_len_raw(b);
    bytes_ensure(b, len + 1);
    unsafe {
        let data = bytes_data_raw(b);
        *data.add(gc::HEADER_SIZE + len) = (value & 0xff) as u8;
        (b.add(gc::HEADER_SIZE) as *mut u64).write((len + 1) as u64);
    }
    b
}

/// 切片 `[start, end)`：返回新的 Bytes 拷贝，越界自动截到 `[0, len]` 且保证 `start <= end`。
#[no_mangle]
pub extern "C" fn konlina_rt_bytes_slice(b: *const u8, start: i32, end: i32) -> *mut u8 {
    if b.is_null() {
        return bytes_from_ptr(std::ptr::null(), 0);
    }
    let len = bytes_len_raw(b) as i32;
    let s = start.clamp(0, len) as usize;
    let e = end.clamp(s as i32, len) as usize;
    let count = e - s;
    if count == 0 {
        return bytes_from_ptr(std::ptr::null(), 0);
    }
    gc::push_root(b);
    let data = bytes_data_raw(b);
    let out = unsafe { bytes_from_ptr(data.add(gc::HEADER_SIZE + s), count) };
    gc::pop_roots(1);
    out
}

/// 把 `src[src_off..src_off+count)` 拷贝到 `dst[dst_off..]`；必要时扩展 dst 容量与长度。
/// 支持 src 与 dst 是同一对象以及区间重叠（内部先快照源字节）。
#[no_mangle]
pub extern "C" fn konlina_rt_bytes_memcpy(
    dst: *mut u8,
    dst_off: i32,
    src: *const u8,
    src_off: i32,
    count: i32,
) {
    if dst.is_null() || src.is_null() || dst_off < 0 || src_off < 0 || count <= 0 {
        return;
    }
    let src_len = bytes_len_raw(src);
    let so = src_off as usize;
    if so >= src_len {
        return;
    }
    let n = (count as usize).min(src_len - so);
    let mut tmp: Vec<u8> = Vec::with_capacity(n);
    unsafe {
        let sdata = bytes_data_raw(src);
        tmp.extend_from_slice(std::slice::from_raw_parts(
            sdata.add(gc::HEADER_SIZE + so),
            n,
        ));
    }
    let doff = dst_off as usize;
    let need = doff + n;
    gc::push_root(dst);
    gc::push_root(src);
    let old_len = bytes_len_raw(dst);
    if need > bytes_cap_raw(dst) {
        bytes_ensure(dst, need);
    }
    unsafe {
        let ddata = bytes_data_raw(dst);
        std::ptr::copy_nonoverlapping(tmp.as_ptr(), ddata.add(gc::HEADER_SIZE + doff), n);
        if need > old_len {
            (dst.add(gc::HEADER_SIZE) as *mut u64).write(need as u64);
        }
    }
    gc::pop_roots(2);
}

/// 强制链接器把全部运行时导出符号拉入最终可执行文件（供入口 shim 调用）。
#[allow(function_casts_as_integer)]
pub fn force_link() {
    let refs: [usize; 34] = [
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
        konlina_rt_bytes_new as usize,
        konlina_rt_bytes_with_capacity as usize,
        konlina_rt_bytes_from_buf as usize,
        konlina_rt_bytes_from_string as usize,
        konlina_rt_bytes_to_string as usize,
        konlina_rt_bytes_len as usize,
        konlina_rt_bytes_capacity as usize,
        konlina_rt_bytes_get as usize,
        konlina_rt_bytes_set as usize,
        konlina_rt_bytes_push as usize,
        konlina_rt_bytes_slice as usize,
        konlina_rt_bytes_memcpy as usize,
    ];
    std::hint::black_box(refs);
}
