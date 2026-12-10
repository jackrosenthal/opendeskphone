//! Machine instructions over virtual and physical registers.

use std::fmt::Write;

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, PartialOrd, Ord)]
pub enum Reg {
    V(u32),
    Al(u8),
    Ah(u8),
    /// A whole accumulator: 40 bits.
    A(u8),
    R(u8),
    Rn(u8),
}

/// Accumulator halves, pointer registers, and index registers.
pub const UNITS: usize = 28;

/// The units of a physical register.
pub fn units(r: Reg) -> Vec<usize> {
    match r {
        Reg::Al(n) => vec![n as usize],
        Reg::Ah(n) => vec![6 + n as usize],
        Reg::A(n) => vec![n as usize, 6 + n as usize],
        Reg::R(n) => vec![12 + n as usize],
        Reg::Rn(n) => vec![20 + n as usize],
        Reg::V(_) => unreachable!(),
    }
}

/// The registers that make up a set of units, with a whole accumulator
/// for its two halves.
pub fn regs_of(set: &[bool; UNITS]) -> Vec<Reg> {
    let mut out = Vec::new();
    for n in 0..6 {
        match (set[n], set[6 + n]) {
            (true, true) => out.push(Reg::A(n as u8)),
            (true, false) => out.push(Reg::Al(n as u8)),
            (false, true) => out.push(Reg::Ah(n as u8)),
            (false, false) => {}
        }
    }
    for n in 0..8 {
        if set[12 + n] {
            out.push(Reg::R(n as u8));
        }
        if set[20 + n] {
            out.push(Reg::Rn(n as u8));
        }
    }
    out
}

pub fn unit_set(regs: &[Reg]) -> [bool; UNITS] {
    let mut set = [false; UNITS];
    for u in regs.iter().flat_map(|r| units(*r)) {
        set[u] = true;
    }
    set
}

/// Registers a call may change.
pub const CLOBBERED: [Reg; 7] = [
    Reg::A(0),
    Reg::A(1),
    Reg::A(2),
    Reg::R(0),
    Reg::R(1),
    Reg::R(4),
    Reg::R(5),
];

/// Registers a function restores when the function changes them.  In a
/// function with a frame, `leave` restores the frame register `r7`.
pub const PRESERVED: [Reg; 10] = [
    Reg::R(2),
    Reg::R(3),
    Reg::R(6),
    Reg::R(7),
    Reg::Rn(2),
    Reg::Rn(3),
    Reg::Rn(6),
    Reg::A(3),
    Reg::A(4),
    Reg::A(5),
];

/// What a virtual register holds: 16 bits in an accumulator half, up to
/// 40 bits in an accumulator, or 16 bits in a pointer register.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Class {
    H,
    W,
    P,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Base {
    Reg(Reg),
    /// A frame slot of the function.
    Slot(u32),
    /// The incoming stack arguments.
    InArg,
    /// The outgoing stack arguments.
    OutArg,
    /// `*(r7+off)`, in a slot that pointers reach or in a private one.
    Fp {
        shared: bool,
    },
    /// `off` is a data address.
    Abs,
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Mem {
    pub base: Base,
    pub off: i32,
    /// Two words, low word first.
    pub long: bool,
    /// `*rN++`
    pub post: bool,
    /// `*(rN+rnN)`
    pub idx: bool,
    /// The value that goes to the index register before the instruction.
    pub index: Option<Reg>,
}

impl Mem {
    pub fn new(base: Base, off: i32) -> Mem {
        Mem {
            base,
            off,
            long: false,
            post: false,
            idx: false,
            index: None,
        }
    }

    pub fn long(mut self) -> Mem {
        self.long = true;
        self
    }

    pub fn at(mut self, k: i32) -> Mem {
        assert!(k == 0 || !self.idx, "an offset from an indexed word");
        self.off += k;
        self
    }
}

#[derive(Clone, PartialEq, Debug)]
pub enum Op {
    R(Reg),
    /// The low and the high word of a 32-bit register.
    Lo(Reg),
    Hi(Reg),
    Imm(i64),
    /// A code label as an immediate or a branch target.
    Lab(String),
    /// A program address.
    Addr(u32),
    M(Mem),
    /// Any other operand text, e.g., a condition.
    Raw(&'static str),
    /// A peripheral register, `(ext)N`.
    Ext(u16),
    /// The text of a program word or of a label; see [`Ins::word`].
    Text(String),
}

#[derive(Clone, Debug)]
pub struct Ins {
    pub mn: &'static str,
    pub ops: Vec<Op>,
    /// Text after the operands, e.g., `,#0`.
    pub tail: &'static str,
    /// Registers read and written beyond the operands.
    pub uses: Vec<Reg>,
    pub defs: Vec<Reg>,
    /// The instruction has an effect beyond its destination, e.g., flags
    /// that a branch reads.
    pub keep: bool,
    /// The next instruction shares this one's program word.
    pub glue: bool,
    /// The instruction has a program word to itself.
    pub alone: bool,
    /// Not 0: the instruction reads no word that an instruction with the
    /// same number writes.
    pub copy: u32,
    /// The `ecfg` that the instruction runs in, for an instruction whose
    /// result depends on the mode; see `modes.rs`.
    pub ecfg: Option<u8>,
    /// A sum whose result its destination holds, so that a saturating
    /// mode leaves the result as it is.
    pub exact: bool,
    /// A product, and the shift left by one behind it that doubles the
    /// product, which `ecfg` bit 0 does in place of the shift.
    pub doubled: bool,
}

impl Ins {
    pub fn new(mn: &'static str, ops: Vec<Op>) -> Ins {
        Ins {
            mn,
            ops,
            tail: "",
            uses: Vec::new(),
            defs: Vec::new(),
            keep: false,
            glue: false,
            alone: false,
            copy: 0,
            ecfg: None,
            exact: false,
            doubled: false,
        }
    }

    /// A program word of a fixed sequence, as assembly text.  The word
    /// has the place of its own, and the layout takes the word as reading
    /// and writing any memory that other code reads or writes.
    pub fn word(text: String) -> Ins {
        let mut ins = Ins::new("word", vec![Op::Text(text)]);
        ins.alone = true;
        ins.keep = true;
        ins.copy = u32::MAX;
        ins
    }

    /// A label of a fixed sequence, at the next program word.
    pub fn label(name: String) -> Ins {
        let mut ins = Ins::new("label", vec![Op::Text(name)]);
        ins.alone = true;
        ins.keep = true;
        ins
    }

    pub fn tail(mut self, tail: &'static str) -> Ins {
        self.tail = tail;
        self
    }

    pub fn keep(mut self) -> Ins {
        self.keep = true;
        self
    }

    pub fn has_dest(&self) -> bool {
        !NO_DEST.contains(&self.mn)
    }

    /// The label a branch goes to; for the end of a block loop, the
    /// loop's first word.
    pub fn target(&self) -> Option<&str> {
        if !matches!(self.mn, "goto" | "gotoc" | "loopend") {
            return None;
        }
        self.ops.iter().find_map(|op| match op {
            Op::Lab(l) => Some(l.as_str()),
            _ => None,
        })
    }

    /// Whether control never reaches the next instruction.
    pub fn ends(&self) -> bool {
        matches!(self.mn, "goto" | "ret" | "return" | "tail")
    }

    /// Registers written, and registers read.
    pub fn defs_uses(&self) -> (Vec<Reg>, Vec<Reg>) {
        let mut defs = self.defs.clone();
        let mut uses = self.uses.clone();
        for (i, op) in self.ops.iter().enumerate() {
            let dest = i == 0 && self.has_dest();
            match op {
                Op::R(r) if dest => {
                    defs.push(*r);
                    if ACCUMULATE.contains(&self.mn) {
                        uses.push(*r);
                    }
                }
                Op::Lo(r) | Op::Hi(r) if dest => {
                    defs.push(*r);
                    uses.push(*r);
                }
                Op::R(r) | Op::Lo(r) | Op::Hi(r) => uses.push(*r),
                Op::M(m) => {
                    if let Base::Reg(r) = m.base {
                        uses.push(r);
                        if m.post {
                            defs.push(r);
                        }
                    }
                    uses.extend(m.index);
                }
                _ => {}
            }
        }
        (defs, uses)
    }

    /// Whether deleting the instruction changes only its destination.
    pub fn pure(&self) -> bool {
        !self.keep
            && self.defs.is_empty()
            && PURE.contains(&self.mn)
            && matches!(self.ops.first(), Some(Op::R(_) | Op::Lo(_) | Op::Hi(_)))
            && !self.ops.iter().any(|op| matches!(op, Op::M(m) if m.post))
    }
}

/// Instructions without a destination operand.
const NO_DEST: &[&str] = &[
    "cmp", "cmpu", "push", "call", "callc", "callabs", "goto", "gotoc", "link", "leave", "return",
    "ret", "tail", "nop", "testbit", "repeat", "push32", "pop32", "disi", "eni", "bkrep",
    "loopend", "word", "label", "loadce1",
];
/// Instructions that read their destination.
const ACCUMULATE: &[&str] = &["macuu", "macr", "insert", "max", "min", "maxu", "minu"];
const PURE: &[&str] = &[
    "move", "moveu", "add", "sub", "and", "or", "xor", "inc", "dec", "neg", "not", "shiftl",
    "shifta", "mpyuu", "mpyss", "mpysu", "mpyus", "macuu", "changer", "lea", "extractz", "insert",
    "max", "min", "maxu", "minu", "lim", "abs", "exp", "macr",
];
const ALU: &[&str] = &["add", "sub", "and", "or", "xor"];

#[derive(Clone)]
pub struct Slot {
    pub words: i32,
    /// Pointers reach the slot.
    pub shared: bool,
}

#[derive(Clone)]
pub struct Block {
    pub label: String,
    pub ins: Vec<Ins>,
    pub depth: u32,
}

#[derive(Clone)]
pub struct Func {
    pub name: String,
    pub label: String,
    pub blocks: Vec<Block>,
    pub classes: Vec<Class>,
    /// Registers that stand in for a spilled register within one
    /// instruction.
    pub no_spill: Vec<bool>,
    pub slots: Vec<Slot>,
    pub out_words: i32,
    /// The units that the function restores when the function changes
    /// them.
    pub preserved: [bool; UNITS],
    /// The binding's `modes`: calls arrive in any `ecfg` and `pacfg`.
    pub modes: Option<Modes>,
    /// The register allocator may give `r7` to values: the function keeps
    /// no frame.
    pub r7: bool,
    next_label: usize,
}

/// A function that takes calls in any `ecfg` and `pacfg`: the function
/// writes 0 to both on entry and restores both on return, or returns
/// with this `ecfg`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Modes {
    pub ecfg_on_return: Option<u8>,
}

/// The kind of an operand, for choosing an encoding.
#[derive(Clone, Copy, PartialEq, Debug)]
enum K {
    H,
    W,
    P,
    N,
    Imm(i64),
    Lab,
    Ext,
    /// `pstatus`
    Status,
    /// 16-bit memory: units of the 16-bit extension word that the operand
    /// takes, and whether the operand is in the frame.
    M16(u8, bool),
    M32(u8, bool),
    Other,
}

impl K {
    fn units(&self) -> u8 {
        match self {
            K::M16(u, _) | K::M32(u, _) => *u,
            _ => 0,
        }
    }

    fn frame(&self) -> bool {
        matches!(self, K::M16(_, true) | K::M32(_, true))
    }
}

/// The condition that holds when `cond` does not.
pub fn invert(cond: &'static str) -> &'static str {
    match cond {
        "eq1" => "neq1",
        "neq1" => "eq1",
        "lt1" => "ge1",
        "ge1" => "lt1",
        "le1" => "gt1",
        "gt1" => "le1",
        "lt1u" => "ge1u",
        "ge1u" => "lt1u",
        "le1u" => "gt1u",
        "gt1u" => "le1u",
        _ => unreachable!(),
    }
}

pub fn small(v: i64) -> bool {
    (-128..=127).contains(&v)
}

impl Func {
    pub fn new(name: String, label: String) -> Func {
        Func {
            name,
            blocks: vec![Block {
                label: label.clone(),
                ins: Vec::new(),
                depth: 0,
            }],
            label,
            classes: Vec::new(),
            no_spill: Vec::new(),
            slots: Vec::new(),
            out_words: 0,
            preserved: unit_set(&PRESERVED),
            modes: None,
            r7: false,
            next_label: 0,
        }
    }

    pub fn vreg(&mut self, class: Class) -> Reg {
        self.classes.push(class);
        self.no_spill.push(false);
        Reg::V(self.classes.len() as u32 - 1)
    }

    pub fn slot(&mut self, words: i32, shared: bool) -> u32 {
        self.slots.push(Slot { words, shared });
        self.slots.len() as u32 - 1
    }

    pub fn local(&mut self) -> String {
        self.next_label += 1;
        format!("{}_l{}", self.label, self.next_label)
    }

    pub fn start(&mut self, label: String, depth: u32) {
        self.blocks.push(Block {
            label,
            ins: Vec::new(),
            depth,
        });
    }

    pub fn class(&self, r: Reg) -> Class {
        class(&self.classes, r)
    }

    /// Whether an encoding with the chip's verified behavior exists.
    pub fn legal(&self, ins: &Ins) -> bool {
        legal(&self.classes, ins)
    }
}

fn class(classes: &[Class], r: Reg) -> Class {
    match r {
        Reg::V(i) => classes[i as usize],
        Reg::Al(_) | Reg::Ah(_) => Class::H,
        Reg::A(_) => Class::W,
        Reg::R(_) | Reg::Rn(_) => Class::P,
    }
}

fn kind(classes: &[Class], op: &Op) -> K {
    {
        match op {
            Op::R(Reg::Rn(_)) => K::N,
            Op::R(r) => match class(classes, *r) {
                Class::H => K::H,
                Class::W => K::W,
                Class::P => K::P,
            },
            Op::Lo(_) | Op::Hi(_) => K::H,
            Op::Imm(v) => K::Imm(*v),
            Op::Lab(_) => K::Lab,
            Op::Ext(_) => K::Ext,
            Op::Raw("pstatus") => K::Status,
            Op::M(m) => {
                let (units, frame) = match m.base {
                    Base::Reg(_) if m.off == 0 || m.idx => (0, false),
                    Base::Reg(_) if small(m.off as i64) => (1, false),
                    Base::Reg(_) => return K::Other,
                    Base::Abs => (2, false),
                    Base::Fp { .. } if m.idx => (0, true),
                    _ => (1, true),
                };
                if m.long {
                    K::M32(units, frame)
                } else {
                    K::M16(units, frame)
                }
            }
            _ => K::Other,
        }
    }
}

fn legal(classes: &[Class], ins: &Ins) -> bool {
    {
        use K::*;
        let k: Vec<K> = ins.ops.iter().map(|op| kind(classes, op)).collect();
        let units: u8 = k.iter().map(|k| k.units()).sum();
        // An operation on a word in place.  With an absolute address, the
        // chip left the word as it was.
        let in_place = ins.ops.len() >= 2
            && ins.ops[0] == ins.ops[1]
            && matches!(k[0], M16(0 | 1, _))
            && !matches!(&ins.ops[0], Op::M(m) if m.idx);
        // A step of a word or of two words in place, in the read-modify-write
        // form.
        if matches!(ins.mn, "inc" | "dec")
            && ins.ops.first() == Some(&Op::Raw("rmw1"))
            && matches!(k.get(1), Some(M16(..) | M32(..)))
            && !matches!(&ins.ops[1], Op::M(m) if m.idx || m.post)
        {
            return true;
        }
        match (ins.mn, k.as_slice()) {
            (mn, [_, _, H]) if ALU.contains(&mn) && in_place => return true,
            ("inc" | "dec", [_, _]) if in_place => return true,
            ("setbit" | "clearbit", [M16(..), Imm(_)]) => return true,
            _ => {}
        }
        // One frame operand, so that a far frame word can go through rn7.
        if k.iter().filter(|k| k.frame()).count() > 1 {
            return false;
        }
        let i16s = |v: i64| (-0x8000..0x8000).contains(&v);
        match (ins.mn, k.as_slice()) {
            ("move", [H, H | P | N | Imm(_) | Lab | M16(..)]) => true,
            ("move", [W, W | H | M32(..) | M16(..)]) => true,
            ("move", [W, Imm(v)]) => i16s(*v),
            ("move", [P | N, H | Imm(_) | Lab | M16(..)]) => true,
            ("move", [M16(..), H | P | N]) => true,
            ("move", [M16(..), M16(..)]) => units <= 2,
            ("move", [M16(0, _), Imm(_)]) => true,
            ("move", [M32(..), W]) => true,
            ("move", [H, Ext] | [Ext, H | Imm(_)]) => true,
            ("move", [H, Status]) => true,
            ("moveu", [W, H | M16(..) | Lab]) => true,
            ("moveu", [W, Imm(v)]) => (0..0x10000).contains(v),
            (mn, [H, H | M16(..), H | M16(..)]) if ALU.contains(&mn) => units <= 2,
            (mn, [H, H | M16(..), Imm(_)]) if ALU.contains(&mn) => units == 0,
            (mn, [W, W, W]) if ALU.contains(&mn) => true,
            // A 40-bit sum sign-extends an immediate, and a 40-bit logic
            // operation zero-extends one.
            ("add" | "sub", [W, W, Imm(v)]) => i16s(*v),
            ("and" | "or" | "xor", [W, W, Imm(v)]) => (0..0x10000).contains(v),
            ("inc" | "dec" | "neg" | "not", [H, H] | [W, W]) => true,
            ("cmp" | "cmpu", [H | M16(..), H | M16(..)]) => units <= 2,
            ("cmp" | "cmpu", [H | M16(..), Imm(_)]) => units == 0,
            ("cmp" | "cmpu", [W, W]) => true,
            ("shiftl" | "shifta", [H, H, Imm(v)]) => (-16..=16).contains(v),
            ("shiftl" | "shifta", [W, W | H, Imm(v)]) => (-40..=40).contains(v),
            ("shiftl" | "shifta", [W, W, H]) => true,
            ("mpyuu" | "mpyss" | "mpysu" | "mpyus" | "macuu", [W, H, H]) => true,
            ("testbit", [H | M16(..), Imm(_)]) => true,
            ("max" | "min" | "maxu" | "minu", [H, H] | [W, W]) => true,
            ("lim", [H, W]) => true,
            ("abs", [H, H] | [W, W]) => true,
            ("exp", [H, W]) => true,
            ("macr", [W, H, H]) => true,
            ("extractz", [H, H | M16(0, false), Imm(_)]) => true,
            ("insert", [H, H, Imm(_)]) => true,
            ("changer", [P, P] | [P, P, Imm(_)] | [P, P, H]) => true,
            ("lea", [P, M16(..)]) => true,
            ("callabs", [W]) => true,
            ("push" | "pop", [H | W | P | N]) => true,
            ("bkrep", [H, Lab]) => true,
            ("loopend" | "word" | "label", _) => true,
            (
                "call" | "callc" | "goto" | "gotoc" | "ret" | "repeat" | "nop" | "disi" | "eni",
                _,
            ) => true,
            _ => false,
        }
    }
}

/// Whether a 24-bit encoding exists, for an instruction over physical
/// registers.
pub fn short(ins: &Ins) -> bool {
    {
        use K::*;
        let k: Vec<K> = ins.ops.iter().map(|op| kind(&[], op)).collect();
        if k.iter().any(|k| k.units() > 0) {
            return false;
        }
        let m = |k: &K| matches!(k, M16(0, _));
        let imm8 = |k: &K| matches!(k, Imm(v) if small(*v));
        match (ins.mn, k.as_slice()) {
            ("move", [H, s]) => matches!(s, H | P | N | Status) || imm8(s) || m(s),
            ("move", [W, s]) => matches!(s, W | H | M32(0, _)) || imm8(s) || m(s),
            ("move", [P | N, s]) => matches!(s, H) || imm8(s) || m(s),
            ("move", [d, s]) if m(d) => matches!(s, H | P | N) || m(s),
            ("move", [M32(0, _), W]) => true,
            ("moveu", [W, s]) => matches!(s, H | Imm(0..=255)) || m(s),
            (mn, [H, H, s]) if ALU.contains(&mn) => matches!(s, H) || m(s),
            (mn, [W, W, W]) if ALU.contains(&mn) => true,
            ("inc" | "dec" | "neg" | "not", [H, H] | [W, W]) => true,
            ("cmp" | "cmpu", [H, s]) => matches!(s, H) || m(s),
            ("cmp" | "cmpu", [W, W]) => true,
            ("shiftl" | "shifta", [H, H, Imm(_)] | [W, W | H, Imm(_)] | [W, W, H]) => true,
            // The 24-bit multiply takes halves of a0 to a3.
            ("mpyuu" | "mpyss" | "mpysu" | "mpyus" | "macuu" | "macr", _) => ins.ops[1..]
                .iter()
                .all(|op| matches!(op, Op::R(Reg::Al(n) | Reg::Ah(n)) if *n <= 3)),
            ("testbit" | "setbit" | "clearbit", [d, _]) => m(d),
            ("max" | "min" | "maxu" | "minu", [H, H] | [W, W]) => true,
            ("lim", [H, W]) => true,
            ("abs", [H, H] | [W, W]) | ("exp", [H, W]) => true,
            ("inc" | "dec", [d, _]) if m(d) => true,
            // With another source register, only the 48-bit form has
            // been seen to work.
            ("changer", [P, P, Imm(v)]) => ins.ops[0] == ins.ops[1] && small(*v),
            ("changer", _) => true,
            // The 48-bit call through an accumulator skipped the callee's
            // first program word.
            ("callabs" | "push" | "pop" | "push32" | "pop32" | "leave" | "return" | "nop", _)
            | ("disi" | "eni", _) => true,
            ("repeat", [Imm(v)]) => (0..=255).contains(v),
            ("repeat", [P]) => true,
            ("link", [_, Imm(v)]) => small(*v),
            _ => false,
        }
    }
}

pub fn reg_text(r: Reg) -> String {
    match r {
        Reg::V(n) => format!("v{n}"),
        Reg::Al(n) => format!("a{n}l"),
        Reg::Ah(n) => format!("a{n}h"),
        Reg::A(n) => format!("a{n}"),
        Reg::R(n) => format!("r{n}"),
        Reg::Rn(n) => format!("rn{n}"),
    }
}

fn op_text(op: &Op) -> String {
    match op {
        Op::R(r) => reg_text(*r),
        Op::Lo(r) => format!("{}.lo", reg_text(*r)),
        Op::Hi(r) => format!("{}.hi", reg_text(*r)),
        Op::Imm(v) => format!("{v}"),
        Op::Lab(l) => l.clone(),
        Op::Addr(a) => format!("0x{a:x}"),
        Op::Raw(t) => t.to_string(),
        Op::Ext(n) => format!("(ext)0x{n:x}"),
        Op::Text(t) => t.clone(),
        Op::M(m) => {
            let long = if m.long { "(long*)" } else { "" };
            match m.base {
                Base::Abs => format!("*{long}0x{:04x}", m.off & 0xffff),
                Base::Reg(r) => {
                    let r = reg_text(r);
                    if m.idx {
                        format!("*{long}({r}+rn{})", &r[1..])
                    } else if m.post {
                        format!("*{long}{r}++")
                    } else if m.off == 0 {
                        format!("*{long}{r}")
                    } else {
                        format!("*{long}({r}{:+})", m.off)
                    }
                }
                Base::Fp { .. } if m.idx => format!("*{long}(r7+rn7)"),
                Base::Fp { .. } => format!("*{long}(r7{:+})", m.off),
                Base::Slot(s) => format!("*{long}(slot{s}{:+})", m.off),
                Base::InArg => format!("*{long}(in{:+})", m.off),
                Base::OutArg => format!("*{long}(out{:+})", m.off),
            }
        }
    }
}

impl Ins {
    /// Assembly text; `short` picks the 24-bit encoding.
    pub fn text(&self, short: bool) -> String {
        if let ("word" | "label", [Op::Text(t)]) = (self.mn, self.ops.as_slice()) {
            return t.clone();
        }
        let mut s = String::new();
        write!(s, "{}{}", self.mn, if short { ".24" } else { ".48" }).unwrap();
        if self.mn == "changer" {
            write!(s, " {},{}", op_text(&self.ops[0]), op_text(&self.ops[1])).unwrap();
            if let Some(k) = self.ops.get(2) {
                write!(s, "+{}", op_text(k)).unwrap();
            }
            return s;
        }
        for (i, op) in self.ops.iter().enumerate() {
            s.push(if i == 0 { ' ' } else { ',' });
            s.push_str(&op_text(op));
        }
        // The 48-bit form names the flag of `ifexe`, and the 24-bit one tests
        // `ce1` outside the odd half of a parallel pair.
        match (self.tail, short) {
            (" ifexe(ce1)", true) => s.push_str(" ifexe(ce)"),
            (tail, _) => s.push_str(tail),
        }
        s
    }
}

impl Func {
    /// The function as text, for debugging.
    pub fn dump(&self) -> String {
        let mut s = format!("// {}\n", self.name);
        for b in &self.blocks {
            writeln!(s, "{}:", b.label).unwrap();
            for i in &b.ins {
                writeln!(s, "\t{}", i.text(false)).unwrap();
            }
        }
        s
    }
}
