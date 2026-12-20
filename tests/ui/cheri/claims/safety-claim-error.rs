// [LLM-generated] RC-64: with -cheri-safety-claims=error an unproven source SAFETY claim at
// a call site is an error; a claim proved from the caller's `&[T]` is still accepted.
//@ only-riscv64cheri-unknown-none-purecap
//@ build-fail
//@ compile-flags: -Copt-level=2 -Cllvm-args=-cheri-safety-claims=error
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

#[no_mangle]
pub fn from_slice(v: &[u64]) -> u64 {
    unsafe { sum_raw(v.as_ptr(), v.len()) }
}

#[no_mangle]
pub unsafe fn from_raw(p: *const u64, n: usize) -> u64 {
    unsafe { sum_raw(p, n) }
}

//~? ERROR SAFETY claim valid_slice(p, n) of sum_raw
