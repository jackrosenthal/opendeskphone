//! Carmel program words and instruction text.
//!
//! A program word is 48 bits, stored as three 16-bit words w0, w1, w2, and
//! occupies two program addresses.  With w2 bit 15 clear, the word holds two
//! 24-bit instructions: X at the even address and Y at the odd address.  X
//! bit 23 is set when Y is a separate instruction and clear when the two run
//! as a parallel pair.  With w2 bit 15 set, the word is one 48-bit
//! instruction.
//!
//! Instruction text is a mnemonic line, e.g., "move a0l,*r0++".  ".insn
//! 0x2c2c02" gives an instruction as a number: six hex digits for 24 bits,
//! twelve for 48.

use std::cell::RefCell;
use std::collections::{BTreeSet, HashMap};
use std::sync::LazyLock;

use regex::Regex;

use crate::check;
use crate::cliw;
use crate::grammar::{self, CliwRef, Encoder, Resolve};
use crate::symbols::Symbols;

pub const NOP: u64 = 0x2BEC00;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Word {
    /// One 48-bit instruction.
    Long(u64),
    /// Two 24-bit instructions; `x` is 23 bits.
    Pair { x: u64, y: u64, sequential: bool },
}

impl Word {
    pub fn unpack(w: [u16; 3]) -> Word {
        let [w0, w1, w2] = w.map(u64::from);
        let even = ((w1 & 0xFF) << 16) | w0;
        let odd = (w2 << 8) | (w1 >> 8);
        if w2 & 0x8000 != 0 {
            return Word::Long((odd << 24) | even);
        }
        Word::Pair {
            x: even & 0x7F_FFFF,
            y: odd,
            sequential: even >> 23 != 0,
        }
    }

    pub fn pack(self) -> [u16; 3] {
        let (even, odd) = match self {
            Word::Long(x) => (x & 0xFF_FFFF, x >> 24),
            Word::Pair { x, y, sequential } => (x | u64::from(sequential) << 23, y),
        };
        [
            even as u16,
            (((odd & 0xFF) << 8) | (even >> 16)) as u16,
            (odd >> 8) as u16,
        ]
    }
}

/// An instruction's size in bits, 24 or 48, and its value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Encoded {
    pub size: u8,
    pub value: u64,
}

/// Encode one instruction at `addr`, or return `None` for text that the
/// grammar does not accept.
///
/// A symbol without a value counts as in range, so the size is usable
/// before every label has an address.
pub fn encode(text: &str, addr: i64, symbols: &dyn Resolve) -> Option<Encoded> {
    static INSN: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^\.insn\s+0x([0-9a-fA-F]{6}|[0-9a-fA-F]{12})$").unwrap());
    let text = text.trim();
    if let Some(m) = INSN.captures(text) {
        let digits = &m[1];
        return Some(Encoded {
            size: 4 * digits.len() as u8,
            value: u64::from_str_radix(digits, 16).ok()?,
        });
    }
    let candidates = Encoder::new(symbols, Some(addr)).candidates(text);
    // The first form wins.  The 24-bit `changer`
    // with a constant holds one register, so text with two registers goes
    // to the 48-bit form unless the text asks for 24 bits.
    let faithful = |c: &&grammar::Candidate| c.size != 24 || !check::changer_merges(text);
    let c = candidates.iter().find(faithful).or(candidates.first())?;
    Some(Encoded {
        size: c.size,
        value: c.value as u64,
    })
}

/// Decimal numbers of two or more digits as hexadecimal.
fn hex(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    while i < bytes.len() {
        if !bytes[i].is_ascii_digit() {
            let c = text[i..].chars().next().unwrap();
            out.push(c);
            i += c.len_utf8();
            continue;
        }
        let start = i;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            i += 1;
        }
        let digits = &text[start..i];
        let before = text[..start].chars().next_back();
        let bare = !before.is_some_and(|c| c.is_alphanumeric() || matches!(c, '_' | '#' | '.'));
        match digits.parse::<u128>() {
            Ok(v) if bare && digits.len() >= 2 => out.push_str(&format!("{v:#x}")),
            _ => out.push_str(digits),
        }
    }
    out
}

fn raw(value: u64, size: u8) -> String {
    format!(".insn 0x{value:0width$x}", width = usize::from(size / 4))
}

fn starts_with_word(text: &str, words: &[&str]) -> bool {
    words.iter().any(|w| {
        text.strip_prefix(w).is_some_and(|rest| {
            !rest
                .chars()
                .next()
                .is_some_and(|c| c.is_alphanumeric() || c == '_')
        })
    })
}

/// Whether the line is a branch whose target is relative to the
/// instruction's address.
pub fn is_relative(text: &str) -> bool {
    const NAMES: [&str; 14] = [
        "gotocr",
        "callcr",
        "breakcr",
        "continuer",
        "bkrepr",
        "gotor",
        "callr",
        "gotoc",
        "callc",
        "breakc",
        "continue",
        "bkrep",
        "goto",
        "call",
    ];
    starts_with_word(text, &NAMES)
}

/// Whether the line is a branch form for the odd half of a parallel pair;
/// the processor counts the displacement of such a branch from the even
/// address.
pub fn is_right(text: &str) -> bool {
    starts_with_word(
        text,
        &[
            "gotor",
            "callr",
            "gotocr",
            "callcr",
            "breakcr",
            "continuer",
            "bkrepr",
        ],
    )
}

fn contains_word(text: &str, word: &str) -> bool {
    let is_word = |c: char| c.is_alphanumeric() || c == '_';
    text.match_indices(word).any(|(i, _)| {
        !text[..i].chars().next_back().is_some_and(is_word)
            && !text[i + word.len()..].chars().next().is_some_and(is_word)
    })
}

type Decoded = (String, Option<String>);

/// Decodes instructions to text.  Holds the CLIW table for the comments
/// and remembers the text of instructions without a branch target.
#[derive(Default)]
pub struct Decoder {
    cache: HashMap<(u64, u8, bool), Decoded>,
    cliw_defs: HashMap<usize, u128>,
    /// The operand slots that references use as long, by definition index.
    cliw_long: HashMap<usize, BTreeSet<u8>>,
}

impl Decoder {
    pub fn new() -> Decoder {
        Decoder::default()
    }

    /// Give the decoder a CLIW table: six 16-bit words for each definition,
    /// as program memory holds them.
    pub fn load_cliw(&mut self, words: &[u16]) {
        self.cliw_defs.clear();
        self.cliw_long.clear();
        let word48 = |w: &[u16]| {
            let [w0, w1, w2] = [w[0], w[1], w[2]].map(u64::from);
            (w2 << 32) | ((w1 >> 8) << 24) | ((w1 & 0xFF) << 16) | w0
        };
        for (i, w) in words.as_chunks::<6>().0.iter().enumerate() {
            self.cliw_defs
                .insert(i, cliw::from_words(word48(&w[..3]), word48(&w[3..])));
        }
    }

    /// Source text of CLIW definition `index`.
    pub fn cliw_text(&self, index: usize) -> Option<String> {
        self.cliw_conditional(index, 0)
    }

    /// The text of definition `index` with the conditions of a reference
    /// line's flags.
    fn cliw_conditional(&self, index: usize, flags: u8) -> Option<String> {
        let none = BTreeSet::new();
        let long = self.cliw_long.get(&index).unwrap_or(&none);
        cliw::decode_conditional(*self.cliw_defs.get(&index)?, long, flags).ok()
    }

    fn cliw_note(&mut self, value: u64) -> Option<String> {
        let r = CliwRef::decode(value)?;
        let text = r.text()?;
        self.cliw_long
            .entry(r.index)
            .or_default()
            .extend(r.long_slots());
        Some(match self.cliw_conditional(r.index, r.flags) {
            Some(def) => format!("{text} {{ {def} }}"),
            None => text,
        })
    }

    /// Returns `(text, note)`: text that `encode` maps back to `value`, and
    /// the algebraic form or another reading for a comment.  `right`
    /// marks the odd half of a parallel pair.  Branch targets get names
    /// from `symbols` and are marked as used there.
    pub fn decode(
        &mut self,
        value: u64,
        size: u8,
        addr: i64,
        symbols: &mut Symbols,
        right: bool,
    ) -> Decoded {
        if size == 48 && value >> 44 == 0xD {
            return (raw(value, size), self.cliw_note(value));
        }
        if let Some(hit) = self.cache.get(&(value, size, right)) {
            return hit.clone();
        }
        let (text, note, relative) = decode(value, size, addr, symbols, right);
        if !relative {
            self.cache
                .insert((value, size, right), (text.clone(), note.clone()));
        }
        (text, note)
    }
}

/// Returns the text, the note, and whether the text depends on the address.
fn decode(
    value: u64,
    size: u8,
    addr: i64,
    symbols: &mut Symbols,
    right: bool,
) -> (String, Option<String>, bool) {
    // (name, address) of the targets that the decoder named.
    let seen: RefCell<Vec<(String, i64)>> = RefCell::new(Vec::new());
    let relative = std::cell::Cell::new(false);
    let mut lines = {
        let syms = &*symbols;
        let label = |v: i64| {
            relative.set(true);
            if v < 0 {
                return v.to_string();
            }
            let name = syms.label(v);
            let mut seen = seen.borrow_mut();
            match seen.iter_mut().find(|(n, _)| *n == name) {
                Some(entry) => entry.1 = v,
                None => seen.push((name.clone(), v)),
            }
            name
        };
        let data = |v: i64| syms.data_name(v).map(str::to_string);
        grammar::Decoder::new(syms, Some(addr), Some(&label))
            .with_data_names(&data)
            .decode(value as i64, size, if right { 8 } else { 1 })
    };
    let relative = relative.get();
    if right {
        lines.sort_by_key(|(line, _)| !is_right(line));
    }
    let Some((line, _)) = lines.into_iter().next() else {
        return (raw(value, size), None, relative);
    };
    for (name, v) in seen.into_inner() {
        if contains_word(&line, &name) {
            symbols.name(v, line.starts_with("call"));
        }
    }
    let note = grammar::to_algebraic(&line, Some(size))
        .first()
        .map(|source| hex(source.split(" {").next().unwrap_or(source)));
    let want = Some(Encoded { size, value });
    for text in [hex(&line), line.clone()] {
        if encode(&text, addr, symbols) == want {
            return (text, note, relative);
        }
    }
    (raw(value, size), note.or(Some(line)), relative)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::grammar::NoSymbols;

    #[test]
    fn word_layout() {
        // The even word is w1[7:0]:w0 and the odd word is w2:w1[15:8].
        let pair = Word::unpack([0x3456, 0xEF92, 0x2BCD]);
        assert_eq!(
            pair,
            Word::Pair {
                x: 0x123456,
                y: 0x2BCDEF,
                sequential: true
            }
        );
        assert_eq!(pair.pack(), [0x3456, 0xEF92, 0x2BCD]);
        let long = Word::unpack([0x1234, 0x6880, 0xC642]);
        assert_eq!(long, Word::Long(0xC642_6880_1234));
        assert_eq!(long.pack(), [0x1234, 0x6880, 0xC642]);
        assert_eq!(
            Word::Pair {
                x: 1,
                y: 2,
                sequential: false
            }
            .pack(),
            [1, 0x0200, 0]
        );
    }

    #[test]
    fn insn_gives_a_number() {
        assert_eq!(
            encode(".insn 0x2c2c02", 0, &NoSymbols),
            Some(Encoded {
                size: 24,
                value: 0x2C2C02
            })
        );
        assert_eq!(
            encode(".insn  0xD12345678901", 0, &NoSymbols),
            Some(Encoded {
                size: 48,
                value: 0xD123_4567_8901
            })
        );
        assert_eq!(encode(".insn 0x2c2c0", 0, &NoSymbols), None);
    }

    #[test]
    fn hex_rewrites_bare_decimals() {
        assert_eq!(hex("move a0l,4660"), "move a0l,0x1234");
        assert_eq!(
            hex("move a10,-16,#12 L_0c38 r1.24 5"),
            "move a10,-0x10,#12 L_0c38 r1.24 5"
        );
    }

    #[test]
    fn decode_names_branch_targets() {
        let mut syms = Symbols::default();
        let call = encode("call 0x1234,#0", 0x100, &NoSymbols).unwrap();
        let mut dec = Decoder::new();
        // The first decode finds that the reference is a call; the name
        // follows from then on.
        dec.decode(call.value, call.size, 0x100, &mut syms, false);
        let (text, _) = dec.decode(call.value, call.size, 0x100, &mut syms, false);
        assert_eq!(text, "call F_1234,#0");
        assert!(syms.is_used(0x1234));
        assert_eq!(encode(&text, 0x100, &syms), Some(call));
        // The same value at another address is another target.
        let (text, _) = dec.decode(call.value, call.size, 0x200, &mut syms, false);
        assert_eq!(text, "call L_1334,#0");
    }

    #[test]
    fn branch_targets_wrap_at_24_bits() {
        // A vector at address 8 that reaches the boot ROM.
        let vector = Word::unpack([0xFAD2, 0x03BF, 0xCF80]);
        let Word::Long(value) = vector else {
            panic!("{vector:?}")
        };
        let mut syms = Symbols::default();
        let (text, _) = Decoder::new().decode(value, 48, 8, &mut syms, false);
        assert_eq!(text, "goto L_fffada,#0");
        assert_eq!(encode(&text, 8, &syms), Some(Encoded { size: 48, value }));
        let back = encode("goto 0x10,#0", 0xFFFFF0, &NoSymbols).unwrap();
        assert_eq!(back.size, 24);
    }

    #[test]
    fn decode_falls_back_to_a_number() {
        let mut syms = Symbols::default();
        let (text, note) = Decoder::new().decode(0xFF_FFFF, 24, 0, &mut syms, false);
        assert_eq!(
            encode(&text, 0, &syms),
            Some(Encoded {
                size: 24,
                value: 0xFF_FFFF
            })
        );
        assert!(text.starts_with(".insn") || note.is_some());
    }

    #[test]
    fn cliw_reference_note() {
        let mut dec = Decoder::new();
        // Definition 0: MAC1 "a0 = a0 + *ma1 * *ma3", the rest nop.
        let def = cliw::encode_definition("a0 = a0 + *ma1 * *ma3").unwrap();
        let words: Vec<u16> = [def as u64 & 0xFFFF_FFFF_FFFF, (def >> 48) as u64]
            .iter()
            .flat_map(|&w| Word::Long(w).pack())
            .collect();
        dec.load_cliw(&words);
        assert_eq!(dec.cliw_text(0).unwrap(), "a0 = a0 + *ma1 * *ma3");
        // Selector 12 with a (long*) prefix in pointer slot 1.
        let odd: u64 = 0xD << 20 | 12 << 16 | 7 << 12;
        let even: u64 = 1 << 23;
        let (text, note) = dec.decode(odd << 24 | even, 48, 0, &mut Symbols::default(), false);
        assert_eq!(text, format!(".insn 0x{:012x}", odd << 24 | even));
        assert_eq!(
            note.unwrap(),
            "cliwexe 0x0((long*)r4, r4, r0) { a0 = a0 + *(long*)ma1 * *ma3 }"
        );
    }
}
