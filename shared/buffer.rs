//! Rust buffers exposed as (pointer, byte count) pairs to the C++ hosts.
use std::ptr;

pub(super) fn alloc_c_buf(bytes: Vec<u8>) -> (*mut u8, usize) {
    let len = bytes.len();
    if len == 0 {
        return (ptr::null_mut(), 0);
    }
    // The ABI has no capacity field. Boxed slices can be freed with len alone.
    (Box::into_raw(bytes.into_boxed_slice()).cast::<u8>(), len)
}

/// The pair must come from alloc_c_buf and still be owned by the caller.
pub(super) unsafe fn free_c_buf(p: &mut *mut u8, len: &mut usize) {
    if !p.is_null() {
        drop(Box::from_raw(ptr::slice_from_raw_parts_mut(*p, *len)));
        *p = ptr::null_mut();
        *len = 0;
    }
}
