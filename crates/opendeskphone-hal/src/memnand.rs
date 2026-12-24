//! An in-memory NAND for tests: bad blocks, failing blocks, power cuts that
//! leave the interrupted erase or write half done, weak cells that leave a
//! program or an erase short, UBI devices on partitions and on added
//! partitions, UBIFS mounts, calls that fail, and, with
//! [`MemNand::with_oob`], out-of-band bytes and raw page reads.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use crate::{
    HalError, Mtd, MtdInfo, MtdPartition, Result, UbiDeviceInfo, UbiVolume, UbiVolumeInfo,
};

/// The bytes of UBI's VID header (`drivers/mtd/ubi/ubi-media.h`).
const UBI_VID_HDR_SIZE: u64 = 64;
/// The magic of a UBIFS node (`fs/ubifs/ubifs-media.h`).
const UBIFS_NODE_MAGIC: [u8; 4] = 0x0610_1831u32.to_le_bytes();
/// The blocks UBI keeps for itself on a device that an attach formats.
const UBI_RESERVED: u64 = 4;
/// The format version UBIFS formats in by default (`fs/ubifs/ubifs-media.h`).
const UBIFS_FORMAT_VERSION: u32 = 5;

struct Part {
    info: MtdInfo,
    data: Vec<u8>,
    /// Each page's out-of-band bytes, in page order.
    oob: Vec<u8>,
    bad: Vec<bool>,
    erases: Vec<u32>,
}

/// What a program leaves in a page's out-of-band bytes, given the page's
/// data: the bytes start erased, all `0xff`.
pub type OobProgram = fn(&[u8], &mut [u8]);

/// A mutating operation, as [`MemNand::record_ops`] keeps it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Op {
    Erase {
        part: String,
        offset: u64,
    },
    Write {
        part: String,
        offset: u64,
        data: Vec<u8>,
    },
    /// An erase that [`MemNand::stuck_erases`] completed with the page at
    /// `kept` as it was.
    StuckErase {
        part: String,
        offset: u64,
        kept: u64,
    },
    /// A write that [`MemNand::weak_programs`] completed with the bits of
    /// `mask` in the byte at `at` left at 1.
    WeakWrite {
        part: String,
        offset: u64,
        data: Vec<u8>,
        at: u64,
        mask: u8,
    },
    MarkBad {
        part: String,
        offset: u64,
    },
}

#[derive(Clone)]
struct Vol {
    info: UbiVolumeInfo,
    data: Vec<u8>,
    /// Bytes an update still expects; reads fail until it is done.
    pending: Option<u64>,
    fs: Option<Ubifs>,
}

impl Vol {
    fn new(info: UbiVolumeInfo) -> Vol {
        Vol {
            info,
            data: Vec::new(),
            pending: None,
            fs: None,
        }
    }
}

/// The UBIFS on a volume, as [`MemNand::ubifs`] reports it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Ubifs {
    /// The format version of the mount that formatted it.
    pub version: u32,
    /// The mount options of the mount that formatted it.
    pub options: String,
    /// Each file's name and contents, as of the last unmount.
    pub files: BTreeMap<String, Vec<u8>>,
}

/// A UBI device on a range of a partition.
#[derive(Clone)]
struct Ubi {
    /// The partition's index.
    part: usize,
    offset: u64,
    size: u64,
    /// The range holds the device.  An erase of any of its blocks destroys
    /// the device.
    device: bool,
    /// The MTD device it is attached on.
    attached: Option<u32>,
    vid_hdr_offset: u32,
    leb: u64,
    /// Logical erase blocks for volumes.
    lebs: u64,
    vols: Vec<Vol>,
}

/// A UBI device, as [`MemNand::ubi_devices`] reports it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UbiDevice {
    /// The partition, and the range of it that the device lies in.
    pub partition: String,
    pub offset: u64,
    pub size: u64,
    pub vid_hdr_offset: u32,
    pub attached: bool,
    pub volumes: Vec<UbiVolumeInfo>,
}

/// A partition that [`Mtd::add_partition`] added.
#[derive(Clone)]
struct Sub {
    info: MtdInfo,
    /// The parent partition's index.
    parent: usize,
    offset: u64,
}

/// A call of [`Mtd`] or [`MtdPartition`] that [`MemNand::fail`] fails.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Call {
    AddPartition,
    DeletePartition,
    UbiAttach,
    UbiDetach,
    CreateVolume,
    UbifsMount,
    UbifsUnmount,
    MarkBad,
}

struct Mount {
    dir: PathBuf,
    /// The index of the UBI device, and the volume's id.
    ubi: usize,
    vol: u32,
    read_only: bool,
}

struct Inner {
    page: u32,
    block: u32,
    parts: Vec<Part>,
    subs: Vec<Sub>,
    /// The volumes of [`MemNand::with_layout`], for [`MemNand::with_ubi`].
    layout_vols: Vec<UbiVolumeInfo>,
    ubis: Vec<Ubi>,
    mounts: Vec<Mount>,
    /// Partitions that only [`Mtd::open_read_only`] opens.
    protected: HashSet<String>,
    /// Calls that fail once after this many more succeed.
    faults: HashMap<Call, u32>,
    /// Volume names: updates complete with a bit flipped.
    corrupt_updates: HashSet<String>,
    /// File names: unmounts keep them with a bit flipped.
    corrupt_files: HashSet<String>,
    /// The first bytes of a UBIFS that a mount formats.
    format_magic: [u8; 4],
    /// Erase/write/mark operations performed so far.
    ops: u64,
    /// Power fails during this operation (0-based).
    cut_at: Option<u64>,
    dead: bool,
    rng: u64,
    /// (partition, block): programs here flip a bit.
    corrupt_writes: HashSet<(String, usize)>,
    /// (partition, block): this many more programs here flip a bit.
    corrupt_next: HashMap<(String, usize), u32>,
    /// (partition, block): erases here fail.
    failing_erases: HashSet<(String, usize)>,
    /// (partition, page): the byte and the bits that the next programs, a
    /// count, leave at 1.
    weak_programs: HashMap<(String, usize), (usize, u8, u32)>,
    /// (partition, page): the next erases of its block, a count, leave
    /// the page as it was.
    stuck_erases: HashMap<(String, usize), u32>,
    oob_program: Option<OobProgram>,
    /// The operations performed since [`MemNand::record_ops`].
    ops_log: Option<Vec<Op>>,
}

impl Inner {
    fn rnd(&mut self) -> u64 {
        // xorshift64
        self.rng ^= self.rng << 13;
        self.rng ^= self.rng >> 7;
        self.rng ^= self.rng << 17;
        self.rng
    }
    /// Counts a mutating operation; true when power fails during it.
    fn step(&mut self) -> Result<bool> {
        if self.dead {
            return Err(off());
        }
        let cut = self.cut_at == Some(self.ops);
        self.ops += 1;
        if cut {
            self.dead = true;
        }
        Ok(cut)
    }

    fn log(&mut self, op: impl FnOnce() -> Op) {
        if let Some(log) = &mut self.ops_log {
            log.push(op());
        }
    }

    /// The out-of-band bytes a program of `data` leaves; `None` without
    /// [`MemNand::with_oob`].
    fn programmed_oob(&self, idx: usize, data: &[u8]) -> Option<Vec<u8>> {
        let program = self.oob_program?;
        let mut oob = vec![0xff; self.parts[idx].info.oob_size as usize];
        program(data, &mut oob);
        Some(oob)
    }

    /// The MTD device named `name`: its index, its partition, and the
    /// range of the partition it covers.
    fn mtd(&self, name: &str) -> Result<(u32, usize, u64, u64)> {
        if let Some((i, p)) = self
            .parts
            .iter()
            .enumerate()
            .find(|(_, p)| p.info.name == name)
        {
            return Ok((p.info.index, i, 0, p.info.size));
        }
        self.subs
            .iter()
            .find(|s| s.info.name == name)
            .map(|s| (s.info.index, s.parent, s.offset, s.info.size))
            .ok_or_else(|| HalError::Unavailable(format!("no MTD partition named {name}")))
    }

    fn attached(&mut self, partition: &str) -> Result<&mut Ubi> {
        let (index, ..) = self.mtd(partition)?;
        self.ubis
            .iter_mut()
            .find(|u| u.attached == Some(index))
            .ok_or_else(|| HalError::Unavailable(format!("no UBI device on {partition}")))
    }

    /// The index of the attached UBI device holding the volume named
    /// `name`, on `partition` unless `None`, and the volume's index there.
    fn find_volume(&self, partition: Option<&str>, name: &str) -> Result<(usize, usize)> {
        let on = partition.map(|p| self.mtd(p)).transpose()?;
        self.ubis
            .iter()
            .enumerate()
            .filter(|(_, u)| match on {
                Some((index, ..)) => u.attached == Some(index),
                None => u.attached.is_some(),
            })
            .find_map(|(i, u)| Some((i, u.vols.iter().position(|v| v.info.name == name)?)))
            .ok_or_else(|| HalError::Unavailable(format!("no UBI volume named {name}")))
    }

    fn vol_on(&self, partition: &str, volume: &str) -> Option<&Vol> {
        self.ubis
            .iter()
            .filter(|u| u.device && self.parts[u.part].info.name == partition)
            .flat_map(|u| &u.vols)
            .find(|v| v.info.name == volume)
    }

    fn fault(&mut self, call: Call) -> Result<()> {
        match self.faults.get_mut(&call) {
            Some(0) => {
                self.faults.remove(&call);
                Err(HalError::io(
                    format!("{call:?}"),
                    io::Error::other("failed"),
                ))
            }
            Some(n) => {
                *n -= 1;
                Ok(())
            }
            None => Ok(()),
        }
    }
}

fn off() -> HalError {
    HalError::Unavailable("power is off".into())
}

fn busy(what: String) -> HalError {
    HalError::io(what, io::ErrorKind::ResourceBusy.into())
}

/// UBI keeps volumes apart from the partition's bytes.  An attach formats
/// an erased range as a device whose volumes get the range's good blocks
/// less 4, each a block less UBI's headers.  A UBIFS mount writes the
/// volume's files into the directory, which must be empty, and the
/// unmount takes the directory's files back, by their paths under the
/// directory.  [`Mtd::open`] refuses an
/// added partition.
#[derive(Clone)]
pub struct MemNand(Arc<Mutex<Inner>>);

impl MemNand {
    /// A flash of `parts`, names and sizes in blocks, in that order, and
    /// UBI volumes `vols`.
    pub fn with_layout(
        page: u32,
        block: u32,
        parts: &[(&str, u32)],
        vols: Vec<UbiVolumeInfo>,
    ) -> Self {
        let parts = parts
            .iter()
            .enumerate()
            .map(|(i, (name, blocks))| Part {
                info: MtdInfo {
                    name: name.to_string(),
                    index: i as u32,
                    size: (*blocks * block) as u64,
                    erase_size: block,
                    write_size: page,
                    oob_size: 16,
                },
                data: vec![0xff; (*blocks * block) as usize],
                oob: vec![0xff; (*blocks * (block / page) * 16) as usize],
                bad: vec![false; *blocks as usize],
                erases: vec![0; *blocks as usize],
            })
            .collect();
        MemNand(Arc::new(Mutex::new(Inner {
            page,
            block,
            parts,
            subs: Vec::new(),
            layout_vols: vols,
            ubis: Vec::new(),
            mounts: Vec::new(),
            protected: HashSet::new(),
            faults: HashMap::new(),
            corrupt_updates: HashSet::new(),
            corrupt_files: HashSet::new(),
            format_magic: UBIFS_NODE_MAGIC,
            ops: 0,
            cut_at: None,
            dead: false,
            rng: 0x9e37_79b9_7f4a_7c15,
            corrupt_writes: HashSet::new(),
            corrupt_next: HashMap::new(),
            failing_erases: HashSet::new(),
            weak_programs: HashMap::new(),
            stuck_erases: HashMap::new(),
            oob_program: None,
            ops_log: None,
        })))
    }

    /// Gives every page `size` out-of-band bytes, which `program` fills
    /// at each page program, and which [`MtdPartition::read_raw`] reads.
    /// The first page of a block marked bad reads a marker of 0 in its
    /// first out-of-band byte.
    pub fn with_oob(self, size: u32, program: OobProgram) -> Self {
        let mut g = self.0.lock().unwrap();
        let pages_per_block = g.block / g.page;
        for p in &mut g.parts {
            p.info.oob_size = size;
            let pages = p.bad.len() as u32 * pages_per_block;
            p.oob = vec![0xff; (pages * size) as usize];
        }
        g.oob_program = Some(program);
        drop(g);
        self
    }

    /// Keeps every erase, write, and mark from now on, for
    /// [`MemNand::take_ops`].
    pub fn record_ops(&self) {
        self.0.lock().unwrap().ops_log = Some(Vec::new());
    }

    /// The operations kept since [`MemNand::record_ops`], which keeps
    /// recording.
    pub fn take_ops(&self) -> Vec<Op> {
        self.0
            .lock()
            .unwrap()
            .ops_log
            .as_mut()
            .map(std::mem::take)
            .unwrap_or_default()
    }

    /// Page `page` of partition `name` as [`MtdPartition::read_raw`]
    /// reads it: its data, then its out-of-band bytes.
    pub fn raw_page(&self, name: &str, page: usize) -> Vec<u8> {
        let g = self.0.lock().unwrap();
        let p = g
            .parts
            .iter()
            .find(|p| p.info.name == name)
            .expect("partition");
        let (size, oob) = (p.info.write_size as usize, p.info.oob_size as usize);
        let mut raw = p.data[page * size..(page + 1) * size].to_vec();
        raw.extend_from_slice(&p.oob[page * oob..(page + 1) * oob]);
        let pages_per_block = (g.block / g.page) as usize;
        if page.is_multiple_of(pages_per_block) && p.bad[page / pages_per_block] {
            raw[size] = 0;
        }
        raw
    }

    /// Stores page `page` of partition `name` as given, data then
    /// out-of-band bytes, bypassing NAND rules: a page a power cut tore.
    pub fn set_raw_page(&self, name: &str, page: usize, raw: &[u8]) {
        self.with(name, |p| {
            let (size, oob) = (p.info.write_size as usize, p.info.oob_size as usize);
            assert_eq!(raw.len(), size + oob, "a raw page");
            p.data[page * size..(page + 1) * size].copy_from_slice(&raw[..size]);
            p.oob[page * oob..(page + 1) * oob].copy_from_slice(&raw[size..]);
        })
    }

    /// Puts an attached UBI device on the partition `partition`, holding
    /// the volumes of [`Self::with_layout`], with `lebs` logical erase
    /// blocks of `leb` bytes for volumes.
    pub fn with_ubi(self, partition: &str, leb: u64, lebs: u64) -> Self {
        let mut g = self.0.lock().unwrap();
        let part = g
            .parts
            .iter()
            .position(|p| p.info.name == partition)
            .expect("partition");
        let info = g.parts[part].info.clone();
        let vols = std::mem::take(&mut g.layout_vols)
            .into_iter()
            .map(Vol::new)
            .collect();
        let vid_hdr_offset = g.page;
        g.ubis.push(Ubi {
            part,
            offset: 0,
            size: info.size,
            device: true,
            attached: Some(info.index),
            vid_hdr_offset,
            leb,
            lebs,
            vols,
        });
        drop(g);
        self
    }

    /// A volume's data; `None` while an update is unfinished.
    pub fn volume(&self, name: &str) -> Option<Vec<u8>> {
        let g = self.0.lock().unwrap();
        let v = g
            .ubis
            .iter()
            .flat_map(|u| &u.vols)
            .find(|v| v.info.name == name)
            .expect("volume");
        v.pending.is_none().then(|| v.data.clone())
    }

    /// The UBIFS on the volume named `volume`, once a mount formatted it.
    pub fn ubifs(&self, volume: &str) -> Option<Ubifs> {
        let g = self.0.lock().unwrap();
        g.ubis
            .iter()
            .flat_map(|u| &u.vols)
            .find(|v| v.info.name == volume)
            .and_then(|v| v.fs.clone())
    }

    /// The files of the UBIFS on the volume `volume` of the UBI device on
    /// `partition`, once a mount formatted it.
    pub fn ubifs_files(&self, partition: &str, volume: &str) -> Option<BTreeMap<String, Vec<u8>>> {
        let g = self.0.lock().unwrap();
        g.vol_on(partition, volume)?
            .fs
            .as_ref()
            .map(|fs| fs.files.clone())
    }

    /// The data of the volume `volume` of the UBI device on `partition`;
    /// `None` without the volume, or while an update is unfinished.
    pub fn volume_data(&self, partition: &str, volume: &str) -> Option<Vec<u8>> {
        let g = self.0.lock().unwrap();
        let v = g.vol_on(partition, volume)?;
        v.pending.is_none().then(|| v.data.clone())
    }

    /// The UBI devices the flash holds.
    pub fn ubi_devices(&self) -> Vec<UbiDevice> {
        let g = self.0.lock().unwrap();
        g.ubis
            .iter()
            .filter(|u| u.device)
            .map(|u| UbiDevice {
                partition: g.parts[u.part].info.name.clone(),
                offset: u.offset,
                size: u.size,
                vid_hdr_offset: u.vid_hdr_offset,
                attached: u.attached.is_some(),
                volumes: u.vols.iter().map(|v| v.info.clone()).collect(),
            })
            .collect()
    }

    /// Protects partition `name` from writes, as a kernel can.
    pub fn protect(&self, name: &str) {
        self.0.lock().unwrap().protected.insert(name.into());
    }

    /// The call `call` after the next `after` such calls fails, once.
    pub fn fail(&self, call: Call, after: u32) {
        self.0.lock().unwrap().faults.insert(call, after);
    }

    /// Updates of volumes named `name` complete with a bit flipped.
    pub fn corrupt_updates(&self, name: &str) {
        self.0.lock().unwrap().corrupt_updates.insert(name.into());
    }

    /// Unmounts keep the files named `name`, once written, with a bit flipped.
    pub fn corrupt_files(&self, name: &str) {
        self.0.lock().unwrap().corrupt_files.insert(name.into());
    }

    /// Mounts format an empty volume with `magic` for UBIFS's own, as a
    /// kernel that ciphers its nodes does.
    pub fn format_ubifs_as(&self, magic: [u8; 4]) {
        self.0.lock().unwrap().format_magic = magic;
    }

    fn with<R>(&self, name: &str, f: impl FnOnce(&mut Part) -> R) -> R {
        let mut g = self.0.lock().unwrap();
        f(g.parts
            .iter_mut()
            .find(|p| p.info.name == name)
            .expect("partition"))
    }

    pub fn contents(&self, name: &str) -> Vec<u8> {
        self.with(name, |p| p.data.clone())
    }
    /// Whole flash, for "nothing changed" comparisons.
    pub fn snapshot(&self) -> Vec<Vec<u8>> {
        self.0
            .lock()
            .unwrap()
            .parts
            .iter()
            .map(|p| p.data.clone())
            .collect()
    }
    /// Loads raw contents at the start of a partition, bypassing NAND rules.
    /// With [`MemNand::with_oob`], every page that holds a byte other than
    /// `0xff` gets the out-of-band bytes of a program.
    pub fn load(&self, name: &str, data: &[u8]) {
        let mut g = self.0.lock().unwrap();
        let idx = g
            .parts
            .iter()
            .position(|p| p.info.name == name)
            .expect("partition");
        let page = g.page as usize;
        let p = &mut g.parts[idx];
        p.data.fill(0xff);
        p.data[..data.len()].copy_from_slice(data);
        p.oob.fill(0xff);
        let oob_size = p.info.oob_size as usize;
        for (i, chunk) in data.chunks(page).enumerate() {
            if chunk.iter().all(|&b| b == 0xff) {
                continue;
            }
            let start = i * page;
            let whole = g.parts[idx].data[start..start + page].to_vec();
            if let Some(oob) = g.programmed_oob(idx, &whole) {
                g.parts[idx].oob[i * oob_size..(i + 1) * oob_size].copy_from_slice(&oob);
            }
        }
    }
    /// Flips one bit, bypassing NAND rules (flash that changed by itself).
    pub fn flip_bit(&self, name: &str, offset: usize) {
        self.with(name, |p| p.data[offset] ^= 0x04)
    }
    /// An independent flash with the same contents and bad blocks.
    pub fn clone_contents(&self) -> MemNand {
        let g = self.0.lock().unwrap();
        let blocks = |size: u64| (size / g.block as u64) as u32;
        let parts: Vec<_> = g
            .parts
            .iter()
            .map(|p| (p.info.name.as_str(), blocks(p.info.size)))
            .collect();
        let copy = MemNand::with_layout(g.page, g.block, &parts, g.layout_vols.clone());
        let mut c = copy.0.lock().unwrap();
        c.ubis.clone_from(&g.ubis);
        c.subs.clone_from(&g.subs);
        c.oob_program = g.oob_program;
        for (to, from) in c.parts.iter_mut().zip(&g.parts) {
            to.info.oob_size = from.info.oob_size;
            to.data.clone_from(&from.data);
            to.oob.clone_from(&from.oob);
            to.bad.clone_from(&from.bad);
        }
        drop(c);
        copy
    }
    pub fn set_bad(&self, name: &str, block: usize) {
        self.with(name, |p| p.bad[block] = true)
    }
    pub fn is_bad(&self, name: &str, block: usize) -> bool {
        self.with(name, |p| p.bad[block])
    }
    pub fn erases(&self, name: &str) -> u32 {
        self.with(name, |p| p.erases.iter().sum())
    }
    pub fn corrupt_writes(&self, name: &str, block: usize) {
        self.0
            .lock()
            .unwrap()
            .corrupt_writes
            .insert((name.to_string(), block));
    }
    pub fn corrupt_next_writes(&self, name: &str, block: usize, n: u32) {
        self.0
            .lock()
            .unwrap()
            .corrupt_next
            .insert((name.to_string(), block), n);
    }
    pub fn fail_erases(&self, name: &str, block: usize) {
        self.0
            .lock()
            .unwrap()
            .failing_erases
            .insert((name.to_string(), block));
    }
    /// The next `times` programs of page `page` of partition `name`
    /// complete with the bits of `mask` in the page's byte `at` left at 1.
    pub fn weak_programs(&self, name: &str, page: usize, at: usize, mask: u8, times: u32) {
        self.0
            .lock()
            .unwrap()
            .weak_programs
            .insert((name.to_string(), page), (at, mask, times));
    }
    /// The next `times` erases of the block that holds page `page` of
    /// partition `name` complete with the page as it was.
    pub fn stuck_erases(&self, name: &str, page: usize, times: u32) {
        self.0
            .lock()
            .unwrap()
            .stuck_erases
            .insert((name.to_string(), page), times);
    }
    pub fn ops(&self) -> u64 {
        self.0.lock().unwrap().ops
    }
    /// Arms a power cut during the `n`th mutating operation from now.
    pub fn cut_after(&self, n: u64, seed: u64) {
        let mut g = self.0.lock().unwrap();
        g.cut_at = Some(g.ops + n);
        g.rng = seed.wrapping_mul(0x2545_f491_4f6c_dd1d) | 1;
    }
    pub fn is_dead(&self) -> bool {
        self.0.lock().unwrap().dead
    }
    pub fn power_on(&self) {
        let mut g = self.0.lock().unwrap();
        g.dead = false;
        g.cut_at = None;
    }
    /// [`Self::power_on`], with the kernel's state of a restart: no
    /// mounts, no UBI device attached, and no added partitions.
    pub fn restart(&self) {
        self.power_on();
        let mut g = self.0.lock().unwrap();
        g.mounts.clear();
        for u in &mut g.ubis {
            u.attached = None;
        }
        g.subs.clear();
    }
    /// Loads `data` into the range of the UBI device of [`Self::with_ubi`],
    /// detached, in place of the device.
    pub fn stock_ubi(&self, data: &[u8]) {
        let mut guard = self.0.lock().unwrap();
        let g = &mut *guard;
        let u = g.ubis.first_mut().expect("a UBI device");
        (u.device, u.attached) = (false, None);
        u.vols.clear();
        let range = &mut g.parts[u.part].data[u.offset as usize..(u.offset + u.size) as usize];
        range.fill(0xff);
        range[..data.len()].copy_from_slice(data);
    }
    /// Replaces the volumes of the UBI device of [`Self::with_ubi`].
    pub fn set_ubi_volumes(&self, vols: Vec<UbiVolumeInfo>) {
        let mut g = self.0.lock().unwrap();
        g.ubis.first_mut().expect("a UBI device").vols = vols.into_iter().map(Vol::new).collect();
    }
    /// Whether a UBI device is attached.
    pub fn ubi_attached(&self) -> bool {
        self.0
            .lock()
            .unwrap()
            .ubis
            .iter()
            .any(|u| u.attached.is_some())
    }
}

impl MemNand {
    fn open_volume(&self, partition: Option<&str>, name: &str) -> Result<Box<dyn UbiVolume>> {
        let g = self.0.lock().unwrap();
        let (ubi, v) = g.find_volume(partition, name)?;
        let info = g.ubis[ubi].vols[v].info.clone();
        Ok(Box::new(MemVol {
            nand: self.clone(),
            ubi,
            info,
        }))
    }

    fn mount(
        &self,
        partition: Option<&str>,
        volume: &str,
        dir: &Path,
        options: &str,
        read_only: bool,
        version: Option<u32>,
    ) -> Result<()> {
        let mut guard = self.0.lock().unwrap();
        let g = &mut *guard;
        if g.dead {
            return Err(off());
        }
        g.fault(Call::UbifsMount)?;
        let what = || format!("mount {volume} at {}", dir.display());
        let (ubi, v) = g.find_volume(partition, volume)?;
        let id = g.ubis[ubi].vols[v].info.id;
        if g.mounts
            .iter()
            .any(|m| m.dir == dir || (m.ubi, m.vol) == (ubi, id))
        {
            return Err(busy(what()));
        }
        if std::fs::read_dir(dir)
            .map_err(|e| HalError::io(what(), e))?
            .next()
            .is_some()
        {
            return Err(HalError::Invalid(format!("{} is not empty", dir.display())));
        }
        let vol = &mut g.ubis[ubi].vols[v];
        if vol.fs.is_none() {
            let word = |at| {
                let bytes = vol.data.get(at..at + 4);
                bytes.map(|b| u32::from_le_bytes(b.try_into().unwrap()))
            };
            let made = vol.data.starts_with(&UBIFS_NODE_MAGIC);
            let version = match (made, word(80)) {
                (true, version) => version,
                (false, None) if !read_only && vol.data.is_empty() => {
                    vol.data = g.format_magic.to_vec();
                    version.or(Some(UBIFS_FORMAT_VERSION))
                }
                _ => None,
            };
            let version = version
                .filter(|_| vol.pending.is_none())
                .ok_or_else(|| HalError::io(what(), io::ErrorKind::InvalidInput.into()))?;
            vol.fs = Some(Ubifs {
                version,
                options: options.into(),
                files: BTreeMap::new(),
            });
        }
        for (name, data) in &vol.fs.as_ref().unwrap().files {
            let path = dir.join(name);
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent).map_err(|e| HalError::io(what(), e))?;
            }
            std::fs::write(path, data).map_err(|e| HalError::io(what(), e))?;
        }
        g.mounts.push(Mount {
            dir: dir.into(),
            ubi,
            vol: id,
            read_only,
        });
        Ok(())
    }
}

impl Mtd for MemNand {
    fn partitions(&self) -> Result<Vec<MtdInfo>> {
        let g = self.0.lock().unwrap();
        let parts = g.parts.iter().map(|p| p.info.clone());
        Ok(parts.chain(g.subs.iter().map(|s| s.info.clone())).collect())
    }
    fn open(&mut self, name: &str) -> Result<Box<dyn MtdPartition>> {
        if self.0.lock().unwrap().protected.contains(name) {
            return Err(HalError::io(name, io::ErrorKind::PermissionDenied.into()));
        }
        self.open_read_only(name)
    }
    fn open_read_only(&mut self, name: &str) -> Result<Box<dyn MtdPartition>> {
        let g = self.0.lock().unwrap();
        if g.subs.iter().any(|s| s.info.name == name) {
            return Err(HalError::Unsupported("the data of an added partition"));
        }
        let (idx, p) = g
            .parts
            .iter()
            .enumerate()
            .find(|(_, p)| p.info.name == name)
            .ok_or_else(|| HalError::Unavailable(format!("no MTD partition named {name}")))?;
        Ok(Box::new(MemPart {
            nand: self.clone(),
            idx,
            info: p.info.clone(),
        }))
    }
    fn add_partition(&mut self, parent: &str, name: &str, offset: u64, size: u64) -> Result<()> {
        let mut g = self.0.lock().unwrap();
        g.fault(Call::AddPartition)?;
        let (idx, p) = g
            .parts
            .iter()
            .enumerate()
            .find(|(_, p)| p.info.name == parent)
            .ok_or_else(|| HalError::Unavailable(format!("no MTD partition named {parent}")))?;
        let block = u64::from(p.info.erase_size);
        if size == 0
            || !offset.is_multiple_of(block)
            || !size.is_multiple_of(block)
            || offset.checked_add(size).is_none_or(|end| end > p.info.size)
        {
            return Err(HalError::Invalid(format!(
                "{name}: {size:#x} bytes at {offset:#x} in {parent}"
            )));
        }
        let mut info = p.info.clone();
        let used: HashSet<u32> = g
            .parts
            .iter()
            .map(|p| &p.info)
            .chain(g.subs.iter().map(|s| &s.info))
            .map(|i| i.index)
            .collect();
        info.index = (0..).find(|i| !used.contains(i)).unwrap();
        info.name = name.into();
        info.size = size;
        g.subs.push(Sub {
            info,
            parent: idx,
            offset,
        });
        Ok(())
    }
    fn delete_partition(&mut self, parent: &str, name: &str) -> Result<()> {
        let mut g = self.0.lock().unwrap();
        g.fault(Call::DeletePartition)?;
        let (_, idx, ..) = g.mtd(parent)?;
        let i = g
            .subs
            .iter()
            .position(|s| s.parent == idx && s.info.name == name)
            .ok_or_else(|| HalError::Unavailable(format!("no MTD partition named {name}")))?;
        let index = g.subs[i].info.index;
        if g.ubis.iter().any(|u| u.attached == Some(index)) {
            return Err(busy(format!("delete {name}")));
        }
        g.subs.remove(i);
        Ok(())
    }
    fn ubi_volume(&mut self, name: &str) -> Result<Box<dyn UbiVolume>> {
        self.open_volume(None, name)
    }
    fn ubi_volume_on(&mut self, partition: &str, name: &str) -> Result<Box<dyn UbiVolume>> {
        self.open_volume(Some(partition), name)
    }
    fn ubi_attach(&mut self, partition: &str) -> Result<()> {
        self.ubi_attach_with(partition, 0)
    }
    fn ubi_attach_with(&mut self, partition: &str, vid_hdr_offset: u32) -> Result<()> {
        let mut guard = self.0.lock().unwrap();
        let g = &mut *guard;
        let (index, part, offset, size) = g.mtd(partition)?;
        if g.ubis.iter().any(|u| u.attached == Some(index)) {
            return Ok(());
        }
        if g.dead {
            return Err(off());
        }
        g.fault(Call::UbiAttach)?;
        let vid = match vid_hdr_offset {
            0 => g.page,
            n => n,
        };
        let fail = |what: &str| {
            Err(HalError::io(
                format!("attach {partition}"),
                io::Error::other(what),
            ))
        };
        let here = |u: &Ubi| (u.part, u.offset, u.size) == (part, offset, size);
        if let Some(u) = g.ubis.iter_mut().find(|u| u.device && here(u)) {
            if u.vid_hdr_offset != vid {
                return fail("another VID header offset");
            }
            u.attached = Some(index);
            return Ok(());
        }
        let end = offset + size;
        let overlaps = g
            .ubis
            .iter()
            .any(|u| u.device && u.part == part && u.offset < end && offset < u.offset + u.size);
        let block = u64::from(g.block);
        let p = &g.parts[part];
        let blocks = (offset / block) as usize..(end / block) as usize;
        let empty = vec![0xff; block as usize];
        let erased = blocks
            .clone()
            .all(|b| p.bad[b] || p.data[b * block as usize..(b + 1) * block as usize] == empty);
        if overlaps || !erased {
            return fail("no UBI device");
        }
        match g.ubis.iter_mut().find(|u| here(u)) {
            Some(u) => {
                u.vols.clear();
                (u.device, u.attached, u.vid_hdr_offset) = (true, Some(index), vid);
            }
            None => {
                let good = blocks.filter(|&b| !p.bad[b]).count() as u64;
                let page = u64::from(g.page);
                let data_offset = (u64::from(vid) + UBI_VID_HDR_SIZE).div_ceil(page) * page;
                g.ubis.push(Ubi {
                    part,
                    offset,
                    size,
                    device: true,
                    attached: Some(index),
                    vid_hdr_offset: vid,
                    leb: block - data_offset,
                    lebs: good.saturating_sub(UBI_RESERVED),
                    vols: Vec::new(),
                });
            }
        }
        Ok(())
    }
    fn ubi_device(&mut self, partition: &str) -> Result<UbiDeviceInfo> {
        let mut g = self.0.lock().unwrap();
        let u = g.attached(partition)?;
        let used: u64 = u.vols.iter().map(|v| v.info.size / u.leb).sum();
        Ok(UbiDeviceInfo {
            leb_size: u.leb as u32,
            free_lebs: (u.lebs - used) as u32,
        })
    }
    fn ubi_detach(&mut self, partition: &str) -> Result<()> {
        let mut g = self.0.lock().unwrap();
        let (index, ..) = g.mtd(partition)?;
        let Some(i) = g.ubis.iter().position(|u| u.attached == Some(index)) else {
            return Ok(());
        };
        g.fault(Call::UbiDetach)?;
        if g.mounts.iter().any(|m| m.ubi == i) {
            return Err(busy(format!("detach {partition}")));
        }
        g.ubis[i].attached = None;
        Ok(())
    }
    fn ubi_volumes(&mut self, partition: &str) -> Result<Vec<UbiVolumeInfo>> {
        let mut g = self.0.lock().unwrap();
        let u = g.attached(partition)?;
        Ok(u.vols.iter().map(|v| v.info.clone()).collect())
    }
    fn ubi_create_volume(
        &mut self,
        partition: &str,
        id: u32,
        name: &str,
        size: Option<u64>,
        is_static: bool,
    ) -> Result<()> {
        let mut g = self.0.lock().unwrap();
        g.fault(Call::CreateVolume)?;
        if g.step()? {
            return Err(off());
        }
        let u = g.attached(partition)?;
        if u.vols
            .iter()
            .any(|v| v.info.name == name || v.info.id == id)
        {
            return Err(HalError::Invalid(format!("volume {name} or {id} exists")));
        }
        let free = u.lebs - u.vols.iter().map(|v| v.info.size / u.leb).sum::<u64>();
        let want = size.map_or(free, |b| b.div_ceil(u.leb));
        if want == 0 || want > free {
            return Err(HalError::Invalid(format!(
                "{want} LEBs for {name}; {free} free"
            )));
        }
        let size = want * u.leb;
        u.vols.push(Vol::new(UbiVolumeInfo {
            id,
            name: name.into(),
            size,
            is_static,
        }));
        Ok(())
    }
    fn ubifs_mount(
        &mut self,
        volume: &str,
        dir: &Path,
        options: &str,
        version: Option<u32>,
    ) -> Result<()> {
        self.mount(None, volume, dir, options, false, version)
    }
    fn ubifs_mount_on(
        &mut self,
        partition: &str,
        volume: &str,
        dir: &Path,
        options: &str,
        read_only: bool,
        version: Option<u32>,
    ) -> Result<()> {
        self.mount(Some(partition), volume, dir, options, read_only, version)
    }
    fn ubifs_unmount(&mut self, dir: &Path) -> Result<()> {
        let mut guard = self.0.lock().unwrap();
        let g = &mut *guard;
        g.fault(Call::UbifsUnmount)?;
        let what = || format!("unmount {}", dir.display());
        let i = g
            .mounts
            .iter()
            .position(|m| m.dir == dir)
            .ok_or_else(|| HalError::io(what(), io::ErrorKind::InvalidInput.into()))?;
        let mut files = BTreeMap::new();
        let mut dirs = vec![dir.to_path_buf()];
        while let Some(d) = dirs.pop() {
            for entry in std::fs::read_dir(&d).map_err(|e| HalError::io(what(), e))? {
                let path = entry.map_err(|e| HalError::io(what(), e))?.path();
                if path.is_dir() {
                    dirs.push(path);
                    continue;
                }
                let mut data = std::fs::read(&path).map_err(|e| HalError::io(what(), e))?;
                let name = path
                    .strip_prefix(dir)
                    .unwrap()
                    .to_string_lossy()
                    .into_owned();
                let (ubi, vol) = (&g.ubis[g.mounts[i].ubi], g.mounts[i].vol);
                let old = ubi.vols.iter().find(|v| v.info.id == vol);
                let old = old.and_then(|v| v.fs.as_ref()?.files.get(&name));
                if g.corrupt_files.contains(&name)
                    && old != Some(&data)
                    && let Some(b) = data.first_mut()
                {
                    *b ^= 0x10;
                }
                files.insert(name, data);
            }
        }
        for entry in std::fs::read_dir(dir).map_err(|e| HalError::io(what(), e))? {
            let path = entry.map_err(|e| HalError::io(what(), e))?.path();
            match path.is_dir() {
                true => std::fs::remove_dir_all(&path),
                false => std::fs::remove_file(&path),
            }
            .map_err(|e| HalError::io(what(), e))?;
        }
        let m = g.mounts.remove(i);
        if m.read_only {
            return Ok(());
        }
        if g.step()? {
            return Err(off());
        }
        let vol = g.ubis[m.ubi].vols.iter_mut().find(|v| v.info.id == m.vol);
        vol.and_then(|v| v.fs.as_mut())
            .expect("a mounted UBIFS")
            .files = files;
        Ok(())
    }
}

struct MemVol {
    nand: MemNand,
    /// The UBI device's index.
    ubi: usize,
    info: UbiVolumeInfo,
}

impl MemVol {
    fn vol<'a>(&self, g: &'a mut Inner) -> Result<&'a mut Vol> {
        g.ubis[self.ubi]
            .vols
            .iter_mut()
            .find(|v| v.info.id == self.info.id)
            .ok_or_else(|| HalError::Unavailable(format!("no UBI volume {}", self.info.name)))
    }
}

impl UbiVolume for MemVol {
    fn info(&self) -> &UbiVolumeInfo {
        &self.info
    }

    fn start_update(&mut self, len: u64) -> Result<()> {
        let mut g = self.nand.0.lock().unwrap();
        if g.step()? {
            self.vol(&mut g)?.pending = Some(len);
            return Err(off());
        }
        if len > self.info.size {
            return Err(HalError::Invalid(format!("{len} bytes do not fit")));
        }
        let v = self.vol(&mut g)?;
        v.data.clear();
        v.fs = None;
        v.pending = (len > 0).then_some(len);
        Ok(())
    }

    fn write(&mut self, data: &[u8]) -> Result<()> {
        let mut guard = self.nand.0.lock().unwrap();
        let g = &mut *guard;
        if g.step()? {
            return Err(off());
        }
        let corrupt = g.corrupt_updates.contains(&self.info.name);
        let v = self.vol(g)?;
        let left = v
            .pending
            .ok_or_else(|| HalError::Invalid("no update is running".into()))?;
        if data.len() as u64 > left {
            return Err(HalError::Invalid("more data than the update".into()));
        }
        v.data.extend_from_slice(data);
        v.pending = Some(left - data.len() as u64).filter(|&n| n > 0);
        if corrupt && v.pending.is_none() {
            v.data[0] ^= 0x10;
        }
        Ok(())
    }

    fn read(&mut self, offset: u64, buf: &mut [u8]) -> Result<()> {
        let mut g = self.nand.0.lock().unwrap();
        if g.dead {
            return Err(off());
        }
        let v = self.vol(&mut g)?;
        let end = offset + buf.len() as u64;
        let len = match v.info.is_static {
            true => v.data.len() as u64,
            false => v.info.size,
        };
        if v.pending.is_some() || end > len {
            return Err(HalError::io("read", std::io::Error::other("unreadable")));
        }
        let data = v.data.get(offset as usize..).unwrap_or_default();
        let n = data.len().min(buf.len());
        buf[..n].copy_from_slice(&data[..n]);
        buf[n..].fill(0xff);
        Ok(())
    }

    fn data_len(&mut self) -> Result<u64> {
        let mut g = self.nand.0.lock().unwrap();
        if g.dead {
            return Err(off());
        }
        let v = self.vol(&mut g)?;
        match (v.pending, v.info.is_static) {
            (Some(_), _) => Err(HalError::io("read", std::io::Error::other("unreadable"))),
            (None, true) => Ok(v.data.len() as u64),
            (None, false) => Ok(v.info.size),
        }
    }
}

struct MemPart {
    nand: MemNand,
    idx: usize,
    info: MtdInfo,
}

impl MtdPartition for MemPart {
    fn info(&self) -> &MtdInfo {
        &self.info
    }

    fn is_bad(&mut self, offset: u64) -> Result<bool> {
        let g = self.nand.0.lock().unwrap();
        if g.dead {
            return Err(off());
        }
        Ok(g.parts[self.idx].bad[(offset / g.block as u64) as usize])
    }

    fn erase(&mut self, offset: u64) -> Result<()> {
        assert_eq!(
            offset % self.info.erase_size as u64,
            0,
            "erase must be block aligned"
        );
        let mut g = self.nand.0.lock().unwrap();
        let cut = g.step()?;
        let block = (offset / g.block as u64) as usize;
        if g.parts[self.idx].bad[block] {
            return Err(HalError::BadBlock(offset));
        }
        for u in &mut g.ubis {
            if u.part == self.idx && (u.offset..u.offset + u.size).contains(&offset) {
                u.device = false;
            }
        }
        if g.failing_erases.contains(&(self.info.name.clone(), block)) {
            return Err(HalError::io("erase", std::io::Error::other("erase failed")));
        }
        let range = offset as usize..offset as usize + g.block as usize;
        let oob_size = self.info.oob_size as usize;
        let page_len = g.page as usize;
        let pages = g.block as usize / page_len;
        let oob = block * pages * oob_size..(block + 1) * pages * oob_size;
        let name = self.info.name.clone();
        let stuck = (block * pages..(block + 1) * pages).find(|&n| {
            g.stuck_erases
                .get_mut(&(name.clone(), n))
                .filter(|times| **times > 0)
                .map(|times| *times -= 1)
                .is_some()
        });
        match stuck {
            Some(n) => g.log(|| Op::StuckErase {
                part: name,
                offset,
                kept: (n * page_len) as u64,
            }),
            None => g.log(|| Op::Erase { part: name, offset }),
        }
        if cut {
            // Half-erased: bits drift toward 1.
            for i in range {
                let r = g.rnd() as u8;
                g.parts[self.idx].data[i] |= r;
            }
            for i in oob {
                let r = g.rnd() as u8;
                g.parts[self.idx].oob[i] |= r;
            }
            return Err(off());
        }
        let p = &mut g.parts[self.idx];
        p.erases[block] += 1;
        let kept = stuck.map(|n| {
            (
                p.data[n * page_len..(n + 1) * page_len].to_vec(),
                p.oob[n * oob_size..(n + 1) * oob_size].to_vec(),
            )
        });
        p.data[range].fill(0xff);
        p.oob[oob].fill(0xff);
        if let (Some(n), Some((data, spare))) = (stuck, kept) {
            p.data[n * page_len..(n + 1) * page_len].copy_from_slice(&data);
            p.oob[n * oob_size..(n + 1) * oob_size].copy_from_slice(&spare);
        }
        Ok(())
    }

    fn read_raw(&mut self, offset: u64, buf: &mut [u8]) -> Result<()> {
        let g = self.nand.0.lock().unwrap();
        if g.dead {
            return Err(off());
        }
        let (page, oob) = (g.page as usize, self.info.oob_size as usize);
        assert_eq!(offset as usize % page, 0, "raw reads are page aligned");
        assert_eq!(buf.len() % (page + oob), 0, "raw reads are whole pages");
        let p = &g.parts[self.idx];
        let pages_per_block = g.block as usize / page;
        for (i, chunk) in buf.chunks_mut(page + oob).enumerate() {
            let n = offset as usize / page + i;
            chunk[..page].copy_from_slice(&p.data[n * page..(n + 1) * page]);
            chunk[page..].copy_from_slice(&p.oob[n * oob..(n + 1) * oob]);
            if n.is_multiple_of(pages_per_block) && p.bad[n / pages_per_block] {
                chunk[page] = 0;
            }
        }
        Ok(())
    }

    fn read(&mut self, offset: u64, buf: &mut [u8]) -> Result<()> {
        let g = self.nand.0.lock().unwrap();
        if g.dead {
            return Err(off());
        }
        let d = &g.parts[self.idx].data;
        let end = offset as usize + buf.len();
        assert!(end <= d.len(), "read past the end of {}", self.info.name);
        buf.copy_from_slice(&d[offset as usize..end]);
        Ok(())
    }

    fn write(&mut self, offset: u64, data: &[u8]) -> Result<()> {
        assert_eq!(
            offset % self.info.write_size as u64,
            0,
            "write must be page aligned"
        );
        let mut g = self.nand.0.lock().unwrap();
        let cut = g.step()?;
        let start = offset as usize;
        assert!(
            start + data.len() <= g.parts[self.idx].data.len(),
            "write past the end"
        );
        let first = start / g.block as usize;
        let last = (start + data.len().max(1) - 1) / g.block as usize;
        if (first..=last).any(|b| g.parts[self.idx].bad[b]) {
            return Err(HalError::BadBlock(offset));
        }
        let pages = data.len().div_ceil(g.page as usize);
        let (whole, torn) = if cut {
            let k = (g.rnd() % pages.max(1) as u64) as usize;
            (k, true)
        } else {
            (pages, false)
        };
        let name = self.info.name.clone();
        let page = g.page as usize;
        let weak = (start / page..start / page + pages).find_map(|n| {
            let (at, mask, times) = g.weak_programs.get_mut(&(name.clone(), n))?;
            (*times > 0).then(|| {
                *times -= 1;
                (n * page + *at, *mask)
            })
        });
        match weak {
            Some((at, mask)) => g.log(|| Op::WeakWrite {
                part: name,
                offset,
                data: data.to_vec(),
                at: at as u64,
                mask,
            }),
            None => g.log(|| Op::Write {
                part: name,
                offset,
                data: data.to_vec(),
            }),
        }
        let whole_len = (whole * page).min(data.len());
        for (i, d) in data[..whole_len].iter().enumerate() {
            let left = match weak {
                Some((at, mask)) if at == start + i => mask,
                _ => 0,
            };
            // NAND programming only clears bits.
            g.parts[self.idx].data[start + i] &= *d | left;
        }
        let oob_size = self.info.oob_size as usize;
        let oob_of = |g: &Inner, n: usize| {
            let mut padded = vec![0xff; page];
            let chunk = &data[n * page..((n + 1) * page).min(data.len())];
            padded[..chunk.len()].copy_from_slice(chunk);
            g.programmed_oob(self.idx, &padded)
        };
        let first_page = start / page;
        for n in 0..whole.min(pages) {
            if let Some(oob) = oob_of(&g, n) {
                let at = (first_page + n) * oob_size;
                for (o, v) in g.parts[self.idx].oob[at..at + oob_size].iter_mut().zip(oob) {
                    *o &= v;
                }
            }
        }
        if torn {
            let end = (whole_len + page).min(data.len());
            for (i, d) in data[..end].iter().enumerate().skip(whole_len) {
                let r = g.rnd() as u8;
                g.parts[self.idx].data[start + i] &= *d | r;
            }
            if whole < pages
                && let Some(oob) = oob_of(&g, whole)
            {
                let at = (first_page + whole) * oob_size;
                for (k, v) in oob.into_iter().enumerate() {
                    let r = g.rnd() as u8;
                    g.parts[self.idx].oob[at + k] &= v | r;
                }
            }
            return Err(off());
        }
        let name = self.info.name.clone();
        let mut corrupt = (first..=last).any(|b| g.corrupt_writes.contains(&(name.clone(), b)));
        for b in first..=last {
            if let Some(n) = g.corrupt_next.get_mut(&(name.clone(), b))
                && *n > 0
            {
                *n -= 1;
                corrupt = true;
            }
        }
        if !data.is_empty() && corrupt {
            g.parts[self.idx].data[start] ^= 0x10;
        }
        Ok(())
    }

    fn mark_bad(&mut self, offset: u64) -> Result<()> {
        let mut g = self.nand.0.lock().unwrap();
        g.fault(Call::MarkBad)?;
        g.step()?;
        let name = self.info.name.clone();
        g.log(|| Op::MarkBad { part: name, offset });
        let block = (offset / g.block as u64) as usize;
        g.parts[self.idx].bad[block] = true;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn programming_only_clears_bits() {
        let mut nand = MemNand::with_layout(512, 4096, &[("p", 1)], Vec::new());
        let mut p = nand.open("p").unwrap();
        p.write(0, &[0x0f; 512]).unwrap();
        p.write(0, &[0xf0; 512]).unwrap();
        let mut b = [0u8; 4];
        p.read(0, &mut b).unwrap();
        assert_eq!(b, [0; 4]);
        p.erase(0).unwrap();
        p.read(0, &mut b).unwrap();
        assert_eq!(b, [0xff; 4]);
    }

    #[test]
    fn weak_cells_leave_a_program_or_an_erase_short() {
        let mut nand = MemNand::with_layout(512, 4096, &[("p", 2)], Vec::new());
        nand.record_ops();
        nand.weak_programs("p", 1, 3, 0x81, 1);
        let mut p = nand.open("p").unwrap();
        let mut b = [0u8; 512];
        for want in [0x81, 0] {
            p.erase(0).unwrap();
            p.write(0, &[0; 1024]).unwrap();
            p.read(512, &mut b).unwrap();
            assert_eq!(b[3], want);
            assert!(b.iter().enumerate().all(|(i, &x)| i == 3 || x == 0));
        }
        assert!(matches!(
            &nand.take_ops()[1],
            Op::WeakWrite {
                at: 515,
                mask: 0x81,
                ..
            }
        ));

        p.write(4096, &[0; 4096]).unwrap();
        nand.stuck_erases("p", 9, 2);
        for want in [0, 0, 0xff] {
            p.erase(4096).unwrap();
            p.read(4096 + 512, &mut b).unwrap();
            assert!(b.iter().all(|&x| x == want), "{want}");
            p.read(4096, &mut b).unwrap();
            assert!(b.iter().all(|&x| x == 0xff));
        }
    }
}
