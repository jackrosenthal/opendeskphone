//! Blocks that a public document gives.

use crate::Block;

/// The low byte of an entry: send comfort noise (RFC 3389) in the
/// silences of a coder whose standard has no silence frames.
const SID: u16 = 0x80;

/// The payload types that each coder channel starts with, by coder type
/// from 2 (`COD_CH_*_ENC` of `drv_vinetic.h`): the received type in bits
/// 14..8, the sent type and `SID` in the low byte.  A coder with a static
/// type of RFC 3551, table 4, gets the type: PCMA 8, PCMU 0, G729 18, and
/// G723 4 for both rates.  The other coders have no default, since the
/// host assigns dynamic types per call (RFC 3551, section 3): they send
/// type 127 and receive type 13, comfort noise, which the receiver takes
/// before the table, so that the entry matches no packet.
fn payload_types() -> Vec<u16> {
    const UNASSIGNED: u16 = 13 << 8 | SID | 127;
    let entry = |coder: u16| match coder {
        2 => 8 << 8 | SID | 8,
        3 => SID,
        0x12 => 18 << 8 | 18,
        0x1c | 0x1d => 4 << 8 | 4,
        _ => UNASSIGNED,
    };
    (2..32).map(entry).collect()
}

pub fn blocks() -> Vec<Block> {
    vec![Block::new("payload type defaults", 0xB508, payload_types())]
}
