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
    let p = konlina_rt_alloc(1, 0, 2);
    unsafe { *(p.add(16) as *mut u64) = 0x1234; }
    konlina_rt_gc_collect();
    let q = konlina_rt_alloc(1, 0, 2);
    assert!(!q.is_null());
    assert_eq!(unsafe { *(p.add(16) as *const u64) }, 0x1234, "stack-referenced object must survive");
}

#[test]
fn string_objects_concat_compare_and_cow_clone() {
    let a = konlina_rt_str_from_lit(b"hello".as_ptr(), 5);
    let b = konlina_rt_str_from_lit(b" world".as_ptr(), 6);
    let c = konlina_rt_str_concat(a, b);
    assert_eq!(konlina_rt_str_len(c), 11);
    let d = konlina_rt_str_from_lit(b"hello world".as_ptr(), 11);
    assert_eq!(konlina_rt_str_eq(c, d), 1);
    assert_eq!(konlina_rt_str_eq(a, b), 0);

    // CoW 克隆：修改克隆体不影响原对象
    let obj = konlina_rt_alloc(2, 0, 2);
    unsafe { *(obj.add(16) as *mut u64) = 7; }
    let copy = konlina_rt_cow_clone(obj);
    assert_ne!(obj, copy);
    unsafe { *(copy.add(16) as *mut u64) = 9; }
    assert_eq!(unsafe { *(obj.add(16) as *const u64) }, 7);
    assert_eq!(unsafe { *(copy.add(16) as *const u64) }, 9);
}
