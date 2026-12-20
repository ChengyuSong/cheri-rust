// [LLM-generated] RC-64: a `#[requires]` / `#[mem_contract]` parameter claim is written at
// each call site as an assumed "mem.span" plus "mem.claim.src" (the claim, the callee and
// its source location), for LLVM's cheri-safety-claims prover. A `valid_box` claim and a
// return contract get no span (spatial ABI s0.3 rule 4): the box is an assumed "mem.own"
// only, and a return is the callee's claim, not the caller's.
//@ compile-flags: -Copt-level=2 -Cno-prepopulate-passes

#![crate_type = "lib"]
#![no_std]
#![feature(contracts)]
#![allow(incomplete_features)]
use core::contracts::{mem_contract, requires, valid_slice};

unsafe extern "C" {
    #[mem_contract(requires(valid_slice::<u32>(p, n)))]
    fn c_sum(p: *const u32, n: usize) -> u32;
    #[mem_contract(requires(valid_box::<u64>(b)))]
    fn c_take(b: *mut u64);
    #[mem_contract(ret = valid_ref::<u32>(ret))]
    fn c_get(i: usize) -> *const u32;
}

#[requires(valid_slice::<u64>(p, n))]
#[no_mangle]
#[inline(never)]
pub unsafe fn sum_raw(p: *const u64, n: usize) -> u64 {
    let s = unsafe { core::slice::from_raw_parts(p, n) };
    s.iter().fold(0, |a, x| a.wrapping_add(*x))
}

// CHECK-LABEL: @calls(
#[no_mangle]
pub unsafe fn calls(v: &[u64], w: &[u32], q: *mut u64, r: *const u32, n: usize) -> u64 {
    unsafe {
        // CHECK: call {{.*}}@sum_raw(ptr {{.*}}"mem.claim.src"="valid_slice(p, n) of sum_raw at {{.*}}claim-sites.rs:{{[0-9]+}}:{{[0-9]+}}" "mem.span"="n=a1,esz=8,acc=r,nn,al=8,st=assumed,org=src" %v.0, i64 {{.*}}%v.1)
        let a = sum_raw(v.as_ptr(), v.len());
        // CHECK: call {{.*}}@c_sum(ptr {{.*}}"mem.claim.src"="valid_slice(p, n) of c_sum at {{.*}}" "mem.span"="n=a1,esz=4,acc=r,nn,al=4,st=assumed,org=src" %r, i64 {{.*}}%n)
        let b = c_sum(r, n);
        // CHECK: call {{.*}}@c_take(ptr
        // CHECK-NOT: mem.span
        // CHECK-SAME: )
        c_take(q);
        // CHECK: call {{.*}}@c_get(
        // CHECK-NOT: mem.span
        // CHECK-SAME: )
        let c = *c_get(0);
        a + b as u64 + c as u64 + w.len() as u64
    }
}

// The declarations follow the definitions in the module.
// CHECK-DAG: declare {{.*}}@c_sum(ptr {{.*}}noundef "mem.span"="n=a1,esz=4,acc=r,nn,al=4,st=assumed,org=src", i64 noundef)
// CHECK-DAG: declare {{.*}}@c_take(ptr {{.*}}noundef "mem.own"="k=consume,fam=__rust_alloc,st=assumed,org=src")
// CHECK-DAG: declare {{.*}}noundef ptr {{.*}}@c_get(i64 noundef)
