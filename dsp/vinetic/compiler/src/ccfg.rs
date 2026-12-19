//! `ccfg1` out of full mode before conditional code
//! (docs/src/content/docs/dev-guide/carmel-semantics.md, "Conditional
//! execution"): a unit with `ifexe` runs `loadce1 static` where `ccfg1`
//! may be in full mode, on entry and behind calls.

use crate::emit::{Item, Unit};
use crate::mir::{Ins, Op};
use std::collections::{HashMap, HashSet};

/// `loadce1 static` with a flag of 0, which ends full mode.
pub fn settle() -> Ins {
    Ins::new(
        "loadce1",
        vec![
            Op::Raw("static"),
            Op::Raw("Z1"),
            Op::Raw("V1"),
            Op::Raw("V1"),
            Op::Imm(0),
        ],
    )
}

pub fn is_settle(ins: &Ins) -> bool {
    ins.mn == "loadce1" && ins.ops == settle().ops
}

#[derive(Clone, Copy, PartialEq)]
enum Target {
    Unit(usize),
    Rom(u32),
    Unknown,
}

struct Site {
    item: usize,
    tail: bool,
    target: Target,
}

/// Adds the settles.  `roots` names the units that code outside the
/// compiled code calls, `escaped` the labels that data holds, and `full`
/// the routines that may return with `ccfg1` in full mode.
pub fn add_settles(
    units: &mut [Unit],
    roots: &HashSet<String>,
    escaped: &HashSet<String>,
    full: &HashSet<u32>,
) {
    let entry_label = |u: &Unit| {
        u.items.iter().find_map(|item| match item {
            Item::Label(l) => Some(l.clone()),
            _ => None,
        })
    };
    let by_label: HashMap<String, usize> = units
        .iter()
        .enumerate()
        .filter_map(|(i, u)| Some((entry_label(u)?, i)))
        .collect();
    let mut escaped = escaped.clone();
    let mut sites: Vec<Vec<Site>> = Vec::new();
    for u in units.iter() {
        let mut v = Vec::new();
        for (item, ins) in u
            .items
            .iter()
            .enumerate()
            .filter_map(|(n, item)| match item {
                Item::Ins(ins) => Some((n, ins)),
                _ => None,
            })
        {
            match ins.mn {
                "call" | "callc" | "callabs" | "goto" => {
                    // `callc` names the condition first.
                    let target = match ins.ops.iter().find(|op| !matches!(op, Op::Raw(_))) {
                        Some(Op::Addr(a)) => Target::Rom(*a),
                        Some(Op::Lab(l)) => match by_label.get(l) {
                            Some(j) => Target::Unit(*j),
                            // A jump inside the unit.
                            None if ins.mn == "goto" => continue,
                            None => Target::Unknown,
                        },
                        _ => Target::Unknown,
                    };
                    v.push(Site {
                        item,
                        tail: ins.mn == "goto",
                        target,
                    });
                }
                "gotoc" | "bkrep" => {}
                _ => {
                    for op in &ins.ops {
                        if let Op::Lab(l) = op {
                            escaped.insert(l.clone());
                        }
                    }
                }
            }
        }
        sites.push(v);
    }
    let conditional: Vec<bool> = units
        .iter()
        .map(|u| {
            u.items
                .iter()
                .any(|item| matches!(item, Item::Ins(ins) if ins.tail.contains("ifexe")))
        })
        .collect();

    // A unit that may return in full mode when called out of full mode.
    let mut leaks = vec![false; units.len()];
    let may_full = |t: Target, leaks: &[bool]| match t {
        Target::Unit(j) => leaks[j],
        Target::Rom(a) => full.contains(&a),
        Target::Unknown => true,
    };
    loop {
        let mut changed = false;
        for i in 0..units.len() {
            let leak = sites[i]
                .iter()
                .any(|s| (s.tail || !conditional[i]) && may_full(s.target, &leaks));
            changed |= leak != leaks[i];
            leaks[i] = leak;
        }
        if !changed {
            break;
        }
    }

    // A unit that may be entered in full mode.
    let mut entered: Vec<bool> = units
        .iter()
        .map(|u| {
            roots.contains(&u.name)
                || u.at.is_some()
                || entry_label(u).is_some_and(|l| escaped.contains(&l))
        })
        .collect();
    loop {
        let mut changed = false;
        for i in 0..units.len() {
            let full_at_sites = !conditional[i]
                && (entered[i] || sites[i].iter().any(|s| may_full(s.target, &leaks)));
            if !full_at_sites {
                continue;
            }
            for s in &sites[i] {
                if let Target::Unit(j) = s.target
                    && !entered[j]
                {
                    entered[j] = true;
                    changed = true;
                }
            }
        }
        if !changed {
            break;
        }
    }

    for (i, u) in units.iter_mut().enumerate() {
        if !conditional[i] {
            continue;
        }
        let after: HashSet<usize> = sites[i]
            .iter()
            .filter(|s| !s.tail && may_full(s.target, &leaks))
            .map(|s| s.item)
            .collect();
        let mut entry = entered[i];
        let mut items = Vec::with_capacity(u.items.len() + after.len() + 1);
        for (n, item) in std::mem::take(&mut u.items).into_iter().enumerate() {
            let label = matches!(item, Item::Label(_));
            items.push(item);
            if (label && std::mem::take(&mut entry)) || after.contains(&n) {
                items.push(Item::Ins(settle()));
            }
        }
        u.items = items;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unit(name: &str, body: Vec<Ins>) -> Unit {
        let mut items = vec![Item::Comment(name.into()), Item::Label(name.into())];
        items.extend(body.into_iter().map(Item::Ins));
        Unit {
            name: name.into(),
            items,
            at: None,
        }
    }

    fn call(op: Op) -> Ins {
        Ins::new("call", vec![op])
    }

    fn cond() -> Ins {
        let mut ins = Ins::new("inc", vec![]);
        ins.tail = " ifexe(ce1)";
        ins
    }

    fn settled(u: &Unit) -> Vec<String> {
        u.items
            .iter()
            .filter_map(|item| match item {
                Item::Ins(ins) if is_settle(ins) => Some("settle".to_string()),
                Item::Ins(ins) => Some(ins.mn.to_string()),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn settles_where_full_mode_may_reach() {
        let rom_full = 0xe2de;
        let mut units = vec![
            // A root: entered from outside; settles behind the ROM routine
            // that leaves full mode and behind `pass`, which passes the
            // mode through, but not behind `quiet`.
            unit(
                "root",
                vec![
                    call(Op::Addr(rom_full)),
                    call(Op::Addr(0xa000)),
                    call(Op::Lab("pass".into())),
                    call(Op::Lab("quiet".into())),
                    cond(),
                ],
            ),
            unit("pass", vec![call(Op::Addr(rom_full))]),
            unit("quiet", vec![call(Op::Addr(0xa000)), cond()]),
            // Called only from `pass`, which may run in full mode.
            unit("inner", vec![cond()]),
        ];
        units[1]
            .items
            .push(Item::Ins(call(Op::Lab("inner".into()))));
        add_settles(
            &mut units,
            &HashSet::from(["root".to_string()]),
            &HashSet::new(),
            &HashSet::from([rom_full]),
        );
        assert_eq!(
            settled(&units[0]),
            [
                "settle", "call", "settle", "call", "call", "settle", "call", "inc"
            ]
        );
        assert_eq!(settled(&units[1]), ["call", "call"]);
        assert_eq!(settled(&units[2]), ["call", "inc"]);
        assert_eq!(settled(&units[3]), ["settle", "inc"]);
    }
}
