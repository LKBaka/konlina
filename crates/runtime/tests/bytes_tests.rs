use konlina_runtime::*;

#[test]
fn bytes_push_get_set_grow_and_slice() {
    let b = konlina_rt_bytes_new();
    assert_eq!(konlina_rt_bytes_len(b), 0);
    assert_eq!(konlina_rt_bytes_get(b, 0), -1);
    for i in 0..10 {
        let p = konlina_rt_bytes_push(b, 65 + i);
        assert_eq!(p, b, "push 返回同一个外层 Bytes 指针");
    }
    assert_eq!(konlina_rt_bytes_len(b), 10);
    assert!(konlina_rt_bytes_capacity(b) >= 10);
    assert_eq!(konlina_rt_bytes_get(b, 0), 65);
    assert_eq!(konlina_rt_bytes_get(b, 9), 74);
    assert_eq!(konlina_rt_bytes_get(b, 10), -1);

    konlina_rt_bytes_set(b, 0, 122);
    assert_eq!(konlina_rt_bytes_get(b, 0), 122);
    konlina_rt_bytes_set(b, 99, 1); // 越界忽略
    assert_eq!(konlina_rt_bytes_len(b), 10);

    let s = konlina_rt_bytes_slice(b, 2, 5);
    assert_eq!(konlina_rt_bytes_len(s), 3);
    assert_eq!(konlina_rt_bytes_get(s, 0), 67);
    assert_eq!(konlina_rt_bytes_get(s, 2), 69);

    // 越界/反向切片被截断并保证 start <= end
    let empty = konlina_rt_bytes_slice(b, 5, 2);
    assert_eq!(konlina_rt_bytes_len(empty), 0);
    let tail = konlina_rt_bytes_slice(b, 8, 999);
    assert_eq!(konlina_rt_bytes_len(tail), 2);
}

#[test]
fn bytes_memcpy_handles_growth_and_overlap() {
    let a = konlina_rt_bytes_new();
    konlina_rt_bytes_push(a, 10);
    konlina_rt_bytes_push(a, 20);
    konlina_rt_bytes_push(a, 30);
    let b = konlina_rt_bytes_new();
    konlina_rt_bytes_memcpy(b, 0, a, 0, 3);
    assert_eq!(konlina_rt_bytes_len(b), 3);
    assert_eq!(konlina_rt_bytes_get(b, 2), 30);

    // 写入中间空洞会自动扩展长度并对未覆盖区域补 0
    konlina_rt_bytes_memcpy(b, 5, a, 1, 2);
    assert_eq!(konlina_rt_bytes_len(b), 7);
    assert_eq!(konlina_rt_bytes_get(b, 4), 0);
    assert_eq!(konlina_rt_bytes_get(b, 5), 20);
    assert_eq!(konlina_rt_bytes_get(b, 6), 30);

    // 重叠区间（向后搬移）先快照源字节
    let c = konlina_rt_bytes_new();
    konlina_rt_bytes_push(c, 1);
    konlina_rt_bytes_push(c, 2);
    konlina_rt_bytes_push(c, 3);
    konlina_rt_bytes_push(c, 4);
    konlina_rt_bytes_memcpy(c, 1, c, 0, 3);
    assert_eq!(konlina_rt_bytes_get(c, 0), 1);
    assert_eq!(konlina_rt_bytes_get(c, 1), 1);
    assert_eq!(konlina_rt_bytes_get(c, 2), 2);
    assert_eq!(konlina_rt_bytes_get(c, 3), 3);
}

#[test]
fn bytes_string_roundtrip() {
    let bytes = konlina_rt_bytes_with_capacity(4);
    konlina_rt_bytes_push(bytes, 'k' as i32);
    konlina_rt_bytes_push(bytes, 'o' as i32);
    konlina_rt_bytes_push(bytes, 'n' as i32);
    let s = konlina_rt_bytes_to_string(bytes);
    assert_eq!(konlina_rt_str_len(s), 3);
    let back = konlina_rt_bytes_from_string(s);
    assert_eq!(konlina_rt_bytes_len(back), 3);
    assert_eq!(konlina_rt_bytes_get(back, 0), 'k' as i32);
    assert_eq!(konlina_rt_bytes_get(back, 2), 'n' as i32);

    let raw = b"xyz";
    let from_buf = konlina_rt_bytes_from_buf(raw.as_ptr(), 3);
    assert_eq!(konlina_rt_bytes_len(from_buf), 3);
    let s2 = konlina_rt_bytes_to_string(from_buf);
    assert_eq!(konlina_rt_str_len(s2), 3);
}

#[test]
fn bytes_gc_keeps_inner_buffer_and_reclaims_garbage() {
    let b = konlina_rt_bytes_new();
    for i in 0..10 {
        konlina_rt_bytes_push(b, 65 + i);
    }
    // 大量分配触发 GC：外层与内层缓冲必须被保守根链保活
    for _ in 0..5000 {
        let _ = konlina_rt_alloc(2, 0, 2);
    }
    konlina_rt_gc_collect();
    assert_eq!(konlina_rt_bytes_len(b), 10);
    assert_eq!(konlina_rt_bytes_get(b, 0), 65);
    assert_eq!(konlina_rt_bytes_get(b, 9), 74);

    // cow_clone 对 Bytes 是深拷贝：克隆体扩容/写入不影响原对象
    let c = konlina_rt_cow_clone(b);
    konlina_rt_bytes_push(c, b'!' as i32);
    assert_eq!(konlina_rt_bytes_len(b), 10);
    assert_eq!(konlina_rt_bytes_len(c), 11);
    assert_eq!(konlina_rt_bytes_get(c, 10), 33);
    assert_eq!(konlina_rt_bytes_get(b, 10), -1);
}
