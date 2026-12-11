use std::fmt::Write;
use std::path::{Path, PathBuf};

use object::elf::PT_LOAD;
use object::read::elf::{ElfFile32, ProgramHeader};

fn main() {
    let dir = std::env::var("CARGO_MANIFEST_DIR").unwrap();
    println!("cargo:rustc-link-search={dir}");
    println!("cargo:rustc-link-arg-bins=-Tlink.x");
    println!("cargo:rerun-if-changed=link.x");
    version(&dir);

    let out = PathBuf::from(std::env::var("OUT_DIR").unwrap());
    boot0(&out);
    let mut code = String::new();
    dsp(&mut code);
    bbd(&Path::new(&dir).join("../../../dsp/vinetic/bbd"), &mut code);
    std::fs::write(out.join("dsp.rs"), code).unwrap();
}

/// Passes the root workspace's version on as `ODP_SMOL_VERSION`.
fn version(dir: &str) {
    let root = Path::new(dir).join("../../../Cargo.toml");
    println!("cargo:rerun-if-changed={}", root.display());
    let manifest: toml::Table = std::fs::read_to_string(&root)
        .unwrap_or_else(|e| panic!("{}: {e}", root.display()))
        .parse()
        .unwrap();
    let version = manifest["workspace"]["package"]["version"]
        .as_str()
        .unwrap();
    println!("cargo:rustc-env=ODP_SMOL_VERSION={version}");
}

/// The DSP image from `ODP_SMOL_DSP_DIR`.
fn dsp(code: &mut String) {
    println!("cargo:rerun-if-env-changed=ODP_SMOL_DSP_DIR");
    let Ok(dir) = std::env::var("ODP_SMOL_DSP_DIR") else {
        panic!("ODP_SMOL_DSP_DIR is not set; .cargo/config.toml sets it");
    };
    for name in ["pram", "dram"] {
        let path = Path::new(&dir).join(format!("{name}.bin"));
        println!("cargo:rerun-if-changed={}", path.display());
        if !path.is_file() {
            panic!(
                "{} is missing: build the DSP firmware with `cargo run --release` in dsp/vinetic, \
                 or point ODP_SMOL_DSP_DIR at a directory holding pram.bin and dram.bin",
                path.display()
            );
        }
        let path = path.canonicalize().unwrap();
        writeln!(
            code,
            "pub static {}: &[u8] = include_bytes!({:?});",
            name.to_uppercase(),
            path.display().to_string()
        )
        .unwrap();
    }
}

/// One line-coefficient file per country in `dsp/vinetic/bbd`.
fn bbd(dir: &Path, code: &mut String) {
    println!("cargo:rerun-if-changed={}", dir.display());
    let mut files: Vec<_> = std::fs::read_dir(dir)
        .unwrap_or_else(|e| panic!("{}: {e}", dir.display()))
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|e| e == "bin"))
        .collect();
    files.sort();
    code.push_str("pub static COUNTRIES: &[Country] = &[\n");
    for path in &files {
        let stem = path.file_stem().unwrap().to_str().unwrap();
        writeln!(
            code,
            "    Country {{ code: {stem:?}, name: {:?} }},",
            country_name(stem)
        )
        .unwrap();
    }
    code.push_str("];\npub static BBD: &[&[u8]] = &[\n");
    for path in &files {
        writeln!(
            code,
            "    include_bytes!({:?}),",
            path.canonicalize().unwrap().display().to_string()
        )
        .unwrap();
    }
    code.push_str("];\n");
}

fn country_name(code: &str) -> String {
    match code {
        "australia-nz" => "Australia and New Zealand".into(),
        "uk" => "United Kingdom".into(),
        "usa" => "United States".into(),
        c => {
            let mut s = c.to_string();
            s[..1].make_ascii_uppercase();
            s
        }
    }
}

/// boot0's boot sector image, from the ELF at `ODP_SMOL_BOOT0`, as
/// `boot0.bin` in `out`: the ELF's loaded bytes at their flash addresses.
fn boot0(out: &Path) {
    println!("cargo:rerun-if-env-changed=ODP_SMOL_BOOT0");
    let Ok(path) = std::env::var("ODP_SMOL_BOOT0") else {
        panic!("ODP_SMOL_BOOT0 is not set; .cargo/config.toml sets it");
    };
    println!("cargo:rerun-if-changed={path}");
    let data = std::fs::read(&path).unwrap_or_else(|e| {
        panic!(
            "{path}: {e}: build boot0 with `cargo build --release` in smol/boards/ht5xx-boot0, \
             or point ODP_SMOL_BOOT0 at its ELF"
        )
    });
    let elf =
        ElfFile32::<object::Endianness>::parse(&*data).unwrap_or_else(|e| panic!("{path}: {e}"));
    let e = elf.endian();
    let segments: Vec<_> = elf
        .elf_program_headers()
        .iter()
        .filter(|p| p.p_type(e) == PT_LOAD && p.p_filesz(e) > 0)
        .collect();
    let base = segments.iter().map(|p| p.p_paddr(e)).min().unwrap();
    let end = segments
        .iter()
        .map(|p| p.p_paddr(e) + p.p_filesz(e))
        .max()
        .unwrap();
    let mut image = vec![0; (end - base) as usize];
    for p in segments {
        let at = (p.p_paddr(e) - base) as usize;
        let bytes = p.data(e, &*data).unwrap();
        image[at..at + bytes.len()].copy_from_slice(bytes);
    }
    let id = &image[0x10..0x1C];
    assert!(
        &id[..4] == b"ODP0"
            && u32::from_le_bytes(id[8..].try_into().unwrap()) as usize == image.len(),
        "{path}: not a boot0 image"
    );
    std::fs::write(out.join("boot0.bin"), image).unwrap();
}
