//! Cleanups on allocated code: branches, flags, and constants.

use crate::mir::{Base, Func, Ins, Mem, Op, Reg, invert};
use std::collections::{HashMap, HashSet};

fn target_mut(ins: &mut Ins) -> Option<&mut String> {
    if !matches!(ins.mn, "goto" | "gotoc") {
        return None;
    }
    ins.ops.iter_mut().find_map(|op| match op {
        Op::Lab(l) => Some(l),
        _ => None,
    })
}

/// Follow branches to branches, drop branches to the next instruction,
/// drop code that no branch reaches, and join blocks that no branch
/// separates.
fn branches(f: &mut Func) {
    loop {
        let mut changed = false;
        // A block that only jumps on stands for its target.
        let mut forward: HashMap<String, String> = HashMap::new();
        for b in &f.blocks[1..] {
            if let [ins] = b.ins.as_slice()
                && ins.mn == "goto"
                && let Some(t) = ins.target()
                && t != b.label
            {
                forward.insert(b.label.clone(), t.to_string());
            }
        }
        for ins in f.blocks.iter_mut().flat_map(|b| &mut b.ins) {
            if let Some(t) = target_mut(ins) {
                let mut hops = 0;
                while let Some(next) = forward.get(t.as_str()) {
                    *t = next.clone();
                    changed = true;
                    hops += 1;
                    if hops > forward.len() {
                        break;
                    }
                }
            }
        }
        for i in 0..f.blocks.len() {
            let next = f.blocks.get(i + 1).map(|b| b.label.clone());
            let ins = &mut f.blocks[i].ins;
            let n = ins.len();
            if n >= 2
                && ins[n - 2].mn == "gotoc"
                && ins[n - 1].mn == "goto"
                && ins[n - 2].target().map(str::to_string) == next
                && let Some(to) = ins[n - 1].target().map(str::to_string)
            {
                // Branch around a jump: branch on the opposite condition.
                let Op::Raw(cond) = ins[n - 2].ops[0] else {
                    unreachable!()
                };
                ins[n - 2].ops = vec![Op::Raw(invert(cond)), Op::Lab(to)];
                ins.pop();
                changed = true;
            }
            let n = ins.len();
            if n >= 1 && ins[n - 1].mn == "goto" && ins[n - 1].target().map(str::to_string) == next
            {
                ins.pop();
                changed = true;
            }
        }
        let index: HashMap<String, usize> = f
            .blocks
            .iter()
            .enumerate()
            .map(|(i, b)| (b.label.clone(), i))
            .collect();
        let mut reached = vec![false; f.blocks.len()];
        let mut targeted: HashSet<usize> = HashSet::new();
        let mut work = vec![0];
        while let Some(i) = work.pop() {
            if std::mem::replace(&mut reached[i], true) {
                continue;
            }
            let b = &f.blocks[i];
            for t in b.ins.iter().filter_map(|ins| ins.target()) {
                if let Some(t) = index.get(t) {
                    targeted.insert(*t);
                    work.push(*t);
                }
            }
            if !b.ins.last().is_some_and(|ins| ins.ends()) && i + 1 < f.blocks.len() {
                work.push(i + 1);
            }
        }
        let mut blocks = Vec::new();
        for (i, b) in std::mem::take(&mut f.blocks).into_iter().enumerate() {
            if !reached[i] {
                changed = true;
            } else if i > 0 && !targeted.contains(&i) {
                let last: &mut crate::mir::Block = blocks.last_mut().unwrap();
                last.ins.extend(b.ins);
                changed = true;
            } else {
                blocks.push(b);
            }
        }
        f.blocks = blocks;
        // A joined block may end where the removed one did not.
        if !changed {
            return;
        }
    }
}

/// Put the target of a block's final jump after the block, when the
/// target and the blocks that the target runs into can move.
fn chains(f: &mut Func) {
    let ends = |f: &Func, i: usize| f.blocks[i].ins.last().is_some_and(|ins| ins.ends());
    let mut moved = HashSet::new();
    let mut i = 0;
    while i < f.blocks.len() {
        let ins = &f.blocks[i].ins;
        let find = |t: Option<&str>| t.and_then(|t| f.blocks.iter().position(|b| b.label == t));
        let jump = match ins.last() {
            Some(last) if last.mn == "goto" => find(last.target()),
            _ => None,
        };
        // A jump back closes a loop: the conditional branch before the
        // jump can take the jump's place when the branch's target comes
        // next.
        let from = match (jump, ins.len().checked_sub(2).map(|n| &ins[n])) {
            (Some(j), Some(c)) if j <= i && c.mn == "gotoc" => find(c.target()),
            _ => jump,
        };
        if let Some(j) = from
            && j > i + 1
            && ends(f, j - 1)
            && moved.insert(f.blocks[j].label.clone())
        {
            let mut k = j;
            while !ends(f, k) && k + 1 < f.blocks.len() {
                k += 1;
            }
            if ends(f, k) {
                let chain: Vec<_> = f.blocks.drain(j..=k).collect();
                f.blocks.splice(i + 1..i + 1, chain);
            }
        }
        i += 1;
    }
}

fn overlaps(a: Reg, b: Reg) -> bool {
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

/// Instructions whose flags tell whether a 16-bit result is zero.  A sum
/// or a shift sets them from the bits above the result, too.
const SETS_Z: &[&str] = &["move", "and", "or", "xor"];

/// Whether the flags of `ins` tell whether its 16-bit result is zero.  The
/// magnitude of a 16-bit value lines up with bit 16 and leaves the bits
/// above 0, so its zero flag is the result's.
fn sets_z(ins: &Ins) -> bool {
    SETS_Z.contains(&ins.mn)
        || ins.mn == "abs"
            && matches!(
                ins.ops.get(1),
                Some(Op::R(Reg::Al(_) | Reg::Ah(_)) | Op::M(Mem { long: false, .. }))
            )
}

/// Drop a move that only sets flags the instruction before set, and a
/// load of a constant that the register holds.
fn flags_and_constants(f: &mut Func) {
    for b in &mut f.blocks {
        let mut out: Vec<Ins> = Vec::with_capacity(b.ins.len());
        let mut holds: Vec<(Reg, i64)> = Vec::new();
        let n = b.ins.len();
        for i in 0..n {
            let ins = &b.ins[i];
            if ins.keep
                && let ("move", [Op::R(_), Op::R(s @ (Reg::Al(_) | Reg::Ah(_)))]) =
                    (ins.mn, ins.ops.as_slice())
                && let Some(prev) = out.last()
                && sets_z(prev)
                // A conditional move may not run, and then sets no flags.
                && !prev.tail.contains("ifexe")
                && prev.ops.first() == Some(&Op::R(*s))
                && let Some(next) = b.ins.get(i + 1)
                && next.mn == "gotoc"
                && matches!(next.ops[0], Op::Raw("eq1" | "neq1"))
            {
                out.last_mut().unwrap().keep = true;
                continue;
            }
            if let ("move", [Op::R(d), Op::Imm(v)]) = (ins.mn, ins.ops.as_slice())
                && !ins.keep
                && holds.contains(&(*d, *v))
            {
                continue;
            }
            let (defs, _) = ins.defs_uses();
            holds.retain(|(r, _)| !defs.iter().any(|d| overlaps(*d, *r)));
            // A conditional move leaves one of two values.
            if let ("move", [Op::R(d), Op::Imm(v)]) = (ins.mn, ins.ops.as_slice())
                && !matches!(d, Reg::A(_))
                && !ins.tail.contains("ifexe")
            {
                holds.push((*d, *v));
            }
            out.push(ins.clone());
        }
        b.ins = out;
    }
}

/// Whether the register `inner` is `outer` or a half of it.
fn within(inner: Reg, outer: Reg) -> bool {
    match (inner, outer) {
        (Reg::Al(n) | Reg::Ah(n), Reg::A(m)) => n == m,
        _ => inner == outer,
    }
}

/// A call that a branch skips becomes a conditional call, which saves a
/// transfer (docs/src/content/docs/dev-guide/carmel-semantics.md, "Delay
/// slots"): `setter; gotoc c,L; moves; call f; L:` turns into `moves;
/// setter; callc !c,f`.  The moves then run on both paths, so they may
/// write only registers that the call changes, which nothing behind the
/// call reads, and no memory; they keep away from what the setter reads
/// and writes.
fn conditional_calls(f: &mut Func) {
    for bi in 0..f.blocks.len() {
        let next = f.blocks.get(bi + 1).map(|b| b.label.clone());
        let ins = &f.blocks[bi].ins;
        let n = ins.len();
        if n < 3 || ins[n - 1].mn != "call" || ins[n - 1].keep {
            continue;
        }
        let Some(g) = (1..n - 1).rev().find(|i| ins[*i].mn == "gotoc") else {
            continue;
        };
        if ins[g].target().map(str::to_string) != next {
            continue;
        }
        let Op::Raw(cond) = ins[g].ops[0] else {
            continue;
        };
        let setter = &ins[g - 1];
        if !matches!(
            setter.mn,
            "cmp" | "cmpu" | "testbit" | "move" | "and" | "or" | "xor"
        ) {
            continue;
        }
        let (call_defs, _) = ins[n - 1].defs_uses();
        let (set_defs, set_uses) = setter.defs_uses();
        let touches = |a: &[Reg], b: &[Reg]| a.iter().any(|x| b.iter().any(|y| overlaps(*x, *y)));
        let movable = ins[g + 1..n - 1].iter().all(|m| {
            let (defs, uses) = m.defs_uses();
            !m.keep
                && m.tail.is_empty()
                && matches!(m.mn, "move" | "moveu" | "changer")
                && !matches!(m.ops.first(), Some(Op::M(_)))
                && defs
                    .iter()
                    .all(|d| call_defs.iter().any(|c| within(*d, *c)))
                && !touches(&defs, &set_defs)
                && !touches(&defs, &set_uses)
                && !touches(&uses, &set_defs)
        });
        if !movable {
            continue;
        }
        let ins = &mut f.blocks[bi].ins;
        let mut call = ins.pop().unwrap();
        let moves: Vec<Ins> = ins.drain(g + 1..).collect();
        ins.pop();
        let setter = ins.pop().unwrap();
        ins.extend(moves);
        ins.push(setter);
        call.mn = "callc";
        call.ops.insert(0, Op::Raw(invert(cond)));
        ins.push(call);
    }
}

/// A load of a frame slot that no pointer reaches, from a register that
/// still holds the slot's value since an earlier instruction of the block
/// stored or loaded it, becomes a copy, or goes when the register is the
/// destination.  A load before an instruction that reads the flags stays.
fn forward_slots(f: &mut Func) {
    let shared: Vec<bool> = f.slots.iter().map(|s| s.shared).collect();
    let slot = |m: &Mem| match m.base {
        Base::Slot(s) => Some(s),
        _ => None,
    };
    let private = |m: &Mem| {
        slot(m).is_some_and(|s| !shared[s as usize]) && !m.post && !m.idx && m.index.is_none()
    };
    let width = |r: Reg| match r {
        Reg::A(_) => 2,
        Reg::Al(_) | Reg::Ah(_) => 1,
        _ => 0,
    };
    for b in &mut f.blocks {
        let mut holds: Vec<(Mem, Reg)> = Vec::new();
        let mut out: Vec<Ins> = Vec::with_capacity(b.ins.len());
        for i in 0..b.ins.len() {
            let mut ins = b.ins[i].clone();
            let flags = b
                .ins
                .get(i + 1)
                .is_some_and(|n| matches!(n.mn, "gotoc" | "loadce1" | "addc" | "subb"));
            // A move under `ifexe` may not run: the slot and the
            // destination become unknown.
            let plain = ins.tail.is_empty();
            let load = match (ins.mn, ins.ops.as_slice()) {
                ("move", [Op::R(d), Op::M(m)]) if plain && private(m) => Some((*d, *m)),
                _ => None,
            };
            if let Some((d, m)) = load
                && !ins.keep
                && !flags
                && let Some((_, r)) = holds.iter().find(|(h, r)| *h == m && width(*r) == width(d))
            {
                let r = *r;
                if r == d {
                    continue;
                }
                // A 24-bit move between pointer registers does not arrive.
                let mn = if width(d) == 0 { "changer" } else { "move" };
                ins = Ins::new(mn, vec![Op::R(d), Op::R(r)]);
            }
            let (defs, _) = ins.defs_uses();
            holds.retain(|(_, r)| !defs.iter().any(|d| overlaps(*d, *r)));
            for op in &ins.ops {
                if let Op::M(m) = op
                    && let Some(s) = slot(m)
                    && load.is_none()
                {
                    holds.retain(|(h, _)| slot(h) != Some(s));
                }
            }
            match (ins.mn, ins.ops.as_slice()) {
                ("move", [Op::M(m), Op::R(r)]) if plain && private(m) => holds.push((*m, *r)),
                ("move", [Op::R(d), Op::M(m)]) if plain && private(m) => holds.push((*m, *d)),
                _ => {}
            }
            out.push(ins);
        }
        b.ins = out;
    }
}

/// A store to a frame slot that no pointer reaches and no instruction
/// reads goes, and so does the slot.
fn dead_slots(f: &mut Func) {
    let n = f.slots.len();
    let mut read = vec![false; n];
    for ins in f.blocks.iter().flat_map(|b| &b.ins) {
        for (i, op) in ins.ops.iter().enumerate() {
            if let Op::M(m) = op
                && let Base::Slot(s) = m.base
                && !(i == 0 && ins.mn == "move" && ins.has_dest())
            {
                read[s as usize] = true;
            }
        }
    }
    let dead = |s: usize| !read[s] && !f.slots[s].shared;
    let store_to_dead = |ins: &Ins| {
        matches!((ins.mn, ins.ops.first()), ("move", Some(Op::M(m)))
            if matches!(m.base, Base::Slot(s) if dead(s as usize)) && !m.post)
            && !ins.glue
            && !ins.alone
    };
    let mut gone: Vec<bool> = (0..n).map(dead).collect();
    for b in &mut f.blocks {
        let mut glued = false;
        b.ins.retain(|ins| {
            let keep = glued || !store_to_dead(ins);
            glued = ins.glue;
            keep
        });
    }
    // A slot that a kept instruction still names stays.
    for ins in f.blocks.iter().flat_map(|b| &b.ins) {
        for op in &ins.ops {
            if let Op::M(m) = op
                && let Base::Slot(s) = m.base
            {
                gone[s as usize] = false;
            }
        }
    }
    let mut renumber = vec![0u32; n];
    let mut next = 0;
    for s in 0..n {
        renumber[s] = next;
        if !gone[s] {
            next += 1;
        }
    }
    let mut s = 0;
    f.slots.retain(|_| {
        s += 1;
        !gone[s - 1]
    });
    for ins in f.blocks.iter_mut().flat_map(|b| &mut b.ins) {
        for op in &mut ins.ops {
            if let Op::M(m) = op
                && let Base::Slot(s) = &mut m.base
            {
                *s = renumber[*s as usize];
            }
        }
    }
}

/// A load of a pointer or index register from memory or an accumulator
/// right behind a conditional branch, whose next instructions wait for
/// the load, goes in front of the branch where the register is dead at
/// the branch's target: the branch gives the load its distance
/// (docs/src/content/docs/dev-guide/carmel-semantics.md, "Latency").
fn hoist_pointer_loads(f: &mut Func) {
    let live = crate::regalloc::live_units(f);
    let index: HashMap<String, usize> = f
        .blocks
        .iter()
        .enumerate()
        .map(|(i, b)| (b.label.clone(), i))
        .collect();
    for b in &mut f.blocks {
        for k in 0..b.ins.len().saturating_sub(1) {
            let (g, load) = (&b.ins[k], &b.ins[k + 1]);
            let Some(t) = g.target().and_then(|t| index.get(t)) else {
                continue;
            };
            let dest = match (load.mn, load.ops.as_slice()) {
                ("move", [Op::R(d @ (Reg::R(_) | Reg::Rn(_))), src]) => match src {
                    Op::R(Reg::Al(_) | Reg::Ah(_)) => *d,
                    Op::M(m) if !m.post => *d,
                    _ => continue,
                },
                _ => continue,
            };
            let waits = b.ins[k + 2..]
                .iter()
                .take(2)
                .any(|ins| ins.defs_uses().1.contains(&dest));
            if g.mn != "gotoc"
                || load.keep
                || !load.tail.is_empty()
                || load.glue
                || !waits
                || crate::mir::units(dest).iter().any(|u| live[*t][*u])
            {
                continue;
            }
            b.ins.swap(k, k + 1);
        }
    }
}

/// A call whose results the function returns as they are becomes a jump.
fn tail_calls(f: &mut Func) {
    for b in &mut f.blocks {
        let n = b.ins.len();
        if n >= 2 && b.ins[n - 1].mn == "ret" && b.ins[n - 2].mn == "call" && !b.ins[n - 2].keep {
            let mut call = b.ins.remove(n - 2);
            call.mn = "tail";
            b.ins[n - 2] = call;
        }
    }
}

/// A sum or a logic operation of a word in memory and a register reads
/// the register first: that order has the 24-bit encoding.
fn memory_last(f: &mut Func) {
    for ins in f.blocks.iter_mut().flat_map(|b| &mut b.ins) {
        if let (
            "add" | "and" | "or" | "xor",
            [
                Op::R(Reg::Al(_) | Reg::Ah(_)),
                Op::M(m),
                Op::R(Reg::Al(_) | Reg::Ah(_)),
            ],
        ) = (ins.mn, ins.ops.as_slice())
            && !m.long
        {
            ins.ops.swap(1, 2);
        }
    }
}

/// `changer rN,rN+1` after the one access of `*rN` becomes `*rN++`.
fn post_increments(f: &mut Func) {
    use crate::mir::{Base, Mem};
    for b in &mut f.blocks {
        let mut i = 0;
        while i < b.ins.len() {
            let ins = &b.ins[i];
            let reg = match (ins.mn, ins.ops.as_slice()) {
                ("changer", [Op::R(d), Op::R(s), Op::Imm(1)]) if d == s => *d,
                _ => {
                    i += 1;
                    continue;
                }
            };
            let mentions = |ins: &Ins| {
                let (defs, uses) = ins.defs_uses();
                defs.contains(&reg) || uses.contains(&reg)
            };
            // The nearest instruction before that names the register.
            let Some(j) = (0..i).rev().find(|j| mentions(&b.ins[*j])) else {
                i += 1;
                continue;
            };
            let user = &b.ins[j];
            let plain = |op: &Op| matches!(op, Op::M(Mem { base: Base::Reg(r), off: 0, long: false, post: false, idx: false, index: None }) if *r == reg);
            let names = user
                .ops
                .iter()
                .filter(|op| match op {
                    Op::R(r) => *r == reg,
                    Op::M(m) => m.base == Base::Reg(reg) || m.index == Some(reg),
                    _ => false,
                })
                .count();
            // A move from or to the word, or a 16-bit operation that
            // reads the word.
            let form = match (user.mn, user.ops.as_slice()) {
                ("move", [d, s]) => plain(d) || plain(s),
                ("add" | "sub" | "and" | "or" | "xor", [Op::R(_), Op::R(_), s]) => plain(s),
                ("extractz", [Op::R(_), s, Op::Imm(_)]) => plain(s),
                _ => false,
            };
            if names != 1 || !form || !user.uses.is_empty() || !user.defs.is_empty() {
                i += 1;
                continue;
            }
            for op in &mut b.ins[j].ops {
                if let Op::M(m) = op
                    && m.base == Base::Reg(reg)
                {
                    m.post = true;
                }
            }
            b.ins.remove(i);
        }
    }
}

/// A block that only a conditional branch reaches and that jumps to the
/// block behind the branch moves behind the branch, which then skips the
/// block: `A: gotoc c,B; C: ...; B: ...; goto C` becomes `A: gotoc !c,C;
/// B: ...; C: ...`.  A conditional branch takes about the same time
/// taken or not (docs/src/content/docs/dev-guide/carmel-semantics.md,
/// "Delay slots"), so the block's run loses the jump, and the skip costs
/// what the branch did.
fn triangles(f: &mut Func) {
    // `bkrep` repeats the words up to a label, which a move could change.
    if f.blocks
        .iter()
        .flat_map(|b| &b.ins)
        .any(|ins| ins.mn == "bkrep")
    {
        return;
    }
    let refs = |f: &Func, label: &str| {
        f.blocks
            .iter()
            .flat_map(|b| &b.ins)
            .flat_map(|ins| &ins.ops)
            .filter(|op| matches!(op, Op::Lab(l) if l == label))
            .count()
    };
    let mut i = 0;
    while i + 1 < f.blocks.len() {
        let next = f.blocks[i + 1].label.clone();
        let target = match f.blocks[i].ins.last() {
            Some(last) if last.mn == "gotoc" => last.target().map(str::to_string),
            _ => None,
        };
        let j = target.and_then(|t| f.blocks.iter().position(|b| b.label == t));
        let Some(j) = j.filter(|j| {
            let b = &f.blocks[*j];
            *j != i + 1
                && *j > 0
                && f.blocks[*j - 1].ins.last().is_some_and(|ins| ins.ends())
                && b.ins
                    .last()
                    .is_some_and(|ins| ins.mn == "goto" && ins.target() == Some(&next))
                && refs(f, &b.label) == 1
        }) else {
            i += 1;
            continue;
        };
        let mut moved = f.blocks.remove(j);
        moved.ins.pop();
        let a = if j < i { i - 1 } else { i };
        let branch = f.blocks[a].ins.last_mut().unwrap();
        let Op::Raw(cond) = branch.ops[0] else {
            unreachable!()
        };
        branch.ops = vec![Op::Raw(invert(cond)), Op::Lab(next)];
        f.blocks.insert(a + 1, moved);
        i = a + 1;
    }
}

pub fn cleanup(f: &mut Func) {
    branches(f);
    chains(f);
    branches(f);
    triangles(f);
    branches(f);
    forward_slots(f);
    dead_slots(f);
    flags_and_constants(f);
    conditional_calls(f);
    tail_calls(f);
    memory_last(f);
    post_increments(f);
    hoist_pointer_loads(f);
}
