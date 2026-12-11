fn main() {
    #[cfg(feature = "spandsp")]
    {
        let lib = pkg_config::probe_library("spandsp").expect("libspandsp through pkg-config");
        for dir in lib.link_paths {
            println!("cargo:rustc-link-arg=-Wl,-rpath,{}", dir.display());
        }
    }
}
