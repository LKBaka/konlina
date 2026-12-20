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

pub const KIND_STRING: u64 = 1;
pub const KIND_STRUCT: u64 = 2;
pub const KIND_ENUM: u64 = 3;
pub const KIND_LIST: u64 = 4;
/// Bytes 缓冲区外层对象：载荷 3 个 u64 槽位 `[len, capacity, data_ptr]`。
pub const KIND_BYTES: u64 = 5;
/// Bytes 内层字节缓冲对象：载荷为 `capacity` 字节数据（不扫描内部字节为指针）。
pub const KIND_BYTES_BUF: u64 = 6;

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
    // Bytes 外层对象需要深拷贝：内层缓冲也克隆，避免写时复制后共享同一数据区。
    if kind == KIND_BYTES {
        push_root(ptr);
        let len = unsafe { (ptr.add(HEADER_SIZE) as *const u64).read() };
        let cap = unsafe { (ptr.add(HEADER_SIZE + 8) as *const u64).read() };
        let oldbuf =
            unsafe { (ptr.add(HEADER_SIZE + 16) as *const u64).read() } as *const u8;
        let newbuf = alloc_object(KIND_BYTES_BUF, cap, cap as usize);
        if len > 0 && !oldbuf.is_null() {
            unsafe {
                std::ptr::copy_nonoverlapping(
                    oldbuf.add(HEADER_SIZE),
                    newbuf.add(HEADER_SIZE),
                    len as usize,
                );
            }
        }
        push_root(newbuf);
        let newouter = alloc_object(KIND_BYTES, aux, 24);
        unsafe {
            (newouter.add(HEADER_SIZE) as *mut u64).write(len);
            (newouter.add(HEADER_SIZE + 8) as *mut u64).write(cap);
            (newouter.add(HEADER_SIZE + 16) as *mut u64).write(newbuf as u64);
        }
        pop_roots(2);
        return newouter;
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

fn collect_locked(heap: &mut Heap) {
    let mut marked: HashSet<usize> = HashSet::new();
    let mut work: Vec<usize> = Vec::new();
    // 1) 运行时显式根
    EXTRA_ROOTS.with(|r| {
        for &w in r.borrow().iter() {
            if heap.objs.contains_key(&w) && marked.insert(w) {
                work.push(w);
            }
        }
    });
    // 2) 线程栈 + 寄存器快照（闭包需要同时访问 marked/work）
    scan_roots(|word| {
        if heap.objs.contains_key(&word) && marked.insert(word) {
            work.push(word);
        }
    });

    // 3) 追踪堆内引用（含载荷槽位中的对象指针）
    while let Some(addr) = work.pop() {
        let size = match heap.objs.get(&addr) {
            Some(o) => o.size,
            None => continue,
        };
        // 原始字节缓冲区不做指针扫描（随机字节不应影响标记）。
        let kind = unsafe { (addr as *const u64).read() };
        if kind == KIND_BYTES_BUF {
            continue;
        }
        let mut off = HEADER_SIZE;
        while off + 8 <= size {
            let word = unsafe { ((addr as *const u8).add(off) as *const u64).read() } as usize;
            if heap.objs.contains_key(&word) && marked.insert(word) {
                work.push(word);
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
