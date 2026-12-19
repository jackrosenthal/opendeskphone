//! Rewrite IR that the code generator does not select into IR that it
//! does: divisions and wide multiplies become runtime calls, and
//! intrinsics become plain instructions or runtime calls.

use crate::ir::{self, Module, Opc, Pred, Ty, Val};
use anyhow::{Result, anyhow, bail};
use llvm_sys::core::*;
use llvm_sys::prelude::*;
use std::collections::{HashMap, HashSet};

const E: *const i8 = c"".as_ptr();

struct Lz<'a> {
    m: &'a Module,
    b: LLVMBuilderRef,
    /// Whether all data lies below data address 0x8000.
    low_data: bool,
    /// Whether a global lies below data address 0x8000.
    low_global: &'a dyn Fn(Val) -> bool,
    /// Whether code outside the program calls a function.
    root: &'a dyn Fn(Val) -> bool,
}

fn is_const_int(v: Val) -> bool {
    unsafe { !LLVMIsAConstantInt(v).is_null() }
}

impl Lz<'_> {
    fn int(&self, bits: u32) -> Ty {
        self.m.int_ty(bits)
    }

    fn c(&self, t: Ty, v: u64) -> Val {
        unsafe { LLVMConstInt(t, v, 0) }
    }

    fn resize(&self, v: Val, bits: u32, signed: bool) -> Val {
        unsafe {
            let from = ir::int_bits(ir::ty(v));
            if from == bits {
                v
            } else if from > bits {
                LLVMBuildTrunc(self.b, v, self.int(bits), E)
            } else if signed {
                LLVMBuildSExt(self.b, v, self.int(bits), E)
            } else {
                LLVMBuildZExt(self.b, v, self.int(bits), E)
            }
        }
    }

    fn rt(&self, name: &str, args: &[Val]) -> Result<Val> {
        let f = self
            .m
            .function(name)
            .ok_or_else(|| anyhow!("runtime function {name} is missing"))?;
        unsafe {
            let fty = LLVMGlobalGetValueType(f);
            let mut args = args.to_vec();
            Ok(LLVMBuildCall2(
                self.b,
                fty,
                f,
                args.as_mut_ptr(),
                args.len() as u32,
                E,
            ))
        }
    }

    /// Call a function that the code generator expands, declaring it
    /// on first use.
    fn call(&self, name: &str, ret: Ty, params: &[Ty], args: &[Val]) -> Val {
        unsafe {
            let cname = std::ffi::CString::new(name).unwrap();
            let mut params = params.to_vec();
            let fty = LLVMFunctionType(ret, params.as_mut_ptr(), params.len() as u32, 0);
            let mut f = LLVMGetNamedFunction(self.m.m, cname.as_ptr());
            if f.is_null() {
                f = LLVMAddFunction(self.m.m, cname.as_ptr(), fty);
            }
            let mut args = args.to_vec();
            LLVMBuildCall2(self.b, fty, f, args.as_mut_ptr(), args.len() as u32, E)
        }
    }

    /// Rewrite a load or a store that is not of whole words at a word
    /// address into byte accesses, and a byte access at an address whose
    /// half of the word is unknown into a runtime call.
    fn memory(&self, inst: Val) -> Result<Option<Option<Val>>> {
        let load = ir::opcode(inst) == Opc::LLVMLoad;
        let (p, t) = if load {
            (ir::operand(inst, 0), ir::ty(inst))
        } else {
            (ir::operand(inst, 1), ir::ty(ir::operand(inst, 0)))
        };
        let is_ptr = ir::kind(t) == ir::Kind::LLVMPointerTypeKind;
        if !is_ptr && ir::kind(t) != ir::Kind::LLVMIntegerTypeKind {
            return Ok(None);
        }
        let size = self.m.store_size(t);
        let parity = self.m.parity(p);
        let whole = size.is_multiple_of(2) && (ir::alignment(inst) >= 2 || parity == Some(false));
        if whole || size == 1 && parity.is_some() {
            return Ok(None);
        }
        let (i8t, i16t) = (self.int(8), self.int(16));
        let pt = ir::ty(p);
        let void = unsafe { LLVMVoidTypeInContext(self.m.ctx) };
        if size == 1 {
            if !self.low(p) {
                bail!(
                    "a byte access through a pointer whose half of the word is unknown goes \
                     through the runtime, which reaches data words below 0x8000 only, and \
                     the address may lie above; access whole u16 words \
                     (docs/src/content/docs/dev-guide/carmel-cc.md, \"High addresses\")"
                );
            }
            return Ok(Some(if load {
                let b = self.call("__carmel_ldb", i16t, &[pt], &[p]);
                Some(self.resize(b, ir::int_bits(t), false))
            } else {
                let b = self.resize(ir::operand(inst, 0), 16, false);
                self.call("__carmel_stb", void, &[pt, i16t], &[p, b]);
                None
            }));
        }
        let wide = self.int(8 * size as u32);
        let byte = |i: u64| unsafe {
            let mut idx = [self.c(i16t, i)];
            LLVMBuildGEP2(self.b, i8t, p, idx.as_mut_ptr(), 1, E)
        };
        unsafe {
            if load {
                let mut v = self.c(wide, 0);
                for i in 0..size {
                    let b = LLVMBuildLoad2(self.b, i8t, byte(i), E);
                    LLVMSetAlignment(b, 1);
                    let b = self.resize(b, 8 * size as u32, false);
                    v = self.bin(
                        Opc::LLVMOr,
                        v,
                        self.bin(Opc::LLVMShl, b, self.c(wide, 8 * i)),
                    );
                }
                Ok(Some(Some(if is_ptr {
                    self.call("__carmel_ptr", t, &[i16t], &[v])
                } else {
                    self.resize(v, ir::int_bits(t), false)
                })))
            } else {
                let v = ir::operand(inst, 0);
                let v = if is_ptr {
                    self.call("__carmel_addr", i16t, &[t], &[v])
                } else {
                    self.resize(v, 8 * size as u32, false)
                };
                for i in 0..size {
                    let b = self.bin(Opc::LLVMLShr, v, self.c(wide, 8 * i));
                    LLVMSetAlignment(LLVMBuildStore(self.b, self.resize(b, 8, false), byte(i)), 1);
                }
                Ok(Some(None))
            }
        }
    }

    /// Half of a 16-bit value that the IR shows to be even.
    fn half(&self, n: Val) -> Option<Val> {
        unsafe {
            if LLVMIsAInstruction(n).is_null() || ir::int_bits(ir::ty(n)) != 16 {
                return None;
            }
            let by = ir::operand(n, 1);
            let c = is_const_int(by).then(|| LLVMConstIntGetZExtValue(by));
            match (ir::opcode(n), c) {
                (Opc::LLVMShl, Some(1)) if LLVMGetNUW(n) != 0 => Some(ir::operand(n, 0)),
                (Opc::LLVMShl, Some(1..16)) => {
                    Some(self.bin(Opc::LLVMLShr, n, self.c(self.int(16), 1)))
                }
                (Opc::LLVMMul, Some(c)) if c % 2 == 0 => {
                    Some(self.bin(Opc::LLVMLShr, n, self.c(self.int(16), 1)))
                }
                (Opc::LLVMAnd, Some(c)) if c % 2 == 0 => {
                    Some(self.bin(Opc::LLVMLShr, n, self.c(self.int(16), 1)))
                }
                _ => None,
            }
        }
    }

    /// A pointer as a base and a constant byte offset from the base.
    fn base_offset(&self, p: Val) -> (Val, i64) {
        unsafe {
            if LLVMIsAGetElementPtrInst(p).is_null()
                || LLVMGetNumIndices(p) != 1
                || ir::int_bits(LLVMGetGEPSourceElementType(p)) != 8
                || !is_const_int(ir::operand(p, 1))
            {
                return (p, 0);
            }
            let (base, off) = self.base_offset(ir::operand(p, 0));
            (base, off + LLVMConstIntGetSExtValue(ir::operand(p, 1)))
        }
    }

    fn low(&self, p: Val) -> bool {
        self.low_data || low(p, self.low_global, self.root)
    }

    /// A byte offset that the IR shows to be even, as an offset of words.
    /// A pointer at 0x8000 or above has no byte address to add bytes to.
    fn word_index(&self, inst: Val) -> Option<Val> {
        unsafe {
            let t = LLVMGetGEPSourceElementType(inst);
            let idx = ir::operand(inst, 1);
            if ir::num_operands(inst) != 2
                || ir::kind(t) != ir::Kind::LLVMIntegerTypeKind
                || ir::int_bits(t) != 8
                || is_const_int(idx)
                || !even(idx, &mut HashSet::new(), 16)
            {
                return None;
            }
            let half = self.bin(Opc::LLVMLShr, idx, self.c(ir::ty(idx), 1));
            LLVMSetExact(half, 1);
            let mut idx = [half];
            let p = ir::operand(inst, 0);
            let i16t = self.int(16);
            Some(if LLVMIsInBounds(inst) != 0 {
                LLVMBuildInBoundsGEP2(self.b, i16t, p, idx.as_mut_ptr(), 1, E)
            } else {
                LLVMBuildGEP2(self.b, i16t, p, idx.as_mut_ptr(), 1, E)
            })
        }
    }

    fn bin(&self, op: Opc, a: Val, b: Val) -> Val {
        unsafe { LLVMBuildBinOp(self.b, op, a, b, E) }
    }

    fn icmp(&self, p: Pred, a: Val, b: Val) -> Val {
        unsafe { LLVMBuildICmp(self.b, p, a, b, E) }
    }

    fn select(&self, c: Val, a: Val, b: Val) -> Val {
        unsafe { LLVMBuildSelect(self.b, c, a, b, E) }
    }

    fn pair(&self, t: Ty, a: Val, b: Val) -> Val {
        unsafe {
            let agg = LLVMBuildInsertValue(self.b, LLVMGetPoison(t), a, 0, E);
            LLVMBuildInsertValue(self.b, agg, b, 1, E)
        }
    }

    /// Call a runtime function that exists for 16, 32, and 64 bits.
    fn rt_sized(&self, stem: &str, args: &[Val], signed: bool) -> Result<(Val, u32)> {
        let bits = ir::int_bits(ir::ty(args[0]));
        let size = match bits {
            0..=16 => 16,
            17..=32 => 32,
            33..=64 => 64,
            _ => bail!("{stem} of i{bits}"),
        };
        let args: Vec<Val> = args.iter().map(|a| self.resize(*a, size, signed)).collect();
        Ok((self.rt(&format!("__carmel_{stem}{size}"), &args)?, size))
    }

    fn intrinsic(&self, inst: Val, name: &str) -> Result<Option<Val>> {
        let arg = |i| ir::operand(inst, i);
        let t = ir::ty(inst);
        let stem = name.strip_prefix("llvm.").unwrap();
        let is = |p: &str| stem == p || stem.starts_with(&format!("{p}."));
        let a = arg(0);
        let bits = if ir::kind(ir::ty(a)) == ir::Kind::LLVMIntegerTypeKind {
            ir::int_bits(ir::ty(a))
        } else {
            0
        };
        let at = ir::ty(a);
        let zero = || self.c(at, 0);
        let smin = || self.c(at, 1u64 << (bits - 1));
        let smax = || self.c(at, (1u64 << (bits - 1)) - 1);
        let sign = |v| self.icmp(Pred::LLVMIntSLT, v, zero());
        use Opc::*;
        let v = if is("memcpy")
            || is("memmove")
            || is("memset")
            || is("memcpy.inline")
            || is("memset.inline")
        {
            let f = stem.split('.').next().unwrap();
            let n = arg(2);
            // The call's alignment tells where the IR's values do not.
            let even = |i: u32| self.m.parity(arg(i)) == Some(false) || ir::arg_align(inst, i) >= 2;
            // Whole words move with a repeated instruction.
            if f != "memmove" && is_const_int(n) && even(0) && (f == "memset" || even(1)) {
                let n = ir::const_zext(n)?;
                let i16t = self.int(16);
                let p = ir::ty(a);
                let void = unsafe { LLVMVoidTypeInContext(self.m.ctx) };
                if n >= 2 {
                    let words = self.c(i16t, n / 2);
                    if f == "memset" {
                        let b = self.resize(arg(1), 16, false);
                        let fill = self.bin(LLVMOr, b, self.bin(LLVMShl, b, self.c(i16t, 8)));
                        self.call("__carmel_wfill", void, &[p, i16t, i16t], &[a, fill, words]);
                    } else {
                        self.call("__carmel_wcopy", void, &[p, p, i16t], &[a, arg(1), words]);
                    }
                }
                if n % 2 == 1 {
                    let i8t = self.int(8);
                    let at = |q| unsafe {
                        let mut idx = [self.c(i16t, n - 1)];
                        LLVMBuildGEP2(self.b, i8t, q, idx.as_mut_ptr(), 1, E)
                    };
                    unsafe {
                        let b = if f == "memset" {
                            arg(1)
                        } else {
                            let b = LLVMBuildLoad2(self.b, i8t, at(arg(1)), E);
                            LLVMSetAlignment(b, 1);
                            b
                        };
                        LLVMSetAlignment(LLVMBuildStore(self.b, b, at(a)), 1);
                    }
                }
                return Ok(None);
            }
            // A move of up to four words that may overlap: one load and
            // one store, which the code generator does through
            // accumulators.
            if f == "memmove"
                && is_const_int(n)
                && matches!(ir::const_zext(n)?, 2 | 4 | 6 | 8)
                && even(0)
                && even(1)
            {
                let wide = self.int(8 * ir::const_zext(n)? as u32);
                unsafe {
                    let words = LLVMBuildLoad2(self.b, wide, arg(1), E);
                    LLVMSetAlignment(words, 2);
                    LLVMSetAlignment(LLVMBuildStore(self.b, words, a), 2);
                }
                return Ok(None);
            }
            // A move to lower addresses of the same object copies forward,
            // as a copy does.
            let forward = f == "memmove" && {
                let (d, s) = (self.base_offset(a), self.base_offset(arg(1)));
                d.0 == s.0 && d.1 < s.1
            };
            // A length that is a number of whole words: the repeat count
            // comes from a register, or from the constant.
            let words = match is_const_int(n) {
                true => {
                    let n = ir::const_zext(n)?;
                    (n % 2 == 0).then(|| self.c(self.int(16), n / 2))
                }
                false => self.half(n),
            };
            if (f != "memmove" || forward)
                && even(0)
                && (f == "memset" || even(1))
                && let Some(words) = words
            {
                let i16t = self.int(16);
                let p = ir::ty(a);
                let void = unsafe { LLVMVoidTypeInContext(self.m.ctx) };
                if f == "memset" {
                    let b = self.resize(arg(1), 16, false);
                    let fill = self.bin(LLVMOr, b, self.bin(LLVMShl, b, self.c(i16t, 8)));
                    self.call("__carmel_wfill", void, &[p, i16t, i16t], &[a, fill, words]);
                } else {
                    self.call("__carmel_wcopy", void, &[p, p, i16t], &[a, arg(1), words]);
                }
                return Ok(None);
            }
            // The runtime moves bytes by byte address, which reaches data
            // words below 0x8000 only.
            if !self.low(a) || (f != "memset" && !self.low(arg(1))) {
                bail!(
                    "{f} goes byte by byte through the runtime, which reaches data words \
                     below 0x8000 only, and the addresses may lie above; move whole u16 words \
                     (docs/src/content/docs/dev-guide/carmel-cc.md, \"Copies\")"
                );
            }
            let second = if f == "memset" {
                self.resize(arg(1), 16, false)
            } else {
                arg(1)
            };
            self.rt(f, &[a, second, self.resize(arg(2), 16, false)])?;
            return Ok(None);
        } else if is("uadd.with.overflow") {
            let s = self.bin(LLVMAdd, a, arg(1));
            self.pair(t, s, self.icmp(Pred::LLVMIntULT, s, a))
        } else if is("usub.with.overflow") {
            let s = self.bin(LLVMSub, a, arg(1));
            self.pair(t, s, self.icmp(Pred::LLVMIntULT, a, arg(1)))
        } else if (is("sadd.sat") || is("ssub.sat")) && (bits == 16 || bits == 32) {
            // `add` and `sub` saturate with `ecfg` 4; the code generator
            // expands the call.
            let op = if is("sadd.sat") { "add" } else { "sub" };
            self.call(
                &format!("__carmel_{op}_sat{bits}"),
                at,
                &[at, at],
                &[a, arg(1)],
            )
        } else if is("sadd.with.overflow") || is("sadd.sat") {
            let s = self.bin(LLVMAdd, a, arg(1));
            let o = sign(self.bin(
                LLVMAnd,
                self.bin(LLVMXor, a, s),
                self.bin(LLVMXor, arg(1), s),
            ));
            if is("sadd.sat") {
                self.select(o, self.select(sign(a), smin(), smax()), s)
            } else {
                self.pair(t, s, o)
            }
        } else if is("ssub.with.overflow") || is("ssub.sat") {
            let s = self.bin(LLVMSub, a, arg(1));
            let o = sign(self.bin(
                LLVMAnd,
                self.bin(LLVMXor, a, arg(1)),
                self.bin(LLVMXor, a, s),
            ));
            if is("ssub.sat") {
                self.select(o, self.select(sign(a), smin(), smax()), s)
            } else {
                self.pair(t, s, o)
            }
        } else if is("umul.with.overflow") || is("smul.with.overflow") {
            let signed = is("smul.with.overflow");
            if bits > 32 {
                bail!("{name}");
            }
            let wide = self.bin(
                LLVMMul,
                self.resize(a, 2 * bits, signed),
                self.resize(arg(1), 2 * bits, signed),
            );
            let low = self.resize(wide, bits, false);
            let o = self.icmp(Pred::LLVMIntNE, self.resize(low, 2 * bits, signed), wide);
            self.pair(t, low, o)
        } else if is("uadd.sat") {
            // min(a, !b) + b, which `minu` makes without a branch.
            let not_b = self.bin(LLVMXor, arg(1), self.c(at, u64::MAX));
            let low = self.select(self.icmp(Pred::LLVMIntULT, a, not_b), a, not_b);
            self.bin(LLVMAdd, low, arg(1))
        } else if is("usub.sat") {
            // max(a, b) - b, with `maxu`.
            let high = self.select(self.icmp(Pred::LLVMIntUGT, a, arg(1)), a, arg(1));
            self.bin(LLVMSub, high, arg(1))
        } else if is("umax") || is("umin") || is("smax") || is("smin") {
            let p = match &stem[..4] {
                "umax" => Pred::LLVMIntUGT,
                "umin" => Pred::LLVMIntULT,
                "smax" => Pred::LLVMIntSGT,
                _ => Pred::LLVMIntSLT,
            };
            self.select(self.icmp(p, a, arg(1)), a, arg(1))
        } else if is("abs") {
            self.select(sign(a), self.bin(LLVMSub, zero(), a), a)
        } else if is("scmp") || is("ucmp") {
            let (gt, lt) = if is("scmp") {
                (Pred::LLVMIntSGT, Pred::LLVMIntSLT)
            } else {
                (Pred::LLVMIntUGT, Pred::LLVMIntULT)
            };
            let out = ir::int_bits(t);
            let g = self.resize(self.icmp(gt, a, arg(1)), out, false);
            let l = self.resize(self.icmp(lt, a, arg(1)), out, false);
            self.bin(LLVMSub, g, l)
        } else if is("fshl") || is("fshr") {
            if !bits.is_power_of_two() {
                bail!("{name}");
            }
            if ir::is_a(arg(2), LLVMIsAConstantInt) {
                // A constant count shifts each part once.
                let n = ir::const_zext(arg(2))? as u32 % bits;
                let (hi, lo) = (a, arg(1));
                return Ok(Some(match (n, is("fshl")) {
                    (0, true) => hi,
                    (0, false) => lo,
                    (n, true) => self.bin(
                        LLVMOr,
                        self.bin(LLVMShl, hi, self.c(at, n as u64)),
                        self.bin(LLVMLShr, lo, self.c(at, (bits - n) as u64)),
                    ),
                    (n, false) => self.bin(
                        LLVMOr,
                        self.bin(LLVMLShr, lo, self.c(at, n as u64)),
                        self.bin(LLVMShl, hi, self.c(at, (bits - n) as u64)),
                    ),
                }));
            }
            let n = self.bin(LLVMAnd, arg(2), self.c(at, (bits - 1) as u64));
            let rest = self.bin(LLVMSub, self.c(at, (bits - 1) as u64), n);
            let one = self.c(at, 1);
            if is("fshl") {
                let lo = self.bin(LLVMLShr, self.bin(LLVMLShr, arg(1), one), rest);
                self.bin(LLVMOr, self.bin(LLVMShl, a, n), lo)
            } else {
                let hi = self.bin(LLVMShl, self.bin(LLVMShl, a, one), rest);
                self.bin(LLVMOr, self.bin(LLVMLShr, arg(1), n), hi)
            }
        } else if is("bswap") {
            // Each byte moves by the distance to its mirror place.  The
            // shift of an outer byte across the whole value drops the
            // other bytes; an inner byte needs a mask.
            let mut acc = None;
            for from in (0..bits).step_by(8) {
                let to = bits - 8 - from;
                let byte = if from.abs_diff(to) == bits - 8 {
                    a
                } else {
                    self.bin(LLVMAnd, a, self.c(at, 0xff << from))
                };
                let moved = if to > from {
                    self.bin(LLVMShl, byte, self.c(at, (to - from) as u64))
                } else {
                    self.bin(LLVMLShr, byte, self.c(at, (from - to) as u64))
                };
                acc = Some(match acc {
                    Some(acc) => self.bin(LLVMOr, acc, moved),
                    None => moved,
                });
            }
            acc.unwrap_or(a)
        } else if is("ctpop") {
            let (r, _) = self.rt_sized("ctpop", &[a], false)?;
            self.resize(r, bits, false)
        } else if is("ctlz") {
            let (r, size) = self.rt_sized("ctlz", &[a], false)?;
            let r = self.bin(LLVMSub, r, self.c(ir::ty(r), (size - bits) as u64));
            self.resize(r, bits, false)
        } else if is("cttz") {
            // A set bit above the value makes zero count the value's width.
            let size = if bits <= 16 {
                16
            } else if bits <= 32 {
                32
            } else {
                64
            };
            let wide = self.resize(a, size, false);
            let wide = if size > bits {
                self.bin(LLVMOr, wide, self.c(self.int(size), 1u64 << bits))
            } else {
                wide
            };
            let (r, _) = self.rt_sized("cttz", &[wide], false)?;
            self.resize(r, bits, false)
        } else if is("bitreverse") {
            let (r, size) = self.rt_sized("bitreverse", &[a], false)?;
            let r = self.bin(LLVMLShr, r, self.c(ir::ty(r), (size - bits) as u64));
            self.resize(r, bits, false)
        } else if is("expect")
            || is("ssa.copy")
            || is("launder.invariant.group")
            || is("strip.invariant.group")
            || is("threadlocal.address")
            || is("expect.with.probability")
        {
            a
        } else if is("is.constant") {
            self.c(t, 0)
        } else if is("ptrmask") {
            let keeps_bit_0 = is_const_int(arg(1)) && ir::const_zext(arg(1))? & 1 == 1;
            if !keeps_bit_0 && !self.low(a) {
                bail!(
                    "a mask of a pointer's byte address, which only data words below 0x8000 \
                     have, and the address may lie above \
                     (docs/src/content/docs/dev-guide/carmel-cc.md, \"High addresses\")"
                );
            }
            unsafe {
                let i = LLVMBuildPtrToInt(self.b, a, ir::ty(arg(1)), E);
                LLVMBuildIntToPtr(self.b, self.bin(LLVMAnd, i, arg(1)), t, E)
            }
        } else if [
            "lifetime",
            "assume",
            "dbg",
            "experimental.noalias.scope.decl",
            "donothing",
            "prefetch",
            "invariant",
            "sideeffect",
            "var.annotation",
        ]
        .iter()
        .any(|p| is(p))
        {
            return Ok(None);
        } else {
            bail!("unsupported intrinsic {name}");
        };
        Ok(Some(v))
    }

    /// Return the replacement for an instruction: None to keep it,
    /// Some(None) to delete it, and Some(Some(v)) to replace its uses.
    fn rewrite(&self, inst: Val) -> Result<Option<Option<Val>>> {
        use Opc::*;
        let op = ir::opcode(inst);
        let t = ir::ty(inst);
        let bits = if ir::kind(t) == ir::Kind::LLVMIntegerTypeKind {
            ir::int_bits(t)
        } else {
            0
        };
        let (a, b) = (
            ir::operand(inst, 0),
            if ir::num_operands(inst) > 1 {
                ir::operand(inst, 1)
            } else {
                std::ptr::null_mut()
            },
        );
        Ok(match op {
            LLVMUDiv | LLVMSDiv | LLVMURem | LLVMSRem => {
                let (stem, signed) = match op {
                    LLVMUDiv => ("udiv", false),
                    LLVMSDiv => ("sdiv", true),
                    LLVMURem => ("urem", false),
                    _ => ("srem", true),
                };
                let (r, _) = self.rt_sized(stem, &[a, b], signed)?;
                Some(Some(self.resize(r, bits, false)))
            }
            LLVMMul if bits > 32 => {
                let (r, _) = self.rt_sized("mul", &[a, b], false)?;
                Some(Some(self.resize(r, bits, false)))
            }
            LLVMShl | LLVMLShr | LLVMAShr if bits > 32 && !is_const_int(b) => {
                if bits != 64 {
                    bail!("variable shift of i{bits}");
                }
                let stem = match op {
                    LLVMShl => "shl",
                    LLVMLShr => "lshr",
                    _ => "ashr",
                };
                Some(Some(self.rt(
                    &format!("__carmel_{stem}64"),
                    &[a, self.resize(b, 16, false)],
                )?))
            }
            LLVMGetElementPtr => self.word_index(inst).map(Some),
            LLVMLoad | LLVMStore => return self.memory(inst),
            LLVMCall => {
                let callee = unsafe { LLVMGetCalledValue(inst) };
                let name = ir::name(callee);
                if unsafe { LLVMIsAFunction(callee).is_null() } || !name.starts_with("llvm.") {
                    return Ok(None);
                }
                if ["llvm.trap", "llvm.debugtrap", "llvm.ubsantrap"].contains(&name.as_str()) {
                    return Ok(None);
                }
                Some(self.intrinsic(inst, &name)?)
            }
            _ => None,
        })
    }
}

/// Whether an integer is even on every path: an even constant, a shift
/// left, a product or a mask with an even factor, a sum of even values, or
/// a choice among such.  A phi under way counts as even, which holds by
/// induction when the other values are even.
fn even(v: Val, under_way: &mut HashSet<Val>, depth: u32) -> bool {
    use Opc::*;
    if is_const_int(v) {
        return unsafe { LLVMConstIntGetZExtValue(v) } % 2 == 0;
    }
    if depth == 0 || !ir::is_a(v, LLVMIsAInstruction) {
        return false;
    }
    if under_way.contains(&v) {
        return true;
    }
    under_way.insert(v);
    let mut op = |i: u32| even(ir::operand(v, i), under_way, depth - 1);
    let known = match ir::opcode(v) {
        LLVMShl => {
            let k = ir::operand(v, 1);
            (is_const_int(k) && unsafe { LLVMConstIntGetZExtValue(k) } >= 1) || op(0)
        }
        LLVMMul | LLVMAnd => op(0) || op(1),
        LLVMAdd | LLVMSub | LLVMOr | LLVMXor => op(0) && op(1),
        LLVMZExt | LLVMSExt | LLVMTrunc | LLVMFreeze => op(0),
        LLVMSelect => op(1) && op(2),
        LLVMPHI => (0..ir::num_operands(v)).all(&mut op),
        _ => false,
    };
    under_way.remove(&v);
    known
}

/// Whether every word that `p` reaches lies below data address 0x8000:
/// the stack, the globals, or a constant address, and parts of them,
/// also as the argument of a function inside the program that every
/// caller passes so.  `low_global` tells for a global, and `root`
/// whether code outside the program calls a function.
pub fn low(p: Val, low_global: &dyn Fn(Val) -> bool, root: &dyn Fn(Val) -> bool) -> bool {
    low_within(p, 8, &mut HashSet::new(), low_global, root)
}

/// `low` within `depth` steps; a phi under way counts as low, which holds
/// by induction when the other values are low.
fn low_within(
    p: Val,
    depth: u32,
    under_way: &mut HashSet<Val>,
    low_global: &dyn Fn(Val) -> bool,
    root: &dyn Fn(Val) -> bool,
) -> bool {
    let low = |v, under_way: &mut HashSet<Val>| {
        depth > 0 && low_within(v, depth - 1, under_way, low_global, root)
    };
    unsafe {
        if !LLVMIsAArgument(p).is_null() {
            let f = LLVMGetParamParent(p);
            let i = ir::params(f).iter().position(|a| *a == p).unwrap() as u32;
            let local = !root(f);
            // The calls, also through aliases of the function.
            let mut calls = Vec::new();
            let mut names = vec![f];
            while let Some(g) = names.pop() {
                for u in ir::users(g) {
                    if !LLVMIsAGlobalAlias(u).is_null() {
                        names.push(u);
                    } else if !LLVMIsACallInst(u).is_null() && LLVMGetCalledValue(u) == g {
                        calls.push(u);
                    } else {
                        return false;
                    }
                }
            }
            return local
                && !calls.is_empty()
                && calls.iter().all(|c| low(ir::operand(*c, i), under_way));
        }
        if !LLVMIsAAllocaInst(p).is_null() {
            return true;
        }
        if !LLVMIsAGlobalVariable(p).is_null() {
            return low_global(p);
        }
        let gep = !LLVMIsAGetElementPtrInst(p).is_null()
            || (!LLVMIsAConstantExpr(p).is_null()
                && LLVMGetConstOpcode(p) == Opc::LLVMGetElementPtr);
        if gep && LLVMIsInBounds(p) != 0 {
            return low(ir::operand(p, 0), under_way);
        }
        if !LLVMIsACallInst(p).is_null() && ir::name(LLVMGetCalledValue(p)) == "__carmel_ptr" {
            let a = ir::operand(p, 0);
            return is_const_int(a) && LLVMConstIntGetZExtValue(a) < 0x8000;
        }
        if !LLVMIsASelectInst(p).is_null() {
            return low(ir::operand(p, 1), under_way) && low(ir::operand(p, 2), under_way);
        }
        if !LLVMIsAPHINode(p).is_null() {
            if under_way.contains(&p) {
                return true;
            }
            under_way.insert(p);
            let all = ir::incoming(p).into_iter().all(|(v, _)| low(v, under_way));
            under_way.remove(&p);
            return all;
        }
        false
    }
}

/// The name of the function that `v` calls directly.
fn callee(v: Val) -> Option<String> {
    unsafe {
        if !ir::is_a(v, LLVMIsACallInst) {
            return None;
        }
        let f = LLVMGetCalledValue(v);
        ir::is_a(f, LLVMIsAFunction).then(|| ir::name(f))
    }
}

/// The 16-bit funnel shift `(a << k) | (b >> (16 - k))` as `(a, b, k)`.
fn funnel(v: Val) -> Option<(Val, Val, u64)> {
    let left = match callee(v)?.as_str() {
        "llvm.fshl.i16" => true,
        "llvm.fshr.i16" => false,
        _ => return None,
    };
    let k = ir::operand(v, 2);
    if !is_const_int(k) {
        return None;
    }
    let k = unsafe { LLVMConstIntGetZExtValue(k) } % 16;
    let k = if left { k } else { (16 - k) % 16 };
    Some((ir::operand(v, 0), ir::operand(v, 1), k))
}

/// The rotate of `at`, `(x << 1) | (b >> 15)`, as `x` and `b`: the word
/// address is bit 15 of `b` and bits 14..0 of `x`.  Where `at` passed the
/// word twice, the optimizer may have replaced `b` with a constant of the
/// same bit 15, and `x` with a value whose bit 15 differs.
fn at_word(v: Val) -> Option<(Val, Val)> {
    let (x, b, k) = funnel(v)?;
    (k == 1 && (b == x || is_const_int(b))).then_some((x, b))
}

/// Is `v` a byte address that `at` made, or a choice among such and
/// constants?
fn at_made(v: Val, seen: &mut HashMap<Val, bool>) -> bool {
    use Opc::*;
    if is_const_int(v) || at_word(v).is_some() {
        return true;
    }
    if !ir::is_a(v, LLVMIsAInstruction) {
        return false;
    }
    if let Some(known) = seen.get(&v) {
        return *known;
    }
    seen.insert(v, true);
    let known = match ir::opcode(v) {
        LLVMPHI => ir::incoming(v).into_iter().all(|(a, _)| at_made(a, seen)),
        LLVMSelect => at_made(ir::operand(v, 1), seen) && at_made(ir::operand(v, 2), seen),
        _ => false,
    };
    seen.insert(v, known);
    known
}

/// The pointer for `v`, which `at_made` accepts, converted where `at`
/// made the value.  `made` holds the pointers so far, and `old` collects
/// the instructions that may have no use afterwards.
fn at_pointer(lz: &Lz, v: Val, pt: Ty, made: &mut HashMap<Val, Val>, old: &mut Vec<Val>) -> Val {
    use Opc::*;
    unsafe {
        if is_const_int(v) {
            return LLVMConstIntToPtr(v, pt);
        }
        if let Some(p) = made.get(&v) {
            return *p;
        }
        let p = if let Some((x, b)) = at_word(v) {
            old.push(v);
            LLVMPositionBuilderBefore(lz.b, LLVMGetNextInstruction(v));
            let i16t = lz.int(16);
            let x = if b == x {
                x
            } else if LLVMConstIntGetZExtValue(b) & 0x8000 != 0 {
                lz.bin(LLVMOr, x, lz.c(i16t, 0x8000))
            } else {
                lz.bin(LLVMAnd, x, lz.c(i16t, 0x7fff))
            };
            lz.call("__carmel_ptr", pt, &[i16t], &[x])
        } else if ir::opcode(v) == LLVMPHI {
            old.push(v);
            LLVMPositionBuilderBefore(lz.b, v);
            let phi = LLVMBuildPhi(lz.b, pt, E);
            made.insert(v, phi);
            for (a, from) in ir::incoming(v) {
                let mut a = at_pointer(lz, a, pt, made, old);
                let mut from = from;
                LLVMAddIncoming(phi, &mut a, &mut from, 1);
            }
            phi
        } else {
            old.push(v);
            let a = at_pointer(lz, ir::operand(v, 1), pt, made, old);
            let b = at_pointer(lz, ir::operand(v, 2), pt, made, old);
            LLVMPositionBuilderBefore(lz.b, v);
            LLVMBuildSelect(lz.b, ir::operand(v, 0), a, b, E)
        };
        made.insert(v, p);
        p
    }
}

/// Is `v` a byte address by construction: a pointer as an integer, a
/// number from a stack slot, or arithmetic on one of these?  `seen` holds
/// the answers so far, and `true` for a value under way, which a loop of
/// phis reaches again.
fn byte_address(v: Val, seen: &mut HashMap<Val, bool>) -> bool {
    use Opc::*;
    unsafe {
        if ir::is_a(v, LLVMIsAConstantExpr) {
            return matches!(LLVMGetConstOpcode(v), LLVMPtrToInt | LLVMPtrToAddr);
        }
        if !ir::is_a(v, LLVMIsAInstruction) {
            return false;
        }
        if let Some(known) = seen.get(&v) {
            return *known;
        }
        seen.insert(v, true);
        let mut by = |i: u32| byte_address(ir::operand(v, i), seen);
        let known = match ir::opcode(v) {
            LLVMPtrToInt | LLVMPtrToAddr => true,
            _ if at_word(v).is_some() => true,
            // A word index doubled, which is how the optimizer leaves `at`
            // of a word below 0x8000; above, doubling loses bit 15.
            LLVMShl => {
                let k = ir::operand(v, 1);
                is_const_int(k) && LLVMConstIntGetZExtValue(k) == 1 && LLVMGetNUW(v) != 0
            }
            LLVMLoad => {
                let mut p = ir::operand(v, 0);
                while ir::is_a(p, LLVMIsAGetElementPtrInst) {
                    p = ir::operand(p, 0);
                }
                ir::is_a(p, LLVMIsAAllocaInst)
            }
            LLVMAdd | LLVMOr | LLVMXor | LLVMAnd => by(0) || by(1),
            LLVMSub | LLVMZExt | LLVMSExt | LLVMTrunc => by(0),
            LLVMSelect => {
                let arm = |i: u32, seen: &mut HashMap<Val, bool>| {
                    let a = ir::operand(v, i);
                    is_const_int(a) || byte_address(a, seen)
                };
                arm(1, seen) && arm(2, seen)
            }
            LLVMPHI => ir::incoming(v)
                .into_iter()
                .all(|(a, _)| is_const_int(a) || byte_address(a, seen)),
            _ => false,
        };
        seen.insert(v, known);
        known
    }
}

/// A pointer in data memory is a word address, but LLVM converts between
/// a pointer and an integer as if memory held the byte address.  `at` and
/// `addr` put a rotate by one around the conversion, which becomes a copy
/// here, or a pointer load or store of the word.  Since LLVM turns a
/// pointer load of a word that the code stored as an integer into the
/// conversion of that integer, another conversion of an integer that is
/// not a byte address by construction is refused.
fn pointer_words(lz: &Lz, f: Val) -> Result<()> {
    use Opc::*;
    unsafe {
        let all = || -> Vec<Val> {
            ir::blocks(f)
                .into_iter()
                .flat_map(ir::instructions)
                .collect()
        };
        let i16t = lz.int(16);
        let erase = |v: Val| {
            if ir::is_a(v, LLVMIsAInstruction) && ir::users(v).is_empty() {
                ir::erase(v);
            }
        };
        let casts: Vec<Val> = all()
            .into_iter()
            .filter(|v| ir::opcode(*v) == LLVMIntToPtr)
            .collect();
        let (mut seen, mut made, mut old) = (HashMap::new(), HashMap::new(), Vec::new());
        for v in casts {
            if at_made(ir::operand(v, 0), &mut seen) {
                let p = at_pointer(lz, ir::operand(v, 0), ir::ty(v), &mut made, &mut old);
                LLVMReplaceAllUsesWith(v, p);
                ir::erase(v);
            }
        }
        loop {
            let before = old.len();
            old.retain(|v| {
                let dead = ir::users(*v).is_empty();
                if dead {
                    ir::erase(*v);
                }
                !dead
            });
            if old.len() < before {
                continue;
            }
            // Phis that only phis of the group use, around a loop.
            let mut group: HashSet<Val> = old
                .iter()
                .copied()
                .filter(|v| ir::opcode(*v) == LLVMPHI)
                .collect();
            loop {
                let kept: HashSet<Val> = group
                    .iter()
                    .copied()
                    .filter(|v| ir::users(*v).iter().all(|u| group.contains(u)))
                    .collect();
                if kept.len() == group.len() {
                    break;
                }
                group = kept;
            }
            if group.is_empty() {
                break;
            }
            for v in &group {
                LLVMReplaceAllUsesWith(*v, LLVMGetUndef(ir::ty(*v)));
            }
            for v in &group {
                ir::erase(*v);
            }
            old.retain(|v| !group.contains(v));
        }
        // `addr`: bit 15 comes from bit 0 of `a`, likewise.
        let shifts: Vec<(Val, Val, Val)> = all()
            .into_iter()
            .filter_map(|v| {
                let (a, i, k) = funnel(v)?;
                let cast = ir::is_a(i, LLVMIsAInstruction)
                    && matches!(ir::opcode(i), LLVMPtrToInt | LLVMPtrToAddr);
                (k == 15 && cast && (a == i || is_const_int(a))).then(|| (v, i, ir::operand(i, 0)))
            })
            .collect();
        for (v, i, p) in shifts {
            LLVMPositionBuilderBefore(lz.b, v);
            let n = lz.call("__carmel_addr", i16t, &[ir::ty(p)], &[p]);
            LLVMReplaceAllUsesWith(v, n);
            ir::erase(v);
            erase(i);
        }
        // A word that only the conversion reads, or writes, moves as a
        // pointer.
        let calls: Vec<(Val, String)> = all()
            .into_iter()
            .filter_map(|v| Some((v, callee(v)?)))
            .collect();
        for (v, name) in calls {
            if !name.starts_with("__carmel_") {
                continue;
            }
            let x = ir::operand(v, 0);
            if name == "__carmel_ptr"
                && ir::is_a(x, LLVMIsALoadInst)
                && ir::users(x).iter().all(|u| *u == v)
            {
                LLVMPositionBuilderBefore(lz.b, x);
                let n = LLVMBuildLoad2(lz.b, ir::ty(v), ir::operand(x, 0), E);
                LLVMSetAlignment(n, ir::alignment(x));
                LLVMSetVolatile(n, LLVMGetVolatile(x));
                // The word holds a word address.
                ir::set_result_align(n, 2);
                LLVMReplaceAllUsesWith(v, n);
                ir::erase(v);
                ir::erase(x);
            } else if name == "__carmel_addr"
                && ir::users(v)
                    .iter()
                    .all(|s| ir::opcode(*s) == LLVMStore && ir::operand(*s, 0) == v)
            {
                for s in ir::users(v) {
                    LLVMPositionBuilderBefore(lz.b, s);
                    let n = LLVMBuildStore(lz.b, x, ir::operand(s, 1));
                    LLVMSetAlignment(n, ir::alignment(s));
                    LLVMSetVolatile(n, LLVMGetVolatile(s));
                    ir::erase(s);
                }
                ir::erase(v);
            }
        }
        let mut seen = HashMap::new();
        for v in all() {
            if ir::opcode(v) != LLVMIntToPtr {
                continue;
            }
            // A code pointer that calls take.
            let callee_only = ir::users(v).iter().all(|u| {
                ir::opcode(*u) == LLVMCall
                    && LLVMGetCalledValue(*u) == v
                    && (0..LLVMGetNumArgOperands(*u)).all(|i| ir::operand(*u, i) != v)
            });
            if !callee_only && !byte_address(ir::operand(v, 0), &mut seen) {
                bail!(
                    "an integer that may be a word address becomes a pointer: a pointer that \
                     data memory holds is a word, which code converts with `__carmel_ptr` or \
                     `at` (docs/src/content/docs/dev-guide/carmel-cc.md, \"Memory model\")"
                );
            }
        }
        Ok(())
    }
}

pub fn legalize(
    m: &Module,
    f: Val,
    low_data: bool,
    low_global: &dyn Fn(Val) -> bool,
    root: &dyn Fn(Val) -> bool,
) -> Result<()> {
    ir::forget_halves();
    unsafe {
        let lz = Lz {
            m,
            b: LLVMCreateBuilderInContext(m.ctx),
            low_data,
            low_global,
            root,
        };
        pointer_words(&lz, f).map_err(|e| anyhow!("{e} in {}", ir::name(f)))?;
        loop {
            let mut changed = false;
            for block in ir::blocks(f) {
                for inst in ir::instructions(block) {
                    LLVMPositionBuilderBefore(lz.b, inst);
                    let Some(new) = lz
                        .rewrite(inst)
                        .map_err(|e| anyhow!("{e} in {}", ir::show(inst)))?
                    else {
                        continue;
                    };
                    if let Some(v) = new {
                        // The 16-bit range of a result outlives the call.
                        if let Some(signed) = ir::half(inst) {
                            ir::mark_half(v, signed);
                        }
                        LLVMReplaceAllUsesWith(inst, v);
                    }
                    ir::erase(inst);
                    changed = true;
                }
            }
            if !changed {
                break;
            }
        }
        LLVMDisposeBuilder(lz.b);
        walk_pointers(m, f);
        Ok(())
    }
}

/// Give the words `base[i]` of a loop of one block over `i` pointers that
/// step with the loop, so that the accesses need no index register.
fn walk_pointers(m: &Module, f: Val) {
    unsafe {
        let b = LLVMCreateBuilderInContext(m.ctx);
        let i16t = m.int_ty(16);
        let inside = |v: Val, block| {
            !LLVMIsAInstruction(v).is_null() && LLVMGetInstructionParent(v) == block
        };
        let constant =
            |v: Val| (!LLVMIsAConstantInt(v).is_null()).then(|| LLVMConstIntGetSExtValue(v));
        for block in ir::blocks(f) {
            let term = LLVMGetBasicBlockTerminator(block);
            if term.is_null() || !ir::successors(term).contains(&block) {
                continue;
            }
            let insts = ir::instructions(block);
            for &phi in insts.iter().take_while(|i| ir::opcode(**i) == Opc::LLVMPHI) {
                let incoming = ir::incoming(phi);
                if ir::kind(ir::ty(phi)) != ir::Kind::LLVMIntegerTypeKind
                    || ir::int_bits(ir::ty(phi)) != 16
                    || incoming.len() != 2
                {
                    continue;
                }
                let Some(&(step, _)) = incoming.iter().find(|(_, from)| *from == block) else {
                    continue;
                };
                let Some(&(first, before)) = incoming.iter().find(|(_, from)| *from != block)
                else {
                    continue;
                };
                if !inside(step, block)
                    || ir::opcode(step) != Opc::LLVMAdd
                    || ir::operand(step, 0) != phi
                    || constant(ir::operand(step, 1)) != Some(1)
                {
                    continue;
                }
                // The addresses, each with the constant offset of its one
                // user where that user is an address, too.
                let mut found = Vec::new();
                for &gep in &insts {
                    if ir::opcode(gep) != Opc::LLVMGetElementPtr
                        || ir::num_operands(gep) != 2
                        || ir::operand(gep, 1) != phi
                        || m.alloc_size(LLVMGetGEPSourceElementType(gep)) != 2
                        || inside(ir::operand(gep, 0), block)
                    {
                        continue;
                    }
                    let offset = match ir::users(gep).as_slice() {
                        [u] if inside(*u, block)
                            && ir::opcode(*u) == Opc::LLVMGetElementPtr
                            && ir::num_operands(*u) == 2
                            && ir::operand(*u, 0) == gep
                            && constant(ir::operand(*u, 1)).is_some() =>
                        {
                            Some(*u)
                        }
                        _ => None,
                    };
                    found.push((gep, offset));
                }
                // Each pointer takes a pointer register.
                if found.is_empty() || found.len() > 3 {
                    continue;
                }
                for (gep, offset) in found {
                    let words = LLVMGetGEPSourceElementType(gep);
                    LLVMPositionBuilderBefore(b, LLVMGetBasicBlockTerminator(before));
                    let mut start = ir::operand(gep, 0);
                    if constant(first) != Some(0) {
                        let mut idx = [first];
                        start = LLVMBuildGEP2(b, words, start, idx.as_mut_ptr(), 1, E);
                    }
                    if let Some(u) = offset {
                        let mut idx = [ir::operand(u, 1)];
                        let t = LLVMGetGEPSourceElementType(u);
                        start = LLVMBuildGEP2(b, t, start, idx.as_mut_ptr(), 1, E);
                    }
                    LLVMPositionBuilderBefore(b, phi);
                    let p = LLVMBuildPhi(b, ir::ty(gep), E);
                    LLVMPositionBuilderBefore(b, term);
                    let mut one = [LLVMConstInt(i16t, 1, 0)];
                    let next = LLVMBuildGEP2(b, words, p, one.as_mut_ptr(), 1, E);
                    let mut values = [start, next];
                    let mut blocks = [before, block];
                    LLVMAddIncoming(p, values.as_mut_ptr(), blocks.as_mut_ptr(), 2);
                    let old = offset.unwrap_or(gep);
                    LLVMReplaceAllUsesWith(old, p);
                    ir::erase(old);
                    if offset.is_some() {
                        ir::erase(gep);
                    }
                }
            }
        }
        LLVMDisposeBuilder(b);
    }
}
