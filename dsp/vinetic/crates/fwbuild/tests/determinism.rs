//! Two builds of the firmware give the same images, and the images
//! disassemble to source that assembles back to the same images.

use std::path::PathBuf;
use std::process::Command;

use carmel::Symbols;
use carmel::source::{Options, lines};

#[test]
fn images_repeat_and_round_trip() {
    let dir = std::env::temp_dir().join(format!("fwbuild-repeat-{}", std::process::id()));
    let build = |n: u32| -> PathBuf {
        let out = dir.join(n.to_string());
        let run = Command::new(env!("CARGO_BIN_EXE_fwbuild"))
            .arg("--out")
            .arg(&out)
            .output()
            .unwrap();
        assert!(
            run.status.success(),
            "{}",
            String::from_utf8_lossy(&run.stderr)
        );
        out
    };
    let (a, b) = (build(1), build(2));
    for name in ["pram.bin", "dram.bin"] {
        assert!(
            std::fs::read(a.join(name)).unwrap() == std::fs::read(b.join(name)).unwrap(),
            "{name} differs between two builds"
        );
    }
    let pram = std::fs::read(a.join("pram.bin")).unwrap();
    let dram = std::fs::read(a.join("dram.bin")).unwrap();
    for pin_sizes in [false, true] {
        let text: String = lines(
            &pram,
            &dram,
            &mut Symbols::default(),
            &Options { pin_sizes },
        )
        .unwrap()
        .into_iter()
        .map(|l| l.text + "\n")
        .collect();
        let (new_pram, new_dram) = carmel::assemble(&text).unwrap();
        assert!(new_pram == pram, "PRAM differs after a round trip");
        assert!(new_dram == dram, "DRAM differs after a round trip");
    }
    std::fs::remove_dir_all(&dir).unwrap();
}
