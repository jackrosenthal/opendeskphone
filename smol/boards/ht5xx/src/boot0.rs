//! Writes boot0 (`smol/boards/ht5xx-boot0`) to the boot sector: over stock
//! U-Boot from the golden image ([`install`]), and over boot0 with other
//! code from a confirmed slot ([`upgrade`]).

use alloc::vec;
use alloc::vec::Vec;

use embedded_storage::nor_flash::{NorFlash, ReadNorFlash};
use embedded_storage_async::nor_flash as nor_async;
use odp_smol_image::slot::Version;
use opendeskphone_ht5xx_image::boot0::{self, Plan, SECTOR};
use opendeskphone_ht5xx_image::uimage;

use crate::{chip, flash};

/// The boot sector image of the boot0 this build carries.
static IMAGE: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/boot0.bin"));
/// Writes before giving up: after a failed write, the board does not boot
/// again.
const ATTEMPTS: usize = 3;

/// [`IMAGE`] padded to the flash's write size.
fn padded() -> Vec<u8> {
    let mut padded = vec![0xFF; IMAGE.len().next_multiple_of(2)];
    padded[..IMAGE.len()].copy_from_slice(IMAGE);
    padded
}

/// Writes boot0 to the boot sector when the sector holds no boot0, as
/// after an install over stock firmware.  Call after [`crate::init`] and
/// before the executor starts.  A power cut during the write (about half a
/// second) leaves a board that does not boot.
pub fn install() {
    // SAFETY: only the write below changes the sector, after checks.
    let mut boot = unsafe { flash::boot() };
    let mut installed = vec![0; IMAGE.len()];
    if boot.read(0, &mut installed).is_err() {
        return log::error!("boot0: read failed");
    }
    let v = match boot0::plan(&installed, IMAGE) {
        None => return log::error!("boot0: the embedded image is not boot0"),
        Some(Plan::Install { to }) => Version(to),
        Some(_) => return,
    };
    let mut golden = flash::golden();
    let mut buf = vec![0; golden.capacity()];
    if golden.read(0, &mut buf).is_err() || uimage::parse(&buf).is_err() {
        log::error!("boot0: the golden image is not valid; boot0 would not boot it");
        return;
    }
    drop(buf);
    log::warn!("boot0: writing boot0 {v} to the boot sector");
    let padded = padded();
    crate::blocking(|| {
        for _ in 0..ATTEMPTS {
            let r = boot
                .erase(0, SECTOR as u32)
                .map_err(|_| "erase failed")
                .and_then(|()| boot.write(0, &padded).map_err(|_| "program failed"))
                .and_then(|()| verify(|at, buf| boot.read(at, buf).is_ok(), &padded));
            match r {
                Ok(()) => return log::info!("boot0: installed"),
                Err(e) => log::error!("boot0: {e}"),
            }
        }
        log::error!("boot0: the board does not boot until the boot sector is rewritten");
    })
}

/// Writes boot0 to the boot sector when the installed boot0's code differs
/// from this build's, versions aside.  Only for a confirmed slot: a power cut
/// during the write (about half a second) leaves a board that does not
/// boot.
pub async fn upgrade() {
    // SAFETY: only the write below changes the sector, after checks.
    let mut boot = unsafe { flash::boot() };
    let mut installed = vec![0; IMAGE.len()];
    if let Err(e) = nor_async::ReadNorFlash::read(&mut boot, 0, &mut installed).await {
        return log::error!("boot0: read failed: {e:?}");
    }
    let (from, to) = match boot0::plan(&installed, IMAGE) {
        None => return log::error!("boot0: the embedded image is not boot0"),
        Some(Plan::Install { .. }) => {
            return log::warn!("boot0: the boot sector holds no boot0; left as it is");
        }
        Some(Plan::Current { from }) => {
            return log::info!("boot0: {} has this build's code", Version(from));
        }
        Some(Plan::Replace { from, to }) => (Version(from), Version(to)),
    };
    log::warn!(
        "boot0: the installed boot0 {from} differs from this build's; rewriting the boot sector"
    );
    let padded = padded();
    for _ in 0..ATTEMPTS {
        match write_async(&mut boot, &padded).await {
            Ok(()) => return log::info!("boot0: {to} installed"),
            Err(e) => log::error!("boot0: {e}"),
        }
    }
    log::error!("boot0: the board does not boot until the boot sector is rewritten");
}

async fn write_async(boot: &mut flash::Large, padded: &[u8]) -> Result<(), &'static str> {
    nor_async::NorFlash::erase(boot, 0, SECTOR as u32)
        .await
        .map_err(|_| "erase failed")?;
    nor_async::NorFlash::write(boot, 0, padded)
        .await
        .map_err(|_| "program failed")?;
    // No other task runs until the reads finish, so the blocking reads
    // find the lock free.
    verify(|at, buf| ReadNorFlash::read(boot, at, buf).is_ok(), padded)
}

/// Drops the cached boot sector and compares the sector with `image`.
fn verify(mut read: impl FnMut(u32, &mut [u8]) -> bool, image: &[u8]) -> Result<(), &'static str> {
    chip::cache::invalidate_dcache(0x9FC0_0000, SECTOR);
    chip::cache::invalidate_icache(0x9FC0_0000, SECTOR);
    const CHUNK: usize = 1024;
    let mut buf = [0; CHUNK];
    let ok = image.chunks(CHUNK).enumerate().all(|(i, want)| {
        let got = &mut buf[..want.len()];
        read((i * CHUNK) as u32, got) && got == want
    });
    ok.then_some(()).ok_or("verify failed")
}
