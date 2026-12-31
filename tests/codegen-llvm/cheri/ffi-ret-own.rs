// [LLM-generated] Return-side ownership marker on `extern "C"` calls that
// return a data pointer:
//   %p = call "mem.own"="k=borrowed,st=assumed" ptr @c_new()
// by default (Rust does not claim ownership of the result), and
//   "mem.own"="k=own,st=assumed,org=src"
// when the extern fn or its extern block has `#[cheri::ffi_ret_own]`.
// Calls returning no pointer, and calls through function pointers, get none.
// Gated like the argument borrow/retain facts.
//
//@ revisions: on off
//@ compile-flags: -Copt-level=0 -Cdebuginfo=0
//@[off] compile-flags: -Zcheri-ffi-narrow=no
//@ only-riscv64cheri-unknown-none-purecap

#![crate_type = "lib"]
#![no_std]

unsafe extern "C" {
    fn c_new() -> *mut u8;
    fn c_len() -> usize;

    #[cheri::ffi_ret_own]
    fn c_new_owned() -> *mut u8;

    fn c_view(p: *const u8) -> *const u8;
}

#[cheri::ffi_ret_own]
unsafe extern "C" {
    fn c_block_owned() -> *mut u8;
}

// Default: Rust does not claim the returned pointer.
// on-LABEL: @default_ret(
// on: call "mem.own"="k=borrowed,st=assumed" {{.*}}@c_new(
// on-NOT: "mem.own"="k=own
// on: ret
// off-LABEL: @default_ret(
// off-NOT: "mem.own"
// off: ret
#[unsafe(no_mangle)]
pub unsafe fn default_ret() -> *mut u8 {
    unsafe { c_new() }
}

// #[cheri::ffi_ret_own] on the extern fn: Rust takes ownership.
// on-LABEL: @owned_ret(
// on: call "mem.own"="k=own,st=assumed,org=src" {{.*}}@c_new_owned(
// on: ret
// off-LABEL: @owned_ret(
// off-NOT: "mem.own"
// off: ret
#[unsafe(no_mangle)]
pub unsafe fn owned_ret() -> *mut u8 {
    unsafe { c_new_owned() }
}

// #[cheri::ffi_ret_own] on the extern block.
// on-LABEL: @owned_ret_block(
// on: call "mem.own"="k=own,st=assumed,org=src" {{.*}}@c_block_owned(
// on: ret
#[unsafe(no_mangle)]
pub unsafe fn owned_ret_block() -> *mut u8 {
    unsafe { c_block_owned() }
}

// A borrowed view returned by C keeps the default marker.
// on-LABEL: @view_ret(
// on: call "mem.own"="k=borrowed,st=assumed" {{.*}}@c_view(
// on: ret
#[unsafe(no_mangle)]
pub unsafe fn view_ret(p: *const u8) -> *const u8 {
    unsafe { c_view(p) }
}

// A non-pointer return gets no marker.
// on-LABEL: @scalar_ret(
// on-NOT: "mem.own"="k=borrowed
// on-NOT: "mem.own"="k=own
// on: ret
#[unsafe(no_mangle)]
pub unsafe fn scalar_ret() -> usize {
    unsafe { c_len() }
}

// A call through a function pointer has no callee item to read; it gets the
// default marker only.
// on-LABEL: @fnptr_ret(
// on: call "mem.own"="k=borrowed,st=assumed"
// on-NOT: "mem.own"="k=own
// on: ret
#[unsafe(no_mangle)]
pub unsafe fn fnptr_ret(f: unsafe extern "C" fn() -> *mut u8) -> *mut u8 {
    unsafe { f() }
}
