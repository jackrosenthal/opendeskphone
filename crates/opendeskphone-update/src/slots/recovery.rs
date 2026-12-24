//! The recovery program, in each half of the `recovery` partition.

use opendeskphone_hal::{Mtd, MtdPartition};
use opendeskphone_state::UpdatePhase;

use super::state::BootState;
use super::{RECOVERY, Running};
use crate::error::{Result, UpdateError};
use crate::flash::{self, OnBlockFailure, Window};

/// Writes the recovery program `image` wherever the partition lacks a copy,
/// if `running` is a confirmed slot, which still boots should the write be
/// cut.
pub fn refresh_recovery(mtd: &mut dyn Mtd, running: &Running, image: &[u8]) -> Result<()> {
    if !running.confirmed(&BootState::open(mtd)?.env()) {
        return Ok(());
    }
    write(mtd, image, &mut |_| {})
}

/// Writes the halves that do not hold `image`, one after the other, so that
/// a cut leaves one copy whole.  Marks failing blocks bad.  A half with too
/// few good blocks gets no copy, and without room in either half, the whole
/// partition gets one.  Fails only when no copy reads back.
pub(crate) fn write(
    mtd: &mut dyn Mtd,
    image: &[u8],
    phase: &mut dyn FnMut(UpdatePhase),
) -> Result<()> {
    let mut part = mtd.open(RECOVERY)?;
    let (whole, len) = (part.info().size, image.len() as u64);
    let block = u64::from(part.info().erase_size);
    let half = whole / 2 / block * block;
    let mut copies = Vec::new();
    for offset in [0, half] {
        let mut copy = Window::new(part.as_mut(), offset, half);
        if flash::capacity(&mut copy)?.0 >= len {
            copies.push((offset, half));
        }
    }
    if copies.is_empty() {
        copies.push((0, whole));
    }
    let mut result = Ok(());
    let mut written = false;
    for (offset, size) in copies {
        let mut copy = Window::new(part.as_mut(), offset, size);
        match write_copy(&mut copy, image, phase) {
            Ok(()) => written = true,
            Err(e) => {
                log::warn!("firmware update: {RECOVERY}, the copy at {offset:#x}: {e}");
                result = Err(e);
            }
        }
    }
    if written { Ok(()) } else { result }
}

fn write_copy(
    copy: &mut dyn MtdPartition,
    image: &[u8],
    phase: &mut dyn FnMut(UpdatePhase),
) -> Result<()> {
    if holds(copy, image) {
        return Ok(());
    }
    phase(UpdatePhase::Erasing { percent: 0 });
    flash::erase_all(copy, OnBlockFailure::MarkBad, |d, t| {
        phase(UpdatePhase::Erasing {
            percent: flash::percent(d, t),
        })
    })?;
    phase(UpdatePhase::WritingKernel { percent: 0 });
    let progress = |d, t| {
        phase(UpdatePhase::WritingKernel {
            percent: flash::percent(d, t),
        })
    };
    let (data, len) = (&mut &image[..], image.len() as u64);
    flash::program(copy, &[], data, len, OnBlockFailure::MarkBad, progress)?;
    if !holds(copy, image) {
        return Err(UpdateError::Verify(format!(
            "{RECOVERY}: the copy does not read back"
        )));
    }
    log::info!("firmware update: {RECOVERY}: a copy is written");
    Ok(())
}

/// Whether the good blocks start with `image`.
fn holds(part: &mut dyn MtdPartition, image: &[u8]) -> bool {
    let (mut at, mut same) = (0, true);
    let compare = |data: &[u8]| {
        same &= image[at..].starts_with(data);
        at += data.len();
    };
    flash::read_back(part, image.len() as u64, false, |_, _| {}, compare).is_ok() && same
}
