//! Stock firmware from `$HT5XX_FIRMWARE_DIR`: every bundle (`<stem>fw.bin`)
//! and update file (`<stem>*a.bin`) below it, for each model.  The 2010
//! files without the `a`, for the older partition layout, are another
//! format and are left out.  The files stay outside the repository;
//! without the variable these tests pass without checking.

use opendeskphone_ht5xx_image::gs::{self, ID_CORE};
use opendeskphone_ht5xx_image::{MODELS, Model, stock, uimage};
use std::path::{Path, PathBuf};

/// Each stock file, and the model its name is for.
fn stock_files() -> Vec<(PathBuf, &'static Model)> {
    let Some(dir) = std::env::var_os("HT5XX_FIRMWARE_DIR") else {
        eprintln!("HT5XX_FIRMWARE_DIR is not set; skipping");
        return Vec::new();
    };
    let mut out = Vec::new();
    let mut dirs = vec![PathBuf::from(dir)];
    while let Some(d) = dirs.pop() {
        for e in std::fs::read_dir(d).unwrap() {
            let e = e.unwrap();
            let p = e.path();
            if e.file_type().unwrap().is_dir() {
                dirs.push(p);
                continue;
            }
            let Some(n) = p.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            let model = MODELS
                .iter()
                .find(|m| n == m.file_name() || n.starts_with(m.stem) && n.ends_with("a.bin"));
            if let Some(model) = model {
                out.push((p, model));
            }
        }
    }
    assert!(!out.is_empty(), "no stock files under HT5XX_FIRMWARE_DIR");
    out
}

/// Checks a bundle as odp-smol does before installing stock firmware on a
/// board with `key`.
fn collect(data: &[u8], key: u16) -> Result<stock::Stock, stock::Error> {
    let mut reader = gs::BundleReader::default();
    let mut input = data;
    let mut collector = stock::Collector::new(key);
    while let Some(part) = reader.next(&mut input).unwrap() {
        match part {
            gs::Part::File { name, header } => collector.file(name, header)?,
            gs::Part::Image(bytes) => collector.push(bytes),
        }
    }
    reader.finish().unwrap();
    collector.finish()
}

/// Decrypts, checks, and re-encrypts one update file.
fn check_file(path: &Path, model: &Model, name: &str, data: &[u8]) -> gs::ImageHeader {
    let (h, body) = gs::decrypt_file(data).unwrap_or_else(|e| panic!("{path:?} {name}: {e}"));
    assert_eq!(h.model_key, model.key, "{name}");
    assert_eq!(h.fw_ver_mask, 0x0003, "{name}");
    assert_eq!(
        gs::encrypt_file(&h, &body),
        data,
        "{path:?} {name}: re-encryption differs"
    );
    if h.id == ID_CORE {
        let (u, _) = uimage::parse(&body).unwrap_or_else(|e| panic!("{name}: {e}"));
        assert_eq!(u.comp, uimage::COMP_LZMA);
    }
    h
}

#[test]
fn stock_files_decrypt_and_reencrypt() {
    for (path, model) in stock_files() {
        let data = std::fs::read(&path).unwrap();
        if gs::is_bundle(&data) {
            let entries = gs::unpack_bundle(&data).unwrap();
            assert!(entries.iter().any(|e| e.name.contains("boot")));
            assert!(entries.iter().any(|e| e.name.contains("prog")));
            for e in &entries {
                let h = check_file(&path, model, &e.name, e.data);
                assert_eq!(h.version, e.version, "{path:?} {}", e.name);
                assert_eq!(h.size_used, e.actual_size, "{path:?} {}", e.name);
            }
            let files: Vec<_> = entries
                .iter()
                .map(|e| (e.index, e.name.as_str(), e.data))
                .collect();
            assert_eq!(gs::pack_bundle(&files).unwrap(), data, "{path:?}: repacked");
            for board in &MODELS {
                let collected = collect(&data, board.key);
                if board == model {
                    collected.unwrap_or_else(|e| panic!("{path:?}: {e}"));
                } else {
                    assert_eq!(collected.err(), Some(stock::Error::Model(model.key)));
                }
            }
        } else {
            let name = path.file_name().unwrap().to_str().unwrap();
            check_file(&path, model, name, &data);
        }
    }
}
