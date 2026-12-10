//! Jitter buffer: the frame store in data page 2, and the packet functions
//! of G.711 and G.726, which fill the store.

use crate::data::{DecCtrl, FRAME_SCRATCH, JB_FRAME_STORE};
use crate::jb::{JbState, Node};
use crate::jb_put::jb_node_alloc;
use crate::mem::{page_read, page_write};

/// Words of a frame.
pub const FRAME_WORDS: usize = 40;
/// The data page of the store.
const PAGE: u16 = 2;

fn slot_ptr(slot: u16, channel: u16) -> *mut u16 {
    let word = channel
        .wrapping_mul(0x320)
        .wrapping_add(slot.wrapping_mul(FRAME_WORDS as u16));
    JB_FRAME_STORE.wrapping_add(word as usize)
}

/// Copy the frame in `slot` of the channel to `dst`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn jb_frame_store_read(dst: *mut u16, slot: u16, channel: u16) {
    unsafe { page_read(PAGE, dst, slot_ptr(slot, channel), FRAME_WORDS as u16) }
}

/// Copy `words` words, rounded up to an even count, from
/// `src` into `slot` of the channel, at most the slot's 40 words.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn jb_frame_store_write(
    src: *const u16,
    slot: u16,
    channel: u16,
    words: u16,
) {
    let even = ((words.wrapping_add(1) as i16 >> 1) as u16).min(FRAME_WORDS as u16 / 2);
    unsafe { page_write(PAGE, slot_ptr(slot, channel), src, even.wrapping_mul(2)) }
}

/// Move `len` bytes of the packet's G.711 payload into the
/// first free node's frame.  `rest` is the count of bytes that the packet
/// has left, this frame included; the packet's last frame ends the node
/// chain.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dec_g711_store_frame(ctx: *mut DecCtrl, len: u16, rest: u16) {
    unsafe {
        let jb = (*ctx).jb.get();
        let node = take_node(jb, len);
        let src = (*jb).payload.get();
        let scratch = FRAME_SCRATCH.cast::<u16>();
        let mut words = (len >> 1) as usize;
        for i in 0..words {
            *scratch.add(i) = *src.add(i);
        }
        if len & 1 != 0 {
            // The last byte of an odd length goes to the low byte.
            *scratch.add(words) = *src.add(words) >> 8;
            words += 1;
        }
        (*jb).payload.set(src.add(words));
        put_frame(ctx, node, len, rest);
    }
}

/// Take the first free node for a frame of `len` units.
pub(crate) unsafe fn take_node(jb: *mut JbState, len: u16) -> *mut Node {
    unsafe {
        let node = (*jb).free.get();
        (*jb).free.set((*node).next.get());
        (*node).slot_len = (*node).slot_len & 0xff00 | len;
        node
    }
}

/// Write the scratch frame of `len` bytes to the node's slot.
unsafe fn put_frame(ctx: *mut DecCtrl, node: *mut Node, len: u16, rest: u16) {
    unsafe {
        jb_frame_store_write(
            FRAME_SCRATCH.cast(),
            (*node).slot_len >> 8,
            (*ctx).channel,
            len.wrapping_add(1) >> 1,
        );
        if rest == len {
            (*node).next.set(core::ptr::null_mut());
        }
    }
}

/// Bytes or codes of a full frame, and of the first frame when the rest
/// would be shorter than 20.
const FRAME_UNITS: u16 = 80;
const SHORT_FRAME_UNITS: u16 = 60;

/// Store `total` bytes of G.711, or codes of G.726, as frames of 80 at
/// most; false when the nodes run out, with the free list as before.
/// The caller has checked that a node is free.
unsafe fn store_split(ctx: *mut DecCtrl, first: *mut Node, total: u16, g726: bool) -> bool {
    unsafe {
        let jb = (*ctx).jb.get();
        let mut rest = total;
        loop {
            let len = if rest > 100 {
                FRAME_UNITS
            } else if rest > FRAME_UNITS {
                SHORT_FRAME_UNITS
            } else {
                rest
            };
            let node = (*jb).free.get();
            if g726 {
                dec_g726_store_frame(ctx, len, rest);
            } else {
                dec_g711_store_frame(ctx, len, rest);
            }
            rest -= len;
            if rest == 0 {
                return true;
            }
            if jb_node_alloc(jb, node) != 0 {
                (*jb).free.set(first);
                (*jb).rx_error = 1;
                return false;
            }
        }
    }
}

/// The node that the packet's first frame gets: the free list's head, or
/// the head of the played nodes, which `jb_node_alloc` makes the free
/// list.
unsafe fn first_node(jb: *mut JbState) -> *mut Node {
    unsafe {
        if (*jb).free.is_null() {
            (*jb).released.get()
        } else {
            (*jb).free.get()
        }
    }
}

fn samples_valid(samples: u16) -> bool {
    (8..=480).contains(&(samples as i16))
}

/// The packet function of G.711.  Stores the payload of 8
/// to 480 bytes as frames, and reports in `rx_error` and `frame_samples`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rx_g711_packet_to_jb(ctx: *mut DecCtrl) {
    unsafe {
        let jb = (*ctx).jb.get();
        let first = first_node(jb);
        let len = (*jb).payload_len;
        if !samples_valid(len) {
            (*jb).rx_error = 2;
        } else if jb_node_alloc(jb, (*jb).free.get()) != 0 {
            (*jb).rx_error = 1;
        } else {
            (*jb).frame_samples = len;
            store_split(ctx, first, len, false);
        }
    }
}

/// As `dec_g711_store_frame` for `len` codes of G.726,
/// which the frame holds as one code per byte.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dec_g726_store_frame(ctx: *mut DecCtrl, len: u16, rest: u16) {
    unsafe {
        let jb = (*ctx).jb.get();
        let node = take_node(jb, len);
        match (*jb).coder & 3 {
            0 => g726_unpack_16k(jb, len, ctx),
            1 => g726_unpack_24k(jb, len, ctx),
            2 => g726_unpack_32k(jb, len, ctx),
            _ => g726_unpack_40k(jb, len, ctx),
        }
        put_frame(ctx, node, len, rest);
    }
}

/// Runs `$body` with `$i` bound to each of 0 to 7 below `$n`.  Every use
/// has constant bounds, so the code that remains has constant shifts.
macro_rules! unrolled {
    ($i:ident < $n:expr, $body:block) => {
        unrolled!(@ $i < $n, $body, 0 1 2 3 4 5 6 7)
    };
    (@ $i:ident < $n:expr, $body:block, $($k:literal)*) => {
        $(if $k < $n {
            let $i: u32 = $k;
            $body
        })*
    };
}

/// The code of `BITS` bits that starts at bit `at` of the stream in `w`.
/// The stream takes the bytes of the words high byte first, and each byte
/// from its most significant bit (AAL2) or from its least significant one
/// (RTP).
#[inline(always)]
fn code<const BITS: u32, const MSB: bool>(w: &[u16; 8], at: u32) -> u16 {
    let v = if MSB {
        let k = (at / 16) as usize;
        let end = at % 16 + BITS;
        if end <= 16 {
            w[k] >> (16 - end)
        } else {
            w[k] << (end - 16) | w[k + 1] >> (32 - end)
        }
    } else {
        let byte = |k: u32| {
            let word = w[(k / 2) as usize];
            if k.is_multiple_of(2) {
                word >> 8
            } else {
                word & 0xff
            }
        };
        let s = at % 8;
        if s + BITS <= 8 {
            byte(at / 8) >> s
        } else {
            byte(at / 8) >> s | byte(at / 8 + 1) << (8 - s)
        }
    };
    v & ((1u16 << BITS) - 1)
}

/// Unpack `pairs` pairs of codes of `BITS` bits from the stream that
/// starts at bit `offset` of the `words` words at `src`.
#[inline(always)]
unsafe fn unpack_pairs<const BITS: u32, const MSB: bool>(
    src: *const u16,
    words: u32,
    offset: u32,
    pairs: u32,
    dst: *mut u16,
) {
    unsafe {
        // Loaded before the stores, which might alias the payload.
        let mut w = [0u16; 8];
        unrolled!(k < words, {
            w[k as usize] = *src.add(k as usize);
        });
        unrolled!(j < pairs, {
            let first = code::<BITS, MSB>(&w, offset + 2 * j * BITS);
            let second = code::<BITS, MSB>(&w, offset + (2 * j + 1) * BITS);
            *dst.add(j as usize) = first | second << 8;
        });
    }
}

/// Unpack `count` codes of `BITS` bits into the scratch frame, two codes
/// per word with the first in the low byte, in groups of `GROUP` codes, the
/// fewest that fill whole bytes.  A count that is not a whole count of
/// groups is rounded down.  `rx_error` is 1 while the stream stands at the
/// low byte of a word.
#[inline(always)]
unsafe fn unpack<const BITS: u32, const MSB: bool, const GROUP: u16>(jb: *mut JbState, count: u16) {
    unsafe {
        let group = u32::from(GROUP);
        // An odd count of bytes: 1, 3, or 5.
        let bytes = group * BITS / 8;
        let words = bytes.div_ceil(2);
        let mut src = (*jb).payload.get().cast_const();
        let mut dst = FRAME_SCRATCH.cast::<u16>();
        let mut groups = count / GROUP;
        let mut low = (*jb).rx_error != 0;
        if bytes == 3 {
            // One body for both places of a group: a window of two words,
            // shifted left by 8 bits for a group from a low byte.
            let mut shift = if low { 8u32 } else { 0 };
            while groups != 0 {
                let x = (u32::from(*src) << 16 | u32::from(*src.add(1))) << shift;
                let w = [(x >> 16) as u16, x as u16, 0, 0, 0, 0, 0, 0];
                unrolled!(j < 4, {
                    let first = code::<BITS, MSB>(&w, 2 * j * BITS);
                    *dst.add(j as usize) = first | code::<BITS, MSB>(&w, (2 * j + 1) * BITS) << 8;
                });
                src = src.add((1 + shift / 8) as usize);
                shift ^= 8;
                dst = dst.add(4);
                groups -= 1;
            }
            low = shift != 0;
        } else {
            // Two groups take whole words.  A group from a low byte ends at
            // the end of a word.
            if low && groups != 0 {
                unpack_pairs::<BITS, MSB>(src, words, 8, group / 2, dst);
                src = src.add(words as usize);
                dst = dst.add((group / 2) as usize);
                groups -= 1;
                low = false;
            }
            let mut passes = groups / 2;
            while passes != 0 {
                unpack_pairs::<BITS, MSB>(src, bytes, 0, group, dst);
                src = src.add(bytes as usize);
                dst = dst.add(group as usize);
                passes -= 1;
            }
            if groups & 1 != 0 {
                unpack_pairs::<BITS, MSB>(src, words, 0, group / 2, dst);
                src = src.add((bytes / 2) as usize);
                low = true;
            }
        }
        (*jb).payload.set(src.cast_mut());
        (*jb).rx_error = u16::from(low);
    }
}

/// Bit 15 of the decoder's command word: the codes of a byte start at its
/// most significant bit (AAL2), not at its least significant (RTP).
unsafe fn msb_first(ctx: *const DecCtrl) -> bool {
    unsafe { (*ctx).cmd_word3 & 0x8000 != 0 }
}

/// 0x280A, 0x28D0, and 0x2906, the entries of the table at
/// 0x4315: unpack `count` codes of 2, 3, 4, and 5 bits as `unpack` does;
/// `bindings.toml` has the registers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn g726_unpack_16k(jb: *mut JbState, count: u16, ctx: *mut DecCtrl) {
    unsafe {
        match msb_first(ctx) {
            true => unpack::<2, true, 4>(jb, count),
            false => unpack::<2, false, 4>(jb, count),
        }
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn g726_unpack_24k(jb: *mut JbState, count: u16, ctx: *mut DecCtrl) {
    unsafe {
        match msb_first(ctx) {
            true => unpack::<3, true, 8>(jb, count),
            false => unpack::<3, false, 8>(jb, count),
        }
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn g726_unpack_32k(jb: *mut JbState, count: u16, ctx: *mut DecCtrl) {
    unsafe {
        match msb_first(ctx) {
            true => unpack::<4, true, 2>(jb, count),
            false => unpack::<4, false, 2>(jb, count),
        }
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn g726_unpack_40k(jb: *mut JbState, count: u16, ctx: *mut DecCtrl) {
    unsafe {
        match msb_first(ctx) {
            true => unpack::<5, true, 8>(jb, count),
            false => unpack::<5, false, 8>(jb, count),
        }
    }
}

/// Samples of a G.726 payload of `len` bytes, or `None` when the payload
/// is not a whole count of 40 samples at 24 or 40 kbit/s.
fn g726_samples(rate: u16, len: u16) -> Option<u16> {
    match rate {
        0 => Some(len << 2),
        2 => Some(len << 1),
        _ => {
            let bytes = if rate == 1 { 15 } else { 25 };
            let mut left = len as i16;
            let mut samples = 0u16;
            while left > 0 {
                left -= bytes;
                samples = samples.wrapping_add(40);
            }
            (left == 0).then_some(samples)
        }
    }
}

/// The packet function of G.726.  As `rx_g711_packet_to_jb`,
/// with `rx_error` 3 for a payload that is not a whole count of frames.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rx_g726_packet_to_jb(ctx: *mut DecCtrl) {
    unsafe {
        let jb = (*ctx).jb.get();
        let first = first_node(jb);
        (*jb).rx_error = 0;
        if jb_node_alloc(jb, (*jb).free.get()) != 0 {
            (*jb).rx_error = 1;
            return;
        }
        let Some(samples) = g726_samples((*jb).coder & 3, (*jb).payload_len) else {
            (*jb).rx_error = 3;
            return;
        };
        if !samples_valid(samples) {
            (*jb).rx_error = 2;
            return;
        }
        (*jb).frame_samples = samples;
        if store_split(ctx, first, samples, true) {
            // The unpacking leaves its place in the stream here.
            (*jb).rx_error = 0;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mem::{at, host};

    #[test]
    fn frames_go_to_the_slot_of_the_channel() {
        let _mem = host::fresh();
        let frame: Vec<u16> = (1..=40).collect();
        host::poke(0x42ed, &frame);
        let slot = 0x7380 + 2 * 0x320 + 19 * 40;
        host::poke(slot + 6, &[0x99]);
        unsafe { jb_frame_store_write(at(0x42ed), 19, 2, 5) };
        // Five words round up to six.
        assert_eq!(host::peeks(slot, 7), [1, 2, 3, 4, 5, 6, 0x99]);
        host::poke(slot, &frame);
        unsafe { jb_frame_store_read(at(0x5000), 19, 2) };
        assert_eq!(host::peeks(0x5000, 41), [frame, vec![0]].concat());
        // A count past the slot writes the slot only.
        host::poke(slot + 40, &[0x99]);
        unsafe { jb_frame_store_write(at(0x42ed), 19, 2, 0x50) };
        assert_eq!(host::peek(slot + 40), 0x99);
    }

    const CTX: u16 = 0x5000;
    const JB: u16 = 0x5100;
    const NODES: u16 = 0x5300;
    const PAYLOAD: u16 = 0x5400;
    const SCRATCH: u16 = 0x42ed;
    const CHANNEL: u16 = 1;

    /// A decoder of channel 1 with `free` nodes in the free list, slots
    /// from 3, and a payload of `bytes`.
    fn packet(free: u16, coder: u16, bytes: &[u8]) -> *mut DecCtrl {
        host::poke(CTX, &[JB]);
        host::poke(CTX + 0x13, &[CHANNEL]);
        for i in 0..free {
            let next = if i + 1 < free { NODES + 2 * (i + 1) } else { 0 };
            host::poke(NODES + 2 * i, &[(3 + i) << 8 | 0x77, next]);
        }
        host::poke(JB + 0xe, &[if free == 0 { 0 } else { NODES }]);
        host::poke(JB + 0x20, &[0]);
        host::poke(JB + 0x23, &[coder]);
        host::poke(JB + 0x27, &[bytes.len() as u16, PAYLOAD]);
        for (i, pair) in bytes.chunks(2).enumerate() {
            let low = pair.get(1).copied().unwrap_or(0xee);
            host::poke(
                PAYLOAD + i as u16,
                &[u16::from(pair[0]) << 8 | u16::from(low)],
            );
        }
        at(CTX)
    }

    fn slot(index: u16) -> u16 {
        0x7380 + CHANNEL * 0x320 + index * 40
    }

    /// Length byte and successor of each node.
    fn nodes(count: u16) -> Vec<(u16, u16)> {
        (0..count)
            .map(|i| {
                (
                    host::peek(NODES + 2 * i) & 0xff,
                    host::peek(NODES + 2 * i + 1),
                )
            })
            .collect()
    }

    #[test]
    fn g711_payload_of_an_odd_length() {
        let _mem = host::fresh();
        let ctx = packet(2, 3, &[1, 2, 3, 4, 5, 6, 7, 8, 9]);
        unsafe { rx_g711_packet_to_jb(ctx) };
        assert_eq!(
            host::peeks(slot(3), 5),
            [0x0102, 0x0304, 0x0506, 0x0708, 0x0009]
        );
        // The node leaves the free list and ends the packet's chain.
        assert_eq!(nodes(2), [(9, 0), (0x77, 0)]);
        assert_eq!(host::peeks(JB + 0xe, 1), [NODES + 2]);
        assert_eq!(host::peeks(JB + 0x28, 2), [PAYLOAD + 5, 9]);
        assert_eq!(host::peek(JB + 0x20), 0);
    }

    #[test]
    fn g711_frames_of_a_long_payload() {
        let _mem = host::fresh();
        let bytes: Vec<u8> = (0..181).map(|i| i as u8).collect();
        let ctx = packet(4, 3, &bytes);
        unsafe { rx_g711_packet_to_jb(ctx) };
        assert_eq!(
            nodes(4),
            [(80, NODES + 2), (80, NODES + 4), (21, 0), (0x77, 0)]
        );
        assert_eq!(host::peek(slot(4)), 80 << 8 | 81);
        assert_eq!(host::peek(slot(5) + 10), 180);

        // A rest of 81 to 100 bytes makes frames of 60 and the rest.
        let ctx = packet(4, 3, &bytes[..100]);
        unsafe { rx_g711_packet_to_jb(ctx) };
        assert_eq!(nodes(3), [(60, NODES + 2), (40, 0), (0x77, NODES + 6)]);
        assert_eq!(host::peek(slot(4)), 60 << 8 | 61);
    }

    #[test]
    fn g711_refusals() {
        let _mem = host::fresh();
        for len in [7, 481] {
            let ctx = packet(2, 3, &vec![0; len]);
            unsafe { rx_g711_packet_to_jb(ctx) };
            assert_eq!((host::peek(JB + 0x20), host::peek(JB + 0xe)), (2, NODES));
        }
        let ctx = packet(0, 3, &[0; 8]);
        unsafe { rx_g711_packet_to_jb(ctx) };
        assert_eq!(host::peek(JB + 0x20), 1);

        // Two nodes for three frames: the free list gets the nodes back.
        let ctx = packet(2, 3, &[0; 200]);
        unsafe { rx_g711_packet_to_jb(ctx) };
        assert_eq!((host::peek(JB + 0x20), host::peek(JB + 0xe)), (1, NODES));
        assert_eq!(nodes(2), [(80, NODES + 2), (80, 0)]);
    }

    #[test]
    fn g711_takes_the_played_nodes_when_the_free_list_ends() {
        let _mem = host::fresh();
        let ctx = packet(1, 3, &[0; 120]);
        // Node 1 is the list of played nodes.
        host::poke(NODES + 2, &[0x0977, 0]);
        host::poke(JB + 0xf, &[NODES + 2, NODES + 2]);
        unsafe { rx_g711_packet_to_jb(ctx) };
        assert_eq!(nodes(2), [(80, NODES + 2), (40, 0)]);
        assert_eq!(host::peeks(JB + 0xe, 3), [0, 0, 0]);
        assert_eq!(host::peek(JB + 0x20), 0);
    }

    /// The codes of whole groups of `bytes`, as the ROM routines take
    /// them: a group of bytes is one number, and the codes are its fields.
    fn codes(bytes: &[u8], bits: u32, group: usize, msb_first: bool) -> Vec<u16> {
        let mut out = Vec::new();
        for group in bytes.chunks_exact(group) {
            let width = 8 * group.len() as u32;
            let fold = |acc: u64, b: &u8| acc << 8 | u64::from(*b);
            let value = if msb_first {
                group.iter().fold(0, fold)
            } else {
                group.iter().rev().fold(0, fold)
            };
            for i in 0..width / bits {
                let shift = if msb_first {
                    width - bits * (i + 1)
                } else {
                    bits * i
                };
                out.push((value >> shift) as u16 & ((1 << bits) - 1));
            }
        }
        out
    }

    fn scratch_codes(count: usize) -> Vec<u16> {
        host::peeks(SCRATCH, count.div_ceil(2) as u16)
            .iter()
            .flat_map(|w| [w & 0xff, w >> 8])
            .take(count)
            .collect()
    }

    #[test]
    fn g726_codes_of_each_rate_and_order() {
        let _mem = host::fresh();
        let bytes: Vec<u8> = (0..120u32).map(|i| (i * 0x9d + 0x35) as u8).collect();
        type Entry = unsafe extern "C" fn(*mut JbState, u16, *mut DecCtrl);
        let rates: [(Entry, u32, usize); 4] = [
            (g726_unpack_16k, 2, 1),
            (g726_unpack_24k, 3, 3),
            (g726_unpack_32k, 4, 1),
            (g726_unpack_40k, 5, 5),
        ];
        for (entry, bits, group) in rates {
            for msb_first in [false, true] {
                let ctx = packet(1, 2, &bytes);
                host::poke(CTX + 6, &[if msb_first { 0x8000 } else { 0 }]);
                let expected = codes(&bytes, bits, group, msb_first);
                let per_group = 8 * group / bits as usize;
                // Frames of whole and odd counts of groups go on in the
                // stream, from a high or a low byte; a count is rounded
                // down to whole groups.
                let mut done = 0;
                for groups in [5, 1, 2, 3, 0, 4, 1, 1] {
                    let count = groups * per_group;
                    unsafe { entry(at(JB), (count + per_group - 1) as u16, ctx) };
                    let what = format!("{bits} {msb_first} {done}");
                    assert_eq!(scratch_codes(count), expected[done..done + count], "{what}");
                    done += count;
                    let taken = done * bits as usize / 8;
                    assert_eq!(host::peek(JB + 0x20), (taken % 2) as u16, "{what}");
                    assert_eq!(host::peek(JB + 0x28), PAYLOAD + (taken / 2) as u16);
                }
            }
        }
    }

    #[test]
    fn g726_packet_lengths() {
        let _mem = host::fresh();
        let run = |coder: u16, len: usize| {
            let ctx = packet(6, coder, &vec![0x1b; len]);
            unsafe { rx_g726_packet_to_jb(ctx) };
            (host::peek(JB + 0x20), host::peek(JB + 0x29))
        };
        // 16 kbit/s: four samples per byte.
        assert_eq!(run(4, 40), (0, 160));
        assert_eq!(nodes(3), [(80, NODES + 2), (80, 0), (0x77, NODES + 6)]);
        assert_eq!(run(4, 1).0, 2);
        // 24 and 40 kbit/s: 40 samples in 15 and 25 bytes.
        assert_eq!(run(5, 30), (0, 80));
        assert_eq!(run(5, 31).0, 3);
        assert_eq!(run(7, 75), (0, 120));
        assert_eq!(nodes(3), [(80, NODES + 2), (40, 0), (0x77, NODES + 6)]);
        assert_eq!(run(7, 26).0, 3);
        // 32 kbit/s: two samples per byte, and at most 480.
        assert_eq!(run(6, 45), (0, 90));
        assert_eq!(nodes(3), [(60, NODES + 2), (30, 0), (0x77, NODES + 6)]);
        assert_eq!(run(6, 241).0, 2);
    }

    #[test]
    fn g726_32k_payload_of_an_odd_length_keeps_its_last_byte() {
        let _mem = host::fresh();
        let ctx = packet(1, 6, &[0x21, 0x43, 0x65, 0x87, 0xa9]);
        host::poke(SCRATCH + 4, &[0x5555]);
        unsafe { rx_g726_packet_to_jb(ctx) };
        assert_eq!(
            host::peeks(slot(3), 5),
            [0x0201, 0x0403, 0x0605, 0x0807, 0x0a09]
        );
        assert_eq!(host::peek(JB + 0x20), 0);
    }
}
