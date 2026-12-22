//! A VVX's voice DSP image, from a stock `.sip.ld` of release 5.x.
//!
//! An image is a run of load records in the `.rodata` of the Application
//! element's `root/polyapp`: each record a little-endian address, a
//! little-endian byte count, and the bytes.  Some models' `polyapp` holds
//! several images back to back.  [`image`] returns the records as they
//! are, the format that the kernel's VPM driver loads.

use crate::{Res, s};
use object::{Object, ObjectSection};
use odp_vvx_boot::stock::{Element, word};
use std::io::Read;
use std::ops::Range;
use std::path::Path;

const POLYAPP: &str = "root/polyapp";

/// (start, bytes) of program RAM, data RAM, and the low DDR that the stock
/// kernel's loader takes.
const PRAM: (u32, u32) = (0x3080_0000, 0x2000);
const DRAM: (u32, u32) = (0x30a0_0000, 0x1_0000);
const DDR: (u32, u32) = (0, 0x40_0000);

/// Image `index` (in `.rodata` order) of the stock `.sip.ld` `file`, or its
/// one image, and the image's number of records.
pub fn image(file: &[u8], index: Option<usize>) -> Res<(Vec<u8>, usize)> {
    let polyapp = polyapp(application(file)?)?;
    let elf = object::File::parse(&*polyapp).map_err(|e| format!("{POLYAPP}: {e}"))?;
    let section = |name| {
        elf.section_by_name(name)
            .and_then(|s| s.data().ok())
            .ok_or_else(|| format!("{POLYAPP} has no {name}"))
    };
    let (rodata, text) = (section(".rodata")?, section(".text")?);
    let found = images(rodata);
    let (range, records) = match (index, &found[..]) {
        (None, [one]) => one,
        (None, _) => {
            return Err(format!(
                "{POLYAPP} holds {} DSP images, not one; give an index",
                found.len()
            ));
        }
        (Some(i), _) => found
            .get(i)
            .ok_or_else(|| format!("{POLYAPP} holds {} DSP images", found.len()))?,
    };
    // polyapp gives the DSP loader the image's length as a literal, which
    // confirms where the image ends.
    let len = (range.len() as u32).to_le_bytes();
    if !text.windows(4).any(|w| w == len) {
        return Err(format!(
            "{POLYAPP}'s .text has no literal of the image's length, {:#x}",
            range.len()
        ));
    }
    Ok((rodata[range.clone()].to_vec(), *records))
}

fn word_at(file: &[u8], at: usize) -> Res<usize> {
    file.get(at..at + 4)
        .map(|b| word(b, 0) as usize)
        .ok_or_else(|| format!("the word at {at:#x} lies past the file's end"))
}

fn element(file: &[u8], at: usize) -> Res<Element<'_>> {
    let e = Element::parse(file.get(at..).unwrap_or_default())
        .map_err(|e| format!("the element at {at:#x}: {e}"))?;
    match e.payload() {
        Some(_) => Ok(e),
        None => Err(format!("the element at {at:#x} runs past the file's end")),
    }
}

/// The payload of the Application element: in the top-level chain, or in
/// a Container's index.
fn application(file: &[u8]) -> Res<&[u8]> {
    let mut at = 0;
    loop {
        let e = element(file, at)?;
        if e.name() == b"Application" {
            return Ok(e.payload().unwrap_or_default());
        }
        if e.name() == b"Container" {
            let index = at + e.header_len() as usize;
            let mut entry = index;
            loop {
                let (offset, len, next) = (
                    word_at(file, entry)?,
                    word_at(file, entry + 4)?,
                    word_at(file, entry + 8)?,
                );
                let c = element(file, index + offset)?;
                if c.name() == b"Application" {
                    return Ok(c.payload().unwrap_or_default());
                }
                if next == 0 {
                    break;
                }
                entry += 12 + len;
            }
        }
        match word(e.header(), 0x1c) as usize {
            0 => return Err("the file has no Application element".into()),
            next => at += next,
        }
    }
}

fn polyapp(app: &[u8]) -> Res<Vec<u8>> {
    if app.starts_with(b"hsqs") {
        return Err(
            "the Application element is a 4.x SquashFS; only 5.x's xz tar file is supported".into(),
        );
    }
    let what = |e: std::io::Error| format!("the Application's xz tar file: {e}");
    let mut tar = tar::Archive::new(lzma_rust2::XzReader::new(app, true));
    for entry in tar.entries().map_err(what)? {
        let mut entry = entry.map_err(what)?;
        if entry.path().map_err(s)? == Path::new(POLYAPP) {
            let mut data = Vec::new();
            entry.read_to_end(&mut data).map_err(what)?;
            return Ok(data);
        }
    }
    Err(format!("the Application's tar file has no {POLYAPP}"))
}

/// The addresses of the run of records at `d[at..]`, and where the run
/// ends: before a record out of range, or before a program RAM record but
/// the first, which starts another image.
fn run(d: &[u8], mut at: usize) -> (Vec<u32>, usize) {
    let mut addrs = Vec::new();
    while let Some(r) = d.get(at..at + 8) {
        let (a, n) = (word(r, 0), word(r, 4));
        let end = u64::from(a) + u64::from(n);
        let fits = [PRAM, DRAM, DDR]
            .iter()
            .any(|&(b, len)| b <= a && end <= u64::from(b) + u64::from(len));
        if n == 0 || !fits || at + 8 + n as usize > d.len() || (a == PRAM.0 && !addrs.is_empty()) {
            break;
        }
        addrs.push(a);
        // A record with an odd count overlaps the next by a byte.
        at += 8 + (n & !1) as usize;
    }
    (addrs, at)
}

/// Each image in `d`, a run that loads both on-chip RAMs: its range and
/// its number of records.
fn images(d: &[u8]) -> Vec<(Range<usize>, usize)> {
    let mut found = Vec::new();
    let mut at = 0;
    while at + 8 <= d.len() {
        if word(d, at) == PRAM.0 {
            let (addrs, end) = run(d, at);
            if addrs.contains(&DRAM.0) {
                found.push((at..end, addrs.len()));
                at = end;
                continue;
            }
        }
        at += 1;
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(address: u32, len: u32) -> Vec<u8> {
        let mut r = [address.to_le_bytes(), len.to_le_bytes()].concat();
        r.resize(8 + len as usize, 0xaa);
        r
    }

    #[test]
    fn images_load_both_rams() {
        let mut d = vec![0x55; 16];
        // Program RAM only.
        d.extend(record(PRAM.0, 0x10));
        d.extend([0; 16]);
        let start = d.len();
        d.extend(record(PRAM.0, 0x20));
        d.extend(record(0x1_0000, 0x40));
        d.extend(record(DRAM.0, 0x30));
        let end = d.len();
        d.extend(record(0x4000_0000, 0x10));
        assert_eq!(images(&d), [(start..end, 3)]);
    }
}
