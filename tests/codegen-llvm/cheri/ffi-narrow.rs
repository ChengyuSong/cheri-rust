// M7.1d B3a [LLM-generated]: data-capability arguments of an `extern "C"`
// call are marked
//   call @stash(ptr addrspace(200) "mem.own"="k=borrow,st=assumed" %p)
// or `"mem.own"="k=retain,..."` for an `into_raw` hand-off / `#[cheri::ffi_retain]`
// (RC-63; were `"mem.ffi_borrow"` / `"mem.ffi_retain"`). Status: a source
// attribute is assumed with origin src, `into_raw` is proved from the type, a
// raw pointer's default borrow is assumed.
// Function-pointer arguments are not marked. The late CHERI pass drops
// Global on borrow args; rustc only emits the fact.
// Gated by `-Zcheri-annotate` and `-Zcheri-ffi-narrow` (default on;
// `no` emits nothing).
//
//@ revisions: on off
//@ compile-flags: -Copt-level=0 -Cdebuginfo=0
//@[off] compile-flags: -Zcheri-ffi-narrow=no
//@ only-riscv64cheri-unknown-none-purecap

#![crate_type = "lib"]
#![no_std]

extern crate alloc;

use alloc::boxed::Box;

#[inline(never)]
#[unsafe(no_mangle)]
extern "C" fn stash(p: *const u64) {
    let _ = p;
}

#[inline(never)]
#[unsafe(no_mangle)]
#[cheri::ffi_retain]
extern "C" fn stash_retain(p: *const u64) {
    let _ = p;
}

#[inline(never)]
#[unsafe(no_mangle)]
#[cheri::ffi_borrow]
extern "C" fn stash_borrow(p: *const u64) {
    let _ = p;
}

type Cb = extern "C" fn(*const u64);

#[inline(never)]
#[unsafe(no_mangle)]
extern "C" fn register_cb(cb: Cb) {
    let _ = cb;
}

// Default borrow at a same-DSO no_mangle extern "C" boundary.
// on-LABEL: @borrow_arg(
// on: call {{.*}}@stash({{.*}}"mem.own"="k=borrow,st=assumed"{{.*}})
// off-LABEL: @borrow_arg(
// off-NOT: "mem.own"="k=borrow
// off-NOT: "mem.own"="k=retain
// off: ret
#[unsafe(no_mangle)]
pub fn borrow_arg(b: &u64) {
    stash(b as *const u64);
}

// #[cheri::ffi_borrow] overrides into_raw (explicit borrow wins).
// on-LABEL: @borrow_overrides_into_raw(
// on: call {{.*}}@stash_borrow({{.*}}"mem.own"="k=borrow,st=assumed,org=src"{{.*}})
// on-NOT: "mem.own"="k=retain
// off-LABEL: @borrow_overrides_into_raw(
// off-NOT: "mem.own"="k=borrow
// off: ret
#[unsafe(no_mangle)]
pub fn borrow_overrides_into_raw() {
    let b = Box::new(1u64);
    let p = Box::into_raw(b);
    stash_borrow(p as *const u64);
}

// Function-pointer arguments are not narrowed / marked.
// on-LABEL: @register_fnptr(
// on-NOT: "mem.own"="k=borrow
// on-NOT: "mem.own"="k=retain
// on: call {{.*}}@register_cb(
// on: ret
#[unsafe(no_mangle)]
pub fn register_fnptr() {
    register_cb(stash);
}

// Explicit #[cheri::ffi_retain] on the callee.
// on-LABEL: @retain_attr(
// on: call {{.*}}@stash_retain({{.*}}"mem.own"="k=retain,st=assumed,org=src"{{.*}})
// on-NOT: "mem.own"="k=borrow
// off-LABEL: @retain_attr(
// off-NOT: "mem.own"="k=retain
// off: ret
#[unsafe(no_mangle)]
pub fn retain_attr(b: &u64) {
    stash_retain(b as *const u64);
}

// Automatic retain at Box::into_raw. [LLM-generated] ABI u0.2 5.5: it names its
// family (`Box::into_raw` exists only for `Box<T, Global>`).
// on-LABEL: @retain_into_raw(
// on: call {{.*}}@stash({{.*}}"mem.own"="k=retain,fam=__rust_alloc,st=proved,org=type"{{.*}})
// on-NOT: "mem.own"="k=borrow
// off-LABEL: @retain_into_raw(
// off-NOT: "mem.own"="k=retain
// off-NOT: "mem.own"="k=borrow
// off: ret
#[unsafe(no_mangle)]
pub fn retain_into_raw() {
    let b = Box::new(1u64);
    let p = Box::into_raw(b);
    stash(p as *const u64);
}
