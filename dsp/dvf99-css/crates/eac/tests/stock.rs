//! The canceller against stock's, block by block, on the scenarios of
//! `common/signals.rs`.  `tests/stock/` holds stock's results under
//! emulation: a block's status, `gain_lsp`, and `mic_snr`, and the CRC-32s
//! of its output and of the adaptive filter's error.

mod common;

use common::signals::{STOCK, Scenario};
use dvf99_css_eac::Eac;

fn crc(samples: &[i16]) -> u32 {
    let bytes: Vec<u8> = samples.iter().flat_map(|s| s.to_le_bytes()).collect();
    crc32fast::hash(&bytes)
}

fn check(sc: &Scenario) {
    let path = format!("{}/tests/stock/{}.txt", env!("CARGO_MANIFEST_DIR"), sc.name);
    let expected: Vec<Vec<String>> = std::fs::read_to_string(&path)
        .unwrap()
        .lines()
        .filter(|l| !l.starts_with('#'))
        .map(|l| l.split_whitespace().map(str::to_string).collect())
        .collect();
    assert_eq!(expected.len(), sc.blocks);
    let sig = sc.signals();
    let mut eac = Box::new(Eac::new());
    eac.reset(sc.rate, sc.mode, &sc.profile.params()).unwrap();
    let b = sc.block();
    let mut out = vec![0; b];
    for (i, want) in expected.iter().enumerate() {
        let s = i * b..(i + 1) * b;
        let r = eac.process(&sig.mic[s.clone()], &sig.far[s], &mut out);
        let got = [
            format!("{:#05x}", r.status),
            r.gain_lsp.to_string(),
            r.mic_snr.to_string(),
            format!("{:08x}", crc(&out)),
            format!("{:08x}", crc(eac.nlms_error())),
        ];
        assert_eq!(
            &got[..],
            &want[..],
            "{}, block {i}: status gain_lsp mic_snr crc(out) crc(error)",
            sc.name
        );
    }
}

#[test]
fn matches_stock() {
    for sc in STOCK {
        check(sc);
    }
}
