//! Blocks that a formula gives.

use crate::Block;

/// Samples at 8 kHz.
fn samples(tenths_of_ms: u16) -> u16 {
    tenths_of_ms * 8 / 10
}

/// Samples per packet by the PTE code of `ECMD_COD_CH` (`COD_CH_PTE_*` of
/// the driver's `drv_vinetic.h`).
fn packet_samples() -> Vec<u16> {
    // 5, 10, 20, 30, 5.5, 11, 40, and 60 ms.
    [50, 100, 200, 300, 55, 110, 400, 600]
        .into_iter()
        .map(samples)
        .collect()
}

/// Samples per frame by PTE code, for G.711 and G.726, whose standards
/// have no frame: the shortest frame of at least 2.5 ms that divides the
/// packet.
fn pte_frame_samples() -> Vec<u16> {
    let least = samples(25);
    packet_samples()
        .into_iter()
        .map(|packet| (least..=packet).find(|f| packet % f == 0).unwrap_or(packet))
        .collect()
}

/// Samples per frame by coder type (`COD_CH_*_ENC` of `drv_vinetic.h`):
/// the frame of the coder's standard, or 0.
fn frame_samples() -> Vec<u16> {
    const G729: usize = 0x12;
    const G729_E: usize = 0x13;
    const ILBC_152: usize = 0x1A;
    const ILBC_133: usize = 0x1B;
    const G723_53: usize = 0x1C;
    const G723_63: usize = 0x1D;
    let mut out = vec![0; 32];
    for (coder, tenths) in [
        (G729, 100),
        (G729_E, 100),
        (ILBC_152, 200),
        (ILBC_133, 300),
        (G723_53, 300),
        (G723_63, 300),
    ] {
        out[coder] = samples(tenths);
    }
    out
}

/// Bit rate · 0.32 per fax standard: silence, V.21, V.27ter at 2400 and
/// 4800 bit/s, V.29 at 7200 and 9600, and V.17 at 7200, 9600, 12000, and
/// 14400.
fn fax_rates() -> Vec<u16> {
    [0, 300, 2400, 4800, 7200, 9600, 7200, 9600, 12000, 14400]
        .into_iter()
        .map(|rate: u32| (rate * 8 / 25) as u16)
        .collect()
}

pub fn blocks() -> Vec<Block> {
    vec![
        Block::new("PTE packet samples", 0x42C6, packet_samples()),
        Block::new("PTE frame samples", 0x42CE, pte_frame_samples()),
        Block::new("coder frame samples", 0x439D, frame_samples()),
        Block::new("fax rates", 0xB4FE, fax_rates()),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames_divide_the_packet() {
        // 2.5 ms divides every packet time but 5.5 and 11 ms, which take
        // half of 5.5 ms.
        assert_eq!(pte_frame_samples(), [20, 20, 20, 20, 22, 22, 20, 20]);
    }
}
