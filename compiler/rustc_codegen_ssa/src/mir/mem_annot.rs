//! M5r R1 (RELAYER-DESIGN.md): target-neutral memory annotations emitted by codegen.
//!
//! CHERI research prototype on this fork (see AGENTS.md). Not for upstream.
//!
//! rustc only *passes information* to LLVM here; it makes no CHERI decision (no
//! `csetbounds`, no narrow skipping, no check elision). The late CHERI passes in LLVM
//! read these markers and decide (R2/R3). Emitted markers:
//! - `"mem.check"(base, len_elems, elem_size, site, kind)` operand bundle on the
//!   `panic_bounds_check` call of every `Assert(BoundsCheck)`, with `!mem.guard !{site}`
//!   on the index GEP of the access the MIR analysis matched (`find_access`), and a
//!   `"mem.alloc_inbounds"(base)` fact (in the panic block) when the base is proved
//!   allocation-bounded. Unmatched checks carry a null base and `elem_size = 0`.
//! - `%q = llvm.mem.claim(p, bytes, flags)` at the former M3.x narrow points
//!   (export entry, untrusted call returns, `&*raw`, transmute raw->ref, memcpy/memset
//!   operands, the library `cheri_contract_narrow` intrinsic).
//! - `"mem.free"(p, i64 info)` operand bundle on deallocator calls (`#[rustc_deallocator]`);
//!   RC-63: `info` = status proved, origin `type` (`MEM_FACT_PROVED_TYPE`).
//! - `!mem.last_use !{loan}` on the last use of simple loans (see `find_last_uses`);
//!   RC-63: with `!mem.status !{i64 info}` (proved, origin `type`) on the same carrier, as
//!   on `!mem.loan` stores.
//! - `call void @llvm.mem.fact() [ "mem.loan_into"(ptr owner_ptr_field, ptr loan_val, i64 id) ]`
//!   after a call that may have stored loan `id` into a local `Vec`/`Box` (M7.1b). The
//!   late pass re-reads the header and nulls only slots equal to `loan_val`. Same-value
//!   collisions (another longer loan of the same place, or an unknown reference, in that
//!   owner) emit nothing.
//! - `call void @llvm.mem.fact() [ "mem.move"(ptr, i64 info) ]` after a move of `Box` or
//!   `Vec` (or `Option` of those) out of a local memory place (M7.1a). The operand is the
//!   source slot; RC-63: `info` as for `"mem.free"`. A scalar load records a read. A
//!   memory operand records the slot and does not emit yet. Each later full-size copy
//!   into a different pointer, or
//!   a by-value call that is handed the slot, moves the single fact to after that
//!   read. A partial copy retires the slot with no fact. `-Zcheri-annotate` on a
//!   CHERI target gates it, the same as the loan facts.
//!
//! - `call void @llvm.mem.fact() [ "mem.store_into"(ptr dest, ptr cap) ]` after a
//!   store of a capability into a nameable local destination (M7.1d B2a): a
//!   `ptr::read` dest, a `ptr::write` into a local, or a field of a live local
//!   struct. The late CHERI pass may null `dest` at the source `mem.free` if
//!   it still holds `cap`. `Box::leak` destinations are not emitted. Gated by
//!   `-Zcheri-annotate` and `-Zcheri-store-into` (default on; `no` is
//!   byte-identical to f88cb241).
//! - B2b-2 also emits `mem.store_into` after `ptr::write_volatile` when the
//!   destination is a rustc-named static DefId (or a field of one). Locals
//!   (official trackb u0) are not facted. `extern "C"` bodies and TLS are
//!   excluded, so FFI_SLOT is not a dest. The late CHERI pass decides
//!   whether a ready global dest is wiped (B2b-1).
//! - `call void @llvm.mem.fact() [ "mem.store_into_slot"(ptr base, i64 off, ptr cap) ]`
//!   after a store into an indexed / GEP slot (M7.1d B2c): a `ptr::write` through
//!   `as_mut_ptr().add(i)`, `get_unchecked_mut`, or a field of a container
//!   element. B2c-3a also emits this after a user-crate `Vec::push` / `push_mut`
//!   / `extend*` call (post-grow buffer, offset `(len-1)*stride` or the
//!   extended range) and after an IndexMut-style `v[i] = cap` into a nameable
//!   local `Vec`. `off` is a byte offset (constant or SSA). The dest GEP is
//!   not a fact operand. The late pass rematerialises `GEP(base, off)` at the
//!   source free if both are ready and the buffer has not been reallocated
//!   *after* the fact. Facts are never emitted in core/alloc or in non-local
//!   monomorphized functions.
//!
//! - `"mem.own"="k=borrow,..."` / `"mem.own"="k=retain,..."` parameter
//!   attributes (RC-63, temporal ABI t0.2 3.1; were `"mem.ffi_borrow"` /
//!   `"mem.ffi_retain"`) on data-capability arguments of `extern "C"` calls
//!   (M7.1d B3a). rustc decides borrow vs retain; the late CHERI pass drops
//!   Global (`candperm` of `~CHERI_PERM_GLOBAL`) on borrow arguments only.
//!   Status: a reference passed by default is a proved borrow (`org=type`),
//!   a raw pointer passed by default an assumed one; `into_raw` makes a
//!   proved retain; the attribute overrides are assumed (`org=src`).
//!   Default is borrow. Retain is automatic at `into_raw` and is implied
//!   by skipping allocator lang items and the memcpy family. Overrides:
//!   `#[cheri::ffi_retain]` / `#[cheri::ffi_borrow]` on the extern fn or
//!   its extern block. Function-pointer arguments are not marked. Same-DSO
//!   `no_mangle extern "C"` is treated as a C boundary. Gated by
//!   `-Zcheri-annotate` and `-Zcheri-ffi-narrow` (default on; `no` emits
//!   nothing). The B2a r3 emit filter applies (no facts in core/alloc,
//!   non-local monomorphized fns, or fmt/unwind/panic_impl).
//!
//! - [LLM-generated] `"mem.own"` return attribute on an `extern "C"` call
//!   that returns a data pointer (a thin pointer or reference, not a
//!   function pointer). By default it is `"k=borrowed,st=assumed"`: Rust
//!   does not claim ownership of the result. `#[cheri::ffi_ret_own]` on the
//!   extern fn or its extern block says Rust takes ownership of the result
//!   and emits `"k=own,st=assumed,org=src"`. Both are assumed source-level
//!   claims; the link check and the temporal checker compare them with the
//!   C definition's inferred return fact, and ownership of the result comes
//!   from the C definition's proved `k=own` fact. Same gates as the
//!   argument facts above.
//!
//! - `call void @llvm.mem.fact() [ "mem.wipe_cap_words"(ptr, i64 len) ]`
//!   immediately before the T-aware RawVec / Box / Rc-Arc final dealloc
//!   call (M7.2a-w1), after element drop, with `len` equal to the returned
//!   Layout / capacity in bytes. rustc emits only when a recursive
//!   monomorphized typic walk (`ty_may_contain_caps`) says the element /
//!   pointee may contain capabilities. Cap-free buffers (`Vec<u8>`,
//!   `String` body) get no fact. This one fact is allowed in alloc and in
//!   non-local monomorphs of those drop/dealloc functions; general
//!   store_into in core/alloc stays filtered. Gated by `-Zcheri-annotate`
//!   and `-Zcheri-wipe-cap-words` (default on; `no` emits nothing). The
//!   late CHERI pass lowers the fact to an outlined non-volatile helper
//!   of ready-address csc-null stores. No memcpy hook, no grow/shrink
//!   relocate (w2), no allocator `free()` wipe fallback. No ra/sp clears.
//!
//! The MIR analysis of `a[i]` sites (`find_access`, `match_index`, the M2 raw-length and
//! trusted-allocation rules) is carried over unchanged from M1/M2 (`local/m5`
//! `cheri_bounds.rs`), except that borrow sites are always matched (flagged in `kind`).

use rustc_abi::{Align, CanonAbi};
use rustc_data_structures::fx::{FxHashMap, FxHashSet};
use rustc_hir::def::DefKind;
use rustc_index::IndexVec;
use rustc_middle::middle::codegen_fn_attrs::CodegenFnAttrFlags;
use rustc_middle::mir::visit::{PlaceContext, Visitor};
use rustc_middle::mir::{self, AssertKind, BasicBlock, Operand, PlaceElem, Rvalue, StatementKind};
use rustc_middle::ty::consts::ConstExt;
use rustc_middle::ty::layout::{HasTyCtxt, HasTypingEnv, LayoutOf};
use rustc_middle::ty::{self, Instance, Ty, TyCtxt, TypeVisitableExt};
use rustc_span::def_id::DefId;
use rustc_span::{sym, Symbol};
use rustc_target::callconv::{ArgAttribute, FnAbi, PassMode};

use super::operand::{OperandRef, OperandValue};
use super::{FunctionCx, LocalRef};
use crate::traits::*;

// Claim flags (llvm/IR/MemAnnot.h `ClaimKind` / `ClaimFlags`).
/// [LLM-generated] R5 (D35): bit 63 marked a loan start in the R5 `LoanEnd` encoding. Since
/// R6 (D43) loan starts are `NonDivergingIntrinsic::LoanStart` statements and the bit only
/// exists in the borrowck side table; R7 (D56): kept here only to mask ids defensively.
pub(crate) const CHERI_LOAN_START: u64 = 1 << 63;
pub(crate) const CK_REF: u64 = 0;
pub(crate) const CK_SLICE: u64 = 1;
pub(crate) const CK_RAW_REF: u64 = 5;
pub(crate) const CK_TRANSMUTE: u64 = 6;
pub(crate) const CK_MEM_OP: u64 = 7;
pub(crate) const CK_RET: u64 = 8;
pub(crate) const CK_PARAM: u64 = 9;
pub(crate) const CF_UNTRUSTED: u64 = 1 << 8;
pub(crate) const CF_NULLABLE: u64 = 1 << 9;
/// R1 addition: the claimed pointer comes from a verified producer (M3.4 inlined
/// `Vec`/`Box` `Global` scope); the late pass may discharge the claim.
pub(crate) const CF_VERIFIED: u64 = 1 << 10;
/// [LLM-generated] Init ABI i0.1 3.1 (`CF_Init`): the claimed bytes are claimed to hold an
/// initialised value of the claimed type. Only with `CF_UNTRUSTED`, only for types with a
/// non-null pointer (`init_needs_tags`); the late stage tag-checks the claim-derived
/// non-null capability loads (CheriSpecLowering, `-cheri-init-claim-check`).
/// [LLM-generated] `CF_CheckOnly` (MemAnnot.h): checked, never narrowed.
pub(crate) const CF_CHECK_ONLY: u64 = 1 << 11;
pub(crate) const CF_INIT: u64 = 1 << 12;
/// [LLM-generated] RC-63: info word of a `"mem.free"` / `"mem.move"` fact rustc proves
/// from the Rust types: status proved (bits 24..25 = 1), origin `type` (bits 10..12 = 4).
/// Same layout as LLVM's `memannot::FactInfoBits` (not the claim flags above).
pub(crate) const MEM_FACT_PROVED_TYPE: u64 = (1 << 24) | (4 << 10);

// Check kinds (`CheckKind`), plus the R1 borrow flag.
const CHK_INDEX: u64 = 0;
/// [LLM-generated] Range-slice bounds check (`slice_index_fail` / `slice_*_index_len_fail`).
const CHK_RANGE_END: u64 = 2;
const CHK_RAW_CHECKED: u64 = 5;
/// R1 addition: the guarded operation is a borrow `&a[i]` (not an access), so the check
/// cannot be replaced by a hardware fault at the access.
const CHKF_BORROW: u64 = 1 << 8;

/// One eligible `a[i]` site, found on the MIR before codegen.
#[derive(Copy, Clone, Debug)]
pub(crate) struct CheriIndexSite<'tcx> {
    /// The block holding the access (the `Assert`'s only successor).
    pub target: BasicBlock,
    /// Index of the accessing statement in `target`.
    pub stmt: usize,
    /// The accessed place (it may continue past the index, e.g. `(*s)[i].0`).
    pub place: mir::Place<'tcx>,
    /// Position of the `Index`/`ConstantIndex` projection in `place.projection`.
    pub index_pos: usize,
    /// M2: the base is a raw fat pointer `(*r)[i]` whose metadata is SSA-equal to the
    /// check's `len` (the RefProp case).
    pub raw_checked: bool,
    /// M2: the base capability is allocation-bounded (reference/array, not derived from
    /// a raw pointer in this body).
    pub alloc_inbounds: bool,
    /// The access is a borrow `&a[i]` / `&raw a[i]`.
    pub borrow: bool,
    /// [LLM-generated] When `place.local` is a copy of a pre-existing slice
    /// reference assigned in `target` before the access (e.g. `_t = copy ((*_p).0);
    /// (*_t)[i]`), this holds the source place `(*_p).0` so `mem_check_marker` can
    /// codegen the base pointer from the panic block without touching the pending local.
    pub base_place: Option<mir::Place<'tcx>>,
}

/// [LLM-generated] One range-slice panic call site (`slice_index_fail` et al.),
/// found on the MIR before codegen so `mem_prepare_call` can attach `"mem.check"`.
#[derive(Copy, Clone, Debug)]
pub(crate) struct CheriRangeSite<'tcx> {
    /// Slice or array reference place whose base pointer is being range-indexed.
    pub base_place: Option<mir::Place<'tcx>>,
    /// Element type of the slice/array (for `elem_size`).
    pub elem_ty: Option<Ty<'tcx>>,
    /// Index of the `len` argument in the panic call's argument list.
    pub len_arg_idx: usize,
    /// Base capability is allocation-bounded (`mem.alloc_inbounds`).
    pub alloc_inbounds: bool,
}

/// The `!mem.guard` to put on the index GEP of a site's access statement.
#[derive(Copy, Clone, Debug)]
pub(crate) struct MemGuard<'tcx> {
    pub site: CheriIndexSite<'tcx>,
    pub id: u64,
    pub used: bool,
}

/// Where a loan's last use is: a statement, or the block's terminator (a call).
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) enum UseAt {
    Stmt(usize),
    Term,
}

/// Simple-case loan last uses of a body (see `find_last_uses`).
#[derive(Default, Debug)]
pub(crate) struct LastUses {
    /// (block, position) -> [(reference local, loan id)].
    pub at: FxHashMap<(BasicBlock, UseAt), Vec<(mir::Local, u64)>>,
    pub loans_total: u32,
    pub loans_eligible: u32,
}

/// Static view of whether `len` bytes are exactly representable from the base
/// (census output only; R1 makes no decision from it).
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum Exactness {
    /// Exact for this base: `csetboundsexact` keeps the tag.
    Always,
    /// The length itself is not representable; no base makes it exact.
    Never,
    /// Depends on the run-time base (or length).
    Dynamic,
}

/// RV64 ISAv9 (MW=14) alignment mask, as in LLVM's `RV64YCapabilityFormat::getAlignmentMaskImpl`.
fn rv64_llvm_mask(len: u64) -> u64 {
    if len == 0 {
        return !0;
    }
    let slice = len >> 13;
    let e = if slice != 0 { 64 - slice.leading_zeros() } else { 0 };
    let ie = e != 0 || (len >> 12) & 1 != 0;
    let ep = if ie { e + 3 } else { 0 };
    !0u64 << ep
}

/// Hardware-correct RV64 alignment mask. LLVM's mask is one bit too weak just below each
/// power of two from 8 KiB (probe P1/host check: `0x1ff9` needs 16 bytes, LLVM says 8);
/// applying it again to the padded length matches cc128 on every length in `[1, 2^28)`.
fn rv64_alignment_mask(len: u64) -> u64 {
    let m = rv64_llvm_mask(len);
    let padded = len.wrapping_add(!m) & m;
    rv64_llvm_mask(padded)
}

fn static_exactness(pointer_bits: u64, bytes: u64, base_align: Align) -> Exactness {
    match pointer_bits {
        64 => {
            // Confirmed on QEMU-CHERI and Toooba: any base and any length <= 4095 is exact.
            if bytes <= 4095 {
                return Exactness::Always;
            }
            let mask = rv64_alignment_mask(bytes);
            if bytes & !mask != 0 {
                Exactness::Never
            } else if base_align.bytes() >= (!mask).wrapping_add(1) {
                Exactness::Always
            } else {
                Exactness::Dynamic
            }
        }
        // CHERIoT: exact for any base up to 511 bytes; above that leave it to the tag test.
        _ => {
            if bytes <= 511 {
                Exactness::Always
            } else {
                Exactness::Dynamic
            }
        }
    }
}


impl<'a, 'tcx, Bx: BuilderMethods<'a, 'tcx>> FunctionCx<'a, 'tcx, Bx> {
    /// Whether to emit the M5r markers (`-Zcheri-annotate`, CHERI targets only).
    pub(crate) fn mem_annotate(&self) -> bool {
        let sess = self.cx.tcx().sess;
        sess.target.is_like_cheri && sess.opts.unstable_opts.cheri_annotate
    }

    /// Whether to emit conversion claims (`-Zcheri-contract-narrow`, now emission-only).
    pub(crate) fn mem_claims(&self) -> bool {
        self.mem_annotate() && self.cx.tcx().sess.opts.unstable_opts.cheri_contract_narrow
    }

    /// A module-unique id: a hash of this instance's symbol in the high bits, `n` low.
    fn mem_id(&self, n: usize) -> u64 {
        use std::hash::{Hash, Hasher};
        let tcx = self.cx.tcx();
        let mut h = rustc_data_structures::fx::FxHasher::default();
        tcx.symbol_name(self.instance).name.hash(&mut h);
        ((h.finish() & 0x7_ffff_ffff) << 24) | (n as u64 & 0xff_ffff)
    }

    /// The claim size of a reference to `pointee`, given its pointer operand value:
    /// `Some((bytes, kind))`, or `None` (ZST, `dyn`, unknown metadata shape).
    fn mem_claim_bytes(
        &self,
        bx: &mut Bx,
        pointee: Ty<'tcx>,
        val: OperandValue<Bx::Value>,
    ) -> Option<(Bx::Value, u64)> {
        let tcx = self.cx.tcx();
        if pointee.is_sized(tcx, bx.typing_env()) {
            let n = bx.layout_of(pointee).size.bytes();
            if n == 0 {
                return None;
            }
            return Some((bx.const_usize(n), CK_REF));
        }
        let OperandValue::Pair(_, meta) = val else { return None };
        match *pointee.kind() {
            ty::Slice(elem) => {
                let es = bx.layout_of(elem).size.bytes();
                if es == 0 {
                    return None;
                }
                let esv = bx.const_usize(es);
                Some((if es == 1 { meta } else { bx.unchecked_umul(meta, esv) }, CK_SLICE))
            }
            ty::Str => Some((meta, CK_SLICE + 1)),
            _ => None,
        }
    }

    /// Claim the data pointer of `val` (immediate or pair) for `bytes`.
    fn mem_claim_val(
        &self,
        bx: &mut Bx,
        val: OperandValue<Bx::Value>,
        bytes: Bx::Value,
        flags: u64,
    ) -> OperandValue<Bx::Value> {
        match val {
            OperandValue::Immediate(p) => OperandValue::Immediate(bx.mem_claim(p, bytes, flags)),
            OperandValue::Pair(p, m) => OperandValue::Pair(bx.mem_claim(p, bytes, flags), m),
            other => other,
        }
    }

    /// M3.0 export trust, now a claim: a definition with a non-Rust ABI can be called from
    /// C with a capability wider than the referent, so each `&T`/`&mut T`/`&[T]`/`&str`/
    /// `Box<T>`/`Option<&T>`/`Option<Box<T>>` parameter gets an untrusted entry claim
    /// (`CK_Param | CF_Untrusted [| CF_Nullable]`). The late pass decides whether to narrow.
    /// R2: a parameter living in memory is reloaded, claimed and stored back.
    pub(super) fn mem_export_entry_claims(
        &mut self,
        bx: &mut Bx,
        args: &mut [LocalRef<'tcx, Bx::Value>],
    ) {
        let tcx = self.cx.tcx();
        let rustic = self.fn_abi.conv.is_rustic_abi();
        // [LLM-generated] Only emit the rustic-ABI slice-param claim on
        // non-exported (internal) functions, where DAE could otherwise drop an
        // unused slice-length arg and shift "mem.span" indices.
        let rustic_internal = rustic
            && self.instance.def_id().as_local().is_some_and(|ldid| {
                !tcx.effective_visibilities(()).is_exported(ldid)
                    && !tcx.codegen_fn_attrs(self.instance.def_id())
                        .flags
                        .contains(CodegenFnAttrFlags::NO_MANGLE)
            });
        if rustic {
            if !self.mem_claims() || !rustic_internal {
                return;
            }
        } else if !self.mem_annotate()
            || !tcx.sess.opts.unstable_opts.cheri_export_entry_bounds
        {
            return;
        }
        let mir = self.mir;
        for (i, local) in mir.args_iter().enumerate() {
            let Some(lref) = args.get_mut(i) else { break };
            let ty = self.monomorphize(mir.local_decls[local].ty);
            let (pointee, nullable) = match *ty.kind() {
                // [LLM-generated] On rustic-ABI functions, claim slice/str ref
                // parameters so the length argument stays live across DAE (and
                // LLVM narrows unless every caller is known to already narrow).
                ty::Ref(_, pointee, _) if rustic => {
                    if matches!(pointee.kind(), ty::Slice(_) | ty::Str) {
                        (pointee, false)
                    } else {
                        continue;
                    }
                }
                _ if rustic => continue,
                ty::Ref(_, pointee, _) => (pointee, false),
                _ if ty.is_box_global(tcx) => (ty.expect_boxed_ty(), false),
                ty::Adt(adt, gargs)
                    if tcx.is_diagnostic_item(rustc_span::sym::Option, adt.did()) =>
                {
                    let inner = gargs.type_at(0);
                    match *inner.kind() {
                        ty::Ref(_, p, _) => (p, true),
                        _ if inner.is_box_global(tcx) => (inner.expect_boxed_ty(), true),
                        _ => continue,
                    }
                }
                _ => continue,
            };
            let flags = CK_PARAM | CF_UNTRUSTED | if nullable { CF_NULLABLE } else { 0 };
            match lref {
                LocalRef::Operand(op) => {
                    let Some((bytes, _)) = self.mem_claim_bytes(bx, pointee, op.val) else {
                        continue;
                    };
                    let v = self.mem_claim_val(bx, op.val, bytes, flags);
                    *op = OperandRef { val: v, layout: op.layout, move_annotation: None };
                }
                // M5r R2 [LLM-generated]: a parameter living in memory (passed indirectly,
                // or address-taken): reload, claim, store back. With the claim stripped the
                // store of the reloaded value is a no-op that EarlyCSE/DSE remove.
                LocalRef::Place(place) if place.layout.is_sized() => {
                    let place = *place;
                    let op = bx.load_operand(place);
                    let Some((bytes, _)) = self.mem_claim_bytes(bx, pointee, op.val) else {
                        continue;
                    };
                    let v = self.mem_claim_val(bx, op.val, bytes, flags);
                    OperandRef { val: v, layout: op.layout, move_annotation: None }
                        .val
                        .store(bx, place);
                }
                _ => continue,
            }
        }
    }

    /// M3.3/M4.0 untrusted call return, now a claim (`CK_Ret | CF_Untrusted`): a typed
    /// `&T`/`Box<T>`/`Option<&T>`/`Option<Box<T>>` returned by a foreign or non-Rust-ABI
    /// callee.
    pub(crate) fn mem_call_return_claim(
        &self,
        bx: &mut Bx,
        llret: Bx::Value,
        fn_abi: &FnAbi<'tcx, Ty<'tcx>>,
        instance: Option<ty::Instance<'tcx>>,
    ) -> Bx::Value {
        let tcx = self.cx.tcx();
        if !self.mem_claims() {
            return llret;
        }
        let untrusted = match instance {
            Some(inst) => tcx.is_foreign_item(inst.def_id()) || !fn_abi.conv.is_rustic_abi(),
            None => true,
        };
        if !untrusted {
            return llret;
        }
        let ret_ty = fn_abi.ret.layout.ty;
        let (pointee, nullable) = if ret_ty.is_box_global(tcx) {
            (ret_ty.expect_boxed_ty(), false)
        } else if let ty::Ref(_, p, _) = *ret_ty.kind() {
            (p, false)
        } else if let ty::Adt(adt, gargs) = *ret_ty.kind()
            && tcx.is_diagnostic_item(rustc_span::sym::Option, adt.did())
        {
            let inner = gargs.type_at(0);
            match *inner.kind() {
                ty::Ref(_, p, _) => (p, true),
                _ if inner.is_box_global(tcx) => (inner.expect_boxed_ty(), true),
                _ => return llret,
            }
        } else {
            return llret;
        };
        if !pointee.is_sized(tcx, bx.typing_env())
            || bx.cx().type_kind(bx.cx().val_ty(llret)) != crate::common::TypeKind::Pointer
        {
            return llret;
        }
        let n = bx.layout_of(pointee).size.bytes();
        if n == 0 {
            return llret;
        }
        let flags = CK_RET | CF_UNTRUSTED | if nullable { CF_NULLABLE } else { 0 };
        bx.mem_claim(llret, bx.const_usize(n), flags)
    }

    /// M3.3 `&*raw` / `&mut *raw`, now a claim (`CK_RawRef | CF_Untrusted`, plus
    /// `CF_Verified` inside a verified producer scope).
    pub(crate) fn mem_raw_ref_claim(
        &mut self,
        bx: &mut Bx,
        place: mir::Place<'tcx>,
        op: OperandRef<'tcx, Bx::Value>,
    ) -> OperandRef<'tcx, Bx::Value> {
        if !self.mem_claims() {
            return op;
        }
        let local_ty = self.monomorphize(self.mir.local_decls[place.local].ty);
        if place.projection.len() != 1
            || !matches!(place.projection[0], PlaceElem::Deref)
            || !matches!(local_ty.kind(), ty::RawPtr(..))
        {
            return op;
        }
        let pointee = local_ty.builtin_deref(true).unwrap();
        let Some((bytes, _)) = self.mem_claim_bytes(bx, pointee, op.val) else { return op };
        let verified = self.cheri_verified_producer(self.current_source_scope.get());
        // [LLM-generated] Init ABI i0.1 4: a shared `&*raw` (the `[MaybeUninit<T>; N]` to
        // `&[T; N]` buffer cast) or the `&mut *raw` of `ptr::drop_in_place` (dropping reads
        // the value; drop glue itself takes `&mut T`) claims the pointee initialised. Not a
        // plain `&mut *raw`: it may be the way the storage gets written.
        let shared = matches!(op.layout.ty.kind(), ty::Ref(..)) && !op.layout.ty.is_mutable_ptr();
        let in_drop = self.in_diagnostic_scope(self.current_source_scope.get(), "ptr_drop_in_place");
        let init = (shared || in_drop) && self.init_needs_tags(pointee);
        let flags = CK_RAW_REF
            | CF_UNTRUSTED
            | if verified { CF_VERIFIED } else { 0 }
            | if init { CF_INIT } else { 0 };
        let val = self.mem_claim_val(bx, op.val, bytes, flags);
        OperandRef { val, layout: op.layout, move_annotation: None }
    }

    /// [LLM-generated] Subobject claim for `&place` / `&mut place` / `&raw place`
    /// when `place.projection` narrows to a strictly smaller field or subslice
    /// (e.g. `&mut s.hdr`, `&o.inner.x`, slice-pattern subslices). Emits
    /// `llvm.mem.claim` without `CF_VERIFIED` so CHERI narrows the capability to
    /// the subobject extent even when the outer container is allocation-bounded.
    pub(crate) fn mem_subobject_claim(
        &mut self,
        bx: &mut Bx,
        place: mir::Place<'tcx>,
        op: OperandRef<'tcx, Bx::Value>,
    ) -> OperandRef<'tcx, Bx::Value> {
        if !self.mem_claims() || place.projection.is_empty() {
            return op;
        }
        let tcx = self.cx.tcx();
        let local_ty = self.monomorphize(self.mir.local_decls[place.local].ty);
        let mut cur = mir::PlaceTy::from_ty(local_ty);
        let mut narrowed_subobj = false;
        for elem in place.projection {
            let next = cur.projection_ty(tcx, elem);
            match elem {
                PlaceElem::Subslice { .. } => {
                    narrowed_subobj = true;
                }
                PlaceElem::Field(..) => {
                    let cur_ty = self.monomorphize(cur.ty);
                    let next_ty = self.monomorphize(next.ty);
                    if !cur_ty.is_sized(tcx, bx.typing_env())
                        || !next_ty.is_sized(tcx, bx.typing_env())
                    {
                        narrowed_subobj = true;
                    } else if bx.layout_of(next_ty).size < bx.layout_of(cur_ty).size {
                        narrowed_subobj = true;
                    }
                }
                _ => {}
            }
            cur = next;
        }
        if !narrowed_subobj {
            return op;
        }
        let Some(pointee) = op.layout.ty.builtin_deref(true) else {
            return op;
        };
        let Some((bytes, _)) = self.mem_claim_bytes(bx, pointee, op.val) else {
            return op;
        };
        let flags = CK_RAW_REF | CF_UNTRUSTED;
        let val = self.mem_claim_val(bx, op.val, bytes, flags);
        OperandRef { val, layout: op.layout, move_annotation: None }
    }

    /// [LLM-generated] Subslice claim on `AggregateKind::RawPtr` constructing a
    /// slice or `str` fat pointer (the common MIR point for safe range indexing,
    /// `split_at[_mut]`, `chunks*`, and `slice_from_raw_parts[_mut]` that
    /// survives inlining and MIR RefProp). Emits `llvm.mem.claim` without
    /// `CF_VERIFIED` so subslices are narrowed to their exact byte extent.
    pub(crate) fn mem_raw_slice_claim(
        &mut self,
        bx: &mut Bx,
        pointee_ty: Ty<'tcx>,
        op: OperandRef<'tcx, Bx::Value>,
    ) -> OperandRef<'tcx, Bx::Value> {
        if !self.mem_claims() {
            return op;
        }
        let pointee = self.monomorphize(pointee_ty);
        if !matches!(pointee.kind(), ty::Slice(_) | ty::Str) {
            return op;
        }
        let Some((bytes, _)) = self.mem_claim_bytes(bx, pointee, op.val) else {
            return op;
        };
        let flags = CK_RAW_REF | CF_UNTRUSTED;
        let val = self.mem_claim_val(bx, op.val, bytes, flags);
        OperandRef { val, layout: op.layout, move_annotation: None }
    }

    /// M3.6 transmute raw/NonNull -> `&T`/`&[T]`/`Box<T>`, now a claim (`CK_Transmute`).
    pub(crate) fn mem_transmute_claim(
        &mut self,
        bx: &mut Bx,
        src_ty: Ty<'tcx>,
        op: OperandRef<'tcx, Bx::Value>,
    ) -> OperandRef<'tcx, Bx::Value> {
        let tcx = self.cx.tcx();
        if !self.mem_claims() {
            return op;
        }
        let src_ty = src_ty.peel_refs();
        // [LLM-generated] Init ABI i0.1 4: `Box::<MaybeUninit<T>>::assume_init` is a transmute
        // `Box<MaybeUninit<T>>` -> `Box<T>`: a check-only init claim on the box pointer.
        if let Some(t) = self.box_assume_init_target(src_ty, op.layout.ty)
            && self.init_needs_tags(t)
        {
            let Some((bytes, _)) = self.mem_claim_bytes(bx, t, op.val) else { return op };
            let flags = CK_TRANSMUTE | CF_UNTRUSTED | CF_CHECK_ONLY | CF_INIT;
            let val = self.mem_claim_val(bx, op.val, bytes, flags);
            return OperandRef { val, layout: op.layout, move_annotation: None };
        }
        let src_ok = match *src_ty.kind() {
            ty::RawPtr(..) => true,
            ty::Adt(adt, _) => {
                tcx.is_lang_item(adt.did(), rustc_hir::attrs::lang_items::LangItem::NonNull)
            }
            _ => false,
        };
        if !src_ok {
            return op;
        }
        let pointee = match *op.layout.ty.kind() {
            ty::Ref(_, p, _) => p,
            ty::Adt(adt, args) if adt.is_box() => args.type_at(0),
            _ => return op,
        };
        let Some((bytes, _)) = self.mem_claim_bytes(bx, pointee, op.val) else { return op };
        let verified = self.cheri_verified_producer(self.current_source_scope.get());
        let flags = CK_TRANSMUTE | CF_UNTRUSTED | if verified { CF_VERIFIED } else { 0 };
        let val = self.mem_claim_val(bx, op.val, bytes, flags);
        OperandRef { val, layout: op.layout, move_annotation: None }
    }

    /// The library `cheri_contract_narrow(data, len)` intrinsic (from_raw_parts,
    /// Box::from_raw, ptr::read/write, ...), now a claim. The intrinsic keeps its name in
    /// R1 (renaming it is deferred).
    pub(crate) fn mem_contract_claim(
        &self,
        bx: &mut Bx,
        val: OperandValue<Bx::Value>,
        len: Bx::Value,
        scope: mir::SourceScope,
        pointee: Ty<'tcx>,
    ) -> OperandValue<Bx::Value> {
        if !self.mem_claims() {
            return val;
        }
        let kind = if matches!(val, OperandValue::Pair(..)) { CK_SLICE } else { CK_REF };
        let verified = self.cheri_verified_producer(scope);
        // [LLM-generated] Init ABI i0.1 4: the contract claim inside `ptr::read` (and so
        // `MaybeUninit::assume_init_read`, which reads through it) claims `*src` initialised.
        let init = self.in_diagnostic_scope(scope, "ptr_read") && self.init_needs_tags(pointee);
        let flags = kind
            | CF_UNTRUSTED
            | if verified { CF_VERIFIED } else { 0 }
            | if init { CF_INIT } else { 0 };
        self.mem_claim_val(bx, val, len, flags)
    }

    /// [LLM-generated] Init ABI i0.1 3.3: does a value of `ty` hold a capability that must be
    /// tagged when it is initialised (a reference, `Box`, `NonNull` or fn pointer, directly or
    /// in a struct, tuple, array or slice element)? Raw pointers, unions and enums (`Option<Box<T>>`
    /// may be null) do not count.
    pub(crate) fn init_needs_tags(&self, ty: Ty<'tcx>) -> bool {
        self.init_needs_tags_at(ty, 0)
    }

    fn init_needs_tags_at(&self, ty: Ty<'tcx>, depth: u32) -> bool {
        let tcx = self.cx.tcx();
        if depth > 8 {
            return false;
        }
        match *ty.kind() {
            ty::Ref(..) | ty::FnPtr(..) => true,
            ty::Array(e, _) | ty::Slice(e) => self.init_needs_tags_at(e, depth + 1),
            ty::Tuple(ts) => ts.iter().any(|t| self.init_needs_tags_at(t, depth + 1)),
            ty::Adt(adt, args) => {
                if adt.is_box()
                    || tcx.is_lang_item(adt.did(), rustc_hir::attrs::lang_items::LangItem::NonNull)
                {
                    return true;
                }
                if !adt.is_struct() {
                    return false;
                }
                adt.non_enum_variant().fields.iter().any(|f| {
                    let fty = tcx.normalize_erasing_regions(
                        ty::TypingEnv::fully_monomorphized(),
                        f.ty(tcx, args),
                    );
                    self.init_needs_tags_at(fty, depth + 1)
                })
            }
            _ => false,
        }
    }

    /// `Some(T)` if `src` points to a `MaybeUninit<T>` (`Box<MaybeUninit<T>, A>`,
    /// `NonNull<MaybeUninit<T>>` or `*const/*mut MaybeUninit<T>`: MIR may have reduced the
    /// `Box::<MaybeUninit<T>>::assume_init` transmute to its pointer field) and `dst` is
    /// `Box<T, A>`.
    fn box_assume_init_target(&self, src: Ty<'tcx>, dst: Ty<'tcx>) -> Option<Ty<'tcx>> {
        use rustc_hir::attrs::lang_items::LangItem;
        let tcx = self.cx.tcx();
        let ty::Adt(da, dargs) = dst.kind() else { return None };
        if !da.is_box() {
            return None;
        }
        let src_pointee = match *src.kind() {
            ty::RawPtr(p, _) => p,
            ty::Adt(a, args) if a.is_box() || tcx.is_lang_item(a.did(), LangItem::NonNull) => {
                args.type_at(0)
            }
            _ => return None,
        };
        let ty::Adt(mu, muargs) = src_pointee.kind() else { return None };
        if !tcx.is_lang_item(mu.did(), LangItem::MaybeUninit) {
            return None;
        }
        let t = muargs.type_at(0);
        (t == dargs.type_at(0)).then_some(t)
    }

    /// Whether `scope` is (transitively) inside an inlined instance of the diagnostic item
    /// `name`, or this function is that item.
    fn in_diagnostic_scope(&self, scope: mir::SourceScope, name: &str) -> bool {
        let tcx = self.cx.tcx();
        let is = |d| tcx.get_diagnostic_name(d).is_some_and(|n| n.as_str() == name);
        let mut cur = Some(scope);
        while let Some(sc) = cur {
            let data = &self.mir.source_scopes[sc];
            if let Some((inst, _)) = data.inlined
                && is(inst.def_id())
            {
                return true;
            }
            cur = data.inlined_parent_scope;
        }
        is(self.instance.def_id())
    }

    /// The `"mem.check"` marker for the `Assert(BoundsCheck)` terminating `bb`, emitted
    /// in its panic block (cold) and attached to the panic call by `do_call`. Also records
    /// the `!mem.guard` for the matched access.
    pub(crate) fn mem_check_marker(&mut self, bx: &mut Bx, bb: BasicBlock, len: Bx::Value) {
        if !self.mem_annotate() {
            return;
        }
        let id = self.mem_id(bb.index());
        let i64t = bx.cx().type_i64();
        let len = if bx.cx().val_ty(len) == i64t { len } else { bx.intcast(len, i64t, false) };
        let site = self.cheri_sites.get(&bb).copied();
        let (base, esz, kind) = match site {
            Some(site) => {
                let base = if let Some(src) = site.base_place {
                    self.codegen_operand(bx, &mir::Operand::Copy(src)).deref(bx.cx())
                } else {
                    let base_ref = mir::PlaceRef {
                        local: site.place.local,
                        projection: &site.place.projection[..site.index_pos],
                    };
                    self.codegen_place(bx, base_ref)
                };
                let elem = base.layout.field(bx.cx(), 0);
                let p = base.val.llval;
                if site.alloc_inbounds {
                    bx.mem_fact("mem.alloc_inbounds", &[p]);
                }
                let kind = if site.raw_checked { CHK_RAW_CHECKED } else { CHK_INDEX }
                    | if site.borrow { CHKF_BORROW } else { 0 };
                self.mem_guards.insert(site.target, MemGuard { site, id, used: false });
                self.mem_stats.sites_matched += 1;
                (p, elem.size.bytes(), kind)
            }
            None => {
                self.mem_stats.sites_unmatched += 1;
                (bx.cx().const_null(bx.cx().type_ptr()), 0, CHK_INDEX)
            }
        };
        let cx = bx.cx();
        let ops = [base, len, cx.const_u64(esz), cx.const_u64(id), cx.const_u64(kind)];
        self.mem_call_bundle = Some(("mem.check", ops.to_vec()));
    }

    /// Called by `do_call` right before the call/invoke: hand the pending marker bundle
    /// and last-use loans to the builder, and add `"mem.free"` on deallocator calls.
    pub(crate) fn mem_prepare_call(
        &mut self,
        bx: &mut Bx,
        bb: BasicBlock,
        fn_abi: &FnAbi<'tcx, Ty<'tcx>>,
        llargs: &[Bx::Value],
        instance: Option<ty::Instance<'tcx>>,
        call_scope: mir::SourceScope,
    ) {
        if let Some((tag, ops)) = self.mem_call_bundle.take() {
            bx.set_next_call_mem_bundle(tag, &ops);
        } else if self.mem_annotate()
            && let Some(rsite) = self.cheri_range_sites.get(&bb).copied()
            && let Some(&raw_len) = llargs.get(rsite.len_arg_idx)
        {
            // [LLM-generated] Emit "mem.check" on range-slice panic calls
            // (slice_index_fail et al.) with CHK_RANGE_END | CHKF_BORROW.
            let id = self.mem_id(bb.index());
            let i64t = bx.cx().type_i64();
            let len = if bx.cx().val_ty(raw_len) == i64t {
                raw_len
            } else {
                bx.intcast(raw_len, i64t, false)
            };
            let (base, esz) = match (rsite.base_place, rsite.elem_ty) {
                (Some(bp), Some(ety)) => {
                    let b = self.codegen_operand(bx, &mir::Operand::Copy(bp)).deref(bx.cx());
                    let p = b.val.llval;
                    if rsite.alloc_inbounds {
                        bx.mem_fact("mem.alloc_inbounds", &[p]);
                    }
                    let elem = bx.cx().layout_of(ety);
                    (p, elem.size.bytes())
                }
                _ => (bx.cx().const_null(bx.cx().type_ptr()), 0),
            };
            let cx = bx.cx();
            let kind = CHK_RANGE_END | CHKF_BORROW;
            let ops = [base, len, cx.const_u64(esz), cx.const_u64(id), cx.const_u64(kind)];
            bx.set_next_call_mem_bundle("mem.check", &ops);
        } else if self.mem_annotate()
            && let Some(inst) = instance
            && let Some(&p) = llargs.first()
            && self.cx.tcx().codegen_fn_attrs(inst.def_id()).flags.contains(
                rustc_middle::middle::codegen_fn_attrs::CodegenFnAttrFlags::DEALLOCATOR,
            )
        {
            self.mem_stats.frees += 1;
            // RC-63: the info word: a free rustc proves from the Rust types.
            bx.set_next_call_mem_bundle("mem.free", &[p, bx.const_u64(MEM_FACT_PROVED_TYPE)]);
        }
        if let Some(loans) = self.mem_call_last_use.take() {
            self.mem_stats.last_use_calls += 1;
            bx.set_next_call_mem_last_use(&loans);
        }
        // M7.2a-w1: emit mem.wipe_cap_words immediately before the dealloc
        // call (after element drop, in the last-ref / size!=0 branch).
        self.mem_wipe_cap_words_prepare(bx, fn_abi, llargs, instance, call_scope);
    }

    /// M7.1a: a `Box` / `Vec` (or `Option` of those) was just loaded or aliased by
    /// `Operand::Move`. The slot is tracked. A scalar load is one full read. A
    /// memory operand is not consumed until a later full-size copy into a different
    /// pointer, or a by-value call that is handed the slot. Each such read moves
    /// the single fact to immediately after itself, so an earlier copy or an
    /// inlined return cannot leave `mem.move` before a later `memcpy`
    /// (`from_elem`, `CString::spec_new_impl`). A partial copy drops the fact.
    pub(crate) fn mem_note_owner_move(
        &mut self,
        bx: &mut Bx,
        place: mir::PlaceRef<'tcx>,
        val: &OperandRef<'tcx, Bx::Value>,
    ) {
        if !self.mem_annotate() || !self.mem_move_place_precise(place) {
            return;
        }
        let ty = self.monomorphized_place_ty(place);
        if ty.has_param()
            || ty.has_infer()
            || ty.has_placeholders()
            || !self.mem_is_unique_owner(ty)
        {
            return;
        }
        match val.val {
            OperandValue::Immediate(_) | OperandValue::Pair(_, _) => {
                let cg = self.codegen_place(bx, place);
                if cg.layout.is_unsized() || cg.val.llextra.is_some() {
                    return;
                }
                let bytes = cg.layout.size.bytes();
                bx.mem_move_track(cg.val.llval, bytes);
                // The load copied the owner into a register. `const_null` is a
                // destination that is not the slot, so this counts as a full read.
                // A later full `memcpy` of the slot moves the fact to after that copy.
                let elsewhere = bx.const_null(bx.type_ptr());
                bx.mem_move_read(cg.val.llval, elsewhere, Some(bytes));
            }
            OperandValue::Ref(pv) if pv.llextra.is_none() => {
                let bytes = bx.layout_of(ty).size.bytes();
                bx.mem_move_track(pv.llval, bytes);
            }
            OperandValue::Ref(_) | OperandValue::ZeroSized => {}
        }
    }

    /// `memcpy %scratch <- %slot` while passing `%slot` indirectly at `-O0`.
    ///
    /// That copy is `OperandValue::Ref::store_with_flags` → `typed_place_copy`
    /// → `Builder::memcpy`. The memcpy hook only emits when `%slot` is still a
    /// live track and the size operand is a constant wide enough for it. An
    /// `intcast` of the length, or a copy taken because the operand is not
    /// `Operand::Move`, leaves no fact: the hook either never saw the slot or
    /// retired it. This is the copy `eat_vec` actually reads (`move_vec`,
    /// `move_repeat`'s `%c`). Record the source and place the fact immediately
    /// after the store, using the layout size rather than the cast length.
    pub(crate) fn mem_move_after_arg_copy(
        &mut self,
        bx: &mut Bx,
        ty: Ty<'tcx>,
        src: Bx::Value,
        dest: Bx::Value,
    ) {
        if !self.mem_annotate() {
            return;
        }
        let bytes = bx.layout_of(ty).size.bytes();
        if bytes == 0 {
            return;
        }
        if !self.mem_is_unique_owner(ty) {
            // Still relocate a track that was recorded for this pointer.
            bx.mem_move_read(src, dest, Some(bytes));
            return;
        }
        bx.mem_move_track(src, bytes);
        bx.mem_move_read(src, dest, Some(bytes));
    }

    /// The place is a local stack slot, or a constant-offset field of one, or a
    /// dereference of a local pointer. Dynamic indices and subslices are skipped:
    /// the resulting address is not a slot this pass can name precisely.
    fn mem_move_place_precise(&self, place: mir::PlaceRef<'tcx>) -> bool {
        let projections_ok = place.projection.iter().all(|elem| {
            matches!(
                elem,
                mir::ProjectionElem::Field(..)
                    | mir::ProjectionElem::Downcast(..)
                    | mir::ProjectionElem::Deref
                    | mir::ProjectionElem::ConstantIndex { from_end: false, .. }
            )
        });
        if !projections_ok {
            return false;
        }
        match self.locals[place.local] {
            LocalRef::Place(_) => true,
            // An SSA local has no alloca. A leading deref is the pointee slot,
            // which `codegen_place` can name. Any other projection of an SSA
            // local is a register extract, not a memory slot.
            LocalRef::Operand(_) if place.is_indirect_first_projection() => true,
            LocalRef::Operand(_) | LocalRef::PendingOperand | LocalRef::UnsizedPlace(_) => false,
        }
    }

    fn mem_is_box_or_vec(&self, ty: Ty<'tcx>) -> bool {
        if ty.is_box() {
            return true;
        }
        match ty.kind() {
            ty::Adt(def, _) => self.cx.tcx().is_diagnostic_item(rustc_span::sym::Vec, def.did()),
            _ => false,
        }
    }

    /// `Box` and `Vec` are the unique owners whose bit-copy is a move. `Option`
    /// of those is included because the niche is the owner capability itself
    /// (`Option<Box<T>>` in an escaped slot). Copy types and raw pointers are not.
    fn mem_is_unique_owner(&self, ty: Ty<'tcx>) -> bool {
        let tcx = self.cx.tcx();
        if ty.is_raw_ptr() || ty.is_ref() || ty.is_fn_ptr() {
            return false;
        }
        if tcx.type_is_copy_modulo_regions(self.cx.typing_env(), ty) {
            return false;
        }
        if self.mem_is_box_or_vec(ty) {
            return true;
        }
        if let ty::Adt(def, args) = ty.kind()
            && tcx.is_diagnostic_item(rustc_span::sym::Option, def.did())
            && let Some(inner) = args.types().next()
        {
            return self.mem_is_box_or_vec(inner);
        }
        false
    }

    /// `!mem.guard` on the index GEP of the site access being emitted (`codegen_place`).
    pub(crate) fn mem_guard_place(
        &mut self,
        bx: &mut Bx,
        place_ref: mir::PlaceRef<'tcx>,
        pos: usize,
        llval: Bx::Value,
    ) {
        if let Some(g) = self.mem_guard_active.as_mut()
            && g.site.place.as_ref() == place_ref
            && g.site.index_pos == pos
        {
            g.used = true;
            bx.mem_guard(llval, g.id);
        }
    }

    /// M3.3: whether `scope` is (transitively) inside a verified producer of an
    /// allocation-bounded pointer (`Vec::<_, Global>::as_slice` / `as_mut_slice`).
    pub(crate) fn cheri_verified_producer(&self, scope: mir::SourceScope) -> bool {
        self.in_trusted_vec_scope(scope)
    }

    /// M5.0 census (`-Zcheri-check-census`): one stderr line per software check site of this
    /// instance, before LLVM. Format (tab-separated):
    /// `CHERI-CENSUS compiling-crate sym def-crate site kind loc detail`, where `site` is `assert` or `call`.
    pub(crate) fn cheri_check_census(&self) {
        let tcx = self.cx.tcx();
        if !tcx.sess.opts.unstable_opts.cheri_check_census {
            return;
        }
        let sym = tcx.symbol_name(self.instance).name;
        let krate = tcx.crate_name(self.instance.def_id().krate);
        let local = tcx.crate_name(rustc_span::def_id::LOCAL_CRATE);
        let sm = tcx.sess.source_map();
        let loc_of = |si: mir::SourceInfo| {
            // `#[track_caller]` instance whose location comes from its caller: `<caller>`.
            let caller = self.instance.def.requires_caller_location(tcx).then_some(None);
            let Some(span) = self.mir.caller_location_span(si, caller, tcx, Some) else {
                return "<caller>:0:0".to_string();
            };
            let lo = sm.lookup_char_pos(span.lo());
            format!(
                "{}:{}:{}",
                lo.file.name.prefer_remapped_unconditionally(),
                lo.line,
                lo.col_display + 1
            )
        };
        let pointer_bits = tcx.data_layout.address_size().bits();
        let mut out: Vec<String> = Vec::new();
        for (bb, data) in self.mir.basic_blocks.iter_enumerated() {
            let term = data.terminator();
            match &term.kind {
                mir::TerminatorKind::Assert { msg, .. } => {
                    let kind = match &**msg {
                        AssertKind::BoundsCheck { .. } => "bounds".to_string(),
                        AssertKind::Overflow(op, ..) => {
                            if !tcx.sess.overflow_checks() && msg.is_optional_overflow_check() {
                                format!("overflow-off:{op:?}")
                            } else {
                                format!("overflow:{op:?}")
                            }
                        }
                        AssertKind::OverflowNeg(..) => {
                            if !tcx.sess.overflow_checks() {
                                "overflow-off:Neg".to_string()
                            } else {
                                "overflow:Neg".to_string()
                            }
                        }
                        AssertKind::DivisionByZero(..) => "div_zero".to_string(),
                        AssertKind::RemainderByZero(..) => "rem_zero".to_string(),
                        AssertKind::MisalignedPointerDereference { .. } => "misaligned".to_string(),
                        AssertKind::NullPointerDereference => "null_deref".to_string(),
                        other => format!("assert_other:{:?}", std::mem::discriminant(other)),
                    };
                    let detail = if let AssertKind::BoundsCheck { .. } = &**msg {
                        match self.cheri_sites.get(&bb) {
                            None => "unmatched".to_string(),
                            Some(site) => {
                                let base = mir::PlaceRef {
                                    local: site.place.local,
                                    projection: &site.place.projection[..site.index_pos],
                                };
                                let via_deref =
                                    base.projection.iter().any(|e| matches!(e, PlaceElem::Deref));
                                let bty = self.monomorphize(base.ty(self.mir, tcx).ty);
                                let layout = self.cx.layout_of(bty);
                                let (ex, size) = if layout.is_unsized() {
                                    (Exactness::Dynamic, "dyn".to_string())
                                } else {
                                    let n = layout.size.bytes();
                                    (static_exactness(pointer_bits, n, layout.align.abi), n.to_string())
                                };
                                let elem = layout.field(self.cx, 0).size.bytes();
                                rustc_middle::ty::print::with_no_trimmed_paths!(format!(
                                    "matched exact={ex:?} bytes={size} elem={elem} base={} raw_checked={} alloc_inbounds={} ty={}",
                                    if via_deref { "deref" } else { "local" },
                                    site.raw_checked,
                                    site.alloc_inbounds,
                                    bty
                                ))
                            }
                        }
                    } else {
                        String::new()
                    };
                    out.push(format!(
                        "CHERI-CENSUS\t{local}\t{sym}\t{krate}\tassert\t{kind}\t{}\t{detail}",
                        loc_of(term.source_info)
                    ));
                }
                mir::TerminatorKind::Call { func, target, .. } => {
                    let Some((def_id, _)) = func.const_fn_def() else { continue };
                    let path = rustc_middle::ty::print::with_no_trimmed_paths!(tcx.def_path_str(def_id));
                    let last = tcx.item_name(def_id);
                    let chk = matches!(
                        last.as_str(),
                        "index" | "index_mut" | "unwrap" | "expect" | "borrow" | "borrow_mut"
                            | "split_at" | "split_at_mut" | "copy_from_slice" | "clone_from_slice"
                            | "unwrap_unchecked" | "get_unchecked" | "get_unchecked_mut"
                    );
                    if target.is_some() && !chk {
                        continue;
                    }
                    let site = if target.is_none() { "divcall" } else { "chkcall" };
                    out.push(format!(
                        "CHERI-CENSUS\t{local}\t{sym}\t{krate}\tcall\t{site}\t{}\t{path}",
                        loc_of(term.source_info)
                    ));
                }
                _ => {}
            }
        }
        if out.is_empty() {
            return;
        }
        let mut text = out.join("\n");
        text.push('\n');
        // `CHERI_CENSUS_FILE`: append there (cargo hides stderr of dependency builds).
        match std::env::var_os("CHERI_CENSUS_FILE") {
            Some(path) => {
                use std::io::Write;
                let mut f = std::fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(path)
                    .expect("CHERI_CENSUS_FILE");
                f.write_all(text.as_bytes()).expect("CHERI_CENSUS_FILE write");
            }
            None => eprint!("{text}"),
        }
    }

    /// Finds the `a[i]` sites of this body, keyed by the block whose terminator is the check.
    pub(crate) fn find_cheri_index_sites(&self) -> FxHashMap<BasicBlock, CheriIndexSite<'tcx>> {
        let mut sites = FxHashMap::default();
        if !self.mem_annotate() {
            return sites;
        }
        let mir = self.mir;
        let preds = mir.basic_blocks.predecessors();
        let uses = count_uses(mir);
        for (bb, data) in mir.basic_blocks.iter_enumerated() {
            let mir::TerminatorKind::Assert { expected: true, ref msg, target, .. } =
                data.terminator().kind
            else {
                continue;
            };
            let AssertKind::BoundsCheck { ref len, ref index } = **msg else { continue };
            if target == bb || preds[target].len() != 1 {
                continue;
            }
            if let Some(site) = self.find_access(target, len, index, &uses) {
                sites.insert(bb, site);
            }
        }
        sites
    }

    /// [LLM-generated] Find range-slice panic call sites (`slice_index_fail`,
    /// `slice_end_index_len_fail`, `slice_start_index_len_fail`) and trace the
    /// slice or array base place from the dominating `PtrMetadata` or `Unsize`.
    pub(crate) fn find_cheri_range_sites(&self) -> FxHashMap<BasicBlock, CheriRangeSite<'tcx>> {
        let mut sites = FxHashMap::default();
        if !self.mem_annotate() {
            return sites;
        }
        let mir = self.mir;
        let tcx = self.cx.tcx();
        let typing_env = self.cx.typing_env();
        let doms = mir.basic_blocks.dominators();

        let slice_elem = |ty: Ty<'tcx>| -> Option<Ty<'tcx>> {
            let ty = self.monomorphize(ty);
            let inner = match *ty.kind() {
                ty::Ref(_, inner, _) | ty::RawPtr(inner, _) => inner,
                _ => return None,
            };
            match *inner.kind() {
                ty::Slice(elem) => Some(elem),
                _ => None,
            }
        };
        let array_len_elem = |ty: Ty<'tcx>| -> Option<(u64, Ty<'tcx>)> {
            let ty = self.monomorphize(ty);
            let inner = match *ty.kind() {
                ty::Ref(_, inner, _) | ty::RawPtr(inner, _) => inner,
                _ => return None,
            };
            match *inner.kind() {
                ty::Array(elem, len) => {
                    let n = self.monomorphize(len).try_to_target_usize(tcx)?;
                    Some((n, elem))
                }
                _ => None,
            }
        };

        for (bb, data) in mir.basic_blocks.iter_enumerated() {
            let mir::TerminatorKind::Call { ref func, ref args, .. } = data.terminator().kind
            else {
                continue;
            };
            let Some(c) = func.constant() else { continue };
            let ty::FnDef(def_id, _) = *self.monomorphize(c.ty()).kind() else { continue };
            let name = tcx.item_name(def_id);
            let len_arg_idx = match name.as_str() {
                "slice_index_fail" => 2,
                "slice_end_index_len_fail" | "slice_start_index_len_fail" => 1,
                _ => continue,
            };
            let Some(len_arg) = args.get(len_arg_idx) else { continue };

            let mut base_place = None;
            let mut elem_ty = None;

            if let Some(len_local) = len_arg.node.place().and_then(|p| p.as_local()) {
                // Trace `len_local = PtrMetadata(copy/move p)` in `bb` or its dominators.
                let mut cur = Some(bb);
                for _ in 0..6 {
                    let Some(b) = cur else { break };
                    let stmts = &mir[b].statements;
                    let mut hit = None;
                    for (idx, stmt) in stmts.iter().enumerate().rev() {
                        let StatementKind::Assign(a) = &stmt.kind else { continue };
                        if a.0.as_local() != Some(len_local) {
                            continue;
                        }
                        if let Rvalue::UnaryOp(
                            mir::UnOp::PtrMetadata,
                            Operand::Copy(p) | Operand::Move(p),
                        ) = &a.1
                            && !p.projection.iter().any(|e| matches!(e, PlaceElem::Index(_)))
                            && let Some(ety) = slice_elem(p.ty(mir, tcx).ty)
                        {
                            // Ensure `p.local` is not overwritten later in `b`.
                            let overwritten = stmts[idx + 1..].iter().any(|s| {
                                matches!(&s.kind, StatementKind::Assign(x) if x.0.as_local() == Some(p.local))
                            });
                            if !overwritten {
                                hit = Some((*p, ety));
                            }
                        }
                        break;
                    }
                    if let Some((p, ety)) = hit {
                        base_place = Some(p);
                        elem_ty = Some(ety);
                        break;
                    }
                    cur = doms.immediate_dominator(b);
                }
            } else if let Some(n) = len_arg
                .node
                .constant()
                .and_then(|k| self.monomorphize(k.const_).try_eval_target_usize(tcx, typing_env))
            {
                // Constant array length `N`: look for a unique dominating
                // `Unsize` cast from `&[T; N]` / `&mut [T; N]`.
                let mut cur = Some(bb);
                for _ in 0..6 {
                    let Some(b) = cur else { break };
                    let mut hit: Option<(mir::Place<'tcx>, Ty<'tcx>)> = None;
                    let mut ambig = false;
                    for stmt in &mir[b].statements {
                        let StatementKind::Assign(a) = &stmt.kind else { continue };
                        if let Rvalue::Cast(
                            mir::CastKind::PointerCoercion(
                                rustc_middle::ty::adjustment::PointerCoercion::Unsize,
                                _,
                            ),
                            Operand::Copy(arr) | Operand::Move(arr),
                            _,
                        ) = &a.1
                            && !arr.projection.iter().any(|e| matches!(e, PlaceElem::Index(_)))
                            && let Some((arr_n, ety)) = array_len_elem(arr.ty(mir, tcx).ty)
                            && arr_n == n
                        {
                            if hit.is_some_and(|(prev, _)| prev != *arr) {
                                ambig = true;
                            } else {
                                hit = Some((*arr, ety));
                            }
                        }
                    }
                    if !ambig && let Some((arr, ety)) = hit {
                        base_place = Some(arr);
                        elem_ty = Some(ety);
                        break;
                    }
                    cur = doms.immediate_dominator(b);
                }
            }

            let alloc_inbounds = base_place.is_some_and(|p| {
                matches!(self.monomorphize(p.ty(mir, tcx).ty).kind(), ty::Ref(..))
                    && !self.base_from_raw(p.local, 4)
            });
            sites.insert(bb, CheriRangeSite { base_place, elem_ty, len_arg_idx, alloc_inbounds });
        }
        sites
    }

    /// [LLM-generated] Trace a local assigned in `bb` before `before_stmt`
    /// back to a pre-existing source place when it is a simple copy/move
    /// (e.g. `_t = copy ((*_p).0)`), so `mem_check_marker` can codegen the
    /// slice base from the panic block.
    fn resolve_base_in_block(
        &self,
        bb: BasicBlock,
        before_stmt: usize,
        local: mir::Local,
    ) -> Option<mir::Place<'tcx>> {
        let mut src = None;
        for stmt in &self.mir[bb].statements[..before_stmt] {
            let StatementKind::Assign(a) = &stmt.kind else { continue };
            if a.0.as_local() != Some(local) {
                continue;
            }
            let cand = match &a.1 {
                Rvalue::Use(Operand::Copy(p) | Operand::Move(p), _)
                | Rvalue::CopyForDeref(p) => *p,
                _ => return None,
            };
            if src.is_some() {
                return None;
            }
            src = Some(cand);
        }
        let p = src?;
        if self.assigned_in(bb, p.local)
            || p.projection.iter().any(|e| matches!(e, PlaceElem::Index(_)))
        {
            return None;
        }
        Some(p)
    }

    /// [LLM-generated] True when `local` is assigned in `bb` (statement or
    /// call destination). Such a local is still a pending operand while the
    /// panic block of the check is codegen'd, so its place cannot be
    /// codegen'd for a marker there.
    fn assigned_in(&self, bb: BasicBlock, local: mir::Local) -> bool {
        let data = &self.mir[bb];
        let hit = |p: &mir::Place<'tcx>| p.as_local() == Some(local);
        data.statements.iter().any(|s| match &s.kind {
            StatementKind::Assign(a) => hit(&a.0),
            _ => false,
        }) || matches!(&data.terminator().kind,
            mir::TerminatorKind::Call { destination, .. } if hit(destination))
    }

    fn find_access(
        &self,
        target: BasicBlock,
        len: &Operand<'tcx>,
        index: &Operand<'tcx>,
        uses: &IndexVec<mir::Local, u32>,
    ) -> Option<CheriIndexSite<'tcx>> {
        let mut skipped_assign = false;
        for (k, stmt) in self.mir[target].statements.iter().enumerate() {
            match &stmt.kind {
                StatementKind::StorageLive(_)
                | StatementKind::StorageDead(_)
                | StatementKind::Nop
                // Borrowck inserts these immediately before the guarded `Rvalue::Ref` on a
                // CHERI target. They are execution no-ops (codegen still emits `!mem.loan` /
                // `!mem.last_use` from them), so they must not hide that borrow. Any other
                // statement is still observable and stops the walk.
                | StatementKind::Intrinsic(
                    mir::NonDivergingIntrinsic::LoanStart(..)
                    | mir::NonDivergingIntrinsic::LoanEnd(..),
                ) => {
                    continue;
                }
                StatementKind::Assign(assign) => {
                    let (lhs, rvalue) = &**assign;
                    let mut found = None;
                    let mut ambiguous = false;
                    let mut consider = |place: &mir::Place<'tcx>| {
                        if let Some(pos) = self.match_index(place, len, index, uses) {
                            // `s[i] += 1` reads and writes the same place, which is fine.
                            if found.is_some_and(|(p, _)| p != *place) {
                                ambiguous = true;
                            }
                            found = Some((*place, pos));
                        }
                    };
                    consider(lhs);
                    for op in access_operands(rvalue) {
                        if let Operand::Copy(p) | Operand::Move(p) = op {
                            consider(p);
                        }
                    }
                    let mut borrow_hit = false;
                    if let Rvalue::Ref(_, _, p) | Rvalue::RawPtr(_, p) = rvalue {
                        consider(p);
                        borrow_hit = true;
                    }
                    drop(consider);
                    // [LLM-generated] The guarded access need not be the first
                    // statement of the success block: e.g. the slice is first
                    // copied out of a struct field (`_t = copy ((*_p).0)`)
                    // and indexed afterwards. An assignment that neither
                    // matches nor is ambiguous is skipped, and the walk goes
                    // on to the next statement.
                    if found.is_none() {
                        skipped_assign = true;
                        continue;
                    }
                    // [LLM-generated] A later access whose base local is
                    // assigned in this success block cannot be named from
                    // the panic block (pending operand): leave it unmatched.
                    let via_borrow = borrow_hit && found.is_some_and(|(q, _)| {
                        matches!(rvalue, Rvalue::Ref(_, _, p) | Rvalue::RawPtr(_, p) if *p == q)
                    });
                    if ambiguous {
                        return None;
                    }
                    let (place, index_pos) = found?;
                    // [LLM-generated] When the base local is assigned in this
                    // success block (e.g. `_t = copy ((*_p).0); (*_t)[i]`),
                    // trace it back to the pre-existing source place so the
                    // panic block can still emit the base pointer.
                    let mut base_place = None;
                    if skipped_assign && self.assigned_in(target, place.local) {
                        if index_pos.0 == 1
                            && matches!(place.projection.first(), Some(PlaceElem::Deref))
                            && let Some(src) = self.resolve_base_in_block(target, k, place.local)
                        {
                            base_place = Some(src);
                        } else {
                            return None;
                        }
                    }
                    // LLVM may delete an access whose result is never used (or a store to a
                    // local that is never read), which would lose the fault along with the
                    // panic. Keep the check when MIR already shows that the access is dead.
                    // This does not cover accesses that become dead only after LLVM's own
                    // optimizations.
                    let is_store = *lhs == place;
                    if !is_store
                        && let Some(dest) = lhs.as_local()
                        && uses[dest] < 2
                    {
                        return None;
                    }
                    if is_store && !place.is_indirect_first_projection() && uses[place.local] < 2 {
                        return None;
                    }
                    let (index_pos, raw_checked, trusted) = index_pos;
                    // R1: borrows are always sites (flagged `CHKF_BORROW`); whether the
                    // check may go is the late pass's decision.
                    let alloc_inbounds =
                        !raw_checked && (trusted || !self.base_from_raw(place.local, 4));
                    return Some(CheriIndexSite {
                        target,
                        stmt: k,
                        place,
                        index_pos,
                        raw_checked,
                        alloc_inbounds,
                        borrow: via_borrow,
                        base_place,
                    });
                }
                // Anything else could be observable before the access.
                _ => return None,
            }
        }
        None
    }

    /// Returns the position of the projection indexed by the check's `index`, if `place`
    /// is an eligible access for the check.
    fn match_index(
        &self,
        place: &mir::Place<'tcx>,
        len: &Operand<'tcx>,
        index: &Operand<'tcx>,
        uses: &IndexVec<mir::Local, u32>,
    ) -> Option<(usize, bool, bool)> {
        let tcx = self.cx.tcx();
        let typing_env = self.cx.typing_env();
        let index_const = index
            .constant()
            .and_then(|c| self.monomorphize(c.const_).try_eval_target_usize(tcx, typing_env));
        let index_local = index.place().and_then(|p| p.as_local());

        let mut pos = None;
        for (i, elem) in place.projection.iter().enumerate() {
            let hit = match elem {
                PlaceElem::Index(l) => Some(l) == index_local,
                PlaceElem::ConstantIndex { offset, from_end: false, .. } => {
                    Some(offset) == index_const
                }
                _ => false,
            };
            if hit {
                if pos.is_some() {
                    return None;
                }
                pos = Some(i);
            }
        }
        let pos = pos?;

        // The base must be a reference's pointee or a local, never behind a raw pointer
        // or `Box` (those are lowered to raw-pointer derefs by now). M2 exception: the
        // exact shape `(*r)[i]` with `r: *const [T]` whose metadata is SSA-equal to the
        // check's `len` is recorded as `raw_checked` (tagged, never narrowed).
        let mut raw_checked = false;
        let mut trusted = false;
        let mut place_ty =
            mir::PlaceTy::from_ty(self.monomorphize(self.mir.local_decls[place.local].ty));
        for (i, elem) in place.projection[..pos].iter().enumerate() {
            if let PlaceElem::Deref = elem
                && !matches!(place_ty.ty.kind(), ty::Ref(..))
            {
                let r = place.local;
                if i != 0 || pos != 1 {
                    return None;
                }
                if self.raw_len_rule(r, len, uses) {
                    // Raw slice whose metadata is the checked length. Trusted when
                    // liballoc minted it from a `Vec<T, Global>`.
                    if self.trusted_alloc_ptr(r) {
                        trusted = true;
                    } else {
                        raw_checked = true;
                    }
                } else {
                    return None;
                }
            }
            place_ty = place_ty.projection_ty(tcx, *elem);
        }
        let base_ty = place_ty.ty;
        let elem_ty = match *base_ty.kind() {
            ty::Slice(elem) => {
                // The narrowing uses the place's own length (the slice metadata), which is the
                // value the MIR builder compares against; a constant length means this is not
                // the check for this slice.
                if len.constant().is_some() {
                    return None;
                }
                elem
            }
            ty::Array(elem, n) => {
                let n = self.monomorphize(n).try_to_target_usize(tcx)?;
                let len_c = len.constant().and_then(|c| {
                    self.monomorphize(c.const_).try_eval_target_usize(tcx, typing_env)
                })?;
                if len_c != n {
                    return None;
                }
                elem
            }
            _ => return None,
        };
        // No memory access, no hardware fault: keep the software check.
        let full_ty: Ty<'tcx> = place.ty(self.mir, tcx).ty;
        for ty in [elem_ty, self.monomorphize(full_ty)] {
            let layout = self.cx.layout_of(ty);
            if layout.is_zst() || layout.is_uninhabited() || layout.is_unsized() {
                return None;
            }
        }
        if (raw_checked || trusted) && !matches!(base_ty.kind(), ty::Slice(_)) {
            return None;
        }
        Some((pos, raw_checked, trusted))
    }

    /// M2 SSA length rule: `r` is defined exactly once, as `*const [T] from (data, copy m)`,
    /// and the check's `len` is `copy m` (or `m` is `PtrMetadata(copy r)`), where `m` has at
    /// most one definition and neither local has its address taken. Then the check compared
    /// the index against `r`'s own metadata.
    fn raw_len_rule(
        &self,
        r: mir::Local,
        len: &Operand<'tcx>,
        uses: &IndexVec<mir::Local, u32>,
    ) -> bool {
        let _ = uses;
        let Some(m) = len.place().and_then(|p| p.as_local()) else { return false };
        let r_ty = self.monomorphize(self.mir.local_decls[r].ty);
        if !matches!(r_ty.kind(), ty::RawPtr(inner, _) if matches!(inner.kind(), ty::Slice(_))) {
            return false;
        }
        let defs = local_defs(self.mir);
        if defs.borrowed.contains(&r) || defs.borrowed.contains(&m) {
            return false;
        }
        if [r, m].iter().any(|l| defs.other_writes.contains(l) || defs.call_defs.contains(l)) {
            return false;
        }
        let r_defs: &[&Rvalue<'tcx>] = defs.defs.get(&r).map(|v| &v[..]).unwrap_or(&[]);
        let m_defs: &[&Rvalue<'tcx>] = defs.defs.get(&m).map(|v| &v[..]).unwrap_or(&[]);
        if r_defs.len() != 1 || m_defs.len() > 1 {
            return false;
        }
        if let Rvalue::Aggregate(kind, ops) = r_defs[0]
            && matches!(**kind, mir::AggregateKind::RawPtr(..))
            && let Some(meta) = ops.iter().nth(1)
            && let Operand::Copy(mp) | Operand::Move(mp) = meta
            && mp.as_local() == Some(m)
        {
            return true;
        }
        if let [Rvalue::UnaryOp(mir::UnOp::PtrMetadata, Operand::Copy(rp) | Operand::Move(rp))] =
            *m_defs
            && rp.as_local() == Some(r)
        {
            return true;
        }
        false
    }

    /// M2: whether `local` (the root of a site's place) may hold a reference derived from a
    /// raw pointer in this body (`&*raw`, casts, transmutes). Trust model: safe references
    /// and arrays reaching this body (arguments, call results, loads) are allocation-bounded
    /// under M1r; only references minted here from raw pointers are not. Unknown shapes count
    /// as derived-from-raw, which only keeps the narrowing.
    fn base_from_raw(&self, local: mir::Local, depth: u32) -> bool {
        let ty = self.monomorphize(self.mir.local_decls[local].ty);
        if !matches!(ty.kind(), ty::Ref(..) | ty::Array(..)) {
            return true;
        }
        if depth == 0 {
            return true;
        }
        let defs = local_defs(self.mir);
        if defs.other_writes.contains(&local) {
            return true;
        }
        for rv in defs.defs.get(&local).map(|v| &v[..]).unwrap_or(&[]) {
            let bad = match rv {
                Rvalue::Ref(_, _, src) => self.place_through_raw(src, depth - 1),
                Rvalue::Use(Operand::Copy(src) | Operand::Move(src), _) => match src.as_local() {
                    Some(l) => self.base_from_raw(l, depth - 1),
                    None => self.place_through_raw(src, depth - 1),
                },
                // Array values built in place (`[x; N]`, `[a, b]`) live in a bounded alloca.
                Rvalue::Repeat(..) | Rvalue::Aggregate(..) => false,
                Rvalue::Use(Operand::Constant(_), _) => false,
                _ => true,
            };
            if bad {
                return true;
            }
        }
        false
    }

    /// Whether `place` goes through a raw pointer, or through a local reference that
    /// [`Self::base_from_raw`] does not trust.
    fn place_through_raw(&self, place: &mir::Place<'tcx>, depth: u32) -> bool {
        let tcx = self.cx.tcx();
        let mut place_ty =
            mir::PlaceTy::from_ty(self.monomorphize(self.mir.local_decls[place.local].ty));
        for (i, elem) in place.projection.iter().enumerate() {
            if let PlaceElem::Deref = elem {
                match place_ty.ty.kind() {
                    ty::Ref(..) => {
                        if i == 0 && self.base_from_raw(place.local, depth) {
                            return true;
                        }
                    }
                    ty::RawPtr(..) if i == 0 && self.trusted_alloc_ptr(place.local) => {}
                    _ => return true,
                }
            }
            place_ty = place_ty.projection_ty(tcx, elem);
        }
        false
    }

    /// M2.3 trust boundary for liballoc collections. `r` is a raw slice pointer defined
    /// once (never borrowed, written otherwise, or call-defined) either
    /// - by an aggregate `*const/*mut [T] from (data, len)` that MIR inlining placed in
    ///   the scope of `Vec::<T, Global>::as_slice` / `as_mut_slice` (also reached through
    ///   `String::as_bytes` / `Deref` / `Index`), or
    /// - by `BoxDerefTransmute` of a `Box<[T], Global>`'s pointer field (this trusts
    ///   reborrows `&*b`; direct `b[i]` is not a site because MIR re-derives the pointer
    ///   after the check).
    /// Such a pointer came from liballoc's `Global` allocation path, which bounds the
    /// capability to the (padded) allocation under M1r, and its metadata is `len <= cap`
    /// (Vec invariant) or the allocation's own length (Box). The same holds for values
    /// built by `Vec::from_raw_parts` / `Box::from_raw` *because their safety contract*
    /// requires a `Global` allocation of that layout: we rely on that contract. A custom
    /// allocator `A != Global` is never trusted, nor is a raw slice built by user code.
    /// Disable with `-Zcheri-alloc-trusted-slices=no`.
    fn trusted_alloc_ptr(&self, r: mir::Local) -> bool {
        let tcx = self.cx.tcx();
        if !tcx.sess.opts.unstable_opts.cheri_alloc_trusted_slices {
            return false;
        }
        let r_ty = self.monomorphize(self.mir.local_decls[r].ty);
        if !matches!(r_ty.kind(), ty::RawPtr(inner, _) if matches!(inner.kind(), ty::Slice(_))) {
            return false;
        }
        let defs = local_defs(self.mir);
        if defs.borrowed.contains(&r) || defs.other_writes.contains(&r) || defs.call_defs.contains(&r)
        {
            return false;
        }
        let Some((rv, info)) = self.single_def(r) else { return false };
        match rv {
            Rvalue::Aggregate(kind, _) if matches!(**kind, mir::AggregateKind::RawPtr(..)) => {
                self.in_trusted_vec_scope(info.scope)
            }
            Rvalue::Cast(mir::CastKind::BoxDerefTransmute, Operand::Copy(b) | Operand::Move(b), _) => {
                self.global_box_ptr(b, 2)
            }
            _ => false,
        }
    }

    /// The single assignment to `local` and its source info.
    fn single_def(&self, local: mir::Local) -> Option<(&Rvalue<'tcx>, mir::SourceInfo)> {
        let mut found = None;
        for data in self.mir.basic_blocks.iter() {
            for stmt in &data.statements {
                if let StatementKind::Assign(assign) = &stmt.kind
                    && assign.0.as_local() == Some(local)
                {
                    if found.is_some() {
                        return None;
                    }
                    found = Some((&assign.1, stmt.source_info));
                }
            }
        }
        found
    }

    /// Whether `scope` is (transitively) inside an inlined `Vec::<_, Global>::as_slice` or
    /// `as_mut_slice`.
    fn in_trusted_vec_scope(&self, scope: mir::SourceScope) -> bool {
        let tcx = self.cx.tcx();
        let mut cur = Some(scope);
        while let Some(sc) = cur {
            let data = &self.mir.source_scopes[sc];
            if let Some((inst, _)) = data.inlined
                && tcx
                    .get_diagnostic_name(inst.def_id())
                    .is_some_and(|n| matches!(n.as_str(), "vec_as_slice" | "vec_as_mut_slice"))
            {
                let args = self.monomorphize(inst.args);
                return args.len() == 2 && self.is_global_alloc(args.type_at(1));
            }
            cur = data.parent_scope;
        }
        false
    }

    fn is_global_alloc(&self, ty: Ty<'tcx>) -> bool {
        let tcx = self.cx.tcx();
        ty.ty_adt_def().is_some_and(|d| tcx.is_lang_item(d.did(), rustc_hir::attrs::lang_items::LangItem::GlobalAlloc))
    }

    /// Whether `p` holds a `Box<[T], Global>`'s pointer field: the place `box.0` itself,
    /// or a once-defined, never-borrowed local copied from such a place.
    fn global_box_ptr(&self, p: &mir::Place<'tcx>, depth: u32) -> bool {
        let tcx = self.cx.tcx();
        if let Some(l) = p.as_local() {
            if depth == 0 {
                return false;
            }
            let defs = local_defs(self.mir);
            if defs.borrowed.contains(&l) || defs.other_writes.contains(&l) || defs.call_defs.contains(&l)
            {
                return false;
            }
            return match self.single_def(l) {
                Some((Rvalue::Use(Operand::Copy(q) | Operand::Move(q), _), _)) => {
                    self.global_box_ptr(q, depth - 1)
                }
                _ => false,
            };
        }
        let Some((PlaceElem::Field(..), base)) =
            p.projection.split_last().map(|(e, rest)| (*e, rest))
        else {
            return false;
        };
        let box_ty = mir::PlaceRef { local: p.local, projection: base }.ty(self.mir, tcx).ty;
        let box_ty = self.monomorphize(box_ty);
        if !box_ty.is_box() {
            return false;
        }
        let ty::Adt(_, args) = box_ty.kind() else { return false };
        args.len() == 2
            && matches!(box_ty.boxed_ty().map(|t| t.kind()), Some(ty::Slice(_)))
            && self.is_global_alloc(args.type_at(1))
    }

}

/// Operands of `rvalue` that are read from memory when it is evaluated. Borrows,
/// address-of, discriminant reads and metadata reads are not accesses of the element, and
/// `[x; 0]` need not evaluate `x` at all.
fn access_operands<'a, 'tcx>(rvalue: &'a Rvalue<'tcx>) -> Vec<&'a Operand<'tcx>> {
    match rvalue {
        Rvalue::Use(op, _) | Rvalue::Cast(_, op, _) | Rvalue::UnaryOp(_, op) => {
            vec![op]
        }
        Rvalue::BinaryOp(_, ops) => vec![&ops.0, &ops.1],
        Rvalue::Aggregate(_, ops) => ops.iter().collect(),
        _ => vec![],
    }
}

/// Number of uses of each local, not counting storage markers and debuginfo.
fn count_uses(body: &mir::Body<'_>) -> IndexVec<mir::Local, u32> {
    struct Count(IndexVec<mir::Local, u32>);
    impl<'tcx> Visitor<'tcx> for Count {
        fn visit_local(&mut self, local: mir::Local, ctx: PlaceContext, _: mir::Location) {
            if !matches!(ctx, PlaceContext::NonUse(_)) {
                self.0[local] += 1;
            }
        }
    }
    let mut c = Count(IndexVec::from_elem(0, &body.local_decls));
    c.visit_body(body);
    c.0
}

/// Definitions (assignments) of each local, and the set of locals whose address is taken.
struct LocalDefs<'a, 'tcx> {
    defs: FxHashMap<mir::Local, Vec<&'a Rvalue<'tcx>>>,
    borrowed: rustc_data_structures::fx::FxHashSet<mir::Local>,
    /// Written other than by a whole-local assignment (field writes, inline asm, yields).
    other_writes: rustc_data_structures::fx::FxHashSet<mir::Local>,
    /// Defined by a call return (trusted for safe references, never SSA for the len rule).
    call_defs: rustc_data_structures::fx::FxHashSet<mir::Local>,
}

fn local_defs<'a, 'tcx>(body: &'a mir::Body<'tcx>) -> LocalDefs<'a, 'tcx> {
    use rustc_middle::mir::visit::MutatingUseContext;
    let mut d = LocalDefs {
        defs: FxHashMap::default(),
        borrowed: Default::default(),
        other_writes: Default::default(),
        call_defs: Default::default(),
    };
    for data in body.basic_blocks.iter() {
        for stmt in &data.statements {
            if let StatementKind::Assign(assign) = &stmt.kind {
                let (lhs, rv) = &**assign;
                if let Some(l) = lhs.as_local() {
                    d.defs.entry(l).or_default().push(rv);
                } else if !lhs.is_indirect_first_projection() {
                    d.other_writes.insert(lhs.local);
                }
                match rv {
                    Rvalue::Ref(_, _, src) | Rvalue::RawPtr(_, src)
                        if !src.is_indirect_first_projection() =>
                    {
                        d.borrowed.insert(src.local);
                    }
                    _ => {}
                }
            }
        }
        // Calls and other terminators writing a local.
        struct W<'b> {
            other: &'b mut rustc_data_structures::fx::FxHashSet<mir::Local>,
            calls: &'b mut rustc_data_structures::fx::FxHashSet<mir::Local>,
        }
        impl<'tcx> Visitor<'tcx> for W<'_> {
            fn visit_place(&mut self, place: &mir::Place<'tcx>, ctx: PlaceContext, _: mir::Location) {
                match ctx {
                    PlaceContext::MutatingUse(MutatingUseContext::Call)
                        if place.as_local().is_some() =>
                    {
                        self.calls.insert(place.local);
                    }
                    PlaceContext::MutatingUse(
                        MutatingUseContext::Call
                        | MutatingUseContext::AsmOutput
                        | MutatingUseContext::Yield,
                    ) if !place.is_indirect_first_projection() => {
                        self.other.insert(place.local);
                    }
                    _ => {}
                }
            }
        }
        if let Some(term) = &data.terminator {
            W { other: &mut d.other_writes, calls: &mut d.call_defs }
                .visit_terminator(term, mir::Location::START);
        }
    }
    d
}

/// Per-instance marker counts, appended to `$MEM_ANNOT_STATS_FILE` when set (R1 coverage).
#[derive(Default, Debug)]
pub(crate) struct MemStats {
    pub sites_matched: u32,
    pub sites_unmatched: u32,
    pub guards: u32,
    pub guards_missed: u32,
    pub frees: u32,
    pub last_use_points: u32,
    pub last_use_stmts: u32,
    pub last_use_stmts_missed: u32,
    pub last_use_calls: u32,
    /// D17 `LoanEnd` markers reached at codegen, and where their ids went.
    pub loan_ends: u32,
    pub loan_ends_placed: u32,
    pub loan_ends_on_call: u32,
    pub loan_ends_at_return: u32,
    pub loan_ends_missed: u32,
    pub loan_ends_carried: u32,
    /// R5 (D35): loan starts reached at codegen, slot-fact stores tagged, starts whose
    /// next statement was not a `Ref` into memory.
    pub loan_starts: u32,
    pub loan_slot_stores: u32,
    pub loan_slot_copies: u32,
    pub loan_starts_missed: u32,
    pub loan_slot_ssa: u32,
    pub loan_slot_aggregate: u32,
    pub loan_ends_inline_call: u32,
    pub loan_ends_backward: u32,
    /// R9 (D65): linked starts paired with their local's assignment / with a lost link.
    pub loan_link_paired: u32,
    pub loan_link_lost: u32,
    /// M7.1b: `mem.loan_into` facts emitted, and facts skipped by the same-value guard
    /// or because the owner/value could not be named.
    pub loan_into: u32,
    pub loan_into_skipped: u32,
    /// M7.1d B2a: `mem.store_into` facts emitted, and dests skipped because they
    /// were not a nameable local (or had no memory address).
    pub store_into: u32,
    pub store_into_skipped: u32,
    /// [LLM-generated] M7.2m: byte-copy facts emitted, and byte copies of pointers
    /// whose length (or offset) is unknown (counted only).
    pub bytes_facts: u32,
    pub bytes_unknown: u32,
    /// [LLM-generated] M7.2n: `mem.escape_unknown` facts emitted.
    pub escape_unknown: u32,
    /// [LLM-generated] M7.2o: of those, the (cap, slot) form, and the copies
    /// skipped because the slot is known to be misaligned (no tag can land).
    pub escape_slot: u32,
    pub escape_slot_misaligned: u32,
}

impl<'a, 'tcx, Bx: BuilderMethods<'a, 'tcx>> FunctionCx<'a, 'tcx, Bx> {
    /// R1 simple-case loan last uses, computed on the optimized MIR at codegen.
    ///
    /// Borrowck's loan liveness is *not* carried through the MIR passes in R1. Instead a
    /// loan is approximated by the reference local that holds it, restricted to shapes
    /// where the local's last use is the loan's last use:
    /// - `r: &T`/`&mut T`, not an argument, assigned exactly once, by `Rvalue::Ref` of a
    ///   place without a `Deref` projection (a borrow of a local's own memory; so the loan
    ///   cannot be `'static` or a reborrow of a longer-lived reference),
    /// - `r` itself is never borrowed, copied or moved into another value, except as a
    ///   call argument where every argument and the return type are reference-free
    ///   scalars (so the callee cannot store `r` anywhere that outlives the call),
    /// - every other use is a read or write *through* `r` (`(*r)…` in a place that is
    ///   not itself borrowed).
    /// A use is a last use when no other use of `r` is reachable from it in the CFG.
    /// Anything else is not annotated (fail-safe: a missing last use only loses an
    /// invalidation, which is the M5.0 behaviour).
    pub(crate) fn find_last_uses(&self) -> LastUses {
        let mut out = LastUses::default();
        if !self.mem_annotate() {
            return out;
        }
        let tcx = self.cx.tcx();
        let mir = self.mir;
        if mir.basic_blocks.len() > 4000 {
            return out;
        }
        let defs = local_defs(mir);
        let scalar = |ty: Ty<'tcx>| {
            let ty = self.monomorphize(ty);
            matches!(
                ty.kind(),
                ty::Bool | ty::Char | ty::Int(_) | ty::Uint(_) | ty::Float(_) | ty::Never
            ) || ty.is_unit()
        };
        for local in mir.local_decls.indices() {
            let ty = self.monomorphize(mir.local_decls[local].ty);
            if !matches!(ty.kind(), ty::Ref(..)) {
                continue;
            }
            let rdefs = defs.defs.get(&local).map(|v| &v[..]).unwrap_or(&[]);
            if rdefs.iter().any(|rv| matches!(rv, Rvalue::Ref(..))) {
                out.loans_total += 1;
            } else {
                continue;
            }
            if local.index() <= mir.arg_count
                || rdefs.len() != 1
                || defs.borrowed.contains(&local)
                || defs.other_writes.contains(&local)
                || defs.call_defs.contains(&local)
            {
                continue;
            }
            let Rvalue::Ref(_, _, src) = rdefs[0] else { continue };
            if src.projection.iter().any(|e| matches!(e, PlaceElem::Deref)) {
                continue;
            }
            // Collect the uses; bail on any non-simple one.
            let mut uses: Vec<(BasicBlock, UseAt)> = Vec::new();
            let mut ok = true;
            'blocks: for (bb, data) in mir.basic_blocks.iter_enumerated() {
                for (k, stmt) in data.statements.iter().enumerate() {
                    match classify_stmt_use(stmt, local) {
                        StmtUse::None => {}
                        StmtUse::Through => uses.push((bb, UseAt::Stmt(k))),
                        StmtUse::Def => {}
                        StmtUse::Other => {
                            ok = false;
                            break 'blocks;
                        }
                    }
                }
                let term = data.terminator();
                let mut m = Mentions { local, any: false };
                m.visit_terminator(term, mir::Location { block: bb, statement_index: 0 });
                if !m.any {
                    continue;
                }
                match &term.kind {
                    mir::TerminatorKind::Call { func, args, destination, .. } => {
                        let direct = args.iter().any(|a| {
                            matches!(&a.node, Operand::Copy(p) | Operand::Move(p) if p.as_local() == Some(local))
                        });
                        let others_scalar = args.iter().all(|a| {
                            matches!(&a.node, Operand::Copy(p) | Operand::Move(p) if p.as_local() == Some(local))
                                || scalar(a.node.ty(mir, tcx))
                        });
                        let callee_ok = func.const_fn_def().is_some_and(|(d, _)| tcx.intrinsic(d).is_none());
                        let through_dest = destination.local == local;
                        if direct
                            && others_scalar
                            && callee_ok
                            && !through_dest
                            && scalar(destination.ty(mir, tcx).ty)
                        {
                            uses.push((bb, UseAt::Term));
                        } else {
                            ok = false;
                            break 'blocks;
                        }
                    }
                    _ => {
                        ok = false;
                        break 'blocks;
                    }
                }
            }
            if !ok || uses.is_empty() {
                continue;
            }
            out.loans_eligible += 1;
            let id = self.mem_id(local.index()) | (1 << 62);
            let use_set: FxHashSet<(BasicBlock, UseAt)> = uses.iter().copied().collect();
            let use_blocks: FxHashSet<BasicBlock> = uses.iter().map(|&(b, _)| b).collect();
            for &(bb, at) in &uses {
                if !use_reachable_after(mir, &use_set, &use_blocks, bb, at) {
                    out.at.entry((bb, at)).or_default().push((local, id));
                }
            }
        }
        out
    }

    /// Statement codegen hook: tag the last use of the loans ending at this statement.
    pub(crate) fn mem_last_use_stmt(&mut self, bx: &mut Bx, mark: Option<Bx::Value>, bb: BasicBlock, k: usize) {
        let Some(loans) = self.mem_last_uses.at.get(&(bb, UseAt::Stmt(k))) else { return };
        let loans = loans.clone();
        for (local, id) in loans {
            self.mem_stats.last_use_points += 1;
            let ok = match &self.locals[local] {
                LocalRef::Operand(op) => match op.val {
                    OperandValue::Immediate(p) => bx.mem_last_use_since(mark, p, &[id]),
                    _ => false,
                },
                _ => false,
            };
            if ok {
                self.mem_stats.last_use_stmts += 1;
            } else {
                self.mem_stats.last_use_stmts_missed += 1;
                if std::env::var_os("MEM_ANNOT_DEBUG").is_some() {
                    let kind = match &self.locals[local] {
                        LocalRef::Operand(op) => format!("operand {:?}", op.val),
                        LocalRef::Place(_) => "place".to_string(),
                        LocalRef::UnsizedPlace(_) => "unsized".to_string(),
                        LocalRef::PendingOperand => "pending".to_string(),
                    };
                    rustc_middle::ty::print::with_no_trimmed_paths!(eprintln!(
                        "MEM-LU-MISS {} {:?} {:?}[{}]: {:?} ({kind})",
                        self.cx.tcx().symbol_name(self.instance).name,
                        local,
                        bb,
                        k,
                        self.mir[bb].statements[k]
                    ));
                }
            }
        }
    }

    /// [LLM-generated] M5r R3 (D17): a `LoanEnd` marker. The loan's ids wait for the first
    /// memory access or call emitted at or after this point on the same straight-line path
    /// (see `mem_loan_flush` / `mem_loan_block_end`). Placing it later than the real last
    /// use only delays invalidation; it is never placed earlier.
    pub(crate) fn mem_loan_end(&mut self, bx: &mut Bx, id: u64) {
        if !self.mem_annotate() {
            return;
        }
        self.mem_stats.loan_ends += 1;
        let id = self.mem_loan_key(id);
        // Older pending ids found no carrier up to here, so they can share the new mark.
        self.mem_loan_flush(bx);
        let mark = bx.mem_mark();
        match &mut self.mem_loan_pending {
            Some((m, ids)) => {
                *m = mark;
                ids.push(id);
            }
            None => self.mem_loan_pending = Some((mark, vec![id])),
        }
    }

    /// [LLM-generated] R11 (D74): locals assigned exactly once in the body.
    pub(crate) fn mem_single_assigned(&self) -> rustc_data_structures::fx::FxHashSet<mir::Local> {
        let mut n: rustc_data_structures::fx::FxHashMap<mir::Local, u32> = Default::default();
        for bb in self.mir.basic_blocks.iter() {
            for st in &bb.statements {
                if let StatementKind::Assign(a) = &st.kind {
                    *n.entry(a.0.local).or_default() += 1;
                }
            }
            if let mir::TerminatorKind::Call { destination, .. } = &bb.terminator().kind {
                *n.entry(destination.local).or_default() += 1;
            }
        }
        #[allow(rustc::potential_query_instability)] // set membership only, order unused
        let r = n.into_iter().filter(|&(_, c)| c == 1).map(|(l, _)| l).collect();
        r
    }

    /// The `!mem.last_use` / `!mem.loan` id of a MIR loan id (start flag ignored).
    fn mem_loan_key(&self, id: u64) -> u64 {
        use std::hash::{Hash, Hasher};
        let id = id & !CHERI_LOAN_START;
        let mut h = rustc_data_structures::fx::FxHasher::default();
        self.cx.tcx().symbol_name(self.instance).name.hash(&mut h);
        id.hash(&mut h);
        (h.finish() & 0x1fff_ffff_ffff_ffff) | (1 << 61)
    }

    /// [LLM-generated] M5r R5 (D35): a loan start. The next statement, if it is the
    /// loan's `Rvalue::Ref` assigned into memory, tags the store of the reference with
    /// `!mem.loan !{id}` (the slot fact for the late CHERI pass's loan-end invalidation).
    pub(crate) fn mem_loan_start(&mut self, id: u64, scope: mir::SourceScope, link: mir::Local) {
        if !self.mem_annotate() {
            return;
        }
        self.mem_stats.loan_starts += 1;
        if self.cx.tcx().sess.opts.unstable_opts.cheri_slot_start_link {
            // R9 (D65): explicit link; a lost link drops the start (fail-safe).
            if link == mir::Local::MAX {
                self.mem_stats.loan_starts_missed += 1;
                self.mem_stats.loan_link_lost += 1;
            } else {
                self.mem_slot_links.push((self.mem_loan_key(id), link));
            }
            return;
        }
        if self.mem_slot_pending.is_some() {
            self.mem_stats.loan_starts_missed += 1;
        }
        self.mem_slot_pending = Some(self.mem_loan_key(id));
        self.mem_slot_pending_age = 0;
        self.mem_slot_pending_scope = Some(scope);
    }

    /// Statement hook (before codegen): the loans whose reference this statement stores
    /// into memory. A pending loan start waits (within its block) for the next `Ref`
    /// (MIR opts may put e.g. a Box-deref temp in between); a `Ref` or a copy of a
    /// reference local into an SSA (operand) local only records the loans for the local,
    /// so a later copy of it into memory is tagged. A copy with a pending start (a
    /// reborrow that GVN turned into a copy) carries both loans (D35: the slot's region
    /// is contained in each).
    pub(crate) fn mem_slot_before(&mut self, stmt: &mir::Statement<'tcx>) -> Option<Vec<u64>> {
        let StatementKind::Assign(assign) = &stmt.kind else { return None };
        self.mem_slot_pending_age += 1;
        // [LLM-generated] R9 (D65): with the explicit link, the first assignment to a
        // start's linked local pairs with it: a `Ref` (the start's own, or a reborrow of the
        // same loan), or a copy of a reference (D63); anything else drops the start.
        if self.cx.tcx().sess.opts.unstable_opts.cheri_slot_start_link {
            let dest = assign.0.local;
            if let Some(k) = self.mem_slot_links.iter().position(|&(_, l)| l == dest) {
                let (id, _) = self.mem_slot_links.remove(k);
                let pairs = match &assign.1 {
                    Rvalue::Ref(..) => true,
                    Rvalue::Use(Operand::Copy(s) | Operand::Move(s), _) => {
                        s.projection.is_empty()
                            && self.cx.tcx().sess.opts.unstable_opts.cheri_slot_copy_start
                            && self.mir.local_decls[s.local].ty.is_ref()
                    }
                    _ => false,
                };
                if pairs && assign.0.projection.is_empty() {
                    self.mem_slot_pending = Some(id);
                    self.mem_slot_pending_age = 1;
                    self.mem_slot_pending_scope = Some(stmt.source_info.scope);
                    self.mem_stats.loan_link_paired += 1;
                } else {
                    self.mem_stats.loan_starts_missed += 1;
                }
            }
        }
        // [LLM-generated] R8 (D64): a loan start pairs only with the assignment right
        // after it, in the same source scope. With MIR inlining + GVN a start's own `Ref`
        // can be folded away (e.g. `&self.filename` of an inlined `as_ptr`), and the R5
        // "next `Ref` of the block" rule then tagged an unrelated later reference (seen on
        // `Location::file()` in a panic handler: the slot was cleared while `fmt::Arguments`
        // still used it). A start that does not pair is dropped (fail-safe: no clear).
        if self.mem_slot_pending.is_some()
            && self.cx.tcx().sess.opts.unstable_opts.cheri_slot_start_strict
            && !self.cx.tcx().sess.opts.unstable_opts.cheri_slot_start_link
            && (self.mem_slot_pending_age != 1
                || self.mem_slot_pending_scope != Some(stmt.source_info.scope))
        {
            self.mem_slot_pending = None;
            self.mem_stats.loan_starts_missed += 1;
        }
        let (place, rv) = &**assign;
        let in_mem = matches!(self.locals[place.local], LocalRef::Place(_))
            && !place.projection.iter().any(|e| matches!(e, PlaceElem::Deref));
        let ids = match rv {
            Rvalue::Ref(..) => vec![self.mem_slot_pending.take()?],
            Rvalue::Use(Operand::Copy(src) | Operand::Move(src), _) if src.projection.is_empty() => {
                let mut ids = match self.mem_slot_loans.get(&src.local).cloned() {
                    Some(ids) => ids,
                    // [LLM-generated] R8 (D63): a reborrow that GVN turned into a copy of a
                    // reference whose own loan is not known (e.g. it came from an inlined
                    // `Index::index`): the copy right after the loan start (first
                    // assignment since) carries that loan alone.
                    None if self.cx.tcx().sess.opts.unstable_opts.cheri_slot_copy_start
                        && self.mem_slot_pending.is_some()
                        && self.mem_slot_pending_age == 1
                        && self.mir.local_decls[src.local].ty.is_ref() =>
                    {
                        Vec::new()
                    }
                    None => return None,
                };
                if let Some(id) = self.mem_slot_pending.take() {
                    ids.push(id);
                }
                ids
            }
            // [LLM-generated] R10 (D71): `&'a T` held in a struct/enum/closure field.
            // Only one pointer-carrying operand: the other fields are plain data, so a
            // clear at the loan's end cannot hit a field with a longer-lived pointer.
            Rvalue::Aggregate(kind, ops) if self.cx.tcx().sess.opts.unstable_opts.cheri_slot_aggregate => {
                let tcx = self.cx.tcx();
                // [LLM-generated] R11 (D75): an ADT whose only generic parameter is one
                // lifetime is dead once that lifetime ends, and the lifetime lies within
                // every loan of a reference stored in it, so the loans of all its
                // reference operands may clear the whole value.
                if let mir::AggregateKind::Adt(def, ..) = &**kind
                    && let g = tcx.generics_of(*def)
                    && g.parent_count == 0
                    && g.own_params.len() == 1
                    && g.own_counts().lifetimes == 1
                {
                    let mut ids = Vec::new();
                    for o in ops.iter() {
                        if let Operand::Copy(src) | Operand::Move(src) = o
                            && src.projection.is_empty()
                            && let Some(l) = self.mem_slot_loans.get(&src.local)
                        {
                            ids.extend(l.iter().copied());
                        }
                    }
                    if ids.is_empty() {
                        return None;
                    }
                    self.mem_stats.loan_slot_aggregate += 1;
                    ids
                } else {
                let mut ptrish = ops.iter().filter(|o| {
                    let t = self.monomorphize(o.ty(&self.mir.local_decls, tcx));
                    !(t.is_integral() || t.is_floating_point() || t.is_bool() || t.is_char()
                        || t.is_unit())
                });
                let (Some(op), None) = (ptrish.next(), ptrish.next()) else { return None };
                let (Operand::Copy(src) | Operand::Move(src)) = op else { return None };
                if !src.projection.is_empty() || !self.mir.local_decls[src.local].ty.is_ref() {
                    return None;
                }
                let ids = self.mem_slot_loans.get(&src.local).cloned()?;
                self.mem_stats.loan_slot_aggregate += 1;
                ids
                }
            }
            _ => return None,
        };
        if in_mem {
            return Some(ids);
        }
        match place.as_local() {
            Some(l) if !matches!(self.locals[l], LocalRef::Place(_)) => {
                self.mem_stats.loan_slot_ssa += 1;
                self.mem_slot_loans.insert(l, ids);
            }
            _ => self.mem_stats.loan_starts_missed += 1,
        }
        None
    }

    /// Statement hook (after codegen): tag the reference stores emitted since `mark`.
    pub(crate) fn mem_slot_after(
        &mut self,
        bx: &mut Bx,
        stmt: &mir::Statement<'tcx>,
        mark: Option<Bx::Value>,
        ids: Vec<u64>,
    ) {
        let mir::StatementKind::Assign(assign) = &stmt.kind else { return };
        let n = bx.mem_loan_slot_since(mark, &ids);
        if n == 0 {
            self.mem_stats.loan_starts_missed += 1;
            return;
        }
        if matches!(assign.1, mir::Rvalue::Ref(..)) {
            self.mem_stats.loan_slot_stores += n;
        } else {
            self.mem_stats.loan_slot_copies += n;
        }
        if let Some(l) = assign.0.as_local() {
            self.mem_slot_loans.insert(l, ids);
        }
    }

    /// Try to place the pending loan ends on an instruction emitted since their mark.
    pub(crate) fn mem_loan_flush(&mut self, bx: &mut Bx) {
        if let Some((mark, ids)) = &self.mem_loan_pending {
            if bx.mem_last_use_first_since(*mark, ids) {
                self.mem_stats.loan_ends_placed += ids.len() as u32;
                self.mem_loan_pending = None;
            }
        }
    }

    /// Before the terminator: flush; a call/drop terminator carries what is left.
    pub(crate) fn mem_loan_before_term(&mut self, bx: &mut Bx, term: &mir::Terminator<'tcx>) {
        self.mem_loan_flush(bx);
        if matches!(term.kind, mir::TerminatorKind::Call { .. } | mir::TerminatorKind::Drop { .. })
            && let Some((_, ids)) = self.mem_loan_pending.take()
        {
            self.mem_stats.loan_ends_on_call += ids.len() as u32;
            self.mem_call_last_use.get_or_insert_with(Vec::new).extend(ids);
        }
    }

    /// After the terminator: unless the successor is merged into this backend block, the
    /// ids that found no carrier are dropped (counted; at a return the frame dies anyway).
    pub(crate) fn mem_loan_block_end(&mut self, bx: &mut Bx, term: &mir::Terminator<'tcx>, merged: bool) {
        if merged {
            return;
        }
        if let Some((_, ids)) = self.mem_loan_pending.take() {
            use mir::TerminatorKind as T;
            if matches!(term.kind, T::Return) {
                self.mem_stats.loan_ends_at_return += ids.len() as u32;
                // [LLM-generated] R8 (D62): a loan that ends only at the return (its
                // last use is the final call or access of the body) gets the last
                // carrier in this backend block, as D42 does at a goto: nothing between
                // that carrier and the end point touches memory, so the fact is exact.
                if self.cx.tcx().sess.opts.unstable_opts.cheri_loan_end_at_return
                    && bx.mem_last_use_last_in_block(&ids)
                {
                    self.mem_stats.loan_ends_backward += ids.len() as u32;
                }
                return;
            }
            // Carry the ids into each normal (non-unwind) successor whose only MIR
            // predecessor is this block: such a block is entered only from here and is
            // codegen'd after it (RPO), so its first access is still forward of the
            // loan end on every path. Other successors lose the fact (fail-safe).
            let succs: Vec<mir::BasicBlock> = match &term.kind {
                T::Goto { target } | T::Assert { target, .. } => vec![*target],
                T::SwitchInt { targets, .. } => targets.all_targets().to_vec(),
                T::FalseEdge { real_target, .. } | T::FalseUnwind { real_target, .. } => {
                    vec![*real_target]
                }
                _ => vec![],
            };
            let preds = self.mir.basic_blocks.predecessors();
            let mut carried = false;
            for succ in succs {
                if succ != mir::START_BLOCK && preds[succ].len() == 1 {
                    self.mem_loan_carry.entry(succ).or_default().extend(ids.iter().copied());
                    carried = true;
                }
            }
            if carried {
                self.mem_stats.loan_ends_carried += ids.len() as u32;
            } else if matches!(term.kind, T::Goto { .. } | T::SwitchInt { .. })
                && bx.mem_last_use_last_in_block(&ids)
            {
                // R6 (D42): the last carrier before the end point in this block.
                self.mem_stats.loan_ends_backward += ids.len() as u32;
            } else {
                self.mem_stats.loan_ends_missed += ids.len() as u32;
            }
        }
    }

    /// Block start: ids carried from the unique predecessor become pending again.
    pub(crate) fn mem_loan_block_start(&mut self, bb: mir::BasicBlock) {
        if let Some(ids) = self.mem_loan_carry.remove(&bb) {
            match &mut self.mem_loan_pending {
                Some((_, v)) => v.extend(ids),
                None => self.mem_loan_pending = Some((None, ids)),
            }
        }
    }

    /// Terminator codegen hook: the loans whose last use is this call.
    pub(crate) fn mem_last_use_term(&mut self, bb: BasicBlock) {
        if let Some(loans) = self.mem_last_uses.at.get(&(bb, UseAt::Term)) {
            self.mem_stats.last_use_points += loans.len() as u32;
            self.mem_call_last_use = Some(loans.iter().map(|&(_, id)| id).collect());
        }
    }

    pub(crate) fn mem_dump_stats(&self) {
        let Some(path) = std::env::var_os("MEM_ANNOT_STATS_FILE") else { return };
        if !self.mem_annotate() {
            return;
        }
        let s = &self.mem_stats;
        let tcx = self.cx.tcx();
        let line = format!(
            "MEM-STATS\t{}\tsites_matched={}\tsites_unmatched={}\tguards={}\tguards_missed={}\tfrees={}\tloans_total={}\tloans_eligible={}\tlast_use_points={}\tlast_use_stmts={}\tlast_use_stmts_missed={}\tlast_use_calls={}\tloan_ends={}\tloan_ends_placed={}\tloan_ends_on_call={}\tloan_ends_at_return={}\tloan_ends_missed={}\tloan_ends_carried={}\tloan_starts={}\tloan_slot_stores={}\tloan_slot_copies={}\tloan_starts_missed={}\tloan_slot_ssa={}\tloan_ends_inline_call={}\tloan_ends_backward={}\tloan_link_paired={}\tloan_link_lost={}\tloan_slot_aggregate={}\tloan_into={}\tloan_into_skipped={}\tstore_into={}\tstore_into_skipped={}\n",
            tcx.symbol_name(self.instance).name,
            s.sites_matched,
            s.sites_unmatched,
            s.guards,
            s.guards_missed,
            s.frees,
            self.mem_last_uses.loans_total,
            self.mem_last_uses.loans_eligible,
            s.last_use_points,
            s.last_use_stmts,
            s.last_use_stmts_missed,
            s.last_use_calls,
            s.loan_ends,
            s.loan_ends_placed,
            s.loan_ends_on_call,
            s.loan_ends_at_return,
            s.loan_ends_missed,
            s.loan_ends_carried,
            s.loan_starts,
            s.loan_slot_stores,
            s.loan_slot_copies,
            s.loan_starts_missed,
            s.loan_slot_ssa,
            s.loan_ends_inline_call,
            s.loan_ends_backward,
            s.loan_link_paired,
            s.loan_link_lost,
            s.loan_slot_aggregate,
            s.loan_into,
            s.loan_into_skipped,
            s.store_into,
            s.store_into_skipped,
        );
        // [LLM-generated] M7.2m: a separate line, only when non-zero.
        let mut line = line;
        // [LLM-generated] M7.2n: likewise only when non-zero.
        if s.escape_unknown != 0 {
            line.push_str(&format!(
                "MEM-NOREUSE\t{}\tescape_unknown={}\n",
                tcx.symbol_name(self.instance).name,
                s.escape_unknown
            ));
        }
        // [LLM-generated] M7.2o: likewise only when non-zero.
        if s.escape_slot != 0 || s.escape_slot_misaligned != 0 {
            line.push_str(&format!(
                "MEM-NOREUSE-SLOT\t{}\tescape_slot={}\tmisaligned={}\n",
                tcx.symbol_name(self.instance).name,
                s.escape_slot,
                s.escape_slot_misaligned
            ));
        }
        if s.bytes_facts != 0 || s.bytes_unknown != 0 {
            line.push_str(&format!(
                "MEM-BYTES\t{}\tfacts={}\tunknown={}\n",
                tcx.symbol_name(self.instance).name,
                s.bytes_facts,
                s.bytes_unknown
            ));
        }
        use std::io::Write;
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
            let _ = f.write_all(line.as_bytes());
        }
    }
}

/// One `mem.loan_into` to emit after a call, or again after the owner header moves.
#[derive(Clone)]
pub(crate) struct LoanIntoEmit {
    /// Raw borrowck loan key (`mem_loan_key` is applied at emission).
    id: u64,
    owner: mir::Local,
    ptr_offset: u64,
    /// Local that holds the reference value, and the field path inside it.
    value_local: mir::Local,
    value_fields: Vec<u16>,
}

#[derive(Default)]
pub(crate) struct LoanIntoPlan {
    by_bb: FxHashMap<BasicBlock, Vec<LoanIntoEmit>>,
    by_owner: FxHashMap<mir::Local, Vec<LoanIntoEmit>>,
}

#[derive(Clone)]
struct Carried {
    id: u64,
    fields: Vec<u16>,
}

impl<'a, 'tcx, Bx: BuilderMethods<'a, 'tcx>> FunctionCx<'a, 'tcx, Bx> {
    /// [LLM-generated] M7.1b: which calls store a loan into a local `Vec`/`Box`.
    ///
    /// The heap write itself is inside `push` / `grow_one`, which stay calls in this
    /// function's MIR. The fact names the owner's buffer-pointer field in this frame.
    /// A second loan of the same place that outlives this one, or a reference with no
    /// loan id, suppresses the fact (the late pass nulls every slot equal to the value).
    pub(crate) fn prepare_loan_into(&mut self) {
        if !self.mem_annotate() {
            return;
        }
        let Some(def) = self.mir.source.def_id().as_local() else { return };
        let overlap = self.cx.tcx().cheri_loan_overlap.lock().remove(&def).unwrap_or_default();
        if overlap.iter().any(|&(a, b)| a == u64::MAX && b == u64::MAX) {
            self.mem_stats.loan_into_skipped += 1;
            return;
        }
        let mut longer_of: FxHashMap<u64, Vec<u64>> = FxHashMap::default();
        for (shorter, longer) in overlap {
            longer_of.entry(shorter).or_default().push(longer);
        }

        let mir = self.mir;
        let mut carries: FxHashMap<mir::Local, Vec<Carried>> = Default::default();
        let mut unknown: FxHashSet<mir::Local> = Default::default();
        let mut ref_of: FxHashMap<mir::Local, mir::Place<'tcx>> = Default::default();
        // A local that holds the buffer pointer (or a slice/ref of it) of an owner.
        let mut buf_owner: FxHashMap<mir::Local, mir::Local> = Default::default();
        // bb, owner, ptr-field offset, local that holds the reference, loan.
        let mut direct: Vec<(BasicBlock, mir::Local, u64, mir::Local, Carried)> = Vec::new();
        let mut tainted: FxHashSet<mir::Local> = Default::default();
        let mut propagate: Vec<(BasicBlock, mir::Local, mir::Local, u64)> = Vec::new();
        for (bb, data) in mir.basic_blocks.iter_enumerated() {
            // Only loans started in this block. Copy-prop parks every reborrow of an
            // argument on that argument, so a later push must not repeat earlier ids.
            carries.clear();
            for stmt in &data.statements {
                // Copy-prop retargets a loan onto the argument it collapsed into, which is
                // not the destination of a `Ref`. The link local still carries the id.
                if let StatementKind::Intrinsic(mir::NonDivergingIntrinsic::LoanStart(id, link)) =
                    stmt.kind
                    && link != mir::Local::MAX
                {
                    let slot = carries.entry(link).or_default();
                    if !slot.iter().any(|c| c.id == id && c.fields.is_empty()) {
                        slot.push(Carried { id, fields: Vec::new() });
                    }
                    continue;
                }
                let StatementKind::Assign(assign) = &stmt.kind else { continue };
                let (place, rv) = &**assign;
                if place.projection.is_empty() {
                    self.note_buf_owner(rv, place.local, &mut buf_owner);
                }
                if !place.projection.is_empty() {
                    // A struct literal is often lowered to `_s.field = copy r`.
                    if let Rvalue::Use(Operand::Copy(src) | Operand::Move(src), _) = rv
                        && src.projection.is_empty()
                        && place.projection.iter().all(|e| matches!(e, PlaceElem::Field(..)))
                        && let Some(cs) = carries.get(&src.local).cloned()
                    {
                        let prefix: Vec<u16> = place
                            .projection
                            .iter()
                            .map(|e| match e {
                                PlaceElem::Field(f, _) => f.as_usize() as u16,
                                _ => 0,
                            })
                            .collect();
                        let slot = carries.entry(place.local).or_default();
                        for c in cs {
                            let mut fields = prefix.clone();
                            fields.extend_from_slice(&c.fields);
                            if !slot.iter().any(|e| e.id == c.id && e.fields == fields) {
                                slot.push(Carried { id: c.id, fields });
                            }
                        }
                    }
                    continue;
                }
                match rv {
                    Rvalue::Ref(_, _, borrowed) => {
                        if let Some(owner) = self.ref_buf_owner(*borrowed, &buf_owner) {
                            ref_of.insert(place.local, mir::Place::from(owner));
                        } else {
                            ref_of.insert(place.local, *borrowed);
                        }
                    }
                    Rvalue::Use(Operand::Copy(src) | Operand::Move(src), _)
                        if src.projection.is_empty() =>
                    {
                        if let Some(p) = ref_of.get(&src.local).copied() {
                            ref_of.insert(place.local, p);
                        }
                        if let Some(c) = carries.get(&src.local).cloned() {
                            carries.insert(place.local, c);
                        } else if unknown.contains(&src.local) {
                            unknown.insert(place.local);
                        }
                    }
                    Rvalue::Cast(_, Operand::Copy(src) | Operand::Move(src), _)
                        if src.projection.is_empty() =>
                    {
                        if let Some(p) = ref_of.get(&src.local).copied() {
                            ref_of.insert(place.local, p);
                        }
                        if let Some(c) = carries.get(&src.local).cloned() {
                            carries.insert(place.local, c);
                        } else if unknown.contains(&src.local) {
                            unknown.insert(place.local);
                        }
                    }
                    Rvalue::Aggregate(_, ops) => {
                        let mut acc = Vec::new();
                        let mut bad = false;
                        for (i, op) in ops.iter().enumerate() {
                            let p = match op {
                                Operand::Copy(p) | Operand::Move(p) => *p,
                                other => {
                                    if self.operand_has_ref(other) {
                                        bad = true;
                                    }
                                    continue;
                                }
                            };
                            if !p.projection.is_empty() {
                                if self.place_has_ref(p) {
                                    bad = true;
                                }
                                continue;
                            }
                            if let Some(cs) = carries.get(&p.local) {
                                for c in cs {
                                    let mut fields = vec![i as u16];
                                    fields.extend_from_slice(&c.fields);
                                    acc.push(Carried { id: c.id, fields });
                                }
                            } else if unknown.contains(&p.local) || self.local_has_ref(p.local) {
                                bad = true;
                            }
                        }
                        carries.insert(place.local, acc);
                        if bad {
                            unknown.insert(place.local);
                        }
                    }
                    _ => {}
                }
            }
            let mir::TerminatorKind::Call { func, args, destination, .. } =
                &data.terminator().kind
            else {
                continue;
            };
            self.note_loan_deref(func, args, *destination, &mut ref_of);
            let Some(mode) = self.loan_into_call_mode(func) else { continue };
            let Some(recv) = args.first().and_then(|a| operand_local(&a.node)) else { continue };
            let Some(owner) = self.loan_into_owner(recv, &ref_of) else { continue };
            let offset = self.loan_into_ptr_offset(mir.local_decls[owner].ty);
            let Some(offset) = offset else { continue };
            match mode {
                LoanIntoMode::Store => {
                    for arg in args.iter().skip(1) {
                        let Some(local) = operand_local(&arg.node) else {
                            // A reference we cannot name may alias a loan value.
                            // A struct that merely contains one does not: its loans were
                            // recorded when it was built, and tainting here would drop them.
                            if self.monomorphize(arg.node.ty(&mir.local_decls, self.cx.tcx())).is_ref()
                            {
                                tainted.insert(owner);
                            }
                            continue;
                        };
                        if unknown.contains(&local) {
                            tainted.insert(owner);
                        }
                        match carries.get(&local) {
                            Some(cs) if !cs.is_empty() => {
                                for c in cs {
                                    direct.push((
                                        bb,
                                        owner,
                                        offset,
                                        local,
                                        Carried { id: c.id, fields: c.fields.clone() },
                                    ));
                                }
                            }
                            _ if self.monomorphize(mir.local_decls[local].ty).is_ref() => {
                                tainted.insert(owner);
                            }
                            _ => {}
                        }
                    }
                }
                LoanIntoMode::Propagate => {
                    let Some(src_op) = args.get(1).and_then(|a| operand_local(&a.node)) else {
                        continue;
                    };
                    let Some(src_owner) = self.loan_into_owner(src_op, &ref_of) else {
                        continue;
                    };
                    propagate.push((bb, owner, src_owner, offset));
                }
            }
        }

        self.finish_loan_into(direct, propagate, tainted, longer_of);
    }
}

enum LoanIntoMode {
    Store,
    Propagate,
}

impl<'a, 'tcx, Bx: BuilderMethods<'a, 'tcx>> FunctionCx<'a, 'tcx, Bx> {
    fn finish_loan_into(
        &mut self,
        direct: Vec<(BasicBlock, mir::Local, u64, mir::Local, Carried)>,
        propagate: Vec<(BasicBlock, mir::Local, mir::Local, u64)>,
        tainted: FxHashSet<mir::Local>,
        longer_of: FxHashMap<u64, Vec<u64>>,
    ) {
        // bb, owner, offset, value local, carried loan.
        let mut flows = direct;
        for (bb, dest, src, offset) in propagate {
            let copied: Vec<(mir::Local, Carried)> = flows
                .iter()
                .filter(|f| f.1 == src)
                .map(|f| (f.3, Carried { id: f.4.id, fields: f.4.fields.clone() }))
                .collect();
            let mut seen = FxHashSet::default();
            for (value_local, c) in copied {
                if !seen.insert(c.id) {
                    continue;
                }
                flows.push((bb, dest, offset, value_local, c));
            }
        }
        let owners_ids: FxHashSet<(mir::Local, u64)> =
            flows.iter().map(|f| (f.1, f.4.id)).collect();
        for (bb, owner, offset, value_local, carried) in flows {
            let longer_also = longer_of.get(&carried.id).is_some_and(|longers| {
                longers.iter().any(|longer| owners_ids.contains(&(owner, *longer)))
            });
            if tainted.contains(&owner) || longer_also {
                self.mem_stats.loan_into_skipped += 1;
                continue;
            }
            let emit = LoanIntoEmit {
                id: carried.id,
                owner,
                ptr_offset: offset,
                value_local,
                value_fields: carried.fields,
            };
            self.mem_loan_into.by_bb.entry(bb).or_default().push(emit.clone());
            self.mem_loan_into.by_owner.entry(owner).or_default().push(emit);
        }
    }

    /// A copied `Vec`/`Box` buffer pointer, or a cast/slice built from one.
    fn note_buf_owner(
        &self,
        rv: &Rvalue<'tcx>,
        dest: mir::Local,
        buf_owner: &mut FxHashMap<mir::Local, mir::Local>,
    ) {
        let owner = match rv {
            Rvalue::Use(Operand::Copy(p) | Operand::Move(p), _)
            | Rvalue::Cast(_, Operand::Copy(p) | Operand::Move(p), _) => {
                self.buf_owner_of(*p, buf_owner)
            }
            Rvalue::Aggregate(_, ops) => ops.iter().find_map(|op| match op {
                Operand::Copy(p) | Operand::Move(p) => self.buf_owner_of(*p, buf_owner),
                _ => None,
            }),
            _ => None,
        };
        if let Some(owner) = owner {
            buf_owner.insert(dest, owner);
        }
    }

    /// `place` is the buffer pointer of an owner, or a local already known to be one.
    fn buf_owner_of(
        &self,
        place: mir::Place<'tcx>,
        buf_owner: &FxHashMap<mir::Local, mir::Local>,
    ) -> Option<mir::Local> {
        if place.projection.is_empty() {
            return buf_owner.get(&place.local).copied();
        }
        if place.projection.iter().all(|e| matches!(e, PlaceElem::Field(..)))
            && self.is_loan_owner(self.mir.local_decls[place.local].ty)
        {
            return Some(place.local);
        }
        None
    }

    /// `&*slot` / `&slot.field` where `slot` is an owner's buffer.
    fn ref_buf_owner(
        &self,
        borrowed: mir::Place<'tcx>,
        buf_owner: &FxHashMap<mir::Local, mir::Local>,
    ) -> Option<mir::Local> {
        if borrowed.projection.len() == 1 && matches!(borrowed.projection[0], PlaceElem::Deref) {
            if let Some(owner) = buf_owner.get(&borrowed.local) {
                return Some(*owner);
            }
        }
        self.buf_owner_of(borrowed, buf_owner)
    }

    /// `deref` / `deref_mut` of a `Vec` or `Box` yields the slice; the slice local
    /// stands for that owner so `copy_from_slice` can propagate.
    fn note_loan_deref(
        &self,
        func: &mir::Operand<'tcx>,
        args: &[rustc_span::Spanned<Operand<'tcx>>],
        destination: mir::Place<'tcx>,
        ref_of: &mut FxHashMap<mir::Local, mir::Place<'tcx>>,
    ) {
        let Some(dest) = destination.as_local() else { return };
        let Some((def_id, _)) = func.const_fn_def() else { return };
        let name = self.cx.tcx().item_name(def_id);
        if name.as_str() != "deref" && name.as_str() != "deref_mut" {
            return;
        }
        let Some(src) = args.first().and_then(|a| operand_local(&a.node)) else { return };
        if self.loan_into_owner(src, ref_of).is_none() {
            return;
        }
        if let Some(place) = ref_of.get(&src).copied() {
            ref_of.insert(dest, place);
        }
    }

    fn loan_into_call_mode(&self, func: &mir::Operand<'tcx>) -> Option<LoanIntoMode> {
        let (def_id, _) = func.const_fn_def()?;
        let name = self.cx.tcx().item_name(def_id);
        match name.as_str() {
            "push" | "push_mut" => Some(LoanIntoMode::Store),
            // `-O2` inlines `copy_from_slice` / `clone_from_slice` to the impl, and
            // `Vec::clone_from` to `clone_into`. The slice args are still (dest, src).
            "copy_from_slice" | "copy_from_slice_impl" | "clone_from_slice" | "spec_clone_from"
            | "extend_from_slice" | "clone_from" | "clone_into" => Some(LoanIntoMode::Propagate),
            _ => None,
        }
    }

    fn loan_into_owner(
        &self,
        recv: mir::Local,
        ref_of: &FxHashMap<mir::Local, mir::Place<'tcx>>,
    ) -> Option<mir::Local> {
        let mut local = recv;
        for _ in 0..6 {
            let place = *ref_of.get(&local)?;
            let chased = place.projection.len() == 1
                && matches!(place.projection[0], PlaceElem::Deref);
            if chased {
                local = place.local;
                continue;
            }
            if place.projection.iter().any(|e| {
                matches!(
                    e,
                    PlaceElem::Deref
                        | PlaceElem::Index(_)
                        | PlaceElem::Subslice { .. }
                        | PlaceElem::ConstantIndex { .. }
                        | PlaceElem::Downcast(..)
                )
            }) {
                return None;
            }
            if !self.is_loan_owner(self.mir.local_decls[place.local].ty) {
                return None;
            }
            return Some(place.local);
        }
        None
    }

    fn is_loan_owner(&self, ty: Ty<'tcx>) -> bool {
        let ty = self.monomorphize(ty);
        let inner = if ty.is_box() {
            ty.boxed_ty()
        } else if let ty::Adt(def, args) = ty.kind()
            && self.cx.tcx().is_diagnostic_item(rustc_span::sym::Vec, def.did())
        {
            args.types().next()
        } else {
            None
        };
        inner.is_some_and(|t| ty_has_ref(self.cx.tcx(), self.monomorphize(t)))
    }

    fn loan_into_ptr_offset(&self, ty: Ty<'tcx>) -> Option<u64> {
        let mut layout = self.cx.layout_of(self.monomorphize(ty));
        let mut base = 0u64;
        for _ in 0..8 {
            if let rustc_abi::BackendRepr::Scalar(scalar) = layout.backend_repr
                && matches!(scalar.primitive(), rustc_abi::Primitive::Pointer(_))
            {
                return Some(base);
            }
            let mut next = None;
            for i in 0..layout.fields.count() {
                let field = layout.field(self.cx, i);
                if field.is_zst() {
                    continue;
                }
                let off = layout.fields.offset(i).bytes();
                next = Some((field, base + off));
                break;
            }
            let (field, off) = next?;
            layout = field;
            base = off;
        }
        None
    }

    fn local_has_ref(&self, local: mir::Local) -> bool {
        ty_has_ref(self.cx.tcx(), self.monomorphize(self.mir.local_decls[local].ty))
    }

    fn operand_has_ref(&self, op: &Operand<'tcx>) -> bool {
        ty_has_ref(self.cx.tcx(), self.monomorphize(op.ty(&self.mir.local_decls, self.cx.tcx())))
    }

    fn place_has_ref(&self, place: mir::Place<'tcx>) -> bool {
        let ty = place.ty(&self.mir.local_decls, self.cx.tcx()).ty;
        ty_has_ref(self.cx.tcx(), self.monomorphize(ty))
    }

    /// Load the reference values for this call's facts before arguments are consumed.
    pub(crate) fn mem_loan_into_preload(&mut self, bx: &mut Bx, bb: BasicBlock) {
        self.mem_loan_into_ready.clear();
        let Some(facts) = self.mem_loan_into.by_bb.get(&bb).cloned() else { return };
        for fact in facts {
            let Some(ptr) = self.loan_into_owner_ptr(bx, fact.owner, fact.ptr_offset) else {
                self.mem_stats.loan_into_skipped += 1;
                continue;
            };
            // A propagated fact reuses the SSA captured when the source loan was
            // emitted. Reloading the local can see a later store into the same slot.
            let val = if let Some(saved) = self.saved_loan_value(fact.id, bb) {
                saved
            } else {
                let Some(loaded) =
                    self.loan_into_value(bx, fact.value_local, &fact.value_fields, bb)
                else {
                    self.mem_stats.loan_into_skipped += 1;
                    continue;
                };
                loaded
            };
            self.mem_loan_into_saved.push((fact.id, val, bb));
            self.mem_loan_into_ready.push((ptr, val, fact.id));
        }
    }

    pub(crate) fn mem_loan_into_flush(&mut self, bx: &mut Bx) {
        let ready = std::mem::take(&mut self.mem_loan_into_ready);
        for (ptr, val, raw_id) in ready {
            let id = self.mem_loan_key(raw_id);
            bx.mem_fact("mem.loan_into", &[ptr, val, bx.const_u64(id)]);
            self.mem_stats.loan_into += 1;
        }
    }

    /// The owner header was copied to another local. Point the same loans at the
    /// destination's buffer-pointer field. No saved value means no fact.
    pub(crate) fn mem_loan_into_after_assign(
        &mut self,
        bx: &mut Bx,
        place: &mir::Place<'tcx>,
        rvalue: &Rvalue<'tcx>,
    ) {
        let Rvalue::Use(Operand::Copy(src) | Operand::Move(src), _) = rvalue else { return };
        if !src.projection.is_empty() || !place.projection.is_empty() {
            return;
        }
        let Some(dest) = place.as_local() else { return };
        if dest == src.local {
            return;
        }
        let Some(facts) = self.mem_loan_into.by_owner.get(&src.local).cloned() else { return };
        if !matches!(self.locals[dest], LocalRef::Place(_)) {
            return;
        }
        let bb = self.mem_codegen_bb;
        let dom = self.mir.basic_blocks.dominators();
        let mut added = Vec::new();
        for fact in facts {
            let Some((_, val, def_bb)) =
                self.mem_loan_into_saved.iter().rev().find(|s| s.0 == fact.id)
            else {
                self.mem_stats.loan_into_skipped += 1;
                continue;
            };
            if !dom.dominates(*def_bb, bb) {
                self.mem_stats.loan_into_skipped += 1;
                continue;
            }
            let Some(ptr) = self.loan_into_owner_ptr(bx, dest, fact.ptr_offset) else {
                self.mem_stats.loan_into_skipped += 1;
                continue;
            };
            bx.mem_fact("mem.loan_into", &[ptr, *val, bx.const_u64(self.mem_loan_key(fact.id))]);
            self.mem_stats.loan_into += 1;
            let mut moved = fact.clone();
            moved.owner = dest;
            added.push(moved);
        }
        if !added.is_empty() {
            self.mem_loan_into.by_owner.entry(dest).or_default().extend(added);
        }
    }

    fn saved_loan_value(&self, id: u64, bb: BasicBlock) -> Option<Bx::Value> {
        let dom = self.mir.basic_blocks.dominators();
        self.mem_loan_into_saved
            .iter()
            .rev()
            .find(|saved| saved.0 == id && dom.dominates(saved.2, bb))
            .map(|saved| saved.1)
    }

    fn loan_into_owner_ptr(
        &self,
        bx: &mut Bx,
        owner: mir::Local,
        offset: u64,
    ) -> Option<Bx::Value> {
        let LocalRef::Place(place) = self.locals[owner] else { return None };
        let ptr = if offset == 0 {
            place.val.llval
        } else {
            bx.inbounds_ptradd(place.val.llval, bx.const_usize(offset))
        };
        Some(ptr)
    }

    fn loan_into_value(
        &mut self,
        bx: &mut Bx,
        local: mir::Local,
        fields: &[u16],
        bb: BasicBlock,
    ) -> Option<Bx::Value> {
        let _ = bb;
        match self.locals[local] {
            LocalRef::Operand(op) => operand_field(bx, op.val, fields),
            LocalRef::Place(place) => {
                let mut pref = place;
                for &f in fields {
                    pref = pref.project_field(bx, f as usize);
                }
                let ty = bx.backend_type(pref.layout);
                Some(bx.load(ty, pref.val.llval, pref.val.align))
            }
            LocalRef::PendingOperand | LocalRef::UnsizedPlace(_) => None,
        }
    }
    fn is_store_into_cap_ty(&self, ty: Ty<'tcx>) -> bool {
        let ty = self.monomorphize(ty);
        match *ty.kind() {
            ty::Ref(..) => true,
            ty::RawPtr(_, _) if !ty.is_fn_ptr() => true,
            ty::Adt(def, args)
                if self.cx.tcx().lang_items().maybe_uninit() == Some(def.did()) =>
            {
                self.is_store_into_cap_ty(args.type_at(0))
            }
            _ => false,
        }
    }

    fn ptr_pointee_size(&self, ty: Ty<'tcx>) -> Option<u64> {
        let ty = self.monomorphize(ty);
        let inner = ty.builtin_deref(true)?;
        Some(self.cx.layout_of(self.monomorphize(inner)).size.bytes())
    }

    fn slice_elem_size(&self, ty: Ty<'tcx>) -> Option<u64> {
        let mut ty = self.monomorphize(ty);
        if let Some(inner) = ty.builtin_deref(true) {
            ty = self.monomorphize(inner);
        }
        if let ty::Slice(elem) | ty::Array(elem, _) = *ty.kind() {
            return Some(self.cx.layout_of(self.monomorphize(elem)).size.bytes());
        }
        if let Some(elem) = ty.builtin_index() {
            return Some(self.cx.layout_of(self.monomorphize(elem)).size.bytes());
        }
        None
    }

    fn store_into_emit(
        &mut self,
        bx: &mut Bx,
        dest: Bx::Value,
        cap: Bx::Value,
        slot: Option<(Bx::Value, Bx::Value)>,
    ) {
        if let Some((base, off)) = slot {
            bx.mem_fact("mem.store_into_slot", &[base, off, cap]);
        } else {
            bx.mem_fact("mem.store_into", &[dest, cap]);
        }
        self.mem_stats.store_into += 1;
    }

    /// [LLM-generated] M7.2n: at an indirect call (fn pointer, or a `dyn` method), each
    /// raw-pointer argument may be stored anywhere by a callee whose store marks
    /// cannot be read: emit `mem.escape_unknown`(arg) before the call. An argument that
    /// is the address of the caller's own frame gets no fact (a stack slot is never a
    /// heap block, and the fact operand would keep the local in memory). References
    /// are not marked. Same emit filter as the B2a facts.
    pub(crate) fn mem_escape_unknown_at_call(
        &mut self,
        bx: &mut Bx,
        fn_abi: &FnAbi<'tcx, Ty<'tcx>>,
        instance: Option<ty::Instance<'tcx>>,
        llargs: &[Bx::Value],
    ) {
        if !self.noreuse_enabled() {
            return;
        }
        if let Some(inst) = instance
            && !matches!(inst.def, ty::InstanceKind::Virtual(..))
        {
            return;
        }
        if self.mem_store_into_args.len() != fn_abi.args.len() {
            return;
        }
        let tcx = self.cx.tcx();
        let mut i = 0usize;
        let args = self.mem_store_into_args.clone();
        for (k, arg) in fn_abi.args.iter().enumerate() {
            let Some((width, _)) = Self::ffi_llvm_arg_span(&arg.mode) else { return };
            let start = i;
            i += width as usize;
            if !matches!(arg.mode, PassMode::Direct(_) | PassMode::Pair(..)) {
                continue;
            }
            let op = &args[k];
            if !self.monomorphize(op.ty(self.mir, tcx)).is_raw_ptr() || self.at_call_dst_in_frame(op) {
                continue;
            }
            let Some(&v) = llargs.get(start) else { continue };
            if !Self::store_into_value_is_cap(bx, v) {
                continue;
            }
            bx.mem_fact("mem.escape_unknown", &[v]);
            self.mem_stats.escape_unknown += 1;
        }
    }

    /// [LLM-generated] M7.2j: at a direct call to a callee with store marks
    /// (`cheri_store_marks`: local inference, crate metadata or core/alloc lib
    /// marks), emit the caller-side `mem.store_into_slot(dst, off, cap)` fact right
    /// after the call, here at codegen time, so it is still there after LLVM inlines
    /// the callee. The fact carries `!mem.stores_into.mark` (the late pass applies the
    /// caller-mark skip rules: destination freed or consumed before the free) and
    /// `!mem.stores_into.at_call` (the late pass does not lower the same mark again at
    /// a call that survives). With `":*d"` marks the stored value is reloaded through
    /// the shared-reference argument after the call. A destination in the caller's
    /// own frame (`&mut local`) gets no fact: a fact operand would keep that local in
    /// memory. Same emit filter as the B2a facts (`store_into_enabled`).
    pub(crate) fn mem_store_marks_at_call(
        &mut self,
        bx: &mut Bx,
        fn_abi: &FnAbi<'tcx, Ty<'tcx>>,
        instance: Option<ty::Instance<'tcx>>,
        llargs: &[Bx::Value],
    ) {
        let Some(inst) = instance else { return };
        let tcx = self.cx.tcx();
        if !tcx.sess.opts.unstable_opts.cheri_stores_into_marks_at_call
            || !crate::mir::cheri_store_marks::enabled(tcx)
            || !self.store_into_enabled()
        {
            return;
        }
        let marks = crate::mir::cheri_store_marks::store_marks(tcx, inst);
        if marks.is_empty() {
            return;
        }
        // The marks use the callee's MIR argument indices; skip calls where those are
        // not the ABI argument indices (untupled "rust-call" arguments).
        let extra = inst.def.requires_caller_location(tcx) as usize;
        if self.mem_store_into_args.len() + extra != fn_abi.args.len() {
            return;
        }
        // Rust argument index -> LLVM call argument index (Direct arguments only).
        let mut starts: Vec<Option<usize>> = Vec::with_capacity(fn_abi.args.len());
        let mut i = 0usize;
        for arg in fn_abi.args.iter() {
            let Some((width, _)) = Self::ffi_llvm_arg_span(&arg.mode) else { return };
            starts.push(matches!(arg.mode, PassMode::Direct(_)).then_some(i));
            i += width as usize;
        }
        for m in &marks {
            let (Some(&Some(si)), Some(&Some(di))) = (starts.get(m.src), starts.get(m.dst)) else {
                continue;
            };
            let (Some(&src), Some(&dst)) = (llargs.get(si), llargs.get(di)) else { continue };
            if !Self::store_into_value_is_cap(bx, src) || !Self::store_into_value_is_cap(bx, dst) {
                continue;
            }
            if let Some(op) = self.mem_store_into_args.get(m.dst).cloned()
                && self.at_call_dst_in_frame(&op)
            {
                continue;
            }
            let cap = match m.src_deref {
                None => src,
                Some(d) => {
                    let addr = if d == 0 {
                        src
                    } else {
                        bx.inbounds_gep(bx.cx().type_i8(), src, &[bx.cx().const_usize(d)])
                    };
                    bx.load(bx.cx().val_ty(src), addr, Align::from_bytes(16).unwrap())
                }
            };
            let off = bx.cx().const_u64(m.off);
            bx.mem_fact_md(
                "mem.store_into_slot",
                &[dst, off, cap],
                &["mem.stores_into.mark", "mem.stores_into.at_call"],
            );
        }
    }

    /// [LLM-generated] M7.2j: whether a call operand is the address of (a field of)
    /// a local of this frame: `&mut l`, `&raw mut l.f`, through plain copies/casts.
    fn at_call_dst_in_frame(&self, op: &mir::Operand<'tcx>) -> bool {
        let (mir::Operand::Copy(p) | mir::Operand::Move(p)) = op else { return false };
        let Some(mut l) = p.as_local() else { return false };
        for _ in 0..8 {
            let mut def = None;
            let mut n = 0;
            for bb in self.mir.basic_blocks.iter() {
                for st in &bb.statements {
                    if let StatementKind::Assign(a) = &st.kind
                        && a.0.local == l
                    {
                        n += 1;
                        if a.0.projection.is_empty() {
                            def = Some(&a.1);
                        }
                    }
                }
            }
            if n != 1 {
                return false;
            }
            match def {
                Some(Rvalue::Ref(_, _, q)) | Some(Rvalue::RawPtr(_, q)) => {
                    return !q.projection.iter().any(|e| matches!(e, PlaceElem::Deref));
                }
                Some(Rvalue::Use(Operand::Copy(q) | Operand::Move(q), _))
                | Some(Rvalue::Cast(_, Operand::Copy(q) | Operand::Move(q), _)) => {
                    let Some(ql) = q.as_local() else { return false };
                    l = ql;
                }
                _ => return false,
            }
        }
        false
    }

    fn callee_def_path(&self, func: &mir::Operand<'tcx>) -> Option<String> {
        let ty = self.monomorphize(func.ty(self.mir, self.cx.tcx()));
        let ty::FnDef(def_id, _) = *ty.kind() else { return None };
        Some(rustc_middle::ty::print::with_no_trimmed_paths!(
            self.cx.tcx().def_path_str(def_id)
        ))
    }

    fn callee_is(&self, func: &mir::Operand<'tcx>, names: &[&str]) -> bool {
        let Some(s) = self.callee_def_path(func) else { return false };
        let name = s.rsplit("::").next().unwrap_or("");
        names.iter().any(|n| *n == name)
    }

    /// Byte-offset slot (base, off) for an indexed dest. None for a plain named
    /// local / field (those keep mem.store_into).
    fn store_into_place_slot(
        &mut self,
        bx: &mut Bx,
        place: mir::Place<'tcx>,
    ) -> Option<(Bx::Value, Bx::Value)> {
        let tcx = self.cx.tcx();
        let mut ty = self.monomorphize(self.mir.local_decls[place.local].ty);
        let mut base_len = 0usize;
        let mut saw_index = false;
        let mut const_off: u64 = 0;
        let mut var_terms: Vec<(mir::Local, u64)> = Vec::new();
        for (i, elem) in place.projection.iter().enumerate() {
            match elem {
                mir::ProjectionElem::Deref => {
                    match ty.builtin_deref(true) {
                        Some(inner) => ty = self.monomorphize(inner),
                        None => return None,
                    }
                    if !saw_index {
                        base_len = i + 1;
                    }
                }
                mir::ProjectionElem::Field(f, _) => {
                    let layout = self.cx.layout_of(ty);
                    let off = layout.fields.offset(f.as_usize()).bytes();
                    ty = match ty.kind() {
                        ty::Adt(def, args) => def
                            .all_fields()
                            .nth(f.index())
                            .map(|fd| self.monomorphize(fd.ty(tcx, args).skip_norm_wip()))
                            .unwrap_or(ty),
                        ty::Tuple(ts) => ts.get(f.index()).copied().map(|t| self.monomorphize(t)).unwrap_or(ty),
                        _ => ty,
                    };
                    if saw_index {
                        const_off = const_off.saturating_add(off);
                    } else {
                        base_len = i + 1;
                    }
                }
                mir::ProjectionElem::Index(local) => {
                    let elem_ty = ty.builtin_index()?;
                    let stride = self.cx.layout_of(self.monomorphize(elem_ty)).size.bytes();
                    saw_index = true;
                    var_terms.push((local, stride));
                    ty = self.monomorphize(elem_ty);
                }
                mir::ProjectionElem::ConstantIndex { offset, .. } => {
                    let elem_ty = ty.builtin_index()?;
                    let stride = self.cx.layout_of(self.monomorphize(elem_ty)).size.bytes();
                    saw_index = true;
                    const_off = const_off.saturating_add(offset.saturating_mul(stride));
                    ty = self.monomorphize(elem_ty);
                }
                mir::ProjectionElem::Downcast(_, _)
                | mir::ProjectionElem::UnwrapUnsafeBinder(_) => {}
                mir::ProjectionElem::Subslice { .. }
                | mir::ProjectionElem::OpaqueCast(_)
                | mir::ProjectionElem::PhantomDeref => return None,
            }
        }
        if !saw_index {
            return None;
        }
        let base_place = mir::Place { local: place.local, projection: tcx.mk_place_elems(&place.projection[..base_len]) };
        let mut base = self.codegen_place(bx, base_place.as_ref()).val.llval;
        if let Some((buf, _, _)) = self.store_into_vec_header_from_local(bx, place.local) {
            base = buf;
        }
        let mut off = bx.const_usize(const_off);
        for (local, stride) in var_terms {
            let idx_op = self.codegen_operand(bx, &mir::Operand::Copy(local.into()));
            let crate::mir::operand::OperandValue::Immediate(idx) = idx_op.val else {
                return None;
            };
            let term = bx.unchecked_sumul(idx, bx.const_usize(stride));
            off = bx.add(off, term);
        }
        Some((base, off))
    }

    fn store_into_operand_slot(
        &mut self,
        bx: &mut Bx,
        op: &mir::Operand<'tcx>,
        seen: &mut rustc_data_structures::fx::FxHashSet<mir::Local>,
    ) -> Option<(Bx::Value, Bx::Value)> {
        let (mir::Operand::Copy(p) | mir::Operand::Move(p)) = *op else { return None };
        if !p.projection.is_empty() {
            if let Some(s) = self.store_into_place_slot(bx, p) {
                return Some(s);
            }
            if matches!(p.projection.first(), Some(mir::ProjectionElem::Deref))
                && p.projection.len() == 1
            {
                return self.store_into_local_slot(bx, p.local, seen);
            }
            return None;
        }
        self.store_into_local_slot(bx, p.local, seen)
    }

    fn store_into_local_slot(
        &mut self,
        bx: &mut Bx,
        local: mir::Local,
        seen: &mut rustc_data_structures::fx::FxHashSet<mir::Local>,
    ) -> Option<(Bx::Value, Bx::Value)> {
        if !seen.insert(local) {
            return None;
        }
        let pointee = self.monomorphize(self.mir.local_decls[local].ty);
        let mut found = None;
        for bb in self.mir.basic_blocks.iter() {
            for stmt in &bb.statements {
                let mir::StatementKind::Assign(assign) = &stmt.kind else { continue };
                if assign.0.as_local() != Some(local) {
                    continue;
                }
                found = self.store_into_rvalue_slot(bx, &assign.1, pointee, seen);
                if found.is_some() {
                    return found;
                }
            }
            if let mir::TerminatorKind::Call { func, args, destination, .. } = &bb.terminator().kind
            {
                if destination.as_local() != Some(local) {
                    continue;
                }
                found = self.store_into_call_slot(bx, func, args, pointee, seen);
                if found.is_some() {
                    return found;
                }
            }
        }
        found
    }

    fn store_into_rvalue_slot(
        &mut self,
        bx: &mut Bx,
        rvalue: &Rvalue<'tcx>,
        pointee: Ty<'tcx>,
        seen: &mut rustc_data_structures::fx::FxHashSet<mir::Local>,
    ) -> Option<(Bx::Value, Bx::Value)> {
        match rvalue {
            Rvalue::Use(op, _) | Rvalue::Cast(_, op, _) => self.store_into_operand_slot(bx, op, seen),
            Rvalue::Ref(_, _, p) | Rvalue::RawPtr(_, p) => self.store_into_place_slot(bx, *p).or_else(|| {
                if p.projection.is_empty() {
                    self.store_into_local_slot(bx, p.local, seen)
                } else {
                    None
                }
            }),
            Rvalue::BinaryOp(op, operands)
                if matches!(
                    *op,
                    mir::BinOp::Offset | mir::BinOp::Add | mir::BinOp::AddUnchecked
                ) =>
            {
                let stride = self.ptr_pointee_size(pointee)?;
                let (base, base_off) = match self.store_into_operand_slot(bx, &operands.0, seen) {
                    Some(s) => s,
                    None => {
                        let b = self.codegen_operand(bx, &operands.0);
                        match b.val {
                            crate::mir::operand::OperandValue::Immediate(v) => (v, bx.const_usize(0)),
                            crate::mir::operand::OperandValue::Pair(v, _) => (v, bx.const_usize(0)),
                            crate::mir::operand::OperandValue::Ref(pl) => (pl.llval, bx.const_usize(0)),
                            crate::mir::operand::OperandValue::ZeroSized => return None,
                        }
                    }
                };
                let idx_op = self.codegen_operand(bx, &operands.1);
                let crate::mir::operand::OperandValue::Immediate(idx) = idx_op.val else {
                    return None;
                };
                let term = bx.unchecked_sumul(idx, bx.const_usize(stride));
                Some((base, bx.add(base_off, term)))
            }
            _ => None,
        }
    }

    fn store_into_call_slot(
        &mut self,
        bx: &mut Bx,
        func: &mir::Operand<'tcx>,
        args: &[rustc_span::Spanned<mir::Operand<'tcx>>],
        pointee: Ty<'tcx>,
        seen: &mut rustc_data_structures::fx::FxHashSet<mir::Local>,
    ) -> Option<(Bx::Value, Bx::Value)> {
        if self.callee_is(func, &["add", "offset", "wrapping_add", "wrapping_offset"])
            && args.len() >= 2
        {
            let stride = self.ptr_pointee_size(pointee).or_else(|| {
                self.ptr_pointee_size(self.monomorphize(args[0].node.ty(self.mir, self.cx.tcx())))
            })?;
            let (base, base_off) = match self.store_into_operand_slot(bx, &args[0].node, seen) {
                Some(s) => s,
                None => {
                    let b = self.codegen_operand(bx, &args[0].node);
                    match b.val {
                        crate::mir::operand::OperandValue::Immediate(v) => (v, bx.const_usize(0)),
                        crate::mir::operand::OperandValue::Pair(v, _) => (v, bx.const_usize(0)),
                        crate::mir::operand::OperandValue::Ref(pl) => (pl.llval, bx.const_usize(0)),
                        _ => return None,
                    }
                }
            };
            let idx_op = self.codegen_operand(bx, &args[1].node);
            let crate::mir::operand::OperandValue::Immediate(idx) = idx_op.val else {
                return None;
            };
            let term = bx.unchecked_sumul(idx, bx.const_usize(stride));
            return Some((base, bx.add(base_off, term)));
        }
        if self.callee_is(func, &["get_unchecked_mut", "index_mut", "get_mut"]) && args.len() >= 2
        {
            let recv_ty = self.monomorphize(args[0].node.ty(self.mir, self.cx.tcx()));
            let stride = self.slice_elem_size(recv_ty).or_else(|| self.ptr_pointee_size(pointee))?;
            let base = if let Some((buf, _, st)) = self.store_into_vec_header(bx, &args[0].node) {
                let _ = st;
                buf
            } else {
                match self.codegen_operand(bx, &args[0].node).val {
                    crate::mir::operand::OperandValue::Immediate(v) => v,
                    crate::mir::operand::OperandValue::Pair(v, _) => v,
                    crate::mir::operand::OperandValue::Ref(pl) => pl.llval,
                    _ => return None,
                }
            };
            let idx_op = self.codegen_operand(bx, &args[1].node);
            let crate::mir::operand::OperandValue::Immediate(idx) = idx_op.val else {
                return None;
            };
            let off = bx.unchecked_sumul(idx, bx.const_usize(stride));
            return Some((base, off));
        }
        if self.callee_is(func, &["as_mut_ptr", "as_ptr"]) && args.len() >= 1 {
            // Buffer pointer itself; a later offset composes. Alone this is not
            // an indexed slot.
            return None;
        }
        None
    }


    /// If `ty` (after peeling refs / raw pointers) is `Vec<T>`, return `T`.
    fn store_into_vec_elem_ty(&self, ty: Ty<'tcx>) -> Option<Ty<'tcx>> {
        let mut ty = self.monomorphize(ty);
        for _ in 0..4 {
            if let Some(inner) = ty.builtin_deref(true) {
                ty = self.monomorphize(inner);
                continue;
            }
            break;
        }
        self.store_into_bare_vec_elem_ty(ty)
    }

    /// `Vec<T>` itself, not a reference or pointer to one.
    fn store_into_bare_vec_elem_ty(&self, ty: Ty<'tcx>) -> Option<Ty<'tcx>> {
        let ty = self.monomorphize(ty);
        if let ty::Adt(def, args) = *ty.kind()
            && self.cx.tcx().is_diagnostic_item(rustc_span::sym::Vec, def.did())
        {
            return Some(self.monomorphize(args.type_at(0)));
        }
        None
    }

    /// Trace an operand / place / local back to a nameable local `Vec` (not an
    /// argument or static). Walks `&mut v`, transmutes, and `*mut [T] from (ptr, len)`
    /// aggregates produced by MIR-inlined `IndexMut`.
    fn store_into_vec_local_from_operand(
        &self,
        op: &mir::Operand<'tcx>,
        seen: &mut rustc_data_structures::fx::FxHashSet<mir::Local>,
    ) -> Option<mir::Local> {
        match op {
            mir::Operand::Copy(p) | mir::Operand::Move(p) => self.store_into_vec_local_from_place(*p, seen),
            mir::Operand::Constant(_) | mir::Operand::RuntimeChecks(_) => None,
        }
    }

    fn store_into_vec_local_from_place(
        &self,
        p: mir::Place<'tcx>,
        seen: &mut rustc_data_structures::fx::FxHashSet<mir::Local>,
    ) -> Option<mir::Local> {
        let local_ty = self.monomorphize(self.mir.local_decls[p.local].ty);
        // Only the Vec alloca itself (possibly with field projections into
        // buf/ptr). A `&mut Vec` local must be walked to the referenced Vec;
        // treating the reference as the Vec makes load_vec_header fail
        // (no Place / no len field).
        if self.store_into_bare_vec_elem_ty(local_ty).is_some() {
            if p.local.index() <= self.mir.arg_count {
                return None;
            }
            return Some(p.local);
        }
        if p.projection.first().is_some_and(|e| matches!(e, mir::ProjectionElem::Deref))
            || p.projection.is_empty()
        {
            return self.store_into_vec_local_from_ssa(p.local, seen);
        }
        None
    }

    fn store_into_vec_local_from_ssa(
        &self,
        local: mir::Local,
        seen: &mut rustc_data_structures::fx::FxHashSet<mir::Local>,
    ) -> Option<mir::Local> {
        if !seen.insert(local) {
            return None;
        }
        if local.index() <= self.mir.arg_count {
            return None;
        }
        if self.store_into_bare_vec_elem_ty(self.monomorphize(self.mir.local_decls[local].ty)).is_some()
        {
            return Some(local);
        }
        for bb in self.mir.basic_blocks.iter() {
            for stmt in &bb.statements {
                let mir::StatementKind::Assign(assign) = &stmt.kind else { continue };
                if assign.0.as_local() != Some(local) {
                    continue;
                }
                if let Some(v) = self.store_into_vec_local_from_rvalue(&assign.1, seen) {
                    return Some(v);
                }
            }
            if let mir::TerminatorKind::Call { func, args, destination, .. } = &bb.terminator().kind
                && destination.as_local() == Some(local)
            {
                if self.callee_is(
                    func,
                    &[
                        "as_mut_ptr",
                        "as_ptr",
                        "as_mut_slice",
                        "as_slice",
                        "index_mut",
                        "index",
                        "get_mut",
                        "get_unchecked_mut",
                        "deref",
                        "deref_mut",
                    ],
                ) && let Some(a0) = args.first()
                {
                    if let Some(v) = self.store_into_vec_local_from_operand(&a0.node, seen) {
                        return Some(v);
                    }
                }
            }
        }
        None
    }

    fn store_into_vec_local_from_rvalue(
        &self,
        rvalue: &Rvalue<'tcx>,
        seen: &mut rustc_data_structures::fx::FxHashSet<mir::Local>,
    ) -> Option<mir::Local> {
        match rvalue {
            Rvalue::Use(op, _) | Rvalue::Cast(_, op, _) => {
                self.store_into_vec_local_from_operand(op, seen)
            }
            Rvalue::Ref(_, _, p) | Rvalue::RawPtr(_, p) => {
                self.store_into_vec_local_from_place(*p, seen)
            }
            Rvalue::Aggregate(kind, ops) if matches!(**kind, mir::AggregateKind::RawPtr(..)) => {
                ops.iter().next().and_then(|op| self.store_into_vec_local_from_operand(op, seen))
            }
            _ => None,
        }
    }

    /// Load the current heap buffer pointer, `len`, and element stride of a
    /// nameable local `Vec` (post-call, so after any grow that `push` did).
    fn store_into_load_vec_header(
        &mut self,
        bx: &mut Bx,
        vec_local: mir::Local,
    ) -> Option<(Bx::Value, Bx::Value, u64)> {
        let LocalRef::Place(vec_pr) = self.locals[vec_local] else {
            return None;
        };
        let vec_ty = self.monomorphize(self.mir.local_decls[vec_local].ty);
        let elem_ty = self.store_into_vec_elem_ty(vec_ty)?;
        let stride = self.cx.layout_of(elem_ty).size.bytes();
        if stride == 0 {
            return None;
        }
        let ptr_off = self.loan_into_ptr_offset(vec_ty)?;
        let layout = self.cx.layout_of(vec_ty);
        if layout.fields.count() < 2 {
            return None;
        }
        let ptr_align = bx.data_layout().pointer_align().abi;
        let buf_addr = if ptr_off == 0 {
            vec_pr.val.llval
        } else {
            bx.inbounds_ptradd(vec_pr.val.llval, bx.const_usize(ptr_off))
        };
        let buf = bx.load(bx.type_ptr(), buf_addr, ptr_align);
        let len_off = layout.fields.offset(1).bytes();
        let len_layout = layout.field(self.cx, 1);
        let len_addr = if len_off == 0 {
            vec_pr.val.llval
        } else {
            bx.inbounds_ptradd(vec_pr.val.llval, bx.const_usize(len_off))
        };
        let len = bx.load(bx.type_isize(), len_addr, len_layout.align.abi);
        Some((buf, len, stride))
    }

    fn store_into_vec_header(
        &mut self,
        bx: &mut Bx,
        op: &mir::Operand<'tcx>,
    ) -> Option<(Bx::Value, Bx::Value, u64)> {
        let vec_local = self.store_into_vec_local_from_operand(op, &mut Default::default())?;
        self.store_into_load_vec_header(bx, vec_local)
    }

    fn store_into_vec_header_from_local(
        &mut self,
        bx: &mut Bx,
        local: mir::Local,
    ) -> Option<(Bx::Value, Bx::Value, u64)> {
        let vec_local = self.store_into_vec_local_from_ssa(local, &mut Default::default())?;
        self.store_into_load_vec_header(bx, vec_local)
    }

    /// Emit store_into facts only outside core/alloc/compiler_builtins
    /// and only in functions where a later wipe is possible.
    ///
    /// Facts in core/alloc persist into every rustc crate and perturb
    /// mid-end even when no wipe is planted (B2a r1/r2: +0.53% bench,
    /// store_into_nulls=0). Gadget coverage is in the user crate.
    ///
    /// Debug/Display::fmt and rust_begin_unwind / panic_impl only format
    /// or abort: their dests are frame temps that die with the function,
    /// and there is no reachable mem.free of the stored cap.
    fn store_into_enabled(&self) -> bool {
        if !self.mem_annotate() || !self.cx.tcx().sess.opts.unstable_opts.cheri_store_into {
            return false;
        }
        let tcx = self.cx.tcx();
        let name = tcx.crate_name(rustc_span::def_id::LOCAL_CRATE);
        if matches!(name.as_str(), "core" | "alloc" | "compiler_builtins") {
            return false;
        }
        self.store_into_fn_ok()
    }

    /// Debug/Display formatting and the panic hook cannot source a B2a
    /// wipe (no reachable mem.free of the stored cap; dest dies here).
    ///
    /// Also skip functions this crate did not define. Generic methods
    /// from smallvec / base64 / alloc monomorphized into a bench CGU
    /// emitted store_into on working pointers (`len_ptr`, `ptr`, the
    /// `triple_mut` return) that can never be wiped (late pass: all
    /// unready, nulls=0) but still order against `mem.last_use` and
    /// reshape the inline-vs-heap CFG of `sv_insert_remove` (+30 B)
    /// and `SmallVec::try_grow` (+2 B). Gadget facts are emitted in
    /// the user crate, including `ptr::read`/`ptr::write` at the
    /// call site.
    fn store_into_fn_ok(&self) -> bool {
        let tcx = self.cx.tcx();
        let def_id = self.instance.def_id();
        if !def_id.is_local() {
            return false;
        }
        if tcx.lang_items().panic_impl() == Some(def_id) {
            return false;
        }
        // Closures and other nameless items have no item_name (ICE).
        let Some(name) = tcx.opt_item_name(def_id) else {
            return true;
        };
        if name.as_str() == "rust_begin_unwind" {
            return false;
        }
        if name.as_str() != "fmt" {
            return true;
        }
        let Some(impl_id) = tcx.impl_of_assoc(def_id) else {
            return true;
        };
        let Some(trait_ref) = tcx.impl_opt_trait_ref(impl_id) else {
            return true;
        };
        let trait_id = trait_ref.skip_binder().def_id;

        !tcx.is_diagnostic_item(rustc_span::sym::Debug, trait_id)
            && !tcx.is_diagnostic_item(rustc_span::sym::Display, trait_id)
    }

    /// [LLM-generated] M7.1d B3a: emit borrow/retain facts on data-cap
    /// arguments of an `extern "C"` call. The late pass inserts candperm.
    pub(crate) fn mem_ffi_prepare(&mut self, bx: &mut Bx, fn_abi: &FnAbi<'tcx, Ty<'tcx>>, instance: Option<Instance<'tcx>>) {
        if !self.ffi_narrow_enabled() {
            return;
        }
        if fn_abi.conv != CanonAbi::C {
            return;
        }
        if let Some(inst) = instance {
            if self.ffi_callee_excluded(inst) {
                return;
            }
        }
        let override_borrow = instance.map(|i| self.ffi_item_has_attr(i.def_id(), sym::ffi_borrow)).unwrap_or(false);
        let override_retain = instance.map(|i| self.ffi_item_has_attr(i.def_id(), sym::ffi_retain)).unwrap_or(false);
        let sret = if fn_abi.ret.is_indirect() { 1u32 } else { 0 };
        let mut llvm_i = sret;
        for (mir_i, arg) in fn_abi.args.iter().enumerate() {
            let Some((width, cap_off)) = Self::ffi_llvm_arg_span(&arg.mode) else {
                return;
            };
            if let Some(off) = cap_off {
                let ty = self.monomorphize(arg.layout.ty);
                if self.is_store_into_cap_ty(ty) {
                    let from_into_raw = self.mem_store_into_args.get(mir_i)
                        .is_some_and(|op| self.operand_from_into_raw(op, &mut Default::default()));
                    let (retain, status) = if override_borrow {
                        (false, FfiOwnStatus::Src)
                    } else if override_retain {
                        (true, FfiOwnStatus::Src)
                    } else if from_into_raw {
                        (true, FfiOwnStatus::Type)
                    } else if matches!(ty.kind(), ty::Ref(..)) {
                        (false, FfiOwnStatus::Type)
                    } else {
                        (false, FfiOwnStatus::Default)
                    };
                    // A `valid_box` contract on the same raw pointer also carries the
                    // allocator family ("mem.own" is one attribute per argument).
                    // [LLM-generated] ABI u0.2 5.5: an ownership entry at a call site names
                    // its family. A pointer from `into_raw` came from the Global allocator
                    // (`Box::into_raw` exists only for `Box<T>`, i.e. `Box<T, Global>`), so
                    // it says fam=__rust_alloc and the link check / LLVM family check can
                    // compare it with the callee's consume (e.g. a C callee that frees it).
                    let family = match &arg.mode {
                        PassMode::Direct(a) | PassMode::Pair(a, _) => {
                            a.regular.contains(ArgAttribute::BoxFamily)
                        }
                        _ => false,
                    } || (from_into_raw && !override_borrow && !override_retain);
                    bx.mem_pending_param_attr(
                        llvm_i + off,
                        "mem.own",
                        ffi_own_value(retain, family, status),
                    );
                }
            }
            llvm_i += width;
        }
        // [LLM-generated] Return-side ownership marker (see the module doc).
        if !fn_abi.ret.is_indirect() && matches!(fn_abi.ret.mode, PassMode::Direct(_)) {
            let ret_ty = self.monomorphize(fn_abi.ret.layout.ty);
            if self.is_store_into_cap_ty(ret_ty) {
                let ret_own = instance
                    .map(|i| self.ffi_item_has_attr(i.def_id(), sym::ffi_ret_own))
                    .unwrap_or(false);
                bx.mem_pending_ret_attr(
                    "mem.own",
                    if ret_own { "k=own,st=assumed,org=src" } else { "k=borrowed,st=assumed" },
                );
            }
        }
    }

    fn ffi_narrow_enabled(&self) -> bool {
        if !self.mem_annotate() || !self.cx.tcx().sess.opts.unstable_opts.cheri_ffi_narrow {
            return false;
        }
        let tcx = self.cx.tcx();
        let name = tcx.crate_name(rustc_span::def_id::LOCAL_CRATE);
        if matches!(name.as_str(), "core" | "alloc" | "compiler_builtins") {
            return false;
        }
        self.store_into_fn_ok()
    }

    fn ffi_callee_excluded(&self, inst: Instance<'tcx>) -> bool {
        let tcx = self.cx.tcx();
        let def_id = inst.def_id();
        if tcx.def_kind(def_id).has_codegen_attrs() {
            let flags = tcx.codegen_instance_attrs(inst.def).flags;
            if flags.intersects(
                CodegenFnAttrFlags::ALLOCATOR
                    | CodegenFnAttrFlags::DEALLOCATOR
                    | CodegenFnAttrFlags::REALLOCATOR
                    | CodegenFnAttrFlags::ALLOCATOR_ZEROED,
            ) {
                return true;
            }
        }
        let s = rustc_middle::ty::print::with_no_trimmed_paths!(tcx.def_path_str(def_id));
        let name = s.rsplit("::").next().unwrap_or("");
        matches!(
            name,
            "memcpy"
                | "memmove"
                | "memset"
                | "bcopy"
                | "bzero"
                | "__memcpy"
                | "__memmove"
                | "__memset"
                | "__memcpy_chk"
                | "__memmove_chk"
                | "__memset_chk"
        )
    }

    fn ffi_item_has_attr(&self, def_id: DefId, name: Symbol) -> bool {
        let tcx = self.cx.tcx();
        let path = [sym::cheri, name];
        if tcx.get_attrs_by_path(def_id, &path).next().is_some() {
            return true;
        }
        if let Some(parent) = tcx.opt_parent(def_id)
            && tcx.def_kind(parent) == DefKind::ForeignMod
            && tcx.get_attrs_by_path(parent, &path).next().is_some()
        {
            return true;
        }
        false
    }

    /// Width of this ABI mode in LLVM call arguments, and the offset of a
    /// by-value data-cap operand if this mode can carry one. `None` width
    /// means the layout is too unusual to index safely: emit no facts on
    /// this call.
    fn ffi_llvm_arg_span(mode: &PassMode) -> Option<(u32, Option<u32>)> {
        match mode {
            PassMode::Ignore => Some((0, None)),
            PassMode::Direct(_) => Some((1, Some(0))),
            PassMode::Pair(..) => Some((2, Some(0))),
            PassMode::Indirect { meta_attrs: Some(_), .. } => Some((2, None)),
            PassMode::Indirect { meta_attrs: None, .. } => Some((1, None)),
            PassMode::Cast { pad_i32_count, .. } => {
                // pad undefs plus one scratch / register group. Do not
                // treat the scratch pointer as a cap value (B3b).
                Some((u32::from(*pad_i32_count) + 1, None))
            }
        }
    }

    fn operand_from_into_raw(&self, op: &mir::Operand<'tcx>, seen: &mut FxHashSet<mir::Local>) -> bool {
        match op {
            // Inlined `Box::into_raw` / `ManuallyDrop` leaves a `move` of
            // field 0 (`Unique`) of the `Box`. A borrow is a `copy` of the
            // same field and must not be treated as retain.
            mir::Operand::Move(p) if self.place_is_inlined_into_raw_move(*p) => true,
            mir::Operand::Copy(p) | mir::Operand::Move(p) => self.place_from_into_raw(*p, seen),
            mir::Operand::Constant(_) | mir::Operand::RuntimeChecks(_) => false,
        }
    }

    /// True when `place` is field 0 of a `Box`, `Unique`, or `ManuallyDrop` of
    /// those (the residual MIR of an inlined `into_raw`).
    fn place_is_inlined_into_raw_move(&self, place: mir::Place<'tcx>) -> bool {
        let tcx = self.cx.tcx();
        let mut ty = self.monomorphize(self.mir.local_decls[place.local].ty);
        for elem in place.projection.iter() {
            match elem {
                mir::ProjectionElem::Deref => match ty.builtin_deref(true) {
                    Some(inner) => ty = self.monomorphize(inner),
                    None => return false,
                },
                mir::ProjectionElem::Field(f, _) => {
                    if f.index() == 0 && self.ty_is_into_raw_container(ty) {
                        return true;
                    }
                    ty = match ty.kind() {
                        ty::Adt(def, args) => def
                            .all_fields()
                            .nth(f.index())
                            .map(|fd| fd.ty(tcx, args).skip_norm_wip())
                            .unwrap_or(ty),
                        ty::Tuple(ts) => ts.get(f.index()).copied().unwrap_or(ty),
                        _ => return false,
                    };
                    ty = self.monomorphize(ty);
                }
                mir::ProjectionElem::Downcast(_, _)
                | mir::ProjectionElem::UnwrapUnsafeBinder(_) => {}
                _ => return false,
            }
        }
        false
    }

    fn ty_is_into_raw_container(&self, ty: Ty<'tcx>) -> bool {
        if ty.is_box() {
            return true;
        }
        let ty::Adt(def, args) = *ty.kind() else { return false };
        let tcx = self.cx.tcx();
        if tcx.is_lang_item(def.did(), rustc_hir::attrs::lang_items::LangItem::ManuallyDrop) {
            return args
                .types()
                .next()
                .is_some_and(|inner| self.ty_is_into_raw_container(self.monomorphize(inner)));
        }
        let s = rustc_middle::ty::print::with_no_trimmed_paths!(tcx.def_path_str(def.did()));
        s.ends_with("ptr::Unique")
    }

    fn place_from_into_raw(&self, place: mir::Place<'tcx>, seen: &mut FxHashSet<mir::Local>) -> bool {
        if !seen.insert(place.local) {
            return false;
        }
        if place.projection.iter().any(|e| {
            matches!(
                e,
                mir::ProjectionElem::Field(..)
                    | mir::ProjectionElem::Index(_)
                    | mir::ProjectionElem::ConstantIndex { .. }
                    | mir::ProjectionElem::Subslice { .. }
            )
        }) {
            // A field/element of an into_raw result is not itself the hand-off.
            // Still allow Deref / Downcast / Unwrap / Subtype wrappers.
        }
        self.ssa_from_into_raw(place.local, seen)
    }

    fn ssa_from_into_raw(&self, local: mir::Local, seen: &mut FxHashSet<mir::Local>) -> bool {
        if local == mir::RETURN_PLACE {
            return false;
        }
        for bb in self.mir.basic_blocks.iter() {
            if let Some(term) = &bb.terminator
                && let mir::TerminatorKind::Call { func, destination, .. } = &term.kind
                && destination.local == local
                && destination.projection.is_empty()
                && self.func_is_into_raw(func)
            {
                return true;
            }
            for stmt in &bb.statements {
                if let StatementKind::Assign(assign) = &stmt.kind
                    && assign.0.local == local
                    && assign.0.projection.is_empty()
                {
                    if self.rvalue_from_into_raw(&assign.1, seen) {
                        return true;
                    }
                }
            }
        }
        false
    }

    fn rvalue_from_into_raw(&self, rvalue: &Rvalue<'tcx>, seen: &mut FxHashSet<mir::Local>) -> bool {
        match rvalue {
            Rvalue::Use(op, _) | Rvalue::Cast(_, op, _) => self.operand_from_into_raw(op, seen),
            Rvalue::Ref(_, _, p) | Rvalue::RawPtr(_, p) => self.place_from_into_raw(*p, seen),
            _ => false,
        }
    }

    fn func_is_into_raw(&self, func: &mir::Operand<'tcx>) -> bool {
        let mir::Operand::Constant(c) = func else { return false };
        let ty::FnDef(def_id, _) = *c.const_.ty().kind() else { return false };
        let s = rustc_middle::ty::print::with_no_trimmed_paths!(self.cx.tcx().def_path_str(def_id));
        let name = s.rsplit("::").next().unwrap_or("");
        name == "into_raw"
    }

    /// M7.1d B2a: after a store of a capability into a nameable local dest,
    /// emit `mem.store_into`(dest, cap). The late pass decides whether to null
    /// it at the source `mem.free`. rustc does not clear.
    pub(crate) fn mem_store_into_after_assign(
        &mut self,
        bx: &mut Bx,
        place: &mir::Place<'tcx>,
        rvalue: &Rvalue<'tcx>,
    ) {
        if !self.store_into_enabled() {
            return;
        }
        // Whole-struct / tuple aggregate: fact each capability field of a
        // nameable local. Enums, unions, closures and raw-ptr aggregates are
        // skipped: projecting fields on an enum layout ICEs (tag is field 0).
        if let Rvalue::Aggregate(kind, fields) = rvalue {
            self.mem_store_into_aggregate(bx, place, kind, fields);
            return;
        }
        let ty = self.monomorphize(place.ty(&self.mir.local_decls, bx.tcx()).ty);
        // [LLM-generated] M7.2k: also a whole-value copy of a pointer-scalar wrapper
        // (`Option<&T>`, `NonNull<T>`), e.g. `*q = move tmp` after an inlined
        // `Option::replace`.
        let wrapper = self.cx.tcx().sess.opts.unstable_opts.cheri_stores_into_marks_aggregate
            && matches!(rvalue, Rvalue::Use(..) | Rvalue::Cast(mir::CastKind::Transmute, ..))
            && self.is_scalar_cap_wrapper(bx, ty, 0);
        if !wrapper && !self.is_store_into_cap_ty(ty) {
            return;
        }
        if !self.store_into_dest_ok(*place) {
            self.mem_stats.store_into_skipped += 1;
            return;
        }
        let Some(dest) = self.store_into_dest_ptr(bx, *place) else {
            self.mem_stats.store_into_skipped += 1;
            return;
        };
        let Some(cap) = self.store_into_cap_val(bx, rvalue) else {
            self.mem_stats.store_into_skipped += 1;
            return;
        };
        let mut slot = self.store_into_place_slot(bx, *place);
        if slot.is_none()
            && place.projection.len() == 1
            && matches!(place.projection[0], mir::ProjectionElem::Deref)
        {
            slot = self.store_into_local_slot(bx, place.local, &mut Default::default());
        }
        self.store_into_emit(bx, dest, cap, slot);
    }

    fn mem_store_into_aggregate(
        &mut self,
        bx: &mut Bx,
        place: &mir::Place<'tcx>,
        kind: &mir::AggregateKind<'tcx>,
        fields: &rustc_index::IndexVec<rustc_abi::FieldIdx, mir::Operand<'tcx>>,
    ) {
        let kind_ok = match kind {
            mir::AggregateKind::Adt(def, ..) if self.cx.tcx().adt_def(*def).is_struct() => true,
            mir::AggregateKind::Tuple => true,
            _ => false,
        };
        if !kind_ok {
            // [LLM-generated] M7.2k: an enum variant or union whose whole value is one
            // pointer scalar (`Some(&x)`, `MaybeUninit { value }`): fact the pointer
            // field at the dest itself (offset 0), without projecting the layout.
            if matches!(kind, mir::AggregateKind::Adt(..))
                && self.cx.tcx().sess.opts.unstable_opts.cheri_stores_into_marks_aggregate
            {
                self.mem_store_into_scalar_aggregate(bx, place, fields);
            }
            return;
        }
        if !self.store_into_dest_ok(*place) {
            self.mem_stats.store_into_skipped += 1;
            return;
        }
        if !matches!(self.locals[place.local], LocalRef::Place(_) | LocalRef::UnsizedPlace(_))
            && !place.is_indirect()
        {
            self.mem_stats.store_into_skipped += 1;
            return;
        }
        let dest_pr = self.codegen_place(bx, place.as_ref());
        let nfields = dest_pr.layout.fields.count();
        if nfields == 0 {
            self.mem_stats.store_into_skipped += 1;
            return;
        }
        let mut emitted = false;
        for (i, op) in fields.iter_enumerated() {
            if i.as_usize() >= nfields {
                continue;
            }
            let flayout = dest_pr.layout.field(bx.cx(), i.as_usize());
            if !self.is_store_into_cap_ty(flayout.ty) {
                continue;
            }
            let field_pr = dest_pr.project_field(bx, i.as_usize());
            let cap_op = self.codegen_operand(bx, op);
            let Some(cap) = self.store_into_operand_cap(cap_op) else { continue };
            let slot = self.store_into_place_slot(bx, *place);
            self.store_into_emit(bx, field_pr.val.llval, cap, slot);
            emitted = true;
        }
        if !emitted {
            self.mem_stats.store_into_skipped += 1;
        }
    }

    /// [LLM-generated] M7.2k: a non-`Box` ADT whose layout is one pointer scalar and
    /// whose only non-ZST field (in its one data-carrying variant) is a capability
    /// (`is_store_into_cap_ty`) or again such a wrapper: `Option<&T>`, `NonNull<T>`,
    /// `Option<NonNull<T>>`. Not `Option<fn()>`, not `Box` / `Option<Box<T>>`.
    fn is_scalar_cap_wrapper(&self, bx: &Bx, ty: Ty<'tcx>, depth: u32) -> bool {
        let ty = self.monomorphize(ty);
        let ty::Adt(def, args) = *ty.kind() else { return false };
        if depth > 4 || ty.is_box() {
            return false;
        }
        let layout = bx.cx().layout_of(ty);
        if !matches!(layout.backend_repr, rustc_abi::BackendRepr::Scalar(s)
            if matches!(s.primitive(), rustc_abi::Primitive::Pointer(_)))
        {
            return false;
        }
        let tcx = bx.tcx();
        let fty_of = |f: &ty::FieldDef| {
            tcx.normalize_erasing_regions(
                ty::TypingEnv::fully_monomorphized(),
                ty::Unnormalized::new_wip(f.ty(tcx, args).skip_norm_wip()),
            )
        };
        let mut data = def.all_fields().filter(|f| !bx.cx().layout_of(fty_of(f)).is_zst());
        let (Some(f), None) = (data.next(), data.next()) else { return false };
        let fty = fty_of(f);
        if fty.is_fn_ptr() {
            return false;
        }
        self.is_store_into_cap_ty(fty) || self.is_scalar_cap_wrapper(bx, fty, depth + 1)
    }

    /// [LLM-generated] M7.2k: `place = Variant(op)` / `Union { f: op }` where the
    /// value's layout is a single pointer scalar and exactly one field is a
    /// capability (a pointer, reference, `MaybeUninit` / `ManuallyDrop` of one; not
    /// a fn pointer): that field is the whole scalar, at offset 0 of the dest.
    fn mem_store_into_scalar_aggregate(
        &mut self,
        bx: &mut Bx,
        place: &mir::Place<'tcx>,
        fields: &rustc_index::IndexVec<rustc_abi::FieldIdx, mir::Operand<'tcx>>,
    ) {
        let ty = self.monomorphize(place.ty(&self.mir.local_decls, bx.tcx()).ty);
        if ty.is_box() || ty.is_fn_ptr() {
            return;
        }
        let layout = bx.cx().layout_of(ty);
        if !matches!(layout.backend_repr, rustc_abi::BackendRepr::Scalar(s)
            if matches!(s.primitive(), rustc_abi::Primitive::Pointer(_)))
        {
            return;
        }
        let tcx = bx.tcx();
        let mut caps = fields.iter().filter(|op| {
            let fty = self.monomorphize(op.ty(&self.mir.local_decls, tcx));
            let fty = match *fty.kind() {
                ty::Adt(def, args) if tcx.lang_items().manually_drop() == Some(def.did()) => {
                    args.type_at(0)
                }
                _ => fty,
            };
            self.is_store_into_cap_ty(fty)
        });
        let (Some(op), None) = (caps.next(), caps.next()) else { return };
        if !self.store_into_dest_ok(*place) {
            self.mem_stats.store_into_skipped += 1;
            return;
        }
        let Some(dest) = self.store_into_dest_ptr(bx, *place) else {
            self.mem_stats.store_into_skipped += 1;
            return;
        };
        let cap_op = self.codegen_operand(bx, op);
        let cap = match self.store_into_operand_cap(cap_op) {
            Some(v) if Self::store_into_value_is_cap(bx, v) => v,
            _ => {
                self.mem_stats.store_into_skipped += 1;
                return;
            }
        };
        let mut slot = self.store_into_place_slot(bx, *place);
        if slot.is_none()
            && place.projection.len() == 1
            && matches!(place.projection[0], mir::ProjectionElem::Deref)
        {
            slot = self.store_into_local_slot(bx, place.local, &mut Default::default());
        }
        self.store_into_emit(bx, dest, cap, slot);
    }

    /// Local, field, or constant-index field of a non-`Box` local; or a store
    /// through a pointer whose MIR origin is such a place (a GEP dest of a
    /// local `Vec` / field address). Not a static, not a `Box` heap, not an
    /// unknown / argument raw pointer.
    fn store_into_dest_ok(&self, place: mir::Place<'tcx>) -> bool {
        let local_ty = self.monomorphize(self.mir.local_decls[place.local].ty);
        if local_ty.is_box() {
            return false;
        }
        let mut ty = local_ty;
        let mut saw_deref = false;
        for elem in place.projection.iter() {
            match elem {
                mir::ProjectionElem::Deref => {
                    if ty.is_box() {
                        return false;
                    }
                    saw_deref = true;
                    match ty.builtin_deref(true) {
                        Some(inner) => ty = inner,
                        None => return false,
                    }
                }
                mir::ProjectionElem::Field(f, _) => {
                    let tcx = self.cx.tcx();
                    ty = match ty.kind() {
                        ty::Adt(def, args) => {
                            def.all_fields().nth(f.index()).map(|fd| fd.ty(tcx, args).skip_norm_wip()).unwrap_or(ty)
                        }
                        ty::Tuple(ts) => ts.get(f.index()).copied().unwrap_or(ty),
                        _ => ty,
                    };
                    ty = self.monomorphize(ty);
                    if ty.is_box() {
                        return false;
                    }
                }
                mir::ProjectionElem::Index(_)
                | mir::ProjectionElem::ConstantIndex { .. }
                | mir::ProjectionElem::Subslice { .. } => {
                    ty = ty.builtin_index().unwrap_or(ty);
                    ty = self.monomorphize(ty);
                }
                mir::ProjectionElem::Downcast(_, _)
                | mir::ProjectionElem::UnwrapUnsafeBinder(_) => {}
                mir::ProjectionElem::OpaqueCast(_)
                | mir::ProjectionElem::PhantomDeref => return false,
            }
        }
        if saw_deref {
            // Deref of a field/index of this local (a Vec buffer, etc.) is a
            // nameable container projection. Deref of a pointer local traces
            // that pointer's origin (ptr::write through &mut local.field).
            if let Some(first) = place.projection.first() {
                if !matches!(first, mir::ProjectionElem::Deref) {
                    return true;
                }
            }
            return self.store_into_ptr_origin_ok(place.local, &mut Default::default());
        }
        true
    }

    fn store_into_ptr_origin_ok(
        &self,
        local: mir::Local,
        seen: &mut rustc_data_structures::fx::FxHashSet<mir::Local>,
    ) -> bool {
        if !seen.insert(local) {
            return false;
        }
        if local.index() <= self.mir.arg_count {
            return false;
        }
        let ty = self.monomorphize(self.mir.local_decls[local].ty);
        if ty.is_box() {
            return false;
        }
        let mut found = false;
        for bb in self.mir.basic_blocks.iter() {
            for stmt in &bb.statements {
                let mir::StatementKind::Assign(assign) = &stmt.kind else { continue };
                if assign.0.as_local() != Some(local) {
                    continue;
                }
                if !self.store_into_rvalue_origin_ok(&assign.1, seen) {
                    return false;
                }
                found = true;
            }
            if let mir::TerminatorKind::Call { func, args, destination, .. } = &bb.terminator().kind
            {
                if destination.as_local() != Some(local) {
                    continue;
                }
                if self.callee_is(
                    func,
                    &[
                        "as_mut_ptr",
                        "as_ptr",
                        "add",
                        "offset",
                        "wrapping_add",
                        "wrapping_offset",
                        "get_unchecked_mut",
                        "index_mut",
                        "get_mut",
                    ],
                ) {
                    let Some(a0) = args.first() else { return false };
                    if !self.store_into_operand_origin_ok(&a0.node, seen) {
                        return false;
                    }
                    found = true;
                    continue;
                }
                return false;
            }
        }
        found
    }

    fn store_into_rvalue_origin_ok(
        &self,
        rvalue: &Rvalue<'tcx>,
        seen: &mut rustc_data_structures::fx::FxHashSet<mir::Local>,
    ) -> bool {
        match rvalue {
            Rvalue::Use(op, _) | Rvalue::Cast(_, op, _) => self.store_into_operand_origin_ok(op, seen),
            Rvalue::Ref(_, _, p) | Rvalue::RawPtr(_, p) => self.store_into_place_origin_ok(*p, seen),
            Rvalue::Aggregate(kind, ops) if matches!(**kind, mir::AggregateKind::RawPtr(..)) => {
                ops.iter().next().is_some_and(|op| self.store_into_operand_origin_ok(op, seen))
            }
            Rvalue::BinaryOp(op, operands)
                if matches!(
                    *op,
                    mir::BinOp::Offset | mir::BinOp::Add | mir::BinOp::AddUnchecked
                ) =>
            {
                self.store_into_operand_origin_ok(&operands.0, seen)
            }
            Rvalue::ThreadLocalRef(_) => false,
            _ => false,
        }
    }

    fn store_into_operand_origin_ok(
        &self,
        op: &mir::Operand<'tcx>,
        seen: &mut rustc_data_structures::fx::FxHashSet<mir::Local>,
    ) -> bool {
        match op {
            mir::Operand::Copy(p) | mir::Operand::Move(p) => {
                self.store_into_place_origin_ok(*p, seen)
            }
            mir::Operand::Constant(_) | mir::Operand::RuntimeChecks(_) => false,
        }
    }

    fn store_into_place_origin_ok(
        &self,
        p: mir::Place<'tcx>,
        seen: &mut rustc_data_structures::fx::FxHashSet<mir::Local>,
    ) -> bool {
        let ty = self.monomorphize(self.mir.local_decls[p.local].ty);
        if ty.is_box() {
            return false;
        }
        if p.projection.is_empty() {
            // &mut local / &raw mut local names this local's memory, even when
            // the local itself has pointer type (a ptr::write dest slot).
            if p.local.index() <= self.mir.arg_count {
                return false;
            }
            return true;
        }
        if matches!(p.projection.first(), Some(mir::ProjectionElem::Deref)) {
            if ty.is_box() {
                return false;
            }
            return self.store_into_ptr_origin_ok(p.local, seen);
        }
        // Field / index of a non-box local (Vec buffer, struct field).
        true
    }

    fn store_into_dest_ptr(
        &mut self,
        bx: &mut Bx,
        place: mir::Place<'tcx>,
    ) -> Option<Bx::Value> {
        // An SSA-only local has no ready memory address; do not invent one.
        if place.projection.is_empty() {
            match self.locals[place.local] {
                LocalRef::Place(_) | LocalRef::UnsizedPlace(_) => {}
                LocalRef::Operand(_) | LocalRef::PendingOperand => return None,
            }
        }
        let pr = self.codegen_place(bx, place.as_ref());
        Some(pr.val.llval)
    }

    fn store_into_cap_val(&mut self, bx: &mut Bx, rvalue: &Rvalue<'tcx>) -> Option<Bx::Value> {
        match rvalue {
            Rvalue::Use(op, _) | Rvalue::Cast(_, op, _) => {
                let cap_op = self.codegen_operand(bx, op);
                self.store_into_operand_cap(cap_op)
            }
            Rvalue::Ref(_, _, p) | Rvalue::RawPtr(_, p) => {
                let pr = self.codegen_place(bx, p.as_ref());
                Some(pr.val.llval)
            }
            _ => None,
        }
    }

    fn store_into_operand_cap(
        &self,
        op: crate::mir::operand::OperandRef<'tcx, Bx::Value>,
    ) -> Option<Bx::Value> {
        match op.val {
            crate::mir::operand::OperandValue::Immediate(v) => Some(v),
            crate::mir::operand::OperandValue::Pair(a, _) => Some(a),
            crate::mir::operand::OperandValue::ZeroSized => None,
            crate::mir::operand::OperandValue::Ref(place) => Some(place.llval),
        }
    }

    fn is_ptr_write_fn(&self, instance: ty::Instance<'tcx>) -> bool {
        let s = rustc_middle::ty::print::with_no_trimmed_paths!(
            self.cx.tcx().def_path_str(instance.def_id())
        );
        let name = s.rsplit("::").next().unwrap_or("");
        // B2a names ptr::write / write_unaligned dests. write_volatile is
        // not in this set: official trackb u0 writes a dangling pointer
        // into a local `slot` and must not be snap-nulled. B2b-2 facts
        // write_volatile only through is_ptr_write_volatile_fn, and only
        // when the dest is a rustc-named static DefId.
        matches!(name, "write" | "write_unaligned") && s.contains("::ptr::")
    }

    /// `mem.store_into` takes `(ptr dest, ptr cap)`. A `write_volatile` of an
    /// integer into a static (e.g. the HTIF `tohost` / `fromhost` words) is
    /// not a capability store, and the fact with an `i64` operand fails the
    /// IR verifier. [LLM-generated]
    fn store_into_value_is_cap(bx: &Bx, v: Bx::Value) -> bool {
        bx.cx().type_kind(bx.cx().val_ty(v)) == crate::common::TypeKind::Pointer
    }

    fn is_ptr_write_volatile_fn(&self, instance: ty::Instance<'tcx>) -> bool {
        let s = rustc_middle::ty::print::with_no_trimmed_paths!(
            self.cx.tcx().def_path_str(instance.def_id())
        );
        let name = s.rsplit("::").next().unwrap_or("");
        name == "write_volatile" && s.contains("::ptr::")
    }

    /// B2b-2: walk a write_volatile dest pointer back to a rustc-named
    /// static DefId (the static itself or a field / const GEP of one).
    /// TLS, arguments, and ordinary locals return None.
    fn store_into_static_defid(
        &self,
        op: &mir::Operand<'tcx>,
        seen: &mut FxHashSet<mir::Local>,
    ) -> Option<DefId> {
        match op {
            mir::Operand::Copy(p) | mir::Operand::Move(p) => {
                self.store_into_static_from_place(*p, seen)
            }
            mir::Operand::Constant(c) => self.store_into_static_from_const(c),
            mir::Operand::RuntimeChecks(_) => None,
        }
    }

    fn store_into_static_from_const(&self, c: &mir::ConstOperand<'tcx>) -> Option<DefId> {
        let tcx = self.cx.tcx();
        let def_id = c.check_static_ptr(tcx)?;
        if tcx.is_static(def_id) && !tcx.is_thread_local_static(def_id) {
            Some(def_id)
        } else {
            None
        }
    }

    fn store_into_static_from_place(
        &self,
        p: mir::Place<'tcx>,
        seen: &mut FxHashSet<mir::Local>,
    ) -> Option<DefId> {
        // Deref / Field / Index projections just name a slot inside the
        // static; the base local must originate at the static address.
        self.store_into_static_from_local(p.local, seen)
    }

    fn store_into_static_from_local(
        &self,
        local: mir::Local,
        seen: &mut FxHashSet<mir::Local>,
    ) -> Option<DefId> {
        if !seen.insert(local) {
            return None;
        }
        if local.index() <= self.mir.arg_count {
            return None;
        }
        let mut found = None;
        for bb in self.mir.basic_blocks.iter() {
            for stmt in &bb.statements {
                let mir::StatementKind::Assign(assign) = &stmt.kind else { continue };
                if assign.0.as_local() != Some(local) {
                    continue;
                }
                let Some(def_id) = self.store_into_static_from_rvalue(&assign.1, seen) else {
                    return None;
                };
                if found.is_some_and(|prev| prev != def_id) {
                    return None;
                }
                found = Some(def_id);
            }
            if let mir::TerminatorKind::Call { func, args, destination, .. } = &bb.terminator().kind
            {
                if destination.as_local() != Some(local) {
                    continue;
                }
                if self.callee_is(
                    func,
                    &[
                        "as_mut_ptr",
                        "as_ptr",
                        "add",
                        "offset",
                        "wrapping_add",
                        "wrapping_offset",
                        "get_unchecked_mut",
                        "index_mut",
                        "get_mut",
                    ],
                ) {
                    let Some(a0) = args.first() else { return None };
                    let Some(def_id) = self.store_into_static_defid(&a0.node, seen) else {
                        return None;
                    };
                    if found.is_some_and(|prev| prev != def_id) {
                        return None;
                    }
                    found = Some(def_id);
                    continue;
                }
                return None;
            }
        }
        found
    }

    fn store_into_static_from_rvalue(
        &self,
        rvalue: &Rvalue<'tcx>,
        seen: &mut FxHashSet<mir::Local>,
    ) -> Option<DefId> {
        match rvalue {
            Rvalue::Use(op, _) | Rvalue::Cast(_, op, _) => self.store_into_static_defid(op, seen),
            Rvalue::Ref(_, _, p) | Rvalue::RawPtr(_, p) => {
                self.store_into_static_from_place(*p, seen)
            }
            Rvalue::Aggregate(kind, ops) if matches!(**kind, mir::AggregateKind::RawPtr(..)) => {
                ops.iter().next().and_then(|op| self.store_into_static_defid(op, seen))
            }
            Rvalue::BinaryOp(op, operands)
                if matches!(
                    *op,
                    mir::BinOp::Offset | mir::BinOp::Add | mir::BinOp::AddUnchecked
                ) =>
            {
                self.store_into_static_defid(&operands.0, seen)
            }
            Rvalue::ThreadLocalRef(_) => None,
            _ => None,
        }
    }

    fn is_ptr_read_fn(&self, instance: ty::Instance<'tcx>) -> bool {
        let s = rustc_middle::ty::print::with_no_trimmed_paths!(
            self.cx.tcx().def_path_str(instance.def_id())
        );
        let name = s.rsplit("::").next().unwrap_or("");
        matches!(name, "read" | "read_unaligned" | "read_volatile") && s.contains("::ptr::")
    }

    /// B2b-2: fact an inlined `intrinsics::volatile_store` (O2 lowers
    /// `ptr::write_volatile` to this) only when the dest is a rustc-named
    /// static DefId. Locals (trackb u0) and extern "C" / FFI_SLOT are not
    /// facted. The `ptr::write_volatile` call path is handled in
    /// `mem_store_into_on_call`.
    pub(crate) fn mem_store_into_on_volatile_store(
        &mut self,
        bx: &mut Bx,
        dest: Bx::Value,
        cap_op: &crate::mir::operand::OperandRef<'tcx, Bx::Value>,
    ) {
        if !self.store_into_enabled() {
            self.mem_store_into_arg0 = None;
            return;
        }
        if self.fn_abi.conv == CanonAbi::C {
            self.mem_store_into_arg0 = None;
            return;
        }
        let Some(arg0) = self.mem_store_into_arg0.take() else {
            return;
        };
        if self.store_into_static_defid(&arg0, &mut Default::default()).is_some() {
            if let Some(cap) = self.store_into_operand_cap(*cap_op)
                && Self::store_into_value_is_cap(bx, cap)
            {
                let slot = self.store_into_operand_slot(bx, &arg0, &mut Default::default());
                self.store_into_emit(bx, dest, cap, slot);
            } else {
                self.mem_stats.store_into_skipped += 1;
            }
        } else {
            self.mem_stats.store_into_skipped += 1;
        }
    }

    /// After a call: fact a cap return stored into a nameable local (ptr::read),
    /// or a ptr::write into a nameable dest pointer.
    pub(crate) fn mem_store_into_on_call(
        &mut self,
        bx: &mut Bx,
        instance: Option<ty::Instance<'tcx>>,
        llargs: &[Bx::Value],
        llret: Option<Bx::Value>,
    ) {
        // [LLM-generated] M7.2m: `ptr::copy_nonoverlapping::<u8>` left as a call (O1).
        if let Some(inst) = instance
            && llargs.len() >= 2
            && self.is_copy_nonoverlapping_fn(inst)
        {
            let key = self.mem_byte_term;
            self.mem_byte_copy_emit(bx, key, llargs[1]);
        }
        if !self.store_into_enabled() {
            self.mem_store_into_ret = None;
            self.mem_store_into_arg0 = None;
            self.mem_store_into_args.clear();
            return;
        }
        if let Some(inst) = instance
            && self.is_ptr_write_fn(inst)
            && llargs.len() >= 2
        {
            if let Some(arg0) = self.mem_store_into_arg0.take() {
                let dest_ok = match arg0 {
                    mir::Operand::Copy(p) | mir::Operand::Move(p) => {
                        // The dest pointer should originate at a nameable local.
                        let mut deref = p;
                        if !p.projection.iter().any(|e| matches!(e, mir::ProjectionElem::Deref)) {
                            deref = p.project_deeper(&[mir::ProjectionElem::Deref], self.cx.tcx());
                        }
                        self.store_into_dest_ok(p) || self.store_into_dest_ok(deref)
                            || self.store_into_place_origin_ok(p, &mut Default::default())
                    }
                    mir::Operand::Constant(_) | mir::Operand::RuntimeChecks(_) => false,
                };
                if dest_ok {
                    let slot = self.store_into_operand_slot(bx, &arg0, &mut Default::default());
                    self.store_into_emit(bx, llargs[0], llargs[1], slot);
                } else {
                    self.mem_stats.store_into_skipped += 1;
                }
            }
        } else if let Some(inst) = instance
            && self.is_ptr_write_volatile_fn(inst)
            && llargs.len() >= 2
            && self.fn_abi.conv != CanonAbi::C
        {
            // B2b-2: fact write_volatile only into a rustc-named static.
            // Locals (trackb u0) and extern "C" / FFI_SLOT are not facted.
            if let Some(arg0) = self.mem_store_into_arg0.take() {
                if self.store_into_static_defid(&arg0, &mut Default::default()).is_some()
                    && Self::store_into_value_is_cap(bx, llargs[1])
                {
                    let slot = self.store_into_operand_slot(bx, &arg0, &mut Default::default());
                    self.store_into_emit(bx, llargs[0], llargs[1], slot);
                } else {
                    self.mem_stats.store_into_skipped += 1;
                }
            }
        } else {
            self.mem_store_into_arg0 = None;
        }
        if let (Some(place), Some(cap), Some(inst)) =
            (self.mem_store_into_ret.take(), llret, instance)
        {
            if self.is_ptr_read_fn(inst) {
                let ty = self.monomorphize(place.ty(&self.mir.local_decls, bx.tcx()).ty);
                if self.is_store_into_cap_ty(ty) && self.store_into_dest_ok(place) {
                    if let Some(dest) = self.store_into_dest_ptr(bx, place) {
                        let slot = self.store_into_place_slot(bx, place);
                        self.store_into_emit(bx, dest, cap, slot);
                    } else {
                        self.mem_stats.store_into_skipped += 1;
                    }
                }
            }
        } else {
            self.mem_store_into_ret = None;
        }
        if let Some(inst) = instance {
            self.mem_store_into_on_vec_call(bx, inst);
        }
        self.mem_store_into_args.clear();
    }

    fn is_vec_push_fn(&self, instance: ty::Instance<'tcx>) -> bool {
        let s = rustc_middle::ty::print::with_no_trimmed_paths!(
            self.cx.tcx().def_path_str(instance.def_id())
        );
        let name = s.rsplit("::").next().unwrap_or("");
        matches!(name, "push" | "push_mut")
    }

    fn is_vec_extend_fn(&self, instance: ty::Instance<'tcx>) -> bool {
        let s = rustc_middle::ty::print::with_no_trimmed_paths!(
            self.cx.tcx().def_path_str(instance.def_id())
        );
        let name = s.rsplit("::").next().unwrap_or("");
        matches!(
            name,
            "extend_from_slice"
                | "extend_from_within"
                | "append"
                | "extend"
        )
    }

    /// After a user-crate `Vec::push` / `push_mut` / `extend*` call: fact the
    /// post-grow dest slot(s). The late pass skips only a later realloc.
    fn mem_store_into_on_vec_call(&mut self, bx: &mut Bx, inst: ty::Instance<'tcx>) {
        if self.mem_store_into_args.is_empty() {
            return;
        }
        let recv = self.mem_store_into_args[0].clone();
        if self.store_into_vec_elem_ty(self.monomorphize(recv.ty(self.mir, self.cx.tcx()))).is_none()
        {
            return;
        }
        if !self.store_into_operand_origin_ok(&recv, &mut Default::default())
            && self.store_into_vec_local_from_operand(&recv, &mut Default::default()).is_none()
        {
            self.mem_stats.store_into_skipped += 1;
            return;
        }
        let Some((buf, len, stride)) = self.store_into_vec_header(bx, &recv) else {
            self.mem_stats.store_into_skipped += 1;
            return;
        };
        if self.is_vec_push_fn(inst) {
            if self.mem_store_into_args.len() < 2 {
                self.mem_stats.store_into_skipped += 1;
                return;
            }
            let cap_op = self.mem_store_into_args[1].clone();
            let cap_ty = self.monomorphize(cap_op.ty(self.mir, self.cx.tcx()));
            if !self.is_store_into_cap_ty(cap_ty) {
                return;
            }
            let cap_ref = self.codegen_operand(bx, &cap_op);
            let Some(cap) = self.store_into_operand_cap(cap_ref) else {
                self.mem_stats.store_into_skipped += 1;
                return;
            };
            let last = bx.sub(len, bx.const_usize(1));
            let off = bx.unchecked_sumul(last, bx.const_usize(stride));
            self.store_into_emit(bx, buf, cap, Some((buf, off)));
            return;
        }
        if self.is_vec_extend_fn(inst) {
            if self.mem_store_into_args.len() < 2 {
                self.mem_stats.store_into_skipped += 1;
                return;
            }
            let src = self.mem_store_into_args[1].clone();
            let Some((arr, n, elem_ty)) = self.store_into_extend_src(&src) else {
                // Source elements are not a nameable local array / fixed slice.
                return;
            };
            if !self.is_store_into_cap_ty(elem_ty) || n == 0 {
                return;
            }
            let old = bx.sub(len, bx.const_usize(n));
            let old_bytes = bx.unchecked_sumul(old, bx.const_usize(stride));
            let mut emitted = false;
            for i in 0..n {
                let elem = arr.project_deeper(
                    &[mir::ProjectionElem::ConstantIndex {
                        offset: i,
                        min_length: n,
                        from_end: false,
                    }],
                    self.cx.tcx(),
                );
                let cap_op = self.codegen_operand(bx, &mir::Operand::Copy(elem));
                let Some(cap) = self.store_into_operand_cap(cap_op) else { continue };
                let off = bx.add(old_bytes, bx.const_usize(i.saturating_mul(stride)));
                self.store_into_emit(bx, buf, cap, Some((buf, off)));
                emitted = true;
            }
            if !emitted {
                self.mem_stats.store_into_skipped += 1;
            }
        }
    }

    /// A nameable local array (or ref/unsize to a slice of one) used as the
    /// source of `extend_from_slice`. Returns the array place, element count,
    /// and element type.
    fn store_into_extend_src(
        &self,
        op: &mir::Operand<'tcx>,
    ) -> Option<(mir::Place<'tcx>, u64, Ty<'tcx>)> {
        self.store_into_extend_src_op(op, &mut Default::default())
    }

    fn store_into_extend_src_op(
        &self,
        op: &mir::Operand<'tcx>,
        seen: &mut rustc_data_structures::fx::FxHashSet<mir::Local>,
    ) -> Option<(mir::Place<'tcx>, u64, Ty<'tcx>)> {
        match op {
            mir::Operand::Copy(p) | mir::Operand::Move(p) => {
                self.store_into_extend_src_place(*p, seen)
            }
            mir::Operand::Constant(_) | mir::Operand::RuntimeChecks(_) => None,
        }
    }

    fn store_into_extend_src_place(
        &self,
        p: mir::Place<'tcx>,
        seen: &mut rustc_data_structures::fx::FxHashSet<mir::Local>,
    ) -> Option<(mir::Place<'tcx>, u64, Ty<'tcx>)> {
        let ty = self.monomorphize(p.ty(&self.mir.local_decls, self.cx.tcx()).ty);
        if let ty::Array(elem, n) = *ty.kind() {
            let n = self.monomorphize(n).try_to_target_usize(self.cx.tcx())?;
            if p.local.index() <= self.mir.arg_count {
                return None;
            }
            return Some((p, n, self.monomorphize(elem)));
        }
        if p.projection.is_empty() || p.projection.first().is_some_and(|e| matches!(e, mir::ProjectionElem::Deref))
        {
            return self.store_into_extend_src_local(p.local, seen);
        }
        // `&arr` / `(*ref)` of an array.
        if matches!(ty.kind(), ty::Ref(..) | ty::RawPtr(..)) {
            return self.store_into_extend_src_local(p.local, seen);
        }
        let _ = seen;
        None
    }

    fn store_into_extend_src_local(
        &self,
        local: mir::Local,
        seen: &mut rustc_data_structures::fx::FxHashSet<mir::Local>,
    ) -> Option<(mir::Place<'tcx>, u64, Ty<'tcx>)> {
        if !seen.insert(local) {
            return None;
        }
        let ty = self.monomorphize(self.mir.local_decls[local].ty);
        if let ty::Array(elem, n) = *ty.kind() {
            let n = self.monomorphize(n).try_to_target_usize(self.cx.tcx())?;
            if local.index() <= self.mir.arg_count {
                return None;
            }
            return Some((local.into(), n, self.monomorphize(elem)));
        }
        for bb in self.mir.basic_blocks.iter() {
            for stmt in &bb.statements {
                let mir::StatementKind::Assign(assign) = &stmt.kind else { continue };
                if assign.0.as_local() != Some(local) {
                    continue;
                }
                match &assign.1 {
                    Rvalue::Use(op, _) | Rvalue::Cast(_, op, _) => {
                        if let Some(s) = self.store_into_extend_src_op(op, seen) {
                            return Some(s);
                        }
                    }
                    Rvalue::Ref(_, _, p) | Rvalue::RawPtr(_, p) => {
                        if let Some(s) = self.store_into_extend_src_place(*p, seen) {
                            return Some(s);
                        }
                    }
                    _ => {}
                }
            }
        }
        None
    }
}




fn operand_local(op: &Operand<'_>) -> Option<mir::Local> {
    match op {
        Operand::Copy(p) | Operand::Move(p) if p.projection.is_empty() => Some(p.local),
        _ => None,
    }
}

fn ty_has_ref<'tcx>(tcx: TyCtxt<'tcx>, ty: Ty<'tcx>) -> bool {
    fn go<'tcx>(tcx: TyCtxt<'tcx>, ty: Ty<'tcx>, depth: u32) -> bool {
        if depth == 0 {
            return false;
        }
        if ty.is_ref() {
            return true;
        }
        match *ty.kind() {
            ty::Adt(def, args) => {
                def.all_fields().any(|f| go(tcx, f.ty(tcx, args).skip_norm_wip(), depth - 1))
            }
            ty::Tuple(ts) => ts.iter().any(|t| go(tcx, t, depth - 1)),
            ty::Array(t, _) | ty::Slice(t) => go(tcx, t, depth - 1),
            _ => false,
        }
    }
    go(tcx, ty, 6)
}

fn operand_field<'a, 'tcx, Bx: BuilderMethods<'a, 'tcx>>(
    bx: &mut Bx,
    val: OperandValue<Bx::Value>,
    fields: &[u16],
) -> Option<Bx::Value> {
    match (val, fields) {
        (OperandValue::Immediate(v), []) => Some(v),
        (OperandValue::Immediate(v), [0]) => Some(v),
        (OperandValue::Pair(a, _), [0] | []) => Some(a),
        (OperandValue::Pair(_, b), [1]) => Some(b),
        (OperandValue::Ref(place), []) => Some(bx.load(bx.type_ptr(), place.llval, place.align)),
        _ => None,
    }
}

enum StmtUse {
    None,
    /// Only as the root of `(*r)…` places that are read or written (not borrowed).
    Through,
    /// The defining assignment.
    Def,
    Other,
}

fn classify_stmt_use<'tcx>(stmt: &mir::Statement<'tcx>, local: mir::Local) -> StmtUse {
    match &stmt.kind {
        StatementKind::StorageLive(_) | StatementKind::StorageDead(_) | StatementKind::Nop => {
            return StmtUse::None;
        }
        StatementKind::Assign(assign) => {
            let (lhs, rv) = &**assign;
            if lhs.as_local() == Some(local) {
                return if matches!(rv, Rvalue::Ref(..)) { StmtUse::Def } else { StmtUse::Other };
            }
            let through = |p: &mir::Place<'tcx>| {
                p.local == local && matches!(p.projection.first(), Some(PlaceElem::Deref))
            };
            // Index locals inside places are values; a ref is never an index.
            let mut m = Mentions { local, any: false };
            m.visit_statement(stmt, mir::Location::START);
            if !m.any {
                return StmtUse::None;
            }
            let lhs_ok = lhs.local != local || through(lhs);
            let rv_ok = match rv {
                Rvalue::Use(op, _) | Rvalue::Cast(_, op, _) | Rvalue::UnaryOp(_, op) => {
                    op_ok(op, local, &through)
                }
                Rvalue::BinaryOp(_, ops) => {
                    op_ok(&ops.0, local, &through) && op_ok(&ops.1, local, &through)
                }
                Rvalue::Aggregate(_, ops) => ops.iter().all(|o| op_ok(o, local, &through)),
                Rvalue::Discriminant(p) | Rvalue::CopyForDeref(p) => p.local != local || through(p),
                _ => !rvalue_mentions(rv, local),
            };
            if lhs_ok && rv_ok { StmtUse::Through } else { StmtUse::Other }
        }
        _ => {
            let mut m = Mentions { local, any: false };
            m.visit_statement(stmt, mir::Location::START);
            if m.any { StmtUse::Other } else { StmtUse::None }
        }
    }
}

// [LLM-generated] M7.2e: the M7.2a/c/d name-keyed wipe hooks were replaced by the
// `#[rustc_cheri_spec]` lowering in `cheri_spec.rs`.

fn op_ok<'tcx>(
    op: &Operand<'tcx>,
    local: mir::Local,
    through: &impl Fn(&mir::Place<'tcx>) -> bool,
) -> bool {
    match op {
        Operand::Copy(p) | Operand::Move(p) => p.local != local || through(p),
        _ => true,
    }
}

fn rvalue_mentions<'tcx>(rv: &Rvalue<'tcx>, local: mir::Local) -> bool {
    let mut m = Mentions { local, any: false };
    m.visit_rvalue(rv, mir::Location::START);
    m.any
}

/// Whether `local` is mentioned (as a use, not a storage marker) anywhere visited.
struct Mentions {
    local: mir::Local,
    any: bool,
}
impl<'tcx> Visitor<'tcx> for Mentions {
    fn visit_local(&mut self, l: mir::Local, ctx: PlaceContext, _: mir::Location) {
        if l == self.local && !matches!(ctx, PlaceContext::NonUse(_)) {
            self.any = true;
        }
    }
}

/// Whether another use in `uses` is reachable from `(bb, at)` (strictly after it).
fn use_reachable_after(
    mir: &mir::Body<'_>,
    uses: &FxHashSet<(BasicBlock, UseAt)>,
    use_blocks: &FxHashSet<BasicBlock>,
    bb: BasicBlock,
    at: UseAt,
) -> bool {
    // Later in the same block.
    let n = mir[bb].statements.len();
    if let UseAt::Stmt(k) = at {
        if (k + 1..n).any(|j| uses.contains(&(bb, UseAt::Stmt(j)))) || uses.contains(&(bb, UseAt::Term)) {
            return true;
        }
    }
    // Any use in a block reachable from a successor (including `bb` itself via a loop).
    let block_has_use = |b: BasicBlock| use_blocks.contains(&b);
    let mut seen: FxHashSet<BasicBlock> = FxHashSet::default();
    let mut stack: Vec<BasicBlock> = mir[bb].terminator().successors().collect();
    while let Some(b) = stack.pop() {
        if !seen.insert(b) {
            continue;
        }
        if block_has_use(b) {
            return true;
        }
        stack.extend(mir[b].terminator().successors());
    }
    false
}

/// M3.4 memcpy/memset/copy_nonoverlapping operand, now a claim (`CK_MemOp`) used only by
/// the memory operation (it does not rewrite caller-held pointers).
pub(crate) fn mem_op_claim<'a, 'tcx, Bx: BuilderMethods<'a, 'tcx>>(
    bx: &mut Bx,
    ptr: Bx::Value,
    bytes: Bx::Value,
) -> Bx::Value {
    let sess = bx.sess();
    if !sess.target.is_like_cheri
        || !sess.opts.unstable_opts.cheri_annotate
        || !sess.opts.unstable_opts.cheri_contract_narrow
    {
        return ptr;
    }
    bx.mem_claim(ptr, bytes, CK_MEM_OP | CF_UNTRUSTED)
}

/// [LLM-generated] M7.2m: byte-copy store_into plan of one body. Key: address of a
/// `copy_nonoverlapping` statement of this MIR body. Value: (destination offset,
/// origin local, offset in that local) for each pointer the copy carries.
#[derive(Default)]
pub(crate) struct BytePlan {
    copies: FxHashMap<usize, Vec<(u64, mir::Local, u64)>>,
    unknown: u32,
    /// [LLM-generated] M7.2n: for a copy of unknown length, the origins (local,
    /// offset in it) of the pointers it may carry.
    /// [LLM-generated] M7.2o: plus the pointer's byte offset in the destination
    /// (`rel`), and whether that slot is known to be misaligned (the destination
    /// is a 16-aligned local at a known offset, so no tag can land there).
    unknown_caps: FxHashMap<usize, Vec<(mir::Local, u64, u64, bool)>>,
}

/// [LLM-generated] M7.2m: at most this many pointers per copy / per buffer.
const MAX_BYTE_CAPS: usize = 8;

impl<'a, 'tcx, Bx: BuilderMethods<'a, 'tcx>> FunctionCx<'a, 'tcx, Bx> {
    fn byte_copy_enabled(&self) -> bool {
        self.cx.tcx().sess.opts.unstable_opts.cheri_store_into_bytes && self.store_into_enabled()
    }

    /// [LLM-generated] M7.2n: `-Zcheri-noreuse`, with the B2a emit filter.
    fn noreuse_enabled(&self) -> bool {
        self.cx.tcx().sess.opts.unstable_opts.cheri_noreuse && self.store_into_enabled()
    }

    /// [LLM-generated] M7.2o: `-Zcheri-noreuse-slots` (needs `-Zcheri-noreuse`).
    fn noreuse_slots_enabled(&self) -> bool {
        self.cx.tcx().sess.opts.unstable_opts.cheri_noreuse_slots && self.noreuse_enabled()
    }

    /// [LLM-generated] M7.2n: the pointer stored at byte `off` of local `l`
    /// (the typed origin of a byte copy), as a value of type `cap_ty`.
    fn byte_origin_cap(&mut self, bx: &mut Bx, l: mir::Local, off: u64, cap_ty: Bx::Type) -> Option<Bx::Value> {
        match self.locals[l] {
            LocalRef::Place(pr) => {
                let a = if off == 0 {
                    pr.val.llval
                } else {
                    bx.inbounds_gep(bx.cx().type_i8(), pr.val.llval, &[bx.cx().const_usize(off)])
                };
                Some(bx.load(cap_ty, a, Align::from_bytes(16).unwrap()))
            }
            LocalRef::Operand(op) if off == 0 => match op.val {
                OperandValue::Immediate(v) => Some(v),
                _ => None,
            },
            _ => None,
        }
    }

    /// [LLM-generated] M7.2m: after `copy_nonoverlapping::<u8>(src, dst, n)`, emit
    /// `mem.store_into_slot(dst, off, cap)` with `!mem.store_into.bytes` for each
    /// pointer the planned copy carries. `cap` is reloaded from the pointer's origin
    /// (the typed local it was first copied out of), so it is the stored pointer
    /// value, not a byte-buffer reload. The late pass compares the slot with it
    /// exactly before nulling, so a stale origin only costs a missed clear.
    pub(crate) fn mem_byte_copy_after(
        &mut self,
        bx: &mut Bx,
        stmt: &mir::Statement<'tcx>,
        dst: Bx::Value,
    ) {
        let key = stmt as *const mir::Statement<'tcx> as usize;
        self.mem_byte_copy_emit(bx, key, dst);
    }

    fn is_copy_nonoverlapping_fn(&self, instance: ty::Instance<'tcx>) -> bool {
        let s = rustc_middle::ty::print::with_no_trimmed_paths!(
            self.cx.tcx().def_path_str(instance.def_id())
        );
        s.rsplit("::").next() == Some("copy_nonoverlapping")
            && (s.contains("::ptr::") || s.contains("::intrinsics::"))
    }

    /// [LLM-generated] M7.2m: the facts of the planned copy `key` (a statement or a
    /// Call terminator of this body), `dst` being the copy's destination pointer.
    fn mem_byte_copy_emit(&mut self, bx: &mut Bx, key: usize, dst: Bx::Value) {
        let noreuse = self.noreuse_enabled();
        if !self.byte_copy_enabled() && !noreuse {
            return;
        }
        if self.mem_byte_plan.is_none() {
            let plan = self.byte_copy_plan();
            self.mem_stats.bytes_unknown += plan.unknown;
            self.mem_byte_plan = Some(plan);
        }
        // [LLM-generated] M7.2n: a copy of unknown length: each pointer it may carry
        // escapes to an unknown place (`mem.escape_unknown`, cap from its origin).
        if noreuse
            && Self::store_into_value_is_cap(bx, dst)
            && let Some(origins) =
                self.mem_byte_plan.as_ref().and_then(|p| p.unknown_caps.get(&key)).cloned()
        {
            let cap_ty = bx.cx().val_ty(dst);
            // [LLM-generated] M7.2o: with -Zcheri-noreuse-slots, name the slot too
            // (dst + rel): `mem.escape_unknown`(cap, slot). A slot known to be
            // misaligned cannot receive a tag: no fact.
            let slots = self.noreuse_slots_enabled();
            for (l, off, rel, mis) in origins {
                if slots && mis {
                    self.mem_stats.escape_slot_misaligned += 1;
                    continue;
                }
                if let Some(cap) = self.byte_origin_cap(bx, l, off, cap_ty)
                    && Self::store_into_value_is_cap(bx, cap)
                {
                    if slots {
                        let slot = if rel == 0 {
                            dst
                        } else {
                            bx.gep(bx.cx().type_i8(), dst, &[bx.cx().const_usize(rel)])
                        };
                        bx.mem_fact("mem.escape_unknown", &[cap, slot]);
                        self.mem_stats.escape_slot += 1;
                    } else {
                        bx.mem_fact("mem.escape_unknown", &[cap]);
                    }
                    self.mem_stats.escape_unknown += 1;
                }
            }
        }
        if !self.byte_copy_enabled() {
            return;
        }
        let Some(entries) = self.mem_byte_plan.as_ref().and_then(|p| p.copies.get(&key)).cloned()
        else {
            return;
        };
        if !Self::store_into_value_is_cap(bx, dst) {
            return;
        }
        let cap_ty = bx.cx().val_ty(dst);
        for (rel, l, off) in entries {
            let cap = match self.locals[l] {
                LocalRef::Place(pr) => {
                    let a = if off == 0 {
                        pr.val.llval
                    } else {
                        bx.inbounds_gep(bx.cx().type_i8(), pr.val.llval, &[bx.cx().const_usize(off)])
                    };
                    bx.load(cap_ty, a, Align::from_bytes(16).unwrap())
                }
                LocalRef::Operand(op) if off == 0 => match op.val {
                    OperandValue::Immediate(v) => v,
                    _ => continue,
                },
                _ => continue,
            };
            if !Self::store_into_value_is_cap(bx, cap) {
                continue;
            }
            let o = bx.cx().const_u64(rel);
            bx.mem_fact_md("mem.store_into_slot", &[dst, o, cap], &["mem.store_into.bytes"]);
            self.mem_stats.store_into += 1;
            self.mem_stats.bytes_facts += 1;
        }
    }

    /// [LLM-generated] M7.2m: one pass over the body in reverse postorder. A byte
    /// copy (`copy_nonoverlapping::<u8>` / `<i8>`) whose source is (a field of) a
    /// local carries the pointers of that local's type in the copied range, and the
    /// pointers an earlier byte copy put into that local (`taint`). A byte copy into a
    /// local, a whole-local move or copy, and `black_box` pass them on. Loops are not
    /// iterated; `StorageDead` drops a local's entries and its use as an origin.
    fn byte_copy_plan(&self) -> BytePlan {
        let mut plan = BytePlan::default();
        let mut taint: FxHashMap<mir::Local, Vec<(u64, mir::Local, u64)>> = Default::default();
        let mut dead: FxHashSet<mir::Local> = Default::default();
        let mir = self.mir;
        for (_bb, data) in mir::traversal::reverse_postorder(mir) {
            for st in &data.statements {
                match &st.kind {
                    StatementKind::StorageDead(l) => {
                        dead.insert(*l);
                        taint.remove(l);
                    }
                    StatementKind::StorageLive(l) => {
                        dead.remove(l);
                    }
                    StatementKind::Assign(a) => {
                        let (place, rv) = &**a;
                        let Some(d) = place.as_local() else { continue };
                        let src = match rv {
                            Rvalue::Use(Operand::Copy(q) | Operand::Move(q), _)
                            | Rvalue::Cast(
                                mir::CastKind::Transmute,
                                Operand::Copy(q) | Operand::Move(q),
                                _,
                            ) => q.as_local(),
                            _ => None,
                        };
                        match src.and_then(|q| taint.get(&q).cloned()) {
                            Some(t) => {
                                taint.insert(d, t);
                            }
                            None => {
                                taint.remove(&d);
                            }
                        }
                    }
                    StatementKind::Intrinsic(i) => {
                        let mir::NonDivergingIntrinsic::CopyNonOverlapping(c) = &**i else {
                            continue;
                        };
                        let key = st as *const mir::Statement<'tcx> as usize;
                        self.byte_copy_step(key, c, &mut taint, &dead, &mut plan);
                    }
                    _ => {}
                }
            }
            if let Some(term) = &data.terminator
                && let mir::TerminatorKind::Call { func, args, .. } = &term.kind
                && args.len() == 3
                && self.callee_is(func, &["copy_nonoverlapping"])
            {
                let c = mir::CopyNonOverlapping {
                    src: args[0].node.clone(),
                    dst: args[1].node.clone(),
                    count: args[2].node.clone(),
                };
                let key = term as *const mir::Terminator<'tcx> as usize;
                self.byte_copy_step(key, &c, &mut taint, &dead, &mut plan);
            }
            if let Some(term) = &data.terminator
                && let mir::TerminatorKind::Call { func, args, destination, .. } = &term.kind
                && let Some(d) = destination.as_local()
            {
                let mut through = None;
                if self.callee_is(func, &["black_box"])
                    && args.len() == 1
                    && let Operand::Copy(q) | Operand::Move(q) = &args[0].node
                    && let Some(q) = q.as_local()
                {
                    through = taint.get(&q).cloned();
                }
                match through {
                    Some(t) => {
                        taint.insert(d, t);
                    }
                    None => {
                        taint.remove(&d);
                    }
                }
            }
        }
        plan
    }

    fn byte_copy_step(
        &self,
        key: usize,
        c: &mir::CopyNonOverlapping<'tcx>,
        taint: &mut FxHashMap<mir::Local, Vec<(u64, mir::Local, u64)>>,
        dead: &FxHashSet<mir::Local>,
        plan: &mut BytePlan,
    ) {
        let tcx = self.cx.tcx();
        let sty = self.monomorphize(c.src.ty(self.mir, tcx));
        let Some(elem) = sty.builtin_deref(true) else { return };
        if !matches!(self.monomorphize(elem).kind(), ty::Uint(ty::UintTy::U8) | ty::Int(ty::IntTy::I8)) {
            return;
        }
        let Some((sl, k)) = self.byte_addr_of(&c.src, 0) else { return };
        if dead.contains(&sl) {
            return;
        }
        // Pointers in the source local: its own (typed) ones, then copied-in ones.
        let mut held: Vec<(u64, mir::Local, u64)> = Vec::new();
        let mut typed = Vec::new();
        self.byte_cap_offsets(self.monomorphize(self.mir.local_decls[sl].ty), 0, &mut typed, 0);
        for o in typed {
            held.push((o, sl, o));
        }
        if let Some(t) = taint.get(&sl) {
            for &(o, ol, oo) in t {
                if !dead.contains(&ol) && held.len() < MAX_BYTE_CAPS {
                    held.push((o, ol, oo));
                }
            }
        }
        held.retain(|&(o, ..)| o >= k);
        if held.is_empty() {
            return;
        }
        let Some(n) = self.byte_const_usize(&c.count, 0) else {
            plan.unknown += 1;
            // [LLM-generated] M7.2o: the slot of each pointer in the destination.
            let dst_al = self.byte_addr_of(&c.dst, 0).filter(|&(dl, _)| {
                let lty = self.monomorphize(self.mir.local_decls[dl].ty);
                self.cx.layout_of(lty).align.abi.bytes() >= 16
            });
            plan.unknown_caps.insert(
                key,
                held.iter()
                    .map(|&(o, ol, oo)| {
                        let rel = o - k;
                        let mis = dst_al.is_some_and(|(_, kd)| (kd + rel) % 16 != 0);
                        (ol, oo, rel, mis)
                    })
                    .collect(),
            );
            return;
        };
        let entries: Vec<(u64, mir::Local, u64)> = held
            .into_iter()
            .filter(|&(o, ..)| o + 16 <= k + n)
            .map(|(o, ol, oo)| (o - k, ol, oo))
            .collect();
        if entries.is_empty() {
            return;
        }
        if let Some((dl, kd)) = self.byte_addr_of(&c.dst, 0) {
            let t = taint.entry(dl).or_default();
            for &(rel, ol, oo) in &entries {
                let e = (kd + rel, ol, oo);
                if t.len() < MAX_BYTE_CAPS && !t.contains(&e) {
                    t.push(e);
                }
            }
        }
        plan.copies.insert(key, entries);
    }

    /// [LLM-generated] M7.2m: byte offsets of the pointers (references, raw data
    /// pointers, `Box`, pointer-scalar wrappers; not fn pointers) in a value of type
    /// `ty`, from its layout. Enums with more than one variant only when the whole
    /// value is one pointer scalar.
    fn byte_cap_offsets(&self, ty: Ty<'tcx>, base: u64, out: &mut Vec<u64>, depth: u32) {
        if depth > 6 || out.len() >= MAX_BYTE_CAPS || ty.is_fn_ptr() {
            return;
        }
        let layout = self.cx.layout_of(ty);
        if let rustc_abi::BackendRepr::Scalar(s) = layout.backend_repr
            && matches!(s.primitive(), rustc_abi::Primitive::Pointer(_))
        {
            if !matches!(ty.kind(), ty::FnPtr(..)) {
                out.push(base);
            }
            return;
        }
        if !matches!(layout.variants, rustc_abi::Variants::Single { .. }) {
            return;
        }
        match &layout.fields {
            rustc_abi::FieldsShape::Primitive => {}
            rustc_abi::FieldsShape::Array { stride, count } => {
                if *count == 0 || *count > MAX_BYTE_CAPS as u64 {
                    return;
                }
                let elem = layout.field(self.cx, 0).ty;
                for i in 0..*count {
                    self.byte_cap_offsets(elem, base + i * stride.bytes(), out, depth + 1);
                }
            }
            rustc_abi::FieldsShape::Union(_) | rustc_abi::FieldsShape::Arbitrary { .. } => {
                for i in 0..layout.fields.count() {
                    let f = layout.field(self.cx, i);
                    self.byte_cap_offsets(f.ty, base + layout.fields.offset(i).bytes(), out, depth + 1);
                }
            }
        }
    }

    /// [LLM-generated] M7.2m: the (local, byte offset) a pointer operand points to,
    /// through `&raw [mut|const] l.f`, `&l.f`, pointer casts, copies of
    /// single-assigned temps, `as_ptr` / `as_mut_ptr` calls and a constant `offset`.
    fn byte_addr_of(&self, op: &Operand<'tcx>, depth: u32) -> Option<(mir::Local, u64)> {
        if depth > 8 {
            return None;
        }
        let (def, call) = self.byte_local_def(op)?;
        if let Some((func, args)) = call {
            if self.callee_is(func, &["as_ptr", "as_mut_ptr"]) && args.len() == 1 {
                return self.byte_addr_of(&args[0].node, depth + 1);
            }
            return None;
        }
        match def? {
            Rvalue::Ref(_, _, q) | Rvalue::RawPtr(_, q) => self.byte_place_offset(*q, depth),
            Rvalue::Use(o, _) | Rvalue::Cast(_, o, _) => self.byte_addr_of(o, depth + 1),
            Rvalue::BinaryOp(mir::BinOp::Offset, b) => {
                let (base, off) = &**b;
                let tcx = self.cx.tcx();
                let k = off.constant().and_then(|c| {
                    self.monomorphize(c.const_).try_eval_target_usize(tcx, self.cx.typing_env())
                })?;
                let pty = self.monomorphize(base.ty(self.mir, tcx));
                let esz = self.ptr_pointee_size(pty)?;
                let (bl, bo) = self.byte_addr_of(base, depth + 1)?;
                Some((bl, bo + k.checked_mul(esz)?))
            }
            _ => None,
        }
    }

    /// [LLM-generated] M7.2m: the single definition of a non-argument local operand:
    /// an assignment of the whole local, or a call result.
    fn byte_local_def(
        &self,
        op: &Operand<'tcx>,
    ) -> Option<(
        Option<&'tcx Rvalue<'tcx>>,
        Option<(&'tcx Operand<'tcx>, &'tcx [rustc_span::Spanned<Operand<'tcx>>])>,
    )> {
        let (Operand::Copy(p) | Operand::Move(p)) = op else { return None };
        let l = p.as_local()?;
        if l.as_usize() <= self.mir.arg_count {
            return None;
        }
        let mir: &'tcx mir::Body<'tcx> = self.mir;
        let mut def: Option<&'tcx Rvalue<'tcx>> = None;
        let mut call: Option<(&'tcx Operand<'tcx>, &'tcx [rustc_span::Spanned<Operand<'tcx>>])> = None;
        let mut n = 0;
        for data in mir.basic_blocks.iter() {
            for st in &data.statements {
                if let StatementKind::Assign(a) = &st.kind
                    && a.0.local == l
                {
                    n += 1;
                    if a.0.projection.is_empty() {
                        def = Some(&a.1);
                    }
                }
            }
            if let Some(t) = &data.terminator
                && let mir::TerminatorKind::Call { func, args, destination, .. } = &t.kind
                && destination.local == l
            {
                n += 1;
                if destination.projection.is_empty() {
                    call = Some((func, &args[..]));
                }
            }
        }
        if n != 1 || (def.is_none() && call.is_none()) {
            return None;
        }
        Some((def, call))
    }

    /// [LLM-generated] M7.2m: a constant `usize` operand: a MIR constant, a copy of a
    /// single-assigned one, or a `size_of::<T>()` call (left as a call at O1).
    fn byte_const_usize(&self, op: &Operand<'tcx>, depth: u32) -> Option<u64> {
        let tcx = self.cx.tcx();
        if let Operand::Constant(ct) = op {
            return self.monomorphize(ct.const_).try_eval_target_usize(tcx, self.cx.typing_env());
        }
        if depth > 4 {
            return None;
        }
        let (def, call) = self.byte_local_def(op)?;
        if let Some((func, args)) = call {
            if !args.is_empty() || !self.callee_is(func, &["size_of"]) {
                return None;
            }
            let (_, gargs) = func.const_fn_def()?;
            let t = gargs.types().next()?;
            return Some(self.cx.layout_of(self.monomorphize(t)).size.bytes());
        }
        match def? {
            Rvalue::Use(o, _) => self.byte_const_usize(o, depth + 1),
            _ => None,
        }
    }

    /// [LLM-generated] M7.2m: byte offset of `l.f.g` (field projections only) in `l`.
    /// A leading `Deref` of a pointer local (`&raw const (*r).f`, an inlined
    /// `as_ptr`) continues at what `r` points to.
    fn byte_place_offset(&self, q: mir::Place<'tcx>, depth: u32) -> Option<(mir::Local, u64)> {
        let mut ty = self.monomorphize(self.mir.local_decls[q.local].ty);
        let mut proj = &q.projection[..];
        let (mut base, mut off) = (q.local, 0u64);
        if let [mir::ProjectionElem::Deref, rest @ ..] = proj {
            let r = Operand::Copy(mir::Place::from(q.local));
            (base, off) = self.byte_addr_of(&r, depth + 1)?;
            ty = self.monomorphize(ty.builtin_deref(true)?);
            proj = rest;
        }
        for e in proj.iter() {
            let mir::ProjectionElem::Field(f, fty) = e else { return None };
            let layout = self.cx.layout_of(ty);
            if !matches!(layout.variants, rustc_abi::Variants::Single { .. }) {
                return None;
            }
            off += layout.fields.offset(f.as_usize()).bytes();
            ty = self.monomorphize(*fty);
        }
        Some((base, off))
    }
}

// [LLM-generated] M7.3: owning-only frame slots (`-Zcheri-owning-slots`).
impl<'a, 'tcx, Bx: BuilderMethods<'a, 'tcx>> FunctionCx<'a, 'tcx, Bx> {
    /// Mark the frame slot of a memory local `!mem.owning` when its type can only
    /// hold owning heap pointers, pointers to statics or function pointers (see
    /// `owning_only_ty`), and holds at least one capability. The fact is about the
    /// slot's own bytes: a `Vec<&T>` slot holds the heap buffer pointer, length and
    /// capacity, so it qualifies; the `&T` elements live in the heap buffer.
    pub(crate) fn mem_owning_slot(&self, bx: &mut Bx, place: super::place::PlaceRef<'tcx, Bx::Value>) {
        if !self.mem_annotate() || !bx.tcx().sess.opts.unstable_opts.cheri_owning_slots {
            return;
        }
        if self.owning_only_ty(bx.tcx(), place.layout.ty, 0) == Some(true) {
            bx.mem_owning_slot(place.val.llval);
        }
    }

    /// `Some(has_cap)` if every value of `ty` stores in its own bytes only owning heap
    /// pointers (global allocator), pointers to statics or function pointers; `None`
    /// if it may store a reference, a raw pointer (which may point into a frame), a
    /// union's bytes (`MaybeUninit`) or something not understood. Library container
    /// invariants are trusted: `Box`, `Vec`, `String`, `Rc`, `Arc`, the collections
    /// with `A = Global` point to blocks of the global heap (or are dangling).
    fn owning_only_ty(&self, tcx: TyCtxt<'tcx>, ty: Ty<'tcx>, depth: u32) -> Option<bool> {
        if depth > 8 {
            return None;
        }
        match *ty.kind() {
            ty::Bool | ty::Char | ty::Int(_) | ty::Uint(_) | ty::Float(_) | ty::Never => Some(false),
            ty::FnDef(..) => Some(false),
            ty::FnPtr(..) => Some(true),
            ty::Array(t, _) => self.owning_only_ty(tcx, t, depth + 1),
            ty::Tuple(ts) => {
                let mut cap = false;
                for t in ts.iter() {
                    cap |= self.owning_only_ty(tcx, t, depth + 1)?;
                }
                Some(cap)
            }
            ty::Closure(_, args) => {
                self.owning_only_ty(tcx, args.as_closure().tupled_upvars_ty(), depth + 1)
            }
            ty::Adt(def, args) => {
                if def.is_union() {
                    return None;
                }
                if def.is_box() {
                    return Self::owning_global_alloc(tcx, args.type_at(1)).then_some(true);
                }
                if let Some(ok) = Self::owning_container(tcx, def.did(), args) {
                    return ok.then_some(true);
                }
                let mut cap = false;
                for f in def.all_fields() {
                    let fty = tcx.normalize_erasing_regions(
                        ty::TypingEnv::fully_monomorphized(),
                        ty::Unnormalized::new_wip(f.ty(tcx, args).skip_norm_wip()),
                    );
                    cap |= self.owning_only_ty(tcx, fty, depth + 1)?;
                }
                Some(cap)
            }
            _ => None,
        }
    }

    fn owning_global_alloc(tcx: TyCtxt<'tcx>, ty: Ty<'tcx>) -> bool {
        matches!(*ty.kind(), ty::Adt(d, _)
            if tcx.crate_name(d.did().krate) == sym::alloc && tcx.item_name(d.did()).as_str() == "Global")
    }

    /// `Some(true)`: an `alloc` owning container with the global allocator (or none);
    /// `Some(false)`: the same container with another allocator (it may hand out
    /// blocks of a frame arena); `None`: not one of them.
    fn owning_container(tcx: TyCtxt<'tcx>, did: DefId, args: ty::GenericArgsRef<'tcx>) -> Option<bool> {
        if tcx.crate_name(did.krate) != sym::alloc {
            return None;
        }
        const OWNERS: &[&str] = &[
            "Vec", "String", "Rc", "Arc", "Weak", "BTreeMap", "BTreeSet", "VecDeque",
            "LinkedList", "BinaryHeap",
        ];
        if !OWNERS.contains(&tcx.item_name(did).as_str()) {
            return None;
        }
        let g = tcx.generics_of(did);
        for p in &g.own_params {
            if p.name.as_str() == "A" && matches!(p.kind, ty::GenericParamDefKind::Type { .. }) {
                return Some(Self::owning_global_alloc(tcx, args.type_at(p.index as usize)));
            }
        }
        Some(true)
    }
}

/// [LLM-generated] RC-63: where an FFI borrow/retain decision comes from.
#[derive(Clone, Copy)]
enum FfiOwnStatus {
    /// The Rust type (a reference) or `into_raw`: proved.
    Type,
    /// `#[cheri::ffi_borrow]` / `#[cheri::ffi_retain]`: assumed, a source annotation.
    Src,
    /// rustc's default for a raw pointer: an assumed borrow.
    Default,
}

/// [LLM-generated] RC-63: the `"mem.own"` value of an FFI argument (temporal ABI t0.2 3.1).
fn ffi_own_value(retain: bool, family: bool, status: FfiOwnStatus) -> &'static str {
    use FfiOwnStatus::*;
    match (retain, family, status) {
        (false, false, Type) => "k=borrow,st=proved,org=type",
        (false, false, Src) => "k=borrow,st=assumed,org=src",
        (false, false, Default) => "k=borrow,st=assumed",
        (true, false, Type) => "k=retain,st=proved,org=type",
        (true, false, Src | Default) => "k=retain,st=assumed,org=src",
        (false, true, Type) => "k=borrow,fam=__rust_alloc,st=proved,org=type",
        (false, true, Src) => "k=borrow,fam=__rust_alloc,st=assumed,org=src",
        (false, true, Default) => "k=borrow,fam=__rust_alloc,st=assumed",
        (true, true, Type) => "k=retain,fam=__rust_alloc,st=proved,org=type",
        (true, true, Src | Default) => "k=retain,fam=__rust_alloc,st=assumed,org=src",
    }
}
