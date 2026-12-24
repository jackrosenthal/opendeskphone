//! Yealink's `.rom` firmware files for the T53, T54, and T57 families:
//!
//! - `info`: checks a file and prints its header and blocks, the ROM nested
//!   in its `app` block included.
//! - `unpack`: checks a file and writes each block, through its cipher, to a
//!   directory.
//! - `pack`: builds a file from blocks, with the header of the stock file.
//! - `repack`: rebuilds a file with blocks replaced or dropped.
//!
//! The format is in the `opendeskphone-yealink-image` crate's documentation.
//! `info` and `unpack` stream the file, in the memory a phone would need;
//! `pack` and `repack` hold it whole.

use std::fs::File;
use std::io::{self, BufReader, Read};
use std::path::{Path, PathBuf};

use clap::Subcommand;
use opendeskphone_yealink_image::reader::{Decoded, RomReader};
use opendeskphone_yealink_image::{Block, BlockCipher, Header, Kind, Rom, TRAILER_LEN, Text};

use crate::{Res, parse_u32, read, s, write};

/// How deep ROMs may nest.  The stock file nests once.
const NESTING: usize = 4;

#[derive(Subcommand)]
pub enum YealinkCmd {
    /// Check a Yealink .rom and print its header and blocks
    Info { rom: PathBuf },
    /// Check a Yealink .rom and write its blocks, each through its cipher, to a directory; a nested ROM's blocks go to a directory of its name
    Unpack {
        rom: PathBuf,
        #[arg(long)]
        out: PathBuf,
    },
    /// Build a Yealink .rom from blocks, with the header of the stock file ROM for the T53 thru the T57W
    Pack {
        /// The ROM's version, e.g., 96.87.0.20, and the version of every block but those with --block-version
        #[arg(long)]
        version: String,
        /// Build the ROM that goes in an `app` block: under the AES, without a trailer
        #[arg(long)]
        nested: bool,
        /// A block: TYPE:ID:CIPHER:NAME=FILE, e.g., tool:0:none:version=installer.elf.  FILE holds the data before its cipher.  TYPE is tool, file, nand_raw, nand_oob, nor_raw, script, execute, or emmc_raw; CIPHER is none, lzma, or cypher3
        #[arg(long = "block", value_name = "SPEC", required = true)]
        blocks: Vec<String>,
        /// The version of block NAME, where it is not the ROM's
        #[arg(long = "block-version", value_name = "NAME=VERSION")]
        block_versions: Vec<String>,
        #[arg(long)]
        out: PathBuf,
    },
    /// Rebuild a Yealink .rom with blocks replaced or dropped, keeping its header and trailer
    Repack {
        rom: PathBuf,
        /// Make FILE, through block NAME's cipher, the block's data
        #[arg(long = "replace", value_name = "NAME=FILE")]
        replace: Vec<String>,
        /// Leave out block NAME
        #[arg(long, value_name = "NAME")]
        drop: Vec<String>,
        /// The version of block NAME
        #[arg(long = "block-version", value_name = "NAME=VERSION")]
        block_versions: Vec<String>,
        /// The ROM header's version
        #[arg(long)]
        version: Option<String>,
        #[arg(long)]
        out: PathBuf,
    },
}

pub fn run(cmd: YealinkCmd) -> Res<()> {
    match cmd {
        YealinkCmd::Info { rom } => {
            let mut reader = open(&rom)?;
            let title = format!("{}: ", rom.display());
            walk(&mut reader, &title, None, 0).map_err(|e| format!("{}: {e}", rom.display()))?;
        }
        YealinkCmd::Unpack { rom, out } => {
            std::fs::create_dir_all(&out).map_err(|e| format!("{}: {e}", out.display()))?;
            let mut reader = open(&rom)?;
            let title = format!("{}: ", rom.display());
            walk(&mut reader, &title, Some(&out), 0)
                .map_err(|e| format!("{}: {e}", rom.display()))?;
        }
        YealinkCmd::Pack {
            version,
            nested,
            blocks,
            block_versions,
            out,
        } => {
            let header = if nested {
                Header::t5x_app(&version)
            } else {
                Header::t5x(&version)
            }
            .map_err(s)?;
            let blocks = build(
                &blocks,
                &named(&block_versions, "--block-version")?,
                &version,
            )?;
            let mut rom = Rom {
                header,
                blocks,
                trailer: if nested {
                    Vec::new()
                } else {
                    vec![0; TRAILER_LEN]
                },
            };
            let file = encode(&mut rom)?;
            write(&out, &file)?;
            report(&out, &rom, file.len());
        }
        YealinkCmd::Repack {
            rom: path,
            replace,
            drop,
            block_versions,
            version,
            out,
        } => {
            let mut rom =
                Rom::parse(&read(&path)?).map_err(|e| format!("{}: {e}", path.display()))?;
            for name in &drop {
                let i = rom
                    .blocks
                    .iter()
                    .position(|b| b.header.name.is(name))
                    .ok_or_else(|| format!("--drop {name:?}: no block of that name"))?;
                rom.blocks.remove(i);
            }
            for spec in &replace {
                let (name, file) = pair(spec, "--replace")?;
                rom.block_mut(name)
                    .ok_or_else(|| format!("--replace {spec:?}: no block {name:?}"))?
                    .set_plain(&read(Path::new(file))?)
                    .map_err(s)?;
            }
            for (name, version) in named(&block_versions, "--block-version")? {
                rom.block_mut(name)
                    .ok_or_else(|| format!("--block-version {name:?}: no block of that name"))?
                    .header
                    .version = Text::new(version).map_err(s)?;
            }
            if let Some(v) = version {
                rom.header.version = Text::new(&v).map_err(s)?;
            }
            let file = encode(&mut rom)?;
            write(&out, &file)?;
            report(&out, &rom, file.len());
        }
    }
    Ok(())
}

fn open(path: &Path) -> Res<Stream<'static>> {
    let file = File::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let source: Box<dyn Read> = Box::new(BufReader::new(file));
    RomReader::new(source).map_err(|e| format!("{}: {e}", path.display()))
}

/// Encodes `rom` and reads the result back, as a phone would.
fn encode(rom: &mut Rom) -> Res<Vec<u8>> {
    let file = rom.encode().map_err(s)?;
    Rom::parse(&file).map_err(s)?;
    Ok(file)
}

fn report(out: &Path, rom: &Rom, len: usize) {
    println!(
        "{}: {} {}, {}, {} blocks, {len:#x} bytes",
        out.display(),
        rom.header.device,
        rom.header.version,
        rom.header.crypto.name(),
        rom.blocks.len()
    );
}

/// `NAME` and the rest of `spec`, which the option `what` says holds
/// `NAME=...`.
fn pair<'a>(spec: &'a str, what: &str) -> Res<(&'a str, &'a str)> {
    spec.split_once('=')
        .ok_or_else(|| format!("bad {what} {spec:?} (expected NAME=...)"))
}

/// Each `NAME=...` of `specs`, which the option `what` holds.
fn named<'a>(specs: &'a [String], what: &str) -> Res<Vec<(&'a str, &'a str)>> {
    specs.iter().map(|spec| pair(spec, what)).collect()
}

/// The blocks `--block` describes, each through its cipher; `versions` are
/// `--block-version`'s.
fn build(specs: &[String], versions: &[(&str, &str)], version: &str) -> Res<Vec<Block>> {
    specs
        .iter()
        .map(|spec| {
            let bad = || format!("bad --block {spec:?} (expected TYPE:ID:CIPHER:NAME=FILE)");
            let (fields, file) = pair(spec, "--block")?;
            let parts: Vec<&str> = fields.split(':').collect();
            let [kind, id, cipher, name] = parts[..] else {
                return Err(bad());
            };
            let kind = Kind::from_name(kind).ok_or_else(bad)?;
            let id = parse_u32(id).map_err(|_| bad())?;
            let cipher = match cipher {
                "none" => BlockCipher::None,
                "lzma" => BlockCipher::Lzma,
                "cypher3" => BlockCipher::Cypher3,
                _ => return Err(bad()),
            };
            let block_version = versions
                .iter()
                .find(|(n, _)| *n == name)
                .map_or(version, |(_, v)| *v);
            Block::encoded(
                kind,
                id,
                name,
                block_version,
                cipher,
                &read(Path::new(file))?,
            )
            .map_err(s)
        })
        .collect()
}

/// A reader of a file, of a nested ROM, or of any other source: `walk` goes
/// into nested ROMs through readers of this one type.
type Stream<'a> = RomReader<Box<dyn Read + 'a>>;

/// Streams the ROM of `reader`, which `title` names: prints its header and
/// blocks and, with `dir`, writes each block to a file in it.
fn walk(reader: &mut Stream<'_>, title: &str, dir: Option<&Path>, depth: usize) -> Res<()> {
    if depth == NESTING {
        return Err(format!("ROMs nested more than {NESTING} deep"));
    }
    let pad = "  ".repeat(depth);
    let h = reader.header();
    let cids: Vec<String> = h
        .cids
        .iter()
        .filter(|&&c| c != 0)
        .map(|c| format!(" {c:#x}"))
        .collect();
    println!(
        "{pad}{title}{} (device {:#x}; also{}), OEM {}, version {}, flags {:#x}, {}, {} blocks, {:#x} bytes",
        h.device,
        h.device_id,
        cids.join(","),
        h.oem,
        h.version,
        h.flags,
        h.crypto.name(),
        h.blocks,
        h.length
    );
    while let Some(block) = reader.next_block().map_err(s)? {
        let name = block.name.to_string();
        let line = format!(
            "{pad}  {name}: {}, id {}, version {}, cipher {}, {:#x} bytes",
            block.kind, block.id, block.version, block.cipher, block.length
        );
        let file = format!("{}.bin", file_name(&name)?);
        match (dir, reader.is_nested().map_err(s)?) {
            // The nested ROM goes in the block's file as the block stores
            // it, and its blocks in a directory of the block's name.
            (Some(dir), true) => {
                let (path, inner) = (dir.join(&file), dir.join(file_name(&name)?));
                println!("{line} -> {}", path.display());
                copy(&mut *reader, &path)?;
                std::fs::create_dir_all(&inner).map_err(|e| format!("{}: {e}", inner.display()))?;
                walk(&mut open(&path)?, "", Some(&inner), depth + 1)?;
            }
            (None, true) => {
                println!("{line}, a ROM of its own:");
                if let Some(mut nested) = reader.nested_boxed().map_err(s)? {
                    walk(&mut nested, "", None, depth + 1)?;
                }
            }
            (dir, false) => {
                let mut plain = Decoded::new(&mut *reader, &block).map_err(s)?;
                let path = dir.map(|dir| dir.join(&file));
                // Reading to the block's end is what checks its checksum.
                let unpacked = match &path {
                    Some(path) => copy(&mut plain, path)?,
                    None => io::copy(&mut plain, &mut io::sink()).map_err(s)?,
                };
                let mut line = line;
                if unpacked as usize != block.length as usize {
                    line.push_str(&format!(", {unpacked:#x} unpacked"));
                }
                if let Some(path) = &path {
                    line.push_str(&format!(" -> {}", path.display()));
                }
                println!("{line}");
            }
        }
    }
    let trailer = reader.finish().map_err(s)?;
    if trailer != 0 {
        println!("{pad}trailer: {trailer:#x} bytes");
    }
    Ok(())
}

/// Copies `from` into a new file at `path`; how many bytes that was.
fn copy(mut from: impl Read, path: &Path) -> Res<u64> {
    let mut file = File::create(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let len = io::copy(&mut from, &mut file).map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(len)
}

/// A block's name, which the file carries and which becomes a file name
/// here.
fn file_name(name: &str) -> Res<&str> {
    let ok = !name.is_empty() && name != "." && name != ".." && !name.contains(['/', '\\', '\0']);
    ok.then_some(name)
        .ok_or_else(|| format!("block name {name:?} is not a file name"))
}
