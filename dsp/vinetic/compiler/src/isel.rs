//! Lower LLVM IR to machine instructions over virtual registers.
//!
//! A value of up to 16 bits lives in an accumulator half, zero-extended;
//! a pointer in a pointer register; a value of up to 32 bits in an
//! accumulator, with the bits above the value zero and the guard byte
//! unspecified; a wider value in frame words.

use crate::bind::{Binding, Place};
use crate::emit::{self, Item, Unit};
use crate::ir::{self, Block, Kind, Module, Opc, Pred, Ty, Val, is_a};
use crate::kernel;
use crate::legalize;
use crate::mir::{
    Base, CLOBBERED, Class, Func, Ins, Mem, Op, PRESERVED, Reg, UNITS, invert, reg_text, regs_of,
    unit_set, units,
};
use crate::regalloc;
use anyhow::{Context, Result, anyhow, bail};
use llvm_sys::core::*;
use std::collections::{HashMap, HashSet};

pub const TRAP: &str = "__trap";

/// One scalar of a flattened value.
#[derive(Clone, Copy, Debug)]
struct Scalar {
    bits: u32,
    ptr: bool,
}

impl Scalar {
    fn words(&self) -> i32 {
        self.bits.div_ceil(16) as i32
    }
}

#[derive(Clone, Debug)]
enum Src {
    Reg(Reg),
    /// Frame words.
    Wide(u32),
    Const(u128),
    Lab(String),
    /// A load that its user reads from memory.
    Mem(Mem),
}

#[derive(Clone, Debug)]
struct Piece {
    s: Scalar,
    src: Src,
}

/// Where the calling convention puts a scalar.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Loc {
    Al(u8),
    Ah(u8),
    A(u8),
    /// Low half in a0, high half in a1.
    A01,
    R(u8),
    Rn(u8),
    /// The flags on return: 1 when the condition holds, else 0.
    Cond(&'static str),
    /// Word index among the stack arguments.
    Stack(i32),
}

fn loc_of(reg: Reg) -> Loc {
    match reg {
        Reg::Al(n) => Loc::Al(n),
        Reg::Ah(n) => Loc::Ah(n),
        Reg::A(n) => Loc::A(n),
        Reg::R(n) => Loc::R(n),
        Reg::Rn(n) => Loc::Rn(n),
        Reg::V(_) => unreachable!(),
    }
}

/// The registers of a function's arguments and results.
struct Conv {
    args: Vec<Loc>,
    /// Words of stack arguments.
    stack: i32,
    rets: Vec<Loc>,
    /// Registers that a call of the function changes.
    defs: Vec<Reg>,
    /// A binding names the registers.
    bound: bool,
}

const PTR_REGS: [u8; 4] = [0, 4, 1, 5];

/// The mask ROM's parameter rule: 16-bit values in a0l, a0h, a1l, a1h, a2l,
/// a2h; 32-bit values in a0, a1, a2; data pointers in r0, r4, r1, r5; the
/// others on the stack.
fn assign(scalars: &[Scalar], ret: bool) -> (Vec<Loc>, i32) {
    let mut half = [[false; 2]; 3];
    let mut ptrs = 0;
    let mut stack = 0;
    let mut out = Vec::new();
    for s in scalars {
        let loc = if s.ptr && ptrs < PTR_REGS.len() {
            ptrs += 1;
            Some(Loc::R(PTR_REGS[ptrs - 1]))
        } else if s.bits <= 16 {
            (0..6).find(|i| !half[i / 2][i % 2]).map(|i| {
                half[i / 2][i % 2] = true;
                if i % 2 == 0 {
                    Loc::Al(i as u8 / 2)
                } else {
                    Loc::Ah(i as u8 / 2)
                }
            })
        } else if s.bits <= 32 {
            (0..3).find(|i| !half[*i][0] && !half[*i][1]).map(|i| {
                half[i] = [true; 2];
                Loc::A(i as u8)
            })
        } else if ret && scalars.len() == 1 && s.bits <= 64 {
            Some(Loc::A01)
        } else {
            None
        };
        out.push(loc.unwrap_or_else(|| {
            stack += s.words();
            Loc::Stack(stack - s.words())
        }));
    }
    (out, stack)
}

pub enum DataWord {
    Lit(u16),
    /// A code label's address.
    Lab(String),
}

pub struct Options {
    pub data_base: u32,
    pub low_data: bool,
    pub defines: HashMap<String, u32>,
    pub bindings: HashMap<String, Binding>,
    pub dump: bool,
}

pub struct Compiler<'a> {
    m: &'a Module,
    opts: Options,
    pub units: Vec<Unit>,
    fn_labels: HashMap<Val, String>,
    used_labels: HashSet<String>,
    /// Functions that are compiled whatever the options define.
    roots: HashSet<Val>,
    queue: Vec<Val>,
    global_addr: HashMap<Val, u32>,
    pending_globals: Vec<Val>,
    pub global_names: Vec<(String, u32)>,
    pub data: Vec<DataWord>,
    /// The CLIW definitions that the compiled loops reference.
    pub cliw: std::collections::BTreeMap<kernel::Def, u128>,
}

/// The state of one function's selection.
struct Fx {
    f: Func,
    vals: HashMap<Val, Vec<Src>>,
    alloca: HashMap<Val, u32>,
    labels: HashMap<Block, String>,
    depth: HashMap<Block, u32>,
    /// Compares that a branch or a select absorbs, with the absorber.
    fused: HashMap<Val, Val>,
    /// Compares that each of several branches and selects makes again in
    /// place of a value.
    recompare: HashSet<Val>,
    /// Tests of one bit that a fused compare absorbs.
    bittest: HashSet<Val>,
    /// Address computations that their loads and stores absorb.
    folded: HashSet<Val>,
    /// Loads that their users read from memory.
    lazy: HashSet<Val>,
    /// Addresses `base + index` that their loads and stores form with an
    /// index register; the value's register holds the index in words.
    indexed: HashSet<Val>,
    /// Addresses `base + constant` that each user computes again.
    again: HashSet<Val>,
    /// Stores of an operation on the word that the store writes: the
    /// operation and its other operand.
    in_place: HashMap<Val, (Val, Val)>,
    /// Instructions that another instruction's code covers.
    covered: HashSet<Val>,
    /// `(x >> k) & mask` of 16 bits: the source `x` and the control word
    /// of the `extractz` that computes the field.
    fields: HashMap<Val, (Val, i64)>,
    /// Truncations to 16 bits of a clamp to the 16-bit range, and the
    /// clamped value, which `lim` saturates.
    clamps: HashMap<Val, Val>,
    /// Blocks that loop to themselves under `bkrep`: the count on entry,
    /// and the labels of the body and of the word behind the body.
    loops: HashMap<Block, (Val, String, String)>,
    /// `a | b` that `insert` computes: `a`, the source, the right shift
    /// of the source, and the control word.
    inserts: HashMap<Val, (Val, Val, i64, i64)>,
    /// Stores of a wide load that no other instruction reads: the words
    /// go from memory to memory through accumulators.
    moved: HashMap<Val, Val>,
    /// Constants that registers hold in the current block.
    consts: HashMap<(Class, i64), Reg>,
    /// The pointer register of an indexed access by base and index, so
    /// that a later access with both takes the register again.
    bases: HashMap<(Val, Reg), Reg>,
    /// 32-bit values known to be sign-extended into the guard byte.
    sx: HashSet<Val>,
    /// Phi moves for the taken side of conditional branches: label,
    /// predecessor, and successor.
    stubs: Vec<(String, Block, Block)>,
    /// Callers outside the module may leave upper bits of small
    /// arguments set.
    external: bool,
    /// Where the function's results go.
    rets: Vec<Loc>,
    /// The number of copies so far.
    copies: u32,
    /// The frame slot and the words of a result that the IR returns
    /// through a pointer and the binding in registers.
    memory: Option<(u32, Vec<Scalar>)>,
    now: u32,
}

/// A 32-bit add of 1 or of -1, which `inc rmw1` and `dec rmw1` make in
/// memory; the form that names the word twice leaves a 32-bit word as it
/// was on the chip.
fn step32(b: Val) -> bool {
    ir::int_bits(ir::ty(b)) == 32
        && ir::opcode(b) == Opc::LLVMAdd
        && matches!(ir::const_zext(ir::operand(b, 1)), Ok(1 | 0xffff_ffff))
}

/// The three flags and the table of `loadce` for the negation of a
/// branch condition (docs/src/content/docs/dev-guide/carmel-semantics.md,
/// "Conditions" and "Conditional execution"): bit `A << 2 | B << 1 | C` of
/// the table is the flag's value.
pub fn not_table(cond: &str) -> Option<(&'static str, &'static str, &'static str, i64)> {
    let (flags, holds) = match cond {
        "eq1" => (("Z1", "V1", "V1"), 0xf0),
        "neq1" => (("Z1", "V1", "V1"), 0x0f),
        // m != v, with v in B and C.
        "lt1" => (("M1", "V1", "V1"), 0x18),
        "ge1" => (("M1", "V1", "V1"), 0x81),
        // z, or m != v.
        "le1" => (("Z1", "M1", "V1"), 0xf6),
        "gt1" => (("Z1", "M1", "V1"), 0x09),
        "lt1u" => (("C1", "V1", "V1"), 0x0f),
        "ge1u" => (("C1", "V1", "V1"), 0xf0),
        // Not c, or z.
        "le1u" => (("C1", "Z1", "V1"), 0xcf),
        "gt1u" => (("C1", "Z1", "V1"), 0x30),
        _ => return None,
    };
    Some((flags.0, flags.1, flags.2, !holds & 0xff))
}

/// Whether the assembler reads a name as a label, not as a register or
/// another word of its grammar.
fn reads_as_label(name: &str) -> bool {
    let symbols = |n: &str| (n == name).then_some(0x1234);
    [
        ("goto.48 ", ",#0"),
        ("gotoc.48 eq1,", ",#0"),
        ("move.48 a0l,", ""),
    ]
    .iter()
    .all(|(before, after)| {
        let by = |operand: &str| carmel::encode(&format!("{before}{operand}{after}"), 0, &symbols);
        by(name).is_some() && by(name) == by("0x1234")
    })
}

/// A function's name as an assembly label.  A label that ends like a
/// block's label, or that the assembler reads as something else, gets
/// another ending.
fn sanitize(name: &str) -> String {
    let mut label: String = name
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .collect();
    if label.starts_with(|c: char| c.is_ascii_digit()) {
        label.insert(0, '_');
    }
    let stem = label.trim_end_matches(|c: char| c.is_ascii_digit());
    if stem.len() < label.len() && (stem.ends_with("_b") || stem.ends_with("_l"))
        || !reads_as_label(&label)
    {
        label.push('_');
    }
    label
}

/// A factor of a product as a 16-bit operand: the value that holds the
/// operand, whether the operand is signed, and the left shift of `value`
/// that gives the factor, as in `(x << 1) * y`.
fn factor(v: Val) -> Option<(Val, bool, u64)> {
    if let Some(signed) = ir::half(v) {
        return Some((v, signed, 0));
    }
    if !is_a(v, LLVMIsAInstruction) || ir::opcode(v) != Opc::LLVMShl {
        return None;
    }
    let (h, k) = (ir::operand(v, 0), ir::operand(v, 1));
    if !is_a(k, LLVMIsAConstantInt) {
        return None;
    }
    let k = ir::const_zext(k).ok()?;
    let signed = ir::half(h)?;
    (k < 16).then_some((h, signed, k))
}

fn mask(bits: u32) -> u128 {
    if bits >= 128 {
        u128::MAX
    } else {
        (1 << bits) - 1
    }
}

fn himm(v: u128) -> Op {
    Op::Imm((v & 0xffff) as i64)
}

/// A constant of up to 32 bits as the accumulator holds it.
fn signed32(v: u128, bits: u32) -> i64 {
    let v = (v & mask(bits)) as i64;
    if bits == 32 && v >> 31 & 1 == 1 {
        v - (1 << 32)
    } else {
        v
    }
}

fn rotl(v: u128) -> u128 {
    let v = v & 0xffff;
    (v << 1 | v >> 15) & 0xffff
}

fn rotr(v: u128) -> u128 {
    let v = v & 0xffff;
    (v >> 1 | v << 15) & 0xffff
}

/// A word for a sign-extending move into an accumulator.
fn signed_word(op: Op) -> Op {
    match op {
        Op::Imm(v) => Op::Imm(v as i16 as i64),
        op => op,
    }
}

fn r(reg: Reg) -> Op {
    Op::R(reg)
}

impl Fx {
    fn push(&mut self, ins: Ins) {
        self.f.blocks.last_mut().unwrap().ins.push(ins);
    }

    fn tmp(&mut self, op: &Op, wide: bool) -> Reg {
        let class = match op {
            Op::M(m) if m.long => Class::W,
            Op::M(_) => Class::H,
            _ if wide => Class::W,
            _ => Class::H,
        };
        self.f.vreg(class)
    }

    /// Add an instruction.  Operands without an encoding in their place
    /// go through registers.
    fn emit(&mut self, mut ins: Ins) {
        let wide = ins.ops.iter().any(|op| match op {
            Op::R(r) => self.f.class(*r) == Class::W,
            Op::M(m) => m.long,
            _ => false,
        });
        if !wide
            && matches!(
                ins.mn,
                "move" | "add" | "sub" | "and" | "or" | "xor" | "cmp" | "cmpu"
            )
        {
            // A small negative number takes a 24-bit move.
            for op in &mut ins.ops {
                if let Op::Imm(v) = op
                    && (0xff80..=0xffff).contains(v)
                {
                    *v -= 0x10000;
                }
            }
        }
        // A code address in an accumulator has zeros above.
        if let ("move", [Op::R(d), Op::Lab(_)]) = (ins.mn, ins.ops.as_slice())
            && self.f.class(*d) == Class::W
        {
            ins.mn = "moveu";
        }
        while !self.f.legal(&ins) {
            let first = ins.has_dest() as usize;
            let n = ins.ops.len();
            let cands: Vec<usize> = (first..n)
                .filter(|i| matches!(ins.ops[*i], Op::Imm(_) | Op::Lab(_)))
                .chain((first..n).rev().filter(|i| matches!(ins.ops[*i], Op::M(_))))
                .collect();
            let pick = cands.iter().copied().find(|i| {
                let mut trial = ins.clone();
                trial.ops[*i] = Op::R(self.tmp(&ins.ops[*i], wide));
                self.f.legal(&trial)
            });
            let i = pick
                .or(cands.first().copied())
                .unwrap_or_else(|| panic!("no encoding for {}", ins.text(false)));
            let op = ins.ops[i].clone();
            let t = match op {
                Op::Imm(v) => self.constant(if wide { Class::W } else { Class::H }, v),
                op => {
                    let t = self.tmp(&op, wide);
                    self.emit(Ins::new("move", vec![Op::R(t), op]));
                    t
                }
            };
            ins.ops[i] = Op::R(t);
        }
        self.push(ins);
    }

    fn e(&mut self, mn: &'static str, ops: Vec<Op>) {
        self.emit(Ins::new(mn, ops));
    }

    /// A register that holds a constant; the block's instructions only
    /// read the register.
    fn constant(&mut self, class: Class, v: i64) -> Reg {
        if let Some(t) = self.consts.get(&(class, v)) {
            return *t;
        }
        let t = self.f.vreg(class);
        if class == Class::W {
            self.load_const(t, v);
        } else {
            self.push(Ins::new("move", vec![r(t), Op::Imm(v)]));
        }
        self.consts.insert((class, v), t);
        t
    }

    /// Mark the last instruction, a sum, as one whose result the
    /// destination holds.
    fn exact(&mut self) {
        if let Some(ins) = self.f.blocks.last_mut().and_then(|b| b.ins.last_mut())
            && matches!(ins.mn, "add" | "sub" | "inc" | "dec" | "neg")
        {
            ins.exact = true;
        }
    }

    fn h(&mut self) -> Reg {
        self.f.vreg(Class::H)
    }

    fn w(&mut self) -> Reg {
        self.f.vreg(Class::W)
    }

    fn p(&mut self) -> Reg {
        self.f.vreg(Class::P)
    }

    /// An accumulator for more than 32 bits, which a frame slot does not
    /// hold.
    fn w40(&mut self) -> Reg {
        let t = self.w();
        if let Reg::V(i) = t {
            self.f.no_spill[i as usize] = true;
        }
        t
    }

    fn pin(&mut self, t: Reg) -> Reg {
        if let Reg::V(i) = t {
            self.f.no_spill[i as usize] = true;
        }
        t
    }

    /// Load a sign-extended 32-bit constant.
    fn load_const(&mut self, d: Reg, v: i64) {
        let (lo, hi) = (v & 0xffff, (v >> 16) & 0xffff);
        if (-0x8000..0x8000).contains(&v) {
            self.push(Ins::new("move", vec![r(d), Op::Imm(v)]));
        } else if (0..0x10000).contains(&v) {
            self.push(Ins::new("moveu", vec![r(d), Op::Imm(lo)]));
        } else if v >= 0 {
            self.push(Ins::new("moveu", vec![r(d), Op::Imm(lo)]));
            self.e("move", vec![Op::Hi(d), Op::Imm(hi)]);
        } else {
            self.push(Ins::new("move", vec![r(d), Op::Imm(hi - 0x10000)]));
            self.e("shiftl", vec![r(d), r(d), Op::Imm(16)]);
            self.e("move", vec![Op::Lo(d), Op::Imm(lo)]);
        }
    }

    fn label(&mut self, l: &str) {
        self.consts.clear();
        self.bases.clear();
        let depth = self.now;
        self.f.start(l.to_string(), depth);
    }

    fn goto(&mut self, label: &str) {
        self.push(Ins::new("goto", vec![Op::Lab(label.into())]).tail(",#0"));
    }

    fn gotoc(&mut self, cond: &'static str, label: &str) {
        self.push(Ins::new("gotoc", vec![Op::Raw(cond), Op::Lab(label.into())]).tail(",#0"));
    }

    /// Code that runs only when `cond`, of the flags that the last
    /// instruction set, does not hold: `fill` emits the code, which then
    /// takes `ifexe` behind a `loadce1` of the negated condition, or,
    /// where an instruction has no conditional form, the branch around
    /// the code.  The code writes `dests`, which keep their values when
    /// the code does not run.
    fn unless(&mut self, cond: &'static str, dests: &[Src], fill: impl Fn(&mut Fx)) {
        let start = self.f.blocks.last().unwrap().ins.len();
        let (consts, bases) = (self.consts.clone(), self.bases.clone());
        fill(self);
        let regs: Vec<Reg> = dests
            .iter()
            .filter_map(|d| match d {
                Src::Reg(r) => Some(*r),
                _ => None,
            })
            .collect();
        let ins = &self.f.blocks.last().unwrap().ins[start..];
        let table = not_table(cond);
        let conditional = |ins: &Ins| {
            let plain = |op: &Op| match op {
                Op::R(r) => self.f.class(*r) != Class::P,
                Op::Lo(_) | Op::Hi(_) | Op::Imm(_) | Op::M(_) => true,
                _ => false,
            };
            matches!(ins.mn, "move" | "moveu" | "shiftl" | "shifta")
                && ins.tail.is_empty()
                && !ins.keep
                && ins.ops.iter().all(plain)
        };
        if let Some((a, b, c, table)) = table
            && !ins.is_empty()
            && ins.iter().all(conditional)
        {
            let block = self.f.blocks.last_mut().unwrap();
            for ins in &mut block.ins[start..] {
                ins.tail = " ifexe(ce1)";
                // A skipped instruction leaves the register as it was.
                ins.uses.extend(regs.iter().copied());
            }
            let loadce = Ins::new(
                "loadce1",
                vec![
                    Op::Raw("static"),
                    Op::Raw(a),
                    Op::Raw(b),
                    Op::Raw(c),
                    Op::Imm(table),
                ],
            );
            block.ins.insert(start, loadce);
        } else {
            self.f.blocks.last_mut().unwrap().ins.truncate(start);
            (self.consts, self.bases) = (consts, bases);
            let done = self.f.local();
            self.gotoc(cond, &done);
            fill(self);
            self.label(&done);
            return;
        }
        // As behind the label of the branch: a register that the code
        // loaded holds the constant only when the code ran.
        self.consts.clear();
        self.bases.clear();
    }

    /// Sign-extend the low `bits` of an accumulator into the rest.
    fn extend(&mut self, d: Reg, s: Reg, bits: u32) {
        let t = self.w40();
        self.e("shiftl", vec![r(t), r(s), Op::Imm(40 - bits as i64)]);
        self.e("shifta", vec![r(d), r(t), Op::Imm(bits as i64 - 40)]);
    }

    /// Sign-extend the low `bits` of a half into the rest.
    fn extend16(&mut self, d: Reg, s: Op, bits: u32) {
        let t = self.h();
        self.e("shiftl", vec![r(t), s, Op::Imm(16 - bits as i64)]);
        self.e("shifta", vec![r(d), r(t), Op::Imm(bits as i64 - 16)]);
    }

    /// Word `w` of a piece as an operand.
    fn word(&self, p: &Piece, w: i32) -> Op {
        match &p.src {
            Src::Reg(reg) if p.s.bits <= 16 => r(*reg),
            Src::Reg(reg) if w == 0 => Op::Lo(*reg),
            Src::Reg(reg) => Op::Hi(*reg),
            Src::Wide(slot) => Op::M(Mem::new(Base::Slot(*slot), w)),
            Src::Const(v) => himm(v >> (16 * w)),
            Src::Lab(l) if w == 0 => Op::Lab(l.clone()),
            Src::Lab(_) => Op::Imm(0),
            Src::Mem(m) => Op::M(Mem { long: false, ..*m }.at(w)),
        }
    }

    /// A piece of up to 32 bits as one operand.
    fn opnd(&self, p: &Piece) -> Op {
        match &p.src {
            Src::Reg(reg) => r(*reg),
            Src::Const(v) if p.s.bits <= 16 => himm(*v),
            Src::Const(v) => Op::Imm(signed32(*v, p.s.bits)),
            Src::Lab(l) => Op::Lab(l.clone()),
            Src::Mem(m) => Op::M(*m),
            Src::Wide(_) => unreachable!(),
        }
    }

    /// A piece of up to 16 bits in an accumulator half.
    fn hreg(&mut self, p: &Piece) -> Reg {
        match &p.src {
            Src::Reg(reg) if self.f.class(*reg) == Class::H => *reg,
            Src::Const(v) => {
                let v = (*v & 0xffff) as i64;
                self.constant(Class::H, if v >= 0xff80 { v - 0x10000 } else { v })
            }
            _ => {
                let t = self.h();
                let op = self.opnd(p);
                self.e("move", vec![r(t), op]);
                t
            }
        }
    }

    /// A piece of 17 to 32 bits in an accumulator.
    fn wreg(&mut self, p: &Piece) -> Reg {
        match &p.src {
            Src::Reg(reg) => *reg,
            Src::Const(v) => self.constant(Class::W, signed32(*v, p.s.bits)),
            _ => {
                let t = self.w();
                let op = self.opnd(p);
                self.e("move", vec![r(t), op]);
                t
            }
        }
    }

    /// A pointer in a pointer register.
    fn preg(&mut self, p: &Piece) -> Reg {
        match &p.src {
            Src::Reg(reg) if self.f.class(*reg) == Class::P => *reg,
            _ => {
                let t = self.p();
                let op = self.opnd(p);
                self.e("move", vec![r(t), op]);
                t
            }
        }
    }

    /// Copy a piece into a register of the piece's kind.
    fn set(&mut self, d: Reg, p: &Piece) {
        match (self.f.class(d), &p.src) {
            (Class::P, Src::Reg(s)) if self.f.class(*s) == Class::P => {
                self.e("changer", vec![r(d), r(*s)])
            }
            (Class::W, Src::Const(v)) => {
                let v = signed32(*v, p.s.bits);
                match self.consts.get(&(Class::W, v)) {
                    Some(t) => {
                        let t = *t;
                        self.e("move", vec![r(d), r(t)]);
                    }
                    None => self.load_const(d, v),
                }
            }
            _ => {
                let op = self.opnd(p);
                self.e("move", vec![r(d), op]);
            }
        }
    }

    /// Copy a piece to the place of a value: a register or frame words.
    fn copy(&mut self, dst: &Src, p: &Piece) {
        match dst {
            Src::Reg(d) => self.set(*d, p),
            Src::Wide(slot) => {
                let at = |w| Mem::new(Base::Slot(*slot), w);
                let n = p.s.words();
                let mut w = 0;
                while w < n {
                    match &p.src {
                        // A long move from memory to memory does not arrive.
                        Src::Wide(s) if n - w >= 2 => {
                            let t = self.w();
                            let from = Mem::new(Base::Slot(*s), w).long();
                            self.e("move", vec![r(t), Op::M(from)]);
                            self.e("move", vec![Op::M(at(w).long()), r(t)]);
                            w += 2;
                        }
                        _ => {
                            let word = self.word(p, w);
                            self.e("move", vec![Op::M(at(w)), word]);
                            w += 1;
                        }
                    }
                }
            }
            _ => unreachable!(),
        }
    }
}

impl<'a> Compiler<'a> {
    pub fn new(m: &'a Module, opts: Options) -> Self {
        Compiler {
            m,
            opts,
            units: Vec::new(),
            fn_labels: HashMap::new(),
            used_labels: HashSet::from([TRAP.to_string()]),
            roots: HashSet::new(),
            queue: Vec::new(),
            global_addr: HashMap::new(),
            pending_globals: Vec::new(),
            global_names: Vec::new(),
            data: Vec::new(),
            cliw: Default::default(),
        }
    }

    pub fn root(&mut self, f: Val) {
        self.roots.insert(f);
        self.fn_label(f);
    }

    /// The label of a function that is compiled: the function's name, made
    /// an assembly name that differs from every other label.
    fn fn_label(&mut self, f: Val) -> String {
        if let Some(label) = self.fn_labels.get(&f) {
            return label.clone();
        }
        let mut label = sanitize(&ir::name(f));
        while !self.used_labels.insert(label.clone()) {
            label.push('_');
        }
        self.fn_labels.insert(f, label.clone());
        self.queue.push(f);
        label
    }

    /// Where a function's code is: an address that the options define, or
    /// the label of the compiled body.
    fn code(&mut self, f: Val) -> Result<Op> {
        let name = ir::name(f);
        if !self.roots.contains(&f)
            && let Some(addr) = self.opts.defines.get(&name)
        {
            return Ok(Op::Addr(*addr));
        }
        if ir::is_declaration(f) {
            bail!("undefined function {name}; give its address with --define");
        }
        Ok(Op::Lab(self.fn_label(f)))
    }

    /// Compile every function and global reachable from the queue.
    pub fn run(&mut self) -> Result<()> {
        loop {
            if let Some(f) = self.queue.pop() {
                self.function(f)
                    .with_context(|| format!("in function {}", ir::name(f)))?;
            } else if let Some(g) = self.pending_globals.pop() {
                self.global_init(g)
                    .with_context(|| format!("in global {}", ir::name(g)))?;
            } else {
                break;
            }
        }
        self.units.push(Unit {
            name: TRAP.into(),
            items: vec![
                Item::Label(TRAP.into()),
                Item::Ins(Ins::new("goto", vec![Op::Lab(TRAP.into())]).tail(",#0")),
            ],
            at: None,
        });
        Ok(())
    }

    // Types and constants

    fn flatten(&self, t: Ty, out: &mut Vec<Scalar>) -> Result<()> {
        match ir::kind(t) {
            Kind::LLVMVoidTypeKind => {}
            Kind::LLVMIntegerTypeKind => {
                let bits = ir::int_bits(t);
                if bits > 128 {
                    bail!("i{bits} is wider than 128 bits");
                }
                out.push(Scalar { bits, ptr: false });
            }
            Kind::LLVMPointerTypeKind => out.push(Scalar {
                bits: 16,
                ptr: true,
            }),
            Kind::LLVMStructTypeKind => {
                for f in ir::struct_fields(t) {
                    self.flatten(f, out)?;
                }
            }
            Kind::LLVMArrayTypeKind => {
                for _ in 0..ir::array_len(t) {
                    self.flatten(ir::elem_ty(t), out)?;
                }
            }
            _ => bail!("unsupported type {}", ir::show_ty(t)),
        }
        Ok(())
    }

    fn scalars(&self, t: Ty) -> Result<Vec<Scalar>> {
        let mut out = Vec::new();
        self.flatten(t, &mut out)?;
        Ok(out)
    }

    /// Words that a type takes in memory: two bytes to a word.
    fn words_of(&self, t: Ty) -> u64 {
        self.m.alloc_size(t).div_ceil(2)
    }

    fn global_address(&mut self, g: Val) -> Result<u32> {
        if let Some(a) = self.global_addr.get(&g) {
            return Ok(*a);
        }
        let name = ir::name(g);
        let addr =
            if ir::is_declaration(g) {
                *self.opts.defines.get(&name).ok_or_else(|| {
                    anyhow!("undefined global {name}; give its address with --define")
                })?
            } else {
                let size = self.words_of(unsafe { LLVMGlobalGetValueType(g) }).max(1) as u32;
                let addr = self.opts.data_base + self.data.len() as u32;
                self.data.extend((0..size).map(|_| DataWord::Lit(0)));
                self.pending_globals.push(g);
                addr
            };
        self.global_addr.insert(g, addr);
        self.global_names.push((name, addr));
        Ok(addr)
    }

    /// Evaluate a pointer or integer constant to a number or a code label.
    /// A pointer is a word address, with bit 15 set for the upper byte.
    fn const_scalar(&mut self, c: Val) -> Result<Src> {
        unsafe {
            if is_a(c, LLVMIsAConstantInt) {
                return Ok(Src::Const(ir::const_wide(c)?));
            }
            if is_a(c, LLVMIsAConstantPointerNull) || is_a(c, LLVMIsAUndefValue) {
                return Ok(Src::Const(0));
            }
            if is_a(c, LLVMIsAGlobalVariable) {
                return Ok(Src::Const(self.global_address(c)? as u128));
            }
            if is_a(c, LLVMIsAGlobalAlias) {
                return self.const_scalar(LLVMAliasGetAliasee(c));
            }
            if is_a(c, LLVMIsAFunction) {
                return Ok(match self.code(c)? {
                    Op::Addr(addr) => Src::Const(addr as u128),
                    Op::Lab(label) => Src::Lab(label),
                    _ => unreachable!(),
                });
            }
            if is_a(c, LLVMIsAConstantExpr) {
                let num = |me: &mut Self, v: Val| match me.const_scalar(v)? {
                    Src::Const(n) => Ok(n),
                    _ => bail!("arithmetic on a code address: {}", ir::show(c)),
                };
                let bits = if ir::kind(ir::ty(c)) == Kind::LLVMIntegerTypeKind {
                    ir::int_bits(ir::ty(c))
                } else {
                    16
                };
                let a = ir::operand(c, 0);
                return Ok(match LLVMGetConstOpcode(c) {
                    // A function's address is a program address.
                    Opc::LLVMPtrToInt | Opc::LLVMPtrToAddr if ir::is_code(a) => {
                        match self.const_scalar(a)? {
                            Src::Const(n) => Src::Const(n & mask(bits)),
                            label => label,
                        }
                    }
                    Opc::LLVMPtrToInt | Opc::LLVMPtrToAddr => {
                        if num(self, a)? & 0x8000 != 0 {
                            bail!(
                                "{} casts data address {:#x} to an integer, which takes the \
                                 byte address that only data words below 0x8000 have \
                                 (docs/src/content/docs/dev-guide/carmel-cc.md, \
                                 \"High addresses\")",
                                ir::show(c),
                                num(self, a)?
                            );
                        }
                        Src::Const(rotl(num(self, a)?) & mask(bits))
                    }
                    Opc::LLVMIntToPtr => Src::Const(rotr(num(self, a)?)),
                    Opc::LLVMBitCast | Opc::LLVMAddrSpaceCast | Opc::LLVMTrunc | Opc::LLVMZExt => {
                        match self.const_scalar(a)? {
                            Src::Const(n) => Src::Const(n & mask(bits)),
                            other => other,
                        }
                    }
                    Opc::LLVMGetElementPtr => {
                        let (off, vars) = self.m.gep_parts(c)?;
                        if !vars.is_empty() {
                            bail!("constant expression {}", ir::show(c));
                        }
                        match self.const_scalar(a)? {
                            Src::Const(n) => Src::Const(rotr(rotl(n).wrapping_add(off as u128))),
                            other if off == 0 => other,
                            _ => bail!("offset from a code address: {}", ir::show(c)),
                        }
                    }
                    Opc::LLVMAdd => Src::Const(
                        num(self, a)?.wrapping_add(num(self, ir::operand(c, 1))?) & mask(bits),
                    ),
                    Opc::LLVMSub => Src::Const(
                        num(self, a)?.wrapping_sub(num(self, ir::operand(c, 1))?) & mask(bits),
                    ),
                    _ => bail!("constant expression {}", ir::show(c)),
                });
            }
            bail!("constant {}", ir::show(c))
        }
    }

    fn const_pieces(&mut self, c: Val, out: &mut Vec<Piece>) -> Result<()> {
        let t = ir::ty(c);
        match ir::kind(t) {
            Kind::LLVMIntegerTypeKind | Kind::LLVMPointerTypeKind => {
                let s = self.scalars(t)?[0];
                out.push(Piece {
                    s,
                    src: self.const_scalar(c)?,
                });
            }
            _ => {
                if is_a(c, LLVMIsAUndefValue) || is_a(c, LLVMIsAConstantAggregateZero) {
                    out.extend(self.scalars(t)?.into_iter().map(|s| Piece {
                        s,
                        src: Src::Const(0),
                    }));
                    return Ok(());
                }
                let n = match ir::kind(t) {
                    Kind::LLVMStructTypeKind => ir::struct_fields(t).len() as u64,
                    Kind::LLVMArrayTypeKind => ir::array_len(t),
                    _ => bail!("constant {}", ir::show(c)),
                };
                for i in 0..n {
                    let e = unsafe { LLVMGetAggregateElement(c, i as u32) };
                    self.const_pieces(e, out)?;
                }
            }
        }
        Ok(())
    }

    /// Write a global's initializer into the data image, two source bytes
    /// to a word.
    fn global_init(&mut self, g: Val) -> Result<()> {
        let base = 2 * (self.global_addr[&g] - self.opts.data_base) as usize;
        let init = unsafe { LLVMGetInitializer(g) };
        self.init_bytes(init, base)
    }

    fn init_bytes(&mut self, c: Val, at: usize) -> Result<()> {
        let t = ir::ty(c);
        if is_a(c, LLVMIsAUndefValue) || is_a(c, LLVMIsAConstantAggregateZero) {
            return Ok(());
        }
        match ir::kind(t) {
            Kind::LLVMIntegerTypeKind | Kind::LLVMPointerTypeKind => {
                let n = self.m.store_size(t) as usize;
                match self.const_scalar(c)? {
                    Src::Const(v) => {
                        for i in 0..n {
                            let byte = (v >> (8 * i)) as u16 & 0xff;
                            if let DataWord::Lit(w) = &mut self.data[(at + i) / 2] {
                                *w |= byte << (8 * ((at + i) % 2));
                            }
                        }
                    }
                    Src::Lab(l) if at.is_multiple_of(2) => self.data[at / 2] = DataWord::Lab(l),
                    _ => bail!("a code address at an odd byte"),
                }
            }
            Kind::LLVMStructTypeKind => {
                for i in 0..ir::struct_fields(t).len() as u32 {
                    let e = unsafe { LLVMGetAggregateElement(c, i) };
                    self.init_bytes(e, at + self.m.field_offset(t, i) as usize)?;
                }
            }
            Kind::LLVMArrayTypeKind => {
                let step = self.m.alloc_size(ir::elem_ty(t)) as usize;
                for i in 0..ir::array_len(t) as usize {
                    let e = unsafe { LLVMGetAggregateElement(c, i as u32) };
                    self.init_bytes(e, at + i * step)?;
                }
            }
            _ => bail!("initializer {}", ir::show(c)),
        }
        Ok(())
    }

    // Values

    fn pieces(&mut self, fx: &mut Fx, v: Val) -> Result<Vec<Piece>> {
        if fx.lazy.contains(&v) {
            let s = self.scalars(ir::ty(v))?[0];
            let m = self.place(fx, ir::operand(v, 0), false)?.0;
            let m = if s.bits > 16 { m.long() } else { m };
            return Ok(vec![Piece {
                s,
                src: Src::Mem(m),
            }]);
        }
        if fx.again.contains(&v) {
            let (base, k) = self.const_gep(v).unwrap();
            let base = self.piece(fx, base)?;
            let base = fx.preg(&base);
            let t = fx.p();
            fx.e("changer", vec![r(t), r(base), Op::Imm(k / 2)]);
            return Ok(vec![Piece {
                s: Scalar {
                    bits: 16,
                    ptr: true,
                },
                src: Src::Reg(t),
            }]);
        }
        if let Some(srcs) = fx.vals.get(&v) {
            let scalars = self.scalars(ir::ty(v))?;
            return Ok(scalars
                .into_iter()
                .zip(srcs)
                .map(|(s, src)| Piece {
                    s,
                    src: src.clone(),
                })
                .collect());
        }
        if !is_a(v, LLVMIsAConstant) {
            bail!("value without a place: {}", ir::show(v));
        }
        let mut out = Vec::new();
        self.const_pieces(v, &mut out)?;
        Ok(out)
    }

    fn piece(&mut self, fx: &mut Fx, v: Val) -> Result<Piece> {
        let p = self.pieces(fx, v)?;
        if p.len() != 1 {
            bail!("expected a scalar: {}", ir::show(v));
        }
        Ok(p.into_iter().next().unwrap())
    }

    /// Places for the scalars of a new value.
    fn fresh(&self, fx: &mut Fx, t: Ty) -> Result<Vec<Src>> {
        Ok(self
            .scalars(t)?
            .iter()
            .map(|s| {
                if s.ptr {
                    Src::Reg(fx.p())
                } else if s.bits <= 16 {
                    Src::Reg(fx.h())
                } else if s.bits <= 32 {
                    Src::Reg(fx.w())
                } else {
                    Src::Wide(fx.f.slot(s.words(), false))
                }
            })
            .collect())
    }

    /// A 32-bit value, sign-extended into the guard byte.
    fn sx(&mut self, fx: &mut Fx, v: Val, p: &Piece) -> Reg {
        let reg = fx.wreg(p);
        if !matches!(p.src, Src::Reg(_)) || fx.sx.contains(&v) {
            return reg;
        }
        // Not in place: a frame slot holds 32 bits, so a spill between the
        // two shifts would drop the top byte.  The copy lives until the
        // compare or the call that reads the copy, in one register.
        let t = fx.w40();
        fx.e("shiftl", vec![r(t), r(reg), Op::Imm(8)]);
        fx.e("shifta", vec![r(t), r(t), Op::Imm(-8)]);
        t
    }

    /// A 16-bit factor `f` of a product as an operand: the half that holds
    /// the value, also in front of an extension from 16 bits, a mask of 16
    /// bits, or a shift right by 16.
    fn factor_op(&mut self, fx: &mut Fx, f: Val, p: &Piece) -> Result<Op> {
        // A load that the extension or mask reads from memory, where the
        // extension stands, stays there: the product may follow a store.
        if is_a(f, LLVMIsAInstruction) && !fx.lazy.contains(&ir::operand(f, 0)) {
            let inner = ir::operand(f, 0);
            let k = || {
                let k = ir::operand(f, 1);
                is_a(k, LLVMIsAConstantInt)
                    .then(|| ir::const_zext(k).ok())
                    .flatten()
            };
            let wide = ir::int_bits(ir::ty(f)) == 32;
            match ir::opcode(f) {
                Opc::LLVMSExt | Opc::LLVMZExt if ir::int_bits(ir::ty(inner)) == 16 => {
                    let q = self.piece(fx, inner)?;
                    return Ok(r(fx.hreg(&q)));
                }
                Opc::LLVMLShr | Opc::LLVMAShr if wide && k() == Some(16) => {
                    let q = self.piece(fx, inner)?;
                    return Ok(Op::Hi(fx.wreg(&q)));
                }
                Opc::LLVMAnd if wide && k() == Some(0xffff) => {
                    let q = self.piece(fx, inner)?;
                    return Ok(Op::Lo(fx.wreg(&q)));
                }
                _ => {}
            }
        }
        Ok(match p.src {
            Src::Reg(w) if p.s.bits > 16 => Op::Lo(w),
            _ => r(fx.low(p)),
        })
    }

    // Arithmetic

    /// The count of a 32-bit shift in a half: the half that a 16-bit count
    /// extends needs no extension.
    fn count(&mut self, fx: &mut Fx, inst: Val, b: &Piece) -> Result<Reg> {
        use Opc::*;
        let c = ir::operand(inst, 1);
        if is_a(c, LLVMIsAInstruction)
            && matches!(ir::opcode(c), LLVMZExt | LLVMSExt)
            && ir::int_bits(ir::ty(ir::operand(c, 0))) == 16
            && !fx.lazy.contains(&ir::operand(c, 0))
        {
            let h = self.piece(fx, ir::operand(c, 0))?;
            return Ok(fx.hreg(&h));
        }
        Ok(fx.low(b))
    }

    fn binop(&mut self, fx: &mut Fx, inst: Val, a: &Piece, b: &Piece, dst: &Src) -> Result<()> {
        use Opc::*;
        let op = ir::opcode(inst);
        let bits = a.s.bits;
        let n = a.s.words();
        let const_shift = match (&b.src, op) {
            (Src::Const(c), LLVMShl | LLVMLShr | LLVMAShr) => Some(*c as u32),
            _ => None,
        };
        let logic = match op {
            LLVMAnd => Some("and"),
            LLVMOr => Some("or"),
            LLVMXor => Some("xor"),
            _ => None,
        };
        if bits <= 16 {
            let Src::Reg(d) = *dst else { unreachable!() };
            let commutes = !matches!(op, LLVMSub | LLVMShl | LLVMLShr | LLVMAShr);
            let (a, b) = if commutes && matches!(a.src, Src::Const(_)) {
                (b, a)
            } else {
                (a, b)
            };
            let mut clean = true;
            match op {
                LLVMAdd | LLVMSub | LLVMAnd | LLVMOr | LLVMXor => {
                    let (mut x, y) = (fx.opnd(a), fx.opnd(b));
                    let negate = op == LLVMSub
                        && matches!(a.src, Src::Const(c) if c & mask(bits) == 0)
                        && matches!(y, Op::R(_));
                    if matches!(x, Op::Imm(_)) && !negate {
                        x = r(fx.hreg(a));
                    }
                    let one = matches!(b.src, Src::Const(c) if c & mask(bits) == 1);
                    let ones = matches!(b.src, Src::Const(c) if c & mask(bits) == mask(bits));
                    let step = match op {
                        LLVMAdd if one => Some("inc"),
                        LLVMSub if one => Some("dec"),
                        LLVMAdd if ones => Some("dec"),
                        LLVMSub if ones => Some("inc"),
                        _ => None,
                    };
                    let zero = matches!(a.src, Src::Const(c) if c & mask(bits) == 0);
                    match (step, &x) {
                        _ if op == LLVMSub && zero && matches!(y, Op::R(_)) => {
                            fx.e("neg", vec![r(d), y])
                        }
                        (_, Op::R(_)) if op == LLVMXor && ones && bits == 16 => {
                            fx.e("not", vec![r(d), x])
                        }
                        (Some(mn), Op::R(_)) => fx.e(mn, vec![r(d), x]),
                        _ => fx.e(
                            logic.unwrap_or(if op == LLVMAdd { "add" } else { "sub" }),
                            vec![r(d), x, y],
                        ),
                    }
                    // A 16-bit sum without signed overflow does not saturate.
                    if bits == 16 && logic.is_none() && Self::no_overflow(inst) {
                        fx.exact();
                    }
                    clean = logic.is_some();
                }
                LLVMMul => {
                    let (x, y) = (fx.hreg(a), fx.hreg(b));
                    let t = fx.w();
                    fx.e("mpyuu", vec![r(t), r(x), r(y)]);
                    fx.e("move", vec![r(d), Op::Lo(t)]);
                    clean = false;
                }
                LLVMShl | LLVMLShr | LLVMAShr => {
                    // A signed value fills the half.
                    let x = if op == LLVMAShr && bits < 16 {
                        let t = fx.h();
                        let s = fx.opnd(a);
                        fx.extend16(t, s, bits);
                        clean = false;
                        t
                    } else {
                        fx.hreg(a)
                    };
                    let mn = if op == LLVMAShr { "shifta" } else { "shiftl" };
                    match const_shift {
                        Some(c) if c >= bits => fx.e("move", vec![r(d), Op::Imm(0)]),
                        Some(c) => {
                            let c = if op == LLVMShl { c as i64 } else { -(c as i64) };
                            fx.e(mn, vec![r(d), r(x), Op::Imm(c)]);
                        }
                        None => {
                            let t = fx.w();
                            match &a.src {
                                Src::Const(c) if op != LLVMAShr => {
                                    fx.load_const(t, (*c & mask(bits)) as i64)
                                }
                                _ => fx.e(
                                    if op == LLVMAShr { "move" } else { "moveu" },
                                    vec![r(t), r(x)],
                                ),
                            }
                            let count = fx.hreg(b);
                            let count = if op == LLVMShl {
                                count
                            } else {
                                let neg = fx.h();
                                fx.e("neg", vec![r(neg), r(count)]);
                                neg
                            };
                            fx.e(mn, vec![r(t), r(t), r(count)]);
                            fx.e("move", vec![r(d), Op::Lo(t)]);
                        }
                    }
                    clean &= op != LLVMShl;
                }
                _ => bail!("unsupported operation"),
            }
            if bits < 16 && !clean {
                fx.e("and", vec![r(d), r(d), himm(mask(bits))]);
            }
            return Ok(());
        }
        if bits <= 32 {
            let Src::Reg(d) = *dst else { unreachable!() };
            let (va, vb) = (ir::operand(inst, 0), ir::operand(inst, 1));
            let (a, b, va, vb) = if matches!(op, LLVMAdd | LLVMMul | LLVMAnd | LLVMOr | LLVMXor)
                && matches!(a.src, Src::Const(_))
            {
                (b, a, vb, va)
            } else {
                (a, b, va, vb)
            };
            let mut clean = false;
            if op == LLVMSub && matches!(a.src, Src::Const(c) if c & mask(bits) == 0) {
                let y = fx.wreg(b);
                fx.e("neg", vec![r(d), r(y)]);
                if bits < 32 {
                    fx.e("and", vec![Op::Hi(d), Op::Hi(d), himm(mask(bits - 16))]);
                }
                return Ok(());
            }
            let x = fx.wreg(a);
            match op {
                LLVMXor if matches!(b.src, Src::Const(c) if c & mask(bits) == mask(bits)) => {
                    fx.e("not", vec![r(d), r(x)]);
                }
                LLVMAdd | LLVMSub | LLVMAnd | LLVMOr | LLVMXor => {
                    let y = fx.opnd(b);
                    fx.e(
                        logic.unwrap_or(if op == LLVMAdd { "add" } else { "sub" }),
                        vec![r(d), r(x), y],
                    );
                    clean = logic.is_some();
                    // Sums without signed overflow, and logic of
                    // registers, of sign-extended values are sign-extended;
                    // a 16-bit immediate is sign-extended for `add` and
                    // `sub` and zero-extended for logic.
                    let short = matches!(b.src, Src::Const(c) if (-0x8000..0x8000).contains(&(c as u32 as i32)));
                    let known = |v: Val| fx.sx.contains(&v);
                    let sums = logic.is_none() && Self::no_overflow(inst);
                    // A sum of sign-extended values without signed overflow does
                    // not saturate.
                    let exact = bits == 32 && sums && known(va) && (known(vb) || short);
                    // Logic with a 16-bit immediate leaves the bits from 16
                    // on, and `and` clears them.
                    let low =
                        logic.is_some() && matches!(b.src, Src::Const(c) if (c as u32) <= 0xffff);
                    let extended = bits == 32
                        && (known(va)
                            && (known(vb) || sums && short)
                            && (sums || logic.is_some() && known(vb))
                            || low && (op == LLVMAnd || known(va)));
                    if extended {
                        fx.sx.insert(inst);
                    }
                    if exact {
                        fx.exact();
                    }
                }
                LLVMMul if factor(va).is_some() && factor(vb).is_some() => {
                    // Both factors are 16-bit operands, shifted: one
                    // multiply, which leaves a signed product sign-extended
                    // into the guard byte, and a shift.
                    let (fa, sa, ka) = factor(va).unwrap();
                    let (fb, sb, kb) = factor(vb).unwrap();
                    let mn = match (sa, sb) {
                        (true, true) => "mpyss",
                        (true, false) => "mpysu",
                        (false, true) => "mpyus",
                        (false, false) => "mpyuu",
                    };
                    let pa = if fa == va {
                        a.clone()
                    } else {
                        self.piece(fx, fa)?
                    };
                    let pb = if fb == vb {
                        b.clone()
                    } else {
                        self.piece(fx, fb)?
                    };
                    let xa = self.factor_op(fx, fa, &pa)?;
                    let xb = self.factor_op(fx, fb, &pb)?;
                    let mut product = Ins::new(mn, vec![r(d), xa, xb]);
                    product.doubled = ka + kb == 1;
                    fx.emit(product);
                    match ka + kb {
                        0 if mn != "mpyuu" && bits == 32 => {
                            fx.sx.insert(inst);
                        }
                        0 => {}
                        k => {
                            let mut shift = Ins::new("shiftl", vec![r(d), r(d), Op::Imm(k as i64)]);
                            shift.doubled = k == 1;
                            fx.emit(shift);
                        }
                    }
                }
                LLVMMul => {
                    let y = fx.wreg(b);
                    fx.e("mpyuu", vec![r(d), Op::Hi(x), Op::Lo(y)]);
                    fx.e("macuu", vec![r(d), Op::Lo(x), Op::Hi(y)]);
                    fx.e("shiftl", vec![r(d), r(d), Op::Imm(16)]);
                    fx.e("macuu", vec![r(d), Op::Lo(x), Op::Lo(y)]);
                }
                LLVMShl | LLVMLShr | LLVMAShr => {
                    let known = fx.sx.contains(&ir::operand(inst, 0));
                    match (op, const_shift) {
                        (_, Some(c)) if c >= bits => fx.load_const(d, 0),
                        (LLVMShl, Some(c)) => {
                            // A shift extends a half: the extension of 16 bits
                            // before the shift goes.
                            let v = ir::operand(inst, 0);
                            let half = is_a(v, LLVMIsAInstruction)
                                && matches!(ir::opcode(v), LLVMSExt | LLVMZExt)
                                && ir::int_bits(ir::ty(ir::operand(v, 0))) == 16
                                && !fx.lazy.contains(&ir::operand(v, 0));
                            if half {
                                let mn = match ir::opcode(v) {
                                    LLVMSExt => "shifta",
                                    _ => "shiftl",
                                };
                                let h = self.piece(fx, ir::operand(v, 0))?;
                                let h = fx.hreg(&h);
                                fx.e(mn, vec![r(d), r(h), Op::Imm(c as i64)]);
                            } else {
                                fx.e("shiftl", vec![r(d), r(x), Op::Imm(c as i64)]);
                            }
                            if known && bits == 32 && unsafe { LLVMGetNSW(inst) } != 0 {
                                fx.sx.insert(inst);
                            }
                        }
                        (LLVMShl, None) => {
                            let count = self.count(fx, inst, b)?;
                            fx.e("shiftl", vec![r(d), r(x), r(count)]);
                        }
                        (LLVMAShr, Some(c)) if known && bits == 32 => {
                            fx.e("shifta", vec![r(d), r(x), Op::Imm(-(c as i64))]);
                            fx.sx.insert(inst);
                        }
                        // The high word is a half, which a move extends.
                        (LLVMLShr | LLVMAShr, Some(c)) if bits == 32 && c >= 16 => {
                            let (mn, sh) = match op {
                                LLVMAShr => ("move", "shifta"),
                                _ => ("moveu", "shiftl"),
                            };
                            fx.e(mn, vec![r(d), Op::Hi(x)]);
                            if c > 16 {
                                fx.e(sh, vec![r(d), r(d), Op::Imm(16 - c as i64)]);
                            }
                            fx.sx.insert(inst);
                        }
                        (_, c) => {
                            // Move the value to the top, so that the shift
                            // takes in zeros or sign bits.
                            let mn = if op == LLVMAShr { "shifta" } else { "shiftl" };
                            let up = 40 - bits as i64;
                            let t = fx.w40();
                            fx.e("shiftl", vec![r(t), r(x), Op::Imm(up)]);
                            match c {
                                Some(c) => fx.e(mn, vec![r(d), r(t), Op::Imm(-up - c as i64)]),
                                None => {
                                    let count = self.count(fx, inst, b)?;
                                    let neg = fx.h();
                                    fx.e("neg", vec![r(neg), r(count)]);
                                    fx.e(mn, vec![r(t), r(t), r(neg)]);
                                    fx.e(mn, vec![r(d), r(t), Op::Imm(-up)]);
                                }
                            }
                            if bits == 32 && (op == LLVMAShr || c.is_some_and(|c| c >= 1)) {
                                fx.sx.insert(inst);
                            }
                            clean = op == LLVMLShr;
                        }
                    }
                }
                _ => bail!("unsupported operation"),
            }
            if bits < 32 && !clean {
                fx.e("and", vec![Op::Hi(d), Op::Hi(d), himm(mask(bits - 16))]);
            }
            return Ok(());
        }
        let Src::Wide(slot) = *dst else {
            unreachable!()
        };
        let out = |w: i32| Op::M(Mem::new(Base::Slot(slot), w));
        if let Some(mn) = logic {
            for w in 0..n {
                let t = fx.h();
                let (x, y) = (fx.word(a, w), fx.word(b, w));
                fx.e("move", vec![r(t), x]);
                fx.e(mn, vec![r(t), r(t), y]);
                fx.e("move", vec![out(w), r(t)]);
            }
            return Ok(());
        }
        let (t0, t1) = (fx.w(), fx.w());
        match op {
            LLVMAdd | LLVMSub => {
                // Carry or borrow travels in the accumulator's upper bits.
                let (mn, shift) = if op == LLVMAdd {
                    ("add", "shiftl")
                } else {
                    ("sub", "shifta")
                };
                for w in 0..n {
                    let (x, y) = (fx.word(a, w), fx.word(b, w));
                    if w == 0 {
                        fx.e("moveu", vec![r(t0), x]);
                    } else {
                        fx.e(shift, vec![r(t0), r(t0), Op::Imm(-16)]);
                        fx.e("moveu", vec![r(t1), x]);
                        fx.e("add", vec![r(t0), r(t0), r(t1)]);
                    }
                    fx.e("moveu", vec![r(t1), y]);
                    fx.e(mn, vec![r(t0), r(t0), r(t1)]);
                    if w == n - 1 && !bits.is_multiple_of(16) {
                        fx.e("and", vec![Op::Lo(t1), Op::Lo(t0), himm(mask(bits % 16))]);
                        fx.e("move", vec![out(w), Op::Lo(t1)]);
                    } else {
                        fx.e("move", vec![out(w), Op::Lo(t0)]);
                    }
                }
            }
            LLVMShl | LLVMLShr | LLVMAShr => {
                let c = const_shift.ok_or_else(|| anyhow!("variable shift of i{bits}"))?;
                if op == LLVMAShr && !bits.is_multiple_of(16) {
                    bail!("ashr of i{bits}");
                }
                let (q, rem) = ((c / 16) as i32, (c % 16) as i64);
                // Word `i` of the operand, with zero or sign words outside.
                let get = |fx: &mut Fx, t: Reg, i: i32| {
                    if i < 0 || (i >= n && op != LLVMAShr) || c >= bits && op != LLVMAShr {
                        fx.load_const(t, 0);
                    } else if i >= n - 1 && op == LLVMAShr {
                        let x = signed_word(fx.word(a, n - 1));
                        fx.e("move", vec![r(t), x]);
                        if i >= n {
                            fx.e("shifta", vec![r(t), r(t), Op::Imm(-16)]);
                        }
                    } else {
                        let x = fx.word(a, i);
                        fx.e("moveu", vec![r(t), x]);
                    }
                };
                for w in 0..n {
                    if op == LLVMShl {
                        get(fx, t0, w - q);
                        if rem != 0 {
                            fx.e("shiftl", vec![r(t0), r(t0), Op::Imm(rem)]);
                            get(fx, t1, w - q - 1);
                            fx.e("shiftl", vec![r(t1), r(t1), Op::Imm(rem - 16)]);
                            fx.e("or", vec![Op::Lo(t0), Op::Lo(t0), Op::Lo(t1)]);
                        }
                    } else {
                        get(fx, t0, w + q);
                        if rem != 0 {
                            fx.e(
                                if op == LLVMAShr { "shifta" } else { "shiftl" },
                                vec![r(t0), r(t0), Op::Imm(-rem)],
                            );
                            get(fx, t1, w + q + 1);
                            fx.e("shiftl", vec![r(t1), r(t1), Op::Imm(16 - rem)]);
                            fx.e("or", vec![Op::Lo(t0), Op::Lo(t0), Op::Lo(t1)]);
                        }
                    }
                    if w == n - 1 && !bits.is_multiple_of(16) {
                        fx.e("and", vec![Op::Lo(t0), Op::Lo(t0), himm(mask(bits % 16))]);
                    }
                    fx.e("move", vec![out(w), Op::Lo(t0)]);
                }
            }
            _ => bail!("unsupported operation on i{bits}"),
        }
        Ok(())
    }

    /// Compare and return the condition that holds when the predicate does.
    /// `select (icmp a, b), a, b`, or with the arms swapped, as `max`,
    /// `min`, `maxu`, or `minu` of 16-bit halves or of sign-extended
    /// accumulators; `false` for another select.
    fn min_max(&mut self, fx: &mut Fx, inst: Val, dst: &[Src]) -> Result<bool> {
        use Pred::*;
        let c = ir::operand(inst, 0);
        if !fx.fused.contains_key(&c) || !is_a(c, LLVMIsAICmpInst) {
            return Ok(false);
        }
        let (va, vb) = (ir::operand(c, 0), ir::operand(c, 1));
        let arms = (ir::operand(inst, 1), ir::operand(inst, 2));
        let same = arms == (va, vb);
        if !same && arms != (vb, va) {
            return Ok(false);
        }
        let (greater, signed) = match unsafe { LLVMGetICmpPredicate(c) } {
            LLVMIntSGT | LLVMIntSGE => (true, true),
            LLVMIntSLT | LLVMIntSLE => (false, true),
            LLVMIntUGT | LLVMIntUGE => (true, false),
            LLVMIntULT | LLVMIntULE => (false, false),
            _ => return Ok(false),
        };
        let mn = match (greater == same, signed) {
            (true, true) => "max",
            (false, true) => "min",
            (true, false) => "maxu",
            (false, false) => "minu",
        };
        let (a, b) = (self.piece(fx, va)?, self.piece(fx, vb)?);
        let ([Src::Reg(d)], false) = (dst, a.s.ptr) else {
            return Ok(false);
        };
        match a.s.bits {
            16 => {
                let (x, y) = (fx.hreg(&a), fx.hreg(&b));
                fx.e("move", vec![r(*d), r(x)]);
                fx.e(mn, vec![r(*d), r(y)]);
            }
            32 => {
                let (x, y) = (self.sx(fx, va, &a), self.sx(fx, vb, &b));
                fx.e("move", vec![r(*d), r(x)]);
                fx.e(mn, vec![r(*d), r(y)]);
                fx.sx.insert(inst);
            }
            _ => return Ok(false),
        }
        Ok(true)
    }

    /// A 32-bit signed `max` or `min` of a value and a constant, as a
    /// select with a fused compare: whether the select takes the greater,
    /// the constant, and the value.
    fn bound(fx: &Fx, s: Val) -> Option<(bool, i64, Val)> {
        use Pred::*;
        if !is_a(s, LLVMIsASelectInst) || ir::int_bits(ir::ty(s)) != 32 {
            return None;
        }
        let c = ir::operand(s, 0);
        if fx.fused.get(&c) != Some(&s) {
            return None;
        }
        let (va, vb) = (ir::operand(c, 0), ir::operand(c, 1));
        let same = (ir::operand(s, 1), ir::operand(s, 2)) == (va, vb);
        if !same && (ir::operand(s, 1), ir::operand(s, 2)) != (vb, va) {
            return None;
        }
        let greater = match unsafe { LLVMGetICmpPredicate(c) } {
            LLVMIntSGT | LLVMIntSGE => same,
            LLVMIntSLT | LLVMIntSLE => !same,
            _ => return None,
        };
        let (k, x) = if is_a(vb, LLVMIsAConstantInt) {
            (vb, va)
        } else if is_a(va, LLVMIsAConstantInt) {
            (va, vb)
        } else {
            return None;
        };
        Some((greater, ir::const_zext(k).ok()? as u32 as i32 as i64, x))
    }

    /// `min(max(x, -0x8000), 0x7fff)` or `max(min(x, 0x7fff), -0x8000)`:
    /// `x` and the inner select.
    fn clamp16(fx: &Fx, outer: Val) -> Option<(Val, Val)> {
        let (g1, k1, inner) = Self::bound(fx, outer)?;
        let (g2, k2, x) = Self::bound(fx, inner)?;
        let clamp = matches!(
            (g1, k1, g2, k2),
            (false, 0x7fff, true, -0x8000) | (true, -0x8000, false, 0x7fff)
        );
        // The outer select and its compare read the inner select.
        let alone = ir::users(inner)
            .iter()
            .all(|u| *u == outer || *u == ir::operand(outer, 0));
        (clamp && alone).then_some((x, inner))
    }

    /// Whether the sum or difference `inst` has no signed overflow: the IR
    /// says so, or the operands need fewer bits than the width.
    fn no_overflow(inst: Val) -> bool {
        let bits = ir::int_bits(ir::ty(inst));
        let need = |i| Self::sign_bits(ir::operand(inst, i), 8);
        (unsafe { LLVMGetNSW(inst) } != 0) || need(0).max(need(1)) < bits
    }

    /// The bits that the signed value `v` needs, up to the width of `v`,
    /// from the instructions up to `depth` levels above `v`.
    fn sign_bits(v: Val, depth: u32) -> u32 {
        use Opc::*;
        let bits = ir::int_bits(ir::ty(v));
        if is_a(v, LLVMIsAConstantInt) {
            let Ok(z) = ir::const_zext(v) else {
                return bits;
            };
            let c = ((z << (64 - bits)) as i64) >> (64 - bits);
            let lz = if c < 0 {
                (!c).leading_zeros()
            } else {
                c.leading_zeros()
            };
            return 65 - lz;
        }
        if depth == 0 || !is_a(v, LLVMIsAInstruction) {
            return bits;
        }
        let op = |i| Self::sign_bits(ir::operand(v, i), depth - 1);
        let shift = || {
            let s = ir::operand(v, 1);
            is_a(s, LLVMIsAConstantInt)
                .then(|| ir::const_zext(s).ok())
                .flatten()
                .filter(|s| *s < u64::from(bits))
                .map(|s| s as u32)
        };
        let nonneg = |c: Val| {
            is_a(c, LLVMIsAConstantInt)
                && ir::const_zext(c).is_ok_and(|z| bits < 64 && z >> (bits - 1) == 0)
        };
        // A result that needs fewer bits than the width did not wrap.
        let n = match ir::opcode(v) {
            LLVMSExt | LLVMTrunc => op(0),
            LLVMZExt => ir::int_bits(ir::ty(ir::operand(v, 0))) + 1,
            LLVMAdd | LLVMSub => op(0).max(op(1)) + 1,
            LLVMMul => op(0) + op(1),
            LLVMAShr => shift().map_or(bits, |s| op(0).saturating_sub(s).max(1)),
            LLVMShl => shift().map_or(bits, |s| op(0) + s),
            LLVMSelect => op(1).max(op(2)),
            // A non-negative constant bounds a mask and a remainder.
            LLVMAnd | LLVMURem if nonneg(ir::operand(v, 1)) => op(1),
            LLVMAnd | LLVMOr | LLVMXor => op(0).max(op(1)),
            LLVMLShr => shift().filter(|s| *s > 0).map_or(bits, |s| bits - s + 1),
            _ => bits,
        };
        n.min(bits)
    }

    fn compare(&mut self, fx: &mut Fx, cmp: Val) -> Result<&'static str> {
        use Pred::*;
        let mut pred = unsafe { LLVMGetICmpPredicate(cmp) };
        let (mut va, mut vb) = (ir::operand(cmp, 0), ir::operand(cmp, 1));
        // A constant goes second.
        if is_a(va, LLVMIsAConstant) && !is_a(vb, LLVMIsAConstant) {
            (va, vb) = (vb, va);
            pred = match pred {
                LLVMIntUGT => LLVMIntULT,
                LLVMIntUGE => LLVMIntULE,
                LLVMIntULT => LLVMIntUGT,
                LLVMIntULE => LLVMIntUGE,
                LLVMIntSGT => LLVMIntSLT,
                LLVMIntSGE => LLVMIntSLE,
                LLVMIntSLT => LLVMIntSGT,
                LLVMIntSLE => LLVMIntSGE,
                p => p,
            };
        }
        if fx.bittest.contains(&va) {
            let x = self.piece(fx, ir::operand(va, 0))?;
            let mut bit = ir::const_zext(ir::operand(va, 1))?.trailing_zeros();
            // A bit of a 32-bit value is a bit of a half.
            let x = if x.s.bits > 16 {
                let w = fx.wreg(&x);
                if bit >= 16 {
                    bit -= 16;
                    Op::Hi(w)
                } else {
                    Op::Lo(w)
                }
            } else {
                match fx.opnd(&x) {
                    Op::Imm(_) => r(fx.hreg(&x)),
                    x => x,
                }
            };
            fx.emit(Ins::new("testbit", vec![x, Op::Imm(bit as i64)]).keep());
            return Ok(if pred == LLVMIntEQ { "eq1" } else { "neq1" });
        }
        let (a, b) = (self.piece(fx, va)?, self.piece(fx, vb)?);
        let bits = a.s.bits;
        let signed = matches!(pred, LLVMIntSGT | LLVMIntSGE | LLVMIntSLT | LLVMIntSLE);
        let equality = matches!(pred, LLVMIntEQ | LLVMIntNE);
        for (v, p) in [(va, &a), (vb, &b)] {
            if p.s.ptr && !equality && self.m.parity(v) != Some(false) {
                self.byte_address_of(v, "an ordered pointer compare")?;
            }
        }
        let cond = match pred {
            LLVMIntEQ => "eq1",
            LLVMIntNE => "neq1",
            LLVMIntUGT => "gt1u",
            LLVMIntUGE => "ge1u",
            LLVMIntULT => "lt1u",
            LLVMIntULE => "le1u",
            LLVMIntSGT => "gt1",
            LLVMIntSGE => "ge1",
            LLVMIntSLT => "lt1",
            LLVMIntSLE => "le1",
        };
        if bits <= 16 {
            let zero = matches!(b.src, Src::Const(c) if c & mask(bits) == 0);
            let fill = |fx: &mut Fx, p: &Piece| {
                let t = fx.h();
                let s = fx.opnd(p);
                fx.extend16(t, s, bits);
                r(t)
            };
            // Pointers order by byte address.
            let order = |me: &mut Self, fx: &mut Fx, v: Val, p: &Piece| {
                if p.s.ptr && !equality && me.m.parity(v) != Some(false) {
                    r(me.byte_address(fx, p))
                } else if matches!(p.src, Src::Reg(reg) if fx.f.class(reg) == Class::P) {
                    r(fx.hreg(p))
                } else {
                    fx.opnd(p)
                }
            };
            let narrow = signed && bits < 16;
            if zero && (equality || signed) {
                // A move sets the flags of a compare with zero.
                let x = if narrow { fill(fx, &a) } else { fx.opnd(&a) };
                let t = fx.h();
                fx.pin(t);
                fx.emit(Ins::new("move", vec![r(t), x]).keep());
                return Ok(cond);
            }
            let x = if narrow {
                fill(fx, &a)
            } else {
                order(self, fx, va, &a)
            };
            let x = if matches!(x, Op::Imm(_)) {
                r(fx.hreg(&a))
            } else {
                x
            };
            let y = if narrow {
                fill(fx, &b)
            } else {
                order(self, fx, vb, &b)
            };
            // A small constant in a register makes a 24-bit compare,
            // which shares a program word with the branch.
            let y = match (&x, y) {
                (Op::R(_), Op::Imm(v)) if crate::mir::small(v as i16 as i64) => {
                    r(fx.constant(Class::H, v as i16 as i64))
                }
                (_, y) => y,
            };
            fx.e(if signed { "cmp" } else { "cmpu" }, vec![x, y]);
            return Ok(cond);
        }
        if bits <= 32 {
            let ext = |me: &mut Self, fx: &mut Fx, v: Val, p: &Piece| {
                if signed && bits < 32 {
                    let reg = fx.wreg(p);
                    let t = fx.w();
                    fx.extend(t, reg, bits);
                    t
                } else {
                    me.sx(fx, v, p)
                }
            };
            let zero = matches!(b.src, Src::Const(c) if c & mask(bits) == 0);
            if zero && equality {
                // The shift drops the guard byte and sets the flags.
                let x = fx.wreg(&a);
                let t = fx.w40();
                fx.emit(Ins::new("shiftl", vec![r(t), r(x), Op::Imm(8)]).keep());
                return Ok(cond);
            }
            let x = ext(self, fx, va, &a);
            if zero && signed {
                let t = fx.w();
                fx.pin(t);
                fx.emit(Ins::new("move", vec![r(t), r(x)]).keep());
                return Ok(cond);
            }
            let y = ext(self, fx, vb, &b);
            fx.e(if signed { "cmp" } else { "cmpu" }, vec![r(x), r(y)]);
            return Ok(cond);
        }
        let n = a.s.words();
        if equality {
            let (t0, t1) = (fx.h(), fx.h());
            for w in 0..n {
                let t = if w == 0 { t0 } else { t1 };
                let (x, y) = (fx.word(&a, w), fx.word(&b, w));
                fx.e("move", vec![r(t), x]);
                fx.e("xor", vec![r(t), r(t), y]);
                if w > 0 {
                    let mut ins = Ins::new("or", vec![r(t0), r(t0), r(t1)]);
                    ins.keep = w == n - 1;
                    fx.emit(ins);
                }
            }
            fx.pin(t0);
            return Ok(cond);
        }
        if signed && !bits.is_multiple_of(16) {
            bail!("signed compare of i{bits}");
        }
        // x < y leaves a borrow: the sign of the last difference.
        let (x, y, cond) = match pred {
            LLVMIntULT | LLVMIntSLT => (&a, &b, "lt1"),
            LLVMIntUGT | LLVMIntSGT => (&b, &a, "lt1"),
            LLVMIntUGE | LLVMIntSGE => (&a, &b, "ge1"),
            _ => (&b, &a, "ge1"),
        };
        let (t0, t1) = (fx.w(), fx.w());
        fx.pin(t0);
        for w in 0..n {
            let mv = if signed && w == n - 1 {
                "move"
            } else {
                "moveu"
            };
            let (mut xw, mut yw) = (fx.word(x, w), fx.word(y, w));
            if mv == "move" {
                (xw, yw) = (signed_word(xw), signed_word(yw));
            }
            if w == 0 {
                fx.e("moveu", vec![r(t0), xw]);
            } else {
                fx.e("shifta", vec![r(t0), r(t0), Op::Imm(-16)]);
                fx.e(mv, vec![r(t1), xw]);
                fx.e("add", vec![r(t0), r(t0), r(t1)]);
            }
            fx.e(mv, vec![r(t1), yw]);
            let mut ins = Ins::new("sub", vec![r(t0), r(t0), r(t1)]);
            ins.keep = w == n - 1;
            fx.emit(ins);
        }
        Ok(cond)
    }

    // Memory: two source bytes to a data word

    /// A pointer's byte address: twice the word address, plus one for
    /// the upper byte.
    fn byte_address(&mut self, fx: &mut Fx, p: &Piece) -> Reg {
        let t = fx.w();
        let op = fx.opnd(p);
        let op = if matches!(op, Op::R(reg) if fx.f.class(reg) == Class::P) {
            r(fx.hreg(p))
        } else {
            op
        };
        fx.e("moveu", vec![r(t), op]);
        fx.e("shiftl", vec![r(t), r(t), Op::Imm(1)]);
        let d = fx.h();
        fx.e("or", vec![r(d), Op::Lo(t), Op::Hi(t)]);
        d
    }

    /// The pointer for a byte address.
    fn pointer_at_byte(&mut self, fx: &mut Fx, d: Reg, byte: Op) {
        let t = fx.w();
        fx.e("moveu", vec![r(t), byte]);
        fx.e("shiftl", vec![r(t), r(t), Op::Imm(15)]);
        if fx.f.class(d) == Class::P {
            let h = fx.h();
            fx.e("or", vec![r(h), Op::Hi(t), Op::Lo(t)]);
            fx.e("move", vec![r(d), r(h)]);
        } else {
            fx.e("or", vec![r(d), Op::Hi(t), Op::Lo(t)]);
        }
    }

    /// A GEP with constant indices: the base and the byte offset.
    fn const_gep(&self, p: Val) -> Option<(Val, i64)> {
        if !is_a(p, LLVMIsAGetElementPtrInst) {
            return None;
        }
        match self.m.gep_parts(p) {
            Ok((off, vars)) if vars.is_empty() => Some((ir::operand(p, 0), off)),
            _ => None,
        }
    }

    /// Whether `user` only reads or writes memory through pointer `v`.
    fn derefs(user: Val, v: Val) -> bool {
        match ir::opcode(user) {
            Opc::LLVMLoad => true,
            Opc::LLVMStore => ir::operand(user, 1) == v && ir::operand(user, 0) != v,
            _ => false,
        }
    }

    fn access_bytes(&self, user: Val) -> u64 {
        let t = if ir::opcode(user) == Opc::LLVMLoad {
            ir::ty(user)
        } else {
            ir::ty(ir::operand(user, 0))
        };
        self.m.store_size(t)
    }

    /// Where a load or store finds its memory, and whether a byte is the
    /// upper one of its word.
    fn place(&mut self, fx: &mut Fx, p: Val, byte: bool) -> Result<(Mem, bool)> {
        if fx.indexed.contains(&p) {
            let Src::Reg(index) = fx.vals[&p][0] else {
                unreachable!()
            };
            let key = (ir::operand(p, 0), index);
            let base = match fx.bases.get(&key) {
                Some(base) => *base,
                None => {
                    let base = self.piece(fx, key.0)?;
                    let base = fx.preg(&base);
                    fx.bases.insert(key, base);
                    base
                }
            };
            let m = Mem {
                idx: true,
                index: Some(index),
                ..Mem::new(Base::Reg(base), 0)
            };
            return Ok((m, false));
        }
        let (base, k) = match self.const_gep(p) {
            Some((base, k))
                if fx.folded.contains(&p)
                    || fx.again.contains(&p)
                    || self.m.parity(base) == Some(false) =>
            {
                (base, k)
            }
            _ => (p, 0),
        };
        let (words, odd) = (k.div_euclid(2) as i32, k.rem_euclid(2) == 1);
        if let Some(slot) = fx.alloca.get(&base) {
            return Ok((Mem::new(Base::Slot(*slot), words), odd));
        }
        let piece = self.piece(fx, base)?;
        if let Src::Const(c) = piece.src {
            let c = rotr(rotl(c).wrapping_add(k as u128)) as i32;
            if byte && c & 0x8000 != 0 {
                bail!(
                    "a byte access at data address {:#x}: only data words below 0x8000 \
                     have byte addresses; access whole u16 words \
                     (docs/src/content/docs/dev-guide/carmel-cc.md, \"High addresses\")",
                    c
                );
            }
            return Ok(if byte {
                (Mem::new(Base::Abs, c & 0x7fff), c & 0x8000 != 0)
            } else {
                (Mem::new(Base::Abs, c), false)
            });
        }
        let reg = fx.preg(&piece);
        if byte && k == 0 && self.m.parity(base) != Some(false) {
            // The pointer has bit 15 set.
            self.byte_address_of(base, "an access to the upper byte")?;
            let h = fx.h();
            fx.e("move", vec![r(h), r(reg)]);
            fx.e("and", vec![r(h), r(h), Op::Imm(0x7fff)]);
            let t = fx.p();
            fx.e("move", vec![r(t), r(h)]);
            return Ok((Mem::new(Base::Reg(t), 0), true));
        }
        if crate::mir::small(words as i64) {
            return Ok((Mem::new(Base::Reg(reg), words), odd));
        }
        let t = fx.p();
        fx.e("changer", vec![r(t), r(reg), Op::Imm(words as i64)]);
        Ok((Mem::new(Base::Reg(t), 0), odd))
    }

    fn load(&mut self, fx: &mut Fx, inst: Val) -> Result<()> {
        let t = ir::ty(inst);
        let scalars = self.scalars(t)?;
        if scalars.len() != 1 {
            bail!("load of an aggregate");
        }
        let s = scalars[0];
        let size = self.m.store_size(t);
        let (m, odd) = self.place(fx, ir::operand(inst, 0), size == 1)?;
        let dst = fx.vals[&inst][0].clone();
        if size == 1 {
            let Src::Reg(d) = dst else { unreachable!() };
            let w = fx.h();
            fx.e("move", vec![r(w), Op::M(m)]);
            if odd {
                fx.e("shiftl", vec![r(d), r(w), Op::Imm(-8)]);
            }
            if !odd || s.bits < 8 {
                let from = if odd { d } else { w };
                fx.e("and", vec![r(d), r(from), himm(mask(s.bits.min(8)))]);
            }
            return Ok(());
        }
        match dst {
            Src::Reg(d) if s.bits <= 16 => {
                fx.e("move", vec![r(d), Op::M(m)]);
                if !s.bits.is_multiple_of(8) {
                    fx.e("and", vec![r(d), r(d), himm(mask(s.bits))]);
                }
            }
            Src::Reg(d) => {
                fx.e("move", vec![r(d), Op::M(m.long())]);
                if s.bits == 32 {
                    fx.sx.insert(inst);
                } else if !s.bits.is_multiple_of(8) {
                    fx.e("and", vec![Op::Hi(d), Op::Hi(d), himm(mask(s.bits - 16))]);
                }
            }
            Src::Wide(slot) => {
                let n = s.words();
                let mut w = 0;
                while w < n {
                    if n - w >= 2 {
                        let t = fx.w();
                        fx.e("move", vec![r(t), Op::M(m.at(w).long())]);
                        let to = Mem::new(Base::Slot(slot), w).long();
                        fx.e("move", vec![Op::M(to), r(t)]);
                        w += 2;
                    } else {
                        let t = fx.h();
                        fx.e("move", vec![r(t), Op::M(m.at(w))]);
                        fx.e("move", vec![Op::M(Mem::new(Base::Slot(slot), w)), r(t)]);
                        w += 1;
                    }
                }
                if !s.bits.is_multiple_of(16) && !s.bits.is_multiple_of(8) {
                    let top = Op::M(Mem::new(Base::Slot(slot), n - 1));
                    let t = fx.h();
                    fx.e("move", vec![r(t), top.clone()]);
                    fx.e("and", vec![r(t), r(t), himm(mask(s.bits % 16))]);
                    fx.e("move", vec![top, r(t)]);
                }
            }
            _ => unreachable!(),
        }
        Ok(())
    }

    /// `*p = *p op x`
    fn in_place(&mut self, fx: &mut Fx, inst: Val, b: Val, other: Val) -> Result<()> {
        use Opc::*;
        let op = ir::opcode(b);
        let (m, _) = self.place(fx, ir::operand(inst, 1), false)?;
        let y = self.piece(fx, other)?;
        if ir::int_bits(ir::ty(b)) == 32 {
            // `step32`: an add of 1 or of -1.
            let mn = if ir::const_zext(other)? == 1 {
                "inc"
            } else {
                "dec"
            };
            fx.e(mn, vec![Op::Raw("rmw1"), Op::M(m.long())]);
            return Ok(());
        }
        let word = Op::M(m);
        let c = match y.src {
            Src::Const(c) => Some(c & 0xffff),
            _ => None,
        };
        let bit = |c: u128| Op::Imm(c.trailing_zeros() as i64);
        match (op, c) {
            (LLVMOr, Some(c)) if c.is_power_of_two() => {
                fx.e("setbit", vec![word, bit(c)]);
                return Ok(());
            }
            (LLVMAnd, Some(c)) if (c ^ 0xffff).is_power_of_two() => {
                fx.e("clearbit", vec![word, bit(c ^ 0xffff)]);
                return Ok(());
            }
            _ => {}
        }
        let mn = match op {
            LLVMAdd => "add",
            LLVMSub => "sub",
            LLVMAnd => "and",
            LLVMOr => "or",
            _ => "xor",
        };
        // An increment or decrement in memory, e.g., `inc rmw1,*cod_tick_count`.
        if m.base == Base::Abs && matches!((op, c), (LLVMAdd, Some(1) | Some(0xffff))) {
            let mn = if c == Some(1) { "inc" } else { "dec" };
            fx.e(mn, vec![Op::Raw("rmw1"), word]);
            return Ok(());
        }
        if m.base == Base::Abs {
            let t = fx.h();
            let y = fx.opnd(&y);
            fx.e("move", vec![r(t), word.clone()]);
            fx.e(mn, vec![r(t), r(t), y]);
            fx.e("move", vec![word, r(t)]);
            return Ok(());
        }
        match (op, c) {
            (LLVMAdd, Some(1)) | (LLVMSub, Some(0xffff)) => fx.e("inc", vec![word.clone(), word]),
            (LLVMAdd, Some(0xffff)) | (LLVMSub, Some(1)) => fx.e("dec", vec![word.clone(), word]),
            _ => {
                let y = fx.hreg(&y);
                fx.e(mn, vec![word.clone(), word, r(y)]);
            }
        }
        Ok(())
    }

    fn store(&mut self, fx: &mut Fx, inst: Val) -> Result<()> {
        if let Some((b, other)) = fx.in_place.get(&inst).copied() {
            return self.in_place(fx, inst, b, other);
        }
        if let Some(load) = fx.moved.get(&inst).copied() {
            let words = self.m.store_size(ir::ty(load)) as i32 / 2;
            let (from, _) = self.place(fx, ir::operand(load, 0), false)?;
            let (to, _) = self.place(fx, ir::operand(inst, 1), false)?;
            // Every word is read before the first is written, as the
            // load and the store may overlap.
            let mut held = Vec::new();
            let mut w = 0;
            while w < words {
                let long = words - w >= 2;
                let t = if long { fx.w() } else { fx.h() };
                let word = if long { from.at(w).long() } else { from.at(w) };
                fx.e("move", vec![r(t), Op::M(word)]);
                held.push((t, w, long));
                w += 1 + long as i32;
            }
            for (t, w, long) in held {
                let word = if long { to.at(w).long() } else { to.at(w) };
                fx.e("move", vec![Op::M(word), r(t)]);
            }
            return Ok(());
        }
        let v = self.pieces(fx, ir::operand(inst, 0))?;
        if v.len() != 1 {
            bail!("store of an aggregate");
        }
        let v = &v[0];
        let size = self.m.store_size(ir::ty(ir::operand(inst, 0)));
        let (m, odd) = self.place(fx, ir::operand(inst, 1), size == 1)?;
        if size == 1 {
            // The other byte of the word stays.
            let w = fx.h();
            fx.e("move", vec![r(w), Op::M(m)]);
            fx.e(
                "and",
                vec![r(w), r(w), Op::Imm(if odd { 0xff } else { 0xff00 })],
            );
            if odd {
                let up = fx.h();
                let b = r(fx.hreg(v));
                fx.e("shiftl", vec![r(up), b, Op::Imm(8)]);
                fx.e("or", vec![r(w), r(w), r(up)]);
            } else {
                let b = fx.opnd(v);
                fx.e("or", vec![r(w), r(w), b]);
            }
            fx.e("move", vec![Op::M(m), r(w)]);
            return Ok(());
        }
        if v.s.bits <= 16 {
            let b = fx.opnd(v);
            fx.e("move", vec![Op::M(m), b]);
        } else if v.s.bits <= 32 {
            let b = fx.wreg(v);
            fx.e("move", vec![Op::M(m.long()), r(b)]);
        } else {
            let n = v.s.words();
            let mut w = 0;
            while w < n {
                match &v.src {
                    Src::Wide(slot) if n - w >= 2 => {
                        let t = fx.w();
                        let from = Mem::new(Base::Slot(*slot), w).long();
                        fx.e("move", vec![r(t), Op::M(from)]);
                        fx.e("move", vec![Op::M(m.at(w).long()), r(t)]);
                        w += 2;
                    }
                    _ => {
                        let word = fx.word(v, w);
                        fx.e("move", vec![Op::M(m.at(w)), word]);
                        w += 1;
                    }
                }
            }
        }
        Ok(())
    }

    /// An index, sign-extended to 16 bits and multiplied.
    fn index(&mut self, fx: &mut Fx, idx: Val, scale: u64) -> Result<Reg> {
        let p = self.piece(fx, idx)?;
        let i = if p.s.bits < 16 {
            let t = fx.h();
            let s = fx.opnd(&p);
            fx.extend16(t, s, p.s.bits);
            t
        } else {
            fx.low(&p)
        };
        if scale == 1 {
            return Ok(i);
        }
        let t = fx.h();
        if scale.is_power_of_two() {
            fx.e(
                "shiftl",
                vec![r(t), r(i), Op::Imm(scale.trailing_zeros() as i64)],
            );
        } else {
            let (k, wide) = (fx.h(), fx.w());
            fx.e("move", vec![r(k), himm(scale as u128)]);
            fx.e("mpyuu", vec![r(wide), r(i), r(k)]);
            fx.e("move", vec![r(t), Op::Lo(wide)]);
        }
        Ok(t)
    }

    fn gep(&mut self, fx: &mut Fx, inst: Val) -> Result<()> {
        let (off, vars) = self.m.gep_parts(inst)?;
        let Src::Reg(d) = fx.vals[&inst][0] else {
            unreachable!()
        };
        if fx.indexed.contains(&inst) {
            let (idx, scale) = vars[0];
            let i = self.index(fx, idx, scale / 2)?;
            fx.e("move", vec![r(d), r(i)]);
            return Ok(());
        }
        let base = self.piece(fx, ir::operand(inst, 0))?;
        if off % 2 == 0 && vars.iter().all(|(_, scale)| scale % 2 == 0) {
            // Whole words: the pointer moves by half the bytes.
            let b = fx.preg(&base);
            let mut sum: Option<Reg> = None;
            for (idx, scale) in vars {
                let i = self.index(fx, idx, scale / 2)?;
                sum = Some(match sum {
                    None => i,
                    Some(s) => {
                        let t = fx.h();
                        fx.e("add", vec![r(t), r(s), r(i)]);
                        t
                    }
                });
            }
            let words = off / 2;
            match sum {
                None if words == 0 => fx.e("changer", vec![r(d), r(b)]),
                None => fx.e("changer", vec![r(d), r(b), Op::Imm(words)]),
                Some(s) => {
                    fx.e("changer", vec![r(d), r(b), r(s)]);
                    if words != 0 {
                        fx.e("changer", vec![r(d), r(d), Op::Imm(words)]);
                    }
                }
            }
            return Ok(());
        }
        self.byte_address_of(ir::operand(inst, 0), "a byte offset that may be odd")?;
        let bytes = self.byte_address(fx, &base);
        let sum = fx.h();
        fx.e("add", vec![r(sum), r(bytes), himm(off as u128)]);
        for (idx, scale) in vars {
            let i = self.index(fx, idx, scale)?;
            fx.e("add", vec![r(sum), r(sum), r(i)]);
        }
        self.pointer_at_byte(fx, d, r(sum));
        Ok(())
    }

    // Calls

    /// Put a piece in a register of a convention.  A value for an index
    /// register waits in `late` for the code of the other values, which
    /// may change the index registers.
    fn pass(
        &mut self,
        fx: &mut Fx,
        v: Option<Val>,
        p: &Piece,
        loc: Loc,
        late: &mut Vec<(Reg, Reg)>,
    ) -> Result<Vec<Reg>> {
        Ok(match loc {
            Loc::R(n) => {
                fx.set(Reg::R(n), p);
                vec![Reg::R(n)]
            }
            Loc::Rn(n) => {
                let t = fx.pin_h(p);
                late.push((Reg::Rn(n), t));
                vec![Reg::Rn(n)]
            }
            Loc::A(n) if p.s.bits <= 16 => {
                let h = fx.hreg(p);
                fx.e("moveu", vec![r(Reg::A(n)), r(h)]);
                vec![Reg::A(n)]
            }
            Loc::Cond(_) => bail!("a result in the flags"),
            Loc::Al(n) | Loc::Ah(n) => {
                let d = if matches!(loc, Loc::Al(_)) {
                    Reg::Al(n)
                } else {
                    Reg::Ah(n)
                };
                let op = fx.opnd(p);
                fx.e("move", vec![r(d), op]);
                vec![d]
            }
            Loc::A(n) => {
                let d = Reg::A(n);
                let known = v.is_some_and(|v| fx.sx.contains(&v));
                match &p.src {
                    Src::Reg(s) if !known => fx.extend(d, *s, 32),
                    _ => fx.set(d, p),
                }
                vec![d]
            }
            Loc::A01 => {
                let half = |w: i32| Piece {
                    s: Scalar {
                        bits: (p.s.bits - 16 * w as u32).min(32),
                        ptr: false,
                    },
                    src: match &p.src {
                        Src::Wide(slot) => {
                            let m = Mem::new(Base::Slot(*slot), w);
                            Src::Mem(if p.s.bits - 16 * w as u32 > 16 {
                                m.long()
                            } else {
                                m
                            })
                        }
                        Src::Const(v) => Src::Const(v >> (16 * w)),
                        _ => unreachable!(),
                    },
                };
                for (i, w) in [(0, 0), (1, 2)] {
                    let part = half(w);
                    if part.s.bits <= 16 {
                        let op = fx.opnd(&part);
                        fx.e("moveu", vec![r(Reg::A(i)), op]);
                    } else {
                        fx.set(Reg::A(i), &part);
                    }
                }
                vec![Reg::A(0), Reg::A(1)]
            }
            Loc::Stack(_) => bail!("return value does not fit the registers"),
        })
    }

    /// Take a value of up to 16 bits from a register.
    fn small(&mut self, fx: &mut Fx, d: Reg, from: Reg, s: &Scalar, trusted: bool) {
        let half = matches!(from, Reg::Al(_) | Reg::Ah(_));
        if s.bits >= 16 || trusted {
            fx.e("move", vec![r(d), r(from)]);
        } else if half {
            fx.e("and", vec![r(d), r(from), himm(mask(s.bits))]);
        } else {
            fx.e("move", vec![r(d), r(from)]);
            fx.e("and", vec![r(d), r(d), himm(mask(s.bits))]);
        }
    }

    /// Take values that arrive in the registers of a convention.
    fn take(
        &mut self,
        fx: &mut Fx,
        scalars: &[Scalar],
        dst: &[Src],
        locs: &[Loc],
        ret: bool,
        trusted: bool,
    ) -> Result<()> {
        // The flags first, and then the index registers, which the code
        // for the other values may change.
        let mut order: Vec<usize> = (0..locs.len()).collect();
        order.sort_by_key(|i| match locs[*i] {
            Loc::Cond(_) => 0,
            Loc::Rn(7) => 1,
            Loc::Rn(_) => 2,
            _ => 3,
        });
        for i in order {
            let (s, d, loc) = (&scalars[i], &dst[i], locs[i]);
            let pointer = matches!(d, Src::Reg(d) if fx.f.class(*d) == Class::P);
            match (loc, d) {
                (Loc::Cond(cond), Src::Reg(d)) => {
                    let (set, done) = (fx.f.local(), fx.f.local());
                    fx.gotoc(cond, &set);
                    fx.e("move", vec![r(*d), Op::Imm(0)]);
                    fx.goto(&done);
                    fx.label(&set);
                    fx.e("move", vec![r(*d), Op::Imm(1)]);
                    fx.label(&done);
                }
                (Loc::Al(a) | Loc::Ah(a) | Loc::A(a), Src::Reg(d)) if s.bits <= 16 => {
                    let part = if matches!(loc, Loc::Ah(_)) {
                        Reg::Ah(a)
                    } else {
                        Reg::Al(a)
                    };
                    self.small(fx, *d, part, s, trusted);
                }
                (Loc::A(a), Src::Reg(d)) => {
                    fx.e("move", vec![r(*d), r(Reg::A(a))]);
                    if s.bits < 32 && !trusted {
                        fx.e("and", vec![Op::Hi(*d), Op::Hi(*d), himm(mask(s.bits - 16))]);
                    }
                }
                (Loc::A01, Src::Wide(slot)) => {
                    let at = |w| Mem::new(Base::Slot(*slot), w);
                    fx.e("move", vec![Op::M(at(0).long()), r(Reg::A(0))]);
                    if s.words() == 3 {
                        fx.e("move", vec![Op::M(at(2)), r(Reg::Al(1))]);
                    } else {
                        fx.e("move", vec![Op::M(at(2).long()), r(Reg::A(1))]);
                    }
                }
                (Loc::R(n), Src::Reg(d)) if pointer => fx.e("changer", vec![r(*d), r(Reg::R(n))]),
                (Loc::R(n), Src::Reg(d)) => self.small(fx, *d, Reg::R(n), s, trusted),
                (Loc::Rn(n), Src::Reg(d)) if pointer => {
                    let t = fx.h();
                    fx.e("move", vec![r(t), r(Reg::Rn(n))]);
                    fx.e("move", vec![r(*d), r(t)]);
                }
                (Loc::Rn(n), Src::Reg(d)) => self.small(fx, *d, Reg::Rn(n), s, trusted),
                (Loc::Stack(_), _) if ret => bail!("return value does not fit the registers"),
                (Loc::Stack(i), d) => {
                    let m = Mem::new(Base::InArg, i);
                    let src = Src::Mem(if s.bits > 16 && s.bits <= 32 {
                        m.long()
                    } else {
                        m
                    });
                    match d {
                        Src::Reg(d) => fx.set(*d, &Piece { s: *s, src }),
                        Src::Wide(slot) => {
                            for w in 0..s.words() {
                                let t = fx.h();
                                fx.e("move", vec![r(t), Op::M(m.at(w))]);
                                fx.e("move", vec![Op::M(Mem::new(Base::Slot(*slot), w)), r(t)]);
                            }
                        }
                        _ => unreachable!(),
                    }
                }
                _ => unreachable!(),
            }
        }
        Ok(())
    }

    fn call(&mut self, fx: &mut Fx, inst: Val) -> Result<()> {
        let callee = unsafe { LLVMGetCalledValue(inst) };
        let nargs = unsafe { LLVMGetNumArgOperands(inst) };
        let arg = |i| ir::operand(inst, i);
        if is_a(callee, LLVMIsAInlineAsm) {
            let mut len = 0;
            unsafe { LLVMGetInlineAsmAsmString(callee, &mut len) };
            if len != 0 {
                bail!("inline assembly");
            }
            return Ok(());
        }
        let mut target = None;
        let mut trusted = false;
        // The value to call through, the first argument that the callee
        // gets, and the name that selects a binding.
        let mut through = None;
        let mut first = 0;
        let mut convention = None;
        // The words of a result that the IR returns in memory and a
        // binding in registers.
        let mut memory = None;
        if is_a(callee, LLVMIsAFunction) {
            let name = ir::name(callee);
            if name.starts_with("llvm.") {
                if name.contains("trap") {
                    fx.goto(TRAP);
                    return Ok(());
                }
                bail!("unsupported intrinsic {name}");
            }
            if let Some((mn, ecfg)) = kernel::scalar(&name) {
                return self.scalar(fx, inst, mn, ecfg);
            }
            if let Some(k) = kernel::kernel(&name) {
                return self.kernel(fx, inst, &name, &k);
            }
            match name.as_str() {
                // Native access to one 16-bit data word.
                "__carmel_peek" => {
                    let (m, _) = self.place(fx, arg(0), false)?;
                    let Src::Reg(d) = fx.vals[&inst][0] else {
                        unreachable!()
                    };
                    fx.e("move", vec![r(d), Op::M(m)]);
                    return Ok(());
                }
                "__carmel_poke" => {
                    let (m, _) = self.place(fx, arg(0), false)?;
                    let v = self.piece(fx, arg(1))?;
                    let v = fx.opnd(&v);
                    fx.e("move", vec![Op::M(m), v]);
                    return Ok(());
                }
                // A pointer as the number in its register, and back.
                "__carmel_addr" | "__carmel_ptr" => {
                    let v = self.piece(fx, arg(0))?;
                    let Src::Reg(d) = fx.vals[&inst][0] else {
                        unreachable!()
                    };
                    fx.set(d, &v);
                    return Ok(());
                }
                "__carmel_wcopy" | "__carmel_wfill" => return self.words(fx, inst),
                "__carmel_page_read" | "__carmel_page_write" => return self.paged(fx, inst),
                // A function's program address, 32 bits wide.
                "__carmel_code" => {
                    let v = self.piece(fx, arg(0))?;
                    let Src::Reg(d) = fx.vals[&inst][0] else {
                        unreachable!()
                    };
                    match &v.src {
                        Src::Const(c) => fx.load_const(d, (*c & mask(32)) as i64),
                        Src::Lab(l) => fx.push(Ins::new("moveu", vec![r(d), Op::Lab(l.clone())])),
                        _ => {
                            let h = fx.hreg(&v);
                            fx.e("moveu", vec![r(d), r(h)]);
                        }
                    }
                    fx.sx.insert(inst);
                    return Ok(());
                }
                // A peripheral register.
                "__carmel_ext_read" | "__carmel_ext_write" => {
                    let reg = arg(0);
                    if !is_a(reg, LLVMIsAConstantInt) || ir::const_zext(reg)? >= 512 {
                        bail!("{name} needs a constant register number below 512");
                    }
                    // The page changes three instructions after the write,
                    // and the compiler places the accesses.
                    if name == "__carmel_ext_write" && ir::const_zext(reg)? == 0x10 {
                        bail!(
                            "{name}: (ext)0x10 selects the data page, three instructions late; use \
                             __carmel_page_read and __carmel_page_write"
                        );
                    }
                    let ext = Op::Ext(ir::const_zext(reg)? as u16);
                    if name == "__carmel_ext_read" {
                        let Src::Reg(d) = fx.vals[&inst][0] else {
                            unreachable!()
                        };
                        fx.e("move", vec![r(d), ext]);
                    } else {
                        let v = self.piece(fx, arg(1))?;
                        let v = match fx.opnd(&v) {
                            Op::Imm(c) => Op::Imm(c),
                            _ => r(fx.hreg(&v)),
                        };
                        fx.e("move", vec![ext, v]);
                    }
                    return Ok(());
                }
                // The interrupt mask, bit 4 of `pstatus`.
                "__carmel_irq_save" => {
                    let Src::Reg(d) = fx.vals[&inst][0] else {
                        unreachable!()
                    };
                    fx.push(Ins::new("move", vec![r(d), Op::Raw("pstatus")]).keep());
                    fx.push(Ins::new("disi", vec![]));
                    return Ok(());
                }
                // `eni` and not a move: a write to `pstatus` arrives three
                // program words late, behind a `disi` that follows.
                "__carmel_irq_restore" => {
                    let v = self.piece(fx, arg(0))?;
                    let v = r(fx.hreg(&v));
                    let masked = fx.f.local();
                    fx.emit(Ins::new("testbit", vec![v, Op::Imm(4)]).keep());
                    fx.gotoc("neq1", &masked);
                    fx.push(Ins::new("eni", vec![]));
                    fx.label(&masked);
                    return Ok(());
                }
                "__carmel_irq_disable" => {
                    fx.push(Ins::new("disi", vec![]));
                    return Ok(());
                }
                "__carmel_irq_enable" => {
                    fx.push(Ins::new("eni", vec![]));
                    return Ok(());
                }
                _ => {}
            }
            let noreturn =
                ir::has_fn_attr(callee, "noreturn") || ir::has_callsite_attr(inst, "noreturn");
            let bound = self.opts.defines.contains_key(&name);
            // A panic is a trap.
            if noreturn && !bound && (ir::is_declaration(callee) || ir::has_fn_attr(callee, "cold"))
            {
                fx.goto(TRAP);
                return Ok(());
            }
            memory = self.sret(&name, ir::sret_type(inst, true))?;
            first = memory.is_some() as u32;
            if name.starts_with("__carmel_call") {
                // The first argument is the code address.
                let wide = |v: Val| {
                    ir::kind(ir::ty(v)) == Kind::LLVMIntegerTypeKind
                        && ir::int_bits(ir::ty(v)) == 32
                };
                let at = memory.is_some() as u32;
                if nargs <= at || !wide(arg(at)) {
                    bail!("{name} takes the code address, a 32-bit integer, as its first argument");
                }
                through = Some(arg(at));
                first = at + 1;
            } else {
                let code = self.code(callee)?;
                trusted = matches!(code, Op::Lab(_));
                target = Some(code);
            }
            convention = Some(name);
        } else {
            // An integer cast to a function pointer is the program
            // address.
            let cast = if is_a(callee, LLVMIsAConstantExpr) {
                unsafe { LLVMGetConstOpcode(callee) == Opc::LLVMIntToPtr }
            } else {
                is_a(callee, LLVMIsAIntToPtrInst)
            };
            through = Some(if cast { ir::operand(callee, 0) } else { callee });
        }
        let fty = unsafe { LLVMGetCalledFunctionType(inst) };
        if unsafe { LLVMIsFunctionVarArg(fty) } != 0 {
            bail!("variable argument list");
        }
        let mut args = Vec::new();
        for i in first..nargs {
            for p in self.pieces(fx, arg(i))? {
                args.push((arg(i), p));
            }
        }
        let scalars: Vec<Scalar> = args.iter().map(|(_, p)| p.s).collect();
        let results = match &memory {
            Some(words) => words.clone(),
            None => self.scalars(ir::ty(inst))?,
        };
        let conv = self.conv(convention.as_deref(), &scalars, &results)?;
        fx.f.out_words = fx.f.out_words.max(conv.stack);
        for ((_, p), loc) in args.iter().zip(&conv.args) {
            if let Loc::Stack(i) = loc {
                for w in 0..p.s.words() {
                    let word = fx.word(p, w);
                    fx.e("move", vec![Op::M(Mem::new(Base::OutArg, i + w)), word]);
                }
            }
        }
        let mut indirect = None;
        if let Some(v) = through {
            let p = self.piece(fx, v)?;
            let bits = if first == 1 { 32 } else { 16 };
            match &p.src {
                Src::Const(c) => target = Some(Op::Addr((*c & mask(bits)) as u32)),
                Src::Lab(l) => target = Some(Op::Lab(l.clone())),
                _ => {
                    let t = fx.w40();
                    if bits == 32 {
                        let s = fx.wreg(&p);
                        fx.e("move", vec![r(t), r(s)]);
                    } else {
                        let h = fx.low(&p);
                        fx.e("moveu", vec![r(t), r(h)]);
                    }
                    indirect = Some(t);
                }
            }
        }
        let mut uses = Vec::new();
        let mut late = Vec::new();
        for pointers in [true, false] {
            for ((v, p), loc) in args.iter().zip(&conv.args) {
                if matches!(loc, Loc::R(_)) == pointers && !matches!(loc, Loc::Stack(_)) {
                    uses.extend(self.pass(fx, Some(*v), p, *loc, &mut late)?);
                }
            }
        }
        for (index, t) in late {
            fx.push(Ins::new("move", vec![r(index), r(t)]));
        }
        let mut ins = match (target, indirect) {
            (Some(t), _) => Ins::new("call", vec![t]),
            (None, Some(t)) => Ins::new("callabs", vec![r(t)]),
            _ => unreachable!(),
        }
        .tail(",#0");
        ins.uses = uses;
        ins.defs = conv.defs;
        // The callee reads stack arguments in this frame, and a bound
        // callee may read registers that the epilogue restores.
        ins.keep = conv.stack > 0 || conv.bound;
        let page = convention
            .as_deref()
            .and_then(|n| self.opts.bindings.get(n))
            .and_then(|b| b.page);
        if let Some(page) = page {
            Self::select_page(fx, Op::Imm(page.into()));
        }
        fx.push(ins);
        if page.is_some() {
            Self::select_page(fx, Op::Imm(0));
        }
        // A callee that returns with `ecfg` set for ROM callers leaves
        // compiled code its `ecfg` 0 again.
        let ecfg = convention
            .as_deref()
            .and_then(|n| self.opts.bindings.get(n))
            .and_then(|b| b.modes)
            .and_then(|m| m.ecfg_on_return);
        if ecfg.is_some_and(|e| e != 0) {
            fx.push(Ins::new("move", vec![Op::Raw("ecfg"), Op::Imm(0)]));
        }
        fx.consts.clear();
        fx.bases.clear();
        if memory.is_some() {
            let dst: Vec<Src> = results
                .iter()
                .map(|s| Src::Reg(if s.bits > 16 { fx.w() } else { fx.h() }))
                .collect();
            self.take(fx, &results, &dst, &conv.rets, true, false)?;
            let (m, _) = self.place(fx, arg(0), false)?;
            let mut at = 0;
            for (s, d) in results.iter().zip(&dst) {
                let Src::Reg(d) = d else { unreachable!() };
                let word = if s.bits > 16 {
                    m.at(at).long()
                } else {
                    m.at(at)
                };
                fx.e("move", vec![Op::M(word), r(*d)]);
                at += s.words();
            }
        } else if let Some(dst) = fx.vals.get(&inst).cloned() {
            self.take(fx, &results, &dst, &conv.rets, true, trusted)?;
            if trusted && results.len() == 1 && results[0].bits == 32 {
                fx.sx.insert(inst);
            }
        }
        Ok(())
    }

    /// A loop of `kernel.rs`: the arguments go to the loop's registers,
    /// as for a call with a binding, and the loop's words follow.  The
    /// first word reads the arguments and changes the loop's registers.
    fn kernel(&mut self, fx: &mut Fx, inst: Val, name: &str, k: &kernel::Kernel) -> Result<()> {
        let nargs = unsafe { LLVMGetNumArgOperands(inst) };
        let mut args = Vec::new();
        for i in 0..nargs {
            let v = ir::operand(inst, i);
            for p in self.pieces(fx, v)? {
                args.push((v, p));
            }
        }
        let results = self.scalars(ir::ty(inst))?;
        if args.len() != k.args.len() || results.len() != k.rets.len() {
            bail!(
                "{name} takes {} scalar arguments and returns {} scalars",
                k.args.len(),
                k.rets.len()
            );
        }
        for ((_, p), reg) in args.iter().zip(k.args) {
            let room = if matches!(reg, Reg::A(_)) { 32 } else { 16 };
            if p.s.bits > room {
                bail!("{name}: an argument does not fit {}", reg_text(*reg));
            }
        }
        let mut uses = Vec::new();
        let mut late = Vec::new();
        for pointers in [true, false] {
            for ((v, p), reg) in args.iter().zip(k.args) {
                if matches!(reg, Reg::R(_)) == pointers {
                    uses.extend(self.pass(fx, Some(*v), p, loc_of(*reg), &mut late)?);
                }
            }
        }
        for (index, t) in late {
            fx.push(Ins::new("move", vec![r(index), r(t)]));
        }
        for def in k.defs() {
            let value = def.value().with_context(|| {
                format!(
                    "{name} references the CLIW definition `{}`, which the table of --cliw lacks",
                    def.name()
                )
            })?;
            self.cliw.insert(def, value);
        }
        let end = fx.f.local();
        let mut first = true;
        for line in k.lines(&end) {
            let mut ins = match line {
                kernel::Line::Word(text) => Ins::word(text),
                kernel::Line::Label(l) => Ins::label(l),
            };
            if first {
                ins.uses = std::mem::take(&mut uses);
                ins.defs = k.clobbers.to_vec();
                first = false;
            }
            fx.push(ins);
        }
        fx.consts.clear();
        fx.bases.clear();
        if let Some(dst) = fx.vals.get(&inst).cloned() {
            let locs: Vec<Loc> = k.rets.iter().map(|reg| loc_of(*reg)).collect();
            self.take(fx, &results, &dst, &locs, true, true)?;
            // A sum saturated to 32 bits is sign-extended.
            if name.ends_with("_sat32") {
                fx.sx.insert(inst);
            }
        }
        if let Some((more, regs)) = k.more {
            // The registers go to the companion's values right behind the
            // sequence, and the companion's call compiles to nothing.
            let mut next = unsafe { LLVMGetNextInstruction(inst) };
            while !next.is_null()
                && !(ir::opcode(next) == Opc::LLVMCall
                    && ir::name(unsafe { LLVMGetCalledValue(next) }) == more)
            {
                next = unsafe { LLVMGetNextInstruction(next) };
            }
            if next.is_null() {
                bail!("{name}: a call of {more} must follow in the block");
            }
            if let Some(dst) = fx.vals.get(&next).cloned() {
                let results = self.scalars(ir::ty(next))?;
                let locs: Vec<Loc> = regs.iter().map(|reg| loc_of(*reg)).collect();
                self.take(fx, &results, &dst, &locs, true, true)?;
            }
            fx.folded.insert(next);
        }
        Ok(())
    }

    /// An operation of `kernel::scalar`, in the mode `ecfg`.  A 32-bit
    /// operand takes part with 40 bits, so it is sign-extended first.
    fn scalar(&mut self, fx: &mut Fx, inst: Val, mn: &'static str, ecfg: Option<u8>) -> Result<()> {
        let nargs = unsafe { LLVMGetNumArgOperands(inst) };
        let mut args = Vec::new();
        for i in 0..nargs {
            let v = ir::operand(inst, i);
            args.push((v, self.piece(fx, v)?));
        }
        let Some(Src::Reg(d)) = fx.vals.get(&inst).and_then(|v| v.first()).cloned() else {
            bail!("{mn}: the result is not a register");
        };
        let wide = fx.f.class(d) == Class::W;
        let ops = match (mn, args.as_slice()) {
            ("add" | "sub", [(va, a), (vb, b)]) if wide => {
                let (x, y) = (self.sx(fx, *va, a), self.sx(fx, *vb, b));
                vec![r(d), r(x), r(y)]
            }
            ("add" | "sub", [(_, a), (_, b)]) => {
                let x = fx.hreg(a);
                vec![r(d), r(x), fx.opnd(b)]
            }
            ("abs", [(_, a)]) => vec![r(d), r(fx.hreg(a))],
            ("shifta", [(va, a), (_, n)]) => {
                let x = self.sx(fx, *va, a);
                let n = match n.src {
                    Src::Const(k) if (-16..=16).contains(&(k as i16)) => Op::Imm(k as i16 as i64),
                    _ => r(fx.hreg(n)),
                };
                vec![r(d), r(x), n]
            }
            ("exp", [(va, a)]) => vec![r(d), r(self.sx(fx, *va, a))],
            ("exp", [(va, a), (vb, b), (vc, c)]) => {
                let (x, y, z) = (
                    self.sx(fx, *va, a),
                    self.sx(fx, *vb, b),
                    self.sx(fx, *vc, c),
                );
                let t = fx.w40();
                fx.e("add", vec![r(t), r(x), r(y)]);
                fx.e("add", vec![r(t), r(t), r(z)]);
                vec![r(d), r(t)]
            }
            ("macr", [(va, a), (_, x), (_, y)]) => {
                let acc = self.sx(fx, *va, a);
                let t = fx.w40();
                fx.e("move", vec![r(t), r(acc)]);
                let (x, y) = (fx.hreg(x), fx.hreg(y));
                let mut ins = Ins::new(mn, vec![r(t), r(x), r(y)]);
                ins.ecfg = ecfg;
                fx.emit(ins);
                fx.e("move", vec![r(d), Op::Hi(t)]);
                return Ok(());
            }
            _ => bail!("{mn}: unexpected operands"),
        };
        let mut ins = Ins::new(mn, ops);
        ins.ecfg = ecfg;
        fx.emit(ins);
        if wide {
            fx.sx.insert(inst);
        }
        Ok(())
    }

    /// The words of a result that the IR returns through a pointer and
    /// the function's binding returns in registers.
    fn sret(&self, name: &str, buffer: Option<Ty>) -> Result<Option<Vec<Scalar>>> {
        let (Some(buffer), Some(places)) = (
            buffer,
            self.opts.bindings.get(name).and_then(|b| b.ret.as_ref()),
        ) else {
            return Ok(None);
        };
        let words: Vec<Scalar> = places
            .iter()
            .map(|place| Scalar {
                bits: if matches!(place, Place::Reg(Reg::A(_))) {
                    32
                } else {
                    16
                },
                ptr: false,
            })
            .collect();
        let (have, named) = (
            self.words_of(buffer) as i32,
            words.iter().map(|s| s.words()).sum::<i32>(),
        );
        if have != named {
            bail!(
                "the binding of {name} returns {named} words, and the function's result has {have}"
            );
        }
        Ok(Some(words))
    }

    /// The registers of a function's arguments and results: the binding's
    /// where the function has one, and the convention's.
    fn conv(&self, name: Option<&str>, args: &[Scalar], rets: &[Scalar]) -> Result<Conv> {
        let (mut arg_locs, mut stack) = assign(args, false);
        let (mut ret_locs, _) = assign(rets, true);
        let mut defs = unit_set(&CLOBBERED);
        let binding = name.and_then(|n| self.opts.bindings.get(n).map(|b| (n, b)));
        if let Some((name, b)) = binding {
            let check = |s: &Scalar, reg: Reg| {
                let room = if matches!(reg, Reg::A(_)) { 32 } else { 16 };
                if s.bits > room {
                    bail!(
                        "the binding of {name} puts a value of {} bits in {}",
                        s.bits,
                        reg_text(reg)
                    );
                }
                Ok(())
            };
            let count = |what: &str, named: usize, have: usize| {
                if named != have {
                    bail!(
                        "the binding of {name} names {named} {what} registers, and the function has {have} {what} scalars"
                    );
                }
                Ok(())
            };
            if let Some(regs) = &b.args {
                count("argument", regs.len(), args.len())?;
                for (s, reg) in args.iter().zip(regs) {
                    check(s, *reg)?;
                }
                arg_locs = regs.iter().map(|reg| loc_of(*reg)).collect();
                stack = 0;
            }
            for u in b.preserves.iter().flat_map(|reg| units(*reg)) {
                defs[u] = false;
            }
            for u in b.clobbers.iter().flat_map(|reg| units(*reg)) {
                defs[u] = true;
            }
            if let Some(places) = &b.ret {
                count("result", places.len(), rets.len())?;
                ret_locs.clear();
                for (s, place) in rets.iter().zip(places) {
                    ret_locs.push(match place {
                        Place::Reg(reg) => {
                            check(s, *reg)?;
                            for u in units(*reg) {
                                defs[u] = true;
                            }
                            loc_of(*reg)
                        }
                        Place::Cond(cond) => {
                            check(s, Reg::Al(0))?;
                            Loc::Cond(cond)
                        }
                    });
                }
            }
        }
        Ok(Conv {
            args: arg_locs,
            stack,
            rets: ret_locs,
            defs: regs_of(&defs),
            bound: binding.is_some(),
        })
    }

    /// The units that a function restores when the function changes them.
    fn preserved(&self, name: &str) -> [bool; UNITS] {
        let mut set = unit_set(&PRESERVED);
        if let Some(b) = self.opts.bindings.get(name) {
            for u in b.preserves.iter().flat_map(|reg| units(*reg)) {
                set[u] = true;
            }
            let results = b.ret.iter().flatten().filter_map(|place| match place {
                Place::Reg(reg) => Some(*reg),
                Place::Cond(_) => None,
            });
            for u in b.clobbers.iter().copied().chain(results).flat_map(units) {
                set[u] = false;
            }
        }
        set
    }

    /// Copy or fill whole words with a repeated move.
    fn words(&mut self, fx: &mut Fx, inst: Val) -> Result<()> {
        let arg = |i| ir::operand(inst, i);
        let copy = ir::name(unsafe { LLVMGetCalledValue(inst) }) == "__carmel_wcopy";
        let count = arg(2);
        let n = if is_a(count, LLVMIsAConstantInt) {
            ir::const_zext(count)? as i32
        } else {
            -1
        };
        if copy && (0..=2).contains(&n) {
            let (d, _) = self.place(fx, arg(0), false)?;
            let (s, _) = self.place(fx, arg(1), false)?;
            for w in 0..n {
                fx.e("move", vec![Op::M(d.at(w)), Op::M(s.at(w))]);
            }
            return Ok(());
        }
        let walker = |me: &mut Self, fx: &mut Fx, v: Val| -> Result<Reg> {
            let p = me.piece(fx, v)?;
            let t = fx.p();
            fx.pin(t);
            fx.set(t, &p);
            Ok(t)
        };
        let post = |reg| {
            Op::M(Mem {
                post: true,
                ..Mem::new(Base::Reg(reg), 0)
            })
        };
        let d = walker(self, fx, arg(0))?;
        let src = if copy {
            post(walker(self, fx, arg(1))?)
        } else {
            let v = self.piece(fx, arg(1))?;
            r(fx.pin_h(&v))
        };
        let k = match n {
            n if n < 0 => {
                let c = self.piece(fx, count)?;
                let k = fx.p();
                fx.pin(k);
                fx.set(k, &c);
                Some(k)
            }
            _ => None,
        };
        Self::repeat(fx, n, k, post(d), src, copy);
        Ok(())
    }

    /// `n` times `move dst,src`, or as often as the pointer register `k`
    /// says.
    fn repeat(fx: &mut Fx, n: i32, k: Option<Reg>, dst: Op, src: Op, copy: bool) {
        if let Some(k) = k {
            // The count in a pointer register: three words run once, and
            // the fourth repeats.  The word after is a parallel pair,
            // which runs in full after a count of either parity.
            let alone = |mn: &'static str, ops: Vec<Op>| {
                let mut ins = Ins::new(mn, ops);
                ins.alone = true;
                ins
            };
            fx.push(alone("repeat", vec![r(k)]));
            for _ in 0..3 {
                fx.push(alone("nop", vec![]));
            }
            fx.push(alone("move", vec![dst, src]));
            fx.push(alone("nop", vec![]));
            return;
        }
        // The words of a copy do not overlap.
        fx.copies += 1;
        let mut left = n;
        while left > 0 {
            // After an even count, the chip skipped the odd half of the
            // next program word.
            let chunk = (left.min(255) - 1) | 1;
            if chunk > 1 {
                let mut rep = Ins::new("repeat", vec![Op::Imm(chunk as i64)]);
                rep.glue = true;
                fx.push(rep);
            }
            let mut ins = Ins::new("move", vec![dst.clone(), src.clone()]);
            ins.copy = if copy { fx.copies } else { 0 };
            fx.push(ins);
            left -= chunk;
        }
    }

    /// A copy between a data page and page 0.  A write to `(ext)0x10`
    /// selects the page three instructions later, for every access to a
    /// paged address, so three words pass before the copy and before the
    /// code behind the copy.
    fn paged(&mut self, fx: &mut Fx, inst: Val) -> Result<()> {
        let arg = |i| ir::operand(inst, i);
        let page = self.piece(fx, arg(0))?;
        let page = match fx.opnd(&page) {
            Op::Imm(c) => Op::Imm(c),
            _ => r(fx.pin_h(&page)),
        };
        let mut walker = |v: Val| -> Result<Op> {
            let p = self.piece(fx, v)?;
            let t = fx.p();
            fx.pin(t);
            fx.set(t, &p);
            Ok(Op::M(Mem {
                post: true,
                ..Mem::new(Base::Reg(t), 0)
            }))
        };
        let (dst, src) = (walker(arg(1))?, walker(arg(2))?);
        let count = arg(3);
        let n = match is_a(count, LLVMIsAConstantInt) {
            true => ir::const_zext(count)? as i32,
            false => -1,
        };
        let k = match n {
            n if n < 0 => {
                let c = self.piece(fx, count)?;
                let k = fx.p();
                fx.pin(k);
                fx.set(k, &c);
                Some(k)
            }
            _ => None,
        };
        Self::select_page(fx, page);
        Self::repeat(fx, n, k, dst, src, true);
        Self::select_page(fx, Op::Imm(0));
        Ok(())
    }

    /// Select a data page, which the third instruction behind sees.
    fn select_page(fx: &mut Fx, page: Op) {
        fx.e("move", vec![Op::Ext(0x10), page]);
        for _ in 0..3 {
            let mut nop = Ins::new("nop", vec![]);
            nop.alone = true;
            fx.push(nop);
        }
    }

    fn ret(&mut self, fx: &mut Fx, inst: Val) -> Result<()> {
        let mut uses = Vec::new();
        let returned = match &fx.memory {
            Some((slot, words)) => {
                let mut at = 0;
                let pieces = words.iter().map(|s| {
                    let m = Mem::new(Base::Slot(*slot), at);
                    at += s.words();
                    Piece {
                        s: *s,
                        src: Src::Mem(if s.bits > 16 { m.long() } else { m }),
                    }
                });
                Some((pieces.collect(), None))
            }
            None if ir::num_operands(inst) == 1 => {
                let v = ir::operand(inst, 0);
                let ps: Vec<Piece> = self.pieces(fx, v)?;
                let whole = (ps.len() == 1).then_some(v);
                Some((ps, whole))
            }
            None => None,
        };
        if let Some((ps, whole)) = returned {
            let locs = fx.rets.clone();
            let mut late = Vec::new();
            for pointers in [true, false] {
                for (p, loc) in ps.iter().zip(&locs) {
                    if matches!(loc, Loc::R(_)) == pointers {
                        uses.extend(self.pass(fx, whole, p, *loc, &mut late)?);
                    }
                }
            }
            for (index, t) in late {
                fx.push(Ins::new("move", vec![r(index), r(t)]));
            }
        }
        let mut ins = Ins::new("ret", vec![]);
        ins.uses = uses;
        fx.push(ins);
        Ok(())
    }

    // Functions

    /// Whether a global lies below data address 0x8000.
    fn low_global(&self, g: Val) -> bool {
        match ir::is_declaration(g) {
            true => self
                .opts
                .defines
                .get(&ir::name(g))
                .is_some_and(|a| *a < 0x8000),
            false => self.opts.data_base < 0x8000,
        }
    }

    /// Refuse an operation on the byte address of `p` unless every word
    /// that `p` reaches lies below 0x8000, where words have byte addresses.
    fn byte_address_of(&self, p: Val, what: &str) -> Result<()> {
        if self.opts.low_data
            || legalize::low(p, &|g| self.low_global(g), &|g| self.roots.contains(&g))
        {
            return Ok(());
        }
        bail!(
            "{what} takes the byte address of {}, which only data words below 0x8000 have, \
             and the address may lie above; index and compare whole u16 words \
             (docs/src/content/docs/dev-guide/carmel-cc.md, \"High addresses\")",
            ir::show(p)
        )
    }

    fn function(&mut self, f: Val) -> Result<()> {
        // Data address 0 is memory.  Without the attribute, the optimizer
        // takes a pointer that the code reads through for another address
        // and drops a later test for 0.
        if !ir::has_fn_attr(f, "null_pointer_is_valid") {
            bail!(
                "the function lacks null_pointer_is_valid, so the optimizer may have dropped \
                 tests for data address 0; build with RUSTFLAGS \
                 -Cllvm-args=-force-attribute=null_pointer_is_valid, or with clang \
                 -fno-delete-null-pointer-checks"
            );
        }
        let low_data = self.opts.low_data;
        legalize::legalize(self.m, f, low_data, &|g| self.low_global(g), &|g| {
            self.roots.contains(&g)
        })?;
        let label = self.fn_labels[&f].clone();
        let mut fx = Fx {
            f: Func::new(ir::name(f), label.clone()),
            vals: HashMap::new(),
            alloca: HashMap::new(),
            labels: HashMap::new(),
            depth: HashMap::new(),
            fused: HashMap::new(),
            recompare: HashSet::new(),
            bittest: HashSet::new(),
            folded: HashSet::new(),
            lazy: HashSet::new(),
            indexed: HashSet::new(),
            again: HashSet::new(),
            in_place: HashMap::new(),
            covered: HashSet::new(),
            fields: HashMap::new(),
            clamps: HashMap::new(),
            loops: HashMap::new(),
            inserts: HashMap::new(),
            moved: HashMap::new(),
            consts: HashMap::new(),
            bases: HashMap::new(),
            sx: HashSet::new(),
            stubs: Vec::new(),
            external: !ir::linkage_is_local(f),
            rets: Vec::new(),
            copies: 0,
            memory: None,
            now: 0,
        };
        let blocks = ir::blocks(f);
        let insts: Vec<Vec<Val>> = blocks.iter().map(|b| ir::instructions(*b)).collect();
        let mut pos = HashMap::new();
        let block_index: HashMap<Block, usize> =
            blocks.iter().enumerate().map(|(i, b)| (*b, i)).collect();
        for (bi, block) in insts.iter().enumerate() {
            fx.labels.insert(blocks[bi], format!("{label}_b{bi}"));
            for (ii, v) in block.iter().enumerate() {
                pos.insert(*v, (bi, ii));
            }
        }
        // A branch backward closes a loop over the blocks between.
        let mut depth = vec![0u32; blocks.len()];
        for (bi, block) in insts.iter().enumerate() {
            for to in block.last().map(|t| ir::successors(*t)).unwrap_or_default() {
                let ti = block_index[&to];
                if ti <= bi {
                    for d in &mut depth[ti..=bi] {
                        *d += 1;
                    }
                }
            }
        }
        for (b, d) in blocks.iter().zip(&depth) {
            fx.depth.insert(*b, *d);
        }
        let all = || insts.iter().flatten().copied();

        for v in all() {
            if let Some((base, k)) = self.const_gep(v) {
                let near = is_a(base, LLVMIsAAllocaInst)
                    || is_a(base, LLVMIsAConstant)
                    || crate::mir::small(k.div_euclid(2));
                let users = ir::users(v);
                let fits = users.iter().all(|u| {
                    Self::derefs(*u, v)
                        && if self.access_bytes(*u) == 1 {
                            self.m.parity(base) == Some(false)
                        } else {
                            k % 2 == 0
                        }
                });
                if near && fits {
                    fx.folded.insert(v);
                }
            }
            if is_a(v, LLVMIsAICmpInst) {
                let users = ir::users(v);
                if users.len() == 1
                    && pos[&users[0]].0 == pos[&v].0
                    && (is_a(users[0], LLVMIsACondBrInst)
                        || is_a(users[0], LLVMIsASelectInst) && ir::operand(users[0], 0) == v)
                {
                    fx.fused.insert(v, users[0]);
                } else if (2..=3).contains(&users.len())
                    && users.iter().all(|u| {
                        is_a(*u, LLVMIsACondBrInst)
                            || is_a(*u, LLVMIsASelectInst) && ir::operand(*u, 0) == v
                    })
                {
                    fx.recompare.insert(v);
                }
            }
        }
        for v in all() {
            // An integer cast to a function pointer for calls only: the
            // calls take the integer.
            if ir::opcode(v) == Opc::LLVMIntToPtr
                && ir::users(v).iter().all(|u| {
                    ir::opcode(*u) == Opc::LLVMCall
                        && unsafe { LLVMGetCalledValue(*u) } == v
                        && (0..unsafe { LLVMGetNumArgOperands(*u) })
                            .all(|i| ir::operand(*u, i) != v)
                })
            {
                fx.covered.insert(v);
            }
        }
        for v in all() {
            // `x & bit` compared with zero is a test of the bit.
            let users = ir::users(v);
            if ir::opcode(v) == Opc::LLVMAnd
                && ir::int_bits(ir::ty(v)) <= 32
                && users.len() == 1
                && (fx.fused.contains_key(&users[0]) || fx.recompare.contains(&users[0]))
                && pos[&users[0]].0 == pos[&v].0
                && ir::operand(users[0], 0) == v
                && is_a(ir::operand(v, 1), LLVMIsAConstantInt)
                && ir::const_zext(ir::operand(v, 1))?.is_power_of_two()
                && is_a(ir::operand(users[0], 1), LLVMIsAConstantInt)
                && ir::const_zext(ir::operand(users[0], 1))? == 0
                && matches!(
                    unsafe { LLVMGetICmpPredicate(users[0]) },
                    Pred::LLVMIntEQ | Pred::LLVMIntNE
                )
            {
                fx.bittest.insert(v);
            }
        }
        for v in all() {
            if is_a(v, LLVMIsAAllocaInst) {
                let count = ir::operand(v, 0);
                if !is_a(count, LLVMIsAConstantInt) {
                    bail!("alloca of a variable size");
                }
                let bytes =
                    self.m.alloc_size(unsafe { LLVMGetAllocatedType(v) }) * ir::const_zext(count)?;
                let private = ir::users(v)
                    .iter()
                    .all(|u| Self::derefs(*u, v) || fx.folded.contains(u));
                if private {
                    fx.folded.insert(v);
                }
                let slot = fx.f.slot(bytes.div_ceil(2).max(1) as i32, !private);
                fx.alloca.insert(v, slot);
            }
        }
        let order: HashMap<Val, usize> = all().enumerate().map(|(i, v)| (v, i)).collect();
        let calls: Vec<usize> = all()
            .filter(|v| ir::opcode(*v) == Opc::LLVMCall)
            .map(|v| order[&v])
            .collect();
        for v in all() {
            if fx.folded.contains(&v) || !is_a(v, LLVMIsAGetElementPtrInst) {
                continue;
            }
            let users = ir::users(v);
            let base = ir::operand(v, 0);
            let plain = !is_a(base, LLVMIsAAllocaInst) && !is_a(base, LLVMIsAConstant);
            let (off, vars) = self.m.gep_parts(v)?;
            if plain && vars.is_empty() && off % 2 == 0 {
                // Computing the address again costs less than keeping the
                // address over a call.
                let last = users.iter().map(|u| order[u]).max().unwrap_or(0);
                let over_call = calls.iter().any(|c| order[&v] < *c && *c < last);
                let phi = users.iter().any(|u| is_a(*u, LLVMIsAPHINode));
                if !phi && (users.len() == 1 || users.len() == 2 && over_call) {
                    fx.again.insert(v);
                }
            }
            let word = |u: &Val| {
                Self::derefs(*u, v)
                    && pos[u].0 == pos[&v].0
                    && matches!(self.access_bytes(*u), 2 | 4)
                    && ir::kind(ir::ty(if ir::opcode(*u) == Opc::LLVMLoad {
                        *u
                    } else {
                        ir::operand(*u, 0)
                    })) != Kind::LLVMStructTypeKind
            };
            if !fx.folded.contains(&base)
                && off == 0
                && matches!(vars.as_slice(), [(_, scale)] if scale % 2 == 0)
                && !users.is_empty()
                && users.iter().all(word)
            {
                fx.indexed.insert(v);
            }
        }
        // A load with one user in its block, and no store or call between,
        // is read from memory by the user.
        for v in all() {
            if ir::opcode(v) != Opc::LLVMLoad || ir::is_volatile(v) {
                continue;
            }
            let t = ir::ty(v);
            let size = self.m.store_size(t);
            let simple = matches!(ir::kind(t), Kind::LLVMIntegerTypeKind if matches!(ir::int_bits(t), 16 | 32))
                || ir::kind(t) == Kind::LLVMPointerTypeKind;
            let users = ir::users(v);
            if !simple
                || size < 2
                || users.len() != 1
                || size > 2 && fx.indexed.contains(&ir::operand(v, 0))
            {
                continue;
            }
            let u = users[0];
            let (bi, ii) = pos[&v];
            if pos[&u].0 != bi {
                continue;
            }
            // A compare made again at each user reads the value each time.
            if fx.recompare.contains(&u)
                || fx.bittest.contains(&u) && fx.recompare.contains(&ir::users(u)[0])
            {
                continue;
            }
            use Opc::*;
            let ok = match ir::opcode(u) {
                LLVMAdd | LLVMSub | LLVMAnd | LLVMOr | LLVMXor | LLVMICmp | LLVMZExt | LLVMSExt
                | LLVMRet | LLVMTrunc => true,
                LLVMStore => ir::operand(u, 0) == v,
                _ => false,
            };
            // Where the user reads its operands.
            let mut at = u;
            if fx.bittest.contains(&at) {
                at = ir::users(at)[0];
            }
            if let Some(absorber) = fx.fused.get(&at) {
                at = *absorber;
            }
            let end = pos[&at].1;
            let clobbered = insts[bi][ii + 1..end]
                .iter()
                .any(|x| matches!(ir::opcode(*x), LLVMStore | LLVMCall));
            if ok && !clobbered {
                fx.lazy.insert(v);
            }
        }

        // A wide load that one store writes back moves from memory to
        // memory.
        for v in all() {
            let t = ir::ty(v);
            if ir::opcode(v) != Opc::LLVMLoad
                || ir::is_volatile(v)
                || ir::kind(t) != Kind::LLVMIntegerTypeKind
                || !matches!(ir::int_bits(t), 48 | 64)
                || fx.indexed.contains(&ir::operand(v, 0))
            {
                continue;
            }
            let (bi, ii) = pos[&v];
            if let [u] = ir::users(v).as_slice()
                && ir::opcode(*u) == Opc::LLVMStore
                && ir::operand(*u, 0) == v
                && !ir::is_volatile(*u)
                && pos[u].0 == bi
                && !fx.indexed.contains(&ir::operand(*u, 1))
                && !insts[bi][ii + 1..pos[u].1]
                    .iter()
                    .any(|x| matches!(ir::opcode(*x), Opc::LLVMStore | Opc::LLVMCall))
            {
                fx.moved.insert(*u, v);
                fx.covered.insert(v);
            }
        }

        // `*p = *p op x` works on the word in place.
        for v in all() {
            if ir::opcode(v) != Opc::LLVMStore || ir::is_volatile(v) {
                continue;
            }
            let (b, p) = (ir::operand(v, 0), ir::operand(v, 1));
            use Opc::*;
            if !is_a(b, LLVMIsAInstruction)
                || !matches!(
                    ir::opcode(b),
                    LLVMAdd | LLVMSub | LLVMAnd | LLVMOr | LLVMXor
                )
                || ir::kind(ir::ty(b)) != Kind::LLVMIntegerTypeKind
                || !(ir::int_bits(ir::ty(b)) == 16 || step32(b))
                || ir::users(b).len() != 1
                || pos[&b].0 != pos[&v].0
                || fx.indexed.contains(&p)
            {
                continue;
            }
            let side = |i: u32| {
                let l = ir::operand(b, i);
                let ok = is_a(l, LLVMIsAInstruction)
                    && ir::opcode(l) == LLVMLoad
                    && ir::operand(l, 0) == p
                    && !ir::is_volatile(l)
                    && ir::alignment(l) >= 2
                    && ir::alignment(v) >= 2
                    && ir::users(l).len() == 1
                    && pos[&l].0 == pos[&v].0
                    && !insts[pos[&v].0][pos[&l].1 + 1..pos[&v].1]
                        .iter()
                        .any(|x| matches!(ir::opcode(*x), LLVMStore | LLVMCall));
                ok.then_some(l)
            };
            let found = side(0).map(|l| (l, ir::operand(b, 1))).or_else(|| {
                (ir::opcode(b) != LLVMSub)
                    .then(|| side(1).map(|l| (l, ir::operand(b, 0))))
                    .flatten()
            });
            if let Some((l, other)) = found
                && !fx.lazy.contains(&other)
            {
                fx.in_place.insert(v, (b, other));
                fx.covered.insert(b);
                fx.covered.insert(l);
                fx.lazy.remove(&l);
            }
        }

        // A block that counts down to 0 and loops to itself runs under
        // `bkrep`.
        for (bi, block) in blocks.iter().enumerate() {
            if let Some((init, cmp, covered)) = Self::counted_loop(*block, &insts[bi]) {
                fx.covered.extend(covered);
                fx.fused.remove(&cmp);
                fx.recompare.remove(&cmp);
                let (body, end) = (fx.f.local(), fx.f.local());
                fx.loops.insert(*block, (init, body, end));
            }
        }

        // A field of a 16-bit value is one `extractz` from the value.
        for v in all() {
            if ir::opcode(v) != Opc::LLVMAnd
                || ir::int_bits(ir::ty(v)) != 16
                || fx.covered.contains(&v)
                || fx.bittest.contains(&v)
            {
                continue;
            }
            let (s, m) = (ir::operand(v, 0), ir::operand(v, 1));
            if !is_a(m, LLVMIsAConstantInt)
                || !is_a(s, LLVMIsAInstruction)
                || ir::opcode(s) != Opc::LLVMLShr
                || !is_a(ir::operand(s, 1), LLVMIsAConstantInt)
                || ir::users(s).len() != 1
                || pos[&s].0 != pos[&v].0
            {
                continue;
            }
            let (mask, k) = (ir::const_zext(m)?, ir::const_zext(ir::operand(s, 1))?);
            let width = u64::from((mask + 1).trailing_zeros());
            if mask != 0 && (mask + 1).is_power_of_two() && k > 0 && k + width <= 16 {
                let x = ir::operand(s, 0);
                fx.covered.insert(s);
                fx.fields.insert(v, (x, (width << 8 | k) as i64));
                // A word that only the field reads comes from memory.
                if is_a(x, LLVMIsAInstruction)
                    && ir::opcode(x) == Opc::LLVMLoad
                    && !ir::is_volatile(x)
                    && ir::int_bits(ir::ty(x)) == 16
                    && ir::alignment(x) >= 2
                    && ir::users(x).len() == 1
                    && pos[&x].0 == pos[&v].0
                    && !insts[pos[&x].0][pos[&x].1 + 1..pos[&v].1]
                        .iter()
                        .any(|i| matches!(ir::opcode(*i), Opc::LLVMStore | Opc::LLVMCall))
                {
                    fx.lazy.insert(x);
                }
            }
        }

        // `a | (y << p) & (m << p)`, where `a` is 0 in the field, is
        // `insert` of `y` into `a`; a shift before `insert` takes a field
        // from elsewhere in `y`.
        for v in all() {
            if ir::opcode(v) != Opc::LLVMOr
                || ir::int_bits(ir::ty(v)) != 16
                || fx.covered.contains(&v)
            {
                continue;
            }
            for (a, b) in [(0, 1), (1, 0)].map(|(i, j)| (ir::operand(v, i), ir::operand(v, j))) {
                if let Some((y, shift, control)) = Self::insertion(&fx, &pos, a, b, v)? {
                    fx.covered.insert(b);
                    let sh = ir::operand(b, 0);
                    if ir::users(sh).len() == 1 {
                        fx.covered.insert(sh);
                    }
                    fx.inserts.insert(v, (a, y, shift, control));
                    break;
                }
            }
        }

        // `x.clamp(-0x8000, 0x7fff) as i16` is `lim` of `x << 16` when `x`
        // has at most 24 bits, so that the shift keeps all of `x`.
        for v in all() {
            if ir::opcode(v) != Opc::LLVMTrunc || ir::int_bits(ir::ty(v)) != 16 {
                continue;
            }
            let outer = ir::operand(v, 0);
            if let Some((x, inner)) = Self::clamp16(&fx, outer)
                && ir::users(outer).len() == 1
                && Self::sign_bits(x, 8) <= 24
            {
                fx.covered.extend([outer, inner]);
                fx.clamps.insert(v, x);
            }
        }

        if unsafe { LLVMIsFunctionVarArg(LLVMGlobalGetValueType(f)) } != 0 {
            bail!("variable argument list");
        }
        let mut scalars = Vec::new();
        let mut dst = Vec::new();
        let name = ir::name(f);
        let memory = self.sret(&name, ir::sret_type(f, false))?;
        for (i, p) in ir::params(f).into_iter().enumerate() {
            if ir::has_param_attr(f, i as u32, "byval") {
                bail!("argument passed by value in memory (byval)");
            }
            if let (0, Some(words)) = (i, &memory) {
                // The result collects in the frame, and goes to the
                // binding's registers on return.
                let slot = fx.f.slot(words.iter().map(|s| s.words()).sum(), true);
                let d = fx.p();
                fx.vals.insert(p, vec![Src::Reg(d)]);
                fx.memory = Some((slot, words.clone()));
                continue;
            }
            let t = ir::ty(p);
            let places = self.fresh(&mut fx, t).with_context(|| ir::show(p))?;
            let ss = self.scalars(t)?;
            if ss.len() == 1 && ss[0].bits == 32 {
                fx.sx.insert(p);
            }
            scalars.extend(ss);
            dst.extend(places.iter().cloned());
            fx.vals.insert(p, places);
        }
        for v in all() {
            if fx.indexed.contains(&v) {
                let index = fx.h();
                fx.vals.insert(v, vec![Src::Reg(index)]);
            } else if !fx.folded.contains(&v)
                && !fx.lazy.contains(&v)
                && !fx.covered.contains(&v)
                && !fx.again.contains(&v)
                && !fx.fused.contains_key(&v)
                && !fx.recompare.contains(&v)
                && !fx.bittest.contains(&v)
            {
                let places = self
                    .fresh(&mut fx, ir::ty(v))
                    .with_context(|| ir::show(v))?;
                if !places.is_empty() {
                    fx.vals.insert(v, places);
                }
            }
        }
        let trusted = !fx.external;
        let results = match memory {
            Some(words) => words,
            None => self.scalars(unsafe { LLVMGetReturnType(LLVMGlobalGetValueType(f)) })?,
        };
        let conv = self.conv(Some(&name), &scalars, &results)?;
        if conv.rets.iter().any(|loc| matches!(loc, Loc::Cond(_))) {
            bail!("the binding returns a condition, which works for a function without a body");
        }
        fx.f.preserved = self.preserved(&name);
        fx.f.modes = self.opts.bindings.get(&name).and_then(|b| b.modes);
        self.take(&mut fx, &scalars, &dst, &conv.args, false, trusted)?;
        fx.rets = conv.rets;
        if let (Some((slot, _)), Some(p)) = (&fx.memory, ir::params(f).first()) {
            let Src::Reg(d) = fx.vals[p][0] else {
                unreachable!()
            };
            let slot = Mem::new(Base::Slot(*slot), 0);
            fx.e("lea", vec![r(d), Op::M(slot)]);
        }
        for (i, b) in blocks.iter().enumerate() {
            fx.now = depth[i];
            let label = fx.labels[b].clone();
            fx.label(&label);
            if let Some((init, body, end)) = fx.loops.get(b).cloned() {
                let count = self.piece(&mut fx, init)?;
                let count = fx.hreg(&count);
                fx.push(Ins::new("bkrep", vec![r(count), Op::Lab(end)]).tail(",#0"));
                fx.label(&body);
            }
            for inst in &insts[i] {
                if !fx.folded.contains(inst)
                    && !fx.lazy.contains(inst)
                    && !fx.covered.contains(inst)
                    && !fx.again.contains(inst)
                    && !fx.bittest.contains(inst)
                {
                    self.instruction(&mut fx, *inst, blocks.get(i + 1).copied())
                        .with_context(|| ir::show(*inst))?;
                }
            }
        }
        for (label, from, to) in std::mem::take(&mut fx.stubs) {
            fx.now = fx.depth[&to];
            fx.label(&label);
            self.phi_moves(&mut fx, from, to)?;
            let l = fx.labels[&to].clone();
            fx.goto(&l);
        }
        let mut func = fx.f;
        if self.opts.dump {
            eprint!("{}", func.dump());
        }
        regalloc::allocate(&mut func);
        if emit::framed(&func)
            && func
                .blocks
                .iter()
                .flat_map(|b| &b.ins)
                .any(|ins| ins.defs_uses().0.contains(&Reg::R(7)))
        {
            bail!(
                "{}: r7 carries an argument, which needs a function without stack \
                 slots or stack arguments",
                ir::name(f)
            );
        }
        crate::opt::cleanup(&mut func);
        crate::ifconv::convert(&mut func);
        crate::ifconv::diamonds(&mut func);
        crate::modes::regions(&mut func);
        self.units.push(Unit {
            name: ir::name(f),
            items: emit::finalize(func),
            at: None,
        });
        Ok(())
    }

    /// A block that loops to itself while a count, which a test before
    /// the block shows not to be 0, decrements to a value other than 0, or
    /// while an index from 0 counts up to a bound other than 0: the count
    /// on entry, the compare, and the values that `bkrep` replaces.  The
    /// block has no call other than of a sequence without a loop, and its
    /// other phis die in the block, so the moves of the loop's phis may run
    /// on the last pass too.
    fn counted_loop(b: Block, insts: &[Val]) -> Option<(Val, Val, Vec<Val>)> {
        use Opc::*;
        let term = *insts.last()?;
        if !is_a(term, LLVMIsACondBrInst) {
            return None;
        }
        let zero = |v: Val| is_a(v, LLVMIsAConstantInt) && ir::const_zext(v).ok() == Some(0);
        // The edge to `to` leaves `from` only for a value other than 0.
        let nonzero_edge = |cmp: Val, from: Val, to: Block| {
            let succ = ir::successors(from);
            if !is_a(cmp, LLVMIsAICmpInst) || !zero(ir::operand(cmp, 1)) {
                return false;
            }
            match unsafe { LLVMGetICmpPredicate(cmp) } {
                Pred::LLVMIntNE => succ[0] == to && succ[1] != to,
                Pred::LLVMIntEQ => succ[1] == to && succ[0] != to,
                _ => false,
            }
        };
        let cmp = unsafe { LLVMGetCondition(term) };
        if !is_a(cmp, LLVMIsAICmpInst) || ir::users(cmp).len() != 1 {
            return None;
        }
        // The step of the count or index: `phi + k` in the block, 16 bits.
        let step = |v: Val, k: u64| {
            is_a(v, LLVMIsAInstruction)
                && ir::opcode(v) == LLVMAdd
                && ir::int_bits(ir::ty(v)) == 16
                && is_a(ir::operand(v, 1), LLVMIsAConstantInt)
                && ir::const_zext(ir::operand(v, 1)).ok() == Some(k)
                && is_a(ir::operand(v, 0), LLVMIsAPHINode)
                && unsafe { LLVMGetInstructionParent(ir::operand(v, 0)) } == b
        };
        // The phi's value from before the block, and that block.
        let entry = |phi: Val, next: Val| {
            let incoming = ir::incoming(phi);
            let [(a, from_a), (c, from_c)] = incoming.as_slice() else {
                return None;
            };
            match (*from_a == b, *from_c == b) {
                (true, false) if *a == next => Some((*c, *from_c)),
                (false, true) if *c == next => Some((*a, *from_a)),
                _ => None,
            }
        };
        let (init, pre, covered) = if nonzero_edge(cmp, term, b) {
            let dec = ir::operand(cmp, 0);
            if !step(dec, 0xffff) {
                return None;
            }
            let cnt = ir::operand(dec, 0);
            if ir::users(cnt) != [dec] || ir::users(dec).iter().any(|u| *u != cmp && *u != cnt) {
                return None;
            }
            let (init, pre) = entry(cnt, dec)?;
            (init, pre, vec![cnt, dec, cmp])
        } else {
            // `index + 1 != bound`, with the index from 0: `bound` passes.
            let (inc, bound) = (ir::operand(cmp, 0), ir::operand(cmp, 1));
            let succ = ir::successors(term);
            let looping = match unsafe { LLVMGetICmpPredicate(cmp) } {
                Pred::LLVMIntNE => succ[0] == b && succ[1] != b,
                Pred::LLVMIntEQ => succ[1] == b && succ[0] != b,
                _ => false,
            };
            let invariant =
                !is_a(bound, LLVMIsAInstruction) || unsafe { LLVMGetInstructionParent(bound) } != b;
            if !looping || !invariant || !step(inc, 1) {
                return None;
            }
            let index = ir::operand(inc, 0);
            let (start, pre) = entry(index, inc)?;
            if !zero(start) || ir::users(inc).iter().any(|u| *u != cmp && *u != index) {
                return None;
            }
            let mut covered = vec![cmp];
            if ir::users(index) == [inc] {
                covered.extend([index, inc]);
            }
            (bound, pre, covered)
        };
        for inst in insts {
            let escapes = || {
                ir::users(*inst)
                    .iter()
                    .any(|u| unsafe { LLVMGetInstructionParent(*u) } != b)
            };
            let call = || {
                let name = ir::name(unsafe { LLVMGetCalledValue(*inst) });
                !kernel::kernel(&name).is_some_and(|k| k.plain()) && kernel::scalar(&name).is_none()
            };
            if ir::opcode(*inst) == LLVMCall && call()
                || is_a(*inst, LLVMIsAPHINode) && !covered.contains(inst) && escapes()
            {
                return None;
            }
        }
        // `bkrep` pads a block to six words and to the latency of the
        // values that the last words pass to the first, so a short block
        // runs faster with its branch.
        let work = insts[..insts.len() - 1]
            .iter()
            .filter(|i| !covered.contains(i) && !is_a(**i, LLVMIsAPHINode))
            .count();
        if work < 4 {
            return None;
        }
        let guard = unsafe { LLVMGetBasicBlockTerminator(pre) };
        let tested = is_a(guard, LLVMIsACondBrInst) && {
            let c = unsafe { LLVMGetCondition(guard) };
            is_a(c, LLVMIsAICmpInst) && ir::operand(c, 0) == init && nonzero_edge(c, guard, b)
        };
        let constant = is_a(init, LLVMIsAConstantInt) && !zero(init);
        (tested || constant).then_some((init, cmp, covered))
    }

    /// For `a | b`: `b` as a field of a value `y` at its place, which
    /// `insert` puts into `a`.  The result is `y`, the right shift that
    /// brings the field to bit 0, and the control word.  `a` must be 0 in
    /// the field, and `b` the only reader of its shift.
    fn insertion(
        fx: &Fx,
        pos: &HashMap<Val, (usize, usize)>,
        a: Val,
        b: Val,
        v: Val,
    ) -> Result<Option<(Val, i64, i64)>> {
        use Opc::*;
        if !is_a(b, LLVMIsAInstruction)
            || ir::opcode(b) != LLVMAnd
            || ir::users(b).len() != 1
            || pos[&b].0 != pos[&v].0
            || fx.covered.contains(&b)
            || fx.fields.contains_key(&b)
            || fx.bittest.contains(&b)
        {
            return Ok(None);
        }
        let (sh, m) = (ir::operand(b, 0), ir::operand(b, 1));
        if !is_a(m, LLVMIsAConstantInt)
            || !is_a(sh, LLVMIsAInstruction)
            || !matches!(ir::opcode(sh), LLVMShl | LLVMLShr)
            || !is_a(ir::operand(sh, 1), LLVMIsAConstantInt)
        {
            return Ok(None);
        }
        let mask = ir::const_zext(m)?;
        let q = ir::const_zext(ir::operand(sh, 1))? as i64;
        let p = i64::from(mask.trailing_zeros());
        let width = i64::from((mask >> p).trailing_ones());
        if mask == 0 || mask >> p != (1 << width) - 1 || p == 0 || p + width > 16 {
            return Ok(None);
        }
        let from = match ir::opcode(sh) {
            LLVMShl => p - q,
            LLVMLShr => p + q,
            _ => return Ok(None),
        };
        if from < 0 || from + width > 16 || !Self::zero_in(a, mask)? {
            return Ok(None);
        }
        Ok(Some((ir::operand(sh, 0), from, width << 8 | p)))
    }

    /// Whether the bits of `mask` are 0 in `a`.
    fn zero_in(a: Val, mask: u64) -> Result<bool> {
        if is_a(a, LLVMIsAConstantInt) {
            return Ok(ir::const_zext(a)? & mask == 0);
        }
        if !is_a(a, LLVMIsAInstruction)
            || !matches!(ir::opcode(a), Opc::LLVMAnd | Opc::LLVMLShr)
            || !is_a(ir::operand(a, 1), LLVMIsAConstantInt)
        {
            return Ok(false);
        }
        let k = ir::const_zext(ir::operand(a, 1))?;
        Ok(match ir::opcode(a) {
            Opc::LLVMAnd => k & mask == 0,
            Opc::LLVMLShr if k < 16 => (0xffff >> k) & mask == 0,
            _ => false,
        })
    }

    fn has_phis(b: Block) -> bool {
        ir::instructions(b)
            .first()
            .is_some_and(|i| is_a(*i, LLVMIsAPHINode))
    }

    /// Give the phis of `to` their values for the edge from `from`.
    fn phi_moves(&mut self, fx: &mut Fx, from: Block, to: Block) -> Result<()> {
        let mut moves = Vec::new();
        for inst in ir::instructions(to) {
            if !is_a(inst, LLVMIsAPHINode) {
                break;
            }
            if fx.covered.contains(&inst) {
                continue;
            }
            let (v, _) = ir::incoming(inst)
                .into_iter()
                .find(|(_, b)| *b == from)
                .ok_or_else(|| anyhow!("phi without this predecessor"))?;
            if v != inst {
                moves.push((inst, v));
            }
        }
        // A phi that another phi reads must keep its value until then.
        let staged = moves
            .iter()
            .any(|(_, v)| moves.iter().any(|(phi, _)| phi == v));
        let mut later = Vec::new();
        for (phi, v) in &moves {
            let src = self.pieces(fx, *v)?;
            let dst = fx.vals[phi].clone();
            if staged {
                let tmp = self.fresh(fx, ir::ty(*phi))?;
                for (t, p) in tmp.iter().zip(&src) {
                    fx.copy(t, p);
                }
                later.push((dst, tmp, src));
            } else {
                for (d, p) in dst.iter().zip(&src) {
                    fx.copy(d, p);
                }
            }
        }
        for (dst, tmp, src) in later {
            for ((d, t), p) in dst.iter().zip(tmp).zip(src) {
                fx.copy(d, &Piece { s: p.s, src: t });
            }
        }
        Ok(())
    }

    /// The label to branch to for an edge: the block, or a stub with the
    /// phi moves.
    fn edge(&mut self, fx: &mut Fx, from: Block, to: Block) -> String {
        if !Self::has_phis(to) {
            return fx.labels[&to].clone();
        }
        let label = fx.f.local();
        fx.stubs.push((label.clone(), from, to));
        label
    }

    /// Fall through or jump along an edge, with its phi moves.
    fn leave_to(&mut self, fx: &mut Fx, from: Block, to: Block, next: Option<Block>) -> Result<()> {
        self.phi_moves(fx, from, to)?;
        if next != Some(to) {
            let l = fx.labels[&to].clone();
            fx.goto(&l);
        }
        Ok(())
    }

    fn instruction(&mut self, fx: &mut Fx, inst: Val, next: Option<Block>) -> Result<()> {
        use Opc::*;
        let op = ir::opcode(inst);
        let dst = fx.vals.get(&inst).cloned().unwrap_or_default();
        let arg = |i| ir::operand(inst, i);
        match op {
            LLVMPHI => {}
            LLVMAdd | LLVMSub | LLVMMul | LLVMAnd | LLVMOr | LLVMXor | LLVMShl | LLVMLShr
            | LLVMAShr => {
                if let Some(&(x, control)) = fx.fields.get(&inst) {
                    let x = self.piece(fx, x)?;
                    let Src::Reg(d) = dst[0] else { unreachable!() };
                    let s = match x.src {
                        Src::Mem(m) => Op::M(m),
                        _ => r(fx.hreg(&x)),
                    };
                    fx.e("extractz", vec![r(d), s, Op::Imm(control)]);
                } else if let Some(&(a, y, shift, control)) = fx.inserts.get(&inst) {
                    let (a, y) = (self.piece(fx, a)?, self.piece(fx, y)?);
                    let Src::Reg(d) = dst[0] else { unreachable!() };
                    let a = fx.hreg(&a);
                    fx.e("move", vec![r(d), r(a)]);
                    let mut s = fx.hreg(&y);
                    if shift != 0 {
                        let t = fx.h();
                        fx.e("shiftl", vec![r(t), r(s), Op::Imm(-shift)]);
                        s = t;
                    }
                    fx.e("insert", vec![r(d), r(s), Op::Imm(control)]);
                } else {
                    let (a, b) = (self.piece(fx, arg(0))?, self.piece(fx, arg(1))?);
                    self.binop(fx, inst, &a, &b, &dst[0])?;
                }
            }
            LLVMICmp => {
                if fx.fused.contains_key(&inst) || fx.recompare.contains(&inst) {
                    return Ok(());
                }
                let Src::Reg(d) = dst[0] else { unreachable!() };
                // The moves change the flags, so the 1 goes in first.
                fx.e("move", vec![r(d), Op::Imm(1)]);
                let cond = self.compare(fx, inst)?;
                fx.unless(cond, &dst, |fx| fx.e("move", vec![r(d), Op::Imm(0)]));
            }
            LLVMSelect => {
                if self.min_max(fx, inst, &dst)? {
                    return Ok(());
                }
                let (a, b) = (self.pieces(fx, arg(1))?, self.pieces(fx, arg(2))?);
                let cond = if fx.fused.contains_key(&arg(0)) || fx.recompare.contains(&arg(0)) {
                    self.compare(fx, arg(0))?
                } else {
                    let c = self.piece(fx, arg(0))?;
                    let t = fx.h();
                    fx.pin(t);
                    let c = fx.opnd(&c);
                    fx.emit(Ins::new("move", vec![r(t), c]).keep());
                    "neq1"
                };
                // The copies change the flags, so they go before the
                // instruction that sets the flags for the branch.
                let setter = fx.f.blocks.last_mut().unwrap().ins.pop().unwrap();
                for (d, p) in dst.iter().zip(&a) {
                    fx.copy(d, p);
                }
                fx.push(setter);
                fx.unless(cond, &dst, |fx| {
                    for (d, p) in dst.iter().zip(&b) {
                        fx.copy(d, p);
                    }
                });
                let both = |v: Val| fx.sx.contains(&v) || is_a(v, LLVMIsAConstant);
                if both(arg(1)) && both(arg(2)) {
                    fx.sx.insert(inst);
                }
            }
            LLVMPtrToInt | LLVMPtrToAddr | LLVMIntToPtr => {
                let p = self.piece(fx, arg(0))?;
                let to = self.scalars(ir::ty(inst))?[0];
                if op != LLVMIntToPtr {
                    let b = if ir::is_code(arg(0)) {
                        // A function's address is a program address.
                        fx.hreg(&p)
                    } else {
                        self.byte_address_of(arg(0), "a pointer cast to an integer")?;
                        if self.m.parity(arg(0)) == Some(false) {
                            let h = fx.hreg(&p);
                            let t = fx.h();
                            fx.e("shiftl", vec![r(t), r(h), Op::Imm(1)]);
                            t
                        } else {
                            self.byte_address(fx, &p)
                        }
                    };
                    let b = Piece {
                        s: Scalar {
                            bits: 16,
                            ptr: false,
                        },
                        src: Src::Reg(b),
                    };
                    self.resize(fx, &b, to, &dst[0], false);
                } else {
                    let Src::Reg(d) = dst[0] else { unreachable!() };
                    let w = fx.word(&p, 0);
                    self.pointer_at_byte(fx, d, w);
                }
            }
            LLVMTrunc if fx.clamps.contains_key(&inst) => {
                let Src::Reg(d) = dst[0] else { unreachable!() };
                let x = self.piece(fx, fx.clamps[&inst])?;
                let x = fx.wreg(&x);
                let t = fx.w40();
                fx.e("shiftl", vec![r(t), r(x), Op::Imm(16)]);
                let h = if fx.f.class(d) == Class::H { d } else { fx.h() };
                fx.e("lim", vec![r(h), r(t)]);
                if h != d {
                    fx.e("move", vec![r(d), r(h)]);
                }
            }
            // The high word of a 32-bit value is its high half, and a word
            // further right that half shifted; the shift of 32 bits before
            // goes when nothing else reads it.
            LLVMTrunc
                if ir::int_bits(ir::ty(inst)) == 16
                    && is_a(arg(0), LLVMIsAInstruction)
                    && matches!(ir::opcode(arg(0)), LLVMLShr | LLVMAShr)
                    && ir::int_bits(ir::ty(arg(0))) == 32
                    && is_a(ir::operand(arg(0), 1), LLVMIsAConstantInt)
                    && (16..32).contains(&ir::const_zext(ir::operand(arg(0), 1))?) =>
            {
                let Src::Reg(d) = dst[0] else { unreachable!() };
                let x = self.piece(fx, ir::operand(arg(0), 0))?;
                let x = fx.wreg(&x);
                match ir::const_zext(ir::operand(arg(0), 1))? as i64 - 16 {
                    0 => fx.e("move", vec![r(d), Op::Hi(x)]),
                    k => {
                        let mn = match ir::opcode(arg(0)) {
                            LLVMAShr => "shifta",
                            _ => "shiftl",
                        };
                        fx.e(mn, vec![r(d), Op::Hi(x), Op::Imm(-k)]);
                    }
                }
            }
            LLVMZExt | LLVMTrunc | LLVMBitCast | LLVMFreeze | LLVMAddrSpaceCast | LLVMSExt => {
                let src = self.pieces(fx, arg(0))?;
                let to = self.scalars(ir::ty(inst))?;
                if src.len() != 1 || to.len() != 1 {
                    if op == LLVMFreeze {
                        for (d, p) in dst.iter().zip(&src) {
                            fx.copy(d, p);
                        }
                        return Ok(());
                    }
                    bail!("cast of an aggregate");
                }
                self.resize(fx, &src[0], to[0], &dst[0], op == LLVMSExt);
                let from = src[0].s.bits;
                let known = match op {
                    LLVMSExt | LLVMZExt => from < 32,
                    LLVMFreeze | LLVMBitCast => fx.sx.contains(&arg(0)),
                    _ => false,
                };
                if to[0].bits == 32 && known {
                    fx.sx.insert(inst);
                }
            }
            LLVMLoad => {
                let start = fx.f.blocks.last().map_or(0, |b| b.ins.len());
                self.load(fx, inst)?;
                // A volatile load runs once, where the program has the load.
                if ir::is_volatile(inst) {
                    for ins in &mut fx.f.blocks.last_mut().unwrap().ins[start..] {
                        if ins.ops.iter().any(|op| matches!(op, Op::M(_))) {
                            ins.keep = true;
                        }
                    }
                }
            }
            LLVMStore => self.store(fx, inst)?,
            LLVMGetElementPtr => self.gep(fx, inst)?,
            LLVMAlloca => {
                let Src::Reg(d) = dst[0] else { unreachable!() };
                let m = Mem::new(Base::Slot(fx.alloca[&inst]), 0);
                fx.e("lea", vec![r(d), Op::M(m)]);
            }
            LLVMExtractValue | LLVMInsertValue => {
                let agg = self.pieces(fx, arg(0))?;
                let mut t = ir::ty(arg(0));
                let mut start = 0;
                unsafe {
                    let idx = std::slice::from_raw_parts(
                        LLVMGetIndices(inst),
                        LLVMGetNumIndices(inst) as usize,
                    );
                    for i in idx {
                        let before: Vec<Ty> = match ir::kind(t) {
                            Kind::LLVMStructTypeKind => {
                                ir::struct_fields(t)[..*i as usize].to_vec()
                            }
                            _ => vec![ir::elem_ty(t); *i as usize],
                        };
                        for b in before {
                            start += self.scalars(b)?.len();
                        }
                        t = if ir::kind(t) == Kind::LLVMStructTypeKind {
                            ir::struct_fields(t)[*i as usize]
                        } else {
                            ir::elem_ty(t)
                        };
                    }
                }
                let count = self.scalars(t)?.len();
                if op == LLVMExtractValue {
                    for (d, p) in dst.iter().zip(&agg[start..start + count]) {
                        fx.copy(d, p);
                    }
                } else {
                    let v = self.pieces(fx, arg(1))?;
                    for (i, d) in dst.iter().enumerate() {
                        let p = if (start..start + count).contains(&i) {
                            &v[i - start]
                        } else {
                            &agg[i]
                        };
                        fx.copy(d, p);
                    }
                }
            }
            LLVMCall => self.call(fx, inst)?,
            LLVMRet => self.ret(fx, inst)?,
            LLVMUnreachable => fx.goto(TRAP),
            LLVMUncondBr | LLVMCondBr => {
                let here = unsafe { LLVMGetInstructionParent(inst) };
                let succ = ir::successors(inst);
                if succ.len() == 1 {
                    return self.leave_to(fx, here, succ[0], next);
                }
                if let Some((_, body, end)) = fx.loops.get(&here).cloned() {
                    // The moves of the phis end the block, which `bkrep`
                    // repeats; the exit follows.
                    self.phi_moves(fx, here, here)?;
                    fx.push(Ins::new("loopend", vec![Op::Lab(body), Op::Lab(end)]));
                    let exit = if succ[0] == here { succ[1] } else { succ[0] };
                    return self.leave_to(fx, here, exit, next);
                }
                let c = unsafe { LLVMGetCondition(inst) };
                let cond = if fx.fused.contains_key(&c) || fx.recompare.contains(&c) {
                    self.compare(fx, c)?
                } else {
                    let p = self.piece(fx, c)?;
                    let t = fx.h();
                    fx.pin(t);
                    let c = fx.opnd(&p);
                    fx.emit(Ins::new("move", vec![r(t), c]).keep());
                    "neq1"
                };
                // Fall through to the next block when one of the two is.
                let (cond, yes, no) = if next == Some(succ[0]) && !Self::has_phis(succ[0]) {
                    (invert(cond), succ[1], succ[0])
                } else {
                    (cond, succ[0], succ[1])
                };
                let label = self.edge(fx, here, yes);
                fx.gotoc(cond, &label);
                self.leave_to(fx, here, no, next)?;
            }
            LLVMSwitch => {
                let here = unsafe { LLVMGetInstructionParent(inst) };
                let v = self.piece(fx, arg(0))?;
                let succ = ir::successors(inst);
                for (i, to) in succ.iter().enumerate().skip(1) {
                    let case = self.piece(fx, unsafe { LLVMGetSwitchCaseValue(inst, i as u32) })?;
                    if v.s.bits <= 16 {
                        let (x, y) = (fx.hreg(&v), fx.opnd(&case));
                        let y = match y {
                            Op::Imm(c) if crate::mir::small(c as i16 as i64) => {
                                r(fx.constant(Class::H, c as i16 as i64))
                            }
                            y => y,
                        };
                        fx.e("cmpu", vec![r(x), y]);
                    } else if v.s.bits <= 32 {
                        let x = self.sx(fx, arg(0), &v);
                        let y = fx.wreg(&case);
                        fx.e("cmpu", vec![r(x), r(y)]);
                    } else {
                        bail!("switch on i{}", v.s.bits);
                    }
                    let l = self.edge(fx, here, *to);
                    fx.gotoc("eq1", &l);
                }
                self.leave_to(fx, here, succ[0], next)?;
            }
            _ => bail!("unsupported instruction"),
        }
        Ok(())
    }

    /// Truncate, or extend with zeros or the sign.
    fn resize(&mut self, fx: &mut Fx, p: &Piece, to: Scalar, dst: &Src, signed: bool) {
        let from = p.s.bits;
        match dst {
            Src::Reg(d) if to.bits <= 16 => {
                let d = *d;
                if signed && from < to.bits {
                    let s = fx.opnd(p);
                    fx.extend16(d, s, from);
                    if to.bits < 16 {
                        fx.e("and", vec![r(d), r(d), himm(mask(to.bits))]);
                    }
                } else if to.bits < from && to.bits < 16 {
                    let w = fx.word(p, 0);
                    fx.e("and", vec![r(d), w, himm(mask(to.bits))]);
                } else if fx.f.class(d) == Class::P {
                    fx.set(d, p);
                } else {
                    let w = fx.word(p, 0);
                    fx.e("move", vec![r(d), w]);
                }
            }
            Src::Reg(d) => {
                let d = *d;
                if from <= 16 {
                    // Extend to 32 bits.
                    let s = fx.opnd(p);
                    let s = if matches!(s, Op::Imm(_)) {
                        r(fx.hreg(p))
                    } else {
                        s
                    };
                    if signed && from < 16 {
                        let t = fx.h();
                        fx.extend16(t, s, from);
                        fx.e("move", vec![r(d), r(t)]);
                    } else {
                        fx.e(if signed { "move" } else { "moveu" }, vec![r(d), s]);
                    }
                } else if from <= 32 {
                    let s = fx.wreg(p);
                    if signed && from < to.bits {
                        fx.extend(d, s, from);
                    } else {
                        fx.e("move", vec![r(d), r(s)]);
                    }
                } else {
                    let Src::Wide(slot) = p.src else {
                        fx.set(d, p);
                        return;
                    };
                    fx.e(
                        "move",
                        vec![r(d), Op::M(Mem::new(Base::Slot(slot), 0).long())],
                    );
                }
                if to.bits < 32 && (signed || to.bits < from) {
                    fx.e("and", vec![Op::Hi(d), Op::Hi(d), himm(mask(to.bits - 16))]);
                }
            }
            Src::Wide(slot) => {
                let out = |w: i32| Op::M(Mem::new(Base::Slot(*slot), w));
                let n = to.words();
                let have = p.s.words().min(n);
                // The words above the source: zeros, or copies of the sign.
                let fill = if signed && from < to.bits {
                    let t = fx.w();
                    if from <= 16 {
                        let s = fx.opnd(p);
                        let h = fx.h();
                        fx.extend16(h, s, from);
                        fx.e("move", vec![r(t), r(h)]);
                        fx.e("move", vec![out(0), Op::Lo(t)]);
                        fx.e("shifta", vec![r(t), r(t), Op::Imm(-16)]);
                        Some((t, 1))
                    } else if from <= 32 {
                        let s = fx.wreg(p);
                        fx.extend(t, s, from);
                        fx.e(
                            "move",
                            vec![Op::M(Mem::new(Base::Slot(*slot), 0).long()), r(t)],
                        );
                        fx.e("shifta", vec![r(t), r(t), Op::Imm(-32)]);
                        Some((t, 2))
                    } else {
                        let top = fx.word(p, have - 1);
                        if !from.is_multiple_of(16) {
                            let h = fx.h();
                            fx.extend16(h, top, from % 16);
                            fx.e("move", vec![r(t), r(h)]);
                            fx.e("move", vec![out(have - 1), Op::Lo(t)]);
                        } else {
                            fx.e("move", vec![r(t), signed_word(top)]);
                        }
                        for w in 0..have - !from.is_multiple_of(16) as i32 {
                            let word = fx.word(p, w);
                            fx.e("move", vec![out(w), word]);
                        }
                        fx.e("shifta", vec![r(t), r(t), Op::Imm(-16)]);
                        Some((t, have))
                    }
                } else {
                    None
                };
                match fill {
                    Some((t, done)) => {
                        for w in done..n {
                            fx.e("move", vec![out(w), Op::Lo(t)]);
                        }
                    }
                    None => {
                        for w in 0..n {
                            let word = if w < have { fx.word(p, w) } else { Op::Imm(0) };
                            fx.e("move", vec![out(w), word]);
                        }
                    }
                }
                if !to.bits.is_multiple_of(16) && (signed || to.bits < from) {
                    let t = fx.h();
                    fx.e("move", vec![r(t), out(n - 1)]);
                    fx.e("and", vec![r(t), r(t), himm(mask(to.bits % 16))]);
                    fx.e("move", vec![out(n - 1), r(t)]);
                }
            }
            _ => unreachable!(),
        }
    }
}

impl Fx {
    /// The low word of a piece in an accumulator half.
    fn low(&mut self, p: &Piece) -> Reg {
        if p.s.bits <= 16 {
            return self.hreg(p);
        }
        let t = self.h();
        let w = self.word(p, 0);
        self.e("move", vec![r(t), w]);
        t
    }

    /// A piece of up to 16 bits in a register that stays in a register.
    fn pin_h(&mut self, p: &Piece) -> Reg {
        let t = self.h();
        self.pin(t);
        let op = self.opnd(p);
        self.e("move", vec![r(t), op]);
        t
    }
}

#[cfg(test)]
mod tests {
    use super::sanitize;

    #[test]
    fn labels() {
        assert_eq!(sanitize("tst_cmd_vers"), "tst_cmd_vers");
        assert_eq!(sanitize("core::fmt.llvm.123"), "core__fmt_llvm_123");
        // A register, a condition, and the ending of a block's label.
        assert_eq!(sanitize("r0"), "r0_");
        assert_eq!(sanitize("a1l"), "a1l_");
        assert_eq!(sanitize("eq1"), "eq1_");
        assert_eq!(sanitize("step_b2"), "step_b2_");
    }
}
