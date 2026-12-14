//! The flip: two one-shot `bootcmd`s of stock U-Boot write the loader's
//! front copy, then block 0.
//!
//! [`stage`] builds three files for stock's `/boot`: the front loader, the
//! front header, and H0.  At the next boot, stock U-Boot runs [`spare`]'s
//! `bootcmd`, phase 1: it puts its default `bootcmd` back and saves its
//! environment, loads the front loader and header and checks their CRC-32
//! and the header's stored CRC, writes or compares the filler
//! ([`Filler`]), erases the front header's block, then the front loader's,
//! and writes and compares the front loader, then the front header, each
//! up to three times, erasing the block again after a compare fails.  Then
//! it resets.  A file that fails its check, or a filler or block that
//! never compares, also resets, and stock boots from the default `bootcmd`
//! that phase 1 saved first.  Running stock's `linux_boot` instead would
//! stop at stock U-Boot's prompt, since stock fails a second `ubi part` in
//! one session.  When the save fails, which can leave phase 1's `bootcmd`
//! in place for every later boot, stock runs `linux_boot` without the
//! phase, and so makes the session's first `ubi part`.  Stock's header in
//! block 0 stays chosen throughout, so phase 1 writes only pages that
//! stock's boot never reads.
//!
//! A filler of zeros takes at most 4 programs: at the first arming,
//! phase 1 programs the page when the page does not compare, at most
//! twice; at the second, once before the first compare, since a cut can
//! leave a page that compares over weak cells, and once more when the page
//! does not compare; from the third, never.
//!
//! Once stock Linux has checked the front copy, stock U-Boot runs
//! [`flip`]'s `bootcmd`, phase 2: it puts its default `bootcmd` back and
//! saves its environment as phase 1 does, loads and checks H0 as phase 1
//! checks the header, then erases block 0, writes H0, compares H0, and
//! compares the page at the scan's second step with an erased page, up to
//! three times, and resets.  After three failed tries, it erases block 0 until
//! pages 0 and 32 compare erased, up to three times, and resets, and the
//! boot ROM goes on to the front header's block.  Stock's `nand read` and
//! `nand read.raw` return a page with byte 2 other than `0x00` and at most
//! 4 zero bits as erased, which the boot ROM fails, and stock's `nand
//! erase` reports success after a failed erase, so the compares with an
//! erased page also check the out-of-band bytes through `nand read.oob`,
//! which returns them as stored.

use core::fmt;

use crc::{CRC_32_ISO_HDLC, Crc};
use odp_edge_b_boot::layout::{BLOCK, PAGE, Placement, SCAN_STEP};
use odp_edge_b_boot::mtd0::{self, HEADER_LEN};
use odp_edge_b_boot::scan::Page;

#[cfg(feature = "testing")]
pub mod sim;

/// In stock's `/boot`, on its root file system: the front loader, padded
/// to whole pages.
pub const LOADER_FILE: &str = "odp-loader.bin";
/// The front header and the preloader.
pub const HEADER_FILE: &str = "odp-header.bin";
pub const H0_FILE: &str = "odp-h0.bin";

/// Stock U-Boot's buffers, in SDRAM bank 1.
const LOADER_AT: u32 = 0xcc00_0000;
const HEADER_AT: u32 = 0xcc10_0000;
const BACK_AT: u32 = 0xcc20_0000;
const FILL_AT: u32 = 0xcc30_0000;
const CRC_AT: u32 = 0xcc3f_fff0;
const OOB: u32 = 64;
/// A page with its out-of-band bytes, as `nand read.raw` reads it.
const RAW_PAGE: u32 = PAGE + OOB;

/// The flip's files.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Staged {
    pub loader: Vec<u8>,
    pub header: Vec<u8>,
    pub h0: Vec<u8>,
}

impl Staged {
    pub fn files(&self) -> [(&'static str, &[u8]); 3] {
        [
            (LOADER_FILE, &self.loader),
            (HEADER_FILE, &self.header),
            (H0_FILE, &self.h0),
        ]
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Error(pub mtd0::Error);

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "building the flip's files: {}", self.0)
    }
}

impl std::error::Error for Error {}

/// Builds the flip's files from `device`, stock's block 0, the blocks of
/// `p`, and `loader`, edge-b-boot0's image.
pub fn stage(device: &[u8], p: &Placement, loader: &[u8]) -> Result<Staged, Error> {
    let image = mtd0::loader_image(loader).map_err(Error)?;
    let mut padded = image.to_vec();
    padded.resize(image.len().next_multiple_of(PAGE as usize), 0xff);
    let mut out = vec![0; BLOCK as usize];
    let at = p.meet(p.front_header);
    let n =
        mtd0::copy_header(device, at, p.front_loader * BLOCK, image, &mut out).map_err(Error)?;
    let header = out[..n].to_vec();
    let n = mtd0::boot_header(device, &mut out).map_err(Error)?;
    Ok(Staged {
        loader: padded,
        header,
        h0: out[..n].to_vec(),
    })
}

fn crc32(data: &[u8]) -> u32 {
    Crc::<u32>::new(&CRC_32_ISO_HDLC).checksum(data)
}

/// Loads `file` to `at` and checks its CRC-32 with the word at `word`.
fn load(file: &str, data: &[u8], at: u32, word: u32) -> String {
    let (n, crc) = (data.len(), crc32(data));
    format!(
        "ubifsload {at:#x} boot/{file} && crc32 {at:#x} {n:#x} {word:#x} && itest.l *{word:#x} \
         == {crc:#010x}"
    )
}

/// [`load`] for a header file, which also checks the header's stored CRC:
/// the CRC-32 of two header files with the same preloader is the same.
fn load_header(file: &str, data: &[u8], at: u32, word: u32) -> String {
    let stored = HEADER_LEN as u32 - 4;
    let crc = u32::from_le_bytes(data[stored as usize..HEADER_LEN].try_into().unwrap());
    format!(
        "{} && itest.l *{:#x} == {crc:#010x}",
        load(file, data, at, word),
        at + stored
    )
}

/// Writes `n` bytes from `from` to the block at `to`, and compares them,
/// up to three times, erasing the block again after a failed compare.
fn write_block(from: u32, to: u32, n: usize) -> String {
    format!(
        "setenv odp_ok 0; for i in 1 2 3; do if itest $odp_ok == 0; then nand write {from:#x} \
         {to:#x} {n:#x}; if nand read {BACK_AT:#x} {to:#x} {n:#x} && cmp.b {from:#x} \
         {BACK_AT:#x} {n:#x}; then setenv odp_ok 1; else nand erase {to:#x} {BLOCK:#x}; fi; fi; \
         done; itest $odp_ok == 1"
    )
}

/// What the filler's page holds before phase 1.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Filler {
    /// Erased, zeros, or a short program of zeros: phase 1 programs zeros
    /// as the count of its armings allows.
    Zeros,
    /// The page of `0xff` that a stock update leaves past stock U-Boot's
    /// end, which the scan reads through BCH and skips.  Phase 1 compares
    /// the page and never programs it: zeros over it would leave each
    /// sector's ECC bytes the AND of both pages', which fails BCH.
    Stock,
}

/// The class all `reads` of the filler's page, as stored, share; `None`
/// when a read holds other bytes, or the reads differ in class.
pub fn filler(reads: &[Page]) -> Option<Filler> {
    let zeros = Page::programmed(&[0; PAGE as usize]);
    let stock = Page::programmed(&[0xff; PAGE as usize]);
    let class = |p: &Page| match p {
        p if p.within(&zeros) => Some(Filler::Zeros),
        p if *p == stock => Some(Filler::Stock),
        _ => None,
    };
    let first = class(reads.first()?)?;
    reads[1..]
        .iter()
        .all(|p| class(p) == Some(first))
        .then_some(first)
}

/// Phase 1's variables for stock U-Boot's environment at arming `runs`,
/// counted from 1, to be set in this order: `bootcmd` last, since phase 1
/// runs at the first boot after `bootcmd` is saved.
pub fn spare(p: &Placement, s: &Staged, filler: Filler, runs: u32) -> Vec<(&'static str, String)> {
    let (fh, fl, fill) = (p.front_header * BLOCK, p.front_loader * BLOCK, p.filler());
    let compare_fill = format!(
        "nand read {BACK_AT:#x} {fill:#x} {PAGE:#x} && cmp.b {BACK_AT:#x} {FILL_AT:#x} {PAGE:#x}"
    );
    let program_fill = format!("nand write {FILL_AT:#x} {fill:#x} {PAGE:#x}");
    let odp_fill = match (filler, runs) {
        (Filler::Stock, _) => format!("mw.b {FILL_AT:#x} 0xff {PAGE:#x}; {compare_fill}"),
        (Filler::Zeros, ..=2) => format!(
            "mw.b {FILL_AT:#x} 0 {PAGE:#x}; {first}setenv odp_ok 0; for i in {tries}; do if \
             {compare_fill}; then setenv odp_ok 1; fi; if itest $odp_ok == 0; then \
             {program_fill}; fi; done; {compare_fill}",
            first = if runs == 2 {
                format!("{program_fill}; ")
            } else {
                String::new()
            },
            tries = if runs == 2 { "1" } else { "1 2" },
        ),
        (Filler::Zeros, _) => format!("mw.b {FILL_AT:#x} 0 {PAGE:#x}; {compare_fill}"),
    };
    vec![
        (
            "odp_spare",
            format!(
                "run chk_parts; ubi part rootfs && ubifsmount ubi0:rootfs && run odp_ld && run \
                 odp_fill && nand erase {fh:#x} {BLOCK:#x} && nand erase {fl:#x} {BLOCK:#x} && \
                 run odp_wfl && run odp_wfh && reset"
            ),
        ),
        (
            "odp_ld",
            format!(
                "{} && {}",
                load(LOADER_FILE, &s.loader, LOADER_AT, CRC_AT),
                load_header(HEADER_FILE, &s.header, HEADER_AT, CRC_AT + 4)
            ),
        ),
        ("odp_fill", odp_fill),
        ("odp_wfl", write_block(LOADER_AT, fl, s.loader.len())),
        ("odp_wfh", write_block(HEADER_AT, fh, s.header.len())),
        (
            "bootcmd",
            "env default bootcmd; if saveenv; then run odp_spare; reset; fi; run \
             linux_boot"
                .into(),
        ),
    ]
}

/// Compares the page at `offset` with an erased page: the page through
/// `nand read.raw`, and the out-of-band bytes through `nand read.oob`.
fn erased(offset: u32) -> String {
    format!(
        "nand read.raw {BACK_AT:#x} {offset:#x} 1 && cmp.b {BACK_AT:#x} {FILL_AT:#x} \
         {RAW_PAGE:#x} && nand read.oob {BACK_AT:#x} {offset:#x} {OOB:#x} && cmp.b {BACK_AT:#x} \
         {FILL_AT:#x} {OOB:#x}"
    )
}

/// Phase 2's variables, to be set in this order.
pub fn flip(s: &Staged) -> Vec<(&'static str, String)> {
    let n = s.h0.len();
    let (page_0, page_32) = (erased(0), erased(SCAN_STEP));
    vec![
        (
            "odp_flip",
            "run chk_parts; ubi part rootfs && ubifsmount ubi0:rootfs && run odp_ld0 && run \
             odp_w0"
                .into(),
        ),
        ("odp_ld0", load_header(H0_FILE, &s.h0, HEADER_AT, CRC_AT)),
        (
            "odp_w0",
            format!(
                "mw.b {FILL_AT:#x} 0xff {RAW_PAGE:#x}; for i in 1 2 3; do nand erase 0 \
                 {BLOCK:#x}; nand write {HEADER_AT:#x} 0 {n:#x}; if nand read {BACK_AT:#x} 0 \
                 {n:#x} && cmp.b {HEADER_AT:#x} {BACK_AT:#x} {n:#x} && {page_32}; then reset; \
                 fi; done; for i in 1 2 3; do nand erase 0 {BLOCK:#x}; if {page_0} && {page_32}; \
                 then reset; fi; done; reset"
            ),
        ),
        (
            "bootcmd",
            "env default bootcmd; if saveenv; then run odp_flip; reset; fi; run \
             linux_boot"
                .into(),
        ),
    ]
}

#[cfg(all(test, feature = "testing"))]
mod tests {
    use odp_edge_b_boot::mtd0::sample;
    use odp_edge_b_boot::scan::{self, Op, Snapshot, State};

    use super::sim::{self, Branch, Ended, Faults, Run, run_flip, run_spare};
    use super::*;

    const LOADER_LEN: usize = 5000;

    fn staged(start: &Snapshot) -> (Placement, Staged) {
        let p = start.placement().unwrap();
        let device = start.read(0, BLOCK as usize).unwrap();
        (
            p,
            stage(&device, &p, &sample::loader(LOADER_LEN, 7)).unwrap(),
        )
    }

    /// The operations of `run` that change a page the boot before them
    /// reads, when a power cut before each operation, or after the last,
    /// leaves a flash that boots stock U-Boot or the front loader.
    fn exposed(run: &Run) -> Vec<usize> {
        let stock = sample::stock_loader();
        let front = sample::loader(LOADER_LEN, 7);
        scan::check_cuts(&run.start, &run.ops, &[&stock, &front]).unwrap()
    }

    fn programs(run: &Run, page: u32) -> usize {
        let is = |op: &&Op| matches!(op, Op::Program { page: p, .. } if *p == page);
        run.ops.iter().filter(is).count()
    }

    #[test]
    fn the_filler_is_the_class_all_reads_share() {
        let zeros = Page::programmed(&[0; PAGE as usize]);
        let mut torn = zeros.clone();
        torn.0.iter_mut().for_each(|b| *b |= 0x55);
        torn.0[PAGE as usize + 2] = 0xff;
        let updated = sample::updated(&[]);
        let fill_page = updated.placement().unwrap().filler() / PAGE;
        let stock = updated.pages()[fill_page as usize].clone();
        let mut over = updated.clone();
        over.program(fill_page, &[0; PAGE as usize]);
        let over = over.pages()[fill_page as usize].clone();
        let mut bit = stock.clone();
        bit.0[100] = 0xfe;
        for (reads, want) in [
            (vec![Page::ERASED; 3], Some(Filler::Zeros)),
            (vec![torn, zeros, Page::ERASED], Some(Filler::Zeros)),
            (vec![stock.clone(); 3], Some(Filler::Stock)),
            (vec![over; 3], None),
            (vec![bit; 3], None),
            (vec![stock.clone(), Page::ERASED, Page::ERASED], None),
            (vec![stock.clone(), stock, Page::ERASED], None),
        ] {
            assert_eq!(filler(&reads), want, "{reads:?}");
        }
    }

    #[test]
    fn phase_1_writes_only_what_stock_does_not_read() {
        for (start, zeros) in [
            (sample::stock_flash(&[]), true),
            (sample::stock_flash(&[2]), true),
            (sample::updated(&[]), false),
            (sample::updated(&[2]), false),
        ] {
            let (p, s) = staged(&start);
            let fill_page = p.filler() / PAGE;
            let in_tail = |op: &&Op| p.tail.contains(&(op.pages().start / scan::PAGES_PER_BLOCK));
            for branch in Branch::SPARE {
                let run = run_spare(&start, &p, &s, branch, 1);
                assert_eq!(exposed(&run), [] as [usize; 0], "{branch:?}");
                let tail = run.ops.iter().filter(in_tail).count();
                let filler_programs = programs(&run, fill_page);
                assert_eq!(tail, if zeros { filler_programs } else { 0 }, "{branch:?}");
                let erased = |b| run.end.is_erased(b);
                let mut front = run.end.clone();
                front.erase(0);
                let front = scan::state(&scan::boot(&front), &p);
                match branch {
                    Branch::Compares | Branch::StaleLoader => {
                        assert_eq!(run.ended, Ended::Reset, "{branch:?}");
                        assert_eq!(front, State::Front, "{branch:?}");
                    }
                    Branch::FillerCompares => {
                        assert_eq!((run.ended, front), (Ended::Reset, State::Front));
                        assert_eq!(filler_programs, 0);
                    }
                    Branch::BadFile => {
                        assert_eq!((run.ended, run.ops.len()), (Ended::Reset, 0));
                    }
                    Branch::FillerNever => {
                        assert_eq!(run.ended, Ended::Reset);
                        assert_eq!(filler_programs, if zeros { 2 } else { 0 });
                        assert!(!run.ops.iter().any(|op| matches!(op, Op::Erase { .. })));
                    }
                    Branch::LoaderNever => {
                        assert_eq!(run.ended, Ended::Reset);
                        assert!(erased(p.front_loader) && erased(p.front_header));
                        assert_eq!(programs(&run, p.front_loader * scan::PAGES_PER_BLOCK), 3);
                    }
                    Branch::HeaderNever => {
                        assert_eq!(run.ended, Ended::Reset);
                        assert!(erased(p.front_header) && !erased(p.front_loader));
                        assert_eq!(programs(&run, p.front_header * scan::PAGES_PER_BLOCK), 3);
                    }
                    _ => unreachable!(),
                }
                assert_eq!(scan::state(&scan::boot(&run.end), &p), State::Stock);
                assert_eq!(run.again().ended, Ended::Linux, "{branch:?}");
            }
        }
    }

    #[test]
    fn the_fillers_programs_follow_the_armings() {
        let start = sample::stock_flash(&[]);
        let (p, s) = staged(&start);
        let fill_page = p.filler() / PAGE;
        let mut zeros = start.clone();
        zeros.write(p.filler(), &[0; PAGE as usize]);
        let mut torn = zeros.clone();
        let mut page = torn.pages()[fill_page as usize].clone();
        page.0.iter_mut().for_each(|b| *b |= 0x55);
        page.0[PAGE as usize + 2] = 0xff;
        torn.set(fill_page, page);
        let updated = sample::updated(&[]);
        for (runs, filler, programs_want, erases) in [
            (2, &zeros, 1, true),
            (3, &zeros, 0, true),
            (3, &torn, 0, false),
            (1, &updated, 0, true),
            (2, &updated, 0, true),
            (3, &updated, 0, true),
        ] {
            let run = run_spare(filler, &p, &s, Branch::Compares, runs);
            assert_eq!(programs(&run, fill_page), programs_want, "{runs}");
            let erased = run.ops.iter().any(|op| matches!(op, Op::Erase { .. }));
            assert_eq!((run.ended, erased), (Ended::Reset, erases), "{runs}");
        }
    }

    #[test]
    fn phase_2_exposes_only_block_0s_erase_and_page_0s_program() {
        let base = sample::stock_flash(&[]);
        let (p, s) = staged(&base);
        let spared = run_spare(&base, &p, &s, Branch::Compares, 1).end;
        for branch in Branch::FLIP {
            let run = run_flip(&spared, &s, branch);
            let touches_page_0 = |op: &Op| {
                matches!(
                    op,
                    Op::Erase { block: 0 }
                        | Op::StuckErase { block: 0, .. }
                        | Op::ShortErase { block: 0, .. }
                        | Op::Program { page: 0, .. }
                )
            };
            let want: Vec<usize> = (0..run.ops.len())
                .filter(|&i| touches_page_0(&run.ops[i]))
                .collect();
            assert_eq!(exposed(&run), want, "{branch:?}");
            let erases = run
                .ops
                .iter()
                .filter(|op| op.pages().start == 0 && op.pages().len() > 1)
                .count();
            let block0 = run.end.block0();
            match branch {
                Branch::Compares => assert_eq!((erases, block0), (1, mtd0::Block0::H0)),
                Branch::Page32Programmed => {
                    assert_eq!((erases, block0), (2, mtd0::Block0::H0));
                    assert_eq!(run.ops[0], Op::StuckErase { block: 0, kept: 32 });
                    assert!(run.end.block(0)[32].is_erased());
                }
                Branch::Page32Marker => {
                    assert_eq!((erases, block0), (2, mtd0::Block0::H0));
                    assert!(run.end.block(0)[32].is_erased());
                }
                // Three tries, then two of the last resort's erases.
                Branch::Page32MarkerAlways => {
                    assert_eq!((erases, block0), (5, mtd0::Block0::Erased))
                }
                Branch::Block0Never => assert_eq!((erases, block0), (4, mtd0::Block0::Erased)),
                Branch::BadFile | Branch::SwappedHeader => {
                    assert_eq!((run.ended, run.ops.len()), (Ended::Reset, 0));
                    assert_eq!(run.again().ended, Ended::Linux);
                }
                _ => unreachable!(),
            }
            let state = scan::state(&scan::boot(&run.end), &p);
            let want = match branch {
                Branch::BadFile | Branch::SwappedHeader => State::Stock,
                _ => State::Front,
            };
            assert_eq!(state, want, "{branch:?}");
        }
    }

    #[test]
    fn a_failed_save_boots_stock_without_the_phase() {
        let start = sample::stock_flash(&[]);
        let (p, s) = staged(&start);
        let spared = run_spare(&start, &p, &s, Branch::Compares, 1).end;
        let faults = Faults {
            saveenv_fails: true,
            ..Faults::default()
        };
        for (from, vars) in [
            (&start, spare(&p, &s, Filler::Zeros, 1)),
            (&spared, flip(&s)),
        ] {
            let first = sim::run(from, &s, &vars, faults.clone());
            for run in [&first, &first.again()] {
                assert_eq!((run.ended, run.ops.len()), (Ended::Linux, 0));
            }
        }
    }
}
