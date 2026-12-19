//! Encodings that the assembler accepts and the chip executes differently
//! from what the text says; see "Encodings to avoid" in
//! docs/src/content/docs/dev-guide/carmel-semantics.md.

use std::fmt;

use crate::expr::parse_int;
use crate::grammar::table::table;
use crate::grammar::{Encoder, NoSymbols};

/// A kind of unsafe encoding.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Rule {
    PointerMove,
    MoveSp,
    Push32Pair,
    AluPointer,
    HighAddress,
    ChangerOffset,
    Callabs48,
    MultiplyA4A5,
    AbsoluteInPlace,
    BranchEven,
    ImmediateOdd,
    RepeatEven,
    RepeatNext,
    DelaySlots,
}

impl Rule {
    /// The name that the `unsafe(...)` comment takes.
    pub fn name(self) -> &'static str {
        match self {
            Rule::PointerMove => "pointer-move",
            Rule::MoveSp => "move-sp",
            Rule::Push32Pair => "push32-pair",
            Rule::AluPointer => "alu-pointer",
            Rule::HighAddress => "high-address",
            Rule::ChangerOffset => "changer-offset",
            Rule::Callabs48 => "callabs-48",
            Rule::MultiplyA4A5 => "multiply-a4-a5",
            Rule::AbsoluteInPlace => "absolute-in-place",
            Rule::BranchEven => "branch-even",
            Rule::ImmediateOdd => "immediate-odd",
            Rule::RepeatEven => "repeat-even",
            Rule::RepeatNext => "repeat-next",
            Rule::DelaySlots => "delay-slots",
        }
    }

    /// What the chip does.
    pub fn effect(self) -> &'static str {
        match self {
            Rule::PointerMove => {
                "a 24-bit move from a pointer or index register leaves the pointer register \
                 unchanged; use the 48-bit form or changer"
            }
            Rule::MoveSp => "a move with sp reads another value; use changer, link, or leave",
            Rule::Push32Pair => {
                "push32 and pop32 of pointer registers work for one of r0 to r3 with one of r4 to r7 \
                 only"
            }
            Rule::AluPointer => "an ALU result does not arrive in a pointer register",
            Rule::HighAddress => "code downloaded to program addresses from 0x8000 does not run",
            Rule::ChangerOffset => {
                "the 24-bit changer with an offset holds one register and changes that register \
                 in place; use the 48-bit form"
            }
            Rule::Callabs48 => {
                "the 48-bit callabs calls through a0 for every accumulator, one word late; use \
                 the 24-bit form"
            }
            Rule::MultiplyA4A5 => {
                "a 48-bit multiply reads a half of a4 or a5 as the same half of a0 or a1"
            }
            Rule::AbsoluteInPlace => {
                "an operation from an absolute address to the same address leaves the word \
                 unchanged"
            }
            Rule::BranchEven => {
                "a conditional transfer that is not taken in the even half of a sequential pair \
                 corrupts accumulators in the following words; use the odd half or a pair with nop"
            }
            Rule::ImmediateOdd => {
                "a 24-bit move of an immediate to an accumulator half in the odd half of a \
                 parallel pair leaves the accumulator unchanged"
            }
            Rule::RepeatEven => {
                "repeat of the even half of a sequential pair skips the odd half of that pair"
            }
            Rule::RepeatNext => {
                "repeat in the even half of a sequential pair with an even or a register count \
                 skips the odd half of the next sequential pair"
            }
            Rule::DelaySlots => "a conditional branch with three or more delay slots misbehaves",
        }
    }
}

/// An unsafe encoding in assembly source.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Finding {
    pub line: usize,
    pub rule: Rule,
}

impl fmt::Display for Finding {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "line {}: unsafe encoding ({}): {}; see \"Encodings to avoid\" in \
             docs/src/content/docs/dev-guide/carmel-semantics.md",
            self.line,
            self.rule.name(),
            self.rule.effect()
        )
    }
}

/// What a program word holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    Long,
    Parallel,
    Sequential,
}

/// One instruction of a program word.  `tag` comes back with each finding.
pub(crate) struct Half<'a> {
    pub tag: usize,
    pub text: &'a str,
    pub size: u8,
}

/// Split at commas outside parentheses.
pub(crate) fn split_args(text: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut depth = 0;
    let mut start = 0;
    for (i, c) in text.char_indices() {
        match c {
            '(' => depth += 1,
            ')' => depth -= 1,
            ',' if depth == 0 => {
                out.push(text[start..i].trim());
                start = i + 1;
            }
            _ => {}
        }
    }
    out.push(text[start..].trim());
    out
}

/// The mnemonic without a size suffix, and the operands without `ifexe`.
/// `.insn` lines have no text to check.
fn parse(text: &str) -> Option<(&str, Vec<&str>)> {
    let text = text.trim();
    if text.starts_with(".insn") {
        return None;
    }
    let text = text.split(" ifexe").next().unwrap_or(text);
    let (mnemonic, rest) = text.split_once(char::is_whitespace).unwrap_or((text, ""));
    let mnemonic = mnemonic
        .strip_suffix(".24")
        .or(mnemonic.strip_suffix(".48"))
        .unwrap_or(mnemonic);
    let args = match rest.trim() {
        "" => Vec::new(),
        rest => split_args(rest),
    };
    Some((mnemonic, args))
}

/// Whether the 24-bit form of the line is the `changer` with one register
/// field for text that names two pointer registers.  The grammar merges
/// both names into the field, so the two orders of the registers
/// encode alike.
pub(crate) fn changer_merges(text: &str) -> bool {
    let Some(("changer", args)) = parse(text) else {
        return false;
    };
    let [to, from] = args[..] else {
        return false;
    };
    let Some((source, offset)) = from.split_at_checked(2) else {
        return false;
    };
    if pointer(to).is_none() || pointer(source).is_none() || to == source {
        return false;
    }
    let encoder = Encoder::new(&NoSymbols, None);
    let short = |to: &str, from: &str| {
        let line = format!("changer.24 {to},{from}{offset}");
        encoder.encode(&line).map(|c| c.value & !c.mask)
    };
    let (ours, swapped) = (short(to, source), short(source, to));
    ours.is_some() && ours == swapped
}

/// The number of pointer register `rN`.
fn pointer(operand: &str) -> Option<u8> {
    match operand.as_bytes() {
        [b'r', n @ b'0'..=b'7'] => Some(n - b'0'),
        _ => None,
    }
}

fn index(operand: &str) -> bool {
    matches!(operand.as_bytes(), [b'r', b'n', b'0'..=b'7'])
}

/// `aNl` or `aNh`, as the accumulator's number.
fn half(operand: &str) -> Option<u8> {
    match operand.as_bytes() {
        [b'a', n @ b'0'..=b'7', b'l' | b'h'] => Some(n - b'0'),
        _ => None,
    }
}

/// Whether the text starts with a register or another reserved name.
fn names_register(text: &str) -> bool {
    let text = text.trim_start_matches(['(', '-', '+', '~', ' ']);
    let end = text
        .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
        .unwrap_or(text.len());
    table().reserved.contains(&text[..end].to_lowercase())
}

fn immediate(operand: &str) -> bool {
    !operand.starts_with('*') && !operand.starts_with("(ext)") && !names_register(operand)
}

/// A memory operand at a fixed address.
fn absolute(operand: &str) -> bool {
    operand.strip_prefix('*').is_some_and(|rest| {
        !names_register(rest.strip_prefix("(long*)").unwrap_or(rest)) && !rest.is_empty()
    })
}

/// The families of `mpy`, `mac`, and `msu`, and `maa`, which share one
/// 48-bit encoding.
fn multiply(mnemonic: &str) -> bool {
    ["mpy", "mac", "msu", "maa"]
        .iter()
        .any(|m| mnemonic.starts_with(m))
}

fn alu(mnemonic: &str) -> bool {
    const NAMES: [&str; 35] = [
        "add",
        "addc",
        "addh",
        "addl",
        "sub",
        "sub-",
        "subb",
        "subh",
        "subl",
        "inc",
        "dec",
        "neg",
        "abs",
        "not",
        "and",
        "or",
        "xor",
        "shifta",
        "shiftl",
        "rol",
        "ror",
        "round",
        "lim",
        "exp",
        "extractz",
        "extracts",
        "insert",
        "min",
        "max",
        "minu",
        "maxu",
        "setbit",
        "clearbit",
        "changebit",
        "divsh",
    ];
    NAMES.contains(&mnemonic) || multiply(mnemonic)
}

const CONDITIONAL: [&str; 6] = ["gotoc", "gotocr", "callc", "callcr", "returnc", "breakc"];

/// Finds unsafe encodings in a run of program words.
#[derive(Default)]
pub(crate) struct Checker {
    /// A `repeat` awaiting its target: the tag, the rule that a sequential
    /// pair there breaks, and the number of words to go.
    repeat: Option<(usize, Rule, u8)>,
    pub findings: Vec<(usize, Rule)>,
}

impl Checker {
    /// Forget the words so far: the next word does not follow them.
    pub fn gap(&mut self) {
        self.repeat = None;
    }

    pub fn word(&mut self, addr: u32, kind: Kind, halves: &[Half]) {
        if let Some((tag, rule, words)) = self.repeat.take() {
            match words {
                1 if kind == Kind::Sequential => self.findings.push((tag, rule)),
                1 => {}
                _ => self.repeat = Some((tag, rule, words - 1)),
            }
        }
        for (i, h) in halves.iter().enumerate() {
            if addr >= 0x8000 {
                self.findings.push((h.tag, Rule::HighAddress));
            }
            let Some((mnemonic, args)) = parse(h.text) else {
                continue;
            };
            let odd = i == 1;
            let mut hit = |rule| self.findings.push((h.tag, rule));
            let first = args.first().copied().unwrap_or("");
            let moves = matches!(mnemonic, "move" | "moveu");
            if mnemonic == "move"
                && h.size == 24
                && let [to, from] = args[..]
            {
                if pointer(to).is_some() && (pointer(from).is_some() || index(from)) {
                    hit(Rule::PointerMove);
                }
                if kind == Kind::Parallel && odd && half(to).is_some() && immediate(from) {
                    hit(Rule::ImmediateOdd);
                }
            }
            if moves && args.contains(&"sp") {
                hit(Rule::MoveSp);
            }
            if matches!(mnemonic, "push32" | "pop32")
                && let [a, b] = args[..]
                && let (Some(a), Some(b)) = (pointer(a), pointer(b))
                && !(a < 4 && b >= 4)
            {
                hit(Rule::Push32Pair);
            }
            if alu(mnemonic) && pointer(first).is_some() {
                hit(Rule::AluPointer);
            }
            if alu(mnemonic)
                && let [to, from, _] = args[..]
                && to == from
                && absolute(to)
            {
                hit(Rule::AbsoluteInPlace);
            }
            if mnemonic == "callabs" && h.size == 48 && first.starts_with('a') {
                hit(Rule::Callabs48);
            }
            if multiply(mnemonic)
                && h.size == 48
                && args.iter().skip(1).any(|a| matches!(half(a), Some(4 | 5)))
            {
                hit(Rule::MultiplyA4A5);
            }
            if kind == Kind::Sequential && !odd && CONDITIONAL.contains(&mnemonic) {
                hit(Rule::BranchEven);
            }
            if matches!(mnemonic, "gotoc" | "gotocr")
                && args
                    .last()
                    .and_then(|a| a.strip_prefix('#'))
                    .and_then(parse_int)
                    .is_some_and(|slots| slots >= 3)
            {
                hit(Rule::DelaySlots);
            }
            if h.size == 24 && changer_merges(h.text) {
                hit(Rule::ChangerOffset);
            }
            if mnemonic == "repeat" {
                let count = parse_int(first);
                self.repeat = Some(if kind == Kind::Sequential && !odd {
                    // The odd half repeats.
                    match count {
                        Some(n) if n % 2 != 0 => continue,
                        _ => (h.tag, Rule::RepeatNext, 1),
                    }
                } else {
                    // A register count repeats the fourth word.
                    (h.tag, Rule::RepeatEven, if count.is_some() { 1 } else { 4 })
                });
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::Rule::*;
    use super::*;
    use crate::source::{AsmError, assemble, assemble_unchecked, disassemble, layout};
    use crate::{Symbols, layout_unchecked};

    fn found(source: &str) -> Vec<Finding> {
        match layout(source) {
            Ok(_) => Vec::new(),
            Err(AsmError::Unsafe(findings)) => findings,
            Err(other) => panic!("{other}"),
        }
    }

    /// The rules that code at 0x1000 breaks.
    fn rules(body: &str) -> Vec<Rule> {
        found(&format!("\t.pram\n\t.org 0x1000\n{body}\n"))
            .iter()
            .map(|f| f.rule)
            .collect()
    }

    fn safe(bodies: &[&str]) {
        for body in bodies {
            assert_eq!(rules(body), [], "{body}");
        }
    }

    fn breaks(rule: Rule, bodies: &[&str]) {
        for body in bodies {
            assert_eq!(rules(body), [rule], "{body}");
        }
    }

    #[test]
    fn pointer_registers() {
        breaks(PointerMove, &["move r1,r0 || nop", "nop || move r1,rn0"]);
        breaks(MoveSp, &["move a0l,sp || nop", "move.48 a0l,sp"]);
        breaks(AluPointer, &["add r1,r1,5", "mpyss r1,a0l,a1l"]);
        safe(&[
            "move.48 r1,r0",
            "changer r1,r0 || nop",
            "move rn1,r0 || nop",
            "changer r1,sp || nop",
            "add rn1,rn1,5",
            "move r1,5 || nop",
        ]);
    }

    #[test]
    fn push32_pairs() {
        breaks(Push32Pair, &["push32 r4,r0", "pop32 r4,r0"]);
        safe(&[
            "push32 r0,r5 || nop",
            "pop32 r3,r6 || nop",
            "push32 rn0,rn4 || nop",
        ]);
    }

    #[test]
    fn program_addresses() {
        let at = |org: u32, line: &str| found(&format!("\t.pram\n\t.org 0x{org:x}\n\t{line}\n"));
        let high = |line| Finding {
            line,
            rule: HighAddress,
        };
        assert_eq!(at(0x7ffe, "nop || nop"), []);
        assert_eq!(at(0x7ffe, "nop || nop\n\tnop || nop"), [high(4)]);
        assert_eq!(at(0x8000, ".word 1"), [high(3)]);
        assert_eq!(at(0xe80000, ".cliw 0x000000000000"), []);
        assert_eq!(found("\t.dram\n\t.org 0x8000\n\t.word 1\n"), []);
    }

    #[test]
    fn changer_with_one_register_field() {
        breaks(
            ChangerOffset,
            &["changer.24 r1,r0+15 || nop", "nop || changer.24 r0,r1+3"],
        );
        safe(&[
            // Without a size, the form with both registers.
            "changer r1,r0+15",
            "changer.48 r1,r0+15",
            "changer r1,r1+15 || nop",
            "changer r1,r0+1 || nop",
            "changer r1,r0+rn0 || nop",
        ]);
    }

    #[test]
    fn long_forms() {
        breaks(Callabs48, &["callabs.48 a2,#0"]);
        breaks(
            MultiplyA4A5,
            &["mpyuu a0,a4l,a5l", "macss a0,a1l,a5h", "msuss a0,a4h,*r0"],
        );
        breaks(
            AbsoluteInPlace,
            &[
                "or *0x4000,*0x4000,a1l",
                "\t.equ flags, 0x4000\nadd *flags,*flags,a1l",
            ],
        );
        safe(&[
            "callabs a2,#0 || nop",
            "callabs *(long*)0x4000,#0",
            "mpyss.48 a0,a1l,a2l",
            "mpyss a4,a0l,a1l || nop",
            "add.48 a0,a4l,a1l",
            "or *(r0+3),*(r0+3),a1l",
            "or a0l,*0x4000,a1l",
        ]);
    }

    #[test]
    fn conditional_transfers() {
        breaks(
            BranchEven,
            &[
                "gotoc eq1,0x1010,#0\nnop",
                "callc eq1,0x1010,#0\nnop",
                "returnc eq1,#0\nnop",
            ],
        );
        breaks(DelaySlots, &["gotoc eq1,0x1010,#3"]);
        safe(&[
            "nop\ngotoc eq1,0x1010,#0",
            "gotoc eq1,0x1010,#0 || nop",
            "goto 0x1010,#0\nnop",
            "gotoc eq1,0x1010,#2 || nop",
            "goto 0x1010,#3 || nop",
        ]);
    }

    #[test]
    fn immediate_in_the_odd_half() {
        breaks(
            ImmediateOdd,
            &["nop || move a0l,5", "\t.equ five, 5\nnop || move a2h,five"],
        );
        safe(&[
            "move a0l,5 || nop",
            "nop\nmove a0l,5",
            "nop || move a0l,a1h",
            "nop || move a0l,*r0",
        ]);
    }

    #[test]
    fn repeat_beside_a_sequential_pair() {
        let nops = "nop || nop\n".repeat(3);
        breaks(
            RepeatEven,
            &[
                "repeat 5 || nop\nnop\nnop",
                "nop\nrepeat 5\nnop\nnop",
                // A register count repeats the fourth word.
                &format!("repeat r4 || nop\n{nops}nop\nnop"),
            ],
        );
        breaks(
            RepeatNext,
            &["repeat 4\nnop\nnop\nnop", "repeat r4\nnop\nnop\nnop"],
        );
        safe(&[
            "repeat 5 || nop\nnop || nop\nnop\nnop",
            "repeat 5 || nop\nmove a0l,4660",
            &format!("repeat r4 || nop\nnop\nnop\n{nops}"),
            "repeat 3\nnop\nnop\nnop",
            "repeat 4\nnop\nnop || nop",
            "repeat 5 || nop\n\t.org 0x1100\nnop\nnop",
        ]);
    }

    #[test]
    fn a_comment_allows_a_line() {
        safe(&[
            "move r1,r0 || nop // unsafe",
            "move r1,r0 || nop // unsafe(pointer-move): r1 = r0",
            "move r1,r0 || move a0l,5 // unsafe(immediate-odd, pointer-move)",
            "gotoc eq1,0x1010,#0 // unsafe\nnop",
        ]);
        breaks(
            PointerMove,
            &[
                "move r1,r0 || nop // unsafe(move-sp)",
                "move r1,r0 || nop // not unsafe",
                "move r1,r0 || nop // unsafely",
                "nop || nop // unsafe\nmove r1,r0 || nop",
            ],
        );
        assert_eq!(
            rules("move r1,r0 || move a0l,5 // unsafe(immediate-odd)"),
            [PointerMove]
        );
    }

    #[test]
    fn findings_name_each_line() {
        let source = "\t.pram\n\t.org 0x1000\n\tmove r1,r0 || nop\n\tnop || nop\n\tadd r1,r1,5\n";
        let message = layout(source).unwrap_err().to_string();
        let lines: Vec<&str> = message.lines().collect();
        assert!(
            lines[0].starts_with("line 3: unsafe encoding (pointer-move): "),
            "{message}"
        );
        assert!(
            lines[1].starts_with("line 5: unsafe encoding (alu-pointer): "),
            "{message}"
        );
        assert!(layout_unchecked(source).is_ok());
    }

    #[test]
    fn disassembly_marks_unsafe_lines() {
        let source = "\t.pram\n\t.org 0x1000\n\tmove r1,r0 || nop\n\trepeat 5 || nop\n\tnop\n\tnop\n\
                      \t.trailer 1, 2\n\t.dram\n\t.org 0x78\n\t.word 0\n";
        let (pram, dram) = assemble_unchecked(source).unwrap();
        let text = disassemble(&pram, &dram, &mut Symbols::default()).unwrap();
        assert!(
            text.contains("\tmove r1,r0 || nop\t// unsafe(pointer-move): r1 = r0 || nop\n"),
            "{text}"
        );
        assert!(
            text.contains("\trepeat 5 || nop\t// unsafe(repeat-even): "),
            "{text}"
        );
        assert_eq!(assemble(&text).unwrap(), (pram, dram));
    }
}
