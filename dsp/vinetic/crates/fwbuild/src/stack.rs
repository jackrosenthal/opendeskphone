//! Stack use of functions, read from assembly source.
//!
//! A function's *frame* is the deepest point of its pushes and its `link`
//! below the stack pointer at entry, in words.  A *path* adds the return
//! address of each call and the frames of the functions called, as far as
//! the source names them.

use std::collections::{BTreeMap, BTreeSet, HashMap};

/// Words of a return address.
const RETURN_WORDS: i32 = 2;

pub enum Item {
    /// A label in front of the instruction at this address.
    Label(String, u32),
    /// One instruction of a line, with its program address and size.
    Ins { code: String, addr: u32, size: u32 },
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Frame {
    pub own: u32,
    /// Each call or jump out of the function, with the words in use at
    /// the entry of the target.
    pub calls: Vec<(String, u32)>,
    /// The words in use at the deepest call through a register or memory.
    pub indirect: Option<u32>,
    /// The source changes the stack in a way that the reading does not
    /// follow; the numbers are a lower bound.
    pub unknown: bool,
}

enum After {
    Call(String),
    Indirect,
    Branch(String),
    End,
}

/// The mnemonic without a size suffix, and the operands.
fn split(code: &str) -> (&str, &str) {
    let (op, rest) = code.split_once(' ').unwrap_or((code, ""));
    (op.split('.').next().unwrap_or(op), rest.trim())
}

fn is_accumulator(operand: &str) -> bool {
    matches!(operand, "a0" | "a1" | "a2" | "a3" | "a4" | "a5")
}

/// The words that an instruction pushes; negative for a pop.
fn pushed(code: &str) -> i32 {
    let (op, rest) = split(code);
    let wide = code
        .split(' ')
        .next()
        .is_some_and(|m| m.ends_with(".48") && !op.ends_with("32"));
    let words = |rest: &str| if is_accumulator(rest) || wide { 2 } else { 1 };
    match op {
        "push" => words(rest),
        "pop" => -words(rest),
        "push32" => 2,
        "pop32" => -2,
        _ => 0,
    }
}

/// The delay words of a transfer and its target operand.
fn transfer(rest: &str) -> (u32, &str) {
    let (operands, delay) = rest.rsplit_once(",#").unwrap_or((rest, "0"));
    let target = operands.rsplit(',').next().unwrap_or(operands);
    (delay.trim().parse().unwrap_or(0), target.trim())
}

/// What one pass over a function keeps.
#[derive(Default)]
struct Walk {
    /// Words in use at each label that a jump reached.
    labels: HashMap<String, i32>,
    /// Words in use, or `None` behind a return or a jump.
    cur: Option<i32>,
    /// Transfers that take effect behind their delay words.
    pending: Vec<(u32, After)>,
    frame: Frame,
}

impl Walk {
    fn depth(&mut self) -> &mut i32 {
        if self.cur.is_none() {
            self.frame.unknown = true;
        }
        self.cur.get_or_insert(0)
    }

    /// Applies the transfers whose delay words end at `addr` or before.
    fn fire(&mut self, addr: Option<u32>, local: &dyn Fn(&str) -> bool) {
        let (due, later) = std::mem::take(&mut self.pending)
            .into_iter()
            .partition(|(at, _)| addr.is_none_or(|a| *at <= a));
        self.pending = later;
        for (_, after) in due {
            if matches!(after, After::End) {
                self.cur = None;
                continue;
            }
            let depth = *self.depth();
            match after {
                After::Call(target) => self
                    .frame
                    .calls
                    .push((target, (depth + RETURN_WORDS) as u32)),
                After::Indirect => {
                    let at = Some((depth + RETURN_WORDS) as u32);
                    self.frame.indirect = self.frame.indirect.max(at);
                }
                After::Branch(label) if local(&label) => {
                    let at = self.labels.entry(label).or_insert(depth);
                    *at = (*at).max(depth);
                }
                After::Branch(target) => self.frame.calls.push((target, depth as u32)),
                After::End => {}
            }
        }
    }
}

/// Reads one function.  `local` tells whether a label belongs to the
/// function; a jump to another label counts as a call without a return
/// address.
pub fn frame(items: &[Item], local: &dyn Fn(&str) -> bool) -> Frame {
    let mut labels = HashMap::new();
    // The second pass knows the depth at every label that a jump reaches.
    for pass in 0..2 {
        let mut walk = Walk {
            labels,
            cur: Some(0),
            ..Walk::default()
        };
        let mut linked = 0;
        for item in items {
            match item {
                Item::Label(name, addr) => {
                    walk.fire(Some(*addr), local);
                    walk.cur = match (walk.cur, walk.labels.get(name)) {
                        (Some(c), Some(l)) => Some(c.max(*l)),
                        (c, l) => c.or(l.copied()),
                    };
                }
                Item::Ins { code, addr, size } => {
                    walk.fire(Some(*addr), local);
                    let (op, rest) = split(code);
                    let delta = pushed(code);
                    if delta != 0 || matches!(op, "link" | "leave") {
                        let depth = walk.depth();
                        match op {
                            "link" => {
                                linked = *depth;
                                let k = rest.rsplit(',').next().unwrap_or("");
                                *depth -= k.parse::<i32>().unwrap_or(0);
                            }
                            "leave" => *depth = linked,
                            _ => *depth += delta,
                        }
                        let depth = *depth;
                        walk.frame.own = walk.frame.own.max(depth.max(0) as u32);
                    }
                    let (delay, target) = transfer(rest);
                    let at = (addr + size).next_multiple_of(2) + 2 * delay;
                    let ends = !code.contains("ifexe");
                    let mut later = |after: After| walk.pending.push((at, after));
                    match op {
                        "changer" | "changerg" if rest.starts_with("sp,") => {
                            walk.frame.unknown = true;
                        }
                        "call" | "callc" => later(After::Call(target.to_string())),
                        "callabs" | "callabsc" => later(After::Indirect),
                        "goto" | "gotor" | "gotoc" | "breakc" => {
                            later(After::Branch(target.to_string()));
                            if !op.ends_with('c') && ends {
                                later(After::End);
                            }
                        }
                        "goabs" => {
                            later(After::Branch("indirect".into()));
                            later(After::End);
                        }
                        "return" | "returni" if ends => later(After::End),
                        _ => {}
                    }
                }
            }
        }
        walk.fire(None, local);
        if pass == 1 {
            return walk.frame;
        }
        labels = walk.labels;
    }
    unreachable!()
}

/// The deepest path from a function.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Path {
    pub words: u32,
    /// The path's count leaves out code without source: ROM routines and
    /// targets of calls through a register or memory.
    pub open: bool,
}

/// The deepest path from `name` through the functions of `frames`.
pub fn path(name: &str, frames: &dyn Fn(&str) -> Option<Frame>) -> Path {
    fn walk(
        name: &str,
        frames: &dyn Fn(&str) -> Option<Frame>,
        memo: &mut BTreeMap<String, Path>,
        active: &mut BTreeSet<String>,
    ) -> Path {
        if let Some(known) = memo.get(name) {
            return *known;
        }
        // A cycle has no bound; report the path as open.
        let (Some(frame), true) = (frames(name), active.insert(name.to_string())) else {
            return Path {
                words: 0,
                open: true,
            };
        };
        let mut out = Path {
            words: frame.own.max(frame.indirect.unwrap_or(0)),
            open: frame.unknown || frame.indirect.is_some(),
        };
        for (target, at) in &frame.calls {
            let below = walk(target, frames, memo, active);
            out.words = out.words.max(at + below.words);
            out.open |= below.open;
        }
        active.remove(name);
        memo.insert(name.to_string(), out);
        out
    }
    walk(name, frames, &mut BTreeMap::new(), &mut BTreeSet::new())
}

/// Splits source lines into the functions that `starts` names.  `size`
/// gives the program addresses of an instruction line; a line with `||`
/// holds two instructions in one word.
pub fn functions<'a>(
    lines: impl Iterator<Item = (&'a str, u32)>,
    starts: &dyn Fn(&str) -> bool,
) -> BTreeMap<String, Vec<Item>> {
    let mut out: BTreeMap<String, Vec<Item>> = BTreeMap::new();
    let mut current: Option<String> = None;
    let mut addr = 0;
    for (line, size) in lines {
        let code = line.split("//").next().unwrap_or("").trim();
        if code.is_empty() || code.starts_with('.') {
            continue;
        }
        if let Some(label) = code.strip_suffix(':') {
            if starts(label) {
                current = Some(label.to_string());
                out.insert(label.to_string(), Vec::new());
                addr = 0;
            } else if let Some(items) = current.as_ref().and_then(|c| out.get_mut(c)) {
                items.push(Item::Label(label.to_string(), addr));
            }
            continue;
        }
        let Some(items) = current.as_ref().and_then(|c| out.get_mut(c)) else {
            continue;
        };
        // A whole word starts at an even address.
        if size == 2 {
            addr = addr.next_multiple_of(2);
        }
        let parts: Vec<&str> = code.split(" || ").collect();
        let each = size / parts.len() as u32;
        for (i, part) in parts.iter().enumerate() {
            items.push(Item::Ins {
                code: part.to_string(),
                addr: addr + i as u32 * each,
                size: each,
            });
        }
        addr += size;
    }
    out
}

/// The size of a line of compiler output, from the size suffixes.
pub fn compiled_size(line: &str) -> u32 {
    let code = line.trim();
    if code.contains(" || ") || code.split(' ').next().is_some_and(|m| m.ends_with(".48")) {
        2
    } else {
        1
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(text: &str) -> Frame {
        let lines = text.lines().map(|l| (l, compiled_size(l)));
        let all = functions(lines, &|l| l == "f");
        frame(&all["f"], &|l| l.starts_with("f_"))
    }

    #[test]
    fn pushes_link_and_calls_in_delay_slots() {
        let f = read(
            "f:\n\tpush32.24 r2,r6\n\tpush.24 a5\n\tlink.24 r7,-3\n\tcall.48 g,#1\n\
             \tpush.24 r3 || nop\n\tpop.24 r3\n\tnop\n\tleave.24 r7\n\tpop.24 a5\n\
             \tpop32.24 r2,r6\n\treturn.24,#0 || nop\n",
        );
        assert_eq!(f.own, 8);
        // The delay word pushes before the call.
        assert_eq!(f.calls, [("g".to_string(), 10)]);
        assert!(!f.unknown);
    }

    #[test]
    fn code_behind_a_return_takes_the_depth_of_the_jump() {
        let f = read(
            "f:\n\tpush.24 r2\n\tnop\n\tgotoc.48 eq1,f_b2,#0\n\tpop.24 r2\n\tnop\n\
             \treturn.24,#0 || nop\nf_b2:\n\tpush.24 a0\n\tnop\n\tcall.48 g,#0\n\
             \tpop.24 a0\n\tpop.24 r2\n\tgoto.48 h,#0\n",
        );
        assert_eq!(f.own, 3);
        // A jump out of the function is a call without a return address.
        assert_eq!(f.calls, [("g".to_string(), 5), ("h".to_string(), 0)]);
    }

    #[test]
    fn paths_add_the_frames_of_callees() {
        let frames = |name: &str| match name {
            "a" => Some(Frame {
                own: 4,
                calls: vec![("b".into(), 6), ("rom".into(), 3)],
                ..Frame::default()
            }),
            "b" => Some(Frame {
                own: 5,
                ..Frame::default()
            }),
            _ => None,
        };
        assert_eq!(
            path("a", &frames),
            Path {
                words: 11,
                open: true
            }
        );
        assert_eq!(
            path("b", &frames),
            Path {
                words: 5,
                open: false
            }
        );
    }
}
