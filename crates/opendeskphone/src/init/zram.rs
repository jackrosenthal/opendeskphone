//! Swap in compressed RAM, where the kernel has the block device `zram0`.

use std::fs::OpenOptions;
use std::io;
use std::os::unix::fs::FileExt;
use std::path::Path;

use log::{info, warn};

use crate::sys;

const DEVICE: &str = "/dev/zram0";
const SIZE: usize = 32 << 20;
const PAGE: usize = 4096;

pub fn enable() {
    if !Path::new("/sys/block/zram0").exists() {
        return;
    }
    match try_enable() {
        Ok(()) => info!("{} MiB of swap in compressed RAM", SIZE >> 20),
        Err(e) => warn!("swap on {DEVICE}: {e}"),
    }
}

fn try_enable() -> io::Result<()> {
    std::fs::write("/sys/block/zram0/disksize", SIZE.to_string())?;
    OpenOptions::new()
        .write(true)
        .open(DEVICE)?
        .write_all_at(&header(SIZE / PAGE), 0)?;
    sys::swapon(DEVICE)
}

/// The first page of a swap area of `pages` pages, as `mkswap` writes it.
fn header(pages: usize) -> [u8; PAGE] {
    let mut page = [0; PAGE];
    let mut word = |at: usize, value: u32| {
        page[at..at + 4].copy_from_slice(&value.to_ne_bytes());
    };
    // The version, and the last page's number.
    word(1024, 1);
    word(1028, pages as u32 - 1);
    page[PAGE - 10..].copy_from_slice(b"SWAPSPACE2");
    page
}
