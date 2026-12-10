//! The algebraic syntax of mnemonic lines, e.g., "a0 += a1" for
//! "add a0,a0,a1".

use std::collections::HashMap;
use std::sync::LazyLock;

use regex::Regex;

use super::table::table;
use crate::expr::parse_int;

struct Line {
    mnemonic: String,
    ops: Vec<String>,
    delay: Option<usize>,
    ifexe: Option<String>,
}

fn split_line(line: &str) -> Option<Line> {
    static IFEXE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\s+ifexe\((\w+)\)$").unwrap());
    let mut line = line.trim();
    let mut ifexe = None;
    if let Some(m) = IFEXE.captures(line) {
        ifexe = Some(m[1].to_string());
        line = &line[..m.get(0).unwrap().start()];
    }
    let (mut mn, mut rest) = line.split_once(' ').unwrap_or((line, ""));
    let comma;
    // "return,#1"
    if mn.contains(',') {
        let (head, tail) = line.split_once(',').unwrap();
        mn = head;
        comma = format!(",{tail}");
        rest = &comma;
    }
    let mut ops = Vec::new();
    let mut depth = 0;
    let mut cur = String::new();
    for c in rest.chars() {
        match c {
            '(' => depth += 1,
            ')' => depth -= 1,
            _ => {}
        }
        if c == ',' && depth == 0 {
            ops.push(cur.trim().to_string());
            cur.clear();
        } else {
            cur.push(c);
        }
    }
    if !cur.trim().is_empty() || !ops.is_empty() {
        ops.push(cur.trim().to_string());
    }
    let mut delay = None;
    if let Some(count) = ops.last().and_then(|op| op.strip_prefix('#')) {
        delay = Some(count.parse().ok()?);
        ops.pop();
    }
    if ops.first().is_some_and(String::is_empty) {
        ops.remove(0);
    }
    let mn = mn.to_lowercase();
    let mnemonic = mn
        .strip_suffix(".24")
        .or_else(|| mn.strip_suffix(".48"))
        .unwrap_or(&mn)
        .to_string();
    Some(Line {
        mnemonic,
        ops,
        delay,
        ifexe,
    })
}

/// A back-end operand in source syntax.
fn operand_text(op: &str) -> String {
    static DIRECT: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^\*(\(long ?\*\))?(-?\d+)$").unwrap());
    // A negative offset is *(r0-5) in a memory operand and r0 + -5 elsewhere.
    let op = op.replace("+-", if op.starts_with('*') { "-" } else { " + -" });
    match DIRECT.captures(&op) {
        Some(m) => format!("*{}({})", m.get(1).map_or("", |g| g.as_str()), &m[2]),
        None => op,
    }
}

type Slots = HashMap<char, String>;

fn put(slots: &mut Slots, n: char, text: String) -> Option<()> {
    let slot = slots.entry(n).or_insert_with(|| text.clone());
    (*slot == text).then_some(())
}

/// Match template arguments with operands; return the slot texts.
fn bind(args: &[&str], ops: &[String]) -> Option<Slots> {
    if args.len() != ops.len() {
        return None;
    }
    let mut slots = Slots::new();
    let mut rmw = Vec::new();
    for (&a, op) in args.iter().zip(ops) {
        let b = a.as_bytes();
        let digit = |i: usize| b.get(i).filter(|c| c.is_ascii_digit()).map(|&c| c as char);
        let slot = match b {
            [b'%', _] => digit(1),
            [b'%', b'+', _] => digit(2),
            _ => None,
        };
        if let Some(n) = slot {
            put(&mut slots, n, operand_text(op))?;
        } else if let ([b'%', b'r', _], Some(n)) = (b, digit(2)) {
            // Slot 1, or rmwN when slot 1 is a memory operand.
            rmw.push((n, op));
        } else if a == "(%3<<8)|%4" {
            let v: i64 = op.trim().parse().ok()?;
            put(&mut slots, '3', (v >> 8).to_string())?;
            put(&mut slots, '4', (v & 0xFF).to_string())?;
        } else if a == "%2/65536" {
            let v: i64 = op.trim().parse().ok()?;
            put(&mut slots, '2', (v * 65536).to_string())?;
        } else if let "%c" | "%b" | "%d" = a {
            put(&mut slots, b[1] as char, op.clone())?;
        } else {
            let (a, op) = (a.to_lowercase(), op.to_lowercase());
            if a != op && !(op == "btr" && (a == "btr1" || a == "btr2")) {
                return None;
            }
        }
    }
    // A later %rN for the same slot replaces an earlier one.
    let mut last: Vec<(char, &String)> = Vec::new();
    for (n, op) in rmw {
        match last.iter_mut().find(|(m, _)| *m == n) {
            Some(entry) => entry.1 = op,
            None => last.push((n, op)),
        }
    }
    for (n, op) in last {
        let lower = op.to_lowercase();
        if lower.starts_with("rmw") {
            if lower != format!("rmw{n}") || !slots.contains_key(&'1') {
                return None;
            }
        } else {
            put(&mut slots, '1', operand_text(op))?;
        }
    }
    Some(slots)
}

static SLOT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\{(\w)\}").unwrap());

/// Back-end names without a front-end pattern: the pattern of another name
/// and a word to replace in its text.
fn alias(mn: &str) -> (&str, Option<(&'static str, &'static str)>) {
    match mn {
        "subwb1" => ("subb", None),
        "subwb1-" => ("subb-", None),
        "addwc1" => ("addc", None),
        "subwb2" => ("subb", Some(("borrow", "borrow2"))),
        "subwb2-" => ("subb-", Some(("borrow", "borrow2"))),
        "addwc2" => ("addc", Some(("carry", "carry2"))),
        _ => (mn, None),
    }
}

/// Algebraic statements that read as the mnemonic line.  `size` is the
/// instruction size, when known.
pub fn to_algebraic(line: &str, size: Option<u8>) -> Vec<String> {
    let Some(Line {
        mnemonic,
        ops,
        delay,
        ifexe,
    }) = split_line(line)
    else {
        return Vec::new();
    };
    let (mn, edit) = alias(&mnemonic);
    // (text, whether the pattern fixes the delay count)
    let mut out: Vec<(String, bool)> = Vec::new();
    for s in special(mn, &ops) {
        if !s.is_empty() {
            out.push((s, false));
        }
    }
    for &(mnemonic, operands, syntax) in table().frontend {
        if mnemonic.to_lowercase() != mn {
            continue;
        }
        let all: Vec<&str> = operands.iter().copied().filter(|a| !a.is_empty()).collect();
        let args: Vec<&str> = all
            .iter()
            .copied()
            .filter(|a| *a != "%d" && !a.starts_with('#'))
            .collect();
        let Some(slots) = bind(&args, &ops) else {
            continue;
        };
        let slot = |m: &regex::Captures| m[1].chars().next().unwrap();
        if !SLOT
            .captures_iter(syntax)
            .all(|m| slots.contains_key(&slot(&m)))
        {
            continue;
        }
        let fixed = all.iter().any(|a| a.starts_with('#'));
        let mut text = SLOT
            .replace_all(syntax, |m: &regex::Captures| slots[&slot(m)].clone())
            .into_owned();
        if let Some((from, to)) = edit {
            text = text.replace(from, to);
        }
        out.push((text, fixed));
    }
    let mut res: Vec<String> = Vec::new();
    for (mut s, fixed) in out {
        if let Some(ce) = &ifexe {
            // A 24-bit instruction uses the condition of its side of the pair.
            s = if ce == "ce" || size == Some(24) {
                format!("ifexe {s}")
            } else {
                format!("ifexe({ce}) {s}")
            };
        }
        if let Some(n) = delay.filter(|&n| n > 0 && !fixed) {
            s = format!("{s} {{ {}}}", "nop || nop; ".repeat(n));
        }
        if !res.contains(&s) {
            res.push(s);
        }
    }
    res
}

/// A boolean source expression for an 8-bit truth table over three
/// condition names; bit `a<<2 | b<<1 | c` holds the result.
fn truth_expr(names: &[String; 3], table8: i64) -> String {
    let bit = |k: usize| (table8 >> k) & 1;
    let used: Vec<usize> = (0..3)
        .filter(|i| (0..8).any(|k| bit(k) != bit(k ^ (1 << (2 - i)))))
        .collect();
    if used.is_empty() {
        let n = &names[0];
        return if bit(0) == 1 {
            format!("{n} | ~{n}")
        } else {
            format!("{n} & ~{n}")
        };
    }
    let mut terms = Vec::new();
    let mut seen = Vec::new();
    for k in 0..8 {
        if bit(k) == 0 {
            continue;
        }
        let bits: Vec<usize> = used.iter().map(|i| (k >> (2 - i)) & 1).collect();
        if seen.contains(&bits) {
            continue;
        }
        let term: Vec<String> = used
            .iter()
            .zip(&bits)
            .map(|(&i, &b)| format!("{}{}", if b == 1 { "" } else { "~" }, names[i]))
            .collect();
        terms.push(term.join("&"));
        seen.push(bits);
    }
    match &terms[..] {
        [term] => term.clone(),
        _ => terms
            .iter()
            .map(|t| format!("({t})"))
            .collect::<Vec<_>>()
            .join("|"),
    }
}

/// Statements that the front-end patterns leave out.
fn special(mn: &str, ops: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    match mn {
        "changerg" => {
            let (regs, acts) = ops.split_at(ops.len().min(4));
            let mut parts = Vec::new();
            for (r, a) in regs.iter().zip(acts) {
                let r = r.to_lowercase();
                let n = r.get(1..).unwrap_or("");
                match a.to_lowercase().as_str() {
                    "none" => {}
                    "inc" => parts.push(format!("{r}++")),
                    "dec" => parts.push(format!("{r}--")),
                    "ind" => parts.push(format!("{r} += rn{n}")),
                    _ => return out,
                }
            }
            out.push(parts.join(", "));
        }
        "clracc" => {
            for word in ["clr", "clrr"] {
                let regs: Vec<String> = ops
                    .iter()
                    .enumerate()
                    .filter(|(_, o)| *o == word)
                    .map(|(i, _)| format!("a{i}"))
                    .collect();
                if !regs.is_empty() && ops.iter().all(|o| o == word || o == "nomodify") {
                    out.push(format!("{word}({})", regs.join(", ")));
                }
            }
        }
        "load" => {
            if let [dst, src, count] = ops {
                out.push(format!("{dst} = load({}, {count})", operand_text(src)));
            }
        }
        "repeat" => {
            if let Some(count) = ops.first() {
                out.push(format!("rep({}) single", operand_text(count)));
            }
        }
        "loadce1" | "loadce2" | "loadce12" | "loadce2n1" => {
            let [mode, a, b, c, tbl] = ops else {
                return out;
            };
            let Some(tbl) = parse_int(tbl) else {
                return out;
            };
            let e = truth_expr(&[a.to_lowercase(), b.to_lowercase(), c.to_lowercase()], tbl);
            let m = mode.to_lowercase();
            let fixed = m == "static";
            let wrap = if fixed {
                e.clone()
            } else {
                format!("{m}({e})")
            };
            match mn {
                "loadce1" => out.push(format!("ce1 = {wrap}")),
                "loadce2" => out.push(format!("ce2 = {wrap}")),
                "loadce12" => {
                    out.push(format!("ce1 = {wrap}, ce2 = ce1"));
                    if fixed {
                        out.push(format!("ce1 = (ce2 = {e})"));
                    }
                }
                _ => {
                    out.push(format!("ce1 = {wrap}, ce2 = ~ce1"));
                    if fixed {
                        out.push(format!("ce2 = ~(ce1 = {e})"));
                    }
                }
            }
        }
        "clearbtr" => out.push("clr(btr)".to_string()),
        "bankxchg" => {
            let regs: Vec<String> = ops
                .iter()
                .map(|o| o.to_lowercase())
                .filter(|o| o != "none")
                .collect();
            out.push(format!("bankxchg({})", regs.join(", ")));
        }
        // The operand after the count is the loop end; the source form is a block.
        "bkrep" | "bkrepr" => {
            if let Some(count) = ops.first() {
                out.push(format!("rep({}) block", operand_text(count)));
            }
        }
        "sqr" | "sqru" | "sqrr" | "sqra" | "sqrau" | "sqrar" | "sqrra" => {
            let (Some(first), Some(last)) = (ops.first(), ops.last()) else {
                return out;
            };
            let u = if mn.ends_with('u') { "(unsigned)" } else { "" };
            let src = operand_text(last);
            let d = operand_text(first);
            match mn {
                "sqr" | "sqru" => out.push(format!("{d} = sqr({u}{src})")),
                "sqrr" => out.push(format!("{d} = round(sqr({src}))")),
                "sqra" | "sqrau" => {
                    if let [_, addend, _] = ops {
                        out.push(format!("{d} = {} + sqr({u}{src})", operand_text(addend)));
                    }
                    out.push(format!("{d} += sqr({u}{src})"));
                }
                _ => {
                    out.push(format!("round({d} += sqr({src}))"));
                    if let [_, addend, _] = ops {
                        out.push(format!(
                            "{d} = round({} + sqr({src}))",
                            operand_text(addend)
                        ));
                    }
                }
            }
        }
        _ => {}
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn first(line: &str, size: u8) -> String {
        to_algebraic(line, Some(size)).remove(0)
    }

    #[test]
    fn patterns() {
        assert_eq!(first("add a0,a0,a1", 24), "a0 += a1");
        assert_eq!(first("move a0l,4660", 48), "a0l = 4660");
        assert_eq!(first("move.48 *17664,a2l", 48), "*(17664) = a2l");
        assert_eq!(first("gotoc ge1,f,#0", 24), "if (ge1) goto f");
    }

    #[test]
    fn conditional_execution() {
        let texts = |line, size| -> Vec<String> { to_algebraic(line, Some(size)) };
        assert!(texts("inc a0l,a0l ifexe(ce1)", 24).contains(&"ifexe inc(a0l)".to_string()));
        assert!(texts("inc a0l,a0l ifexe(ce2)", 48).contains(&"ifexe(ce2) inc(a0l)".to_string()));
    }

    #[test]
    fn delay_slots() {
        assert_eq!(first("return,#2", 24), "return { nop || nop; nop || nop; }");
    }

    #[test]
    fn specials() {
        assert_eq!(
            first("changerg.24 r0,none,none,none,inc,none,none,none", 24),
            "r0++"
        );
        assert_eq!(
            first("clracc clr,nomodify,clr,nomodify,nomodify,nomodify", 24),
            "clr(a0, a2)"
        );
        assert_eq!(
            truth_expr(&["c1".into(), "v1".into(), "e1".into()], 0b1111_0000),
            "c1"
        );
        assert_eq!(
            truth_expr(&["c1".into(), "v1".into(), "e1".into()], 0b1000_0001),
            "(~c1&~v1&~e1)|(c1&v1&e1)"
        );
    }
}
