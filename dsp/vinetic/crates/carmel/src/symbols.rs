use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::io;
use std::ops::Range;
use std::path::Path;

use crate::expr::parse_int;
use crate::grammar::Resolve;

/// Names for program addresses.  An address without a name is `L_xxxx`, or
/// `F_xxxx` when a call refers to the address.
#[derive(Default, Debug, Clone)]
pub struct Symbols {
    by_addr: BTreeMap<i64, String>,
    by_name: HashMap<String, i64>,
    used: HashSet<i64>,
    calls: HashSet<i64>,
    data: BTreeMap<i64, String>,
    pointers: BTreeSet<i64>,
    values: BTreeSet<i64>,
    tables: Vec<Range<u32>>,
}

impl Symbols {
    pub fn new(names: impl IntoIterator<Item = (i64, String)>) -> Symbols {
        let by_addr: BTreeMap<i64, String> = names.into_iter().collect();
        let by_name = by_addr.iter().map(|(a, n)| (n.clone(), *a)).collect();
        Symbols {
            by_addr,
            by_name,
            ..Symbols::default()
        }
    }

    /// Read a symbol file.  Addresses are hexadecimal and '#' starts a
    /// comment.  A line is one of:
    ///
    /// - `address name`: a program address.
    /// - `data address name`: a data address.
    /// - `pointer address`: the instruction at the program address holds a
    ///   code pointer as its immediate.
    /// - `value address`: the immediate of that instruction is a number,
    ///   whatever the instructions around say.
    /// - `pointers first last`: the data range holds two-word code pointers.
    pub fn load(path: &Path) -> io::Result<Symbols> {
        Symbols::parse(&std::fs::read_to_string(path)?)
    }

    /// Read the text of a symbol file.
    pub fn parse(text: &str) -> io::Result<Symbols> {
        let hex = |addr: &str| {
            i64::from_str_radix(addr.trim_start_matches("0x"), 16).map_err(|e| {
                io::Error::new(io::ErrorKind::InvalidData, format!("address '{addr}': {e}"))
            })
        };
        let mut names = Vec::new();
        let mut data = Vec::new();
        let (mut pointers, mut values, mut tables) = (BTreeSet::new(), BTreeSet::new(), Vec::new());
        for line in text.lines() {
            let line = line.split('#').next().unwrap_or("");
            match line.split_whitespace().collect::<Vec<_>>()[..] {
                ["pointer", addr] => {
                    pointers.insert(hex(addr)?);
                }
                ["value", addr] => {
                    values.insert(hex(addr)?);
                }
                ["pointers", first, last] => {
                    let bound = |addr: &str| {
                        u32::try_from(hex(addr)?).map_err(|e| {
                            io::Error::new(io::ErrorKind::InvalidData, format!("'{addr}': {e}"))
                        })
                    };
                    tables.push(bound(first)?..bound(last)? + 1);
                }
                [addr, name] | ["code", addr, name] => names.push((hex(addr)?, name.to_string())),
                ["data", addr, name] => data.push((hex(addr)?, name)),
                _ => {}
            }
        }
        let mut syms = Symbols {
            pointers,
            values,
            tables,
            ..Symbols::new(names)
        };
        for (addr, name) in data {
            syms.name_data(addr, name);
        }
        Ok(syms)
    }

    /// Whether the symbol file says that the immediate of the instruction
    /// at `addr` is a code pointer (`Some(true)`) or a number
    /// (`Some(false)`).
    pub fn pointer_at(&self, addr: i64) -> Option<bool> {
        if self.values.contains(&addr) {
            Some(false)
        } else {
            self.pointers.contains(&addr).then_some(true)
        }
    }

    /// The data ranges of two-word code pointers that the symbol file lists.
    pub fn pointer_tables(&self) -> &[Range<u32>] {
        &self.tables
    }

    /// Name a data-memory address.
    pub fn name_data(&mut self, addr: i64, name: &str) {
        self.data.insert(addr, name.to_string());
        self.by_name.insert(name.to_string(), addr);
    }

    pub fn data_name(&self, addr: i64) -> Option<&str> {
        self.data.get(&addr).map(String::as_str)
    }

    /// The data names by address.
    pub fn data_names(&self) -> impl Iterator<Item = (i64, &str)> {
        self.data.iter().map(|(a, n)| (*a, n.as_str()))
    }

    /// The label of `addr`, marking the address as referenced.
    pub fn name(&mut self, addr: i64, call: bool) -> String {
        self.used.insert(addr);
        if call {
            self.calls.insert(addr);
        }
        self.label(addr)
    }

    pub fn label(&self, addr: i64) -> String {
        match self.by_addr.get(&addr) {
            Some(name) if !name.is_empty() => name.clone(),
            _ => format!(
                "{}_{addr:04x}",
                if self.calls.contains(&addr) { 'F' } else { 'L' }
            ),
        }
    }

    /// The value of a name, a generated label, or a number.
    pub fn addr(&self, text: &str) -> Option<i64> {
        if let Some(&addr) = self.by_name.get(text) {
            return Some(addr);
        }
        let generated = text.strip_prefix("L_").or_else(|| text.strip_prefix("F_"));
        if let Some(digits) = generated
            && (4..=6).contains(&digits.len())
            && digits
                .bytes()
                .all(|c| matches!(c, b'0'..=b'9' | b'a'..=b'f'))
        {
            return i64::from_str_radix(digits, 16).ok();
        }
        parse_int(text)
    }

    pub fn define(&mut self, name: &str, value: i64) {
        self.by_name.insert(name.to_string(), value);
    }

    /// Whether a decoded instruction or a `.ptr` refers to `addr`.
    pub fn is_used(&self, addr: i64) -> bool {
        self.used.contains(&addr)
    }

    /// Whether `addr` gets a label line.
    pub fn is_labeled(&self, addr: i64) -> bool {
        self.used.contains(&addr) || self.by_addr.contains_key(&addr)
    }

    /// The names of program addresses by address.
    pub fn named(&self) -> impl Iterator<Item = (i64, &str)> {
        self.by_addr.iter().map(|(a, n)| (*a, n.as_str()))
    }

    /// The names that `define` and the constructor gave.
    pub fn definitions(&self) -> &HashMap<String, i64> {
        &self.by_name
    }
}

impl Resolve for Symbols {
    fn resolve(&self, name: &str) -> Option<i64> {
        self.addr(name)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn symbol_file() {
        let text =
            "# comment\n0c38 start  # entry\ndata 4500 scratch\ncode 1000 other\n#fwd 2000 off\n";
        let syms = Symbols::parse(text).unwrap();
        assert_eq!(
            syms.named().collect::<Vec<_>>(),
            [(0xc38, "start"), (0x1000, "other")]
        );
        assert_eq!(syms.data_names().collect::<Vec<_>>(), [(0x4500, "scratch")]);
        assert_eq!(syms.addr("scratch"), Some(0x4500));
        assert_eq!(syms.label(0x4500), "L_4500");
        assert!(Symbols::parse("xyz name\n").is_err());
    }

    #[test]
    fn pointer_lines() {
        let syms =
            Symbols::parse("pointer 0c38\nvalue 0c40\npointers 1c2 251\npointers 4315 439c\n")
                .unwrap();
        assert_eq!(syms.pointer_at(0xc38), Some(true));
        assert_eq!(syms.pointer_at(0xc40), Some(false));
        assert_eq!(syms.pointer_at(0xc42), None);
        assert_eq!(syms.pointer_tables(), [0x1c2..0x252, 0x4315..0x439d]);
        assert_eq!(syms.named().count(), 0);
    }

    #[test]
    fn generated_labels() {
        let mut syms = Symbols::default();
        assert_eq!(syms.name(0xc38, false), "L_0c38");
        assert_eq!(syms.name(0xc38, true), "F_0c38");
        assert_eq!(syms.addr("L_0c38"), Some(0xc38));
        assert_eq!(syms.addr("F_12345"), Some(0x12345));
        assert_eq!(syms.addr("L_0C38"), None);
        assert_eq!(syms.addr("0x10"), Some(16));
    }
}
