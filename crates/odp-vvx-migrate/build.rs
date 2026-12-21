//! Embeds the RAM-boot module, `odp_vvx_ramboot.ko`: the file
//! `ODP_VVX_RAMBOOT` names, or one built here from `ramboot/` with Clang
//! (`CLANG`, else `clang`) and `ld.lld -r` (`LD_LLD`, else `ld.lld`, else
//! the toolchain's `rust-lld`).  Without Clang, the program is built without
//! the module (`cfg(odp_vvx_no_ramboot)`) and refuses to migrate.
//!
//! Only the feature `tool` builds the module.  The library alone, which the
//! installer takes, builds without it, and needs no Clang.
//!
//! The same build by hand, from `ramboot/`:
//!
//! ```sh
//! for f in ramboot.c module.S; do
//!     clang --target=armv6-none-eabi -mcpu=arm1176jz-s -marm -mfloat-abi=soft \
//!         -ffreestanding -fno-pic -fno-unwind-tables -fno-asynchronous-unwind-tables \
//!         -mno-unaligned-access -Os -fno-optimize-sibling-calls -fsjlj-exceptions \
//!         -fno-ident -fno-addrsig -g0 -c $f -o $f.o
//! done
//! ld.lld -r ramboot.c.o module.S.o -o odp_vvx_ramboot.ko
//! ```

use std::env;
use std::path::{Path, PathBuf};
use std::process::Command;

const SOURCES: [&str; 2] = ["ramboot.c", "module.S"];

const CFLAGS: &[&str] = &[
    "--target=armv6-none-eabi",
    "-mcpu=arm1176jz-s",
    "-marm",
    "-mfloat-abi=soft",
    "-ffreestanding",
    "-fno-pic",
    "-fno-unwind-tables",
    "-fno-asynchronous-unwind-tables",
    "-mno-unaligned-access",
    "-Os",
    // Tail calls would need R_ARM_JUMP24, which 2.6.27's stock modules
    // never use.
    "-fno-optimize-sibling-calls",
    // Under EHABI, Clang gives every function an `.ARM.exidx` entry, whose
    // R_ARM_PREL31 relocations 2.6.27 cannot apply; SjLj has no tables.
    "-fsjlj-exceptions",
    "-fno-ident",
    "-fno-addrsig",
    "-g0",
];

fn main() {
    let out = PathBuf::from(env::var("OUT_DIR").unwrap());
    let module = out.join("odp_vvx_ramboot.ko");
    println!("cargo:rustc-check-cfg=cfg(odp_vvx_no_ramboot)");
    for var in ["ODP_VVX_RAMBOOT", "CLANG", "LD_LLD"] {
        println!("cargo:rerun-if-env-changed={var}");
    }

    if env::var_os("CARGO_FEATURE_TOOL").is_none() {
        println!("cargo:rustc-cfg=odp_vvx_no_ramboot");
        std::fs::write(&module, b"").unwrap();
        return;
    }

    if let Some(path) = env::var_os("ODP_VVX_RAMBOOT") {
        println!("cargo:rerun-if-changed={}", Path::new(&path).display());
        std::fs::copy(&path, &module)
            .unwrap_or_else(|e| panic!("ODP_VVX_RAMBOOT={}: {e}", path.display()));
        return;
    }

    let dir = Path::new(&env::var("CARGO_MANIFEST_DIR").unwrap()).join("ramboot");
    for src in SOURCES {
        println!("cargo:rerun-if-changed={}", dir.join(src).display());
    }
    let clang = env::var("CLANG").unwrap_or_else(|_| "clang".into());
    if Command::new(&clang).arg("--version").output().is_err() {
        println!(
            "cargo:warning=no {clang}: building without the RAM-boot module; set ODP_VVX_RAMBOOT \
             to a built odp_vvx_ramboot.ko"
        );
        println!("cargo:rustc-cfg=odp_vvx_no_ramboot");
        std::fs::write(&module, b"").unwrap();
        return;
    }

    let mut objects = Vec::new();
    for src in SOURCES {
        let obj = out.join(format!("{src}.o"));
        // Relative source names keep the build directory out of the
        // objects' file symbols.
        run(Command::new(&clang)
            .current_dir(&dir)
            .args(CFLAGS)
            .args(["-c", src, "-o"])
            .arg(&obj));
        objects.push(obj);
    }
    run(linker().arg("-r").args(&objects).arg("-o").arg(&module));
}

fn linker() -> Command {
    if let Ok(lld) = env::var("LD_LLD") {
        return Command::new(lld);
    }
    if Command::new("ld.lld").arg("--version").output().is_ok() {
        return Command::new("ld.lld");
    }
    let rustc = env::var("RUSTC").unwrap_or_else(|_| "rustc".into());
    let sysroot = Command::new(rustc)
        .args(["--print", "sysroot"])
        .output()
        .expect("rustc --print sysroot");
    let sysroot = String::from_utf8(sysroot.stdout).unwrap();
    let host = env::var("HOST").unwrap();
    let mut lld = Command::new(format!(
        "{}/lib/rustlib/{host}/bin/rust-lld",
        sysroot.trim()
    ));
    lld.args(["-flavor", "gnu"]);
    lld
}

fn run(cmd: &mut Command) {
    let status = cmd
        .status()
        .unwrap_or_else(|e| panic!("{:?}: {e}", cmd.get_program()));
    assert!(status.success(), "{cmd:?} failed: {status}");
}
