use konlina_runtime::*;

#[test]
fn gc_reclaims_unreachable_objects() {
    fn alloc_many(n: usize) {
        for i in 0..n {
            let p = konlina_rt_alloc(2, 0, 4);
            assert!(!p.is_null());
            unsafe { *(p.add(24) as *mut u64) = i as u64; }
        }
    }
    alloc_many(5000);
    konlina_rt_gc_collect();
    let live = konlina_rt_gc_live();
    assert!(live < 300, "unreachable objects should be reclaimed, live={}", live);
}

#[test]
fn gc_keeps_stack_referenced_objects() {
    let p = konlina_rt_alloc(2, 0, 2);
    unsafe { *(p.add(16) as *mut u64) = 0x1234; }
    konlina_rt_gc_collect();
    let q = konlina_rt_alloc(2, 0, 2);
    assert!(!q.is_null());
    assert_eq!(unsafe { *(p.add(16) as *const u64) }, 0x1234, "stack-referenced object must survive");
}

#[test]
fn lit_bytes_are_nul_terminated_and_cow_clone_stays_independent() {
    let a = konlina_rt_lit_bytes(b"hello".as_ptr(), 5);
    let b = konlina_rt_lit_bytes(b" world".as_ptr(), 6);
    unsafe {
        assert_eq!(std::slice::from_raw_parts(a, 5), b"hello");
        assert_eq!(*a.add(5), 0, "字面量字节块尾部应有 NUL");
        assert_eq!(std::slice::from_raw_parts(b, 6), b" world");
        assert_eq!(*b.add(6), 0);
    }

    // CoW 克隆：修改克隆体不影响原对象
    let obj = konlina_rt_alloc(2, 0, 2);
    unsafe { *(obj.add(16) as *mut u64) = 7; }
    let copy = konlina_rt_cow_clone(obj);
    assert_ne!(obj, copy);
    unsafe { *(copy.add(16) as *mut u64) = 9; }
    assert_eq!(unsafe { *(obj.add(16) as *const u64) }, 7);
    assert_eq!(unsafe { *(copy.add(16) as *const u64) }, 9);
}

#[test]
fn lit_bytes_respect_len_and_empty_block_has_nul() {
    let lit = konlina_rt_lit_bytes(b"abc".as_ptr(), 3);
    unsafe {
        assert_eq!(std::slice::from_raw_parts(lit, 3), b"abc");
        assert_eq!(*lit.add(3), 0, "字面量字节块尾部应有 NUL");
    }
    let empty = konlina_rt_lit_bytes(b"".as_ptr(), 0);
    unsafe {
        assert_eq!(*empty, 0, "空字符串字节块首字节应为 NUL");
    }
}

#[test]
fn lit_bytes_blocks_survive_gc_via_stack_pointer() {
    let lit = konlina_rt_lit_bytes(b"keepme".as_ptr(), 6);
    for _ in 0..5000 {
        let _ = konlina_rt_alloc(2, 0, 2);
    }
    konlina_rt_gc_collect();
    for _ in 0..5000 {
        let _ = konlina_rt_lit_bytes(b"XXXXXXXX".as_ptr(), 8);
    }
    unsafe {
        assert_eq!(std::slice::from_raw_parts(lit, 6), b"keepme");
        assert_eq!(*lit.add(6), 0);
    }
}
