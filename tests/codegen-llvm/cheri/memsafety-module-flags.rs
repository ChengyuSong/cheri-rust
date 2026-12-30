// [LLM-generated] Userspace memory-safety ABI v0.3, 2.10. rustc sets the
// cheri.memsafety.* module flags on CHERI targets when facts are enabled
// (abi = 0, the draft, and profile = 1, F, merged as the minimum, Min = 8),
// plus the set of fact families the module may carry, merged as the union
// (AppendUnique = 6). With `-Zcheri-annotate=no` none of them are set.
//
//@ revisions: on noreuse off
//@ compile-flags: -Copt-level=0
//@[noreuse] compile-flags: -Zcheri-noreuse
//@[off] compile-flags: -Zcheri-annotate=no
//@ only-riscv64cheri-unknown-none-purecap

#![crate_type = "lib"]
#![no_std]

pub fn f(x: u64) -> u64 {
    x + 1
}

// on-DAG: !{i32 8, !"cheri.memsafety.abi", i32 0}
// on-DAG: !{i32 8, !"cheri.memsafety.profile", i32 1}
// on-DAG: !{i32 6, !"cheri.memsafety.facts", ![[F:[0-9]+]]}
// on-DAG: !{i32 4, !"cheri.bounds-policy", !"elide"}
// on-DAG: !{i32 4, !"cheri.panic", !"abort"}
// on-DAG: ![[F]] = !{!"free", !"move", !"loan", !"store_into", !"owning", !"ffi", !"bounds", !"wipe", !"roots"}
// noreuse-DAG: !{i32 6, !"cheri.memsafety.facts", ![[F:[0-9]+]]}
// noreuse-DAG: ![[F]] = !{!"free", !"move", !"loan", !"store_into", !"owning", !"ffi", !"bounds", !"wipe", !"roots", !"escape"}
// off-NOT: cheri.memsafety
