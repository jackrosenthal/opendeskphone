//! The partition `uboot`: stock's U-Boot, which stays for the loader's guard
//! to start, and the loader that goes in front of it, in the first block.
//!
//! The miniloader starts the first image of the partition whose hash is
//! right.  So the loader goes into the first block, and a whole image of
//! stock's U-Boot has to stay in another block before that: the guard in
//! front of the loader starts it when Open Desk Phone does not come up.
//! Each write erases whole blocks and reads them back, and the first block
//! is written last, so that at each moment either the loader or stock's
//! U-Boot starts the phone.

use odp_t5x_boot::loader::{BLOCK, BLOCKS, Header, OOB, PAGE, SIZE};
use opendeskphone_hal::MtdPartition;

/// Where a copy of U-Boot goes when the first block holds the only one: the
/// first block of the partition's second half.
const SECOND: usize = 4;

/// What the step wrote.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Written {
    /// The first block held this loader already.
    Present,
    /// The loader, after a copy of U-Boot when `copied`.
    Loader { copied: bool },
}

/// The partition as the stock kernel gives it: its bytes, corrected, and
/// the out-of-band bytes of its pages as stored.
pub trait Flash {
    fn part(&mut self) -> &mut dyn MtdPartition;
    /// The out-of-band bytes of the page at `offset`.
    fn oob(&mut self, offset: u64, spare: &mut [u8]) -> Result<(), String>;
}

/// The partition as read: every page's data, then every page's
/// out-of-band bytes.
pub struct Partition {
    data: Vec<u8>,
    oob: Vec<u8>,
}

impl Partition {
    /// The partition, which must have the phone's geometry and no bad
    /// block: a bad block would move an image's blocks, which the miniloader
    /// and the guard skip each in their own way.
    pub fn read(flash: &mut dyn Flash) -> Result<Partition, String> {
        let info = flash.part().info();
        let shape = (
            info.size as usize,
            info.erase_size as usize,
            info.write_size as usize,
            info.oob_size as usize,
        );
        if shape != (SIZE, BLOCK, PAGE, OOB) {
            return Err(format!(
                "the partition {} is {shape:?}, not the `uboot` of a T5",
                info.name
            ));
        }
        for block in 0..BLOCKS {
            if flash.part().is_bad((block * BLOCK) as u64).map_err(why)? {
                return Err(format!("block {block} of the partition uboot is bad"));
            }
        }
        let mut data = vec![0; SIZE];
        flash.part().read(0, &mut data).map_err(why)?;
        let mut oob = vec![0; SIZE / PAGE * OOB];
        for (i, spare) in oob.chunks_mut(OOB).enumerate() {
            flash.oob((i * PAGE) as u64, spare)?;
        }
        Ok(Partition { data, oob })
    }

    /// The bytes of the partition as stored, for a backup.
    pub fn data(&self) -> &[u8] {
        &self.data
    }

    /// The out-of-band bytes of every page, in page order, for a backup.
    pub fn oob(&self) -> &[u8] {
        &self.oob
    }

    /// The image that starts at `block`, when one does, its hash is right,
    /// and the chip made ECC bytes for its pages: a page without them reads
    /// well now, and may not after a restart.
    fn image(&self, block: usize) -> Option<Header> {
        let start = block * BLOCK;
        let data = &self.data[start..];
        let header = Header::parse(data).filter(|h| h.check(data))?;
        (start..start + header.image_len())
            .step_by(PAGE)
            .all(|at| {
                !needs_ecc(&self.data[at..at + PAGE])
                    || self.oob[at / PAGE * OOB..][..OOB]
                        .iter()
                        .any(|&b| b != 0xff)
            })
            .then_some(header)
    }

    /// Whether the first block holds exactly the loader `image`, and
    /// nothing after it.
    fn holds(&self, image: &[u8]) -> bool {
        self.data[..image.len()] == *image
            && self.data[image.len()..BLOCK].iter().all(|&b| b == 0xff)
    }
}

fn why(e: opendeskphone_hal::HalError) -> String {
    e.to_string()
}

fn is_loader(image: &[u8]) -> bool {
    Header::parse(image).is_some_and(|h| {
        h.is_own() && h.image_len() == image.len() && h.check(image) && image.len() <= BLOCK
    })
}

/// What the partition needs to start the loader.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Plan {
    /// The first block holds this loader already.
    Present,
    /// The loader in the first block.  `copy` is the length of stock's
    /// U-Boot there, which has no other copy and goes to the second half
    /// first.
    Loader { copy: Option<usize> },
}

/// Reads the partition and says what writes [`write`] makes for the loader
/// `image`.
pub fn plan(flash: &mut dyn Flash, image: &[u8]) -> Result<Plan, String> {
    if !is_loader(image) {
        return Err("not an image of one block that the miniloader starts".into());
    }
    let partition = Partition::read(flash)?;
    let images: Vec<Option<Header>> = (0..BLOCKS).map(|b| partition.image(b)).collect();
    if images[0].is_some_and(|h| h.is_own()) && partition.holds(image) {
        return Ok(Plan::Present);
    }
    // Stock's U-Boot, which the guard starts when the loader fails.
    if images[1..].iter().any(|h| h.is_some_and(|h| !h.is_own())) {
        return Ok(Plan::Loader { copy: None });
    }
    let only = images[0]
        .filter(|h| !h.is_own())
        .ok_or("the partition uboot holds no image of stock's U-Boot for the guard to start")?;
    if SECOND * BLOCK + only.image_len() > SIZE {
        return Err(format!(
            "stock's U-Boot is {} bytes, too much for a copy beside itself",
            only.image_len()
        ));
    }
    Ok(Plan::Loader {
        copy: Some(only.image_len()),
    })
}

/// Makes the writes that `plan` names: the loader in the first block, after
/// a copy of stock's U-Boot when it holds the only one.  `progress` hears
/// of each part.
pub fn write(
    flash: &mut dyn Flash,
    plan: Plan,
    image: &[u8],
    progress: &mut dyn FnMut(&str),
) -> Result<Written, String> {
    match plan {
        Plan::Present => return Ok(Written::Present),
        Plan::Loader { copy: None } => {}
        Plan::Loader { copy: Some(len) } => {
            progress("Copying stock's U-Boot to the second half");
            log::info!("copying stock's U-Boot, {len:#x} bytes, to block {SECOND}");
            let partition = Partition::read(flash)?;
            let blocks = len.div_ceil(BLOCK);
            let data = &partition.data[..blocks * BLOCK];
            let spare = &partition.oob[..blocks * BLOCK / PAGE * OOB];
            write_blocks(flash, SECOND * BLOCK, data, Some(spare))?;
        }
    }
    progress("Writing the loader to the first block");
    log::info!("writing the loader, {:#x} bytes, to block 0", image.len());
    if let Err(e) = write_blocks(flash, 0, image, None) {
        // The first block must not start: an image that is not whole would
        // stop the miniloader before the copy.
        progress("Erasing the first block again");
        if let Err(erase) = flash.part().erase(0).map_err(why) {
            return Err(format!("{e}; erasing the first block again: {erase}"));
        }
        return Err(e);
    }
    if !Partition::read(flash)?.holds(image) {
        return Err("the first block does not read back as the loader".into());
    }
    Ok(Written::Loader {
        copied: matches!(plan, Plan::Loader { copy: Some(_) }),
    })
}

/// Erases the blocks from `at`, writes `data`, at most four blocks, and
/// reads them back.  `spare` is the out-of-band bytes that another copy of
/// the same data has, when the ECC bytes have to equal those.
fn write_blocks(
    flash: &mut dyn Flash,
    at: usize,
    data: &[u8],
    spare: Option<&[u8]>,
) -> Result<(), String> {
    for i in 0..data.len().div_ceil(BLOCK) {
        flash
            .part()
            .erase((at + i * BLOCK) as u64)
            .map_err(|e| format!("erasing the block at {:#x}: {e}", at + i * BLOCK))?;
    }
    // The bytes the blocks should hold afterwards: `data`, then ones.
    let want = [
        data,
        &[0xff; 4 * BLOCK][..data.len().next_multiple_of(BLOCK) - data.len()],
    ]
    .concat();
    let at = at as u64;
    fn read(flash: &mut dyn Flash, at: u64, into: &mut [u8], what: &str) -> Result<(), String> {
        flash
            .part()
            .read(at, into)
            .map_err(|e| format!("reading the blocks at {at:#x} {what}: {e}"))
    }
    let mut erased = vec![0; want.len()];
    read(flash, at, &mut erased, "after the erase")?;
    if erased.iter().any(|&b| b != 0xff) {
        return Err(format!(
            "the blocks at {at:#x} are not blank after the erase"
        ));
    }
    flash
        .part()
        .write(at, data)
        .map_err(|e| format!("writing the blocks at {at:#x}: {e}"))?;
    log::info!("reading {:#x} bytes at {at:#x} back", data.len());
    let mut got = vec![0; want.len()];
    read(flash, at, &mut got, "back")?;
    let mut spares = vec![0; want.len() / PAGE * OOB];
    for (i, spare) in spares.chunks_mut(OOB).enumerate() {
        flash.oob(at + (i * PAGE) as u64, spare)?;
    }
    for i in 0..want.len() / PAGE {
        let offset = at as usize + i * PAGE;
        let page = &got[i * PAGE..][..PAGE];
        let bytes = &spares[i * OOB..][..OOB];
        if page != &want[i * PAGE..][..PAGE] {
            return Err(format!(
                "the blocks at {at:#x} do not read back at {offset:#x}"
            ));
        }
        let ecc = match spare {
            // The ECC bytes of the same data, as the source has them.
            Some(spare) => bytes != &spare[i * OOB..][..OOB],
            // A chip whose ECC is off writes no ECC bytes.
            None => needs_ecc(page) && bytes.iter().all(|&b| b == 0xff),
        };
        if ecc {
            return Err(format!(
                "the blocks at {at:#x} have other ECC bytes at {offset:#x}"
            ));
        }
    }
    Ok(())
}

/// Whether a page needs ECC bytes: the chip makes blank ones for a page of
/// ones, and for a page of zeros.
fn needs_ecc(page: &[u8]) -> bool {
    page.iter().any(|&b| b != 0xff) && page.iter().any(|&b| b != 0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use odp_t5x_boot::loader::HEADER;
    use opendeskphone_hal::Mtd;
    use opendeskphone_hal::memnand::MemNand;

    /// What the chip writes as a page is programmed: a function of the
    /// data, blank for a blank page.
    fn ecc(data: &[u8], oob: &mut [u8]) {
        if data.iter().all(|&b| b == 0xff) {
            oob.fill(0xff);
            return;
        }
        let sum = data
            .iter()
            .fold(0u32, |s, b| s.wrapping_mul(31).wrapping_add(u32::from(*b)));
        oob[..4].copy_from_slice(&sum.to_le_bytes());
    }

    /// The flash of a phone whose partition `uboot` holds `images`, each at
    /// its block, as stock's updater wrote them.
    struct NandFlash {
        nand: MemNand,
        part: Box<dyn MtdPartition>,
    }

    impl Flash for NandFlash {
        fn part(&mut self) -> &mut dyn MtdPartition {
            self.part.as_mut()
        }

        fn oob(&mut self, offset: u64, spare: &mut [u8]) -> Result<(), String> {
            let raw = self.nand.raw_page("uboot", offset as usize / PAGE);
            spare.copy_from_slice(&raw[PAGE..]);
            Ok(())
        }
    }

    fn phone(blocks: usize, images: &[(usize, Vec<u8>)], program: fn(&[u8], &mut [u8])) -> MemNand {
        let nand = MemNand::with_layout(
            PAGE as u32,
            BLOCK as u32,
            &[("ubl", 8), ("uboot", blocks as u32), ("env", 4)],
            Vec::new(),
        )
        .with_oob(OOB as u32, program);
        let mut data = vec![0xff; blocks * BLOCK];
        for (block, image) in images {
            data[block * BLOCK..block * BLOCK + image.len()].copy_from_slice(image);
        }
        nand.load("uboot", &data);
        // The ECC bytes of a chip with its ECC on.
        for page in 0..blocks * BLOCK / PAGE {
            let mut raw = nand.raw_page("uboot", page);
            let (data, spare) = raw.split_at_mut(PAGE);
            ecc(data, spare);
            nand.set_raw_page("uboot", page, &raw);
        }
        nand
    }

    fn flash(nand: &MemNand) -> NandFlash {
        let mut nand = nand.clone();
        let part = nand.open("uboot").unwrap();
        NandFlash { nand, part }
    }

    /// Stock's U-Boot: an image without the mark of Open Desk Phone's.
    fn uboot(len: usize) -> Vec<u8> {
        let mut image = loader(len);
        image[8..12].fill(0);
        image
    }

    fn loader(len: usize) -> Vec<u8> {
        let body: Vec<u8> = (0..len).map(|i| (i * 7) as u8).collect();
        [Header::build(&body).as_slice(), &body].concat()
    }

    /// The images that start in the blocks of the partition `uboot`.
    fn images(nand: &MemNand) -> Vec<Option<Header>> {
        let blocks = nand.contents("uboot").len() / BLOCK;
        let p = Partition::read(&mut flash(nand)).unwrap();
        (0..blocks)
            .map(|b| {
                let data = &p.data()[b * BLOCK..];
                Header::parse(data).filter(|h| h.check(data))
            })
            .collect()
    }

    fn holds(nand: &MemNand, block: usize, image: &[u8]) -> bool {
        let data = nand.contents("uboot");
        data[block * BLOCK..block * BLOCK + image.len()] == *image
    }

    fn install(nand: &MemNand, image: &[u8]) -> Result<Written, String> {
        let mut flash = flash(nand);
        let plan = plan(&mut flash, image)?;
        write(&mut flash, plan, image, &mut |_| {})
    }

    fn plan_for(nand: &MemNand, image: &[u8]) -> Result<Plan, String> {
        plan(&mut flash(nand), image)
    }

    const STOCK: usize = 3 * BLOCK - HEADER;
    const OURS: usize = BLOCK - HEADER;

    #[test]
    fn the_loader_goes_in_front_of_a_uboot_that_stays() {
        // One U-Boot, in the first block: where stock's updaters thru 96.86
        // leave it.
        let nand = phone(BLOCKS, &[(0, uboot(STOCK))], ecc);
        nand.record_ops();
        assert_eq!(
            install(&nand, &loader(OURS)).unwrap(),
            Written::Loader { copied: true }
        );
        let data = nand.contents("uboot");
        assert!(holds(&nand, 0, &loader(OURS)));
        assert!(images(&nand)[0].is_some_and(|h| h.is_own()));
        assert!(images(&nand)[4].is_some_and(|h| !h.is_own() && h.image_len() == STOCK + HEADER));
        assert_eq!(
            data[SECOND * BLOCK..SECOND * BLOCK + STOCK + HEADER],
            uboot(STOCK)
        );
        assert!(data[(SECOND + 3) * BLOCK..].iter().all(|&b| b == 0xff));
        for op in nand.take_ops() {
            assert!(format!("{op:?}").contains("uboot"), "{op:?}");
        }
        // The same loader again changes nothing.
        nand.record_ops();
        assert_eq!(install(&nand, &loader(OURS)).unwrap(), Written::Present);
        assert!(nand.take_ops().is_empty());
        // Another loader takes its place, with the copy in place.
        assert_eq!(
            install(&nand, &loader(OURS - PAGE)).unwrap(),
            Written::Loader { copied: false }
        );
        assert!(holds(&nand, 4, &uboot(STOCK)));

        // Two U-Boots, in the first block and in the last three: where the
        // updater of 96.87 leaves them.  The copy is there already.
        let nand = phone(BLOCKS, &[(0, uboot(STOCK)), (5, uboot(STOCK))], ecc);
        assert_eq!(
            install(&nand, &loader(OURS)).unwrap(),
            Written::Loader { copied: false }
        );
        assert!(holds(&nand, 5, &uboot(STOCK)));
        assert!(images(&nand)[4].is_none());
    }

    #[test]
    fn without_a_uboot_for_the_guard_nothing_is_written() {
        for partition in [
            vec![],
            // Another loader in front, with no U-Boot behind it for the guard.
            vec![(0, loader(OURS - PAGE))],
            vec![(0, loader(OURS - PAGE)), (4, loader(OURS - 2 * PAGE))],
            // The first block's image is not whole.
            vec![(0, uboot(STOCK)[..STOCK + 0x400].to_vec())],
        ] {
            let nand = phone(BLOCKS, &partition, ecc);
            let e = plan_for(&nand, &loader(OURS)).unwrap_err();
            assert!(e.contains("no image of stock's U-Boot"), "{e}");
        }
        // A bad block, and another phone's partition.
        let nand = phone(BLOCKS, &[(0, uboot(STOCK))], ecc);
        nand.set_bad("uboot", 7);
        assert!(plan_for(&nand, &loader(OURS)).unwrap_err().contains("bad"));
        let nand = phone(4, &[(0, uboot(STOCK))], ecc);
        assert!(
            plan_for(&nand, &loader(OURS))
                .unwrap_err()
                .contains("not the `uboot` of a T5")
        );
        // What is not the loader.
        for (image, why) in [
            (uboot(OURS), "not an image of one block"),
            (loader(OURS + 4), "not an image of one block"),
            (uboot(STOCK), "not an image of one block"),
        ] {
            let nand = phone(BLOCKS, &[(0, uboot(STOCK))], ecc);
            assert!(plan_for(&nand, &image).unwrap_err().contains(why));
        }
    }

    #[test]
    fn a_write_that_does_not_read_back_leaves_the_first_block_blank() {
        // The first block does not read back: the loader must not start
        // half, so the block is erased again, and stock's U-Boot remains.
        let nand = phone(BLOCKS, &[(0, uboot(STOCK)), (5, uboot(STOCK))], ecc);
        nand.corrupt_writes("uboot", 0);
        let e = install(&nand, &loader(OURS)).unwrap_err();
        assert!(e.contains("not read back"), "{e}");
        assert!(images(&nand)[0].is_none());
        assert!(holds(&nand, 5, &uboot(STOCK)));

        // A chip whose ECC is off writes no ECC bytes.
        let off = |_: &[u8], oob: &mut [u8]| oob.fill(0xff);
        let nand = phone(BLOCKS, &[(0, uboot(STOCK))], off);
        let e = install(&nand, &loader(OURS)).unwrap_err();
        assert!(e.contains("other ECC bytes"), "{e}");
        // The copy comes first, and fails there: the first block is never
        // touched, and the copy without ECC bytes does not count as one.
        assert!(holds(&nand, 0, &uboot(STOCK)));
        // So the next try copies U-Boot again.
        assert_eq!(
            plan_for(&nand, &loader(OURS)),
            Ok(Plan::Loader {
                copy: Some(STOCK + HEADER)
            })
        );

        // An erase that leaves a page as it was: the block holds a file's
        // leftovers, which have to go before the copy.
        let nand = phone(BLOCKS, &[(0, uboot(STOCK)), (4, vec![0x5a; 100])], ecc);
        nand.stuck_erases("uboot", SECOND * BLOCK / PAGE, 1);
        let e = install(&nand, &loader(OURS)).unwrap_err();
        assert!(e.contains("not blank"), "{e}");
        assert!(holds(&nand, 0, &uboot(STOCK)));
    }

    #[test]
    fn a_power_cut_at_every_write_leaves_a_uboot_that_starts() {
        let start = || phone(BLOCKS, &[(0, uboot(STOCK))], ecc);
        let whole = start();
        install(&whole, &loader(OURS)).unwrap();
        let ops = whole.ops();
        for cut in 0..ops {
            let nand = start();
            nand.cut_after(cut, cut + 1);
            let _ = install(&nand, &loader(OURS));
            nand.restart();
            let after = images(&nand);
            // The miniloader starts the first good image, so a U-Boot in
            // any block starts stock; a loader in front needs the U-Boot
            // behind it for the guard.
            assert!(
                after.iter().flatten().any(|h| !h.is_own()),
                "cut {cut} of {ops}: {after:?}"
            );
            assert!(
                !after[0].is_some_and(|h| h.is_own())
                    || after[1..].iter().flatten().any(|h| !h.is_own()),
                "cut {cut}: {after:?}"
            );
        }
    }
}
