//! Register allocation: liveness, an interference graph, and greedy
//! coloring by use count.  A register without a color lives in a frame
//! slot for its whole life.

use crate::mir::{Base, Class, Func, Ins, Mem, Op, Reg, UNITS, units};
use std::collections::{HashMap, HashSet};

const H_ORDER: [Reg; 12] = [
    Reg::Al(0),
    Reg::Ah(0),
    Reg::Al(1),
    Reg::Ah(1),
    Reg::Al(2),
    Reg::Ah(2),
    Reg::Al(3),
    Reg::Ah(3),
    Reg::Al(4),
    Reg::Ah(4),
    Reg::Al(5),
    Reg::Ah(5),
];
const W_ORDER: [Reg; 6] = [
    Reg::A(0),
    Reg::A(1),
    Reg::A(2),
    Reg::A(3),
    Reg::A(4),
    Reg::A(5),
];
const P_ORDER: [Reg; 8] = [
    Reg::R(0),
    Reg::R(4),
    Reg::R(1),
    Reg::R(5),
    // One push32 saves r2 and r6, and one r3 and r7.
    Reg::R(2),
    Reg::R(6),
    Reg::R(3),
    // Only in a function without a frame.
    Reg::R(7),
];

#[derive(Clone, PartialEq)]
struct Bits(Vec<u64>);

impl Bits {
    fn new(n: usize) -> Bits {
        Bits(vec![0; n.div_ceil(64)])
    }

    fn set(&mut self, i: usize) {
        self.0[i / 64] |= 1 << (i % 64);
    }

    fn clear(&mut self, i: usize) {
        self.0[i / 64] &= !(1 << (i % 64));
    }

    fn get(&self, i: usize) -> bool {
        self.0[i / 64] >> (i % 64) & 1 == 1
    }

    fn or(&mut self, o: &Bits) {
        for (a, b) in self.0.iter_mut().zip(&o.0) {
            *a |= b;
        }
    }

    fn iter(&self) -> impl Iterator<Item = usize> + '_ {
        self.0.iter().enumerate().flat_map(|(w, bits)| {
            let mut bits = *bits;
            std::iter::from_fn(move || {
                if bits == 0 {
                    return None;
                }
                let b = bits.trailing_zeros() as usize;
                bits &= bits - 1;
                Some(w * 64 + b)
            })
        })
    }
}

fn nodes(nv: usize, r: Reg) -> Vec<usize> {
    match r {
        Reg::V(i) => vec![i as usize],
        r => units(r).into_iter().map(|u| nv + u).collect(),
    }
}

enum Hint {
    Same(Reg),
    /// The low or high half of a 32-bit register.
    LoOf(Reg),
    HiOf(Reg),
    /// The accumulator whose low or high half is a register.
    AccOfLo(Reg),
    AccOfHi(Reg),
}

struct Graph {
    adj: Vec<HashSet<u32>>,
    hints: Vec<Vec<Hint>>,
    weight: Vec<u64>,
}

/// Live registers at the start of each block.
fn liveness(f: &Func) -> Vec<Bits> {
    let nv = f.classes.len();
    let n = nv + UNITS;
    let index: HashMap<&str, usize> = f
        .blocks
        .iter()
        .enumerate()
        .map(|(i, b)| (b.label.as_str(), i))
        .collect();
    let mut live_in = vec![Bits::new(n); f.blocks.len()];
    loop {
        let mut changed = false;
        for bi in (0..f.blocks.len()).rev() {
            let mut live = Bits::new(n);
            walk(f, bi, &index, &live_in, &mut live, |_, _, _| {});
            if live != live_in[bi] {
                live_in[bi] = live;
                changed = true;
            }
        }
        if !changed {
            return live_in;
        }
    }
}

/// The units live at the start of each block of allocated code.
pub fn live_units(f: &Func) -> Vec<[bool; UNITS]> {
    let nv = f.classes.len();
    liveness(f)
        .iter()
        .map(|live| std::array::from_fn(|u| live.get(nv + u)))
        .collect()
}

/// Walk a block backward.  `visit` sees each instruction with the
/// registers live after it.
fn walk(
    f: &Func,
    bi: usize,
    index: &HashMap<&str, usize>,
    live_in: &[Bits],
    live: &mut Bits,
    mut visit: impl FnMut(usize, &Ins, &Bits),
) {
    let nv = f.classes.len();
    let b = &f.blocks[bi];
    if !b.ins.last().is_some_and(|i| i.ends())
        && let Some(next) = live_in.get(bi + 1)
    {
        live.or(next);
    }
    for (ii, ins) in b.ins.iter().enumerate().rev() {
        if let Some(t) = ins.target().and_then(|t| index.get(t)) {
            live.or(&live_in[*t]);
        }
        visit(ii, ins, live);
        let (defs, uses) = ins.defs_uses();
        for d in defs {
            for n in nodes(nv, d) {
                live.clear(n);
            }
        }
        for u in uses {
            for n in nodes(nv, u) {
                live.set(n);
            }
        }
    }
}

/// Delete instructions whose results are not read.
fn dead_code(f: &mut Func) {
    loop {
        let live_in = liveness(f);
        let nv = f.classes.len();
        let index: HashMap<String, usize> = f
            .blocks
            .iter()
            .enumerate()
            .map(|(i, b)| (b.label.clone(), i))
            .collect();
        let index: HashMap<&str, usize> = index.iter().map(|(k, v)| (k.as_str(), *v)).collect();
        let mut dead = Vec::new();
        for bi in 0..f.blocks.len() {
            let mut live = Bits::new(nv + UNITS);
            walk(f, bi, &index, &live_in, &mut live, |ii, ins, live| {
                if ins.pure() {
                    let (defs, _) = ins.defs_uses();
                    if defs
                        .iter()
                        .all(|d| nodes(nv, *d).iter().all(|n| !live.get(*n)))
                    {
                        dead.push((bi, ii));
                    }
                }
            });
        }
        if dead.is_empty() {
            return;
        }
        // Each block's instructions come last first.
        for (bi, ii) in dead {
            f.blocks[bi].ins.remove(ii);
        }
    }
}

fn build(f: &Func) -> Graph {
    let nv = f.classes.len();
    let n = nv + UNITS;
    let live_in = liveness(f);
    let index: HashMap<&str, usize> = f
        .blocks
        .iter()
        .enumerate()
        .map(|(i, b)| (b.label.as_str(), i))
        .collect();
    let mut g = Graph {
        adj: vec![HashSet::new(); n],
        hints: (0..nv).map(|_| Vec::new()).collect(),
        weight: vec![0; nv],
    };
    for bi in 0..f.blocks.len() {
        let w = 8u64.pow(f.blocks[bi].depth.min(4));
        let mut live = Bits::new(n);
        walk(f, bi, &index, &live_in, &mut live, |_, ins, live| {
            let (defs, uses) = ins.defs_uses();
            for r in defs.iter().chain(&uses) {
                if let Reg::V(i) = r {
                    g.weight[*i as usize] += w;
                }
            }
            // A copy's source may share the destination's register.  A move
            // between classes extends or narrows the value, which leaves the
            // source's half with other bits.
            let copy = match (ins.mn, ins.ops.as_slice()) {
                ("move" | "changer", [Op::R(d), Op::R(s)]) if f.class(*d) == f.class(*s) => {
                    if let Reg::V(i) = d {
                        g.hints[*i as usize].push(Hint::Same(*s));
                    }
                    if let Reg::V(i) = s {
                        g.hints[*i as usize].push(Hint::Same(*d));
                    }
                    Some(*s)
                }
                ("move", [Op::R(d), Op::Lo(s)]) => {
                    if let Reg::V(i) = d {
                        g.hints[*i as usize].push(Hint::LoOf(*s));
                    }
                    if let Reg::V(i) = s {
                        g.hints[*i as usize].push(Hint::AccOfLo(*d));
                    }
                    None
                }
                ("move", [Op::R(d), Op::Hi(s)]) => {
                    if let Reg::V(i) = d {
                        g.hints[*i as usize].push(Hint::HiOf(*s));
                    }
                    if let Reg::V(i) = s {
                        g.hints[*i as usize].push(Hint::AccOfHi(*d));
                    }
                    None
                }
                _ => None,
            };
            let skip: Vec<usize> = copy.map(|s| nodes(nv, s)).unwrap_or_default();
            let def_nodes: Vec<usize> = defs.iter().flat_map(|d| nodes(nv, *d)).collect();
            for &d in &def_nodes {
                for l in live.iter().chain(def_nodes.iter().copied()) {
                    if l != d && !skip.contains(&l) && (d < nv || l < nv) {
                        g.adj[d].insert(l as u32);
                        g.adj[l].insert(d as u32);
                    }
                }
            }
        });
    }
    g
}

/// The registers of a class, in the order of preference; `r7` only where
/// the function keeps no frame in `r7`.
fn order(f: &Func, class: Class) -> &'static [Reg] {
    match class {
        Class::H => &H_ORDER,
        Class::W => &W_ORDER,
        Class::P if f.r7 => &P_ORDER,
        Class::P => &P_ORDER[..7],
    }
}

/// The registers that only halves of a0 to a3 may hold: the multiply takes
/// those, since the 48-bit form, which encodes the others, computed wrong
/// products, and the 24-bit call through an accumulator takes a0 to a3,
/// too.
fn low_regs(f: &Func) -> Vec<bool> {
    let mut low = vec![false; f.classes.len()];
    for ins in f.blocks.iter().flat_map(|b| &b.ins) {
        if matches!(
            ins.mn,
            "mpyuu" | "mpyss" | "mpysu" | "mpyus" | "macuu" | "macr" | "callabs"
        ) {
            for op in &ins.ops[(ins.mn != "callabs") as usize..] {
                if let Op::R(Reg::V(i)) | Op::Lo(Reg::V(i)) | Op::Hi(Reg::V(i)) = op {
                    low[*i as usize] = true;
                }
            }
        }
    }
    low
}

fn allowed(low: &[bool], v: usize, r: Reg) -> bool {
    !low[v] || matches!(r, Reg::Al(n) | Reg::Ah(n) | Reg::A(n) if n <= 3)
}

/// The register that a copy hint names, given the colors so far.
fn hinted(h: &Hint, colors: &[Option<Reg>]) -> Option<Reg> {
    let of = |r: Reg| match r {
        Reg::V(i) => colors[i as usize],
        r => Some(r),
    };
    Some(match h {
        Hint::Same(r) => of(*r)?,
        Hint::LoOf(r) => match of(*r)? {
            Reg::A(n) => Reg::Al(n),
            _ => return None,
        },
        Hint::HiOf(r) => match of(*r)? {
            Reg::A(n) => Reg::Ah(n),
            _ => return None,
        },
        Hint::AccOfLo(r) => match of(*r)? {
            Reg::Al(n) => Reg::A(n),
            _ => return None,
        },
        Hint::AccOfHi(r) => match of(*r)? {
            Reg::Ah(n) => Reg::A(n),
            _ => return None,
        },
    })
}

/// The units that the neighbors of `v` hold.
fn taken(g: &Graph, colors: &[Option<Reg>], v: usize) -> [bool; UNITS] {
    let nv = colors.len();
    let mut taken = [false; UNITS];
    for n in &g.adj[v] {
        let n = *n as usize;
        if n >= nv {
            taken[n - nv] = true;
        } else if let Some(c) = colors[n] {
            for u in units(c) {
                taken[u] = true;
            }
        }
    }
    taken
}

/// Move registers to the colors that more of their copies name, where the
/// neighbors leave those free.  The greedy order colors a register before
/// the other side of its copy at times.
fn recolor(f: &Func, g: &Graph, colors: &mut [Option<Reg>]) {
    let low = low_regs(f);
    for _ in 0..4 {
        let mut changed = false;
        for v in 0..colors.len() {
            let Some(cur) = colors[v] else { continue };
            if g.hints[v].is_empty() {
                continue;
            }
            let score = |c: Reg, colors: &[Option<Reg>]| {
                g.hints[v]
                    .iter()
                    .filter(|h| hinted(h, colors) == Some(c))
                    .count()
            };
            let taken = taken(g, colors, v);
            let mut best = (score(cur, colors), cur);
            for h in &g.hints[v] {
                let Some(c) = hinted(h, colors) else { continue };
                if c == cur
                    || !order(f, f.classes[v]).contains(&c)
                    || !allowed(&low, v, c)
                    || units(c).iter().any(|u| taken[*u])
                {
                    continue;
                }
                let s = score(c, colors);
                if s > best.0 {
                    best = (s, c);
                }
            }
            if best.1 != cur {
                colors[v] = Some(best.1);
                changed = true;
            }
        }
        if !changed {
            return;
        }
    }
}

/// A register for `v`, which no free register fits, that the neighbors
/// holding the register leave when each moves to another free register:
/// e.g., a 32-bit value finds no accumulator whose halves are both free,
/// while 16-bit neighbors sit in different accumulators.  The neighbors'
/// moves go into `colors`.
fn make_room(
    f: &Func,
    g: &Graph,
    low: &[bool],
    colors: &mut [Option<Reg>],
    v: usize,
) -> Option<Reg> {
    let nv = colors.len();
    let mut best: Option<(usize, Reg, Vec<Option<Reg>>)> = None;
    for &c in order(f, f.classes[v]) {
        let us = units(c);
        if !allowed(low, v, c)
            || g.adj[v]
                .iter()
                .any(|n| *n as usize >= nv && us.contains(&(*n as usize - nv)))
        {
            continue;
        }
        let mut trial = colors.to_vec();
        let mut moves = 0;
        let blockers: Vec<usize> = g.adj[v]
            .iter()
            .map(|n| *n as usize)
            .filter(|n| {
                *n < nv && colors[*n].is_some_and(|r| units(r).iter().any(|u| us.contains(u)))
            })
            .collect();
        let moved = blockers.iter().all(|&n| {
            trial[n] = None;
            let taken = taken(g, &trial, n);
            let to = order(f, f.classes[n]).iter().copied().find(|r| {
                allowed(low, n, *r) && units(*r).iter().all(|u| !taken[*u] && !us.contains(u))
            });
            trial[n] = to;
            moves += 1;
            to.is_some()
        });
        if moved && best.as_ref().is_none_or(|b| moves < b.0) {
            best = Some((moves, c, trial));
        }
    }
    let (_, c, trial) = best?;
    colors.copy_from_slice(&trial);
    Some(c)
}

/// Color the graph.  Returns the colors, and the registers that go to
/// frame slots.
fn color(f: &Func, g: &Graph) -> (Vec<Option<Reg>>, Vec<usize>) {
    let nv = f.classes.len();
    let mut colors: Vec<Option<Reg>> = vec![None; nv];
    let mut spilled = Vec::new();
    let low = low_regs(f);
    let allowed = |v: usize, r: Reg| allowed(&low, v, r);
    let mut todo: Vec<usize> = (0..nv).filter(|v| g.weight[*v] > 0).collect();
    // A register that can be set again costs little to spill.
    let cost = |v: usize| match remat(f, Reg::V(v as u32)) {
        Some(_) => g.weight[v] / 4,
        None => g.weight[v],
    };
    let costs: Vec<u64> = (0..nv).map(cost).collect();
    todo.sort_by_key(|v| (f.no_spill[*v], std::cmp::Reverse(costs[*v]), *v));
    for v in todo {
        let taken = taken(g, &colors, v);
        let class = f.classes[v];
        let free = |r: Reg| allowed(v, r) && units(r).iter().all(|u| !taken[*u]);
        let hinted = g.hints[v].iter().find_map(|h| {
            let c = hinted(h, &colors)?;
            (order(f, class).contains(&c) && free(c)).then_some(c)
        });
        // A register that a neighbor's copy would like stays free when
        // another one is.
        let wanted = |c: Reg| {
            g.adj[v].iter().any(|n| {
                (*n as usize) < nv
                    && colors[*n as usize].is_none()
                    && g.hints[*n as usize]
                        .iter()
                        .any(|h| matches!(h, Hint::Same(r) if !matches!(r, Reg::V(_)) && units(*r).iter().any(|u| units(c).contains(u))))
            })
        };
        // Pointers that follow one another take turns among the registers
        // that need no save, so that one pointer's load can wait while the
        // next one loads.
        let turn = match class {
            Class::P => v % 4,
            _ => 0,
        };
        let all = order(f, class);
        let turns = all[turn..4.min(all.len()).max(turn)]
            .iter()
            .chain(&all[..turn])
            .chain(&all[4.min(all.len()).max(turn)..])
            .copied();
        let pick = hinted
            .or_else(|| turns.clone().find(|c| free(*c) && !wanted(*c)))
            .or_else(|| order(f, class).iter().copied().find(|c| free(*c)));
        if let Some(c) = pick {
            colors[v] = Some(c);
            continue;
        }
        if let Some(c) = make_room(f, g, &low, &mut colors, v) {
            colors[v] = Some(c);
            continue;
        }
        if !f.no_spill[v] {
            spilled.push(v);
            continue;
        }
        // A register that cannot live in memory takes the place of the
        // cheapest neighbors that can.
        let mut best: Option<(u64, Reg, Vec<usize>)> = None;
        for c in order(f, class) {
            let us = units(*c);
            if !allowed(v, *c) {
                continue;
            }
            if g.adj[v]
                .iter()
                .any(|n| *n as usize >= nv && us.contains(&(*n as usize - nv)))
            {
                continue;
            }
            let mut victims: Vec<usize> = g.adj[v]
                .iter()
                .map(|n| *n as usize)
                .filter(|n| {
                    *n < nv && colors[*n].is_some_and(|c| units(c).iter().any(|u| us.contains(u)))
                })
                .collect();
            // In order, so that the frame slots do not follow the set's.
            victims.sort_unstable();
            if victims.iter().any(|n| f.no_spill[*n]) {
                continue;
            }
            let cost = victims.iter().map(|n| g.weight[*n]).sum();
            if best.as_ref().is_none_or(|b| cost < b.0) {
                best = Some((cost, *c, victims));
            }
        }
        let (_, c, victims) = best.unwrap_or_else(|| panic!("{}: out of registers", f.name));
        for n in victims {
            colors[n] = None;
            spilled.push(n);
        }
        colors[v] = Some(c);
    }
    (colors, spilled)
}

fn mentions(ins: &Ins, v: Reg) -> bool {
    let (defs, uses) = ins.defs_uses();
    defs.contains(&v) || uses.contains(&v)
}

/// Name `t` in place of `reg`: in the operands, the bases and indexes, and
/// the registers read and written beyond the operands.
fn rename(ins: &mut Ins, reg: Reg, t: Reg) {
    for op in &mut ins.ops {
        match op {
            Op::R(r) | Op::Lo(r) | Op::Hi(r) if *r == reg => *r = t,
            Op::M(m) => {
                if m.base == Base::Reg(reg) {
                    m.base = Base::Reg(t);
                }
                if m.index == Some(reg) {
                    m.index = Some(t);
                }
            }
            _ => {}
        }
    }
    for r in ins.uses.iter_mut().chain(ins.defs.iter_mut()) {
        if *r == reg {
            *r = t;
        }
    }
}

/// `ins` with the frame words of `home` in place of `reg`, when an
/// encoding exists.
fn direct(f: &Func, ins: &Ins, reg: Reg, home: Mem) -> Option<Ins> {
    let whole = if f.class(reg) == Class::W {
        home.long()
    } else {
        home
    };
    let mut direct = ins.clone();
    for op in &mut direct.ops {
        match op {
            Op::R(r) if *r == reg => *op = Op::M(whole),
            Op::Lo(r) if *r == reg => *op = Op::M(home),
            Op::Hi(r) if *r == reg => *op = Op::M(home.at(1)),
            Op::M(m) if m.base == Base::Reg(reg) || m.index == Some(reg) => return None,
            _ => {}
        }
    }
    if !f.legal(&direct) {
        return None;
    }
    // A register that the instruction reads beyond its operands, e.g.,
    // the destination of a conditional move, is the frame word now.
    direct.uses.retain(|r| *r != reg);
    direct.defs.retain(|r| *r != reg);
    Some(direct)
}

/// The number of instructions that write `v`.
fn defs_of(f: &Func, v: Reg) -> usize {
    f.blocks
        .iter()
        .flat_map(|b| &b.ins)
        .filter(|ins| ins.defs_uses().0.contains(&v))
        .count()
}

/// The number of instructions that may write frame slot `s`.
fn slot_writes(f: &Func, s: u32) -> usize {
    f.blocks
        .iter()
        .flat_map(|b| &b.ins)
        .filter(|ins| matches!(ins.ops.first(), Some(Op::M(m)) if m.base == Base::Slot(s)))
        .count()
}

/// Whether `ins` may write memory that a pointer reaches.
fn writes_memory(f: &Func, ins: &Ins) -> bool {
    ins.keep
        || ins.glue
        || ins.alone
        || !ins.tail.is_empty()
        || matches!(
            ins.mn,
            "call" | "callc" | "callabs" | "word" | "label" | "push" | "pop" | "repeat" | "bkrep"
        )
        // `rmw1` and the other prefixes write the memory operand behind.
        || matches!(ins.ops.first(), Some(Op::Raw(_)))
        || matches!(ins.ops.first(), Some(Op::M(m))
            if !matches!(m.base, Base::Slot(s) if !f.slots[s as usize].shared))
}

/// The load from memory that sets `v`, when each use of `v` follows in the
/// same block with no write to memory that a pointer reaches in between,
/// and the address's register does not change.
fn memory_load(f: &Func, v: Reg) -> Option<Ins> {
    let mut found: Option<(usize, usize)> = None;
    for (bi, b) in f.blocks.iter().enumerate() {
        for (ii, ins) in b.ins.iter().enumerate() {
            if ins.defs_uses().0.contains(&v) {
                if found.is_some() {
                    return None;
                }
                found = Some((bi, ii));
            }
        }
    }
    let (bi, ii) = found?;
    let b = &f.blocks[bi];
    let ins = &b.ins[ii];
    let ("move", [Op::R(d), Op::M(m)]) = (ins.mn, ins.ops.as_slice()) else {
        return None;
    };
    let Base::Reg(base @ Reg::V(_)) = m.base else {
        return None;
    };
    if f.class(*d) == Class::W
        || m.long
        || m.post
        || m.idx
        || m.index.is_some()
        || !ins.tail.is_empty()
        || ins.keep
        || !ins.defs.is_empty()
        || base == v
        || defs_of(f, base) != 1
    {
        return None;
    }
    // Every use lies behind the load in its block.
    let uses = f
        .blocks
        .iter()
        .flat_map(|b| &b.ins)
        .filter(|i| mentions(i, v))
        .count();
    let mut seen = 1;
    for later in &b.ins[ii + 1..] {
        if seen == uses {
            break;
        }
        if mentions(later, v) {
            seen += 1;
        }
        if seen < uses && writes_memory(f, later) {
            return None;
        }
    }
    (seen == uses).then(|| ins.clone())
}

/// The load of a frame slot that one instruction writes and no pointer
/// reaches, which `v` holds, also through copies of 16-bit values.
fn slot_load(f: &Func, v: Reg, depth: u32) -> Option<Ins> {
    let mut defs = f
        .blocks
        .iter()
        .flat_map(|b| &b.ins)
        .filter(|ins| ins.defs_uses().0.contains(&v));
    let ins = defs.next()?;
    if defs.next().is_some() || !ins.tail.is_empty() || ins.keep || !ins.defs.is_empty() {
        return None;
    }
    let short = |r: &Reg| f.class(*r) != Class::W;
    match (ins.mn, ins.ops.as_slice()) {
        ("move", [Op::R(d), Op::M(m)])
            if short(d)
                && !m.long
                && !m.post
                && !m.idx
                && m.index.is_none()
                && matches!(m.base, Base::Slot(s) if !f.slots[s as usize].shared && slot_writes(f, s) == 1) =>
        {
            Some(ins.clone())
        }
        ("move" | "changer", [Op::R(d), Op::R(u @ Reg::V(_))])
            if depth < 4 && *u != v && short(d) && short(u) =>
        {
            let mut load = slot_load(f, *u, depth + 1)?;
            load.ops[0] = Op::R(*d);
            f.legal(&load).then_some(load)
        }
        _ => None,
    }
}

/// The one instruction that sets `v`, when the instruction can run again
/// in front of each use: a constant, a frame slot's address, or a pointer
/// at a constant distance from a pointer that one instruction sets.  The
/// last keeps the other pointer live up to the uses.
fn remat(f: &Func, v: Reg) -> Option<Ins> {
    if let Some(load) = slot_load(f, v, 0) {
        return Some(load);
    }
    if let Some(load) = memory_load(f, v) {
        return Some(load);
    }
    let mut found = None;
    for ins in f.blocks.iter().flat_map(|b| &b.ins) {
        if !ins.defs_uses().0.contains(&v) {
            continue;
        }
        let simple = ins.tail.is_empty()
            && !ins.keep
            && ins.defs.is_empty()
            && ins.uses.is_empty()
            && match (ins.mn, ins.ops.as_slice()) {
                ("move" | "moveu", [Op::R(_), Op::Imm(_) | Op::Lab(_)]) => true,
                (
                    "lea",
                    [
                        Op::R(_),
                        Op::M(Mem {
                            base: Base::Slot(_),
                            ..
                        }),
                    ],
                ) => true,
                (
                    "changer",
                    [Op::R(_), Op::R(s @ Reg::V(_))] | [Op::R(_), Op::R(s @ Reg::V(_)), Op::Imm(_)],
                ) => *s != v && defs_of(f, *s) == 1,
                _ => false,
            };
        if found.is_some() || !simple {
            return None;
        }
        found = Some(ins.clone());
    }
    found
}

/// Move a register without a color out of the registers.  A constant or
/// a frame slot's address is set again in front of each use; another
/// register gets a frame slot, which each instruction that names the
/// register reads or writes, directly where an encoding exists.
fn spill(f: &mut Func, v: usize) {
    let class = f.classes[v];
    let reg = Reg::V(v as u32);
    let remat = remat(f, reg);
    let slot = match remat {
        Some(_) => None,
        None => Some(f.slot(if class == Class::W { 2 } else { 1 }, false)),
    };
    for bi in 0..f.blocks.len() {
        let mut out = Vec::with_capacity(f.blocks[bi].ins.len());
        for mut ins in std::mem::take(&mut f.blocks[bi].ins) {
            if !mentions(&ins, reg) {
                out.push(ins);
                continue;
            }
            let (defs, uses) = ins.defs_uses();
            if let Some(set) = &remat {
                // The instruction that sets the register goes, and a copy
                // to another register sets that register.
                if let ("move" | "changer", [Op::R(d), Op::R(s)]) = (ins.mn, ins.ops.as_slice())
                    && *s == reg
                    && !matches!(d, Reg::V(_))
                    // A load sets an accumulator otherwise than a copy of a half.
                    && !(matches!(set.ops.get(1), Some(Op::M(_))) && f.class(*d) == Class::W)
                    && ins.tail.is_empty()
                    && !ins.keep
                {
                    let mut set = set.clone();
                    set.ops[0] = Op::R(*d);
                    out.push(set);
                } else if !defs.contains(&reg) {
                    let t = f.vreg(class);
                    f.no_spill[t_index(t)] = true;
                    let mut set = set.clone();
                    rename(&mut set, reg, t);
                    rename(&mut ins, reg, t);
                    out.push(set);
                    out.push(ins);
                }
                continue;
            }
            let home = Mem::new(Base::Slot(slot.unwrap()), 0);
            let whole = if class == Class::W { home.long() } else { home };
            if let Some(d) = direct(f, &ins, reg, home) {
                out.push(d);
                continue;
            }
            let t = f.vreg(class);
            f.no_spill[t_index(t)] = true;
            rename(&mut ins, reg, t);
            if uses.contains(&reg) {
                out.push(Ins::new("move", vec![Op::R(t), Op::M(whole)]));
            }
            out.push(ins);
            if defs.contains(&reg) {
                out.push(Ins::new("move", vec![Op::M(whole), Op::R(t)]));
            }
        }
        f.blocks[bi].ins = out;
    }
}

fn t_index(r: Reg) -> usize {
    match r {
        Reg::V(i) => i as usize,
        _ => unreachable!(),
    }
}

/// Replace every virtual register with a physical one.
pub fn allocate(f: &mut Func) {
    // A function without a frame may keep values in `r7`.  A spill gives
    // the function a frame, so the allocation then starts again without
    // `r7`.
    let colors = if crate::emit::framed(f) {
        colors(f, true)
    } else {
        let mut trial = f.clone();
        trial.r7 = true;
        match colors(&mut trial, false) {
            Some(c) => {
                *f = trial;
                Some(c)
            }
            None => colors(f, true),
        }
    };
    rewrite(f, colors.expect("an allocation with spills"));
}

/// The register of each virtual register, with frame slots for the ones
/// without where `slots`; None when a register needs a frame slot and
/// `slots` is false.
fn colors(f: &mut Func, slots: bool) -> Option<Vec<Option<Reg>>> {
    loop {
        dead_code(f);
        let g = build(f);
        let (mut colors, spilled) = color(f, &g);
        if spilled.is_empty() {
            recolor(f, &g, &mut colors);
            return Some(colors);
        }
        if !slots
            && spilled
                .iter()
                .any(|v| remat(f, Reg::V(*v as u32)).is_none())
        {
            return None;
        }
        for v in spilled {
            spill(f, v);
        }
    }
}

/// Replace every virtual register with its color.
fn rewrite(f: &mut Func, colors: Vec<Option<Reg>>) {
    let phys = |r: Reg| match r {
        Reg::V(i) => colors[i as usize].expect("a register without a color"),
        r => r,
    };
    let half = |r: Reg, high: bool| match (phys(r), high) {
        (Reg::A(n), false) => Reg::Al(n),
        (Reg::A(n), true) => Reg::Ah(n),
        (r, _) => panic!("half of {r:?}"),
    };
    for b in &mut f.blocks {
        for ins in &mut b.ins {
            for op in &mut ins.ops {
                match op {
                    Op::R(r) => *r = phys(*r),
                    Op::Lo(r) => *op = Op::R(half(*r, false)),
                    Op::Hi(r) => *op = Op::R(half(*r, true)),
                    Op::M(m) => {
                        if let Base::Reg(r) = &mut m.base {
                            *r = phys(*r);
                        }
                        m.index = m.index.map(phys);
                    }
                    _ => {}
                }
            }
        }
        b.ins.retain(|ins| {
            ins.keep
                || !matches!((ins.mn, ins.ops.as_slice()), ("move" | "changer", [Op::R(d), Op::R(s)]) if d == s)
        });
    }
}
