//! The instruction grammar: `encode` assembles one mnemonic line, e.g.,
//! "move a0l,*r0++", and `decode` lists the mnemonic lines that produce a
//! value.

mod algebraic;
mod data;
mod decode;
mod encode;
pub mod table;

pub use algebraic::to_algebraic;
pub use decode::Decoder;
pub use encode::{Candidate, Encoder, NoSymbols, Resolve};

/// Program addresses have 24 bits, and a relative branch wraps around the
/// address space: a branch at address 8 reaches the boot ROM at 0xFFFADA
/// with the displacement -0x52E.
pub const PROGRAM_BITS: u32 = 24;

/// The displacement from one program address to another, as the signed
/// value that wraps to the target.
pub fn displacement(from: i64, to: i64) -> i64 {
    let half = 1 << (PROGRAM_BITS - 1);
    (to - from + half).rem_euclid(2 * half) - half
}

/// The fields of a 48-bit CLIW reference, the `cliw name(...)` statement.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CliwRef {
    /// Index of the definition in the CLIW table.
    pub index: usize,
    pub select: u8,
    /// `(mode, register)` of the four pointers.
    pub pointers: [(u8, u8); 4],
    pub access: (u8, u8),
    pub flags: u8,
}

impl CliwRef {
    pub fn decode(value: u64) -> Option<CliwRef> {
        let (even, odd) = (value & 0xFF_FFFF, value >> 24);
        if odd >> 20 != 0xD || even & 0x80_0000 == 0 {
            return None;
        }
        let pointer = |word: u64, shift: u32| {
            (
                ((word >> (shift + 2)) & 7) as u8,
                ((word >> shift) & 3) as u8,
            )
        };
        Some(CliwRef {
            index: ((even & 0x3FF) | ((odd >> 15) & 1) << 10) as usize,
            select: ((odd >> 16) & 0xF) as u8,
            pointers: [
                pointer(odd, 10),
                pointer(odd, 3),
                pointer(even, 15),
                pointer(even, 10),
            ],
            access: (((odd >> 8) & 3) as u8, ((odd >> 1) & 3) as u8),
            flags: ((odd & 1)
                | ((even >> 22) & 1) << 1
                | ((even >> 21) & 1) << 2
                | ((even >> 20) & 1) << 3) as u8,
        })
    }

    /// The 48-bit word of the reference; the inverse of [`CliwRef::decode`].
    pub fn encode(&self) -> u64 {
        let pointer = |(mode, reg): (u8, u8), shift: u32| {
            (u64::from(mode & 7) << 2 | u64::from(reg & 3)) << shift
        };
        let flag = |bit: u8| u64::from(self.flags >> bit & 1);
        let odd = 0xD << 20
            | u64::from(self.select & 0xF) << 16
            | (self.index as u64 >> 10 & 1) << 15
            | pointer(self.pointers[0], 10)
            | u64::from(self.access.0 & 3) << 8
            | pointer(self.pointers[1], 3)
            | u64::from(self.access.1 & 3) << 1
            | flag(0);
        let even = 1 << 23
            | flag(1) << 22
            | flag(2) << 21
            | flag(3) << 20
            | pointer(self.pointers[2], 15)
            | pointer(self.pointers[3], 10)
            | self.index as u64 & 0x3FF;
        odd << 24 | even
    }

    /// Operand slots, counted from 1, that the reference passes as `(long*)`.
    pub fn long_slots(&self) -> impl Iterator<Item = u8> + '_ {
        (1..)
            .zip(&self.pointers)
            .filter(|(_, p)| p.0 == 7)
            .map(|(slot, _)| slot)
    }

    /// The reference as text, or `None` for
    /// a selector below 12.
    pub fn text(&self) -> Option<String> {
        // Which of the four pointers come from r4..r7.
        let banks: [u8; 4] = match self.select {
            12 => [0, 1, 1, 0],
            13 => [0, 0, 1, 1],
            14 => [1, 1, 0, 0],
            _ => return None,
        };
        let mut ops = Vec::new();
        let mut long = false;
        for (&(mode, reg), bank) in self.pointers.iter().zip(banks) {
            let n = reg + 4 * bank;
            let text = match mode {
                0 => format!("r{n}"),
                1 => format!("r{n}+=rn{n}"),
                2 => format!("r{n}++"),
                3 => format!("r{n}--"),
                4 => format!("r{n}+rf{}", 4 * bank),
                5 => format!("r{n}+rn{n}"),
                6 => {
                    long = false;
                    continue;
                }
                _ => {
                    long = true;
                    continue;
                }
            };
            ops.push(format!("{}{text}", if long { "(long*)" } else { "" }));
            long = false;
        }
        Some(format!("cliwexe {:#x}({})", self.index, ops.join(", ")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn encode(line: &str) -> Option<(u8, i64)> {
        Encoder::new(&NoSymbols, Some(0x100))
            .encode(line)
            .map(|c| (c.size, c.value))
    }

    fn decode(value: i64, size: u8) -> Option<String> {
        Decoder::new(&NoSymbols, Some(0x100), None)
            .decode(value, size, 1)
            .pop()
            .map(|(line, _)| line)
    }

    // Known encodings, with bit 23 of a sequential 24-bit word clear.
    #[test]
    fn documented_encodings() {
        assert_eq!(encode("move a0l,4660"), Some((48, 0xC642_4080_1234)));
        assert_eq!(encode("move.48 *17664,a2l"), Some((48, 0xC360_E292_4500)));
        assert_eq!(encode("add.24 a0,a0,a1"), Some((24, 0x130C02)));
        assert_eq!(
            encode("changerg.24 r0,none,none,none,inc,none,none,none"),
            Some((24, 0x2C8100 & 0x7F_FFFF))
        );
        assert_eq!(encode("inc a0l,a0l ifexe(ce1)"), Some((24, 0x21AC21)));
        assert_eq!(encode("return.24 ,#1"), Some((24, 0x2BD802)));
        assert_eq!(encode("nop"), Some((24, 0x2BEC00)));
        assert_eq!(
            encode("move.48 *(r1+100),*(r2+7)"),
            Some((48, 0xC360_84A2_0764))
        );
    }

    #[test]
    fn equal_extension_values_share_the_extension() {
        assert_eq!(encode("move.48 *4142,*4142"), Some((48, 0xC360_E0B8_102E)));
        assert_eq!(encode("move.48 *4142,*4143"), None);
    }

    #[test]
    fn size_follows_the_operand_range() {
        assert_eq!(encode("move r1,5").map(|r| r.0), Some(24));
        assert_eq!(encode("move r1,0x1234").map(|r| r.0), Some(48));
        assert_eq!(encode("move.24 r1,0x1234"), None);
    }

    #[test]
    fn relocatable_symbol_needs_a_full_field() {
        let line = "move r1,table";
        let unresolved = Encoder::new(&NoSymbols, Some(0)).encode(line).unwrap();
        assert_eq!(unresolved.size, 48);
        assert_eq!(unresolved.mask & 0xFFFF, 0xFFFF);
        let known = |name: &str| (name == "table").then_some(5);
        assert_eq!(Encoder::new(&known, Some(0)).encode(line).unwrap().size, 24);
    }

    #[test]
    fn reserved_names_are_not_symbols() {
        assert_eq!(encode("move r1,a0+1"), None);
    }

    #[test]
    fn relative_target_counts_from_the_instruction() {
        let at = |addr| {
            Encoder::new(&NoSymbols, Some(addr))
                .encode("gotoc ge1,0x120,#0")
                .unwrap()
                .value
        };
        assert_ne!(at(0x100), at(0x102));
        let label = |v: i64| format!("{v:#x}");
        let dec = Decoder::new(&NoSymbols, Some(0x102), Some(&label));
        assert_eq!(dec.decode(at(0x102), 24, 1)[0].0, "gotoc ge1,0x120,#0");
    }

    #[test]
    fn decode_inverts_encode() {
        for line in [
            "move a0l,4660",
            "add a0,a0,a1",
            "inc a0l,a0l ifexe(ce1)",
            "return,#1",
            "nop",
            "move *(r1+100),*(r2+7)",
            "move *(r1-3),a0l",
            "push32 r2,r6",
        ] {
            let (size, value) = encode(line).unwrap_or_else(|| panic!("{line} encodes"));
            let text = decode(value, size).unwrap_or_else(|| panic!("{line} decodes"));
            assert_eq!(
                encode(&text),
                Some((size, value)),
                "{line} decoded as {text}"
            );
        }
    }

    #[test]
    fn cliw_reference() {
        assert_eq!(CliwRef::decode(0x2BEC00), None);
        // Selector 12, index 5, pointers r0++, (long*)r5, and r2+rn2... the
        // (long*) prefix takes the second pointer slot.
        let odd: u64 = 0xD << 20 | 12 << 16 | 2 << 12 | 7 << 5;
        let even: u64 = 1 << 23 | 1 << 15 | 6 << 12 | 5;
        let r = CliwRef::decode(odd << 24 | even).unwrap();
        assert_eq!(r.index, 5);
        assert_eq!(r.long_slots().collect::<Vec<_>>(), [2]);
        assert_eq!(r.text().unwrap(), "cliwexe 0x5(r0++, (long*)r5)");
        assert_eq!(r.encode(), odd << 24 | even);
        // The firmware's references to 0x81 and 0x82.
        for word in [0xdc2d4484e081, 0xdd7d5a84a482] {
            assert_eq!(CliwRef::decode(word).unwrap().encode(), word);
        }
    }
}
