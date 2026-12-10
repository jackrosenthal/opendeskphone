//! The words of the image besides the code: the vector table and the
//! tables of `firmware/ports.toml` and `firmware/layout.toml`.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::ops::Range;

use anyhow::{Context, Result, bail, ensure};
use serde::Deserialize;

use crate::number;

/// `firmware/ports.toml`: the ROM interface.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Ports {
    /// Program address of a vector, as text, to the vector's target.
    vectors: BTreeMap<String, String>,
    eop: Eop,
    table: Vec<Table>,
    data: Vec<Data>,
    pub memory_check: MemoryCheck,
    pub cliw: Cliw,
}

/// Where the EOP dispatcher finds each MOD's table.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Eop {
    bases: u32,
    counts: u32,
}

/// A table of code pointers.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Table {
    name: String,
    /// The MOD of an EOP table.
    module: Option<u32>,
    addr: u32,
    /// Entries of two words.
    len: u32,
    /// The target of an entry that `entries` leaves out.
    default: Option<String>,
    /// Data address of an entry, as text, to the target.
    #[serde(default)]
    entries: BTreeMap<String, String>,
}

/// A table of data addresses of blocks.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Data {
    name: String,
    addr: u32,
    words: Vec<String>,
    #[serde(default)]
    interleave: bool,
    /// With `interleave`, the words from one instance to the next.
    row: Option<u32>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MemoryCheck {
    pub addr: u32,
}

/// The CLIW definitions that the mask ROM's reference lines run.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Cliw {
    /// Indices and ranges of indices, e.g., `"0x00-0x80, 0x86-0x88"`.
    rom: String,
}

impl Cliw {
    pub fn rom(&self) -> Result<BTreeSet<usize>> {
        let mut out = BTreeSet::new();
        for part in self.rom.split(',') {
            let index = |s: &str| -> Result<usize> {
                let v = number(s.trim()).map_err(|e| anyhow::anyhow!("CLIW index '{s}': {e}"))?;
                ensure!(
                    (v as usize) < carmel::cliw::ENTRIES,
                    "CLIW index {v:#x} is past the table"
                );
                Ok(v as usize)
            };
            match part.split_once('-') {
                Some((a, b)) => out.extend(index(a)?..=index(b)?),
                None => {
                    out.insert(index(part)?);
                }
            }
        }
        Ok(out)
    }
}

/// `firmware/layout.toml`: the firmware's data memory.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Layout {
    block: Vec<Block>,
    table: Vec<Table>,
    data: Vec<Data>,
    omit: Vec<Omit>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Block {
    name: String,
    addr: u32,
    stride: u32,
    count: u32,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Omit {
    addr: u32,
    len: u32,
}

impl Layout {
    /// The words that no reader needs and the image leaves out.
    pub fn omitted(&self) -> Vec<Range<u32>> {
        self.omit.iter().map(|o| o.addr..o.addr + o.len).collect()
    }
}

/// Data words by address, each with the name of its table.
pub type Words = BTreeMap<u32, (u16, String)>;

pub fn put(words: &mut Words, addr: u32, values: &[u16], what: &str) -> Result<()> {
    for (a, &w) in (addr..).zip(values) {
        if let Some((_, other)) = words.insert(a, (w, what.to_string())) {
            bail!("{what} and {other} both write data 0x{a:04x}");
        }
    }
    Ok(())
}

fn slot_key(table: &str, key: &str) -> Result<u32> {
    number(key).map_err(|e| anyhow::anyhow!("{table}: entry '{key}': {e}"))
}

impl Table {
    /// The two words of each entry.
    fn words(&self, resolve: &dyn Fn(&str) -> Result<u32>, out: &mut Words) -> Result<()> {
        let name = &self.name;
        let slots = self.addr..self.addr + 2 * self.len;
        for key in self.entries.keys() {
            let slot = slot_key(name, key)?;
            ensure!(
                slots.contains(&slot) && (slot - self.addr).is_multiple_of(2),
                "{name}: 0x{slot:04x} is not an entry of the table"
            );
        }
        let entries: BTreeMap<u32, &String> = self
            .entries
            .iter()
            .map(|(k, v)| Ok((slot_key(name, k)?, v)))
            .collect::<Result<_>>()?;
        for slot in slots.step_by(2) {
            let target = entries
                .get(&slot)
                .copied()
                .or(self.default.as_ref())
                .with_context(|| format!("{name}: no target for 0x{slot:04x}"))?;
            let addr = resolve(target).with_context(|| format!("{name}: 0x{slot:04x}"))?;
            put(out, slot, &[addr as u16, (addr >> 16) as u16], name)?;
        }
        Ok(())
    }
}

/// The address that a word of a data table names, for each instance.
fn block_words(blocks: &[Block], text: &str) -> Result<Vec<u16>> {
    let (base, offset) = match text.split_once('+') {
        Some((b, o)) => (b.trim(), number(o.trim()).map_err(anyhow::Error::msg)?),
        None => (text.trim(), 0),
    };
    let (name, index) = base
        .strip_suffix(']')
        .and_then(|b| b.split_once('['))
        .with_context(|| format!("'{text}' names no block instance"))?;
    let block = blocks
        .iter()
        .find(|b| b.name == name)
        .with_context(|| format!("no block {name}"))?;
    let at = |i: u32| (block.addr + i * block.stride + offset) as u16;
    match index {
        "*" => Ok((0..block.count).map(at).collect()),
        i => {
            let i = number(i).map_err(anyhow::Error::msg)?;
            ensure!(i < block.count, "{name} has {} instances", block.count);
            Ok(vec![at(i)])
        }
    }
}

impl Data {
    fn words(&self, blocks: &[Block], out: &mut Words) -> Result<()> {
        let name = &self.name;
        let lists: Vec<Vec<u16>> = self
            .words
            .iter()
            .map(|w| block_words(blocks, w))
            .collect::<Result<_>>()
            .with_context(|| name.clone())?;
        if !self.interleave {
            let words: Vec<u16> = lists.concat();
            return put(out, self.addr, &words, name);
        }
        let count = lists[0].len();
        ensure!(
            lists.iter().all(|l| l.len() == count),
            "{name}: the interleaved blocks have other instance counts"
        );
        let row = self.row.unwrap_or(lists.len() as u32);
        ensure!(row as usize >= lists.len(), "{name}: the row is too short");
        for i in 0..count {
            let words: Vec<u16> = lists.iter().map(|l| l[i]).collect();
            put(out, self.addr + i as u32 * row, &words, name)?;
        }
        Ok(())
    }
}

/// The tables of both files, with the EOP bases and counts, into `out`.
pub fn tables(
    ports: &Ports,
    layout: &Layout,
    resolve: &dyn Fn(&str) -> Result<u32>,
    out: &mut Words,
) -> Result<()> {
    for t in ports.table.iter().chain(&layout.table) {
        t.words(resolve, out)?;
    }
    let (mut bases, mut counts) = ([0u16; 8], [0u16; 8]);
    for t in ports.table.iter().filter(|t| t.module.is_some()) {
        let m = t.module.unwrap_or_default() as usize;
        ensure!(
            m < 8 && counts[m] == 0,
            "{}: MOD {m} again or above 7",
            t.name
        );
        bases[m] = t.addr as u16;
        counts[m] = t.len as u16;
    }
    put(out, ports.eop.bases, &bases, "EOP table bases")?;
    put(out, ports.eop.counts, &counts, "EOP entry counts")?;
    for d in ports.data.iter().chain(&layout.data) {
        d.words(&layout.block, out)?;
    }
    Ok(())
}

/// Program addresses of the vectors' blocks.
const VECTOR_SIZE: u32 = 8;

/// Assembly source of the vector table up to `end`: each vector's jump,
/// or `returni`, and `nop` to the next vector.
pub fn vectors(ports: &Ports, end: u32, resolve: &dyn Fn(&str) -> Result<u32>) -> Result<String> {
    let mut targets = BTreeMap::new();
    for (key, target) in &ports.vectors {
        let at = number(key).map_err(|e| anyhow::anyhow!("vector '{key}': {e}"))?;
        ensure!(
            at.is_multiple_of(VECTOR_SIZE) && at < end,
            "0x{at:02x} is not a vector"
        );
        targets.insert(
            at,
            resolve(target).with_context(|| format!("vector 0x{at:02x}"))?,
        );
    }
    let mut text = String::from("\t.pram\n\t.org 0x0000\n");
    for at in (0..end).step_by(VECTOR_SIZE as usize) {
        let (insn, size) = match targets.get(&at) {
            Some(target) => (format!("goto.48 0x{target:x},#0"), 2),
            None => ("returni,#0".to_string(), 1),
        };
        let _ = writeln!(text, "vector_{at:02x}:\n\t{insn}");
        for _ in size..VECTOR_SIZE.min(end - at) {
            text.push_str("\tnop\n");
        }
    }
    Ok(text)
}
