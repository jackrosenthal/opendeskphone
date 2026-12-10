//! Thin wrappers over the LLVM C API.

use anyhow::{Result, anyhow, bail};
use llvm_sys::bit_reader::*;
use llvm_sys::core::*;
use llvm_sys::ir_reader::*;
use llvm_sys::linker::*;
use llvm_sys::prelude::*;
use llvm_sys::target::*;
use llvm_sys::*;
use std::ffi::{CStr, CString};
use std::path::Path;
use std::ptr;

pub use llvm_sys::LLVMIntPredicate as Pred;
pub use llvm_sys::LLVMOpcode as Opc;
pub use llvm_sys::LLVMTypeKind as Kind;
pub type Val = LLVMValueRef;
pub type Ty = LLVMTypeRef;
pub type Block = LLVMBasicBlockRef;

pub struct Module {
    pub ctx: LLVMContextRef,
    pub m: LLVMModuleRef,
    pub td: LLVMTargetDataRef,
}

fn cstr(s: &str) -> CString {
    CString::new(s).unwrap()
}

unsafe fn message(p: *mut i8) -> String {
    unsafe {
        if p.is_null() {
            return String::new();
        }
        let s = CStr::from_ptr(p).to_string_lossy().into_owned();
        LLVMDisposeMessage(p);
        s
    }
}

unsafe fn parse(ctx: LLVMContextRef, path: &Path, data: &[u8]) -> Result<LLVMModuleRef> {
    unsafe {
        let name = cstr(&path.to_string_lossy());
        let buf = LLVMCreateMemoryBufferWithMemoryRangeCopy(
            data.as_ptr() as *const i8,
            data.len(),
            name.as_ptr(),
        );
        let mut m = ptr::null_mut();
        let mut err = ptr::null_mut();
        if data.starts_with(b"BC\xc0\xde") {
            let failed = LLVMParseBitcodeInContext2(ctx, buf, &mut m);
            LLVMDisposeMemoryBuffer(buf);
            if failed != 0 {
                bail!("{}: cannot read bitcode", path.display());
            }
        } else if LLVMParseIRInContext2(ctx, buf, &mut m, &mut err) != 0 {
            bail!("{}: {}", path.display(), message(err));
        }
        Ok(m)
    }
}

impl Module {
    /// Read and link the inputs, given as (path, contents).
    pub fn load(inputs: &[(std::path::PathBuf, Vec<u8>)]) -> Result<Module> {
        unsafe {
            let ctx = LLVMContextCreate();
            let mut m: LLVMModuleRef = ptr::null_mut();
            for (path, data) in inputs {
                let next = parse(ctx, path, data)?;
                if m.is_null() {
                    m = next;
                } else if LLVMLinkModules2(m, next) != 0 {
                    bail!("{}: cannot link", path.display());
                }
            }
            if m.is_null() {
                bail!("no input");
            }
            let td = LLVMGetModuleDataLayout(m);
            if LLVMPointerSize(td) != 2 {
                bail!(
                    "the input needs a data layout with 16-bit pointers, e.g., the msp430 target"
                );
            }
            Ok(Module { ctx, m, td })
        }
    }

    pub fn run_passes(&self, passes: &str) -> Result<()> {
        unsafe {
            let opts = llvm_sys::transforms::pass_builder::LLVMCreatePassBuilderOptions();
            let p = cstr(passes);
            let err = llvm_sys::transforms::pass_builder::LLVMRunPasses(
                self.m,
                p.as_ptr(),
                ptr::null_mut(),
                opts,
            );
            llvm_sys::transforms::pass_builder::LLVMDisposePassBuilderOptions(opts);
            if !err.is_null() {
                let msg = llvm_sys::error::LLVMGetErrorMessage(err);
                let s = CStr::from_ptr(msg).to_string_lossy().into_owned();
                llvm_sys::error::LLVMDisposeErrorMessage(msg);
                bail!("LLVM passes: {s}");
            }
            Ok(())
        }
    }

    pub fn functions(&self) -> Vec<Val> {
        unsafe {
            let mut out = Vec::new();
            let mut f = LLVMGetFirstFunction(self.m);
            while !f.is_null() {
                out.push(f);
                f = LLVMGetNextFunction(f);
            }
            out
        }
    }

    pub fn function(&self, name: &str) -> Option<Val> {
        unsafe {
            let f = LLVMGetNamedFunction(self.m, cstr(name).as_ptr());
            (!f.is_null()).then_some(f)
        }
    }

    /// Size of a type in the source language's bytes, padding included.
    pub fn alloc_size(&self, ty: Ty) -> u64 {
        unsafe { LLVMABISizeOfType(self.td, ty) }
    }

    pub fn store_size(&self, ty: Ty) -> u64 {
        unsafe { LLVMStoreSizeOfType(self.td, ty) }
    }

    pub fn field_offset(&self, ty: Ty, i: u32) -> u64 {
        unsafe { LLVMOffsetOfElement(self.td, ty, i) }
    }

    pub fn int_ty(&self, bits: u32) -> Ty {
        unsafe { LLVMIntTypeInContext(self.ctx, bits) }
    }
}

pub fn name(v: Val) -> String {
    unsafe {
        let mut len = 0;
        let p = LLVMGetValueName2(v, &mut len);
        String::from_utf8_lossy(std::slice::from_raw_parts(p as *const u8, len)).into_owned()
    }
}

pub fn show(v: Val) -> String {
    unsafe { message(LLVMPrintValueToString(v)).trim().to_string() }
}

pub fn show_ty(t: Ty) -> String {
    unsafe { message(LLVMPrintTypeToString(t)) }
}

pub fn ty(v: Val) -> Ty {
    unsafe { LLVMTypeOf(v) }
}

pub fn kind(t: Ty) -> Kind {
    unsafe { LLVMGetTypeKind(t) }
}

pub fn int_bits(t: Ty) -> u32 {
    unsafe { LLVMGetIntTypeWidth(t) }
}

pub fn operand(v: Val, i: u32) -> Val {
    unsafe { LLVMGetOperand(v, i) }
}

pub fn num_operands(v: Val) -> u32 {
    unsafe { LLVMGetNumOperands(v) as u32 }
}

pub fn opcode(v: Val) -> Opc {
    unsafe { LLVMGetInstructionOpcode(v) }
}

pub fn is_declaration(f: Val) -> bool {
    unsafe { LLVMIsDeclaration(f) != 0 }
}

pub fn blocks(f: Val) -> Vec<Block> {
    unsafe {
        let mut out = Vec::new();
        let mut b = LLVMGetFirstBasicBlock(f);
        while !b.is_null() {
            out.push(b);
            b = LLVMGetNextBasicBlock(b);
        }
        out
    }
}

pub fn instructions(b: Block) -> Vec<Val> {
    unsafe {
        let mut out = Vec::new();
        let mut i = LLVMGetFirstInstruction(b);
        while !i.is_null() {
            out.push(i);
            i = LLVMGetNextInstruction(i);
        }
        out
    }
}

pub fn params(f: Val) -> Vec<Val> {
    unsafe {
        (0..LLVMCountParams(f))
            .map(|i| LLVMGetParam(f, i))
            .collect()
    }
}

pub fn users(v: Val) -> Vec<Val> {
    unsafe {
        let mut out = Vec::new();
        let mut u = LLVMGetFirstUse(v);
        while !u.is_null() {
            out.push(LLVMGetUser(u));
            u = LLVMGetNextUse(u);
        }
        out
    }
}

pub fn has_fn_attr(f: Val, attr: &str) -> bool {
    unsafe {
        let id = LLVMGetEnumAttributeKindForName(attr.as_ptr() as *const i8, attr.len());
        !LLVMGetEnumAttributeAtIndex(f, LLVMAttributeFunctionIndex, id).is_null()
    }
}

pub fn has_callsite_attr(call: Val, attr: &str) -> bool {
    unsafe {
        let id = LLVMGetEnumAttributeKindForName(attr.as_ptr() as *const i8, attr.len());
        !LLVMGetCallSiteEnumAttribute(call, LLVMAttributeFunctionIndex, id).is_null()
    }
}

pub fn const_zext(v: Val) -> Result<u64> {
    unsafe {
        if int_bits(ty(v)) > 64 {
            return Err(anyhow!("integer constant wider than 64 bits: {}", show(v)));
        }
        Ok(LLVMConstIntGetZExtValue(v))
    }
}

pub fn struct_fields(t: Ty) -> Vec<Ty> {
    unsafe {
        (0..LLVMCountStructElementTypes(t))
            .map(|i| LLVMStructGetTypeAtIndex(t, i))
            .collect()
    }
}

pub fn array_len(t: Ty) -> u64 {
    unsafe { LLVMGetArrayLength2(t) }
}

pub fn elem_ty(t: Ty) -> Ty {
    unsafe { LLVMGetElementType(t) }
}

pub fn incoming(phi: Val) -> Vec<(Val, Block)> {
    unsafe {
        (0..LLVMCountIncoming(phi))
            .map(|i| (LLVMGetIncomingValue(phi, i), LLVMGetIncomingBlock(phi, i)))
            .collect()
    }
}

pub fn successors(term: Val) -> Vec<Block> {
    unsafe {
        (0..LLVMGetNumSuccessors(term))
            .map(|i| LLVMGetSuccessor(term, i))
            .collect()
    }
}

pub fn linkage_is_local(v: Val) -> bool {
    unsafe {
        matches!(
            LLVMGetLinkage(v),
            LLVMLinkage::LLVMInternalLinkage | LLVMLinkage::LLVMPrivateLinkage
        )
    }
}

/// The value of an integer constant of up to 128 bits, zero-extended.
pub fn const_wide(v: Val) -> Result<u128> {
    let bits = int_bits(ty(v));
    if bits <= 64 {
        return Ok(const_zext(v)? as u128);
    }
    // The C API gives at most 64 bits, so read the printed decimal.
    let text = show(v);
    let n: i128 = text
        .rsplit(' ')
        .next()
        .and_then(|t| t.parse().ok())
        .ok_or_else(|| anyhow!("integer constant {text}"))?;
    Ok(n as u128
        & if bits >= 128 {
            u128::MAX
        } else {
            (1 << bits) - 1
        })
}

pub fn has_param_attr(f: Val, param: u32, attr: &str) -> bool {
    unsafe {
        let id = LLVMGetEnumAttributeKindForName(attr.as_ptr() as *const i8, attr.len());
        !LLVMGetEnumAttributeAtIndex(f, param + 1, id).is_null()
    }
}

/// The type that the first parameter's `sret` attribute names, of a
/// function or of a call.
pub fn sret_type(v: Val, call: bool) -> Option<Ty> {
    unsafe {
        let id = LLVMGetEnumAttributeKindForName(c"sret".as_ptr(), 4);
        let attr = if call {
            LLVMGetCallSiteEnumAttribute(v, 1, id)
        } else {
            LLVMGetEnumAttributeAtIndex(v, 1, id)
        };
        (!attr.is_null()).then(|| LLVMGetTypeAttributeValue(attr))
    }
}

pub fn alignment(inst: Val) -> u32 {
    unsafe { LLVMGetAlignment(inst) }
}

pub fn is_volatile(inst: Val) -> bool {
    unsafe { LLVMGetVolatile(inst) != 0 }
}

fn attr_value(attr: LLVMAttributeRef) -> Option<u64> {
    unsafe { (!attr.is_null()).then(|| LLVMGetEnumAttributeValue(attr)) }
}

fn align_kind() -> u32 {
    unsafe { LLVMGetEnumAttributeKindForName(c"align".as_ptr(), 5) }
}

/// The `align` attribute of a parameter.
pub fn param_align(f: Val, param: u32) -> Option<u64> {
    unsafe { attr_value(LLVMGetEnumAttributeAtIndex(f, param + 1, align_kind())) }
}

/// The alignment a call promises for a pointer argument; 0 without one.
pub fn arg_align(call: Val, arg: u32) -> u64 {
    unsafe { attr_value(LLVMGetCallSiteEnumAttribute(call, arg + 1, align_kind())).unwrap_or(0) }
}

/// The alignment a call or a load promises for the pointer it yields.
pub fn result_align(inst: Val) -> Option<u64> {
    unsafe {
        if !LLVMIsACallInst(inst).is_null() {
            let callee = LLVMGetCalledValue(inst);
            return attr_value(LLVMGetCallSiteEnumAttribute(
                inst,
                LLVMAttributeReturnIndex,
                align_kind(),
            ))
            .or_else(|| {
                if LLVMIsAFunction(callee).is_null() {
                    None
                } else {
                    attr_value(LLVMGetEnumAttributeAtIndex(
                        callee,
                        LLVMAttributeReturnIndex,
                        align_kind(),
                    ))
                }
            });
        }
        let md = LLVMGetMetadata(
            inst,
            LLVMGetMDKindIDInContext(LLVMGetTypeContext(LLVMTypeOf(inst)), c"align".as_ptr(), 5),
        );
        if md.is_null() || LLVMGetMDNodeNumOperands(md) != 1 {
            return None;
        }
        let mut op = ptr::null_mut();
        LLVMGetMDNodeOperands(md, &mut op);
        (!LLVMIsAConstantInt(op).is_null()).then(|| LLVMConstIntGetZExtValue(op))
    }
}

/// Record that a load gives a pointer aligned to `align` bytes, as
/// `result_align` reads.
pub fn set_result_align(load: Val, align: u64) {
    unsafe {
        let ctx = LLVMGetTypeContext(LLVMTypeOf(load));
        let a = LLVMValueAsMetadata(LLVMConstInt(LLVMInt64TypeInContext(ctx), align, 0));
        let mut ops = [a];
        let md = LLVMMDNodeInContext2(ctx, ops.as_mut_ptr(), 1);
        let kind = LLVMGetMDKindIDInContext(ctx, c"align".as_ptr(), 5);
        LLVMSetMetadata(load, kind, LLVMMetadataAsValue(ctx, md));
    }
}

/// Whether a pointer is a function's address as far as the IR tells: a
/// function, a choice among functions, or a pointer that a call calls.
pub fn is_code(p: Val) -> bool {
    fn walk(p: Val, stack: &mut Vec<Val>) -> bool {
        unsafe {
            if is_a(p, LLVMIsAFunction) {
                return true;
            }
            if is_a(p, LLVMIsAGlobalAlias) {
                return walk(LLVMAliasGetAliasee(p), stack);
            }
            if !is_a(p, LLVMIsAConstant)
                && users(p)
                    .iter()
                    .any(|u| is_a(*u, LLVMIsACallInst) && LLVMGetCalledValue(*u) == p)
            {
                return true;
            }
            let opc = if is_a(p, LLVMIsAConstantExpr) {
                LLVMGetConstOpcode(p)
            } else if is_a(p, LLVMIsAInstruction) {
                opcode(p)
            } else {
                return false;
            };
            match opc {
                Opc::LLVMBitCast | Opc::LLVMAddrSpaceCast | Opc::LLVMFreeze => {
                    walk(operand(p, 0), stack)
                }
                Opc::LLVMPHI | Opc::LLVMSelect => {
                    if stack.contains(&p) {
                        return true;
                    }
                    stack.push(p);
                    let all = if opc == Opc::LLVMPHI {
                        incoming(p).into_iter().all(|(v, _)| walk(v, stack))
                    } else {
                        walk(operand(p, 1), stack) && walk(operand(p, 2), stack)
                    };
                    stack.pop();
                    all
                }
                _ => false,
            }
        }
    }
    walk(p, &mut Vec::new())
}

pub fn is_a(v: Val, f: unsafe extern "C" fn(Val) -> Val) -> bool {
    unsafe { !f(v).is_null() }
}

impl Module {
    /// Split a GEP into a constant byte offset and scaled variable indices.
    pub fn gep_parts(&self, gep: Val) -> Result<(i64, Vec<(Val, u64)>)> {
        let mut t = unsafe { LLVMGetGEPSourceElementType(gep) };
        let mut off = 0i64;
        let mut vars = Vec::new();
        for i in 1..num_operands(gep) {
            let idx = operand(gep, i);
            let cidx =
                is_a(idx, LLVMIsAConstantInt).then(|| unsafe { LLVMConstIntGetSExtValue(idx) });
            if i > 1 && kind(t) == Kind::LLVMStructTypeKind {
                let f = cidx.ok_or_else(|| anyhow!("variable struct index"))? as u32;
                off += self.field_offset(t, f) as i64;
                t = struct_fields(t)[f as usize];
                continue;
            }
            if i > 1 {
                t = elem_ty(t);
            }
            let scale = self.alloc_size(t);
            match cidx {
                Some(n) => off += n * scale as i64,
                None => vars.push(whole_words(idx, scale)),
            }
        }
        Ok((off, vars))
    }

    /// Whether a pointer addresses the upper byte of its word: Some(false)
    /// for a pointer to a whole word, and None when the IR does not tell.
    pub fn parity(&self, p: Val) -> Option<bool> {
        match self.parity_of(p, &mut Vec::new()) {
            Parity::Known(odd) => Some(odd),
            _ => None,
        }
    }

    fn parity_of(&self, p: Val, stack: &mut Vec<Val>) -> Parity {
        use Parity::*;
        if stack.len() > 12 {
            return Unknown;
        }
        let aligned = |a: Option<u64>| {
            if a.is_some_and(|a| a >= 2) {
                Known(false)
            } else {
                Unknown
            }
        };
        unsafe {
            if is_a(p, LLVMIsAConstantPointerNull)
                || is_a(p, LLVMIsAGlobalVariable)
                || is_a(p, LLVMIsAAllocaInst)
            {
                return Known(false);
            }
            if is_a(p, LLVMIsAArgument) {
                let f = LLVMGetParamParent(p);
                let i = params(f).iter().position(|a| *a == p).unwrap();
                return aligned(param_align(f, i as u32));
            }
            let opc = if is_a(p, LLVMIsAConstantExpr) {
                LLVMGetConstOpcode(p)
            } else if is_a(p, LLVMIsAInstruction) {
                opcode(p)
            } else {
                return Unknown;
            };
            match opc {
                Opc::LLVMIntToPtr if is_a(operand(p, 0), LLVMIsAConstantInt) => {
                    Known(LLVMConstIntGetZExtValue(operand(p, 0)) & 1 == 1)
                }
                Opc::LLVMBitCast | Opc::LLVMAddrSpaceCast => self.parity_of(operand(p, 0), stack),
                Opc::LLVMGetElementPtr => {
                    let Ok((off, vars)) = self.gep_parts(p) else {
                        return Unknown;
                    };
                    if vars.iter().any(|(_, scale)| scale % 2 == 1) {
                        return Unknown;
                    }
                    match (self.parity_of(operand(p, 0), stack), off % 2 != 0) {
                        (Known(odd), flip) => Known(odd ^ flip),
                        (Assumed, false) => Assumed,
                        _ => Unknown,
                    }
                }
                Opc::LLVMPHI | Opc::LLVMSelect => {
                    if stack.contains(&p) {
                        return Assumed;
                    }
                    stack.push(p);
                    let values: Vec<Val> = if opc == Opc::LLVMPHI {
                        incoming(p).into_iter().map(|(v, _)| v).collect()
                    } else {
                        vec![operand(p, 1), operand(p, 2)]
                    };
                    let mut all = Assumed;
                    for v in values {
                        all = match (all, self.parity_of(v, stack)) {
                            (Assumed, x) | (x, Assumed) => x,
                            (Known(a), Known(b)) if a == b => Known(a),
                            _ => Unknown,
                        };
                        if all == Unknown {
                            break;
                        }
                    }
                    stack.pop();
                    if all == Assumed && stack.is_empty() {
                        Unknown
                    } else {
                        all
                    }
                }
                // Data memory holds word addresses.
                Opc::LLVMCall if name(LLVMGetCalledValue(p)) == "__carmel_ptr" => Known(false),
                Opc::LLVMLoad | Opc::LLVMCall => aligned(result_align(p)),
                _ => Unknown,
            }
        }
    }
}

/// An index with an odd scale as the index's operand with an even scale,
/// where the index is a multiple: `(x << 3) * 1` is `x * 8`.
fn whole_words(mut idx: Val, mut scale: u64) -> (Val, u64) {
    while scale % 2 == 1 && is_a(idx, LLVMIsAInstruction) {
        let factor = match opcode(idx) {
            Opc::LLVMShl | Opc::LLVMMul if is_a(operand(idx, 1), LLVMIsAConstantInt) => {
                let c = unsafe { LLVMConstIntGetZExtValue(operand(idx, 1)) };
                if opcode(idx) == Opc::LLVMShl {
                    1u64.checked_shl(c as u32).unwrap_or(0)
                } else {
                    c
                }
            }
            _ => break,
        };
        if factor % 2 == 1 || scale * factor > 0x8000 {
            break;
        }
        scale *= factor;
        idx = operand(idx, 0);
    }
    (idx, scale)
}

#[derive(Clone, Copy, PartialEq)]
enum Parity {
    Known(bool),
    Unknown,
    /// The value of a cycle that is still being walked.
    Assumed,
}

/// The parameters, counted from 1, and the result (0) that the function
/// promises not to be data address 0.  `null_pointer_is_valid` does not
/// take such a promise back.
pub fn nonnull_promises(f: Val) -> Vec<u32> {
    unsafe {
        let id = LLVMGetEnumAttributeKindForName(c"nonnull".as_ptr(), 7);
        (0..=LLVMCountParams(f))
            .filter(|i| !LLVMGetEnumAttributeAtIndex(f, *i, id).is_null())
            .collect()
    }
}

thread_local! {
    static HALVES: std::cell::RefCell<std::collections::HashMap<Val, bool>> =
        Default::default();
}

/// Record that `v` holds a 16-bit operand, signed or not, for `half`.
pub fn mark_half(v: Val, signed: bool) {
    HALVES.with(|h| h.borrow_mut().insert(v, signed));
}

/// Forget the marks of the last function: an erased instruction's address
/// can come back as another value.
pub fn forget_halves() {
    HALVES.with(|h| h.borrow_mut().clear());
}

/// Erase an instruction, and its mark.
pub fn erase(inst: Val) {
    HALVES.with(|h| h.borrow_mut().remove(&inst));
    unsafe { LLVMInstructionEraseFromParent(inst) }
}

/// Whether an integer holds a 16-bit operand: `Some(true)` for a value from
/// -0x8000 to 0x7FFF, `Some(false)` for one from 0 to 0xFFFF.  The value is
/// a constant, an extension from at most 16 bits, a right shift that leaves
/// at most 16 bits, a mask of 16 bits, or a call whose result has such a
/// `range`.
pub fn half(v: Val) -> Option<bool> {
    if let Some(signed) = HALVES.with(|h| h.borrow().get(&v).copied()) {
        return Some(signed);
    }
    let fits = |lo: i64, hi: i64| match (lo, hi) {
        (-0x8000.., ..=0x7fff) => Some(true),
        (0.., ..=0xffff) => Some(false),
        _ => None,
    };
    if is_a(v, LLVMIsAConstantInt) {
        let c = unsafe { LLVMConstIntGetSExtValue(v) };
        return fits(c, c);
    }
    if !is_a(v, LLVMIsAInstruction) {
        return None;
    }
    let bits = int_bits(ty(v)) as u64;
    let narrow = || int_bits(ty(operand(v, 0))) <= 16;
    let constant = |i| {
        let c = operand(v, i);
        is_a(c, LLVMIsAConstantInt).then(|| unsafe { LLVMConstIntGetZExtValue(c) })
    };
    match opcode(v) {
        Opc::LLVMSExt if narrow() => Some(true),
        Opc::LLVMZExt if narrow() => Some(false),
        Opc::LLVMAShr if constant(1)? + 16 >= bits => Some(true),
        Opc::LLVMLShr if constant(1)? + 16 >= bits => Some(false),
        Opc::LLVMAnd if constant(1)? <= 0xffff => Some(false),
        Opc::LLVMCall => {
            // The result's attributes stand before the callee.
            let text = show(v);
            let head = text.split('@').next()?;
            let range = head.split("range(i").nth(1)?;
            let mut bounds = range.split([' ', ',', ')']).filter(|s| !s.is_empty());
            let _bits = bounds.next()?;
            let lo: i64 = bounds.next()?.parse().ok()?;
            let hi: i64 = bounds.next()?.parse().ok()?;
            // LLVM writes the bounds signed; an end below the start wraps,
            // as `abs` gives [0, 0x80000001).
            (lo < hi).then(|| fits(lo, hi - 1))?
        }
        _ => None,
    }
}
