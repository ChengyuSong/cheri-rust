// RC-63 [LLM-generated]: rustc's temporal facts carry their status. A
// deallocation's `"mem.free"` bundle and a `"mem.move"` fact take a trailing
// info word, and `!mem.last_use` / `!mem.loan` carriers get `!mem.status`.
// rustc proves all of them from the Rust types: status proved (bits 24..25 =
// 1), origin `type` (bits 10..12 = 4), so the word is 16781312.
//
//@ compile-flags: -Copt-level=0 -Cdebuginfo=0
//@ only-riscv64cheri-unknown-none-purecap

#![crate_type = "lib"]
#![no_std]

extern crate alloc;

use alloc::boxed::Box;

#[inline(never)]
#[no_mangle]
pub fn eat(x: &u64) -> u64 {
    *x
}

// The deallocator call is in the local copy of `Global::deallocate_impl_runtime`,
// which is emitted before the functions below.
// CHECK: call {{.*}}__rust_dealloc({{.*}}) {{.*}}[ "mem.free"(ptr addrspace(200) %{{[-a-zA-Z0-9_.]+}}, i64 16781312) ]
#[no_mangle]
pub fn drop_box(b: Box<u64>) {
    drop(b);
}

// CHECK-LABEL: @last_use(
// CHECK: call {{.*}}@eat({{.*}}!mem.last_use !{{[0-9]+}}, !mem.status ![[ST:[0-9]+]]
// CHECK: ret
#[no_mangle]
pub fn last_use(v: u64) -> u64 {
    let r = &v;
    eat(r)
}

// CHECK: ![[ST]] = !{i64 16781312}
