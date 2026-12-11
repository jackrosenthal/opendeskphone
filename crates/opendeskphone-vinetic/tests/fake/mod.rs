//! A model of the VINETIC host port: byte-wide registers, the command and
//! packet mailboxes, the download memories with the chip's CRC, and the
//! records that read commands answer from.

use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::rc::Rc;

use crc::{CRC_16_XMODEM, Crc};

pub const STAT_INT: u8 = 0x0C;
pub const STAT_CHAN: u8 = 0x0E;
pub const LINE_STAT: u8 = 0x60;
pub const LINE_INT: u8 = 0x90;
pub const EDSP_STAT1: u8 = 0x40;
pub const EDSP_STAT2: u8 = 0x42;
pub const EDSP_INT1: u8 = 0x70;
pub const EDSP_INT2: u8 = 0x72;

const RD: u16 = 0x8000;

#[derive(Default)]
pub struct Chip {
    pub regs: HashMap<u8, u16>,
    addr: u16,
    write_low: HashMap<u8, u8>,
    read_high: HashMap<u8, u8>,
    pub reset: bool,
    inbox: Vec<u16>,
    /// Every complete command, in order.
    pub commands: Vec<Vec<u16>>,
    outbox: VecDeque<u16>,
    vinbox: Vec<u16>,
    /// Every complete packet written to the packet inbox.
    pub packets: Vec<Vec<u16>>,
    pub voutbox: VecDeque<u16>,
    pub pram: HashMap<u32, u16>,
    pub dram: HashMap<u32, u16>,
    pram_at: u32,
    dram_at: u32,
    range: (u32, u32),
    crc: [u16; 2],
    /// Data of read commands by (CMD1 without RD, CMD2 without length).
    pub records: HashMap<(u16, u16), Vec<u16>>,
    /// Flips a bit of every downloaded PRAM word.
    pub corrupt: bool,
    /// REVISION after a reset.
    pub revision: u16,
    /// Reset pulses seen.
    pub resets: u32,
    /// STAT_INT reads.
    pub stat_reads: u32,
    /// Holds the interrupt line asserted.
    pub stuck_irq: bool,
}

pub type Shared = Rc<RefCell<Chip>>;

pub struct Port(pub Shared);

impl opendeskphone_vinetic::VineticPort for Port {
    fn read8(&mut self, offset: u8) -> u8 {
        self.0.borrow_mut().read8(offset)
    }

    fn write8(&mut self, offset: u8, value: u8) {
        self.0.borrow_mut().write8(offset, value)
    }
}

/// The reset and interrupt lines of every chip.
pub struct Pins(pub Vec<Shared>);

impl opendeskphone_vinetic::VineticPins for Pins {
    fn set_reset(&mut self, asserted: bool) {
        for chip in &self.0 {
            let mut chip = chip.borrow_mut();
            chip.reset = asserted;
            if !asserted {
                let revision = chip.revision;
                chip.regs.insert(0x3C, revision);
                chip.resets += 1;
            }
        }
    }

    async fn wait_irq(&mut self) {
        while !self.0.iter().any(|c| c.borrow().irq()) {
            embassy_time::Timer::after_micros(100).await;
        }
    }
}

const CRC16: Crc<u16> = Crc::<u16>::new(&CRC_16_XMODEM);

impl Chip {
    pub fn new() -> Shared {
        Rc::new(RefCell::new(Chip {
            revision: 0x5266,
            ..Chip::default()
        }))
    }

    fn irq(&self) -> bool {
        self.stuck_irq || self.reg(STAT_INT) & self.reg(0x0A) != 0
    }

    pub fn reg(&self, reg: u8) -> u16 {
        self.regs.get(&reg).copied().unwrap_or(0)
    }

    /// Commands whose CMD2 command field (bits 15..8) is `ecmd`.
    pub fn sent(&self, cmd1: u16, ecmd: u16) -> Vec<Vec<u16>> {
        self.commands
            .iter()
            .filter(|c| c[0] == cmd1 && c[1] & 0xFF00 == ecmd)
            .cloned()
            .collect()
    }

    fn inbox_size(&self) -> u16 {
        if self.reg(0x06) & 0x0404 != 0 {
            255
        } else {
            31
        }
    }

    fn read16(&mut self, reg: u8) -> u16 {
        match reg {
            0x00 => {
                let r = self.addr as u8;
                self.read16(r)
            }
            0x16 => self.outbox.pop_front().unwrap_or(0xDEAD),
            0x18 => self.voutbox.pop_front().unwrap_or(0xDEAD),
            0x1C => self.inbox_size() << 8 | self.outbox.len().min(255) as u16,
            0x1E => 255 << 8 | self.voutbox.len().min(255) as u16,
            0x08 => self.reg(0x08),
            // Interrupt registers clear on read.
            0x0C => {
                self.stat_reads += 1;
                self.regs.remove(&reg).unwrap_or(0)
            }
            0x0E | 0x10 | 0x70..=0x7F | 0x90..=0x9F => self.regs.remove(&reg).unwrap_or(0),
            _ => self.reg(reg),
        }
    }

    fn write16(&mut self, reg: u8, value: u16) {
        match reg {
            0x00 => {
                let r = self.addr as u8;
                self.write16(r, value)
            }
            0x02 => self.addr = value,
            0x16 => {
                self.inbox.push(value);
                self.command();
            }
            0x18 => {
                self.vinbox.push(value);
                if self.vinbox.len() >= 2
                    && self.vinbox.len() == 2 + usize::from(self.vinbox[1] & 0xFF)
                {
                    self.packets.push(std::mem::take(&mut self.vinbox));
                }
            }
            0x10 => {
                let v = self.reg(0x10) & !value;
                self.regs.insert(0x10, v);
            }
            _ => {
                self.regs.insert(reg, value);
            }
        }
    }

    fn read8(&mut self, offset: u8) -> u8 {
        if offset.is_multiple_of(2) {
            let v = self.read16(offset);
            self.read_high.insert(offset, (v >> 8) as u8);
            v as u8
        } else {
            self.read_high.remove(&(offset - 1)).unwrap_or(0)
        }
    }

    fn write8(&mut self, offset: u8, value: u8) {
        if offset.is_multiple_of(2) {
            self.write_low.insert(offset, value);
        } else {
            let low = self.write_low.remove(&(offset - 1)).unwrap_or(0);
            self.write16(offset - 1, u16::from(value) << 8 | u16::from(low));
        }
    }

    fn command(&mut self) {
        let w = &self.inbox;
        if w.len() < 2 {
            return;
        }
        let read = w[0] & RD != 0;
        let len = usize::from(w[1] & 0xFF);
        if !read && w.len() < 2 + len {
            return;
        }
        let words = std::mem::take(&mut self.inbox);
        self.execute(&words);
        self.commands.push(words);
    }

    fn execute(&mut self, w: &[u16]) {
        let (cmd1, cmd2) = (w[0] & !RD, w[1]);
        let data = &w[2..];
        let ecmd = cmd2 & 0xFF00;
        if w[0] & RD != 0 {
            let n = usize::from(cmd2 & 0xFF);
            let answer: Vec<u16> = match ecmd {
                0xFA00 => vec![self.crc_over(true)],
                0xFD00 => vec![self.crc_over(false)],
                _ => {
                    let rec = self.records.get(&(cmd1, ecmd)).cloned().unwrap_or_default();
                    (0..n).map(|i| rec.get(i).copied().unwrap_or(0)).collect()
                }
            };
            self.outbox.extend([w[0], cmd2]);
            self.outbox.extend(answer.into_iter().take(n));
            return;
        }
        match (cmd1 & 0xFFF0, ecmd) {
            (0x0600, 0xF800) => {
                self.pram_at = u32::from(data[0]) << 16 | u32::from(data[1]);
                if data.len() == 4 {
                    self.range = (self.pram_at, u32::from(data[2]) << 16 | u32::from(data[3]));
                }
            }
            (0x0600, 0xF900) => {
                for chunk in data.chunks(3) {
                    for (k, &word) in chunk.iter().enumerate() {
                        let word = if self.corrupt { word ^ 1 } else { word };
                        self.pram.insert(self.pram_at * 3 / 2 + k as u32, word);
                    }
                    self.pram_at += 2;
                }
            }
            (0x0600, 0xFB00) => {
                self.dram_at = u32::from(data[0]);
                if data.len() == 2 {
                    self.range = (self.dram_at, u32::from(data[1]));
                }
            }
            (0x0600, 0xFC00) => {
                for &word in data {
                    self.dram.insert(self.dram_at, word);
                    self.dram_at += 1;
                }
            }
            (0x0600, 0xFA00) => self.crc[0] = 0,
            (0x0600, 0xFD00) => self.crc[1] = 0,
            (0x0600, 0xFF00) => {
                let stat = self.reg(0x08) | 0x0080;
                self.regs.insert(0x08, stat);
            }
            _ => {
                // A write replaces the record that reads return.
                if !data.is_empty() {
                    self.records.insert((cmd1, ecmd), data.to_vec());
                }
            }
        }
    }

    fn crc_over(&mut self, pram: bool) -> u16 {
        let (start, stop) = self.range;
        let mut digest = CRC16.digest_with_initial(self.crc[usize::from(!pram)]);
        if pram {
            for addr in (start..=stop).step_by(2) {
                for k in 0..3 {
                    let w = self.pram.get(&(addr * 3 / 2 + k)).copied().unwrap_or(0);
                    digest.update(&w.to_be_bytes());
                }
            }
        } else {
            for addr in start..=stop {
                let w = self.dram.get(&addr).copied().unwrap_or(0);
                digest.update(&w.to_be_bytes());
            }
        }
        let crc = digest.finalize();
        self.crc[usize::from(!pram)] = crc;
        crc
    }

    /// Raises a hook change of `line` as the chip does.
    pub fn hook(&mut self, line: u8, off: bool) {
        let bit = if off { 0x0004 } else { 0x0008 };
        self.regs
            .insert(LINE_STAT + 2 * line, if off { 0x0004 } else { 0x0008 });
        self.regs.insert(LINE_INT + 2 * line, bit);
        self.raise(0x0100 << line);
    }

    /// Raises EDSP interrupt words for channel `ch`.
    pub fn edsp(&mut self, ch: u8, int1: u16, stat1: u16, int2: u16, stat2: u16) {
        self.regs.insert(EDSP_INT1 + 4 * ch, int1);
        self.regs.insert(EDSP_STAT1 + 4 * ch, stat1);
        self.regs.insert(EDSP_INT2 + 4 * ch, int2);
        self.regs.insert(EDSP_STAT2 + 4 * ch, stat2);
        self.raise(1 << ch);
    }

    fn raise(&mut self, chan: u16) {
        let c = self.reg(STAT_CHAN) | chan;
        self.regs.insert(STAT_CHAN, c);
        self.regs.insert(STAT_INT, 0x0001);
    }
}

/// A download image of `records`, each with its address.
pub fn image(records: &[(u32, Vec<u16>)]) -> Vec<u8> {
    let mut out = Vec::new();
    for (addr, words) in records {
        out.extend((words.len() as u32).to_be_bytes());
        out.extend(addr.to_be_bytes());
        for w in words {
            out.extend(w.to_be_bytes());
        }
    }
    out
}
