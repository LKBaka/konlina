use konlina_runtime::*;

#[test]
fn raw_alloc_interior_pointer_keeps_block_alive_across_gc() {
    let p = konlina_rt_raw_alloc(16);
    assert!(!p.is_null());
    unsafe {
        for i in 0..16u8 {
            *p.add(i as usize) = 65 + i;
        }
    }
    // 大量分配触发回收：指向对象内部的指针（payload 起始）必须保活整块
    for _ in 0..5000 {
        let _ = konlina_rt_alloc(2, 0, 2);
    }
    konlina_rt_gc_collect();
    unsafe {
        for i in 0..16u8 {
            assert_eq!(*p.add(i as usize), 65 + i, "raw byte block was collected/corrupted");
        }
    }
}

#[test]
fn raw_alloc_zero_size_returns_writable_block() {
    let p = konlina_rt_raw_alloc(0);
    assert!(!p.is_null());
    unsafe {
        *p = 7;
        assert_eq!(*p, 7);
    }
}


#[test]
fn traced_raw_alloc_keeps_heap_elements_alive_across_gc() {
    let p = konlina_rt_raw_alloc_traced(100 * 8);
    assert!(!p.is_null());
    // 100 个堆对象只被 traced 原始槽位块引用
    for i in 0..100usize {
        let obj = konlina_rt_alloc(2, 0, 2);
        unsafe {
            *(obj.add(16) as *mut u64) = 0x100 + i as u64;
            *(p as *mut *mut u8).add(i) = obj;
        }
    }
    // 分配垃圾触发回收并显式回收
    for _ in 0..5000 {
        let _ = konlina_rt_alloc(2, 0, 2);
    }
    konlina_rt_gc_collect();
    let live = konlina_rt_gc_live();
    assert!(live >= 100, "traced block should keep elements alive, live={}", live);
    // 若元素未被追踪，其槽位会被释放并复用；这里校验原槽位内容仍完好
    for _ in 0..5000 {
        let _ = konlina_rt_alloc(2, 0, 2);
    }
    for i in 0..100usize {
        let obj = unsafe { *(p as *const *mut u8).add(i) };
        assert_eq!(unsafe { *(obj.add(16) as *const u64) }, 0x100 + i as u64);
    }
}
