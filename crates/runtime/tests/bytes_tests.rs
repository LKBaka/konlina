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
    let p = konlina_rt_raw_alloc_traced(8);
    assert!(!p.is_null());
    let s = konlina_rt_str_from_buf(b"hello".as_ptr(), 5);
    unsafe {
        *(p as *mut *mut u8) = s;
    }
    // 分配垃圾触发回收并显式回收
    for _ in 0..5000 {
        let _ = konlina_rt_alloc(2, 0, 2);
    }
    konlina_rt_gc_collect();
    // 若元素未被追踪，其槽位会被释放；再分配大量字符串以复用被释放的块
    for _ in 0..5000 {
        let _ = konlina_rt_str_from_buf(b"XXXXXXXX".as_ptr(), 8);
    }
    let s2 = unsafe { *(p as *const *mut u8) };
    assert_eq!(konlina_rt_str_len(s2), 5);
    unsafe {
        let bytes = std::slice::from_raw_parts(s2.add(konlina_runtime::gc::HEADER_SIZE), 5);
        assert_eq!(bytes, b"hello", "traced raw block should keep referenced String alive");
    }
}
