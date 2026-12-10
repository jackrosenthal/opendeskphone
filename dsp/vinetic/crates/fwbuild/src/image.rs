//! A download image as segments.

use std::collections::BTreeMap;
use std::ops::Range;

use carmel::Segment;
use carmel::blob::Memory;

/// The first program address that does not run downloaded code.
pub const CODE_LIMIT: u32 = 0x8000;

/// The program addresses that a segment covers.
pub fn span(seg: &Segment) -> Range<u32> {
    seg.addr..seg.addr + Memory::Pram.step(seg.words.len())
}

/// Program segments in address order, a segment that starts where
/// another ends joined to that one.
pub fn join(segs: impl IntoIterator<Item = Segment>) -> Vec<Segment> {
    let mut sorted: Vec<Segment> = segs.into_iter().filter(|s| !s.words.is_empty()).collect();
    sorted.sort_by_key(|s| s.addr);
    let mut out: Vec<Segment> = Vec::new();
    for seg in sorted {
        match out.last_mut() {
            Some(prev) if span(prev).end == seg.addr => prev.words.extend(seg.words),
            _ => out.push(seg),
        }
    }
    out
}

/// Data segments of runs of consecutive addresses.
pub fn data_segments(words: &BTreeMap<u32, u16>) -> Vec<Segment> {
    let mut out: Vec<Segment> = Vec::new();
    for (&addr, &word) in words {
        match out.last_mut() {
            Some(seg) if seg.addr + seg.words.len() as u32 == addr => seg.words.push(word),
            _ => out.push(Segment {
                addr,
                words: vec![word],
            }),
        }
    }
    out
}

/// Runs of consecutive addresses, as ranges.
pub fn runs(addrs: impl IntoIterator<Item = u32>) -> Vec<Range<u32>> {
    let mut out: Vec<Range<u32>> = Vec::new();
    for a in addrs {
        match out.last_mut() {
            Some(r) if r.end == a => r.end = a + 1,
            _ => out.push(a..a + 1),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn neighbors_join() {
        let seg = |addr, n| Segment {
            addr,
            words: vec![0; n],
        };
        let joined = join([seg(0x10, 3), seg(0, 3), seg(2, 3), seg(0x20, 0)]);
        let shape: Vec<_> = joined.iter().map(|s| (s.addr, s.words.len())).collect();
        assert_eq!(shape, [(0, 6), (0x10, 3)]);
    }
}
