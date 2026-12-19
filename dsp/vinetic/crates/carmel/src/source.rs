//! Assembly source: disassemble download images into it, assemble it back.

use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::sync::LazyLock;

use regex::Regex;
use thiserror::Error;

pub use crate::blob::Segment;
use crate::blob::{self, Memory};
use crate::check::{Checker, Finding, Half, Kind, Rule, split_args};
use crate::expr::{self, ExprError, parse_int};
use crate::isa::{self, Decoder, Encoded, Word};
use crate::symbols::Symbols;

pub const CLIW_BASE: u32 = 0xE8_0000;
const WORDS_PER_LINE: usize = 8;
/// Data ranges of the download that hold two-word code pointers: the
/// command tables, a table of the signaling module, the direct hooks, and
/// the coder tables.  A symbol file adds ranges with `pointers` lines.
pub const POINTER_TABLES: [Range<u32>; 4] =
    [0x78..0x19A, 0x1A2..0x1BA, 0x1C2..0x252, 0x4315..0x439D];
/// The first program address behind the vector table.
pub const VECTORS_END: u32 = 0xCA;
/// How many instructions after the load of a code pointer's low word the
/// instruction for the high word may follow.
const POINTER_WINDOW: usize = 6;

/// Choices for [`lines`].
#[derive(Debug, Clone, Copy, Default)]
pub struct Options {
    /// Write the size suffix on every instruction that names a label, so
    /// that the instruction keeps its size when the label moves.
    pub pin_sizes: bool,
}

/// The address that a source line describes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Place {
    Program(u32),
    Data(u32),
}

/// A line of disassembled source.  A label line has the place of the
/// instruction that follows; directives such as `.org` have no place.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Line {
    pub place: Option<Place>,
    pub text: String,
}

/// The line with its comment: the rules that the instructions break, as the
/// assembler takes them, and the note.
fn with_note(text: String, note: Option<String>, rules: &[Rule]) -> String {
    let note = note.filter(|note| *note != text);
    if rules.is_empty() {
        return match note {
            Some(note) => format!("{text}\t// {note}"),
            None => text,
        };
    }
    let names: Vec<&str> = rules.iter().map(|r| r.name()).collect();
    let marker = format!("unsafe({})", names.join(","));
    match note {
        Some(note) => format!("{text}\t// {marker}: {note}"),
        None => format!("{text}\t// {marker}"),
    }
}

struct Insn {
    addr: u32,
    text: String,
    note: Option<String>,
    code: Encoded,
    /// The unsafe encodings that the instruction is.
    rules: Vec<Rule>,
}

/// The instructions of one program word, and whether they are a parallel
/// pair.
fn word_insns(dec: &mut Decoder, word: Word, addr: u32, syms: &mut Symbols) -> (Vec<Insn>, bool) {
    let mut insn = |value: u64, size: u8, addr: u32, right: bool| {
        let (text, note) = dec.decode(value, size, i64::from(addr), syms, right);
        Insn {
            addr,
            text,
            note,
            code: Encoded { size, value },
            rules: Vec::new(),
        }
    };
    match word {
        Word::Long(x) => (vec![insn(x, 48, addr, false)], false),
        Word::Pair { x, y, sequential } => (
            vec![insn(x, 24, addr, false), insn(y, 24, addr + 1, !sequential)],
            !sequential,
        ),
    }
}

/// Source lines for one program word, as `(address, text)`.
fn insn_lines(insns: Vec<Insn>, parallel: bool) -> Vec<(u32, String)> {
    if !parallel {
        return insns
            .into_iter()
            .map(|i| (i.addr, with_note(i.text, i.note, &i.rules)))
            .collect();
    }
    let addr = insns[0].addr;
    let text = insns
        .iter()
        .map(|i| i.text.as_str())
        .collect::<Vec<_>>()
        .join(" || ");
    let notes = insns.iter().any(|i| i.note.is_some()).then(|| {
        insns
            .iter()
            .map(|i| i.note.as_deref().unwrap_or(&i.text))
            .collect::<Vec<_>>()
            .join(" || ")
    });
    let mut rules: Vec<Rule> = insns.iter().flat_map(|i| i.rules.clone()).collect();
    rules.sort();
    rules.dedup();
    vec![(addr, with_note(text, notes, &rules))]
}

/// Record on each instruction the unsafe encodings that the assembler would
/// find, for the words of one segment as `(address, instructions, parallel)`.
fn mark_unsafe(words: &mut [(u32, Vec<Insn>, bool)]) {
    let mut checker = Checker::default();
    for (w, (addr, insns, parallel)) in words.iter().enumerate() {
        let kind = match (insns.len(), parallel) {
            (1, _) => Kind::Long,
            (_, true) => Kind::Parallel,
            (_, false) => Kind::Sequential,
        };
        let halves: Vec<Half> = insns
            .iter()
            .enumerate()
            .map(|(i, insn)| Half {
                tag: 2 * w + i,
                text: &insn.text,
                size: insn.code.size,
            })
            .collect();
        checker.word(*addr, kind, &halves);
    }
    for (tag, rule) in checker.findings {
        let rules = &mut words[tag / 2].1[tag % 2].rules;
        if !rules.contains(&rule) {
            rules.push(rule);
        }
    }
}

fn program_words(words: &[u16]) -> impl Iterator<Item = (usize, [u16; 3])> + '_ {
    words
        .as_chunks::<3>()
        .0
        .iter()
        .enumerate()
        .map(|(i, w)| (3 * i, *w))
}

/// The span and the value of an operand that is a bare number.
fn immediate(text: &str) -> Option<(Range<usize>, u32)> {
    static IMMEDIATE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r",(0x[0-9a-f]+|[0-9]+)(?:,| |$)").unwrap());
    let m = IMMEDIATE.captures(text)?.get(1)?;
    Some((m.range(), u32::try_from(parse_int(m.as_str())?).ok()?))
}

/// The instructions that load a code pointer by the two-instruction
/// pattern, as indexes into `texts`.
///
/// A code pointer has 32 bits.  Code loads the low word with `moveu
/// aN,ADDRESS`, `move aNl,ADDRESS`, or `move aN,ADDRESS`, and the high word
/// with `addh aN,0` or `move.48 aNh,0` a few instructions later; `move.48
/// aNh,0` may also come right before `move aNl,ADDRESS`.  Either
/// instruction for the high word is of no use behind a load of a number:
/// `moveu` clears the high word, and `move.48` is the long form of an
/// instruction that has a short one.
fn pointer_loads(texts: &[&str]) -> Vec<usize> {
    static LOAD: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^(moveu|move)(?:\.\d+)? (a\d)(l?),(?:0x[0-9a-f]+|[0-9]+)(?: ifexe\(\w+\))?$")
            .unwrap()
    });
    static HIGH: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^(?:addh (a\d),0|move\.48 (a\d)h,0)(?: ifexe\(\w+\))?$").unwrap()
    });
    let load = |i: usize| LOAD.captures(texts[i]);
    let high = |i: usize, reg: &str| {
        HIGH.captures(texts[i])
            .is_some_and(|m| m.get(1).or(m.get(2)).is_some_and(|r| r.as_str() == reg))
    };
    let mut out = Vec::new();
    for i in 0..texts.len() {
        let Some(m) = load(i) else {
            continue;
        };
        let reg = &m[2];
        let after = (i + 1..texts.len().min(i + 1 + POINTER_WINDOW))
            .take_while(|&j| !load(j).is_some_and(|other| &other[2] == reg))
            .any(|j| high(j, reg));
        let before = &m[3] == "l" && i > 0 && texts[i - 1] == format!("move.48 {reg}h,0");
        if after || before {
            out.push(i);
        }
    }
    out
}

/// The mnemonic with the size suffix.
fn pin(text: &str, size: u8) -> String {
    let (mnemonic, rest) = text.split_at(text.find(' ').unwrap_or(text.len()));
    if mnemonic.contains('.') {
        text.to_string()
    } else {
        format!("{mnemonic}.{size}{rest}")
    }
}

/// Source text for the PRAM and DRAM image bytes.
pub fn disassemble(
    pram: &[u8],
    dram: &[u8],
    syms: &mut Symbols,
) -> Result<String, blob::Truncated> {
    let lines = lines(pram, dram, syms, &Options::default())?;
    Ok(lines.into_iter().map(|l| l.text + "\n").collect())
}

/// The source lines for the PRAM and DRAM image bytes, each with the
/// address that the line describes.
pub fn lines(
    pram: &[u8],
    dram: &[u8],
    syms: &mut Symbols,
    options: &Options,
) -> Result<Vec<Line>, blob::Truncated> {
    let mut psegs = blob::segments(&blob::read_records(pram)?, Memory::Pram);
    let mut dsegs = blob::segments(&blob::read_records(dram)?, Memory::Dram);
    let mut trailer = Vec::new();
    if let Some(last) = psegs.last_mut() {
        let tail = last.words.split_off(last.words.len().saturating_sub(3));
        trailer = tail[..tail.len().saturating_sub(1)].to_vec();
    }
    if let Some(last) = dsegs.last_mut() {
        last.words.pop();
    }

    let tables: Vec<Range<u32>> = POINTER_TABLES
        .iter()
        .chain(syms.pointer_tables())
        .cloned()
        .collect();
    // The target of the table entry at a data address.  An entry whose high
    // word does not fit a program address stays two numbers.
    let entry = |seg: &Segment, i: usize| {
        let a = seg.addr + i as u32;
        let inside = tables
            .iter()
            .any(|t| t.contains(&a) && (a - t.start).is_multiple_of(2) && a + 1 < t.end);
        match seg.words.get(i..i + 2) {
            Some(&[low, high]) if inside && high <= 0xFF => {
                Some(i64::from(high) << 16 | i64::from(low))
            }
            _ => None,
        }
    };
    for seg in &dsegs {
        for i in 0..seg.words.len() {
            if let Some(target) = entry(seg, i) {
                syms.name(target, true);
            }
        }
    }

    let mut dec = Decoder::new();
    for seg in &psegs {
        if seg.addr == CLIW_BASE {
            dec.load_cliw(&seg.words);
        }
    }

    // Names depend on whether any reference is a call, so decode twice.
    // The first walk also finds the instructions that hold a code pointer:
    // address of the instruction to the pointer.
    let mut pointers: HashMap<u32, u32> = HashMap::new();
    for seg in psegs.iter().filter(|seg| seg.addr < CLIW_BASE) {
        // A pointer names an instruction of the downloaded code that can
        // take a label: not the odd half of a parallel pair.
        let mut starts = HashSet::new();
        let mut insns = Vec::new();
        for (i, w) in program_words(&seg.words) {
            let addr = seg.addr + Memory::Pram.step(i);
            let (word, parallel) = word_insns(&mut dec, Word::unpack(w), addr, syms);
            starts.extend(
                word.iter()
                    .take(if parallel { 1 } else { 2 })
                    .map(|i| i.addr),
            );
            insns.extend(word);
        }
        if seg.addr != 0 {
            continue;
        }
        let texts: Vec<&str> = insns.iter().map(|i| i.text.as_str()).collect();
        let by_pattern: HashSet<usize> = pointer_loads(&texts).into_iter().collect();
        for (i, insn) in insns.iter().enumerate() {
            let listed = syms.pointer_at(i64::from(insn.addr));
            if !listed.unwrap_or(by_pattern.contains(&i)) {
                continue;
            }
            if let Some((_, value)) = immediate(&insn.text)
                && value >= VECTORS_END
                && starts.contains(&value)
            {
                pointers.insert(insn.addr, value);
                syms.name(i64::from(value), true);
            }
        }
    }

    let mut code = Vec::new();
    for seg in &psegs {
        let mut lines = Vec::new();
        let mut words = Vec::new();
        for (i, w) in program_words(&seg.words) {
            let a = seg.addr + Memory::Pram.step(i);
            if seg.addr >= CLIW_BASE {
                let mut text = format!(".cliw 0x{:04x}{:04x}{:04x}", w[0], w[1], w[2]);
                if i % 6 == 3 && seg.addr == CLIW_BASE {
                    let def = dec.cliw_text(i / 6).unwrap_or_else(|| "?".to_string());
                    text = with_note(text, Some(format!("0x{:02x}: {def}", i / 6)), &[]);
                }
                lines.push((a, text));
                continue;
            }
            let (mut insns, parallel) = word_insns(&mut dec, Word::unpack(w), a, syms);
            for insn in &mut insns {
                let at = i64::from(insn.addr);
                let encodes =
                    |text: &str, syms: &Symbols| isa::encode(text, at, syms) == Some(insn.code);
                let pointer = pointers.get(&insn.addr).and_then(|&value| {
                    let (span, _) = immediate(&insn.text)?;
                    let mut text = insn.text.clone();
                    text.replace_range(span, &syms.name(i64::from(value), true));
                    encodes(&text, syms).then_some(text)
                });
                let named = pointer.is_some() || isa::is_relative(&insn.text);
                if let Some(text) = pointer {
                    insn.text = text;
                }
                if options.pin_sizes && named {
                    let text = pin(&insn.text, insn.code.size);
                    if encodes(&text, syms) {
                        insn.text = text;
                    }
                }
            }
            words.push((a, insns, parallel));
        }
        mark_unsafe(&mut words);
        for (_, insns, parallel) in words {
            lines.extend(insn_lines(insns, parallel));
        }
        code.push((seg.addr, lines));
    }

    let labeled: HashSet<u32> = code
        .iter()
        .flat_map(|(_, lines)| lines.iter().map(|(a, _)| *a))
        .collect();
    let mut out = Vec::new();
    let mut put = |place: Option<Place>, text: String| out.push(Line { place, text });
    put(None, "\t.pram".to_string());
    for (addr, name) in syms.named() {
        if !u32::try_from(addr).is_ok_and(|a| labeled.contains(&a)) {
            put(None, format!("\t.equ {name}, 0x{addr:04x}"));
        }
    }
    for (addr, name) in syms.data_names() {
        put(None, format!("\t.equ {name}, 0x{addr:04x}"));
    }
    for (addr, lines) in code {
        put(None, format!("\n\t.org 0x{addr:06x}"));
        for (a, text) in lines {
            let place = Some(Place::Program(a));
            if syms.is_labeled(i64::from(a)) {
                put(place, format!("{}:", syms.name(i64::from(a), false)));
            }
            put(place, format!("\t{text}"));
        }
    }
    let row = |words: &[u16]| {
        words
            .iter()
            .map(|w| format!("0x{w:04x}"))
            .collect::<Vec<_>>()
            .join(", ")
    };
    put(None, format!("\t.trailer {}", row(&trailer)));

    put(None, "\n\t.dram".to_string());
    for seg in &dsegs {
        put(None, format!("\n\t.org 0x{:04x}", seg.addr));
        let words = &seg.words;
        let mut i = 0;
        while i < words.len() {
            let a = seg.addr + i as u32;
            let place = Some(Place::Data(a));
            if let Some(target) = entry(seg, i) {
                put(
                    place,
                    format!("\t.ptr {}\t// {a:04x}", syms.name(target, false)),
                );
                i += 2;
                continue;
            }
            // A row ends where a pointer starts.
            let n = (1..WORDS_PER_LINE.min(words.len() - i))
                .find(|&n| entry(seg, i + n).is_some())
                .unwrap_or(WORDS_PER_LINE.min(words.len() - i));
            put(
                place,
                format!("\t.word {}\t// {a:04x}", row(&words[i..i + n])),
            );
            i += n;
        }
    }
    Ok(out)
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum AsmError {
    #[error("line {line}: {message}")]
    Line { line: usize, message: String },
    #[error("instruction sizes depend on label addresses near {0}; add a .24 or .48 suffix")]
    Unstable(String),
    #[error("the source has no {0} segment")]
    Empty(&'static str),
    #[error("{}", .0.iter().map(Finding::to_string).collect::<Vec<_>>().join("\n"))]
    Unsafe(Vec<Finding>),
}

fn err<T>(line: usize, message: impl Into<String>) -> Result<T, AsmError> {
    Err(AsmError::Line {
        line,
        message: message.into(),
    })
}

/// The segments that assembly source describes, before the image format
/// adds the trailer and the checksums.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Layout {
    /// Program memory: three 16-bit words for every two addresses.
    pub pram: Vec<Segment>,
    pub dram: Vec<Segment>,
    /// The words of `.trailer`, which the PRAM image carries before its
    /// checksum.
    pub trailer: Vec<u16>,
    /// Labels and `.equ` names.
    pub symbols: HashMap<String, i64>,
}

impl Layout {
    /// The PRAM and DRAM download images.
    pub fn images(&self) -> Result<(Vec<u8>, Vec<u8>), AsmError> {
        let image =
            |segs: &[Segment], memory: Memory, tail: &[u16], crc: fn(&[Segment]) -> u16, name| {
                let mut segs = segs.to_vec();
                let last = segs.last_mut().ok_or(AsmError::Empty(name))?;
                last.words.extend(tail);
                last.words.push(0);
                let mut records = blob::split_records(&segs, memory);
                let sum = crc(&records);
                if let Some(word) = records.last_mut().and_then(|r| r.words.last_mut()) {
                    *word = sum;
                }
                Ok(blob::write_records(&records))
            };
        Ok((
            image(
                &self.pram,
                Memory::Pram,
                &self.trailer,
                blob::pram_crc,
                ".pram",
            )?,
            image(&self.dram, Memory::Dram, &[], blob::dram_crc, ".dram")?,
        ))
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Section {
    Pram,
    Dram,
}

struct Assembler {
    syms: Symbols,
    out: Layout,
    section: Option<Section>,
    addr: i64,
    /// Whether the label addresses are final.  Until then, the walks only
    /// size the instructions and let errors that depend on sizes and
    /// addresses pass.
    strict: bool,
    checker: Checker,
}

impl Assembler {
    fn segment(&mut self, line: usize) -> Result<&mut Vec<u16>, AsmError> {
        let segs = match self.section {
            Some(Section::Pram) => &mut self.out.pram,
            Some(Section::Dram) => &mut self.out.dram,
            None => return err(line, "a .pram or .dram line must come first"),
        };
        match segs.last_mut() {
            Some(seg) => Ok(&mut seg.words),
            None => err(line, "an .org line must come first"),
        }
    }

    fn insn(&self, text: &str, line: usize, at: i64) -> Result<isa::Encoded, AsmError> {
        match isa::encode(text, at, &self.syms) {
            Some(insn) => Ok(insn),
            None if self.strict => err(line, format!("cannot encode '{text}'")),
            None => Ok(isa::Encoded { size: 24, value: 0 }),
        }
    }

    /// Value of a directive's expression; an unknown symbol is 0 until the
    /// strict walk.
    fn value(&self, text: &str, line: usize) -> Result<i64, AsmError> {
        let result = expr::eval(text, &mut |name| match self.syms.addr(name) {
            Some(v) => Ok(v),
            None if self.strict => Err(ExprError::Unknown(name.to_string())),
            None => Ok(0),
        });
        result.or_else(|e| err(line, format!("{e} in '{text}'")))
    }

    fn number(text: &str, line: usize) -> Result<i64, AsmError> {
        parse_int(text).ok_or_else(|| AsmError::Line {
            line,
            message: format!("'{text}' is not a number"),
        })
    }

    fn word(value: i64, line: usize) -> Result<u16, AsmError> {
        if !(-0x8000..=0xFFFF).contains(&value) {
            return err(line, format!("{value:#x} does not fit 16 bits"));
        }
        Ok(value as u16)
    }

    fn check(&mut self, addr: i64, kind: Kind, halves: &[Half]) {
        if self.strict {
            self.checker.word(addr as u32, kind, halves);
        }
    }

    /// Record a data directive among the program addresses that do not run
    /// downloaded code.
    fn data_in_program(&mut self, line: usize) {
        if self.section == Some(Section::Pram) && self.addr >= 0x8000 {
            self.checker.findings.push((line, Rule::HighAddress));
        }
    }

    /// Walk the source.  Labels get addresses as a side effect, so a first
    /// walk sizes the instructions.
    fn walk(&mut self, lines: &[(usize, &str)]) -> Result<(), AsmError> {
        self.out = Layout::default();
        self.section = None;
        self.addr = 0;
        self.checker = Checker::default();
        // (line number, text, value) of X awaiting a sequential Y
        let mut pending: Option<(usize, &str, u64)> = None;
        let half = |tag, text, insn: isa::Encoded| Half {
            tag,
            text,
            size: insn.size,
        };
        for &(lineno, line) in lines {
            if let Some(name) = line.strip_suffix(':') {
                self.syms.define(name, self.addr);
                continue;
            }
            if let Some(rest) = line.strip_prefix(".equ") {
                let [name, value] = split_args(rest)[..] else {
                    return err(lineno, "expected '.equ name, value'");
                };
                let value = Self::number(value, lineno)?;
                self.syms.define(name, value);
                continue;
            }
            if self.section == Some(Section::Pram) && !line.starts_with('.')
                || line.starts_with(".insn")
            {
                let parts: Vec<&str> = line.split("||").map(str::trim).collect();
                if let [left, right] = parts[..] {
                    let (x, y) = (
                        self.insn(left, lineno, self.addr)?,
                        self.insn(right, lineno, self.addr + 1)?,
                    );
                    if self.strict && (pending.is_some() || x.size != 24 || y.size != 24) {
                        return err(
                            lineno,
                            "a pair needs two 24-bit instructions at an even address",
                        );
                    }
                    if self.strict && isa::is_relative(right) && !isa::is_right(right) {
                        return err(
                            lineno,
                            "the odd half of a pair needs the branch form that ends in 'r'",
                        );
                    }
                    let word = Word::Pair {
                        x: x.value,
                        y: y.value,
                        sequential: false,
                    };
                    self.segment(lineno)?.extend(word.pack());
                    let halves = [half(lineno, left, x), half(lineno, right, y)];
                    self.check(self.addr, Kind::Parallel, &halves);
                    self.addr += 2;
                    continue;
                }
                let insn = self.insn(line, lineno, self.addr)?;
                if insn.size == 24 {
                    if let Some((first, text, x)) = pending.take() {
                        let word = Word::Pair {
                            x,
                            y: insn.value,
                            sequential: true,
                        };
                        self.segment(lineno)?.extend(word.pack());
                        let even = isa::Encoded { size: 24, value: x };
                        let halves = [half(first, text, even), half(lineno, line, insn)];
                        self.check(self.addr - 1, Kind::Sequential, &halves);
                    } else {
                        pending = Some((lineno, line, insn.value));
                    }
                    self.addr += 1;
                    continue;
                }
                if pending.is_none() || !self.strict {
                    self.addr += i64::from(pending.take().is_some());
                    self.segment(lineno)?.extend(Word::Long(insn.value).pack());
                    self.check(self.addr, Kind::Long, &[half(lineno, line, insn)]);
                    self.addr += 2;
                    continue;
                }
            }
            self.checker.gap();
            if let Some((first, _, _)) = pending.take() {
                if self.strict {
                    return err(
                        first,
                        "a 24-bit instruction needs a partner; write '|| nop' for a filler",
                    );
                }
                self.addr += 1;
            }
            let (directive, rest) = line.split_once(char::is_whitespace).unwrap_or((line, ""));
            let rest = rest.trim();
            match directive {
                ".pram" => self.section = Some(Section::Pram),
                ".dram" => self.section = Some(Section::Dram),
                ".org" => {
                    self.addr = Self::number(rest, lineno)?;
                    let Ok(addr) = u32::try_from(self.addr) else {
                        return err(lineno, "the address is out of range");
                    };
                    let segs = match self.section {
                        Some(Section::Pram) => &mut self.out.pram,
                        Some(Section::Dram) => &mut self.out.dram,
                        None => return err(lineno, "a .pram or .dram line must come first"),
                    };
                    segs.push(Segment {
                        addr,
                        words: Vec::new(),
                    });
                }
                ".trailer" => {
                    self.out.trailer = split_args(rest)
                        .into_iter()
                        .map(|t| Self::word(Self::number(t, lineno)?, lineno))
                        .collect::<Result<_, _>>()?;
                }
                ".word" => {
                    let words: Vec<u16> = split_args(rest)
                        .into_iter()
                        .map(|t| Self::word(self.value(t, lineno)?, lineno))
                        .collect::<Result<_, _>>()?;
                    self.data_in_program(lineno);
                    self.addr += words.len() as i64;
                    self.segment(lineno)?.extend(words);
                }
                ".ptr" => {
                    let target = match self.syms.addr(rest) {
                        Some(target) => target,
                        None if self.strict => {
                            return err(lineno, format!("unknown symbol in '{line}'"));
                        }
                        None => 0,
                    };
                    self.data_in_program(lineno);
                    self.segment(lineno)?
                        .extend([target as u16, (target >> 16) as u16]);
                    self.addr += 2;
                }
                ".cliw" => {
                    let v = Self::number(rest, lineno)?;
                    self.segment(lineno)?
                        .extend([(v >> 32) as u16, (v >> 16) as u16, v as u16]);
                    self.addr += 2;
                }
                _ => return err(lineno, format!("unexpected '{line}'")),
            }
        }
        if let Some((first, _, _)) = pending
            && self.strict
        {
            return err(
                first,
                "a 24-bit instruction needs a partner; write '|| nop' for a filler",
            );
        }
        Ok(())
    }
}

/// Sizing walks before the source counts as unstable.
const MAX_WALKS: usize = 64;

/// The rules that a comment allows the line to break: `unsafe` for every
/// rule, or `unsafe(name,...)`, at the start of the comment.
fn allowed(comment: &str) -> Option<Vec<&str>> {
    let rest = comment.trim_start().strip_prefix("unsafe")?;
    let (names, rest) = match rest.strip_prefix('(') {
        Some(list) => {
            let (names, rest) = list.split_once(')')?;
            (names.split(',').map(str::trim).collect(), rest)
        }
        None => (Vec::new(), rest),
    };
    (rest.is_empty() || rest.starts_with([':', ' ', '\t'])).then_some(names)
}

/// Assemble source text into segments.  [`Layout::images`] turns the
/// segments into download images.
///
/// An encoding that the chip executes differently from its text is an
/// error; see "Encodings to avoid" in
/// docs/src/content/docs/dev-guide/carmel-semantics.md.  A comment that
/// starts with `unsafe` or `unsafe(rule,...)` allows the line's encodings.
pub fn layout(text: &str) -> Result<Layout, AsmError> {
    assemble_lines(text, true)
}

/// [`layout`] without the check for unsafe encodings.
pub fn layout_unchecked(text: &str) -> Result<Layout, AsmError> {
    assemble_lines(text, false)
}

fn assemble_lines(text: &str, checked: bool) -> Result<Layout, AsmError> {
    let split = |line| match str::split_once(line, "//") {
        Some((code, comment)) => (code.trim(), allowed(comment)),
        None => (line.trim(), None),
    };
    let mut allows = HashMap::new();
    let mut lines = Vec::new();
    for (i, line) in text.lines().enumerate() {
        let (code, allow) = split(line);
        if !code.is_empty() {
            lines.push((i + 1, code));
            allows.extend(allow.map(|names| (i + 1, names)));
        }
    }
    let mut asm = Assembler {
        syms: Symbols::default(),
        out: Layout::default(),
        section: None,
        addr: 0,
        strict: false,
        checker: Checker::default(),
    };
    // An instruction's size depends on the distance to its target, and the
    // label addresses depend on the sizes, so walk until the addresses stay.
    let mut before = HashMap::new();
    for walks in 0.. {
        asm.walk(&lines)?;
        if asm.strict {
            break;
        }
        asm.strict = *asm.syms.definitions() == before || walks == MAX_WALKS;
        before.clone_from(asm.syms.definitions());
    }
    let moved = asm
        .syms
        .definitions()
        .iter()
        .filter(|(n, a)| before.get(*n) != Some(a));
    if let Some(name) = moved.map(|(n, _)| n).min() {
        return Err(AsmError::Unstable(name.clone()));
    }
    let mut findings: Vec<Finding> = asm
        .checker
        .findings
        .iter()
        .filter(|(line, rule)| {
            !allows
                .get(line)
                .is_some_and(|names| names.is_empty() || names.contains(&rule.name()))
        })
        .map(|&(line, rule)| Finding { line, rule })
        .collect();
    findings.sort();
    findings.dedup();
    if checked && !findings.is_empty() {
        return Err(AsmError::Unsafe(findings));
    }
    asm.out.symbols = asm.syms.definitions().clone();
    Ok(asm.out)
}

/// Assemble source text into the PRAM and DRAM download images, with the
/// check of [`layout`].
pub fn assemble(text: &str) -> Result<(Vec<u8>, Vec<u8>), AsmError> {
    layout(text)?.images()
}

/// [`assemble`] without the check for unsafe encodings.
pub fn assemble_unchecked(text: &str) -> Result<(Vec<u8>, Vec<u8>), AsmError> {
    layout_unchecked(text)?.images()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pram(body: &str) -> Result<Layout, AsmError> {
        layout(&format!("\t.pram\n\t.org 0x1000\n{body}"))
    }

    fn words(body: &str) -> Vec<Word> {
        let layout = pram(body).unwrap();
        program_words(&layout.pram[0].words)
            .map(|(_, w)| Word::unpack(w))
            .collect()
    }

    fn message(body: &str) -> String {
        pram(body).unwrap_err().to_string()
    }

    #[test]
    fn pair_and_sequential_words() {
        let nop = isa::NOP;
        assert_eq!(
            words("nop || nop"),
            [Word::Pair {
                x: nop,
                y: nop,
                sequential: false
            }]
        );
        assert_eq!(
            words("nop\nnop"),
            [Word::Pair {
                x: nop,
                y: nop,
                sequential: true
            }]
        );
        assert_eq!(words("move a0l,4660"), [Word::Long(0xC642_4080_1234)]);
    }

    #[test]
    fn layout_errors() {
        assert!(
            message("nop\nmove a0l,4660").contains("line 3: a 24-bit instruction needs a partner")
        );
        assert!(message("nop\n").contains("needs a partner"));
        assert!(message("nop\nnop || nop").contains("a pair needs two 24-bit instructions"));
        assert!(message("nop || move a0l,4660").contains("a pair needs two 24-bit instructions"));
        assert!(message("nop || goto L_1000,#0").contains("ends in 'r'"));
        assert!(message("bogus a0").contains("cannot encode 'bogus a0'"));
        assert!(
            layout("nop")
                .unwrap_err()
                .to_string()
                .contains("unexpected 'nop'")
        );
    }

    #[test]
    fn labels_take_the_address_of_the_next_instruction() {
        let source = "start:\n\tnop\nodd:\n\tnop\nlong:\n\tmove a0l,4660\nend:\n";
        let symbols = pram(source).unwrap().symbols;
        let at = |name: &str| symbols[name];
        assert_eq!(
            (at("start"), at("odd"), at("long"), at("end")),
            (0x1000, 0x1001, 0x1002, 0x1004)
        );
    }

    #[test]
    fn forward_branch() {
        let source = "\tgoto done,#0 || nop\n\tnop || nop\ndone:\n\tnop || nop\n";
        let layout = pram(source).unwrap();
        let direct = pram("\tgoto 0x1004,#0 || nop\n\tnop || nop\n\tnop || nop\n").unwrap();
        assert_eq!(layout.pram, direct.pram);
    }

    #[test]
    fn forward_branch_grows_to_reach_a_label() {
        let filler = "\tnop || nop\n".repeat(600);
        let source = format!("\tgoto far,#0\n{filler}far:\n\tnop || nop\n");
        let layout = pram(&source).unwrap();
        assert_eq!(layout.symbols["far"], 0x1000 + 2 + 1200);
        assert_eq!(
            layout.pram,
            pram(&source.replace("goto far", "goto.48 far"))
                .unwrap()
                .pram
        );
        // The same branch to a near label stays a 24-bit instruction.
        let near = pram("\tgoto near,#0 || nop\nnear:\n\tnop || nop\n").unwrap();
        assert_eq!(near.symbols["near"], 0x1002);
    }

    #[test]
    fn data_names_replace_direct_addresses() {
        let mut syms = Symbols::default();
        syms.name_data(0x4500, "scratch");
        let source = PROGRAM.replace(
            ".trailer",
            "move *0x4500,a2l\n\tmove a0l,0x4500\n\t.trailer",
        );
        let (pram, dram) = assemble(&source).unwrap();
        let text = disassemble(&pram, &dram, &mut syms).unwrap();
        assert!(text.contains("\t.equ scratch, 0x4500\n"), "{text}");
        assert!(text.contains("\tmove *scratch,a2l\t"), "{text}");
        assert!(text.contains("\tmove a0l,0x4500\t"), "{text}");
        assert_eq!(assemble(&text).unwrap(), (pram, dram));
    }

    #[test]
    fn word_takes_expressions() {
        let source = "\t.pram\n\t.org 0x1234\nentry:\n\tnop || nop\n\t.equ base, 0x40\n\t.dram\n\t.org 0x100\n\
                      \t.word entry, entry + 4, entry & 0xff, entry >> 8, (base, base) , -1\ntable:\n\t.word table\n";
        // A comma inside parentheses does not split, so "(base, base)" is one bad expression.
        assert!(layout(source).is_err());
        let layout = layout(&source.replace("(base, base) ", "base * (2 + 1)")).unwrap();
        assert_eq!(
            layout.dram[0],
            Segment {
                addr: 0x100,
                words: vec![0x1234, 0x1238, 0x34, 0x12, 0xC0, 0xFFFF, 0x106]
            }
        );
    }

    #[test]
    fn word_errors() {
        let dram = |body: &str| {
            layout(&format!("\t.dram\n\t.org 0\n\t.word {body}\n"))
                .unwrap_err()
                .to_string()
        };
        assert!(dram("missing").contains("unknown symbol 'missing'"));
        assert!(dram("0x10000").contains("does not fit 16 bits"));
    }

    #[test]
    fn ptr_is_two_words() {
        let source = "\t.pram\n\t.org 0x12344\nf:\n\tnop || nop // unsafe\n\t.dram\n\t.org 0x78\n\t.ptr f\n\t.ptr L_0c38\n";
        assert_eq!(
            layout(source).unwrap().dram[0].words,
            [0x2344, 1, 0x0c38, 0]
        );
    }

    const PROGRAM: &str = "\t.pram\n\t.org 0x0c38\n\tcall 0xc40,#0 || nop\n\tmove a0l,1 || nop\n\tnop\n\treturn,#0\n\
                           \tgotoc eq1,0xc38,#0 || nop\n\tmove a0l,*r0++ || add a0,a0,a1\n\t.trailer 0x0102, 0x0304\n\
                           \t.dram\n\t.org 0x0078\n\t.ptr 0xc40\n\t.word 0x1234\n";

    #[test]
    fn images_carry_trailer_and_checksums() {
        let layout = layout(PROGRAM).unwrap();
        let (pram, dram) = layout.images().unwrap();
        let records = blob::read_records(&pram).unwrap();
        let all: Vec<u16> = records.iter().flat_map(|r| r.words.clone()).collect();
        let (body, tail) = all.split_at(all.len() - 3);
        assert_eq!(body, layout.pram[0].words);
        assert_eq!(tail, [0x0102, 0x0304, blob::crc(body.iter().copied())]);
        let records = blob::read_records(&dram).unwrap();
        assert_eq!(
            records[0].words,
            [0x0c40, 0, 0x1234, blob::crc([0x0c40, 0, 0x1234])]
        );
    }

    #[test]
    fn disassembly_assembles_to_the_same_images() {
        let (pram, dram) = assemble(PROGRAM).unwrap();
        let text = disassemble(&pram, &dram, &mut Symbols::default()).unwrap();
        assert!(text.contains("F_0c40:"), "{text}");
        assert!(text.contains("\t.ptr F_0c40\t// 0078"), "{text}");
        assert_eq!(assemble(&text).unwrap(), (pram, dram));
    }

    /// Images of downloaded code: fillers up to 0x1000, `body` from there
    /// on, and `data` at data address 0x78.
    fn firmware(body: &str, data: &str) -> (Vec<u8>, Vec<u8>) {
        let filler = "\tnop || nop\n".repeat(0x800);
        assemble(&format!(
            "\t.pram\n\t.org 0\n{filler}{body}\t.trailer 1, 2\n\t.dram\n\t.org 0x78\n{data}"
        ))
        .unwrap()
    }

    fn text(images: &(Vec<u8>, Vec<u8>), syms: &mut Symbols, pin_sizes: bool) -> String {
        lines(&images.0, &images.1, syms, &Options { pin_sizes })
            .unwrap()
            .into_iter()
            .map(|l| l.text + "\n")
            .collect()
    }

    /// Instructions at 0x1000 and 0x1002 for pointers to name.
    const TARGETS: &str = "\tmove a0l,4660\n\treturn,#0 || nop\n";

    #[test]
    fn code_pointer_loads_get_labels() {
        let body = format!(
            "{TARGETS}\tmoveu a0,0x1000\n\tmove a1l,1 || nop\n\taddh a0,0\n\
             \tmove.48 a2h,0\n\tmove a2l,0x1002\n\
             \tmoveu a1,0x1002 ifexe(ce2)\n\taddh a1,0 ifexe(ce2)\n"
        );
        let images = firmware(&body, "\t.word 0\n");
        let out = text(&images, &mut Symbols::default(), false);
        for line in [
            "F_1000:\n",
            "F_1002:\n",
            "\tmoveu a0,F_1000\t",
            "\tmove a2l,F_1002\t",
            "\tmoveu a1,F_1002 ifexe(ce2)\t",
        ] {
            assert!(out.contains(line), "{line} in {out}");
        }
        assert_eq!(assemble(&out).unwrap(), images);
    }

    #[test]
    fn numbers_stay_numbers() {
        // No instruction for the high word, a high word that is not zero,
        // an address inside a parallel pair, an address in the vector
        // table, and the short form of the instruction for the high word.
        let body = format!(
            "{TARGETS}\tmoveu a0,0x1000\n\tmoveu a1,0x1002\n\tmove.48 a1h,12\n\
             \tmoveu a2,0x1003\n\taddh a2,0\n\tmoveu a3,0xc0 || nop\n\taddh a3,0\n\
             \tmove a4l,0x1000\n\tmove a4h,0 || nop\n"
        );
        let images = firmware(&body, "\t.word 0\n");
        let out = text(&images, &mut Symbols::default(), false);
        assert!(!out.contains("F_") && !out.contains("L_"), "{out}");
        assert_eq!(assemble(&out).unwrap(), images);
    }

    #[test]
    fn symbol_file_overrides_the_pattern() {
        let body = format!("{TARGETS}\tmoveu a0,0x1000\n\taddh a0,0\n\tmove r4,0x1002\n");
        let images = firmware(&body, "\t.word 0\n");
        let mut syms = Symbols::parse("value 1004\npointer 1008\n").unwrap();
        let out = text(&images, &mut syms, false);
        assert!(out.contains("\tmoveu a0,0x1000\t"), "{out}");
        assert!(out.contains("\tmove r4,F_1002\t"), "{out}");
        assert_eq!(assemble(&out).unwrap(), images);
    }

    #[test]
    fn pointer_tables() {
        let data = "\t.ptr 0x1000\n\t.ptr 0x1f000\n\t.word 0x1002, 0x100\n";
        let images = firmware(TARGETS, data);
        let out = text(&images, &mut Symbols::default(), false);
        assert!(out.contains("\t.ptr F_1000\t// 0078\n"), "{out}");
        assert!(out.contains("\t.ptr F_1f000\t// 007a\n"), "{out}");
        // A high word beyond a program address.
        assert!(out.contains("\t.word 0x1002, 0x0100\t// 007c\n"), "{out}");
        assert_eq!(assemble(&out).unwrap(), images);

        let data = format!("{}\t.ptr 0x1002\n", "\t.word 7\n".repeat(0x1a0));
        let images = firmware(TARGETS, &data);
        let mut syms = Symbols::parse("pointers 218 219\n").unwrap();
        let out = text(&images, &mut syms, false);
        assert!(out.contains("\t.ptr F_1002\t// 0218\n"), "{out}");
        assert_eq!(assemble(&out).unwrap(), images);
    }

    #[test]
    fn pinned_source_moves() {
        let far = "\tnop\n\tnop\n".repeat(600);
        let body = |far: &str, call: &str| {
            format!(
                "{TARGETS}\tcall 0x1000,#0 || nop\n\tgoto.48 0x1002,#0\n\
                 \tmoveu a0,0x1002\n\taddh a0,0\n{far}\t{call} 0x1000,#0\n"
            )
        };
        let images = firmware(&body(&far, "call"), "\t.ptr 0x1000\n");
        let out = text(&images, &mut Symbols::default(), true);
        for line in [
            "\tcall.24 F_1000,#0 || nop\t",
            "\tgoto.48 F_1002,#0\t",
            "\tmoveu.48 a0,F_1002\t",
            "\tcall.48 F_1000,#0\t",
        ] {
            assert!(out.contains(line), "{line} in {out}");
        }
        assert_eq!(assemble(&out).unwrap(), images);

        // Four more addresses in front of the code, and the far call next
        // to its target: every instruction keeps its size.
        let moved = out
            .replacen("F_1000:\n", "\tnop || nop\n\tnop || nop\nF_1000:\n", 1)
            .replace(&far, "");
        let direct = body("", "call.48")
            .replace("0x1002", "0x1006")
            .replace("0x1000", "0x1004");
        let expected = firmware(
            &format!("\tnop || nop\n\tnop || nop\n{direct}"),
            "\t.ptr 0x1004\n",
        );
        assert!(assemble(&moved).unwrap() == expected);
    }
}
