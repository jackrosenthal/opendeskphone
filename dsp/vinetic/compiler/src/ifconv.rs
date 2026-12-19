//! If-conversion: a short block that a conditional branch skips runs
//! under `ifexe` in place of the branch
//! (docs/src/content/docs/dev-guide/carmel-semantics.md, "Conditional
//! execution").

use crate::isel::not_table;
use crate::mir::{Func, Ins, Op, Reg, invert, units};

/// The most instructions of a converted block.  A conditional branch
/// costs about five instruction times, taken or not; the converted block
/// costs `loadce1` and one 48-bit word per instruction, whether the
/// condition holds or not.
const MOST: usize = 4;

/// Whether the instruction has a 48-bit form under `ifexe` that does
/// nothing when the flag is 0.  A skipped instruction still steps its
/// pointers in static mode, and moves into a pointer register have no
/// conditional form.
fn conditional(ins: &Ins) -> bool {
    let plain = matches!(
        ins.mn,
        "move"
            | "moveu"
            | "add"
            | "sub"
            | "and"
            | "or"
            | "xor"
            | "inc"
            | "dec"
            | "neg"
            | "not"
            | "shiftl"
            | "shifta"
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
            | "extractz"
            | "insert"
            | "setbit"
            | "clearbit"
    );
    let operands = ins.ops.iter().enumerate().all(|(i, op)| match op {
        Op::R(Reg::R(_) | Reg::Rn(_)) => i > 0,
        Op::M(m) => !m.post && !(ins.mn == "extractz" && i > 0),
        Op::R(_) | Op::Lo(_) | Op::Hi(_) | Op::Imm(_) | Op::Lab(_) => true,
        _ => false,
    });
    plain && operands && ins.tail.is_empty() && ins.defs.is_empty() && !ins.alone && !ins.glue
}

/// Turn `gotoc c,L; B; L:`, where `B` has up to [`MOST`] instructions
/// with a conditional form, into `loadce1` of the negated condition and
/// `B` under `ifexe(ce1)`.  The blocks join where no other branch goes to
/// `L`.
pub fn convert(f: &mut Func) {
    let mut i = 0;
    while i + 1 < f.blocks.len() {
        let next = f.blocks[i + 1].label.clone();
        let ins = &f.blocks[i].ins;
        let found = ins.iter().rposition(|x| x.mn == "gotoc").filter(|k| {
            let body = &ins[k + 1..];
            ins[*k].target() == Some(&next)
                && !body.is_empty()
                && body.len() <= MOST
                && body.iter().all(conditional)
        });
        let table = found.and_then(|k| match ins[k].ops[0] {
            Op::Raw(cond) => not_table(cond),
            _ => None,
        });
        let (Some(k), Some((a, b, c, table))) = (found, table) else {
            i += 1;
            continue;
        };
        let block = &mut f.blocks[i];
        block.ins[k] = Ins::new(
            "loadce1",
            vec![
                Op::Raw("static"),
                Op::Raw(a),
                Op::Raw(b),
                Op::Raw(c),
                Op::Imm(table),
            ],
        );
        for ins in &mut block.ins[k + 1..] {
            ins.tail = " ifexe(ce1)";
            // A skipped instruction leaves the register as it was.
            let (defs, _) = ins.defs_uses();
            ins.uses.extend(defs);
        }
        let refs = f
            .blocks
            .iter()
            .flat_map(|b| &b.ins)
            .filter(|ins| {
                ins.ops
                    .iter()
                    .any(|op| matches!(op, Op::Lab(l) if *l == next))
            })
            .count();
        if refs == 0 {
            let joined = f.blocks.remove(i + 1);
            f.blocks[i].ins.extend(joined.ins);
        } else {
            i += 1;
        }
    }
}

/// The most instructions of the two sides of a converted diamond.
const MOST_SIDES: usize = 6;

/// The `loadce1` that sets `ce1` where `cond` holds.
fn loadce(cond: &'static str) -> Option<Ins> {
    let (a, b, c, table) = not_table(invert(cond))?;
    Some(Ins::new(
        "loadce1",
        vec![
            Op::Raw("static"),
            Op::Raw(a),
            Op::Raw(b),
            Op::Raw(c),
            Op::Imm(table),
        ],
    ))
}

/// The instruction under `ifexe(ce1)`, which leaves its destination as it
/// was where the flag is 0.
fn under_ce(mut ins: Ins) -> Ins {
    ins.tail = " ifexe(ce1)";
    let (defs, _) = ins.defs_uses();
    ins.uses.extend(defs);
    ins
}

fn overlap(a: Reg, b: Reg) -> bool {
    units(a).iter().any(|u| units(b).contains(u))
}

/// Whether the instruction may run on both paths: it writes registers
/// only, steps no pointer, and reads nothing that changes when read.
fn speculable(ins: &Ins) -> bool {
    conditional(ins)
        && !ins.keep
        && !matches!(ins.ops.first(), Some(Op::M(_)))
        && !ins.ops.iter().any(|op| matches!(op, Op::Ext(_)))
}

/// Whether the code from `ins` on leaves the flags untested: an
/// instruction there writes them, or a call or return comes, before
/// anything reads them.
fn flags_dead(ins: &[Ins]) -> bool {
    for i in ins {
        if matches!(
            i.mn,
            "gotoc" | "loadce1" | "callc" | "addc" | "subb" | "goto"
        ) {
            return false;
        }
        if matches!(i.mn, "call" | "callabs" | "ret" | "return" | "tail")
            || matches!(i.mn, "cmp" | "cmpu" | "testbit")
            || i.has_dest()
                && matches!(i.ops.first(), Some(Op::R(r)) if !matches!(r, Reg::R(_) | Reg::Rn(_)))
        {
            return true;
        }
    }
    false
}

/// Turn `gotoc c,LB; A; goto LJ; LB: B; LJ:`, two short sides, into code
/// without branches.  One side runs on both paths when the other side
/// overwrites or leaves dead what it writes, and the other side runs
/// under `ifexe(ce1)`; or a side of stores alone runs under `ifexe(ce1)`,
/// which leaves the flags for a second `loadce1` and the other side.
pub fn diamonds(f: &mut Func) {
    let mut i = 0;
    while i + 2 < f.blocks.len() {
        let live = crate::regalloc::live_units(f);
        let (lb, lj) = (f.blocks[i + 1].label.clone(), f.blocks[i + 2].label.clone());
        let ins = &f.blocks[i].ins;
        let n = ins.len();
        let k = (n >= 2 && ins[n - 1].mn == "goto" && ins[n - 1].target() == Some(lj.as_str()))
            .then(|| ins[..n - 1].iter().rposition(|x| x.mn == "gotoc"))
            .flatten()
            .filter(|k| ins[*k].target() == Some(lb.as_str()));
        let Some(k) = k else {
            i += 1;
            continue;
        };
        let (a, b) = (&ins[k + 1..n - 1], &f.blocks[i + 1].ins);
        let Op::Raw(cond) = ins[k].ops[0] else {
            i += 1;
            continue;
        };
        if a.is_empty()
            || b.is_empty()
            || a.len() + b.len() > MOST_SIDES
            || b.last().is_some_and(|x| x.ends() || x.target().is_some())
            || refs(f, &lb) != 1
            || !flags_dead(&f.blocks[i + 2].ins)
            || not_table(cond).is_none()
        {
            i += 1;
            continue;
        }
        // `spec` runs on both paths, and `cond` holds where `other` runs.
        let speculate = |spec: &[Ins], other: &[Ins]| {
            let spec_defs: Vec<Reg> = spec.iter().flat_map(|x| x.defs_uses().0).collect();
            let other_defs: Vec<Reg> = other.iter().flat_map(|x| x.defs_uses().0).collect();
            spec.iter().all(speculable)
                && other.iter().all(conditional)
                && !other
                    .iter()
                    .flat_map(|x| x.defs_uses().1)
                    .any(|u| spec_defs.iter().any(|d| overlap(*d, u)))
                && spec_defs.iter().all(|d| {
                    units(*d).iter().all(|u| !live[i + 2][*u])
                        || other_defs
                            .iter()
                            .any(|o| units(*d).iter().all(|u| units(*o).contains(u)))
                })
        };
        let stores = |side: &[Ins]| {
            side.iter().all(|x| {
                conditional(x) && x.mn == "move" && matches!(x.ops.first(), Some(Op::M(_)))
            })
        };
        let (a, b) = (a.to_vec(), b.to_vec());
        let code: Vec<Ins> = if speculate(&a, &b) {
            let mut v = vec![loadce(cond).unwrap()];
            v.extend(a);
            v.extend(b.into_iter().map(under_ce));
            v
        } else if speculate(&b, &a) {
            let mut v = vec![loadce(invert(cond)).unwrap()];
            v.extend(b);
            v.extend(a.into_iter().map(under_ce));
            v
        } else if stores(&a) && b.iter().all(conditional) {
            let mut v = vec![loadce(invert(cond)).unwrap()];
            v.extend(a.into_iter().map(under_ce));
            v.push(loadce(cond).unwrap());
            v.extend(b.into_iter().map(under_ce));
            v
        } else if stores(&b) && a.iter().all(conditional) {
            let mut v = vec![loadce(cond).unwrap()];
            v.extend(b.into_iter().map(under_ce));
            v.push(loadce(invert(cond)).unwrap());
            v.extend(a.into_iter().map(under_ce));
            v
        } else {
            i += 1;
            continue;
        };
        let block = &mut f.blocks[i];
        block.ins.truncate(k);
        block.ins.extend(code);
        f.blocks.remove(i + 1);
        if refs(f, &lj) == 0 {
            let joined = f.blocks.remove(i + 1);
            f.blocks[i].ins.extend(joined.ins);
        }
    }
}

/// The instructions that name label `l`.
fn refs(f: &Func, l: &str) -> usize {
    f.blocks
        .iter()
        .flat_map(|b| &b.ins)
        .filter(|x| x.ops.iter().any(|op| matches!(op, Op::Lab(m) if m == l)))
        .count()
}
