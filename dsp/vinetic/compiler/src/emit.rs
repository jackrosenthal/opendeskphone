//! Frames, pipeline-hazard padding, and assembly text.

use crate::mir::{self, Base, Func, Ins, Mem, Op, Reg};
use std::collections::{BTreeSet, HashMap, HashSet};

pub enum Item {
    Label(String),
    Ins(Ins),
    Comment(String),
}

fn raw(mn: &'static str, ops: Vec<Op>) -> Ins {
    Ins::new(mn, ops)
}

/// Whether a function has a frame: stack slots, or stack arguments.  A
/// function without one may keep values in `r7`.
pub fn framed(f: &Func) -> bool {
    !f.slots.is_empty()
        || f.out_words > 0
        || f.blocks.iter().flat_map(|b| &b.ins).any(|ins| {
            ins.ops
                .iter()
                .any(|op| matches!(op, Op::M(m) if m.base == Base::InArg))
        })
}

/// Add the prologue and the epilogues, give frame words their offsets,
/// and expand what needs physical registers to expand.
pub fn finalize(f: Func) -> Vec<Item> {
    let has_frame = framed(&f);
    // The registers that the function changes: the ones that
    // instructions name, the ones that calls change, and the index
    // registers that operands load.
    let mut lo = [false; 6];
    let mut hi = [false; 6];
    let mut whole = [false; 6];
    let mut written_r = BTreeSet::new();
    let mut written_rn = BTreeSet::new();
    for ins in f.blocks.iter().flat_map(|b| &b.ins) {
        for d in ins.defs_uses().0 {
            match d {
                Reg::A(n) => whole[n as usize] = true,
                Reg::Al(n) => lo[n as usize] = true,
                Reg::Ah(n) => hi[n as usize] = true,
                Reg::R(n) if n != 7 || !has_frame => {
                    written_r.insert(n);
                }
                Reg::Rn(n) => {
                    written_rn.insert(n);
                }
                _ => {}
            }
        }
        if let ("changer", [_, Op::R(Reg::R(s)), Op::R(Reg::Al(_) | Reg::Ah(_))]) =
            (ins.mn, ins.ops.as_slice())
        {
            written_rn.insert(*s);
        }
        if ins.mn == "lea" {
            written_rn.insert(7);
        }
        for op in &ins.ops {
            if let Op::M(m) = op {
                if let (Base::Reg(Reg::R(n)), Some(_)) = (m.base, m.index) {
                    written_rn.insert(n);
                }
                // A far frame word goes through rn7.
                if matches!(m.base, Base::Slot(_) | Base::InArg | Base::OutArg) {
                    written_rn.insert(7);
                }
            }
        }
    }
    let kept = |r: Reg| mir::units(r).iter().all(|u| f.preserved[*u]);
    written_r.retain(|n| kept(Reg::R(*n)));
    written_rn.retain(|n| kept(Reg::Rn(*n)));

    // Saves and restores, in push order, with the words each takes.
    let mut saves: Vec<(Ins, Ins, i32)> = Vec::new();
    // The pairs that push32 takes.
    for n in 0..4 {
        if written_r.contains(&n) && written_r.contains(&(n + 4)) {
            written_r.remove(&n);
            written_r.remove(&(n + 4));
            let pair = || vec![Op::R(Reg::R(n)), Op::R(Reg::R(n + 4))];
            saves.push((raw("push32", pair()), raw("pop32", pair()), 2));
        }
    }
    let mut save =
        |r: Op, words: i32| saves.push((raw("push", vec![r.clone()]), raw("pop", vec![r]), words));
    for n in written_r {
        save(Op::R(Reg::R(n)), 1);
    }
    for n in written_rn {
        save(Op::R(Reg::Rn(n)), 1);
    }
    for n in 0..6u8 {
        let i = n as usize;
        let (keep_lo, keep_hi) = (kept(Reg::Al(n)), kept(Reg::Ah(n)));
        if whole[i] && keep_lo && keep_hi {
            // A pop of the accumulator changes the guard byte, so the
            // guard byte is restored after.
            save(Op::Raw(["gb0", "gb1", "gb2", "gb3", "gb4", "gb5"][i]), 1);
            save(Op::R(Reg::A(n)), 2);
        } else {
            if (lo[i] || whole[i]) && keep_lo {
                save(Op::R(Reg::Al(n)), 1);
            }
            if (hi[i] || whole[i]) && keep_hi {
                save(Op::R(Reg::Ah(n)), 1);
            }
        }
    }
    // A function that takes calls in any mode saves the modes first and
    // sets them last.
    let (mut enter, mut leave) = (Vec::new(), Vec::new());
    if let Some(modes) = f.modes {
        let mode = |name| Op::Raw(name);
        if modes.ecfg_on_return.is_none() {
            enter.push(raw("push", vec![mode("ecfg")]));
        }
        enter.push(raw("push", vec![mode("pacfg")]));
        enter.push(raw("move", vec![mode("ecfg"), Op::Imm(0)]));
        enter.push(raw("move", vec![mode("pacfg"), Op::Imm(0)]));
        leave.push(raw("pop", vec![mode("pacfg")]));
        leave.push(match modes.ecfg_on_return {
            Some(ecfg) => raw("move", vec![mode("ecfg"), Op::Imm(i64::from(ecfg))]),
            None => raw("pop", vec![mode("ecfg")]),
        });
    }
    let pushed: i32 = saves.iter().map(|s| s.2).sum::<i32>()
        + enter.iter().filter(|i| i.mn == "push").count() as i32;

    let mut used = 0;
    let slot_off: Vec<i32> = f
        .slots
        .iter()
        .map(|s| {
            used += s.words;
            1 - used
        })
        .collect();
    let size = used + f.out_words;
    let framed = has_frame;

    let mut items = vec![Item::Comment(f.name.clone())];
    for (bi, b) in f.blocks.iter().enumerate() {
        items.push(Item::Label(b.label.clone()));
        if bi == 0 {
            items.extend(enter.iter().cloned().map(Item::Ins));
            for (push, _, _) in &saves {
                items.push(Item::Ins(push.clone()));
            }
            if framed {
                items.push(Item::Ins(raw(
                    "link",
                    vec![Op::R(Reg::R(7)), Op::Imm(-(size as i64) - 1)],
                )));
            }
        }
        // The index register and the accumulator half whose value the
        // register holds.
        let mut indexed: Option<(u8, Reg)> = None;
        for ins in &b.ins {
            let mut ins = ins.clone();
            for op in &mut ins.ops {
                let Op::M(m) = op else { continue };
                if let (Base::Reg(Reg::R(n)), Some(h)) = (m.base, m.index.take()) {
                    if indexed != Some((n, h)) {
                        items.push(Item::Ins(raw("move", vec![Op::R(Reg::Rn(n)), Op::R(h)])));
                    }
                    indexed = Some((n, h));
                }
                let (off, shared) = match m.base {
                    Base::Slot(s) => (slot_off[s as usize], f.slots[s as usize].shared),
                    Base::InArg => (4 + pushed, false),
                    Base::OutArg => (1 - size, false),
                    _ => continue,
                };
                m.base = Base::Fp { shared };
                m.off += off;
                if !mir::small(m.off as i64) {
                    items.push(Item::Ins(raw(
                        "move",
                        vec![Op::R(Reg::Rn(7)), Op::Imm(m.off as i64)],
                    )));
                    m.idx = true;
                }
            }
            match (ins.mn, ins.ops.as_slice()) {
                ("ret" | "tail", _) => {
                    if framed {
                        items.push(Item::Ins(raw("leave", vec![Op::R(Reg::R(7))])));
                    }
                    for (_, pop, _) in saves.iter().rev() {
                        items.push(Item::Ins(pop.clone()));
                    }
                    items.extend(leave.iter().cloned().map(Item::Ins));
                    if ins.mn == "tail" {
                        ins.mn = "goto";
                        items.push(Item::Ins(ins));
                    } else {
                        items.push(Item::Ins(raw("return", vec![]).tail(",#0")));
                    }
                }
                ("lea", [d, Op::M(m)]) => {
                    items.push(Item::Ins(raw(
                        "move",
                        vec![Op::R(Reg::Rn(7)), Op::Imm(m.off as i64)],
                    )));
                    items.push(Item::Ins(raw(
                        "changer",
                        vec![d.clone(), Op::R(Reg::R(7)), Op::R(Reg::Rn(7))],
                    )));
                }
                ("changer", [d, Op::R(Reg::R(s)), h @ Op::R(Reg::Al(_) | Reg::Ah(_))]) => {
                    items.push(Item::Ins(raw("move", vec![Op::R(Reg::Rn(*s)), h.clone()])));
                    items.push(Item::Ins(raw(
                        "changer",
                        vec![d.clone(), Op::R(Reg::R(*s)), Op::R(Reg::Rn(*s))],
                    )));
                }
                _ => {
                    let (defs, _) = ins.defs_uses();
                    let gone = matches!(ins.mn, "call" | "callc" | "callabs")
                        || indexed.is_some_and(|(_, h)| {
                            defs.iter().any(|d| match (d, h) {
                                (Reg::A(a), Reg::Al(b) | Reg::Ah(b)) => *a == b,
                                (d, h) => *d == h,
                            })
                        });
                    if gone {
                        indexed = None;
                    }
                    items.push(Item::Ins(ins));
                }
            }
            if let Some(Item::Ins(last)) = items.last()
                && last.mn == "changer"
                && matches!(last.ops.get(2), Some(Op::R(Reg::Rn(n))) if indexed.is_some_and(|(i, _)| i == *n))
            {
                indexed = None;
            }
        }
    }
    items
}

/// Memory that an instruction reads or writes, as far as the layout
/// tells one place from another.
#[derive(Clone, PartialEq)]
enum Loc {
    /// Frame words that pointers do not reach.
    Frame(i32, i32),
    Abs(i32, i32),
    /// Words at offsets from a pointer register.
    Ind(Reg, i32, i32),
    Any,
    Stack,
}

impl Loc {
    fn overlaps(&self, o: &Loc) -> bool {
        match (self, o) {
            (Loc::Frame(a, b), Loc::Frame(c, d)) | (Loc::Abs(a, b), Loc::Abs(c, d)) => {
                a <= d && c <= b
            }
            (Loc::Ind(r, a, b), Loc::Ind(q, c, d)) => r != q || a <= d && c <= b,
            (Loc::Any | Loc::Ind(..), Loc::Any | Loc::Abs(..) | Loc::Ind(..))
            | (Loc::Abs(..), Loc::Any | Loc::Ind(..)) => true,
            (Loc::Stack, Loc::Stack) => true,
            _ => false,
        }
    }

    fn of(m: &Mem) -> Loc {
        let end = m.off + m.long as i32;
        match m.base {
            Base::Fp { shared: false } if !m.idx => Loc::Frame(m.off, end),
            Base::Abs => Loc::Abs(m.off, end),
            Base::Reg(r) if !m.post && !m.idx => Loc::Ind(r, m.off, end),
            _ => Loc::Any,
        }
    }
}

fn reads_writes(ins: &Ins) -> (Vec<Loc>, Vec<Loc>) {
    if ins.mn == "word" {
        return (vec![Loc::Any], vec![Loc::Any]);
    }
    if ins.ops.first() == Some(&Op::Raw("rmw1")) {
        let Some(Op::M(m)) = ins.ops.get(1) else {
            unreachable!()
        };
        return (vec![Loc::of(m)], vec![Loc::of(m)]);
    }
    let (mut reads, mut writes) = (Vec::new(), Vec::new());
    for (i, op) in ins.ops.iter().enumerate() {
        if let Op::M(m) = op {
            if i == 0 && ins.has_dest() {
                writes.push(Loc::of(m));
                // An operation in place reads the word, too.
                if ins.mn != "move" {
                    reads.push(Loc::of(m));
                }
            } else {
                reads.push(Loc::of(m));
            }
        }
    }
    match ins.mn {
        "push" | "push32" | "link" | "call" | "callc" | "callabs" => writes.push(Loc::Stack),
        "pop" | "pop32" | "leave" | "return" => reads.push(Loc::Stack),
        _ => {}
    }
    (reads, writes)
}

fn is_ptr(r: &Reg) -> bool {
    matches!(r, Reg::R(_) | Reg::Rn(_))
}

/// Pointer and index registers loaded from an accumulator or from
/// memory, which later instructions see two program words late.
fn slow_writes(ins: &Ins) -> Vec<Reg> {
    let regs = |ops: &[Op]| -> Vec<Reg> {
        ops.iter()
            .filter_map(|op| match op {
                Op::R(r) if is_ptr(r) => Some(*r),
                _ => None,
            })
            .collect()
    };
    match ins.mn {
        "move" if !matches!(ins.ops[1], Op::Imm(_) | Op::Lab(_)) => regs(&ins.ops[..1]),
        "pop" | "pop32" | "leave" => regs(&ins.ops),
        _ => Vec::new(),
    }
}

fn ptr_uses(ins: &Ins) -> Vec<Reg> {
    // A word of a fixed sequence names its registers in `uses`.
    if ins.mn == "word" {
        return ins.uses.iter().copied().filter(is_ptr).collect();
    }
    // A call or a return takes long enough for the registers that the
    // other side reads.
    let mut out = Vec::new();
    for (i, op) in ins.ops.iter().enumerate() {
        match op {
            Op::M(Mem {
                base: Base::Reg(r), ..
            }) => {
                out.push(*r);
                if let (true, Reg::R(n)) = (matches!(op, Op::M(m) if m.idx), r) {
                    out.push(Reg::Rn(*n));
                }
            }
            Op::M(m) if m.idx => out.push(Reg::Rn(7)),
            Op::R(r) if is_ptr(r) && (i > 0 || !ins.has_dest()) => out.push(*r),
            _ => {}
        }
    }
    out
}

fn acc_of(op: &Op) -> Option<usize> {
    match op {
        Op::R(Reg::Al(n) | Reg::Ah(n) | Reg::A(n)) => Some(*n as usize),
        _ => None,
    }
}

/// A function's code, or the trap.
pub struct Unit {
    pub name: String,
    pub items: Vec<Item>,
    /// The program address that the caller chose.
    pub at: Option<u32>,
}

pub struct Layout {
    pub text: String,
    pub labels: HashMap<String, u32>,
    /// Start and end address of each unit.
    pub spans: Vec<(u32, u32)>,
    /// The end of the units without a chosen address.
    pub end: u32,
}

/// The units in the order of the text.
enum Entry<'a> {
    Org(u32),
    Unit(usize),
    Item(&'a Item),
}

fn is_branch(ins: &Ins) -> bool {
    matches!(ins.mn, "goto" | "gotoc" | "call" | "callc")
}

/// Instructions that stay where they are: transfers of control, stack
/// operations, the two halves of a repeat, and what reads or changes a
/// peripheral register, the interrupt mask, or a mode.
/// Whether the instruction sets `ecfg` for the instructions behind it
/// that name a mode.
fn mode_switch(ins: &Ins) -> bool {
    ins.mn == "move"
        && ins.ops.first() == Some(&Op::Raw("ecfg"))
        && matches!(ins.ops.get(1), Some(Op::Imm(_)))
}

fn fixed(ins: &Ins) -> bool {
    ins.glue
        || ins.alone
        || !mode_switch(ins)
            && ins
                .ops
                .iter()
                .any(|op| matches!(op, Op::Ext(_) | Op::Raw("pstatus" | "ecfg" | "pacfg")))
        || matches!(
            ins.mn,
            "goto"
                | "gotoc"
                | "call"
                | "callc"
                | "callabs"
                | "return"
                | "repeat"
                | "push"
                | "pop"
                | "push32"
                | "pop32"
                | "link"
                | "leave"
                | "disi"
                | "eni"
                | "bkrep"
                | "loopend"
                | "loadce1"
        )
}

fn acc_overlap(a: Reg, b: Reg) -> bool {
    let acc = |r: Reg| match r {
        Reg::Al(n) => Some((n, 1)),
        Reg::Ah(n) => Some((n, 2)),
        Reg::A(n) => Some((n, 3)),
        _ => None,
    };
    match (acc(a), acc(b)) {
        (Some((n, x)), Some((m, y))) => n == m && x & y != 0,
        _ => a == b,
    }
}

/// Registers written and read, with the index registers of operands.
fn regs(ins: &Ins) -> (Vec<Reg>, Vec<Reg>) {
    let (defs, mut uses) = ins.defs_uses();
    for op in &ins.ops {
        if let Op::M(m) = op
            && m.idx
        {
            uses.push(match m.base {
                Base::Reg(Reg::R(n)) => Reg::Rn(n),
                _ => Reg::Rn(7),
            });
        }
    }
    (defs, uses)
}

fn writes_flags(ins: &Ins) -> bool {
    matches!(ins.mn, "cmp" | "cmpu" | "testbit")
        || ins.ops.first() == Some(&Op::Raw("rmw1"))
        || ins.has_dest()
            && match ins.ops.first() {
                Some(Op::M(_)) => ins.mn != "move",
                op => op.and_then(acc_of).is_some(),
            }
}

/// Place the units: the ones without an address in sequence from `base`,
/// then each other one at its address.  Two 24-bit instructions in a row
/// share a program word, nop words go where the pipeline needs distance,
/// and a branch within a unit is 24 bits when its target is near.
/// Instructions between labels and transfers of control change places
/// when that fills a half word or a nop word.
///
/// A unit's size does not depend on any address: a transfer to another
/// unit is always 48 bits.
pub fn layout(units: &[Unit], base: u32) -> Layout {
    let mut entries = vec![Entry::Org(base)];
    let mut long = HashSet::new();
    let sequential = units.iter().enumerate().filter(|(_, u)| u.at.is_none());
    let placed = units.iter().enumerate().filter(|(_, u)| u.at.is_some());
    for (i, u) in sequential.chain(placed) {
        if let Some(at) = u.at {
            entries.push(Entry::Org(at));
        }
        entries.push(Entry::Unit(i));
        let own: HashSet<&str> = u
            .items
            .iter()
            .filter_map(|item| match item {
                Item::Label(l) => Some(l.as_str()),
                _ => None,
            })
            .collect();
        for item in &u.items {
            if let Item::Ins(ins) = item
                && is_branch(ins)
                && ins.ops.iter().any(|op| match op {
                    Op::Lab(l) => !own.contains(l.as_str()),
                    Op::Addr(_) => true,
                    _ => false,
                })
            {
                long.insert(entries.len());
            }
            entries.push(Entry::Item(item));
        }
    }
    loop {
        let (out, grow) = place(&entries, units.len(), &long);
        if grow.is_empty() {
            return out;
        }
        long.extend(grow);
    }
}

struct Placer<'a> {
    base: u32,
    long: &'a HashSet<usize>,
    lines: Vec<String>,
    word: u32,
    /// The instruction times of each word so far: 2 for a sequential
    /// pair, 1 for a parallel pair or a 48-bit instruction.
    weights: Vec<u8>,
    /// Stores: the word, the place, and the instruction's `copy`.
    writes: Vec<(u32, Loc, u32)>,
    slow: HashMap<Reg, u32>,
    acc_written: [Option<u32>; 6],
    /// The line, the word, and the instruction of a 24-bit instruction
    /// that waits for a partner.
    open: Option<(usize, u32, &'a Ins)>,
    /// The line and the word of a word closed with a parallel nop, which
    /// a sequential nop may replace to add an instruction time.
    closed: Option<(usize, u32)>,
    glued: bool,
    branches: Vec<(usize, u32, &'a Op)>,
    labels: HashMap<String, u32>,
    /// The first line of the labels since the last instruction, and the
    /// labels.
    pending: Option<(usize, Vec<String>)>,
    unit: Option<usize>,
    spans: Vec<(u32, u32)>,
    /// The first word of the block loop that the code is in.
    loop_start: Option<u32>,
    /// The instructions in the first two words of the block loop, with
    /// their word in the block.
    loop_first: Vec<(u32, &'a Ins)>,
    /// The last instruction is a transfer of control.
    last_branch: bool,
    /// An instruction for the odd half beside the next branch.
    partner: Option<&'a Ins>,
    /// The word of the last `loadce1` that ends full mode
    /// ([`crate::ccfg`]): `ifexe` waits four words behind it.
    ce_switch: Option<u32>,
}

/// How an instruction joins the code.
#[derive(Clone, Copy, PartialEq)]
enum Join {
    /// The open half as a sequential partner where the pipeline allows,
    /// else a new word.
    Any,
    Parallel,
    Word,
}

impl<'a> Placer<'a> {
    /// Fill the open half with a nop that makes a parallel pair, one
    /// instruction time.
    fn close(&mut self) {
        if let Some((line, w, _)) = self.open.take() {
            self.lines[line].push_str(" || nop");
            self.closed = Some((line, w));
        }
    }

    /// Fill the open half with a parallel nop for good: the word belongs
    /// to its instruction alone.
    fn close_parallel(&mut self) {
        if let Some((line, _, _)) = self.open.take() {
            self.lines[line].push_str(" || nop");
        }
    }

    /// Whether the word before the next one is closed with a parallel nop.
    fn can_widen(&self) -> bool {
        matches!(self.closed, Some((_, w)) if w + 1 == self.word)
    }

    /// Turn the parallel nop of the word before the next one into a
    /// sequential nop, which adds an instruction time without a word.
    fn widen(&mut self) {
        let (line, w) = self.closed.take().expect("no word to widen");
        let l = &mut self.lines[line];
        l.truncate(l.len() - " || nop".len());
        l.push_str("\n\tnop");
        self.weights[w as usize] = 2;
    }

    /// End the unit at the next program word.
    fn end_unit(&mut self) {
        self.close();
        if let Some(u) = self.unit.take() {
            self.spans[u].1 = self.base + 2 * self.word;
        }
        // Code before does not run into code after.
        self.reset();
        self.pending = None;
    }

    fn reset(&mut self) {
        self.writes.clear();
        self.slow.clear();
        self.acc_written = [None; 6];
        self.closed = None;
    }

    fn short(&self, idx: usize, ins: &Ins) -> bool {
        if is_branch(ins) {
            !self.long.contains(&idx)
        } else {
            mir::short(ins)
        }
    }

    /// The instruction times of the words after word `from` and before
    /// word `to`, counted up to 2.
    fn times(&self, from: u32, to: u32) -> u32 {
        let mut sum = 0;
        for w in from + 1..to {
            sum += u32::from(self.weights[w as usize]);
            if sum >= 2 {
                break;
            }
        }
        sum
    }

    /// Whether the pipeline lets the instruction run in word `at`, where
    /// `between(w)` gives the instruction times of the words after word
    /// `w` and before word `at`.
    fn ok(&self, ins: &Ins, at: u32, between: impl Fn(u32) -> u32) -> bool {
        let (reads, _) = reads_writes(ins);
        for (w, loc, copy) in &self.writes {
            // One word between a store and a load of the word.
            if (ins.copy == 0 || ins.copy != *copy)
                && reads.iter().any(|r| r.overlaps(loc))
                && at < w + 2
            {
                return false;
            }
        }
        for r in ptr_uses(ins) {
            // Two instruction times between a slow load and the use.
            if let Some(load) = self.slow.get(&r)
                && (at <= *load || between(*load) < 2)
            {
                return false;
            }
        }
        // A pointer register, and a call through an accumulator, take
        // the accumulator's value from before the preceding program
        // word.
        let late = if ins.mn == "callabs" {
            ins.ops.first()
        } else if slow_writes(ins).is_empty() {
            None
        } else {
            ins.ops.get(1)
        };
        let written = |r: &Reg| acc_of(&Op::R(*r)).and_then(|n| self.acc_written[n]);
        if let Some(w) = late.and_then(acc_of).and_then(|n| self.acc_written[n])
            && at < w + 2
        {
            return false;
        }
        // A word of a fixed sequence that moves an accumulator into `rl` or
        // `rm` takes the accumulators as a pointer register's load does.
        if let ("word", [Op::Text(t)]) = (ins.mn, ins.ops.as_slice())
            && (t.starts_with("move rl") || t.starts_with("move rm"))
            && ins.uses.iter().filter_map(written).any(|w| at < w + 2)
        {
            return false;
        }
        if ins.tail.contains("ifexe") && self.ce_switch.is_some_and(|w| at < w + 5) {
            return false;
        }
        // A count in a register two words before `bkrep` worked on the
        // chip, and none before did not.
        if ins.mn == "bkrep"
            && let Some(w) = ins
                .ops
                .first()
                .and_then(acc_of)
                .and_then(|n| self.acc_written[n])
            && at < w + 3
        {
            return false;
        }
        true
    }

    /// Whether the instruction may take the odd half of the open word.
    fn fits_open(&self, ins: &Ins) -> bool {
        matches!(self.open, Some((_, w, _)) if self.ok(ins, w, |l| self.times(l, w)))
    }

    /// The first word that the pipeline lets the instruction run in, with
    /// words of two nops in front where it waits.
    fn need(&self, ins: &Ins) -> u32 {
        if let Some((_, w, _)) = self.open
            && self.fits_open(ins)
        {
            return w;
        }
        (0..)
            .map(|pad| self.word + pad)
            .find(|at| {
                let pad = 2 * (at - self.word);
                self.ok(ins, *at, |l| self.times(l, self.word) + pad)
            })
            .unwrap()
    }

    /// The nops in front of a new word for `ins`, and for `next` in the
    /// same word, with the fewest instruction times and then the fewest
    /// words: whether the word before takes a sequential nop, and the
    /// instruction times of each word of nops.
    fn padding(&self, ins: &Ins, next: Option<&Ins>) -> (bool, Vec<u8>) {
        for times in 0u32.. {
            for widen in [true, false] {
                if widen && (!self.can_widen() || times == 0) {
                    continue;
                }
                let rest = times - u32::from(widen);
                for twos in (0..=rest / 2).rev() {
                    let mut pads = vec![2u8; twos as usize];
                    pads.resize((rest - twos) as usize, 1);
                    let at = self.word + pads.len() as u32;
                    let between = |l: u32| {
                        let wide = widen && l + 1 < self.word;
                        self.times(l, self.word) + rest + u32::from(wide)
                    };
                    if self.ok(ins, at, between) && next.is_none_or(|n| self.ok(n, at, between)) {
                        return (widen, pads);
                    }
                }
            }
        }
        unreachable!()
    }

    /// The first word that an instruction of the first two words of a
    /// block loop may run in on the next pass, after the last words of
    /// the pass before.
    fn need_again(&self, ins: &Ins) -> u32 {
        let (reads, _) = reads_writes(ins);
        let mut need = 0;
        for (w, loc, copy) in &self.writes {
            if (ins.copy == 0 || ins.copy != *copy) && reads.iter().any(|r| r.overlaps(loc)) {
                need = need.max(w + 2);
            }
        }
        for r in ptr_uses(ins) {
            if let Some(load) = self.slow.get(&r) {
                need = need.max(load + 3);
            }
        }
        let late = if slow_writes(ins).is_empty() {
            None
        } else {
            ins.ops.get(1)
        };
        if let Some(w) = late.and_then(acc_of).and_then(|n| self.acc_written[n]) {
            need = need.max(w + 2);
        }
        need
    }

    /// End a block loop with the label behind the last word.  The block
    /// takes six words at least, and a label or a branch in the last word
    /// would leave the block early, so nops fill.
    fn end_loop(&mut self, end: &str) {
        let start = self.loop_start.take().expect("a loop end without bkrep");
        self.close();
        self.closed = None;
        let mut pad = u32::from(self.pending.is_some() || self.last_branch);
        for (k, ins) in std::mem::take(&mut self.loop_first) {
            pad = pad.max(self.need_again(ins).saturating_sub(self.word + k));
        }
        pad = pad.max((start + 6).saturating_sub(self.word));
        for _ in 0..pad {
            self.lines.push("\tnop\n\tnop".into());
            self.weights.push(2);
            self.word += 1;
        }
        self.labels
            .insert(end.to_string(), self.base + 2 * self.word);
        self.lines.push(format!("{end}:"));
        self.pending = None;
        self.last_branch = false;
    }

    fn put(&mut self, idx: usize, ins: &'a Ins, next: Option<&Ins>, join: Join) {
        if let ("label", [Op::Text(l)]) = (ins.mn, ins.ops.as_slice()) {
            self.close();
            self.labels.insert(l.clone(), self.base + 2 * self.word);
            self.lines.push(format!("{l}:"));
            self.pending = None;
            return;
        }
        let mut partnered: Option<&'a Ins> = None;
        let short = self.short(idx, ins);
        if ins.mn == "bkrep" {
            // The nops for the count go behind the labels, for a jump too.
            self.pending = None;
        }
        if ins.alone || ins.glue {
            self.close();
        }
        let partner = match self.open {
            Some((line, w, _))
                if short
                    && join != Join::Word
                    && !(self.partner.is_some() && is_branch(ins))
                    && self.fits_open(ins) =>
            {
                Some((line, w))
            }
            _ => None,
        };
        let (at, odd) = match partner {
            Some((line, w)) => {
                self.open = None;
                if join == Join::Parallel {
                    let text = format!(" || {}", ins.text(true));
                    self.lines[line].push_str(&text);
                } else {
                    self.weights[w as usize] = 2;
                    self.lines.push(format!("\t{}", ins.text(true)));
                }
                (w, true)
            }
            None => {
                assert!(
                    !self.glued,
                    "an instruction lost its partner: {}",
                    ins.text(short)
                );
                self.close();
                let (widen, pads) = match self.partner.filter(|_| is_branch(ins)) {
                    Some(x) => self.padding(ins, Some(x)),
                    None => self.padding(ins, if ins.glue { next } else { None }),
                };
                if widen {
                    self.widen();
                }
                self.closed = None;
                let at = self.word + pads.len() as u32;
                let text = |p: u8| {
                    if p == 2 {
                        "\tnop\n\tnop"
                    } else {
                        "\tnop || nop"
                    }
                };
                // A jump takes long enough by itself, so only the code
                // that runs into a label waits before the label.
                match &self.pending {
                    Some((line, labels)) => {
                        for p in &pads {
                            self.lines.insert(*line, text(*p).into());
                        }
                        for l in labels {
                            self.labels.insert(l.clone(), self.base + 2 * at);
                        }
                    }
                    None => {
                        for p in &pads {
                            self.lines.push(text(*p).into());
                        }
                    }
                }
                self.weights.extend(&pads);
                self.weights.push(1);
                self.word = at + 1;
                // After a branch in the even half of a sequential pair
                // that is not taken, the chip changed an accumulator
                // that the code does not name.
                if short
                    && matches!(
                        ins.mn,
                        "call" | "callc" | "callabs" | "goto" | "gotoc" | "return"
                    )
                {
                    let x = self.partner.take();
                    let odd = x.map_or("nop".to_string(), |x| x.text(true));
                    self.lines.push(format!("\t{} || {odd}", ins.text(true)));
                    partnered = x;
                } else if short {
                    self.lines.push(format!("\t{}", ins.text(true)));
                    self.open = Some((self.lines.len() - 1, at, ins));
                } else {
                    self.lines.push(format!("\t{}", ins.text(false)));
                }
                (at, false)
            }
        };
        self.glued = ins.glue;
        self.pending = None;
        if ins.mn == "bkrep" {
            self.loop_start = Some(at + 1);
        } else if let Some(start) = self.loop_start
            && at < start + 2
        {
            self.loop_first.push((at - start, ins));
        }
        self.last_branch = is_branch(ins);
        if ins.alone {
            self.close_parallel();
        }
        if short
            && is_branch(ins)
            && let Some(t) = ins
                .ops
                .iter()
                .find(|op| matches!(op, Op::Lab(_) | Op::Addr(_)))
        {
            self.branches
                .push((idx, self.base + 2 * at + odd as u32, t));
        }
        self.note(at, ins);
        if let Some(x) = partnered {
            self.note(at, x);
        }
        match ins.mn {
            // A jump, a call, and a return end the wait.
            "goto" | "return" | "call" => self.ce_switch = None,
            _ if crate::ccfg::is_settle(ins) => self.ce_switch = Some(at),
            _ => {}
        }
        if matches!(ins.mn, "call" | "callabs" | "goto" | "return") {
            self.reset();
        }
    }

    /// Take the effects of an instruction in word `at` into account for
    /// the instructions behind: stores, and loads of pointer registers.
    fn note(&mut self, at: u32, ins: &Ins) {
        let (_, wr) = reads_writes(ins);
        let slow_now = slow_writes(ins);
        self.writes.retain(|(w, _, _)| w + 2 > at);
        self.writes
            .extend(wr.into_iter().map(|loc| (at, loc, ins.copy)));
        // A word of a fixed sequence may write any accumulator.
        if ins.mn == "word" {
            self.acc_written = [Some(at); 6];
        }
        if ins.has_dest() || ins.mn == "pop" {
            if let Some(n) = ins.ops.first().and_then(acc_of) {
                self.acc_written[n] = Some(at);
            }
            if let Some(Op::R(r)) = ins.ops.first() {
                self.slow.remove(r);
            }
        }
        // A pointer register that changes no longer tells where a store
        // went.
        for d in ins.defs_uses().0 {
            for (_, loc, _) in &mut self.writes {
                if matches!(loc, Loc::Ind(r, ..) if *r == d) {
                    *loc = Loc::Any;
                }
            }
        }
        for op in &ins.ops {
            if let Op::M(Mem {
                base: Base::Reg(r),
                post: true,
                ..
            }) = op
            {
                self.slow.remove(r);
            }
        }
        for r in slow_now {
            self.slow.insert(r, at);
        }
    }

    /// Put the slot words behind the call just placed, and give the call
    /// its count of delay slots.
    fn fill_slots(&mut self, call: &Ins, slots: &[(usize, &'a Ins)]) {
        let line = self.lines.last_mut().unwrap();
        *line = line.replacen(",#0", &format!(",#{}", slots.len()), 1);
        for (idx, ins) in slots {
            self.put(*idx, ins, None, Join::Word);
            self.close_parallel();
        }
        self.closed = None;
        if call.mn == "call" {
            self.reset();
        }
    }

    /// The instructions of a segment that go into the delay slots of the
    /// call after the segment, in order.  The callee's first word follows
    /// the last slot word, so the last slot takes a move of an immediate
    /// into a pointer or index register or a `changer`, which the next
    /// instruction sees, and the slot before it may write an accumulator
    /// or memory, which the second word behind sees
    /// (docs/src/content/docs/dev-guide/carmel-semantics.md, "Latency" and
    /// "Delay slots").
    fn slots(&self, seg: &[(usize, &'a Ins)], call: &Ins) -> Vec<usize> {
        // 2 for an instruction that the next one sees, 1 for one that the
        // second one behind sees.
        let reach = |ins: &Ins| {
            let flags = call.mn == "callc" && writes_flags(ins);
            // A slot runs before the callee, under the caller's `ccfg1`.
            if fixed(ins) || ins.keep || flags || !ins.has_dest() || ins.tail.contains("ifexe") {
                return 0;
            }
            let into_ptr = matches!(ins.ops.first(), Some(Op::R(r)) if is_ptr(r));
            if ins.mn == "changer"
                || into_ptr && matches!(ins.ops.get(1), Some(Op::Imm(_) | Op::Lab(_)))
            {
                2
            } else if into_ptr || !slow_writes(ins).is_empty() {
                0
            } else {
                1
            }
        };
        let n = seg.len();
        let before = order(seg, Some(call), false);
        // An instruction that only the slots behind it wait for, and that
        // waits for no instruction of the segment in the pipeline.
        let free = |j: usize, behind: &[usize]| {
            let (_, ins) = seg[j];
            (0..n).all(|k| behind.contains(&k) || !before[k].contains(&j))
                && before[j].iter().all(|i| wait(seg[*i].1, ins) == 0)
                && self.ok(ins, self.word, |l| self.times(l, self.word))
        };
        let Some(last) = (0..n)
            .rev()
            .find(|j| reach(seg[*j].1) == 2 && free(*j, &[]))
        else {
            return Vec::new();
        };
        match (0..n)
            .rev()
            .find(|j| *j != last && reach(seg[*j].1) > 0 && free(*j, &[last]))
        {
            Some(first) => vec![first, last],
            None => vec![last],
        }
    }

    /// Place instructions that may change places.  `last` is the fixed
    /// instruction after them, and `flags` tells whether a conditional
    /// instruction reads the flags that they leave.
    fn segment(&mut self, seg: &[(usize, &'a Ins)], last: Option<(usize, &'a Ins)>, flags: bool) {
        let n = seg.len();
        let before = order(seg, last.map(|(_, b)| b), flags);
        // The words from an instruction's start to the segment's end
        // along the longest chain of instructions that wait for one
        // another, in half words.
        let mut path = vec![0u32; n];
        for i in (0..n).rev() {
            let own = if self.short(seg[i].0, seg[i].1) { 1 } else { 2 };
            let mut rest = last.map_or(0, |(_, b)| wait(seg[i].1, b));
            for j in i + 1..n {
                if before[j].contains(&i) {
                    rest = rest.max(wait(seg[i].1, seg[j].1) + path[j]);
                }
            }
            path[i] = own + rest;
        }
        let shorts: Vec<bool> = seg.iter().map(|(i, ins)| self.short(*i, ins)).collect();
        let short = |j: usize| shorts[j];
        let mut done = vec![false; n];
        let mut left = n;
        while left > 0 {
            let ready: Vec<usize> = (0..n)
                .filter(|j| !done[*j] && before[*j].iter().all(|i| done[*i]))
                .collect();
            // The odd half of a parallel pair writes the second set of
            // flags, so an instruction there writes flags only when a later
            // one of the segment writes them again.
            let odd_ok = |j: usize| {
                !writes_flags(seg[j].1)
                    || (0..n).any(|k| k != j && !done[k] && writes_flags(seg[k].1))
            };
            let mut join = Join::Any;
            let mut pick = None;
            match self.open {
                Some((_, _, x)) if !fixed(x) => {
                    // A partner for the open half: one that runs beside it,
                    // or else one that would not run beside another.
                    let beside = |j: usize| {
                        short(j) && self.fits_open(seg[j].1) && parallel(x, seg[j].1) && odd_ok(j)
                    };
                    pick = ready
                        .iter()
                        .copied()
                        .filter(|j| beside(*j))
                        .min_by_key(|j| (std::cmp::Reverse(path[*j]), *j));
                    if pick.is_some() {
                        join = Join::Parallel;
                    } else {
                        let alone = |j: usize| {
                            !ready.iter().any(|k| {
                                *k != j && short(*k) && parallel(seg[j].1, seg[*k].1) && odd_ok(*k)
                            })
                        };
                        pick = ready
                            .iter()
                            .copied()
                            .find(|j| short(*j) && self.fits_open(seg[*j].1) && alone(*j));
                        if pick.is_none() {
                            join = Join::Word;
                        }
                    }
                }
                Some(_) => {
                    pick = ready
                        .iter()
                        .copied()
                        .find(|j| short(*j) && self.fits_open(seg[*j].1));
                }
                None => {}
            }
            let pick = pick.unwrap_or_else(|| {
                let fits: Vec<usize> = ready
                    .iter()
                    .copied()
                    .filter(|j| self.need(seg[*j].1) <= self.word)
                    .collect();
                // The instruction that the most waits for goes first, so
                // that others fill its latency.
                let first = fits
                    .iter()
                    .copied()
                    .min_by_key(|j| (std::cmp::Reverse(path[*j]), *j));
                let Some(first) = first else {
                    // Every instruction waits: take the one that waits
                    // least.
                    return ready
                        .iter()
                        .copied()
                        .min_by_key(|j| (self.need(seg[*j].1), *j))
                        .unwrap();
                };
                if !short(first) {
                    return first;
                }
                // A 24-bit instruction wants a partner: another one
                // that is ready, or one that only waits for this one.
                let partner = fits.iter().any(|j| *j != first && short(*j))
                    || (0..n).any(|j| {
                        !done[j]
                            && j != first
                            && short(j)
                            && before[j].iter().all(|i| done[*i] || *i == first)
                            && !before[j].iter().all(|i| done[*i])
                    });
                if partner {
                    return first;
                }
                // Without one, a 48-bit instruction goes first, and this
                // one may pair later.
                fits.iter().copied().find(|j| !short(*j)).unwrap_or(first)
            });
            let (idx, ins) = seg[pick];
            self.put(idx, ins, None, join);
            done[pick] = true;
            left -= 1;
        }
    }
}

/// Whether `odd` may run beside `even` in a parallel pair `even || odd`
/// with the effect of the two in sequence: both halves read registers
/// and memory as the pair finds them, the odd half writes the second
/// set of flags, and two memory words read in each half need two banks
/// (docs/src/content/docs/dev-guide/carmel-semantics.md, "Pairs").  The
/// caller checks the flags.
fn parallel(even: &Ins, odd: &Ins) -> bool {
    if fixed(even) || fixed(odd) || !odd_half(odd) {
        return false;
    }
    let (de, _) = regs(even);
    let (dodd, uodd) = regs(odd);
    let hit = |a: &[Reg], b: &[Reg]| a.iter().any(|x| b.iter().any(|y| acc_overlap(*x, *y)));
    // Both halves writing one accumulator corrupted the other part.
    let acc = |r: &Reg| match r {
        Reg::Al(n) | Reg::Ah(n) | Reg::A(n) => Some(*n),
        _ => None,
    };
    let same_acc = de
        .iter()
        .filter_map(acc)
        .any(|n| dodd.iter().filter_map(acc).any(|m| m == n));
    if hit(&de, &uodd) || hit(&de, &dodd) || same_acc {
        return false;
    }
    // The halves share the pointer unit (`pp_*` of the `pairs` suite).
    let (re, we) = reads_writes(even);
    let (ro, wo) = reads_writes(odd);
    let (words_e, words_o) = (re.len() + we.len(), ro.len() + wo.len());
    let long = |ins: &Ins| ins.ops.iter().any(|op| matches!(op, Op::M(m) if m.long));
    let into_ptr =
        |ins: &Ins| ins.has_dest() && matches!(ins.ops.first(), Some(Op::R(r)) if is_ptr(r));
    let immediate = |ins: &Ins| {
        into_ptr(ins) && ins.mn == "move" && matches!(ins.ops.get(1), Some(Op::Imm(_) | Op::Lab(_)))
    };
    let slow = |ins: &Ins| into_ptr(ins) && ins.mn != "changer" && !immediate(ins);
    // Two loads of pointer or index registers from accumulators or memory
    // lost both.
    if slow(even) && slow(odd) {
        return false;
    }
    // Two `changer` that each move a pointer from one of the groups
    // `r0`-`r3` and `r4`-`r7` into the other, the same way, gave the odd
    // half the even half's value (`cq_*` and `cp_*` of the `pairs` suite).
    let crosses = |ins: &Ins| match (ins.mn, ins.ops.first(), ins.ops.get(1)) {
        ("changer", Some(Op::R(Reg::R(d))), Some(Op::R(Reg::R(s)))) => {
            ((*d < 4) != (*s < 4)).then_some(*d < 4)
        }
        _ => None,
    };
    if crosses(even).is_some() && crosses(even) == crosses(odd) {
        return false;
    }
    // A move between two memory words, and a 32-bit access, lost
    // themselves and the other half when the other half named a pointer
    // or index register of the same number, e.g., `move *r0,*r1 ||
    // changer r4,r1` and `move *r0,*r1 || move rn1,4`.
    let (ne, no) = (ptr_numbers(even), ptr_numbers(odd));
    let shared = ne.iter().any(|n| no.contains(n));
    let wide = |ins: &Ins, words: usize| words == 2 || long(ins);
    if shared && (wide(even, words_e) || wide(odd, words_o)) {
        return false;
    }
    // Beside a 32-bit access: an instruction without memory and pointer
    // loads, an immediate into a pointer or index register, or for a load,
    // a `changer`.  A 32-bit store lost a `changer` beside it, and a
    // 32-bit load beside a memory read took one address for both.
    let long_ok = |x: &Ins, y: &Ins, wy: usize| {
        let load = !matches!(x.ops.first(), Some(Op::M(_)));
        wy == 0 && (!into_ptr(y) || immediate(y) || load && y.mn == "changer")
    };
    if long(even) && !long_ok(even, odd, words_o) || long(odd) && !long_ok(odd, even, words_e) {
        return false;
    }
    if words_e == 0 || words_o == 0 {
        return true;
    }
    !even.keep
        && !odd.keep
        && words_e + words_o <= 2
        && !we.iter().any(|x| wo.iter().any(|y| x.overlaps(y)))
}

/// The numbers of the pointer and index registers that an instruction
/// names, 7 for the frame.
fn ptr_numbers(ins: &Ins) -> Vec<u8> {
    let (defs, uses) = regs(ins);
    let mut out: Vec<u8> = defs
        .iter()
        .chain(&uses)
        .filter_map(|r| match r {
            Reg::R(n) | Reg::Rn(n) => Some(*n),
            _ => None,
        })
        .collect();
    if ins
        .ops
        .iter()
        .any(|op| matches!(op, Op::M(m) if matches!(m.base, Base::Fp { .. })))
    {
        out.push(7);
    }
    out
}

/// before[j] lists the instructions of a segment that must run before j;
/// `last` is the fixed instruction after the segment, and `flags` tells
/// whether a conditional instruction reads the flags that the segment
/// leaves.
fn order(seg: &[(usize, &Ins)], last: Option<&Ins>, flags: bool) -> Vec<Vec<usize>> {
    let n = seg.len();
    let mut before: Vec<Vec<usize>> = vec![Vec::new(); n];
    let info: Vec<_> = seg
        .iter()
        .map(|(_, ins)| (regs(ins), reads_writes(ins)))
        .collect();
    // The compare of a conditional branch, or of the `loadce1` of
    // conditional code, stays the last instruction that writes flags.
    let reads = last.is_some_and(|b| matches!(b.mn, "gotoc" | "loadce1" | "callc"));
    let setter = match reads || flags {
        true => (0..n).rev().find(|i| writes_flags(seg[*i].1)),
        false => None,
    };
    for j in 0..n {
        let ((dj, uj), (rj, wj)) = &info[j];
        // Pointer registers that change between two instructions:
        // offsets from them do not compare.
        let mut changed: Vec<Reg> = Vec::new();
        for i in (0..j).rev() {
            let ((di, ui), (ri, wi)) = &info[i];
            changed.extend(di.iter().filter(|d| is_ptr(d)));
            let hit =
                |a: &[Reg], b: &[Reg]| a.iter().any(|x| b.iter().any(|y| acc_overlap(*x, *y)));
            let alias = |a: &[Loc], b: &[Loc]| {
                a.iter().any(|x| {
                    b.iter().any(|y| {
                        x.overlaps(y)
                            || matches!((x, y), (Loc::Ind(r, ..), Loc::Ind(q, ..)) if r == q && changed.contains(r))
                    })
                })
            };
            let keep = seg[i].1.keep || seg[j].1.keep;
            let memory = |l: &(Vec<Loc>, Vec<Loc>)| !l.0.is_empty() || !l.1.is_empty();
            if hit(di, uj)
                || hit(ui, dj)
                || hit(di, dj)
                || alias(wi, rj)
                || alias(ri, wj)
                || alias(wi, wj)
                || keep && memory(&info[i].1) && memory(&info[j].1)
                || Some(j) == setter && writes_flags(seg[i].1)
                || Some(i) == setter && writes_flags(seg[j].1)
                // An instruction that names a mode stays between the
                // switches of `ecfg` around it.
                || mode_switch(seg[i].1) && (mode_switch(seg[j].1) || seg[j].1.ecfg.is_some())
                || mode_switch(seg[j].1) && seg[i].1.ecfg.is_some()
            {
                before[j].push(i);
            }
        }
    }
    before
}

/// The half words that `j` waits behind `i` for the pipeline.
fn wait(i: &Ins, j: &Ins) -> u32 {
    let slow = slow_writes(i);
    if ptr_uses(j).iter().any(|r| slow.contains(r)) {
        return 4;
    }
    let (_, w) = reads_writes(i);
    let (rd, _) = reads_writes(j);
    if w.iter().any(|x| rd.iter().any(|y| x.overlaps(y))) {
        return 4;
    }
    let from_acc = if j.mn == "callabs" {
        j.ops.first()
    } else if slow_writes(j).is_empty() {
        None
    } else {
        j.ops.get(1)
    };
    let written = i
        .has_dest()
        .then(|| i.ops.first().and_then(acc_of))
        .flatten();
    if written.is_some() && written == from_acc.and_then(acc_of) {
        return 4;
    }
    0
}

/// Whether a conditional instruction from `entries[idx]` on reads the
/// flags of the instructions in front: a switch of modes in between writes
/// no flags.
fn flags_read(entries: &[Entry], idx: usize) -> bool {
    for entry in &entries[idx..] {
        match entry {
            Entry::Item(Item::Comment(_)) => {}
            Entry::Item(Item::Ins(ins)) if matches!(ins.mn, "gotoc" | "loadce1" | "callc") => {
                return true;
            }
            Entry::Item(Item::Ins(ins))
                if ins.mn == "move"
                    && matches!(ins.ops.first(), Some(Op::Raw("ecfg" | "pacfg"))) => {}
            _ => return false,
        }
    }
    false
}

fn place<'a>(
    entries: &'a [Entry<'a>],
    units: usize,
    long: &'a HashSet<usize>,
) -> (Layout, Vec<usize>) {
    let mut p = Placer {
        base: 0,
        long,
        lines: Vec::new(),
        word: 0,
        writes: Vec::new(),
        weights: Vec::new(),
        slow: HashMap::new(),
        acc_written: [None; 6],
        open: None,
        closed: None,
        glued: false,
        branches: Vec::new(),
        labels: HashMap::new(),
        pending: None,
        unit: None,
        spans: vec![(0, 0); units],
        loop_start: None,
        loop_first: Vec::new(),
        last_branch: false,
        partner: None,
        ce_switch: None,
    };
    let mut seg: Vec<(usize, &Ins)> = Vec::new();
    let mut end = None;
    for (idx, entry) in entries.iter().enumerate() {
        let item = match entry {
            Entry::Item(item) => *item,
            Entry::Org(at) => {
                p.segment(&std::mem::take(&mut seg), None, false);
                p.end_unit();
                if idx > 0 {
                    end.get_or_insert(p.base + 2 * p.word);
                }
                p.base = *at;
                p.word = 0;
                p.weights.clear();
                p.lines.push(format!("\t.org 0x{at:04x}"));
                continue;
            }
            Entry::Unit(u) => {
                p.segment(&std::mem::take(&mut seg), None, false);
                p.end_unit();
                p.unit = Some(*u);
                p.spans[*u].0 = p.base + 2 * p.word;
                p.ce_switch = None;
                continue;
            }
        };
        if let Item::Ins(ins) = item
            && ins.mn == "loopend"
        {
            p.segment(&std::mem::take(&mut seg), None, false);
            let Some(Op::Lab(end)) = ins.ops.get(1) else {
                unreachable!()
            };
            p.end_loop(end);
            continue;
        }
        match item {
            Item::Ins(ins) if !fixed(ins) && !p.glued => {
                seg.push((idx, ins));
                continue;
            }
            Item::Ins(ins) if !fixed(ins) => {
                // The second half of a repeat.
                p.put(idx, ins, None, Join::Any);
                continue;
            }
            _ => {}
        }
        let last = match item {
            Item::Ins(ins) => Some((idx, ins)),
            _ => None,
        };
        let mut taken = std::mem::take(&mut seg);
        let mut slots = Vec::new();
        if let Some((_, call)) = last
            && matches!(call.mn, "call" | "callc")
            && !call.keep
        {
            let chosen = p.slots(&taken, call);
            slots = chosen.iter().map(|j| taken[*j]).collect();
            let mut j = 0;
            taken.retain(|_| {
                j += 1;
                !chosen.contains(&(j - 1))
            });
        }
        // An instruction that nothing behind it in the segment waits for,
        // other than the compare of the branch, may run in the odd half
        // beside a branch, where it runs whether the branch goes or not
        // (docs/src/content/docs/dev-guide/carmel-semantics.md, "Pairs").
        if let Some((bi, br)) = last
            && matches!(br.mn, "goto" | "gotoc")
            && p.short(bi, br)
            && p.loop_start.is_none()
            && !taken.is_empty()
        {
            let n = taken.len();
            let before = order(&taken, None, false);
            let setter = (0..n).rev().find(|i| writes_flags(taken[*i].1));
            let partner = (0..n).rev().find(|j| {
                let x = taken[*j].1;
                Some(*j) != setter
                    && (0..n).all(|k| !before[k].contains(j))
                    && branch_partner(x)
                    && p.short(taken[*j].0, x)
            });
            if let Some(j) = partner {
                p.partner = Some(taken.remove(j).1);
            }
        }
        p.segment(&taken, last, flags_read(entries, idx));
        match item {
            Item::Label(l) => {
                p.close();
                p.labels.insert(l.clone(), p.base + 2 * p.word);
                p.lines.push(format!("{l}:"));
                let line = p.lines.len() - 1;
                p.pending
                    .get_or_insert((line, Vec::new()))
                    .1
                    .push(l.clone());
            }
            Item::Comment(c) => {
                p.close();
                p.lines.push(format!("\t// {c}"));
                p.pending = None;
            }
            Item::Ins(ins) => {
                let next = match entries.get(idx + 1) {
                    Some(Entry::Item(Item::Ins(next))) => Some(next),
                    _ => None,
                };
                p.put(idx, ins, next, Join::Any);
                if !slots.is_empty() {
                    p.fill_slots(ins, &slots);
                }
            }
        }
    }
    p.segment(&seg, None, false);
    p.end_unit();
    let end = end.unwrap_or(p.base + 2 * p.word);
    let grow = p
        .branches
        .iter()
        .filter(|(idx, at, target)| {
            let to = match target {
                Op::Lab(l) => p.labels[l],
                Op::Addr(a) => *a,
                _ => unreachable!(),
            };
            let d = to as i64 - *at as i64;
            let Entry::Item(Item::Ins(ins)) = &entries[*idx] else {
                unreachable!()
            };
            let reach = if matches!(ins.mn, "gotoc" | "callc") {
                62
            } else {
                508
            };
            !(-reach..=reach).contains(&d)
        })
        .map(|(idx, _, _)| *idx)
        .collect();
    (
        Layout {
            text: p.lines.join("\n") + "\n",
            labels: p.labels,
            spans: p.spans,
            end,
        },
        grow,
    )
}

/// Whether the 24-bit form works in the odd half of a parallel pair.
/// There, shifts leave the accumulator as it was, a move of an immediate
/// or of a pointer register into an accumulator writes another value, and
/// a 24-bit instruction under `ifexe` tests `ce2`.
fn odd_half(ins: &Ins) -> bool {
    let known = matches!(
        ins.mn,
        "add"
            | "sub"
            | "and"
            | "or"
            | "xor"
            | "inc"
            | "dec"
            | "neg"
            | "not"
            | "mpyss"
            | "mpysu"
            | "mpyus"
            | "mpyuu"
            | "macuu"
            | "max"
            | "min"
            | "maxu"
            | "minu"
            | "lim"
            | "move"
            | "moveu"
            | "setbit"
            | "clearbit"
            | "changer"
    );
    let into_ptr = matches!(ins.ops.first(), Some(Op::R(r)) if is_ptr(r));
    let sources = ins.ops.iter().skip(1).all(|op| match op {
        Op::Imm(_) | Op::Lab(_) => into_ptr || matches!(ins.mn, "setbit" | "clearbit"),
        Op::R(r) if is_ptr(r) => ins.mn == "changer",
        _ => true,
    });
    known && sources && ins.tail.is_empty()
}

/// Whether the instruction may run in the odd half beside a branch: the
/// forms of the odd half that leave memory alone and load no pointer
/// register from an accumulator.
fn branch_partner(x: &Ins) -> bool {
    odd_half(x)
        && !x.keep
        && !x.glue
        && !x.alone
        && reads_writes(x).1.is_empty()
        && (slow_writes(x).is_empty() || matches!(x.ops.get(1), Some(Op::M(_))))
}
