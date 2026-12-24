use std::path::Path;

fn main() {
    let dir = std::env::var("CARGO_MANIFEST_DIR").unwrap();
    // Host builds are the tests, which link as host programs.
    if std::env::var("CARGO_CFG_TARGET_OS").unwrap() == "none" {
        println!("cargo:rustc-link-search={dir}");
        println!("cargo:rustc-link-arg-bin=odp-t5x-boot0=-Tlink.x");
        println!("cargo:rustc-link-arg-bin=odp-t5x-guard=-Tguard.x");
        println!("cargo:rustc-link-arg-bins=--orphan-handling=error");
    }
    println!("cargo:rerun-if-changed=link.x");
    println!("cargo:rerun-if-changed=guard.x");
    version(&dir);
}

/// Passes the root workspace's version on as `ODP_VERSION`.
fn version(dir: &str) {
    let root = Path::new(dir).join("../../Cargo.toml");
    println!("cargo:rerun-if-changed={}", root.display());
    let manifest: toml::Table = std::fs::read_to_string(&root)
        .unwrap_or_else(|e| panic!("{}: {e}", root.display()))
        .parse()
        .unwrap();
    let version = manifest["workspace"]["package"]["version"]
        .as_str()
        .unwrap();
    println!("cargo:rustc-env=ODP_VERSION={version}");
}
