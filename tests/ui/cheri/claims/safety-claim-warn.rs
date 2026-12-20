// [LLM-generated] RC-64: an unproven source SAFETY claim at a call site is a warning by
// default (it is enforced either way); a claim proved from the caller's `&[T]` is silent.
//@ only-riscv64cheri-unknown-none-purecap
//@ build-pass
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

#[no_mangle]
pub fn from_slice(v: &[u64]) -> u64 {
    unsafe { sum_raw(v.as_ptr(), v.len()) }
}

#[no_mangle]
pub unsafe fn from_raw(p: *const u64, n: usize) -> u64 {
    unsafe { sum_raw(p, n) }
}

//~? WARN SAFETY claim valid_slice(p, n) of sum_raw
