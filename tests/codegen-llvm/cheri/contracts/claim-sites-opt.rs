// [LLM-generated] RC-64: in an optimized build the MIR inliner keeps a call to a
// `#[requires]` function from a non-std crate, so its call-site SAFETY claim reaches
// LLVM's cheri-safety-claims prover (LLVM inlines the call afterwards). A claim proved
// from the caller's `&[T]` leaves no parameter claim; an unproven one becomes an
// untrusted parameter claim (Param|Untrusted = 265) on the raw pointer.
//@ compile-flags: -Copt-level=2

#![crate_type = "lib"]
#![no_std]
#![feature(contracts)]
#![allow(incomplete_features)]
use core::contracts::{requires, valid_slice};

#[requires(valid_slice::<u64>(p, n))]
#[inline]
pub unsafe fn sum_raw(p: *const u64, n: usize) -> u64 {
    let s = unsafe { core::slice::from_raw_parts(p, n) };
    s.iter().fold(0, |a, x| a.wrapping_add(*x))
}

// CHECK-LABEL: @from_raw(
// CHECK: call {{.*}}@llvm.mem.claim.p200(ptr {{.*}}%p, i64 {{.*}}, i64 265)
// CHECK-LABEL: {{^}}define
#[no_mangle]
pub unsafe fn from_raw(p: *const u64, n: usize) -> u64 {
    unsafe { sum_raw(p, n) }
}

// CHECK-NOT: i64 265)
// CHECK: ret i64
#[no_mangle]
pub fn from_slice(v: &[u64]) -> u64 {
    unsafe { sum_raw(v.as_ptr(), v.len()) }
}
