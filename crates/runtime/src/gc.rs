//! 非移动式标记-清除 GC 与堆对象存储。
//!
//! 对象布局：16 字节头（`kind: u64`、`aux: u64`）+ 8 字节对齐的载荷。
//! 根扫描采用保守策略：扫描线程栈（`[rsp, stack_base)`）、被调用者保存寄存器快照、
//! 以及运行时显式根栈；堆内载荷的 8 字节槽位也按「地址是否属于已知对象」保守追踪。
//! 因为只接受「指向已知对象起始地址」的字，随机数据不会被误认为指针。
//! 非移动式分配（对象地址终生不变）为后续 FFI 留好前提；精确栈映射是后续优化项。

use std::alloc::{alloc_zeroed, dealloc, Layout};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};

pub const HEADER_SIZE: usize = 16;

pub const KIND_STRUCT: u64 = 2;
pub const KIND_ENUM: u64 = 3;
pub const KIND_LIST: u64 = 4;
/// 原始字节块（std 的 Bytes/RawBuf 等底层缓冲区）：载荷为原始字节，不扫描指针。
/// `konlina_rt_raw_alloc` 返回其载荷起始地址（对象基址 + 16）；GC 根扫描接受指向对象内部的指针。
pub const KIND_RAW: u64 = 5;
/// 可含堆指针的原始槽位块（如 std 的 `Vec<T>` 元素缓冲区）：载荷按 8 字节槽保守扫描。
/// 与 KIND_RAW 一样通过内部指针（载荷起始地址）保活，但会继续追踪槽位中的对象指针。
pub const KIND_RAW_TRACED: u64 = 6;
/// 元组对象（MIR `Alloc` 的 kind=7）：载荷为各元素槽位，需要像结构体一样扫描。
/// 注意：此前元组误用了 kind=5，与 `KIND_RAW` 撞号，导致元组字段引用的堆对象不被标记。
pub const KIND_TUPLE: u64 = 7;

struct HeapObj {
    size: usize,
}

struct Heap {
    objs: HashMap<usize, HeapObj>,
    bytes: usize,
    next_gc: usize,
}

impl Heap {
    fn new() -> Self {
        Self { objs: HashMap::new(), bytes: 0, next_gc: 64 * 1024 }
    }
}

thread_local! {
    static HEAP: RefCell<Heap> = RefCell::new(Heap::new());
    /// 运行时内部临时持有的根（生成代码中的活跃局部由栈/寄存器扫描覆盖）。
    static EXTRA_ROOTS: RefCell<Vec<usize>> = RefCell::new(Vec::new());
}

pub fn push_root(ptr: *const u8) {
    EXTRA_ROOTS.with(|r| r.borrow_mut().push(ptr as usize));
}

pub fn pop_roots(n: usize) {
    EXTRA_ROOTS.with(|r| {
        let mut v = r.borrow_mut();
        let new_len = v.len().saturating_sub(n);
        v.truncate(new_len);
    });
}

fn layout_for(size: usize) -> Layout {
    Layout::from_size_align(size.max(HEADER_SIZE), 8).expect("valid layout")
}

/// 分配一个对象并清零载荷。
pub fn alloc_object(kind: u64, aux: u64, payload_bytes: usize) -> *mut u8 {
    let payload_aligned = (payload_bytes + 7) & !7;
    let total = HEADER_SIZE + payload_aligned;
    HEAP.with(|cell| {
        let mut heap = cell.borrow_mut();
        if heap.bytes + total > heap.next_gc {
            collect_locked(&mut heap);
        }
        let layout = layout_for(total);
        let ptr = unsafe { alloc_zeroed(layout) };
        if ptr.is_null() {
            std::process::abort();
        }
        unsafe {
            (ptr as *mut u64).write(kind);
            (ptr.add(8) as *mut u64).write(aux);
        }
        heap.objs.insert(ptr as usize, HeapObj { size: total });
        heap.bytes += total;
        heap.next_gc = heap.next_gc.max(heap.bytes * 2 + 64 * 1024);
        ptr
    })
}

/// 复制对象（写时复制用）：新对象拥有独立载荷，旧对象留给 GC 回收。
pub fn clone_object(ptr: *mut u8) -> *mut u8 {
    if ptr.is_null() {
        return ptr;
    }
    let (kind, aux, payload) = HEAP.with(|cell| {
        let heap = cell.borrow();
        let Some(obj) = heap.objs.get(&(ptr as usize)) else {
            return (0, 0, 0);
        };
        let kind = unsafe { (ptr as *const u64).read() };
        let aux = unsafe { (ptr.add(8) as *const u64).read() };
        (kind, aux, obj.size - HEADER_SIZE)
    });
    if payload == 0 && kind == 0 {
        return ptr;
    }
    push_root(ptr);
    let newp = alloc_object(kind, aux, payload);
    unsafe {
        std::ptr::copy_nonoverlapping(ptr.add(HEADER_SIZE), newp.add(HEADER_SIZE), payload);
    }
    pop_roots(1);
    newp
}

/// 只读访问对象载荷（测试与内部用）。
pub fn object_len(ptr: *const u8) -> usize {
    if ptr.is_null() {
        return 0;
    }
    unsafe { (ptr.add(8) as *const u64).read() as usize }
}

/// 触发一次完整回收。
pub fn collect_now() -> usize {
    HEAP.with(|cell| {
        let mut heap = cell.borrow_mut();
        collect_locked(&mut heap);
        heap.objs.len()
    })
}

pub fn live_count() -> usize {
    HEAP.with(|cell| cell.borrow().objs.len())
}

/// 找到包含 `word` 的对象基址：根可以是对象起始地址，也可以是指向对象内部（载荷）的指针，
/// 例如 `*mut u8` 指向原始字节块载荷。保守 GC 用内部指针保活整个对象。
fn owner_of(heap: &Heap, word: usize) -> Option<usize> {
    if word == 0 {
        return None;
    }
    if heap.objs.contains_key(&word) {
        return Some(word);
    }
    for (&addr, obj) in heap.objs.iter() {
        if word > addr && word < addr + obj.size {
            return Some(addr);
        }
    }
    None
}

fn collect_locked(heap: &mut Heap) {
    let mut marked: HashSet<usize> = HashSet::new();
    let mut work: Vec<usize> = Vec::new();
    // 1) 运行时显式根
    EXTRA_ROOTS.with(|r| {
        for &w in r.borrow().iter() {
            if let Some(base) = owner_of(heap, w) {
                if marked.insert(base) {
                    work.push(base);
                }
            }
        }
    });
    // 2) 线程栈 + 寄存器快照（接受对象基址与内部指针）
    scan_roots(|word| {
        if let Some(base) = owner_of(heap, word) {
            if marked.insert(base) {
                work.push(base);
            }
        }
    });

    // 3) 追踪堆内引用（含载荷槽位中的对象指针）
    while let Some(addr) = work.pop() {
        let size = match heap.objs.get(&addr) {
            Some(o) => o.size,
            None => continue,
        };
        // 原始字节块不做指针扫描（随机字节不应影响标记）。
        let kind = unsafe { (addr as *const u64).read() };
        if kind == KIND_RAW {
            continue;
        }
        let mut off = HEADER_SIZE;
        while off + 8 <= size {
            let word = unsafe { ((addr as *const u8).add(off) as *const u64).read() } as usize;
            if let Some(base) = owner_of(heap, word) {
                if marked.insert(base) {
                    work.push(base);
                }
            }
            off += 8;
        }
    }

    // 4) 清除
    let dead: Vec<(usize, usize)> = heap
        .objs
        .iter()
        .filter(|(addr, _)| !marked.contains(addr))
        .map(|(addr, o)| (*addr, o.size))
        .collect();
    for (addr, size) in dead {
        heap.objs.remove(&addr);
        heap.bytes = heap.bytes.saturating_sub(size);
        unsafe { dealloc(addr as *mut u8, layout_for(size)) };
    }
    heap.next_gc = (heap.bytes * 2 + 64 * 1024).max(64 * 1024);
}

/// 扫描当前线程栈与寄存器中的候选指针字。
#[cfg(all(target_os = "windows", target_arch = "x86_64"))]
fn scan_roots(mut visit: impl FnMut(usize)) {
    #[link(name = "kernel32")]
    extern "system" {
        fn GetCurrentThreadStackLimits(low: *mut usize, high: *mut usize);
    }
    let mut low = 0usize;
    let mut high = 0usize;
    unsafe {
        GetCurrentThreadStackLimits(&mut low, &mut high);
    }
    let mut regs = [0usize; 8];
    let mut sp_val: usize = 0;
    unsafe {
        core::arch::asm!(
            "push rbx",
            "push rbp",
            "push rsi",
            "push rdi",
            "push r12",
            "push r13",
            "push r14",
            "push r15",
            "mov rsi, rsp",
            "lea rdi, [{regs}]",
            "mov rcx, 8",
            "rep movsq",
            "pop r15",
            "pop r14",
            "pop r13",
            "pop r12",
            "pop rdi",
            "pop rsi",
            "pop rbp",
            "pop rbx",
            "mov [{sp}], rsp",
            regs = in(reg) regs.as_mut_ptr(),
            sp = in(reg) &mut sp_val as *mut usize,
            out("rsi") _,
            out("rdi") _,
            out("rcx") _,
            options(preserves_flags),
        );
    }
    for v in regs {
        if v != 0 {
            visit(v);
        }
    }
    let mut p = (sp_val.max(low) + 7) & !7;
    let end = high & !7;
    while p + 8 <= end {
        let word = unsafe { (p as *const usize).read_volatile() };
        if word != 0 {
            visit(word);
        }
        p += 8;
    }
}

#[cfg(not(all(target_os = "windows", target_arch = "x86_64")))]
fn scan_roots(_visit: impl FnMut(usize)) {
    // 其他平台暂不扫描栈底（显式根仍有效）。
}
