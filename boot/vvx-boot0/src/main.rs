//! The Polycom VVX series' loader.  Stock `BootL1` starts the loader from
//! the first good block of `loader`; the loader boots a kernel slot by the
//! A/B state in `bootenv`, the recovery program, or an image received by
//! XMODEM.
//!
//! The boot flow builds only for the phone; host builds are the tests of
//! the command line and the ATAG list.

#![cfg_attr(not(test), no_std, no_main)]

#[cfg(not(test))]
mod boot;
mod linux;
#[cfg(not(test))]
mod log;
#[cfg(not(test))]
mod start;

const VERSION: &str = env!("ODP_VERSION");

#[cfg(test)]
mod tests {
    use std::path::Path;

    use odp_vvx_boot::bootblock;

    #[test]
    #[ignore = "needs `cargo build --release` from boot/vvx-boot0"]
    fn release_build_makes_a_boot_image() {
        let elf = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../target/armv6-bcmring-none-eabi/release/odp-vvx-boot0");
        let elf = std::fs::read(&elf).unwrap_or_else(|e| panic!("{}: {e}", elf.display()));
        let image = bootblock::boot_image(&elf).unwrap();
        let id = bootblock::check_boot_image(&image).unwrap().unwrap();
        assert_eq!(id.to_string(), super::VERSION);
        bootblock::element(&image).unwrap();
        println!("boot image: {} bytes", image.len());

        // The entry hands r4 and r5 to `vvx_main`: `mov r0, r4`, `mov r1,
        // r5`, then a `bl`.
        let words: Vec<u32> = image[bootblock::HEADER_LEN..]
            .chunks_exact(4)
            .take(64)
            .map(|w| u32::from_le_bytes(w.try_into().unwrap()))
            .collect();
        assert!(
            words
                .windows(3)
                .any(|w| w[..2] == [0xe1a0_0004, 0xe1a0_1005] && w[2] >> 24 == 0xeb),
            "the entry does not pass r4 and r5"
        );
    }
}
