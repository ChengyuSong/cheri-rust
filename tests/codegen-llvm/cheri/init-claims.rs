// [LLM-generated] Init ABI i0.1: rustc marks the untrusted claims at the "maybe uninit -> T" points with
// CF_Init (bit 12) when T holds a non-null capability (a reference, Box, NonNull or fn pointer):
// `MaybeUninit::assume_init_read` (through `ptr::read`), the `[MaybeUninit<T>; N]` to `&[T; N]` cast,
// `Box::<MaybeUninit<T>>::assume_init` and `ptr::drop_in_place`. Plain-data and nullable types get
// the same claims without CF_Init. Flags: CK_Ref 0, CK_RawRef 5, CK_Transmute 6, CF_Untrusted 256,
// CF_CheckOnly 2048, CF_Init 4096. (Functions in name order: the IR lists definitions that way.)
//@ compile-flags: -Copt-level=2 -Cno-prepopulate-passes

#![crate_type = "lib"]
#![no_std]
extern crate alloc;
use alloc::boxed::Box;
use core::mem::MaybeUninit;

pub struct Tok(pub Box<u64>);

// CHECK-LABEL: @i_box(
// CHECK: @llvm.mem.claim.p200(ptr addrspace(200) {{.*}}, i64 16, i64 6406)
#[no_mangle]
pub unsafe fn i_box(b: Box<MaybeUninit<Box<u64>>>) -> Box<Box<u64>> {
    unsafe { b.assume_init() }
}

// CHECK-LABEL: @i_buf(
// CHECK: @llvm.mem.claim.p200(ptr addrspace(200) {{.*}}, i64 32, i64 4357)
#[no_mangle]
pub unsafe fn i_buf(buf: &[MaybeUninit<Box<u64>>; 2]) -> &[Box<u64>; 2] {
    unsafe { &*(buf.as_ptr() as *const [Box<u64>; 2]) }
}

// CHECK-LABEL: @i_drop(
// CHECK: @llvm.mem.claim.p200(ptr addrspace(200) {{.*}}, i64 32, i64 4357)
#[no_mangle]
pub unsafe fn i_drop(p: *mut Tok) {
    unsafe { core::ptr::drop_in_place(core::ptr::slice_from_raw_parts_mut(p, 2)) }
}

// CHECK-LABEL: @i_read(
// CHECK: @llvm.mem.claim.p200(ptr addrspace(200) {{.*}}, i64 16, i64 4352)
#[no_mangle]
pub unsafe fn i_read(s: &MaybeUninit<Box<u64>>) -> Box<u64> {
    unsafe { s.assume_init_read() }
}

// CHECK-LABEL: @n_read_opt(
// CHECK: @llvm.mem.claim.p200(ptr addrspace(200) {{.*}}, i64 16, i64 256)
#[no_mangle]
pub unsafe fn n_read_opt(s: &MaybeUninit<Option<Box<u64>>>) -> Option<Box<u64>> {
    unsafe { s.assume_init_read() }
}

// CHECK-LABEL: @n_read_u64(
// CHECK: @llvm.mem.claim.p200(ptr addrspace(200) {{.*}}, i64 8, i64 256)
#[no_mangle]
pub unsafe fn n_read_u64(s: *const u64) -> u64 {
    unsafe { core::ptr::read(s) }
}
