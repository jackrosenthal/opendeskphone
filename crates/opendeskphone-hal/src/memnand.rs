//! An in-memory NAND for tests: bad blocks, failing blocks, power cuts that
//! leave the interrupted erase or write half done, weak cells that leave a
//! program or an erase short, a UBI device on a partition, and, with
//! [`MemNand::with_oob`], out-of-band bytes and raw page reads.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};

use crate::{HalError, Mtd, MtdInfo, MtdPartition, Result, UbiVolume, UbiVolumeInfo};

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

struct Vol {
    info: UbiVolumeInfo,
    data: Vec<u8>,
    /// Bytes an update still expects; reads fail until it is done.
    pending: Option<u64>,
}

/// The UBI device on a partition.
#[derive(Clone)]
struct Ubi {
    /// The partition's index.
    part: usize,
    /// The partition holds a UBI device, whose volumes are `Inner::vols`.
    /// An erase of any of its blocks destroys the device.
    device: bool,
    attached: bool,
    leb: u64,
    /// Logical erase blocks for volumes.
    lebs: u64,
}

struct Inner {
    page: u32,
    block: u32,
    parts: Vec<Part>,
    vols: Vec<Vol>,
    ubi: Option<Ubi>,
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

    fn ubi(&mut self, partition: &str) -> Result<&mut Ubi> {
        let parts = &self.parts;
        self.ubi
            .as_mut()
            .filter(|u| parts[u.part].info.name == partition)
            .ok_or_else(|| HalError::Unavailable(format!("UBI on {partition}")))
    }

    fn attached(&mut self, partition: &str) -> Result<&mut Ubi> {
        Some(self.ubi(partition)?)
            .filter(|u| u.attached)
            .ok_or_else(|| HalError::Unavailable(format!("no UBI device on {partition}")))
    }
}

fn off() -> HalError {
    HalError::Unavailable("power is off".into())
}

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
        let vols = vols
            .into_iter()
            .map(|info| Vol {
                info,
                data: Vec::new(),
                pending: None,
            })
            .collect();
        MemNand(Arc::new(Mutex::new(Inner {
            page,
            block,
            parts,
            vols,
            ubi: None,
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
        g.ubi = Some(Ubi {
            part,
            device: true,
            attached: true,
            leb,
            lebs,
        });
        drop(g);
        self
    }

    /// A volume's data; `None` while an update is unfinished.
    pub fn volume(&self, name: &str) -> Option<Vec<u8>> {
        let g = self.0.lock().unwrap();
        let v = g.vols.iter().find(|v| v.info.name == name).expect("volume");
        v.pending.is_none().then(|| v.data.clone())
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
        let vols = g.vols.iter().map(|v| v.info.clone()).collect();
        let copy = MemNand::with_layout(g.page, g.block, &parts, vols);
        let mut c = copy.0.lock().unwrap();
        c.ubi.clone_from(&g.ubi);
        c.oob_program = g.oob_program;
        for (to, from) in c.parts.iter_mut().zip(&g.parts) {
            to.info.oob_size = from.info.oob_size;
            to.data.clone_from(&from.data);
            to.oob.clone_from(&from.oob);
            to.bad.clone_from(&from.bad);
        }
        for (to, from) in c.vols.iter_mut().zip(&g.vols) {
            to.data.clone_from(&from.data);
            to.pending = from.pending;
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
    /// Loads `data` into the UBI device's partition, detached, in place of
    /// the device.
    pub fn stock_ubi(&self, data: &[u8]) {
        let mut guard = self.0.lock().unwrap();
        let g = &mut *guard;
        let u = g.ubi.as_mut().expect("a UBI device");
        (u.device, u.attached) = (false, false);
        let part = &mut g.parts[u.part].data;
        part.fill(0xff);
        part[..data.len()].copy_from_slice(data);
        g.vols.clear();
    }
    /// Replaces the UBI device's volumes.
    pub fn set_ubi_volumes(&self, vols: Vec<UbiVolumeInfo>) {
        self.0.lock().unwrap().vols = vols
            .into_iter()
            .map(|info| Vol {
                info,
                data: Vec::new(),
                pending: None,
            })
            .collect();
    }
    pub fn ubi_attached(&self) -> bool {
        self.0
            .lock()
            .unwrap()
            .ubi
            .as_ref()
            .is_some_and(|u| u.attached)
    }
}

impl Mtd for MemNand {
    fn partitions(&self) -> Result<Vec<MtdInfo>> {
        Ok(self
            .0
            .lock()
            .unwrap()
            .parts
            .iter()
            .map(|p| p.info.clone())
            .collect())
    }
    fn open(&mut self, name: &str) -> Result<Box<dyn MtdPartition>> {
        let g = self.0.lock().unwrap();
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
    fn ubi_volume(&mut self, name: &str) -> Result<Box<dyn UbiVolume>> {
        let g = self.0.lock().unwrap();
        let (idx, v) = g
            .vols
            .iter()
            .enumerate()
            .find(|(_, v)| v.info.name == name)
            .filter(|_| g.ubi.as_ref().is_none_or(|u| u.attached))
            .ok_or_else(|| HalError::Unavailable(format!("no UBI volume named {name}")))?;
        Ok(Box::new(MemVol {
            nand: self.clone(),
            idx,
            info: v.info.clone(),
        }))
    }
    fn ubi_attach(&mut self, partition: &str) -> Result<()> {
        let mut guard = self.0.lock().unwrap();
        let g = &mut *guard;
        let block = g.block as usize;
        let u = g.ubi(partition)?.clone();
        if u.attached {
            return Ok(());
        }
        if !u.device {
            let p = &g.parts[u.part];
            let erased = p
                .data
                .chunks(block)
                .zip(&p.bad)
                .all(|(d, bad)| *bad || d.iter().all(|b| *b == 0xff));
            if !erased {
                return Err(HalError::io(
                    format!("attach {partition}"),
                    std::io::Error::other("no UBI device"),
                ));
            }
            g.vols.clear();
        }
        let u = g.ubi(partition)?;
        (u.device, u.attached) = (true, true);
        Ok(())
    }
    fn ubi_detach(&mut self, partition: &str) -> Result<()> {
        self.0.lock().unwrap().ubi(partition)?.attached = false;
        Ok(())
    }
    fn ubi_volumes(&mut self, partition: &str) -> Result<Vec<UbiVolumeInfo>> {
        let mut g = self.0.lock().unwrap();
        g.attached(partition)?;
        Ok(g.vols.iter().map(|v| v.info.clone()).collect())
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
        let (leb, lebs) = {
            let u = g.attached(partition)?;
            (u.leb, u.lebs)
        };
        if g.vols
            .iter()
            .any(|v| v.info.name == name || v.info.id == id)
        {
            return Err(HalError::Invalid(format!("volume {name} or {id} exists")));
        }
        let free = lebs - g.vols.iter().map(|v| v.info.size / leb).sum::<u64>();
        let want = size.map_or(free, |b| b.div_ceil(leb));
        if want == 0 || want > free {
            return Err(HalError::Invalid(format!(
                "{want} LEBs for {name}; {free} free"
            )));
        }
        g.vols.push(Vol {
            info: UbiVolumeInfo {
                id,
                name: name.into(),
                size: want * leb,
                is_static,
            },
            data: Vec::new(),
            pending: None,
        });
        Ok(())
    }
}

struct MemVol {
    nand: MemNand,
    idx: usize,
    info: UbiVolumeInfo,
}

impl UbiVolume for MemVol {
    fn info(&self) -> &UbiVolumeInfo {
        &self.info
    }

    fn start_update(&mut self, len: u64) -> Result<()> {
        let mut g = self.nand.0.lock().unwrap();
        if g.step()? {
            g.vols[self.idx].pending = Some(len);
            return Err(off());
        }
        if len > self.info.size {
            return Err(HalError::Invalid(format!("{len} bytes do not fit")));
        }
        let v = &mut g.vols[self.idx];
        v.data.clear();
        v.pending = (len > 0).then_some(len);
        Ok(())
    }

    fn write(&mut self, data: &[u8]) -> Result<()> {
        let mut g = self.nand.0.lock().unwrap();
        if g.step()? {
            return Err(off());
        }
        let v = &mut g.vols[self.idx];
        let left = v
            .pending
            .ok_or_else(|| HalError::Invalid("no update is running".into()))?;
        if data.len() as u64 > left {
            return Err(HalError::Invalid("more data than the update".into()));
        }
        v.data.extend_from_slice(data);
        v.pending = Some(left - data.len() as u64).filter(|&n| n > 0);
        Ok(())
    }

    fn read(&mut self, offset: u64, buf: &mut [u8]) -> Result<()> {
        let g = self.nand.0.lock().unwrap();
        if g.dead {
            return Err(off());
        }
        let v = &g.vols[self.idx];
        let end = offset as usize + buf.len();
        if v.pending.is_some() || end > v.data.len() {
            return Err(HalError::io("read", std::io::Error::other("unreadable")));
        }
        buf.copy_from_slice(&v.data[offset as usize..end]);
        Ok(())
    }

    fn data_len(&mut self) -> Result<u64> {
        let g = self.nand.0.lock().unwrap();
        if g.dead {
            return Err(off());
        }
        let v = &g.vols[self.idx];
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
        if let Some(u) = g.ubi.as_mut().filter(|u| u.part == self.idx) {
            u.device = false;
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
