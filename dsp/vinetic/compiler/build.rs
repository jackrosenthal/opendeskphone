use std::path::PathBuf;
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=rt/rt.c");
    let out = PathBuf::from(std::env::var("OUT_DIR").unwrap()).join("rt.bc");
    let status = Command::new("clang")
        .args([
            "--target=msp430",
            "-Os",
            "-ffreestanding",
            "-fno-builtin",
            // Data address 0 is memory.
            "-fno-delete-null-pointer-checks",
            "-emit-llvm",
            "-c",
            "rt/rt.c",
            "-o",
        ])
        .arg(&out)
        .status()
        .expect("clang, to compile the runtime");
    assert!(status.success());
}
