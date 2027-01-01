// [LLM-generated] Verify rustc emits llvm.mem.claim for safe subslices and
// struct field references, and that those claims survive -C opt-level=2.
//
//@ compile-flags: -C opt-level=2 -C panic=abort

#![no_std]
#![crate_type = "lib"]

#[repr(C)]
pub struct Packet {
    pub hdr: [u8; 8],
    pub payload: [u8; 8],
}

// CHECK-LABEL: @field_ref_claim
// CHECK: call {{.*}}ptr addrspace(200) @llvm.mem.claim.p200(ptr addrspace(200){{.*}}, i64 8, i64 261)
#[no_mangle]
pub unsafe fn field_ref_claim(p: &mut Packet, i: usize) {
    let f: &mut [u8; 8] = &mut p.hdr;
    *f.as_mut_ptr().add(i) = 0x55;
}

// CHECK-LABEL: @subslice_claim
// CHECK: call {{.*}}ptr addrspace(200) @llvm.mem.claim.p200(ptr addrspace(200){{.*}}, i64 4, i64 261)
#[no_mangle]
pub unsafe fn subslice_claim(a: &mut [u8; 16], i: usize) {
    let s = &mut a[..4];
    *s.get_unchecked_mut(i) = 0x55;
}

extern "C" {
    fn c_sink(p: *mut u8, n: usize);
}

// CHECK-LABEL: @subslice_to_c_claim
// CHECK: call {{.*}}ptr addrspace(200) @llvm.mem.claim.p200(ptr addrspace(200){{.*}}, i64 4, i64 261)
// CHECK: call {{.*}}@c_sink
#[no_mangle]
pub unsafe fn subslice_to_c_claim(a: &mut [u8; 16], n: usize) {
    let s = &mut a[..4];
    c_sink(s.as_mut_ptr(), n);
}

// CHECK-LABEL: @field_to_c_claim
// CHECK: call {{.*}}ptr addrspace(200) @llvm.mem.claim.p200(ptr addrspace(200){{.*}}, i64 8, i64 261)
// CHECK: call {{.*}}@c_sink
#[no_mangle]
pub unsafe fn field_to_c_claim(p: &mut Packet, n: usize) {
    let f = &mut p.hdr;
    c_sink(f.as_mut_ptr(), n);
}
