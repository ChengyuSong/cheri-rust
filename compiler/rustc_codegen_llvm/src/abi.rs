use std::cmp;

use libc::c_uint;
use rustc_abi::{
    ArmCall, BackendRepr, CHERIoTCall, CanonAbi, Float, HasDataLayout, Integer, InterruptKind,
    Primitive, Reg, RegKind, Size, X86Call,
};
use rustc_codegen_ssa::MemFlags;
use rustc_codegen_ssa::common::PreserveCheriTags;
use rustc_codegen_ssa::mir::operand::{OperandRef, OperandValue};
use rustc_codegen_ssa::mir::place::{PlaceRef, PlaceValue};
use rustc_codegen_ssa::traits::*;
use rustc_middle::ty;
use rustc_middle::ty::Ty;
use rustc_middle::ty::layout::LayoutOf;
use rustc_session::{Session, config};
use rustc_span::bug;
use rustc_target::callconv::{
    ArgAbi, ArgAttribute, ArgAttributes, ArgExtension, CastTarget, CheriRangeLen, FnAbi, IndirectMode,
    PassMode,
};
use rustc_target::spec::{Arch, SanitizerSet};
use smallvec::SmallVec;

use crate::attributes::{self, llfn_attrs_from_instance};
use crate::builder::Builder;
use crate::context::CodegenCx;
use crate::llvm::{self, Attribute, AttributePlace, Type, Value};
use crate::type_of::LayoutLlvmExt;

trait ArgAttributesExt {
    fn apply_attrs_to_llfn(&self, idx: AttributePlace, cx: &CodegenCx<'_, '_>, llfn: &Value);
    fn apply_attrs_to_callsite(
        &self,
        idx: AttributePlace,
        cx: &CodegenCx<'_, '_>,
        callsite: &Value,
    );
}

const ABI_AFFECTING_ATTRIBUTES: [(ArgAttribute, llvm::AttributeKind); 1] =
    [(ArgAttribute::InReg, llvm::AttributeKind::InReg)];

const OPTIMIZATION_ATTRIBUTES: [(ArgAttribute, llvm::AttributeKind); 6] = [
    (ArgAttribute::NoAlias, llvm::AttributeKind::NoAlias),
    (ArgAttribute::NonNull, llvm::AttributeKind::NonNull),
    (ArgAttribute::ReadOnly, llvm::AttributeKind::ReadOnly),
    (ArgAttribute::NoUndef, llvm::AttributeKind::NoUndef),
    (ArgAttribute::Writable, llvm::AttributeKind::Writable),
    // Our internal NoFree attribute still allows deallocation of zero-size allocations. However,
    // these don't render any bytes non-dereferenceable, so it's still fine to apply LLVM NoFree
    // for them.
    (ArgAttribute::NoFree, llvm::AttributeKind::NoFree),
];

const CAPTURES_ATTRIBUTES: [(ArgAttribute, llvm::AttributeKind); 3] = [
    (ArgAttribute::CapturesNone, llvm::AttributeKind::CapturesNone),
    (ArgAttribute::CapturesAddress, llvm::AttributeKind::CapturesAddress),
    (ArgAttribute::CapturesReadOnly, llvm::AttributeKind::CapturesReadOnly),
];

fn get_attrs<'ll>(
    this: &ArgAttributes,
    cx: &CodegenCx<'ll, '_>,
    place: AttributePlace,
) -> SmallVec<[&'ll Attribute; 8]> {
    let mut regular = this.regular;

    let mut attrs = SmallVec::new();

    // ABI-affecting attributes must always be applied
    for (attr, llattr) in ABI_AFFECTING_ATTRIBUTES {
        if regular.contains(attr) {
            attrs.push(llattr.create_attr(cx.llcx));
        }
    }
    // [LLM-generated] RC-64 (spatial ABI s0.3 rule 4): a source contract is an assumed
    // fact and may only add protection. Its nullness and alignment live in our own
    // "mem.span"; no standard attribute LLVM would trust (align, nonnull,
    // dereferenceable, noalias, readonly, noundef, nofree, captures) and no
    // "mem.alloc_inbounds", which lets the late pass skip narrows.
    let assumed = regular.contains(ArgAttribute::CheriAssumed);
    if let Some(align) = this.pointee_align
        && !assumed
    {
        attrs.push(llvm::CreateAlignmentAttr(cx.llcx, align.bytes()));
    }
    match this.arg_ext {
        ArgExtension::None => {}
        ArgExtension::Zext => attrs.push(llvm::AttributeKind::ZExt.create_attr(cx.llcx)),
        ArgExtension::Sext => attrs.push(llvm::AttributeKind::SExt.create_attr(cx.llcx)),
    }

    // CHERI M2 (local prototype): semantic fact for CheriSkipNarrow, emitted at every opt level.
    if regular.contains(ArgAttribute::AllocInbounds) && !assumed {
        attrs.push(llvm::CreateAttrString(cx.llcx, "mem.alloc_inbounds"));
    }
    // CHERI M3.2: `valid_box`'s allocator family.
    // [LLM-generated] RC-63 (temporal ABI t0.2 3.1): an ownership fact, "mem.own", with
    // the family of `#[rustc_deallocator]`'s shim: the callee consumes a Box parameter,
    // the caller owns a Box return. Proved for a Rust `Box<T>`, assumed for a source
    // contract. The late LLVM passes still read the old "alloc-family" / "mem.box_family"
    // parameter spellings for one release.
    if regular.contains(ArgAttribute::BoxFamily) {
        let v = match (matches!(place, AttributePlace::ReturnValue), assumed) {
            (false, false) => "k=consume,fam=__rust_alloc,st=proved,org=type",
            (false, true) => "k=consume,fam=__rust_alloc,st=assumed,org=src",
            (true, false) => "k=own,fam=__rust_alloc,st=proved,org=type",
            (true, true) => "k=own,fam=__rust_alloc,st=assumed,org=src",
        };
        attrs.push(llvm::CreateAttrStringValue(cx.llcx, "mem.own", v));
    }
    // [LLM-generated] RC-71 (unified ABI u0.2 3.1 P5): LLVM `noalias` is a premise for
    // no proved fact in our passes, so the exclusivity Rust guarantees is restated in
    // our vocabulary. `noalias` without `readonly` and outside a Box is `&mut T`, a
    // moved-in argument copy or the return slot: exclusive for the call.
    if regular.contains(ArgAttribute::NoAlias)
        && !regular.contains(ArgAttribute::ReadOnly)
        && !regular.contains(ArgAttribute::BoxFamily)
        && !assumed
        && !matches!(place, AttributePlace::ReturnValue)
    {
        attrs.push(llvm::CreateAttrStringValue(
            cx.llcx,
            "mem.own",
            "k=borrow,mut,st=proved,org=type",
        ));
    }
    // RC-63 (spatial ABI s0.3 decision 1): `valid_cstr` is an assumed "mem.span" with a
    // NUL-terminated extent (was "mem.cstr").
    if regular.contains(ArgAttribute::CStr) {
        let v = if regular.contains(ArgAttribute::NonNull) {
            "n=z,esz=1,acc=r,nn,st=assumed,org=src"
        } else {
            "n=z,esz=1,acc=r,st=assumed,org=src"
        };
        attrs.push(llvm::CreateAttrStringValue(cx.llcx, "mem.span", v));
    }
    // RC-64: a `valid_ref` / `valid_ref_mut` parameter contract is one element, as an
    // assumed "mem.span" (was dereferenceable).
    let deref = this.pointee_size.bytes();
    if assumed && deref != 0 && !matches!(place, AttributePlace::ReturnValue) {
        let acc = if regular.contains(ArgAttribute::ReadOnly) { "r" } else { "rw" };
        let nn = if regular.contains(ArgAttribute::NonNull) { ",nn" } else { "" };
        let al = match this.pointee_align {
            Some(a) if a.bytes() > 1 => format!(",al={}", a.bytes()),
            _ => String::new(),
        };
        let v = format!("n=c1,esz={deref},acc={acc}{nn}{al},st=assumed,org=src");
        attrs.push(llvm::CreateAttrStringValue(cx.llcx, "mem.span", &v));
    }
    // Only apply remaining attributes when optimizing
    if cx.sess().opts.optimize != config::OptLevel::No && assumed {
        // A raw pointer or integer argument is `noundef` by Rust's validity rules,
        // whatever the contract says; nothing else is emitted for it.
        if regular.contains(ArgAttribute::NoUndef) {
            attrs.push(llvm::AttributeKind::NoUndef.create_attr(cx.llcx));
        }
    } else if cx.sess().opts.optimize != config::OptLevel::No {
        // dereferenceable in LLVM currently implies nofree, so only emit dereferenceable if nofree
        // is also set.
        if deref != 0 && regular.contains(ArgAttribute::NoFree) {
            if regular.contains(ArgAttribute::NonNull) {
                attrs.push(llvm::CreateDereferenceableAttr(cx.llcx, deref));
            } else {
                attrs.push(llvm::CreateDereferenceableOrNullAttr(cx.llcx, deref));
            }
            regular -= ArgAttribute::NonNull;
        }
        for (attr, llattr) in OPTIMIZATION_ATTRIBUTES {
            if regular.contains(attr) {
                attrs.push(llattr.create_attr(cx.llcx));
            }
        }
        if regular.contains(ArgAttribute::CapturesRetBorrow) {
            attrs.push(llvm::AttributeKind::CapturesRetBorrow.create_attr(cx.llcx));
        } else {
            for (attr, llattr) in CAPTURES_ATTRIBUTES {
                if regular.contains(attr) {
                    attrs.push(llattr.create_attr(cx.llcx));
                    break;
                }
            }
        }
    } else if cx.tcx.sess.sanitizers().contains(SanitizerSet::MEMORY) {
        // If we're not optimising, *but* memory sanitizer is on, emit noundef, since it affects
        // memory sanitizer's behavior.

        if regular.contains(ArgAttribute::NoUndef) {
            attrs.push(llvm::AttributeKind::NoUndef.create_attr(cx.llcx));
        }
    }

    attrs
}

impl ArgAttributesExt for ArgAttributes {
    fn apply_attrs_to_llfn(&self, idx: AttributePlace, cx: &CodegenCx<'_, '_>, llfn: &Value) {
        let attrs = get_attrs(self, cx, idx);
        attributes::apply_to_llfn(llfn, idx, &attrs);
    }

    fn apply_attrs_to_callsite(
        &self,
        idx: AttributePlace,
        cx: &CodegenCx<'_, '_>,
        callsite: &Value,
    ) {
        let attrs = get_attrs(self, cx, idx);
        attributes::apply_to_callsite(callsite, idx, &attrs);
    }
}

pub(crate) trait LlvmType {
    fn llvm_type<'ll>(&self, cx: &CodegenCx<'ll, '_>) -> &'ll Type;
}

impl LlvmType for Reg {
    fn llvm_type<'ll>(&self, cx: &CodegenCx<'ll, '_>) -> &'ll Type {
        match self.kind {
            RegKind::Integer => cx.type_ix(self.size.bits()),
            RegKind::Float => match self.size.bits() {
                16 => cx.type_f16(),
                32 => cx.type_f32(),
                64 => cx.type_f64(),
                128 => cx.type_f128(),
                _ => bug!("unsupported float: {:?}", self),
            },
            RegKind::Vector { hint_vector_elem } => {
                // NOTE: it is valid to ignore the element type hint (and always pick i8).
                // But providing a more accurate type means fewer casts in LLVM IR,
                // which helps with optimization.
                let ty = match hint_vector_elem {
                    Primitive::Int(integer, _) => match integer {
                        Integer::I8 => cx.type_ix(8),
                        Integer::I16 => cx.type_ix(16),
                        Integer::I32 => cx.type_ix(32),
                        Integer::I64 => cx.type_ix(64),
                        Integer::I128 => cx.type_ix(128),
                    },
                    Primitive::Float(float) => match float {
                        Float::F16 => cx.type_f16(),
                        Float::F16B => cx.type_f16b(),
                        Float::F32 => cx.type_f32(),
                        Float::F64 => cx.type_f64(),
                        Float::F128 => cx.type_f128(),
                    },
                    Primitive::Pointer(_) => cx.type_ptr(),
                };

                assert!(
                    self.size.bytes().is_multiple_of(hint_vector_elem.in_memory_size(cx).bytes())
                );
                let len = self.size.bytes() / hint_vector_elem.in_memory_size(cx).bytes();
                cx.type_vector(ty, len)
            }
        }
    }
}

impl LlvmType for CastTarget {
    fn llvm_type<'ll>(&self, cx: &CodegenCx<'ll, '_>) -> &'ll Type {
        let rest_ll_unit = self.rest.unit.llvm_type(cx);
        let rest_count = if self.rest.total == Size::ZERO {
            0
        } else {
            assert_ne!(
                self.rest.unit.size,
                Size::ZERO,
                "total size {:?} cannot be divided into units of zero size",
                self.rest.total
            );
            if !self.rest.total.bytes().is_multiple_of(self.rest.unit.size.bytes()) {
                assert_eq!(self.rest.unit.kind, RegKind::Integer, "only int regs can be split");
            }
            self.rest.total.bytes().div_ceil(self.rest.unit.size.bytes())
        };

        // Simplify to a single unit or an array if there's no prefix.
        // This produces the same layout, but using a simpler type.
        if self.prefix.is_empty() {
            // We can't do this if is_consecutive is set and the unit would get
            // split on the target. Currently, this is only relevant for i128
            // registers.
            if rest_count == 1 && (!self.rest.is_consecutive || self.rest.unit != Reg::i128()) {
                return rest_ll_unit;
            }

            return cx.type_array(rest_ll_unit, rest_count);
        }

        // Generate a struct type with the prefix and the "rest" arguments.
        let prefix_args = self.prefix.iter().map(|reg| reg.llvm_type(cx));
        let rest_args = (0..rest_count).map(|_| rest_ll_unit);
        let args: Vec<_> = prefix_args.chain(rest_args).collect();
        cx.type_struct(&args, false)
    }
}

trait ArgAbiExt<'ll, 'tcx> {
    fn store(
        &self,
        bx: &mut Builder<'_, 'll, 'tcx>,
        val: &'ll Value,
        dst: PlaceRef<'tcx, &'ll Value>,
    );
    fn store_fn_arg(
        &self,
        bx: &mut Builder<'_, 'll, 'tcx>,
        idx: &mut usize,
        dst: PlaceRef<'tcx, &'ll Value>,
    );
}

impl<'ll, 'tcx> ArgAbiExt<'ll, 'tcx> for ArgAbi<'tcx, Ty<'tcx>> {
    /// Stores a direct/indirect value described by this ArgAbi into a
    /// place for the original Rust type of this argument/return.
    /// Can be used for both storing formal arguments into Rust variables
    /// or results of call/invoke instructions into their destinations.
    fn store(
        &self,
        bx: &mut Builder<'_, 'll, 'tcx>,
        val: &'ll Value,
        dst: PlaceRef<'tcx, &'ll Value>,
    ) {
        match &self.mode {
            PassMode::Ignore => {}
            // Sized indirect arguments
            PassMode::Indirect { attrs, meta_attrs: None, address_space: _, mode: _ } => {
                let align = attrs.pointee_align.unwrap_or(self.layout.align.abi);
                OperandValue::Ref(PlaceValue::new_sized(val, align)).store(bx, dst);
            }
            // Unsized indirect arguments cannot be stored
            PassMode::Indirect { attrs: _, meta_attrs: Some(_), address_space: _, mode: _ } => {
                bug!("unsized `ArgAbi` cannot be stored");
            }
            PassMode::Cast { cast, pad_i32_count: _ } => {
                // The ABI mandates that the value is passed as a different struct representation.
                // Spill and reload it from the stack to convert from the ABI representation to
                // the Rust representation.
                let scratch_size = cast.size(bx);
                let scratch_align = cast.align(bx);
                // Note that the ABI type may be either larger or smaller than the Rust type,
                // due to the presence or absence of trailing padding. For example:
                // - On some ABIs, the Rust layout { f64, f32, <f32 padding> } may omit padding
                //   when passed by value, making it smaller.
                // - On some ABIs, the Rust layout { u16, u16, u16 } may be padded up to 8 bytes
                //   when passed by value, making it larger.
                let copy_bytes =
                    cmp::min(cast.unaligned_size(bx).bytes(), self.layout.size.bytes());
                // Allocate some scratch space...
                let llscratch = bx.alloca(scratch_size, scratch_align);
                bx.lifetime_start(llscratch, scratch_size);
                // ...store the value...
                rustc_codegen_ssa::mir::store_cast(bx, cast, val, llscratch, scratch_align);
                // ... and then memcpy it to the intended destination.
                bx.memcpy(
                    dst.val.llval,
                    self.layout.align.abi,
                    llscratch,
                    scratch_align,
                    bx.const_usize(copy_bytes),
                    MemFlags::empty(),
                    None,
                    // Handling of CHERI capabilities could probably be more efficient.
                    PreserveCheriTags::Unknown,
                );
                bx.lifetime_end(llscratch, scratch_size);
            }
            PassMode::Pair(..) | PassMode::Direct { .. } => {
                OperandRef::from_immediate_or_packed_pair(bx, val, self.layout).val.store(bx, dst);
            }
        }
    }

    fn store_fn_arg(
        &self,
        bx: &mut Builder<'_, 'll, 'tcx>,
        idx: &mut usize,
        dst: PlaceRef<'tcx, &'ll Value>,
    ) {
        let mut next = || {
            let val = llvm::get_param(bx.llfn(), *idx as c_uint);
            *idx += 1;
            val
        };
        match self.mode {
            PassMode::Ignore => {}
            PassMode::Pair(..) => {
                OperandValue::Pair(next(), next()).store(bx, dst);
            }
            PassMode::Indirect { attrs: _, meta_attrs: Some(_), address_space: _, mode: _ } => {
                bug!("unsized `ArgAbi` cannot be stored");
            }
            PassMode::Direct(_)
            | PassMode::Indirect { attrs: _, meta_attrs: None, address_space: _, mode: _ }
            | PassMode::Cast { .. } => {
                let next_arg = next();
                self.store(bx, next_arg, dst);
            }
        }
    }
}

impl<'ll, 'tcx> ArgAbiBuilderMethods<'tcx> for Builder<'_, 'll, 'tcx> {
    fn store_fn_arg(
        &mut self,
        arg_abi: &ArgAbi<'tcx, Ty<'tcx>>,
        idx: &mut usize,
        dst: PlaceRef<'tcx, Self::Value>,
    ) {
        arg_abi.store_fn_arg(self, idx, dst)
    }
    fn store_arg(
        &mut self,
        arg_abi: &ArgAbi<'tcx, Ty<'tcx>>,
        val: &'ll Value,
        dst: PlaceRef<'tcx, &'ll Value>,
    ) {
        arg_abi.store(self, val, dst)
    }
}

pub(crate) trait FnAbiLlvmExt<'ll, 'tcx> {
    fn llvm_type(&self, cx: &CodegenCx<'ll, 'tcx>) -> &'ll Type;
    fn ptr_to_llvm_type(&self, cx: &CodegenCx<'ll, 'tcx>) -> &'ll Type;
    fn llvm_cconv(&self, cx: &CodegenCx<'ll, 'tcx>) -> llvm::CallConv;

    /// Apply attributes to a function declaration/definition.
    fn apply_attrs_llfn(
        &self,
        cx: &CodegenCx<'ll, 'tcx>,
        llfn: &'ll Value,
        instance: Option<ty::Instance<'tcx>>,
    );

    /// Apply attributes to a function call.
    fn apply_attrs_callsite(&self, bx: &mut Builder<'_, 'll, 'tcx>, callsite: &'ll Value);
}

impl<'ll, 'tcx> FnAbiLlvmExt<'ll, 'tcx> for FnAbi<'tcx, Ty<'tcx>> {
    fn llvm_type(&self, cx: &CodegenCx<'ll, 'tcx>) -> &'ll Type {
        // Ignore "extra" args from the call site for C variadic functions.
        // Only the "fixed" args are part of the LLVM function signature.
        let args =
            if self.c_variadic { &self.args[..self.fixed_count as usize] } else { &self.args };

        // This capacity calculation is approximate.
        let mut llargument_tys = Vec::with_capacity(
            self.args.len() + if let PassMode::Indirect { .. } = self.ret.mode { 1 } else { 0 },
        );

        let llreturn_ty = match &self.ret.mode {
            PassMode::Ignore => cx.type_void(),
            PassMode::Direct(_) | PassMode::Pair(..) => self.ret.layout.immediate_llvm_type(cx),
            PassMode::Cast { cast, pad_i32_count: _ } => cast.llvm_type(cx),
            PassMode::Indirect { address_space, .. } => {
                let ty = if let Some(address_space) = address_space {
                    cx.type_ptr_ext(*address_space)
                } else {
                    cx.type_ptr()
                };
                llargument_tys.push(ty);
                cx.type_void()
            }
        };

        for arg in args {
            // Note that the exact number of arguments pushed here is carefully synchronized with
            // code all over the place, both in the codegen_llvm and codegen_ssa crates. That's how
            // other code then knows which LLVM argument(s) correspond to the n-th Rust argument.
            let llarg_ty = match &arg.mode {
                PassMode::Ignore => continue,
                PassMode::Direct(_) => {
                    // ABI-compatible Rust types have the same `layout.abi` (up to validity ranges),
                    // and for Scalar ABIs the LLVM type is fully determined by `layout.abi`,
                    // guaranteeing that we generate ABI-compatible LLVM IR.
                    arg.layout.immediate_llvm_type(cx)
                }
                PassMode::Pair(..) => {
                    // ABI-compatible Rust types have the same `layout.abi` (up to validity ranges),
                    // so for ScalarPair we can easily be sure that we are generating ABI-compatible
                    // LLVM IR.
                    llargument_tys.push(arg.layout.scalar_pair_element_llvm_type(cx, 0, true));
                    llargument_tys.push(arg.layout.scalar_pair_element_llvm_type(cx, 1, true));
                    continue;
                }
                PassMode::Indirect { attrs: _, meta_attrs: Some(_), address_space: _, mode: _ } => {
                    // Construct the type of a (wide) pointer to `ty`, and pass its two fields.
                    // Any two ABI-compatible unsized types have the same metadata type and
                    // moreover the same metadata value leads to the same dynamic size and
                    // alignment, so this respects ABI compatibility.
                    let ptr_ty = Ty::new_mut_ptr(cx.tcx, arg.layout.ty);
                    let ptr_layout = cx.layout_of(ptr_ty);
                    llargument_tys.push(ptr_layout.scalar_pair_element_llvm_type(cx, 0, true));
                    llargument_tys.push(ptr_layout.scalar_pair_element_llvm_type(cx, 1, true));
                    continue;
                }
                PassMode::Indirect { attrs: _, meta_attrs: None, address_space, mode: _ } => {
                    if let Some(address_space) = address_space {
                        cx.type_ptr_ext(*address_space)
                    } else {
                        cx.type_ptr()
                    }
                }
                PassMode::Cast { cast, pad_i32_count } => {
                    // Add padding.
                    llargument_tys.extend(std::iter::repeat_n(
                        Reg::i32().llvm_type(cx),
                        usize::from(*pad_i32_count),
                    ));

                    // Compute the LLVM type we use for this function from the cast type.
                    // We assume here that ABI-compatible Rust types have the same cast type.
                    cast.llvm_type(cx)
                }
            };
            llargument_tys.push(llarg_ty);
        }

        if self.c_variadic {
            cx.type_variadic_func(&llargument_tys, llreturn_ty)
        } else {
            cx.type_func(&llargument_tys, llreturn_ty)
        }
    }

    fn ptr_to_llvm_type(&self, cx: &CodegenCx<'ll, 'tcx>) -> &'ll Type {
        cx.type_ptr_ext(cx.data_layout().instruction_address_space)
    }

    fn llvm_cconv(&self, cx: &CodegenCx<'ll, 'tcx>) -> llvm::CallConv {
        to_llvm_calling_convention(cx.tcx.sess, self.conv)
    }

    fn apply_attrs_llfn(
        &self,
        cx: &CodegenCx<'ll, 'tcx>,
        llfn: &'ll Value,
        instance: Option<ty::Instance<'tcx>>,
    ) {
        let mut func_attrs = SmallVec::<[_; 3]>::new();
        if self.ret.layout.is_uninhabited() {
            func_attrs.push(llvm::AttributeKind::NoReturn.create_attr(cx.llcx));
        }
        if !self.can_unwind {
            func_attrs.push(llvm::AttributeKind::NoUnwind.create_attr(cx.llcx));
        }
        match self.conv {
            CanonAbi::Interrupt(InterruptKind::RiscvMachine) => {
                func_attrs.push(llvm::CreateAttrStringValue(cx.llcx, "interrupt", "machine"))
            }
            CanonAbi::Interrupt(InterruptKind::RiscvSupervisor) => {
                func_attrs.push(llvm::CreateAttrStringValue(cx.llcx, "interrupt", "supervisor"))
            }
            CanonAbi::Arm(ArmCall::CCmseNonSecureEntry) => {
                func_attrs.push(llvm::CreateAttrString(cx.llcx, "cmse_nonsecure_entry"))
            }
            _ => (),
        }
        attributes::apply_to_llfn(llfn, llvm::AttributePlace::Function, &{ func_attrs });

        // CHERI M3.2: LLVM index of each Rust argument's first part, for `"mem.span"`.
        let llidx = cheri_llvm_arg_starts(self);
        // [LLM-generated] RC-63 (spatial ABI s0.3 decision 1): the extent is a "mem.span"
        // (was "mem.range"="<len>:<esz>"): proved for a Rust `&[T]` / `&str` (its length is
        // the pair's second half), assumed for a raw `(ptr, len)` source contract.
        let cheri_range = |attrs: &ArgAttributes,
                           place: AttributePlace,
                           pair_next: Option<u32>,
                           ty: Ty<'tcx>| {
            let Some((len, size)) = attrs.cheri.get_range() else { return };
            // A raw `(ptr, len)` contract: the element is the pointee.
            let Some(size) = size.or_else(|| ty.builtin_deref(true).map(|p| cx.layout_of(p).size))
            else {
                return;
            };
            let (len_idx, status) = match len {
                CheriRangeLen::PairNext => (pair_next, "st=proved,org=type"),
                CheriRangeLen::Arg(a) => {
                    (llidx.get(a as usize).copied().flatten(), "st=assumed,org=src")
                }
            };
            if let Some(li) = len_idx {
                let acc = match *ty.kind() {
                    ty::Ref(_, _, m) | ty::RawPtr(_, m) if m.is_mut() => "rw",
                    _ => "r",
                };
                let nn = if attrs.regular.contains(ArgAttribute::NonNull) { ",nn" } else { "" };
                let al = match attrs.pointee_align {
                    Some(a) if a.bytes() > 1 => format!(",al={}", a.bytes()),
                    _ => String::new(),
                };
                let v = format!("n=a{li},esz={},acc={acc}{nn}{al},{status}", size.bytes());
                attributes::apply_to_llfn(
                    llfn,
                    place,
                    &[llvm::CreateAttrStringValue(cx.llcx, "mem.span", &v)],
                );
            }
        };
        let cheri_len_range = |attrs: &ArgAttributes, place: AttributePlace, scalar: rustc_abi::Scalar| {
            let Some(elem) = attrs.cheri.get_len_elem().map(|e| e.bytes()) else { return };
            if cx.sess().opts.optimize == config::OptLevel::No {
                return;
            }
            if let Primitive::Int(int, false) = scalar.primitive() {
                let max = int.signed_max() as u64 / elem;
                attributes::apply_to_llfn(
                    llfn,
                    place,
                    &[llvm::CreateRangeAttr(
                        cx.llcx,
                        scalar.in_memory_size(cx),
                        rustc_abi::WrappingRange { start: 0, end: u128::from(max) },
                    )],
                );
            }
        };

        let mut i = 0;
        let mut apply = |attrs: &ArgAttributes| {
            attrs.apply_attrs_to_llfn(llvm::AttributePlace::Argument(i), cx, llfn);
            i += 1;
            i - 1
        };

        let apply_range_attr = |idx: AttributePlace, scalar: rustc_abi::Scalar| {
            if cx.sess().opts.optimize != config::OptLevel::No
                && matches!(scalar.primitive(), Primitive::Int(..))
                // If the value is a boolean, the range is 0..2 and that ultimately
                // become 0..0 when the type becomes i1, which would be rejected
                // by the LLVM verifier.
                && !scalar.is_bool()
                // LLVM also rejects full range.
                && !scalar.is_always_valid(cx)
            {
                attributes::apply_to_llfn(
                    llfn,
                    idx,
                    &[llvm::CreateRangeAttr(
                        cx.llcx,
                        scalar.in_memory_size(cx),
                        scalar.valid_range(cx),
                    )],
                );
            }
        };

        match &self.ret.mode {
            PassMode::Direct(attrs) => {
                attrs.apply_attrs_to_llfn(llvm::AttributePlace::ReturnValue, cx, llfn);
                if let BackendRepr::Scalar(scalar) = self.ret.layout.backend_repr {
                    apply_range_attr(llvm::AttributePlace::ReturnValue, scalar);
                }
                cheri_range(attrs, llvm::AttributePlace::ReturnValue, None, self.ret.layout.ty);
            }
            PassMode::Indirect { attrs, meta_attrs: _, address_space: _, mode } => {
                assert!(*mode == IndirectMode::Pointer);
                let i = apply(attrs);
                let sret = llvm::CreateStructRetAttr(
                    cx.llcx,
                    cx.type_array(cx.type_i8(), self.ret.layout.size.bytes()),
                );
                attributes::apply_to_llfn(llfn, llvm::AttributePlace::Argument(i), &[sret]);
                if cx.sess().opts.optimize != config::OptLevel::No {
                    attributes::apply_to_llfn(
                        llfn,
                        llvm::AttributePlace::Argument(i),
                        &[
                            llvm::AttributeKind::Writable.create_attr(cx.llcx),
                            llvm::AttributeKind::DeadOnUnwind.create_attr(cx.llcx),
                        ],
                    );
                }
            }
            PassMode::Cast { cast, pad_i32_count: _ } => {
                cast.attrs.apply_attrs_to_llfn(llvm::AttributePlace::ReturnValue, cx, llfn);
            }
            _ => {}
        }
        for arg in self.args.iter() {
            match &arg.mode {
                PassMode::Ignore => {}
                PassMode::Indirect {
                    attrs,
                    meta_attrs: None,
                    address_space: _,
                    mode: IndirectMode::OnStack,
                } => {
                    let i = apply(attrs);
                    let byval = llvm::CreateByValAttr(
                        cx.llcx,
                        cx.type_array(cx.type_i8(), arg.layout.size.bytes()),
                    );
                    attributes::apply_to_llfn(llfn, llvm::AttributePlace::Argument(i), &[byval]);
                }
                PassMode::Indirect {
                    attrs,
                    meta_attrs: None,
                    address_space: _,
                    mode: IndirectMode::AmdgpuKernelArg,
                } => {
                    let i = apply(attrs);
                    let byref = llvm::CreateByRefAttr(
                        cx.llcx,
                        cx.type_array(cx.type_i8(), arg.layout.size.bytes()),
                    );
                    attributes::apply_to_llfn(llfn, llvm::AttributePlace::Argument(i), &[byref]);
                }
                PassMode::Direct(attrs) => {
                    let i = apply(attrs);
                    if let BackendRepr::Scalar(scalar) = arg.layout.backend_repr {
                        if attrs.cheri.get_len_elem().is_some() {
                            cheri_len_range(attrs, llvm::AttributePlace::Argument(i), scalar);
                        } else {
                            apply_range_attr(llvm::AttributePlace::Argument(i), scalar);
                        }
                    }
                    cheri_range(attrs, llvm::AttributePlace::Argument(i), None, arg.layout.ty);
                }
                PassMode::Indirect {
                    attrs,
                    meta_attrs: None,
                    address_space: _,
                    mode: IndirectMode::Pointer,
                } => {
                    let i = apply(attrs);
                    if cx.sess().opts.optimize != config::OptLevel::No {
                        attributes::apply_to_llfn(
                            llfn,
                            llvm::AttributePlace::Argument(i),
                            &[llvm::AttributeKind::DeadOnReturn.create_attr(cx.llcx)],
                        );
                    }
                }
                PassMode::Indirect {
                    attrs,
                    meta_attrs: Some(meta_attrs),
                    address_space: _,
                    mode,
                } => {
                    assert!(*mode == IndirectMode::Pointer);
                    apply(attrs);
                    apply(meta_attrs);
                }
                PassMode::Pair(a, b) => {
                    let i = apply(a);
                    let ii = apply(b);
                    cheri_range(a, llvm::AttributePlace::Argument(i), Some(ii), arg.layout.ty);
                    if let BackendRepr::ScalarPair { a: scalar_a, b: scalar_b, b_offset: _ } =
                        arg.layout.backend_repr
                    {
                        apply_range_attr(llvm::AttributePlace::Argument(i), scalar_a);
                        let primitive_b = scalar_b.primitive();
                        let scalar_b = if let rustc_abi::Primitive::Int(int, false) = primitive_b
                            && let ty::Ref(_, pointee_ty, _) = *arg.layout.ty.kind()
                            && let ty::Slice(element_ty) = *pointee_ty.kind()
                            && let elem_size = cx.layout_of(element_ty).size
                            && elem_size != rustc_abi::Size::ZERO
                        {
                            // Ideally the layout calculations would have set the range,
                            // but that's complicated due to cycles, so in the mean time
                            // we calculate and apply it here.
                            debug_assert!(scalar_b.is_always_valid(cx));
                            let isize_max = int.signed_max() as u64;
                            rustc_abi::Scalar::Initialized {
                                value: primitive_b,
                                valid_range: rustc_abi::WrappingRange {
                                    start: 0,
                                    end: u128::from(isize_max / elem_size.bytes()),
                                },
                            }
                        } else {
                            scalar_b
                        };
                        apply_range_attr(llvm::AttributePlace::Argument(ii), scalar_b);
                    }
                }
                PassMode::Cast { cast, pad_i32_count } => {
                    for _ in 0..*pad_i32_count {
                        apply(&ArgAttributes::new());
                    }
                    apply(&cast.attrs);
                }
            }
        }

        // CHERI M3.2: canonical type-contract record for the M3.4 manifest.
        if let Some(instance) = instance
            && let Some(canon) = cheri_contract_canon(cx, self, instance, &llidx)
        {
            attributes::apply_to_llfn(
                llfn,
                llvm::AttributePlace::Function,
                &[llvm::CreateAttrStringValue(cx.llcx, "mem.contract", &canon)],
            );
        }

        // [LLM-generated] M7.2f: mark functions that free or relocate a heap block by
        // their `#[rustc_cheri_spec]` (and drop glue that reaches one), so the late CHERI
        // pass can untag address-only register copies before calls to them.
        if let Some(instance) = instance
            && let Some(kind) = cheri_spec_free_mark(cx, instance)
        {
            attributes::apply_to_llfn(
                llfn,
                llvm::AttributePlace::Function,
                &[llvm::CreateAttrStringValue(cx.llcx, "mem.spec_frees", kind)],
            );
        }

        // [LLM-generated] M7.2g: callee store marks. Parameter `src` gets
        // "mem.stores_into"="<key>:<off>" (or "<key>:<off>:*<d>" when the stored value is
        // read at byte offset d through `src`); parameter `dst` gets
        // "mem.stores_into_dst"="<key>". The key pairs the two, so a later change to the
        // parameter list (dead argument removal) cannot point a mark at the wrong one.
        if let Some(instance) = instance {
            cheri_apply_store_marks(cx, self, llfn, instance);
        }

        // If the declaration has an associated instance, compute extra attributes based on that.
        if let Some(instance) = instance {
            llfn_attrs_from_instance(
                cx,
                cx.tcx,
                llfn,
                &cx.tcx.codegen_instance_attrs(instance.def),
                Some(instance),
                cx.sanitizer_ignorelist.as_ref(),
            );
        }
    }

    fn apply_attrs_callsite(&self, bx: &mut Builder<'_, 'll, 'tcx>, callsite: &'ll Value) {
        let mut func_attrs = SmallVec::<[_; 2]>::new();
        if self.ret.layout.is_uninhabited() {
            func_attrs.push(llvm::AttributeKind::NoReturn.create_attr(bx.cx.llcx));
        }
        if !self.can_unwind {
            func_attrs.push(llvm::AttributeKind::NoUnwind.create_attr(bx.cx.llcx));
        }
        attributes::apply_to_callsite(callsite, llvm::AttributePlace::Function, &{ func_attrs });

        let mut i = 0;
        let mut apply = |cx: &CodegenCx<'_, '_>, attrs: &ArgAttributes| {
            attrs.apply_attrs_to_callsite(llvm::AttributePlace::Argument(i), cx, callsite);
            i += 1;
            i - 1
        };
        match &self.ret.mode {
            PassMode::Direct(attrs) => {
                attrs.apply_attrs_to_callsite(llvm::AttributePlace::ReturnValue, bx.cx, callsite);
            }
            PassMode::Indirect { attrs, meta_attrs: _, address_space: _, mode } => {
                assert!(*mode == IndirectMode::Pointer);
                let i = apply(bx.cx, attrs);
                let sret = llvm::CreateStructRetAttr(
                    bx.cx.llcx,
                    bx.cx.type_array(bx.cx.type_i8(), self.ret.layout.size.bytes()),
                );
                attributes::apply_to_callsite(callsite, llvm::AttributePlace::Argument(i), &[sret]);
            }
            PassMode::Cast { cast, pad_i32_count: _ } => {
                cast.attrs.apply_attrs_to_callsite(
                    llvm::AttributePlace::ReturnValue,
                    bx.cx,
                    callsite,
                );
            }
            _ => {}
        }
        for arg in self.args.iter() {
            match &arg.mode {
                PassMode::Ignore => {}
                PassMode::Indirect {
                    attrs,
                    meta_attrs: None,
                    address_space: _,
                    mode: IndirectMode::OnStack,
                } => {
                    let i = apply(bx.cx, attrs);
                    let byval = llvm::CreateByValAttr(
                        bx.cx.llcx,
                        bx.cx.type_array(bx.cx.type_i8(), arg.layout.size.bytes()),
                    );
                    attributes::apply_to_callsite(
                        callsite,
                        llvm::AttributePlace::Argument(i),
                        &[byval],
                    );
                }
                PassMode::Indirect {
                    attrs,
                    meta_attrs: None,
                    address_space: _,
                    mode: IndirectMode::AmdgpuKernelArg,
                } => {
                    let i = apply(bx.cx, attrs);
                    let byref = llvm::CreateByRefAttr(
                        bx.cx.llcx,
                        bx.cx.type_array(bx.cx.type_i8(), arg.layout.size.bytes()),
                    );
                    attributes::apply_to_callsite(
                        callsite,
                        llvm::AttributePlace::Argument(i),
                        &[byref],
                    );
                }
                PassMode::Direct(attrs)
                | PassMode::Indirect {
                    attrs,
                    meta_attrs: None,
                    address_space: _,
                    mode: IndirectMode::Pointer,
                } => {
                    apply(bx.cx, attrs);
                }
                PassMode::Indirect {
                    attrs,
                    meta_attrs: Some(meta_attrs),
                    address_space: _,
                    mode: _,
                } => {
                    apply(bx.cx, attrs);
                    apply(bx.cx, meta_attrs);
                }
                PassMode::Pair(a, b) => {
                    apply(bx.cx, a);
                    apply(bx.cx, b);
                }
                PassMode::Cast { cast, pad_i32_count } => {
                    for _ in 0..*pad_i32_count {
                        apply(bx.cx, &ArgAttributes::new());
                    }
                    apply(bx.cx, &cast.attrs);
                }
            }
        }

        let cconv = self.llvm_cconv(&bx.cx);
        if cconv != llvm::CCallConv {
            llvm::SetInstructionCallConv(callsite, cconv);
        }

        if self.conv == CanonAbi::Arm(ArmCall::CCmseNonSecureCall) {
            // This will probably get ignored on all targets but those supporting the TrustZone-M
            // extension (thumbv8m targets).
            let cmse_nonsecure_call = llvm::CreateAttrString(bx.cx.llcx, "cmse_nonsecure_call");
            attributes::apply_to_callsite(
                callsite,
                llvm::AttributePlace::Function,
                &[cmse_nonsecure_call],
            );
        }

        // Some intrinsics require that an elementtype attribute (with the pointee type of a
        // pointer argument) is added to the callsite.
        let element_type_index = unsafe { llvm::LLVMRustGetElementTypeArgIndex(callsite) };
        if element_type_index >= 0 {
            let arg_ty = self.args[element_type_index as usize].layout.ty;
            let pointee_ty = arg_ty.builtin_deref(true).expect("Must be pointer argument");
            let element_type_attr = unsafe {
                llvm::LLVMRustCreateElementTypeAttr(bx.llcx, bx.layout_of(pointee_ty).llvm_type(bx))
            };
            attributes::apply_to_callsite(
                callsite,
                llvm::AttributePlace::Argument(element_type_index as u32),
                &[element_type_attr],
            );
        }
    }
}

impl AbiBuilderMethods for Builder<'_, '_, '_> {
    fn get_param(&mut self, index: usize) -> Self::Value {
        llvm::get_param(self.llfn(), index as c_uint)
    }
}

/// Determines the appropriate [`llvm::CallConv`] to use for a given function
/// ABI, for the current target.
pub(crate) fn to_llvm_calling_convention(sess: &Session, abi: CanonAbi) -> llvm::CallConv {
    match abi {
        CanonAbi::C | CanonAbi::Rust => llvm::CCallConv,
        CanonAbi::RustCold => llvm::PreserveMost,
        CanonAbi::RustPreserveNone => match &sess.target.arch {
            Arch::X86_64 | Arch::AArch64 => llvm::PreserveNone,
            _ => llvm::CCallConv,
        },
        CanonAbi::RustTail => match &sess.target.arch {
            Arch::X86 | Arch::X86_64 | Arch::AArch64 => llvm::Tail,
            _ => sess.dcx().fatal("extern \"tail\" is only supported on x86, x86_64 and aarch64"),
        },
        // Functions with this calling convention can only be called from assembly, but it is
        // possible to declare an `extern "custom"` block, so the backend still needs a calling
        // convention for declaring foreign functions.
        CanonAbi::Custom => llvm::CCallConv,
        CanonAbi::Swift => llvm::SwiftCallConv,
        CanonAbi::GpuKernel => match &sess.target.arch {
            Arch::AmdGpu => llvm::AmdgpuKernel,
            Arch::Nvptx64 => llvm::PtxKernel,
            arch => panic!("Architecture {arch} does not support GpuKernel calling convention"),
        },
        CanonAbi::Interrupt(interrupt_kind) => match interrupt_kind {
            InterruptKind::Avr => llvm::AvrInterrupt,
            InterruptKind::AvrNonBlocking => llvm::AvrNonBlockingInterrupt,
            InterruptKind::Msp430 => llvm::Msp430Intr,
            InterruptKind::RiscvMachine | InterruptKind::RiscvSupervisor => llvm::CCallConv,
            InterruptKind::X86 => llvm::X86_Intr,
        },
        CanonAbi::Arm(arm_call) => match arm_call {
            ArmCall::Aapcs => llvm::ArmAapcsCallConv,
            ArmCall::CCmseNonSecureCall | ArmCall::CCmseNonSecureEntry => llvm::CCallConv,
        },

        CanonAbi::CHERIoT(cheriot_call) => match cheriot_call {
            CHERIoTCall::CompartmentCall => llvm::CHERIoTCompartmentCall,
            CHERIoTCall::CompartmentCallee => llvm::CHERIoTCompartmentCallee,
            CHERIoTCall::LibraryCall => llvm::CHERIoTLibraryCall,
        },

        CanonAbi::X86(x86_call) => match x86_call {
            X86Call::Fastcall => llvm::X86FastcallCallConv,
            X86Call::Stdcall => llvm::X86StdcallCallConv,
            X86Call::SysV64 => llvm::X86_64_SysV,
            X86Call::Thiscall => llvm::X86_ThisCall,
            X86Call::Vectorcall => llvm::X86_VectorCall,
            X86Call::Win64 => llvm::X86_64_Win64,
        },
    }
}

/// [LLM-generated] M7.2g: apply the callee store marks of `instance` (see
/// `rustc_codegen_ssa::mir::cheri_store_marks`) as LLVM parameter string attributes.
/// Only parameters passed as one direct LLVM argument are marked.
fn cheri_apply_store_marks<'ll, 'tcx>(
    cx: &CodegenCx<'ll, 'tcx>,
    fn_abi: &FnAbi<'tcx, Ty<'tcx>>,
    llfn: &'ll Value,
    instance: ty::Instance<'tcx>,
) {
    use rustc_codegen_ssa::mir::cheri_store_marks::store_marks;
    let marks = store_marks(cx.tcx, instance);
    if marks.is_empty() {
        return;
    }
    let starts = cheri_llvm_arg_starts(fn_abi);
    let direct = |i: usize| -> Option<u32> {
        let a = fn_abi.args.get(i)?;
        if !matches!(a.mode, PassMode::Direct(_)) {
            return None;
        }
        starts.get(i).copied().flatten()
    };
    let mut src_vals: Vec<(u32, String)> = Vec::new();
    let mut dst_vals: Vec<(u32, String)> = Vec::new();
    fn push(v: &mut Vec<(u32, String)>, idx: u32, item: String) {
        if let Some(e) = v.iter_mut().find(|e| e.0 == idx) {
            if !e.1.split(';').any(|x| x == item) {
                e.1.push(';');
                e.1.push_str(&item);
            }
        } else {
            v.push((idx, item));
        }
    }
    for m in &marks {
        let (Some(si), Some(di)) = (direct(m.src), direct(m.dst)) else { continue };
        let key = m.dst;
        let item = match m.src_deref {
            None => format!("{key}:{}", m.off),
            Some(d) => format!("{key}:{}:*{d}", m.off),
        };
        push(&mut src_vals, si, item);
        push(&mut dst_vals, di, format!("{key}"));
    }
    for (idx, v) in &src_vals {
        attributes::apply_to_llfn(
            llfn,
            llvm::AttributePlace::Argument(*idx),
            &[llvm::CreateAttrStringValue(cx.llcx, "mem.stores_into", v)],
        );
    }
    for (idx, v) in &dst_vals {
        attributes::apply_to_llfn(
            llfn,
            llvm::AttributePlace::Argument(*idx),
            &[llvm::CreateAttrStringValue(cx.llcx, "mem.stores_into_dst", v)],
        );
    }
}

/// CHERI M3.2 (local prototype, LLM-generated): the LLVM parameter index of each
/// Rust argument's first part (`None` for ignored arguments). Mirrors the index
/// bookkeeping of `apply_attrs_llfn`.
fn cheri_llvm_arg_starts<'tcx>(fn_abi: &FnAbi<'tcx, Ty<'tcx>>) -> Vec<Option<u32>> {
    let mut i: u32 = if matches!(fn_abi.ret.mode, PassMode::Indirect { .. }) { 1 } else { 0 };
    let mut out = Vec::with_capacity(fn_abi.args.len());
    for arg in fn_abi.args.iter() {
        let n = match &arg.mode {
            PassMode::Ignore => 0,
            PassMode::Direct(_) => 1,
            PassMode::Pair(..) => 2,
            PassMode::Indirect { meta_attrs: Some(_), .. } => 2,
            PassMode::Indirect { meta_attrs: None, .. } => 1,
            PassMode::Cast { pad_i32_count, .. } => *pad_i32_count as u32 + 1,
        };
        out.push(if n == 0 { None } else { Some(i) });
        i += n;
    }
    out
}

/// [LLM-generated] M7.2f: the `mem.spec_frees` function attribute. `relocates` for a
/// `relocates` spec, `frees` for `frees` or `dealloc_of` (on the function, or inherited
/// from the trait method), `drop` for drop glue that reaches a destructor with such a
/// spec through fields (a few levels deep). The attribute is a fact; the late CHERI
/// pass decides what to do at calls to the function.
fn cheri_spec_free_mark<'tcx>(
    cx: &CodegenCx<'_, 'tcx>,
    instance: ty::Instance<'tcx>,
) -> Option<&'static str> {
    use rustc_middle::ty::TyCtxt;
    use rustc_middle::ty::cheri_spec::{CheriSpec, fn_specs};
    let tcx = cx.tcx;
    let o = &tcx.sess.opts.unstable_opts;
    if !tcx.sess.target.is_like_cheri || !o.cheri_annotate || !o.cheri_spec || !o.cheri_spec_call_marks
    {
        return None;
    }
    fn own<'tcx>(tcx: TyCtxt<'tcx>, did: rustc_span::def_id::DefId) -> Option<&'static str> {
        fn_specs(tcx, did).1.iter().find_map(|s| match s {
            CheriSpec::Relocates { .. } => Some("relocates"),
            CheriSpec::Frees { .. } | CheriSpec::DeallocOf { .. } => Some("frees"),
            _ => None,
        })
    }
    fn glue<'tcx>(tcx: TyCtxt<'tcx>, t: Ty<'tcx>, depth: u32) -> bool {
        let ty::Adt(def, args) = *t.kind() else {
            return false;
        };
        if let Some(dtor) = tcx.adt_destructor(def.did())
            && own(tcx, dtor.did).is_some()
        {
            return true;
        }
        depth > 0
            && !def.is_enum()
            && def.all_fields().any(|f| glue(tcx, f.ty(tcx, args).skip_norm_wip(), depth - 1))
    }
    match instance.def {
        ty::InstanceKind::Item(did) => own(tcx, did),
        ty::InstanceKind::Shim(ty::ShimKind::DropGlue(_, Some(dty))) => {
            glue(tcx, dty, 3).then_some("drop")
        }
        _ => None,
    }
}

/// CHERI M3.2: the `#[rustc_mem_contract]` contracts of `instance` in the C
/// mirror's canonical form (`"slice(0,1,8,8);ref(ret,1,1);ret_borrows(0)"`,
/// LLVM parameter indices), or `None`.
fn cheri_contract_canon<'tcx>(
    cx: &CodegenCx<'_, 'tcx>,
    fn_abi: &FnAbi<'tcx, Ty<'tcx>>,
    instance: ty::Instance<'tcx>,
    llidx: &[Option<u32>],
) -> Option<String> {
    use rustc_attr_ir::find_attr;
    if !cx.tcx.sess.target.is_like_cheri {
        return None;
    }
    let ty::InstanceKind::Item(def_id) = instance.def else { return None };
    let canons = find_attr!(cx.tcx, def_id, RustcMemContract(v) => v.clone())?;
    let idx = |a: &str| -> Option<String> {
        if a == "ret" {
            return Some("ret".into());
        }
        let r: usize = a.parse().ok()?;
        llidx.get(r).copied().flatten().map(|i| i.to_string())
    };
    let mut out = vec![];
    for canon in canons.iter() {
        for item in canon.as_str().split(';').filter(|s| !s.is_empty()) {
            let (kind, rest) = item.split_once('(')?;
            let args: Vec<&str> = rest.trim_end_matches(')').split(',').collect();
            let mut f = vec![idx(args.first()?)?];
            if kind == "slice" || kind == "slice_mut" {
                f.push(idx(args.get(1)?)?);
            }
            if matches!(kind, "slice" | "slice_mut" | "ref" | "ref_mut" | "box") {
                let arg = match args[0] {
                    "ret" => &fn_abi.ret,
                    a => fn_abi.args.get(a.parse::<usize>().ok()?)?,
                };
                let pointee = arg.layout.ty.builtin_deref(true)?;
                let l = cx.layout_of(pointee);
                f.push(l.size.bytes().to_string());
                f.push(l.align.abi.bytes().to_string());
            }
            out.push(format!("{kind}({})", f.join(",")));
        }
    }
    (!out.is_empty()).then(|| out.join(";"))
}

/// [LLM-generated] RC-64 (spatial ABI s0.3 rule 4, s6.2): at a call to a function with a
/// `#[requires]` / `#[mem_contract]` pointer contract, each parameter claim becomes an
/// assumed "mem.span" on the call-site argument plus
/// `"mem.claim.src"="valid_slice(p, n) of sum_raw at src/lib.rs:12:1"`. LLVM's
/// cheri-safety-claims pass proves it from the caller's proved facts or hands it to the
/// late CHERI lowering as an untrusted claim. A `valid_box` claim and return contracts
/// get no call-site span (a box is an ownership fact; a return is the callee's claim).
pub(crate) fn cheri_apply_claim_sites<'ll, 'tcx>(
    cx: &CodegenCx<'ll, 'tcx>,
    fn_abi: &FnAbi<'tcx, Ty<'tcx>>,
    callsite: &'ll Value,
    instance: ty::Instance<'tcx>,
    caller_llfn: &'ll Value,
) {
    use rustc_attr_ir::find_attr;
    let tcx = cx.tcx;
    if !tcx.sess.target.is_like_cheri {
        return;
    }
    let ty::InstanceKind::Item(def_id) = instance.def else { return };
    if !matches!(tcx.def_kind(def_id), rustc_hir::def::DefKind::Fn | rustc_hir::def::DefKind::AssocFn) {
        return;
    }
    let Some(canons) = find_attr!(tcx, def_id, RustcMemContract(v) => v.clone()) else { return };
    let llidx = cheri_llvm_arg_starts(fn_abi);
    let names = tcx.fn_arg_idents(def_id);
    let name = |i: usize| -> String {
        names.get(i).copied().flatten().map(|id| id.to_string()).unwrap_or_else(|| format!("arg{i}"))
    };
    let (file, line, col, _, _) = tcx.sess.source_map().span_to_location_info(tcx.def_span(def_id));
    let at = match file {
        Some(f) => format!("{}:{line}:{col}", f.name.prefer_remapped_unconditionally()),
        None => "<unknown>".to_string(),
    };
    let callee = tcx.item_name(def_id);
    // RC-64: a claim at a call inside core/alloc/std's own code (also when instantiated
    // in a user crate) is marked "mem.claim.lib": counted and enforced like any other,
    // reported only with -cheri-safety-claims-show-lib.
    // `any` over the map is order-independent (one llfn has one instance).
    #[allow(rustc::potential_query_instability)]
    let caller_is_lib = cx.instances.borrow().iter().any(|(inst, &v)| {
        std::ptr::eq(v, caller_llfn)
            && matches!(tcx.crate_name(inst.def_id().krate).as_str(), "core" | "alloc" | "std")
    });
    for canon in canons.iter() {
        for item in canon.as_str().split(';').filter(|s| !s.is_empty()) {
            let Some((kind, rest)) = item.split_once('(') else { continue };
            let args: Vec<&str> = rest.trim_end_matches(')').split(',').collect();
            if !matches!(kind, "slice" | "slice_mut" | "ref" | "ref_mut" | "cstr") {
                continue;
            }
            let Some(p) = args.first().and_then(|a| a.parse::<usize>().ok()) else { continue };
            let Some(arg) = fn_abi.args.get(p) else { continue };
            let Some(Some(lp)) = llidx.get(p).copied() else { continue };
            if !matches!(arg.mode, PassMode::Direct(_)) {
                continue;
            }
            let acc = if kind.ends_with("_mut") { "rw" } else { "r" };
            let (span, claim) = if kind == "cstr" {
                ("n=z,esz=1,acc=r,nn,st=assumed,org=src".to_string(), format!("valid_cstr({})", name(p)))
            } else {
                let Some(pointee) = arg.layout.ty.builtin_deref(true) else { continue };
                let l = cx.layout_of(pointee);
                if !l.is_sized() || l.size.bytes() == 0 {
                    continue;
                }
                let al = match l.align.abi.bytes() {
                    a if a > 1 => format!(",al={a}"),
                    _ => String::new(),
                };
                let (n, claim) = if kind.starts_with("slice") {
                    let Some(len) = args.get(1).and_then(|a| a.parse::<usize>().ok()) else { continue };
                    let Some(Some(ll)) = llidx.get(len).copied() else { continue };
                    (format!("a{ll}"), format!("valid_{kind}({}, {})", name(p), name(len)))
                } else {
                    ("c1".to_string(), format!("valid_{kind}({})", name(p)))
                };
                (format!("n={n},esz={},acc={acc},nn{al},st=assumed,org=src", l.size.bytes()), claim)
            };
            let src = format!("{claim} of {callee} at {at}");
            attributes::apply_to_callsite(
                callsite,
                llvm::AttributePlace::Argument(lp),
                &[
                    llvm::CreateAttrStringValue(cx.llcx, "mem.span", &span),
                    llvm::CreateAttrStringValue(cx.llcx, "mem.claim.src", &src),
                ],
            );
            if caller_is_lib {
                attributes::apply_to_callsite(
                    callsite,
                    llvm::AttributePlace::Argument(lp),
                    &[llvm::CreateAttrString(cx.llcx, "mem.claim.lib")],
                );
            }
        }
    }
}
