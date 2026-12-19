//! `ecfg` regions: a `move ecfg,k` where the instructions that follow need
//! another mode, in place of a switch around each instruction that needs
//! one (docs/src/content/docs/dev-guide/carmel-semantics.md, "Modes").
//! Each block starts in a mode that every branch to the block and the
//! block before it leave, chosen for the fewest switches, weighted by loop
//! depth.

use crate::mir::{Func, Ins, Mem, Op, Reg};
use std::collections::HashMap;

/// Bit 0 doubles products, and bit 2 saturates sums, `abs`, and left
/// shifts of `shifta`.  Compiled code sets no other bit.
const PRODUCT: u8 = 1;
const SATURATE: u8 = 4;
const MODES: [u8; 4] = [0, PRODUCT, SATURATE, PRODUCT | SATURATE];

/// What an instruction needs of `ecfg`.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Need {
    /// The bits of `mask` equal those of `value`.
    Bits { mask: u8, value: u8 },
    /// `ecfg` 0 on entry, which stays: calls, fixed sequences, returns,
    /// and loops.
    Zero,
}

impl Need {
    fn allows(self, m: u8) -> bool {
        match self {
            Need::Bits { mask, value } => m & mask == value,
            Need::Zero => m == 0,
        }
    }
}

fn need(ins: &Ins) -> Need {
    const ANY: Need = Need::Bits { mask: 0, value: 0 };
    let bits = |mask: u8| Need::Bits {
        mask,
        value: ins.ecfg.unwrap_or(0) & mask,
    };
    match ins.mn {
        "call" | "callc" | "callabs" | "word" | "label" | "ret" | "tail" | "return" | "bkrep"
        | "loopend" | "repeat" => Need::Zero,
        "mpyuu" | "mpyss" | "mpysu" | "mpyus" | "macuu" => bits(PRODUCT),
        "macr" => bits(PRODUCT | SATURATE),
        "add" | "sub" | "inc" | "dec" | "neg" if ins.exact => ANY,
        // A right shift by a constant neither saturates nor depends on
        // the mode.
        "shifta" if matches!(ins.ops.last(), Some(Op::Imm(k)) if *k <= 0) => ANY,
        // Nor does a 16-bit value shifted left by 16 or less into an
        // accumulator, which 32 bits hold.
        "shifta"
            if matches!(
                ins.ops.as_slice(),
                [
                    Op::R(Reg::A(_)),
                    Op::R(Reg::Al(_) | Reg::Ah(_)) | Op::M(Mem { long: false, .. }),
                    Op::Imm(1..=16)
                ]
            ) =>
        {
            ANY
        }
        // Compares, `max`, and `min` gave the same flags and results with
        // bit 2 set (`sat_*` of the `flags` suite).
        "add" | "sub" | "inc" | "dec" | "neg" | "abs" | "shifta" => bits(SATURATE),
        _ => ANY,
    }
}

fn switch(ecfg: u8) -> Ins {
    Ins::new("move", vec![Op::Raw("ecfg"), Op::Imm(i64::from(ecfg))]).keep()
}

/// A block's needs: for each instruction, the modes it allows apart from
/// branches, and the block that a branch goes to.
struct Block {
    needs: Vec<Need>,
    /// Doubled products, which take a shift in a mode without bit 0.
    doubled: Vec<bool>,
    targets: Vec<Option<usize>>,
    /// The block that runs next when the last instruction does not end
    /// the block's code.
    next: Option<usize>,
    weight: u64,
}

/// Set `ecfg` where the instructions need another mode, and give each
/// instruction whose result depends on the mode the `ecfg` that the
/// instruction runs in.  The function starts in `ecfg` 0.
pub fn regions(f: &mut Func) {
    let index: HashMap<&str, usize> = f
        .blocks
        .iter()
        .enumerate()
        .map(|(i, b)| (b.label.as_str(), i))
        .collect();
    let nb = f.blocks.len();
    // A block whose label other code names, e.g., as a value, starts in
    // `ecfg` 0.
    let mut pinned = vec![false; nb];
    pinned[0] = true;
    let mut blocks = Vec::with_capacity(nb);
    for (bi, b) in f.blocks.iter().enumerate() {
        let mut targets = Vec::with_capacity(b.ins.len());
        for ins in &b.ins {
            let t = ins.target().and_then(|t| index.get(t).copied());
            // The end of a block loop needs `ecfg` 0, and so does its
            // first word.
            if let Some(t) = t
                && need(ins) == Need::Zero
            {
                pinned[t] = true;
            }
            if ins.target().is_none() {
                for op in &ins.ops {
                    if let Op::Lab(l) = op
                        && let Some(t) = index.get(l.as_str())
                    {
                        pinned[*t] = true;
                    }
                }
            }
            targets.push(t);
        }
        let ends = b.ins.last().is_some_and(|i| i.ends());
        blocks.push(Block {
            needs: (0..b.ins.len())
                .map(|i| match doubling(&b.ins, i) {
                    true => Need::Bits { mask: 0, value: 0 },
                    false => need(&b.ins[i]),
                })
                .collect(),
            doubled: (0..b.ins.len()).map(|i| doubling(&b.ins, i)).collect(),
            targets,
            next: (!ends && bi + 1 < nb).then_some(bi + 1),
            weight: 8u64.pow(b.depth.min(4)),
        });
    }
    let mut entry = vec![0u8; nb];
    let plans = Plans::new(&blocks);
    plans.choose(&mut entry, &pinned);
    for (bi, b) in f.blocks.iter_mut().enumerate() {
        let (_, modes) = plans.plan(bi, &entry);
        let mut cur = entry[bi];
        let mut out = Vec::with_capacity(b.ins.len() + 2);
        let pairs = blocks[bi].doubled.clone();
        let mut skip = false;
        for (i, (mut ins, m)) in std::mem::take(&mut b.ins)
            .into_iter()
            .zip(modes)
            .enumerate()
        {
            // The doubling shift goes where the product doubles.
            if std::mem::take(&mut skip) {
                continue;
            }
            if m != cur {
                out.push(switch(m));
                cur = m;
            }
            ins.ecfg = match need(&ins) {
                _ if pairs[i] => Some(m),
                Need::Bits { mask: 0, .. } | Need::Zero => None,
                Need::Bits { .. } => Some(m),
            };
            skip = pairs[i] && m & PRODUCT != 0;
            out.push(ins);
        }
        if let Some(t) = blocks[bi].next
            && entry[t] != cur
        {
            out.push(switch(entry[t]));
        }
        b.ins = out;
    }
}

/// The blocks, with the blocks that branch to each one or run into it.
struct Plans<'a> {
    blocks: &'a [Block],
    preds: Vec<Vec<usize>>,
}

impl<'a> Plans<'a> {
    fn new(blocks: &'a [Block]) -> Plans<'a> {
        let mut preds = vec![Vec::new(); blocks.len()];
        for (bi, b) in blocks.iter().enumerate() {
            for t in b.targets.iter().flatten().chain(&b.next) {
                if !preds[*t].contains(&bi) {
                    preds[*t].push(bi);
                }
            }
        }
        Plans { blocks, preds }
    }

    fn plan(&self, bi: usize, entry: &[u8]) -> (u64, Vec<u8>) {
        plan(&self.blocks[bi], entry[bi], entry)
    }

    /// The block entry modes, one block at a time, while a change saves
    /// switches.
    fn choose(&self, entry: &mut [u8], pinned: &[bool]) {
        for _ in 0..8 {
            let mut changed = false;
            for t in 0..self.blocks.len() {
                if pinned[t] {
                    continue;
                }
                let cost = |entry: &[u8]| -> u64 {
                    std::iter::once(&t)
                        .chain(self.preds[t].iter().filter(|p| **p != t))
                        .map(|b| self.plan(*b, entry).0)
                        .sum()
                };
                let old = entry[t];
                let mut best = (cost(entry), old);
                for m in MODES {
                    entry[t] = m;
                    let c = cost(entry);
                    if c < best.0 {
                        best = (c, m);
                    }
                }
                entry[t] = best.1;
                changed |= best.1 != old;
            }
            if !changed {
                return;
            }
        }
    }
}

/// The fewest switches for a block that starts in `start`, with `entry`
/// as the entry modes of the blocks it reaches, and the mode in front of
/// each instruction.
fn plan(b: &Block, start: u8, entry: &[u8]) -> (u64, Vec<u8>) {
    let n = b.needs.len();
    let index = |m: u8| MODES.iter().position(|x| *x == m).unwrap();
    const NONE: u64 = u64::MAX / 4;
    let mut cost = [NONE; 4];
    cost[index(start)] = 0;
    let mut from = vec![[0usize; 4]; n];
    for (i, back) in from.iter_mut().enumerate() {
        let fixed = b.targets[i].map(|t| entry[t]);
        let mut next = [NONE; 4];
        for (j, &m) in MODES.iter().enumerate() {
            if !b.needs[i].allows(m) || fixed.is_some_and(|f| f != m) {
                continue;
            }
            let shift = u64::from(b.doubled[i] && m & PRODUCT == 0);
            for (k, c) in cost.iter().enumerate() {
                let c = c + u64::from(k != j) + shift;
                if c < next[j] {
                    next[j] = c;
                    back[j] = k;
                }
            }
        }
        cost = next;
    }
    let end = |j: usize| match b.next {
        Some(t) => cost[j] + u64::from(MODES[j] != entry[t]),
        None => cost[j],
    };
    let mut j = (0..4).min_by_key(|j| end(*j)).unwrap();
    let total = end(j);
    let mut modes = vec![0; n];
    for i in (0..n).rev() {
        modes[i] = MODES[j];
        j = from[i][j];
    }
    (total * b.weight, modes)
}

/// Whether `ins[i]` is a product that the shift behind it doubles.
fn doubling(ins: &[Ins], i: usize) -> bool {
    let (Some(p), Some(s)) = (ins.get(i), ins.get(i + 1)) else {
        return false;
    };
    matches!(p.mn, "mpyuu" | "mpyss" | "mpysu" | "mpyus")
        && p.doubled
        && s.doubled
        && s.mn == "shiftl"
        && s.ops.first() == p.ops.first()
        && s.tail == p.tail
}
