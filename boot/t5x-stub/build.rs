fn main() {
    let dir = std::env::var("CARGO_MANIFEST_DIR").unwrap();
    // Host builds are the tests, which link as host programs.
    if std::env::var("CARGO_CFG_TARGET_OS").unwrap() == "none" {
        println!("cargo:rustc-link-search={dir}");
        println!("cargo:rustc-link-arg-bins=-Tlink.x");
        println!("cargo:rustc-link-arg-bins=--orphan-handling=error");
    }
    println!("cargo:rerun-if-changed=link.x");
}
