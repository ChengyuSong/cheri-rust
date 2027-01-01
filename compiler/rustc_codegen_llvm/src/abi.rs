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
use rustc_middle::ty::{Ty, TyCtxt};
use rustc_middle::ty::layout::LayoutOf;
use rustc_session::{Session, config};
use rustc_span::bug;
use rustc_target::callconv::{
    ArgAbi, ArgAttribute, ArgAttributes, ArgExtension, CastTarget, CheriRangeLen, FnAbi,
    IndirectMode, PassMode,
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

    // [LLM-generated] Gate all CHERI mem.* attributes on -Zcheri-annotate so
    // -Zcheri-annotate=no produces genuine stock LLVM IR.
    let deref = this.pointee_size.bytes();
    if cx.sess().opts.unstable_opts.cheri_annotate {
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
    // [LLM-generated] RC-71 (unified ABI u0.2 3.1 P5) + Temporal ABI t0.4 3.1:
    // LLVM `noalias` is a premise for no proved fact in our passes, so Rust's
    // borrow roles are emitted directly in our vocabulary at every opt level:
    // `&mut T`, moved-in indirect argument copies and `sret` return slots get
    // `k=borrow,mut`; `&T` shared references get `k=borrow`.
    if !regular.contains(ArgAttribute::BoxFamily)
        && !assumed
        && !matches!(place, AttributePlace::ReturnValue)
    {
        let is_mut_borrow = this.cheri_own.is_borrow_mut()
            || (regular.contains(ArgAttribute::NoAlias)
                && !regular.contains(ArgAttribute::ReadOnly));
        if is_mut_borrow {
            attrs.push(llvm::CreateAttrStringValue(
                cx.llcx,
                "mem.own",
                "k=borrow,mut,st=proved,org=type",
            ));
        } else if this.cheri_own.is_borrow() {
            attrs.push(llvm::CreateAttrStringValue(
                cx.llcx,
                "mem.own",
                "k=borrow,st=proved,org=type",
            ));
        }
    }
    if !regular.contains(ArgAttribute::BoxFamily)
        && !matches!(place, AttributePlace::ReturnValue)
        && this.cheri_own.is_consume_once_assumed()
    {
        attrs.push(llvm::CreateAttrStringValue(
            cx.llcx,
            "mem.own",
            "k=consume,fam=__rust_alloc,once,st=assumed,org=src",
        ));
    }
    if !regular.contains(ArgAttribute::BoxFamily)
        && !assumed
        && matches!(place, AttributePlace::ReturnValue)
        && this.cheri_own.is_own_once()
    {
        attrs.push(llvm::CreateAttrStringValue(
            cx.llcx,
            "mem.own",
            "k=own,fam=__rust_alloc,once,st=proved,org=type",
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
    } // cheri_annotate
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
                // RC-83: only a proved (safe Rust slice or str) slice span carries init=.
                let init = if matches!(len, CheriRangeLen::PairNext) {
                    cheri_span_init_slice(cx, ty)
                } else {
                    String::new()
                };
                let v = format!("n=a{li},esz={},acc={acc}{nn}{al}{init},{status}", size.bytes());
                if cx.sess().opts.unstable_opts.cheri_annotate { attributes::apply_to_llfn(
                    llfn,
                    place,
                    &[llvm::CreateAttrStringValue(cx.llcx, "mem.span", &v)],
                ); }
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

        let cheri_ret_own = |attrs: &ArgAttributes, is_pair: bool| -> Option<String> {
            if attrs.regular.contains(ArgAttribute::BoxFamily)
                || attrs.regular.contains(ArgAttribute::CheriAssumed)
            {
                return None;
            }
            let at = if is_pair { ",at=@0" } else { "" };
            if let Some(a) = attrs.cheri_own.borrowed_from_arg() {
                let li = llidx.get(a as usize).copied().flatten()?;
                Some(format!("k=borrowed,from=a{li}{at},st=proved,org=type"))
            } else if attrs.cheri_own.is_borrowed_static() {
                Some(format!("k=borrowed{at},st=proved,org=type"))
            } else {
                None
            }
        };

        match &self.ret.mode {
            PassMode::Direct(attrs) => {
                attrs.apply_attrs_to_llfn(llvm::AttributePlace::ReturnValue, cx, llfn);
                if let BackendRepr::Scalar(scalar) = self.ret.layout.backend_repr {
                    apply_range_attr(llvm::AttributePlace::ReturnValue, scalar);
                }
                cheri_range(attrs, llvm::AttributePlace::ReturnValue, None, self.ret.layout.ty);
                if let Some(v) = cheri_fixed_span(cx, attrs, self.ret.layout.ty) {
                    if cx.sess().opts.unstable_opts.cheri_annotate { attributes::apply_to_llfn(
                        llfn,
                        llvm::AttributePlace::ReturnValue,
                        &[llvm::CreateAttrStringValue(cx.llcx, "mem.span", &v)],
                    ); }
                }
                if let Some(v) = cheri_ret_own(attrs, false) {
                    if cx.sess().opts.unstable_opts.cheri_annotate { attributes::apply_to_llfn(
                        llfn,
                        llvm::AttributePlace::ReturnValue,
                        &[llvm::CreateAttrStringValue(cx.llcx, "mem.own", &v)],
                    ); }
                }
                if let Some(v) = cheri_ret_ptr_inits(cx, attrs, self.ret.layout.ty) {
                    if cx.sess().opts.unstable_opts.cheri_annotate { attributes::apply_to_llfn(
                        llfn,
                        llvm::AttributePlace::ReturnValue,
                        &[llvm::CreateAttrStringValue(cx.llcx, "mem.inits", &v)],
                    ); }
                }
            }
            PassMode::Pair(a, _) => {
                if let BackendRepr::ScalarPair { a: scalar_a, .. } = self.ret.layout.backend_repr
                    && matches!(scalar_a.primitive(), Primitive::Pointer(_))
                    && let Some(v) = cheri_ret_own(a, true)
                {
                    if cx.sess().opts.unstable_opts.cheri_annotate { attributes::apply_to_llfn(
                        llfn,
                        llvm::AttributePlace::ReturnValue,
                        &[llvm::CreateAttrStringValue(cx.llcx, "mem.own", &v)],
                    ); }
                } else if let Some(v) = cheri_agg_own_ret(cx, self.ret.layout) {
                    if cx.sess().opts.unstable_opts.cheri_annotate { attributes::apply_to_llfn(
                        llfn,
                        llvm::AttributePlace::ReturnValue,
                        &[llvm::CreateAttrStringValue(cx.llcx, "mem.own", &v)],
                    ); }
                }
            }
            PassMode::Indirect { attrs, meta_attrs: _, address_space: _, mode } => {
                assert!(*mode == IndirectMode::Pointer);
                let i = apply(attrs);
                let sret = llvm::CreateStructRetAttr(
                    cx.llcx,
                    cx.type_array(cx.type_i8(), self.ret.layout.size.bytes()),
                );
                attributes::apply_to_llfn(llfn, llvm::AttributePlace::Argument(i), &[sret]);
                if let Some(v) = cheri_agg_own_slot(cx, self.ret.layout, false) {
                    if cx.sess().opts.unstable_opts.cheri_annotate { attributes::apply_to_llfn(
                        llfn,
                        llvm::AttributePlace::Argument(i),
                        &[llvm::CreateAttrStringValue(cx.llcx, "mem.own", &v)],
                    ); }
                }
                if let Some(v) = cheri_vec_fields_for_layout(cx, self.ret.layout, true) {
                    if cx.sess().opts.unstable_opts.cheri_annotate { attributes::apply_to_llfn(
                        llfn,
                        llvm::AttributePlace::Argument(i),
                        &[llvm::CreateAttrStringValue(cx.llcx, "mem.fields", &v)],
                    ); }
                }
                if let Some(v) = cheri_inits_for_layout(cx, self.ret.layout) {
                    if cx.sess().opts.unstable_opts.cheri_annotate { attributes::apply_to_llfn(
                        llfn,
                        llvm::AttributePlace::Argument(i),
                        &[llvm::CreateAttrStringValue(cx.llcx, "mem.inits", &v)],
                    ); }
                }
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
                    if let Some(v) = cheri_fixed_span(cx, attrs, arg.layout.ty) {
                        if cx.sess().opts.unstable_opts.cheri_annotate { attributes::apply_to_llfn(
                            llfn,
                            llvm::AttributePlace::Argument(i),
                            &[llvm::CreateAttrStringValue(cx.llcx, "mem.span", &v)],
                        ); }
                    }
                    if let Some(v) = cheri_ref_vec_fields(cx, attrs, arg.layout.ty) {
                        if cx.sess().opts.unstable_opts.cheri_annotate { attributes::apply_to_llfn(
                            llfn,
                            llvm::AttributePlace::Argument(i),
                            &[llvm::CreateAttrStringValue(cx.llcx, "mem.fields", &v)],
                        ); }
                    }
                    if let Some(v) = cheri_mut_slot_own(cx, attrs, arg.layout.ty) {
                        if cx.sess().opts.unstable_opts.cheri_annotate { attributes::apply_to_llfn(
                            llfn,
                            llvm::AttributePlace::Argument(i),
                            &[llvm::CreateAttrStringValue(cx.llcx, "mem.own", &v)],
                        ); }
                    }
                }
                PassMode::Indirect {
                    attrs,
                    meta_attrs: None,
                    address_space: _,
                    mode: IndirectMode::Pointer,
                } => {
                    let i = apply(attrs);
                    if let Some(v) = cheri_vec_fields_for_layout(cx, arg.layout, true) {
                        if cx.sess().opts.unstable_opts.cheri_annotate { attributes::apply_to_llfn(
                            llfn,
                            llvm::AttributePlace::Argument(i),
                            &[llvm::CreateAttrStringValue(cx.llcx, "mem.fields", &v)],
                        ); }
                    }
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
        let llidx = cheri_llvm_arg_starts(self);
        let cheri_ret_own = |attrs: &ArgAttributes, is_pair: bool| -> Option<String> {
            if attrs.regular.contains(ArgAttribute::BoxFamily)
                || attrs.regular.contains(ArgAttribute::CheriAssumed)
            {
                return None;
            }
            let at = if is_pair { ",at=@0" } else { "" };
            if let Some(a) = attrs.cheri_own.borrowed_from_arg() {
                let li = llidx.get(a as usize).copied().flatten()?;
                Some(format!("k=borrowed,from=a{li}{at},st=proved,org=type"))
            } else if attrs.cheri_own.is_borrowed_static() {
                Some(format!("k=borrowed{at},st=proved,org=type"))
            } else {
                None
            }
        };
        match &self.ret.mode {
            PassMode::Direct(attrs) => {
                attrs.apply_attrs_to_callsite(llvm::AttributePlace::ReturnValue, bx.cx, callsite);
                if let Some(v) = cheri_fixed_span(bx.cx, attrs, self.ret.layout.ty) {
                    if bx.cx.sess().opts.unstable_opts.cheri_annotate { attributes::apply_to_callsite(
                        callsite,
                        llvm::AttributePlace::ReturnValue,
                        &[llvm::CreateAttrStringValue(bx.cx.llcx, "mem.span", &v)],
                    ); }
                }
                if let Some(v) = cheri_ret_own(attrs, false) {
                    if bx.cx.sess().opts.unstable_opts.cheri_annotate { attributes::apply_to_callsite(
                        callsite,
                        llvm::AttributePlace::ReturnValue,
                        &[llvm::CreateAttrStringValue(bx.cx.llcx, "mem.own", &v)],
                    ); }
                }
                if let Some(v) = cheri_ret_ptr_inits(bx.cx, attrs, self.ret.layout.ty) {
                    if bx.cx.sess().opts.unstable_opts.cheri_annotate { attributes::apply_to_callsite(
                        callsite,
                        llvm::AttributePlace::ReturnValue,
                        &[llvm::CreateAttrStringValue(bx.cx.llcx, "mem.inits", &v)],
                    ); }
                }
            }
            PassMode::Pair(a, _) => {
                if let BackendRepr::ScalarPair { a: scalar_a, .. } = self.ret.layout.backend_repr
                    && matches!(scalar_a.primitive(), Primitive::Pointer(_))
                    && let Some(v) = cheri_ret_own(a, true)
                {
                    if bx.cx.sess().opts.unstable_opts.cheri_annotate { attributes::apply_to_callsite(
                        callsite,
                        llvm::AttributePlace::ReturnValue,
                        &[llvm::CreateAttrStringValue(bx.cx.llcx, "mem.own", &v)],
                    ); }
                } else if let Some(v) = cheri_agg_own_ret(bx.cx, self.ret.layout) {
                    if bx.cx.sess().opts.unstable_opts.cheri_annotate { attributes::apply_to_callsite(
                        callsite,
                        llvm::AttributePlace::ReturnValue,
                        &[llvm::CreateAttrStringValue(bx.cx.llcx, "mem.own", &v)],
                    ); }
                }
            }
            PassMode::Indirect { attrs, meta_attrs: _, address_space: _, mode } => {
                assert!(*mode == IndirectMode::Pointer);
                let i = apply(bx.cx, attrs);
                let sret = llvm::CreateStructRetAttr(
                    bx.cx.llcx,
                    bx.cx.type_array(bx.cx.type_i8(), self.ret.layout.size.bytes()),
                );
                attributes::apply_to_callsite(callsite, llvm::AttributePlace::Argument(i), &[sret]);
                if let Some(v) = cheri_agg_own_slot(bx.cx, self.ret.layout, false) {
                    if bx.cx.sess().opts.unstable_opts.cheri_annotate { attributes::apply_to_callsite(
                        callsite,
                        llvm::AttributePlace::Argument(i),
                        &[llvm::CreateAttrStringValue(bx.cx.llcx, "mem.own", &v)],
                    ); }
                }
                if let Some(v) = cheri_vec_fields_for_layout(bx.cx, self.ret.layout, true) {
                    if bx.cx.sess().opts.unstable_opts.cheri_annotate { attributes::apply_to_callsite(
                        callsite,
                        llvm::AttributePlace::Argument(i),
                        &[llvm::CreateAttrStringValue(bx.cx.llcx, "mem.fields", &v)],
                    ); }
                }
                if let Some(v) = cheri_inits_for_layout(bx.cx, self.ret.layout) {
                    if bx.cx.sess().opts.unstable_opts.cheri_annotate { attributes::apply_to_callsite(
                        callsite,
                        llvm::AttributePlace::Argument(i),
                        &[llvm::CreateAttrStringValue(bx.cx.llcx, "mem.inits", &v)],
                    ); }
                }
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
                PassMode::Direct(attrs) => {
                    let i = apply(bx.cx, attrs);
                    if let Some(v) = cheri_fixed_span(bx.cx, attrs, arg.layout.ty) {
                        if bx.cx.sess().opts.unstable_opts.cheri_annotate { attributes::apply_to_callsite(
                            callsite,
                            llvm::AttributePlace::Argument(i),
                            &[llvm::CreateAttrStringValue(bx.cx.llcx, "mem.span", &v)],
                        ); }
                    }
                    if let Some(v) = cheri_ref_vec_fields(bx.cx, attrs, arg.layout.ty) {
                        if bx.cx.sess().opts.unstable_opts.cheri_annotate { attributes::apply_to_callsite(
                            callsite,
                            llvm::AttributePlace::Argument(i),
                            &[llvm::CreateAttrStringValue(bx.cx.llcx, "mem.fields", &v)],
                        ); }
                    }
                    if let Some(v) = cheri_mut_slot_own(bx.cx, attrs, arg.layout.ty) {
                        if bx.cx.sess().opts.unstable_opts.cheri_annotate { attributes::apply_to_callsite(
                            callsite,
                            llvm::AttributePlace::Argument(i),
                            &[llvm::CreateAttrStringValue(bx.cx.llcx, "mem.own", &v)],
                        ); }
                    }
                }
                PassMode::Indirect {
                    attrs,
                    meta_attrs: None,
                    address_space: _,
                    mode: IndirectMode::Pointer,
                } => {
                    let i = apply(bx.cx, attrs);
                    if let Some(v) = cheri_vec_fields_for_layout(bx.cx, arg.layout, true) {
                        if bx.cx.sess().opts.unstable_opts.cheri_annotate { attributes::apply_to_callsite(
                            callsite,
                            llvm::AttributePlace::Argument(i),
                            &[llvm::CreateAttrStringValue(bx.cx.llcx, "mem.fields", &v)],
                        ); }
                    }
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
            if cx.sess().opts.unstable_opts.cheri_annotate { attributes::apply_to_callsite(
                callsite,
                llvm::AttributePlace::Argument(lp),
                &[
                    llvm::CreateAttrStringValue(cx.llcx, "mem.span", &span),
                    llvm::CreateAttrStringValue(cx.llcx, "mem.claim.src", &src),
                ],
            ); }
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

// ---------------------------------------------------------------------------
// [LLM-generated] Temporal ABI (t0.4 3.4, 3.5): owned pointers inside
// aggregates (`sret` returns, direct `Pair` returns, and `&mut` out-slots).
// Every offset, tag offset, and integer width is derived from `TyAndLayout`.
// ---------------------------------------------------------------------------

#[derive(Clone, PartialEq, Eq)]
struct CheriOwnCond {
    off: u64,
    bits: u32,
    eq: bool,
    val: i64,
}

#[derive(Clone, PartialEq, Eq)]
struct CheriOwnedField {
    off: u64,
    fam: &'static str,
    cond: Option<CheriOwnCond>,
}

fn cheri_struct_field_by_name<'ll, 'tcx>(
    cx: &CodegenCx<'ll, 'tcx>,
    layout: rustc_middle::ty::layout::TyAndLayout<'tcx>,
    name: &str,
) -> Option<(u64, rustc_middle::ty::layout::TyAndLayout<'tcx>)> {
    let ty::Adt(adt, _) = *layout.ty.kind() else { return None };
    if !adt.is_struct() {
        return None;
    }
    let variant = adt.non_enum_variant();
    for (idx, field) in variant.fields.iter().enumerate() {
        if field.name.as_str() == name {
            let off = layout.fields.offset(idx).bytes();
            let fl = layout.field(cx, idx);
            return Some((off, fl));
        }
    }
    None
}

fn cheri_discr_to_i64(val: u128, bits: u32, signed: bool) -> Option<i64> {
    if !matches!(bits, 8 | 16 | 32 | 64 | 128) {
        return None;
    }
    if signed {
        let shift = 128 - bits;
        let sext = ((val as i128) << shift) >> shift;
        i64::try_from(sext).ok()
    } else {
        i64::try_from(val).ok()
    }
}

fn cheri_collect_owned_fields<'ll, 'tcx>(
    cx: &CodegenCx<'ll, 'tcx>,
    layout: rustc_middle::ty::layout::TyAndLayout<'tcx>,
    base_off: u64,
    cond: Option<CheriOwnCond>,
    depth: u32,
    out: &mut Vec<CheriOwnedField>,
) {
    use rustc_abi::{TagEncoding, Variants};
    use rustc_hir::attrs::lang_items::LangItem;
    use rustc_span::sym;

    if depth > 8 || layout.is_zst() || !layout.is_sized() {
        return;
    }
    let tcx = cx.tcx;

    // 1. Box<T, Global> with sized non-ZST pointee.
    if layout.ty.is_box_global(tcx) {
        let pointee = layout.ty.expect_boxed_ty();
        let pl = cx.layout_of(pointee);
        if pl.is_sized() && !pl.is_zst() {
            out.push(CheriOwnedField { off: base_off, fam: "__rust_alloc", cond });
        }
        return;
    }

    // 2. Vec<T, Global> with sized non-ZST element: owns its buffer when cap != 0
    //    (when cap == 0 the pointer is NonNull::dangling(), not null).
    if let ty::Adt(adt, args) = *layout.ty.kind()
        && tcx.is_diagnostic_item(sym::Vec, adt.did())
    {
        let is_global = match args.get(1) {
            None => true,
            Some(a) => a.expect_ty().ty_adt_def().is_some_and(|d| {
                tcx.is_lang_item(d.did(), LangItem::GlobalAlloc)
            }),
        };
        if !is_global || cond.is_some() {
            return;
        }
        let elem_ty = args.type_at(0);
        let el = cx.layout_of(elem_ty);
        if !el.is_sized() || el.is_zst() {
            return;
        }
        if let Some((buf_off, buf_l)) = cheri_struct_field_by_name(cx, layout, "buf")
            && let Some((inner_off, inner_l)) = cheri_struct_field_by_name(cx, buf_l, "inner")
            && let Some((ptr_off, _)) = cheri_struct_field_by_name(cx, inner_l, "ptr")
            && let Some((cap_off, cap_l)) = cheri_struct_field_by_name(cx, inner_l, "cap")
        {
            let cap_bits = cap_l.size.bits() as u32;
            if matches!(cap_bits, 8 | 16 | 32 | 64 | 128) {
                out.push(CheriOwnedField {
                    off: base_off + buf_off + inner_off + ptr_off,
                    fam: "__rust_alloc",
                    cond: Some(CheriOwnCond {
                        off: base_off + buf_off + inner_off + cap_off,
                        bits: cap_bits,
                        eq: false,
                        val: 0,
                    }),
                });
            }
        }
        return;
    }

    // 3. Tuples and structs (including String -> Vec<u8, Global>).
    //    Unions (e.g. MaybeUninit) and ManuallyDrop are skipped.
    match *layout.ty.kind() {
        ty::Tuple(_) => {
            for i in 0..layout.fields.count() {
                let f_off = base_off + layout.fields.offset(i).bytes();
                let f_l = layout.field(cx, i);
                cheri_collect_owned_fields(cx, f_l, f_off, cond.clone(), depth + 1, out);
            }
            return;
        }
        ty::Adt(adt, _) if adt.is_struct() => {
            if tcx.is_lang_item(adt.did(), LangItem::ManuallyDrop) {
                return;
            }
            for i in 0..layout.fields.count() {
                let f_off = base_off + layout.fields.offset(i).bytes();
                let f_l = layout.field(cx, i);
                cheri_collect_owned_fields(cx, f_l, f_off, cond.clone(), depth + 1, out);
            }
            return;
        }
        ty::Adt(adt, _) if adt.is_enum() => {}
        _ => return,
    }

    // 4. Enums.
    match &layout.variants {
        Variants::Empty => {}
        Variants::Single { index } => {
            let v_l = layout.for_variant(cx, *index);
            for i in 0..v_l.fields.count() {
                let f_off = base_off + v_l.fields.offset(i).bytes();
                let f_l = v_l.field(cx, i);
                cheri_collect_owned_fields(cx, f_l, f_off, cond.clone(), depth + 1, out);
            }
        }
        Variants::Multiple { tag, tag_encoding, tag_field, variants } => {
            let tag_off = base_off + layout.fields.offset(tag_field.as_usize()).bytes();
            let tag_bits = tag.in_memory_size(cx).bits() as u32;
            let tag_int_signed = match tag.primitive() {
                Primitive::Int(_, s) => Some(s),
                _ => None,
            };
            match tag_encoding {
                TagEncoding::Direct => {
                    let Some(signed) = tag_int_signed else { return };
                    if !matches!(tag_bits, 8 | 16 | 32 | 64 | 128) {
                        return;
                    }
                    let mut inhabited: Vec<(Option<i64>, Vec<CheriOwnedField>)> = Vec::new();
                    for (v_idx, v_layout) in variants.iter_enumerated() {
                        if v_layout.is_uninhabited() {
                            continue;
                        }
                        let discr = layout.ty.discriminant_for_variant(tcx, v_idx);
                        let dval = discr
                            .and_then(|d| cheri_discr_to_i64(d.val, tag_bits, signed));
                        let vl = layout.for_variant(cx, v_idx);
                        let mut vf = Vec::new();
                        for i in 0..vl.fields.count() {
                            let f_off = base_off + vl.fields.offset(i).bytes();
                            let f_l = vl.field(cx, i);
                            cheri_collect_owned_fields(cx, f_l, f_off, None, depth + 1, &mut vf);
                        }
                        inhabited.push((dval, vf));
                    }
                    if inhabited.is_empty() {
                        return;
                    }
                    // Collapse unconditional fields shared by every inhabited variant
                    // (e.g. Result<Box<S>, Box<u64>> owns __rust_alloc at offset 16 in
                    // both Ok and Err).
                    let mut collapsed: Vec<(u64, &'static str)> = Vec::new();
                    for f in &inhabited[0].1 {
                        if f.cond.is_none()
                            && inhabited[1..].iter().all(|(_, vf)| {
                                vf.iter().any(|g| {
                                    g.cond.is_none() && g.off == f.off && g.fam == f.fam
                                })
                            })
                            && !collapsed.contains(&(f.off, f.fam))
                        {
                            collapsed.push((f.off, f.fam));
                            out.push(CheriOwnedField {
                                off: f.off,
                                fam: f.fam,
                                cond: cond.clone(),
                            });
                        }
                    }
                    if cond.is_some() {
                        return;
                    }
                    for (dval, vf) in inhabited {
                        let Some(val) = dval else { continue };
                        for f in vf {
                            if f.cond.is_some() || collapsed.contains(&(f.off, f.fam)) {
                                continue;
                            }
                            out.push(CheriOwnedField {
                                off: f.off,
                                fam: f.fam,
                                cond: Some(CheriOwnCond {
                                    off: tag_off,
                                    bits: tag_bits,
                                    eq: true,
                                    val,
                                }),
                            });
                        }
                    }
                }
                TagEncoding::Niche { untagged_variant, niche_variants, niche_start } => {
                    let single_niche = niche_variants.start == niche_variants.last;
                    let ul = layout.for_variant(cx, *untagged_variant);
                    let mut uf = Vec::new();
                    for i in 0..ul.fields.count() {
                        let f_off = base_off + ul.fields.offset(i).bytes();
                        let f_l = ul.field(cx, i);
                        cheri_collect_owned_fields(cx, f_l, f_off, None, depth + 1, &mut uf);
                    }
                    if single_niche {
                        for f in uf {
                            if f.cond.is_some() {
                                continue;
                            }
                            if *niche_start == 0 && f.off == tag_off {
                                // Null niche at the owned pointer's own offset
                                // (Option<Box<T>>, Result<Box<T>, ()>): null satisfies
                                // k=own vacuously, so no when= guard is needed.
                                out.push(CheriOwnedField {
                                    off: f.off,
                                    fam: f.fam,
                                    cond: cond.clone(),
                                });
                            } else if cond.is_none()
                                && let Some(signed) = tag_int_signed
                                && let Some(nv) =
                                    cheri_discr_to_i64(*niche_start, tag_bits, signed)
                            {
                                out.push(CheriOwnedField {
                                    off: f.off,
                                    fam: f.fam,
                                    cond: Some(CheriOwnCond {
                                        off: tag_off,
                                        bits: tag_bits,
                                        eq: false,
                                        val: nv,
                                    }),
                                });
                            }
                        }
                    }
                }
            }
        }
    }
}

fn cheri_format_owned_entries(
    fields: &[CheriOwnedField],
    at_out: bool,
    inout: bool,
) -> String {
    let mut parts = Vec::with_capacity(fields.len());
    for f in fields {
        let place = if at_out { format!("out@{}", f.off) } else { format!("@{}", f.off) };
        let io = if at_out && inout { ",inout" } else { "" };
        let when = match &f.cond {
            Some(c) => {
                let wp = if at_out { format!("out@{}", c.off) } else { format!("ret@{}", c.off) };
                let op = if c.eq { "==" } else { "!=" };
                format!(",when={wp}:i{}{op}{}", c.bits, c.val)
            }
            None => String::new(),
        };
        parts.push(format!("k=own,fam={},at={place}{io}{when},st=proved,org=type", f.fam));
    }
    parts.join(";")
}

/// Direct `PassMode::Pair` aggregate return (e.g. `(Box<A>, Box<B>)`, `Result<Box<A>, Box<B>>`).
fn cheri_agg_own_ret<'ll, 'tcx>(
    cx: &CodegenCx<'ll, 'tcx>,
    layout: rustc_middle::ty::layout::TyAndLayout<'tcx>,
) -> Option<String> {
    if !cx.tcx.sess.target.is_like_cheri {
        return None;
    }
    let mut fields = Vec::new();
    cheri_collect_owned_fields(cx, layout, 0, None, 0, &mut fields);
    if fields.is_empty() {
        return None;
    }
    // For a ScalarPair return `{ a, b }`, a tag condition at offset 0 reads LLVM
    // field 0 whose integer width is `a.size(cx).bits()` (e.g. i128 for Result<Box, &T>).
    if let BackendRepr::ScalarPair { a, .. } = layout.backend_repr
        && matches!(a.primitive(), Primitive::Int(..))
    {
        let a_bits = a.in_memory_size(cx).bits() as u32;
        if matches!(a_bits, 8 | 16 | 32 | 64 | 128) {
            for f in &mut fields {
                if let Some(c) = &mut f.cond
                    && c.off == 0
                {
                    c.bits = a_bits;
                }
            }
        }
    }
    Some(cheri_format_owned_entries(&fields, false, false))
}

/// `sret` return slot (`inout = false`) or `&mut` out-slot (`inout = true`).
fn cheri_agg_own_slot<'ll, 'tcx>(
    cx: &CodegenCx<'ll, 'tcx>,
    layout: rustc_middle::ty::layout::TyAndLayout<'tcx>,
    inout: bool,
) -> Option<String> {
    if !cx.tcx.sess.target.is_like_cheri {
        return None;
    }
    let mut fields = Vec::new();
    cheri_collect_owned_fields(cx, layout, 0, None, 0, &mut fields);
    if fields.is_empty() {
        return None;
    }
    let tail = cheri_format_owned_entries(&fields, true, inout);
    Some(format!("k=borrow,mut,st=proved,org=type;{tail}"))
}

/// `&mut T` parameter whose pointee `T` holds owned pointer(s) (`&mut Option<Box<T>>`,
/// `&mut Vec<T>`, `&mut Box<T>`, ...): appends `at=out@OFF,inout` entries to `k=borrow,mut`.
fn cheri_mut_slot_own<'ll, 'tcx>(
    cx: &CodegenCx<'ll, 'tcx>,
    attrs: &ArgAttributes,
    ty: Ty<'tcx>,
) -> Option<String> {
    if !cx.tcx.sess.target.is_like_cheri
        || attrs.regular.contains(ArgAttribute::CheriAssumed)
        || attrs.regular.contains(ArgAttribute::BoxFamily)
    {
        return None;
    }
    let ty::Ref(_, pointee_ty, m) = *ty.kind() else { return None };
    if !m.is_mut() {
        return None;
    }
    let pointee_layout = cx.layout_of(pointee_ty);
    cheri_agg_own_slot(cx, pointee_layout, true)
}

// ---------------------------------------------------------------------------
// [LLM-generated] Spatial ABI (s0.3 + u0.3 proposals #2 and #6):
// - Fixed-size `"mem.span"` on thin references (`&T`, `&mut T`, `&[T; N]`,
//   `Option<&T>`, `Option<&mut T>`, `Box<T>`, `Option<Box<T>>`) on both
//   parameters and returns.
// - `"mem.fields"` on `&Vec<T>`, `&mut Vec<T>`, `&String`, `&mut String`,
//   and indirect `Vec<T>` / `String` slots (`sret` and by-value).
// ---------------------------------------------------------------------------

enum CheriThinPtr<'tcx> {
    Ref { pointee: Ty<'tcx>, is_mut: bool, nullable: bool },
    Box { pointee: Ty<'tcx>, nullable: bool },
}

fn cheri_thin_ptr<'tcx>(tcx: TyCtxt<'tcx>, ty: Ty<'tcx>) -> Option<CheriThinPtr<'tcx>> {
    use rustc_span::sym;
    match *ty.kind() {
        ty::Ref(_, pointee, m) => {
            Some(CheriThinPtr::Ref { pointee, is_mut: m.is_mut(), nullable: false })
        }
        _ if ty.is_box_global(tcx) => {
            Some(CheriThinPtr::Box { pointee: ty.expect_boxed_ty(), nullable: false })
        }
        ty::Adt(adt, args) if tcx.is_diagnostic_item(sym::Option, adt.did()) => {
            let inner = args.type_at(0);
            match *inner.kind() {
                ty::Ref(_, pointee, m) => {
                    Some(CheriThinPtr::Ref { pointee, is_mut: m.is_mut(), nullable: true })
                }
                _ if inner.is_box_global(tcx) => {
                    Some(CheriThinPtr::Box { pointee: inner.expect_boxed_ty(), nullable: true })
                }
                _ => None,
            }
        }
        _ => None,
    }
}

/// Fixed-size `"mem.span"` for a `PassMode::Direct` safe thin pointer.
fn cheri_fixed_span<'ll, 'tcx>(
    cx: &CodegenCx<'ll, 'tcx>,
    attrs: &ArgAttributes,
    ty: Ty<'tcx>,
) -> Option<String> {
    use rustc_middle::ty::consts::ConstExt;
    let tcx = cx.tcx;
    if !tcx.sess.target.is_like_cheri
        || attrs.regular.contains(ArgAttribute::CheriAssumed)
        || attrs.regular.contains(ArgAttribute::CStr)
        || attrs.cheri.get_range().is_some()
    {
        return None;
    }
    let ptr = cheri_thin_ptr(tcx, ty)?;
    let (pointee, is_rw, nullable) = match ptr {
        CheriThinPtr::Ref { pointee, is_mut, nullable } => {
            let rw = is_mut
                || !pointee.is_freeze(tcx, ty::TypingEnv::fully_monomorphized());
            (pointee, rw, nullable)
        }
        CheriThinPtr::Box { pointee, nullable } => (pointee, true, nullable),
    };
    let pl = cx.layout_of(pointee);
    if !pl.is_sized() || pl.is_zst() {
        return None;
    }
    let (count, esz) = match *pointee.kind() {
        ty::Array(elem_ty, len_const) => {
            if let Some(n) = len_const.try_to_target_usize(tcx)
                && n > 0
            {
                let el = cx.layout_of(elem_ty);
                if el.is_sized() && !el.is_zst() {
                    (n, el.size.bytes())
                } else {
                    return None;
                }
            } else {
                return None;
            }
        }
        _ => (1u64, pl.size.bytes()),
    };
    let acc = if is_rw { "rw" } else { "r" };
    let null = if nullable { ",ornull" } else { ",nn" };
    let al = match pl.align.abi.bytes() {
        a if a > 1 => format!(",al={a}"),
        _ => String::new(),
    };
    let init = cheri_span_init_fixed(cx, pl);
    Some(format!("n=c{count},esz={esz},acc={acc}{null}{al}{init},st=proved,org=type"))
}

/// `"mem.fields"` for a `Vec<T, Global>` or `String` layout (`len` and `cap` spans).
fn cheri_vec_fields_for_layout<'ll, 'tcx>(
    cx: &CodegenCx<'ll, 'tcx>,
    layout: rustc_middle::ty::layout::TyAndLayout<'tcx>,
    is_mut: bool,
) -> Option<String> {
    use rustc_hir::attrs::lang_items::LangItem;
    use rustc_span::sym;

    let tcx = cx.tcx;
    if !tcx.sess.target.is_like_cheri || !layout.is_sized() || layout.is_zst() {
        return None;
    }
    // Unwrap String -> Vec<u8, Global> via its `vec` field.
    let (base_off, vec_l) = if let ty::Adt(adt, _) = *layout.ty.kind()
        && tcx.is_lang_item(adt.did(), LangItem::String)
    {
        cheri_struct_field_by_name(cx, layout, "vec")?
    } else {
        (0u64, layout)
    };
    let ty::Adt(adt, args) = *vec_l.ty.kind() else { return None };
    if !tcx.is_diagnostic_item(sym::Vec, adt.did()) {
        return None;
    }
    let is_global = match args.get(1) {
        None => true,
        Some(a) => a.expect_ty().ty_adt_def().is_some_and(|d| {
            tcx.is_lang_item(d.did(), LangItem::GlobalAlloc)
        }),
    };
    if !is_global {
        return None;
    }
    let elem_ty = args.type_at(0);
    let el = cx.layout_of(elem_ty);
    if !el.is_sized() || el.is_zst() {
        return None;
    }
    let esz = el.size.bytes();
    let (buf_off, buf_l) = cheri_struct_field_by_name(cx, vec_l, "buf")?;
    let (inner_off, inner_l) = cheri_struct_field_by_name(cx, buf_l, "inner")?;
    let (ptr_off, _) = cheri_struct_field_by_name(cx, inner_l, "ptr")?;
    let (cap_off, _) = cheri_struct_field_by_name(cx, inner_l, "cap")?;
    let (len_off, _) = cheri_struct_field_by_name(cx, vec_l, "len")?;
    let p = base_off + buf_off + inner_off + ptr_off;
    let c = base_off + buf_off + inner_off + cap_off;
    let l = base_off + len_off;
    let rw = is_mut || !elem_ty.is_freeze(tcx, ty::TypingEnv::fully_monomorphized());
    let acc = if rw { "rw" } else { "r" };
    Some(format!(
        "p={p},n=@{l},esz={esz},acc={acc},st=proved,org=type;p={p},n=@{c},esz={esz},acc={acc},st=proved,org=alloc"
    ))
}

/// `"mem.fields"` for `&Vec<T>`, `&mut Vec<T>`, `&String`, `&mut String` parameters.
fn cheri_ref_vec_fields<'ll, 'tcx>(
    cx: &CodegenCx<'ll, 'tcx>,
    attrs: &ArgAttributes,
    ty: Ty<'tcx>,
) -> Option<String> {
    if !cx.tcx.sess.target.is_like_cheri
        || attrs.regular.contains(ArgAttribute::CheriAssumed)
        || attrs.regular.contains(ArgAttribute::BoxFamily)
    {
        return None;
    }
    let ty::Ref(_, pointee_ty, m) = *ty.kind() else { return None };
    let pl = cx.layout_of(pointee_ty);
    cheri_vec_fields_for_layout(cx, pl, m.is_mut())
}

// ---------------------------------------------------------------------------
// [LLM-generated] Initialization ABI (u0.2 6.3): `"mem.inits"` on `sret`
// return slots and non-null returned pointers (`Box<T>`, `&T`, `&mut T`).
// Derives exact initialized byte ranges from `TyAndLayout`, excluding padding
// and unions (such as `MaybeUninit<T>`).
// ---------------------------------------------------------------------------

fn cheri_collect_init_ranges<'ll, 'tcx>(
    cx: &CodegenCx<'ll, 'tcx>,
    layout: rustc_middle::ty::layout::TyAndLayout<'tcx>,
    base_off: u64,
    depth: u32,
    out: &mut Vec<(u64, u64)>,
) {
    use rustc_abi::Variants;
    use rustc_middle::ty::consts::ConstExt;

    if depth > 8 || layout.is_zst() || !layout.is_sized() {
        return;
    }
    let tcx = cx.tcx;
    match *layout.ty.kind() {
        ty::Bool
        | ty::Char
        | ty::Int(_)
        | ty::Uint(_)
        | ty::Float(_)
        | ty::RawPtr(..)
        | ty::Ref(..)
        | ty::FnPtr(..) => {
            out.push((base_off, base_off + layout.size.bytes()));
        }
        _ if layout.ty.is_box() => {
            out.push((base_off, base_off + layout.size.bytes()));
        }
        ty::Pat(base, _) => {
            cheri_collect_init_ranges(cx, cx.layout_of(base), base_off, depth + 1, out);
        }
        ty::Array(elem_ty, len_const) => {
            let Some(n) = len_const.try_to_target_usize(tcx) else { return };
            if n == 0 {
                return;
            }
            let el = cx.layout_of(elem_ty);
            if !el.is_sized() || el.is_zst() {
                return;
            }
            let mut elem_ranges = Vec::new();
            cheri_collect_init_ranges(cx, el, 0, depth + 1, &mut elem_ranges);
            cheri_merge_ranges(&mut elem_ranges);
            let esz = el.size.bytes();
            if elem_ranges == [(0, esz)] {
                out.push((base_off, base_off + layout.size.bytes()));
            } else if n <= 16 {
                for k in 0..n {
                    let off = base_off + k * esz;
                    for &(lo, hi) in &elem_ranges {
                        out.push((off + lo, off + hi));
                    }
                }
            }
        }
        ty::Tuple(_) => {
            for i in 0..layout.fields.count() {
                let f_off = base_off + layout.fields.offset(i).bytes();
                let f_l = layout.field(cx, i);
                cheri_collect_init_ranges(cx, f_l, f_off, depth + 1, out);
            }
        }
        ty::Adt(adt, _) if adt.is_struct() => {
            if matches!(layout.fields, rustc_abi::FieldsShape::Primitive) {
                out.push((base_off, base_off + layout.size.bytes()));
            } else {
                for i in 0..layout.fields.count() {
                    let f_off = base_off + layout.fields.offset(i).bytes();
                    let f_l = layout.field(cx, i);
                    cheri_collect_init_ranges(cx, f_l, f_off, depth + 1, out);
                }
            }
        }
        ty::Adt(adt, _) if adt.is_union() => {
            // Unions (including MaybeUninit<T>) carry no guaranteed initialized bytes.
        }
        ty::Adt(adt, _) if adt.is_enum() => match &layout.variants {
            Variants::Empty => {}
            Variants::Single { index } => {
                let v_l = layout.for_variant(cx, *index);
                for i in 0..v_l.fields.count() {
                    let f_off = base_off + v_l.fields.offset(i).bytes();
                    let f_l = v_l.field(cx, i);
                    cheri_collect_init_ranges(cx, f_l, f_off, depth + 1, out);
                }
            }
            Variants::Multiple { tag, tag_field, .. } => {
                let tag_off = base_off + layout.fields.offset(tag_field.as_usize()).bytes();
                let tag_sz = tag.in_memory_size(cx).bytes();
                if tag_sz > 0 {
                    out.push((tag_off, tag_off + tag_sz));
                }
            }
        },
        _ => {}
    }
}

fn cheri_merge_ranges(ranges: &mut Vec<(u64, u64)>) {
    if ranges.len() <= 1 {
        return;
    }
    ranges.sort_unstable();
    let mut merged: Vec<(u64, u64)> = Vec::with_capacity(ranges.len());
    for &(lo, hi) in ranges.iter() {
        if hi <= lo {
            continue;
        }
        if let Some(last) = merged.last_mut()
            && lo <= last.1
        {
            if hi > last.1 {
                last.1 = hi;
            }
        } else {
            merged.push((lo, hi));
        }
    }
    *ranges = merged;
}

// ---------------------------------------------------------------------------
// [LLM-generated] RC-83 (initialization ABI u0.2 6.3): the init= key of a
// proved "mem.span", derived from the pointee's TyAndLayout with the same
// initialized-byte walker as "mem.inits". Rules:
// - fixed-size span (n=cN: &T, &mut T, &[T; N], Box<T>, Option<&T>):
//   the ranges cover [0, size) -> ,init=all; some but not all bytes are
//   initialized (padding, multi-variant enum payload, unions) ->
//   ,init=<lo>:<hi>[+...] naming the initialized bytes; none -> no init=.
// - slice span (n=aK: &[T], &mut [T], &str, &mut str): ,init=all only if the
//   element type is fully initialized; otherwise no init= (one range list
//   cannot name the repeated per-element gaps of a slice).
// init= goes after al= and before st=, as printSpan writes it.
// ---------------------------------------------------------------------------

/// Initialized byte ranges of layout, merged and sorted.
fn cheri_init_ranges_of<'ll, 'tcx>(
    cx: &CodegenCx<'ll, 'tcx>,
    layout: rustc_middle::ty::layout::TyAndLayout<'tcx>,
) -> Vec<(u64, u64)> {
    let mut ranges = Vec::new();
    cheri_collect_init_ranges(cx, layout, 0, 0, &mut ranges);
    cheri_merge_ranges(&mut ranges);
    ranges
}

/// Whether every byte of layout is initialized by its type.
fn cheri_fully_initialized<'ll, 'tcx>(
    cx: &CodegenCx<'ll, 'tcx>,
    layout: rustc_middle::ty::layout::TyAndLayout<'tcx>,
) -> bool {
    layout.is_sized() && cheri_init_ranges_of(cx, layout) == [(0, layout.size.bytes())]
}

/// The init= key for a fixed-size span whose pointee has layout, or "".
fn cheri_span_init_fixed<'ll, 'tcx>(
    cx: &CodegenCx<'ll, 'tcx>,
    layout: rustc_middle::ty::layout::TyAndLayout<'tcx>,
) -> String {
    if !layout.is_sized() || layout.is_zst() {
        return String::new();
    }
    let ranges = cheri_init_ranges_of(cx, layout);
    if ranges.is_empty() {
        return String::new();
    }
    if ranges == [(0, layout.size.bytes())] {
        return ",init=all".to_string();
    }
    let r = ranges.iter().map(|(lo, hi)| format!("{lo}:{hi}")).collect::<Vec<_>>().join("+");
    format!(",init={r}")
}

/// ,init=all for a slice span whose element type is fully initialized, or "".
fn cheri_span_init_slice<'tcx>(cx: &CodegenCx<'_, 'tcx>, ty: Ty<'tcx>) -> String {
    let elem = match *ty.kind() {
        ty::Ref(_, p, _) => match *p.kind() {
            ty::Slice(e) => e,
            ty::Str => cx.tcx.types.u8,
            _ => return String::new(),
        },
        _ => return String::new(),
    };
    let el = cx.layout_of(elem);
    if !el.is_zst() && cheri_fully_initialized(cx, el) { ",init=all".to_string() } else { String::new() }
}

/// `"mem.inits"="r=lo:hi[+lo:hi...],st=proved,org=type"` for a value layout (e.g. `sret`).
fn cheri_inits_for_layout<'ll, 'tcx>(
    cx: &CodegenCx<'ll, 'tcx>,
    layout: rustc_middle::ty::layout::TyAndLayout<'tcx>,
) -> Option<String> {
    if !cx.tcx.sess.target.is_like_cheri || !layout.is_sized() || layout.is_zst() {
        return None;
    }
    let mut ranges = Vec::new();
    cheri_collect_init_ranges(cx, layout, 0, 0, &mut ranges);
    cheri_merge_ranges(&mut ranges);
    if ranges.is_empty() {
        return None;
    }
    let r = ranges
        .iter()
        .map(|(lo, hi)| format!("{lo}:{hi}"))
        .collect::<Vec<_>>()
        .join("+");
    Some(format!("r={r},st=proved,org=type"))
}

/// `"mem.inits"` on a non-null direct returned pointer (`Box<T, Global>`, `&T`, `&mut T`).
fn cheri_ret_ptr_inits<'ll, 'tcx>(
    cx: &CodegenCx<'ll, 'tcx>,
    attrs: &ArgAttributes,
    ty: Ty<'tcx>,
) -> Option<String> {
    let tcx = cx.tcx;
    if !tcx.sess.target.is_like_cheri || attrs.regular.contains(ArgAttribute::CheriAssumed) {
        return None;
    }
    let pointee = match *ty.kind() {
        ty::Ref(_, p, _) => p,
        _ if ty.is_box_global(tcx) => ty.expect_boxed_ty(),
        _ => return None,
    };
    let pl = cx.layout_of(pointee);
    cheri_inits_for_layout(cx, pl)
}
