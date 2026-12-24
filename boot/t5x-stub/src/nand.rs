//! The partition `userenv` in the SPI NAND flash, through the SoC's flash
//! controller as U-Boot leaves both.  Every wait has a limit.

use odp_t5x_boot::block::ENV_LEN;

use crate::Registers;

// The controller's registers.
const SFC: usize = 0xff4c_0000;
const CTRL: usize = SFC;
const ICLR: usize = SFC + 0x8;
const RCVR: usize = SFC + 0x10;
const ABIT: usize = SFC + 0x18;
const FSR: usize = SFC + 0x20;
const SR: usize = SFC + 0x24;
const CMD: usize = SFC + 0x100;
const ADDR: usize = SFC + 0x104;
const DATA: usize = SFC + 0x108;

const FSR_TX_EMPTY: u32 = 1 << 1;
const FSR_RX_EMPTY: u32 = 1 << 2;
const FSR_TX_FREE: u32 = 0x1f << 8;
const FSR_RX_LEVEL: u32 = 0x1f << 16;
const SR_BUSY: u32 = 1;

/// Writes data.  A command with an address and without data needs this bit too:
/// the controller can otherwise wait for data that never comes.
const WRITE: u32 = 1 << 12;

// The chip's commands.
const WRITE_ENABLE: u32 = 0x06;
const GET_FEATURE: u32 = 0x0f;
const SET_FEATURE: u32 = 0x1f;
const READ_ID: u32 = 0x9f;
const READ_PAGE: u32 = 0x13;
const READ_CACHE: u32 = 0x03;
const LOAD_CACHE: u32 = 0x02;
const PROGRAM: u32 = 0x10;
const ERASE: u32 = 0xd8;
const SELECT_DIE: u32 = 0xc2;

const CONFIG: u32 = 0xb0;
const CONFIG_ECC: u32 = 1 << 4;
const CONFIG_BUFFER: u32 = 1 << 3;
const STATUS: u32 = 0xc0;
const STATUS_BUSY: u32 = 1;
const STATUS_FAILED: u32 = 3 << 2;

const PAGE: usize = 2048;
const BLOCK_PAGES: u32 = 64;
/// The first page of the partition.
pub const FIRST_PAGE: u32 = (0x30_0000 / PAGE) as u32;
const BLOCKS: u32 = 4;

/// The flash did not answer, or reported a failure.
#[derive(Debug)]
pub struct Failed;

type Result<T> = core::result::Result<T, Failed>;

enum Address {
    None,
    Bits8(u32),
    Bits16(u32),
    Bits24(u32),
}

enum Data<'a> {
    None,
    /// A multiple of 4 bytes.
    In(&'a mut [u8]),
    /// A multiple of 4 bytes, or 1.
    Out(&'a [u8]),
}

/// What differs between the chips that stock's U-Boot supports.  All have
/// pages of 2 KiB, blocks of 64 pages, and the same commands and registers.
#[derive(Clone, Copy, Default)]
struct Chip {
    /// Bit 12 of a column selects the plane, which is the block's bit 0.
    planes: bool,
    /// U-Boot leaves the die of its last read selected.
    dies: bool,
    /// Some start in a mode that ignores the column of a read.
    buffer: bool,
}

/// The chip of `id`, the manufacturer's byte first.
fn chip(id: [u8; 2]) -> Option<Chip> {
    let plain = Chip::default();
    Some(match id {
        // GigaDevice, ESMT, and ISSI
        [0xc8, 0xf1 | 0xd1 | 0xd2 | 0x01 | 0x21] => plain,
        // F50L2G41LB
        [0xc8, 0x0a] => Chip {
            dies: true,
            ..plain
        },
        // Toshiba
        [0x98, 0xc2 | 0xcb] => plain,
        // Macronix, the last one MX35LF2GE4AB
        [0xc2, 0x12] => plain,
        [0xc2, 0x22] => Chip {
            planes: true,
            ..plain
        },
        // Micron
        [0x2c, 0x12] => plain,
        // Foresee
        [0xcd, 0xb1] => plain,
        // HeYangTek
        [0xc9, 0x52 | 0x22 | 0x21] => plain,
        // Dosilicon
        [0xe5, 0x71] => plain,
        // Winbond W25N01GV and W25M02GV
        [0xef, 0xaa] => Chip {
            buffer: true,
            ..plain
        },
        [0xef, 0xab] => Chip {
            dies: true,
            buffer: true,
            ..plain
        },
        _ => return None,
    })
}

/// Turns on the ECC of every die, and reads the setting back.  Returns
/// whether the ECC was off.
///
/// The setting outlives a restart without a power cycle, and neither U-Boot
/// nor stock turns the ECC on, so stock would write pages without ECC bytes.
/// An unknown chip keeps the change when its register takes the one bit.
pub fn enable_ecc(registers: &mut impl Registers) -> Result<bool> {
    let mut nand = Nand {
        registers,
        chip: Chip::default(),
        config: 0,
    };
    // Die 0 comes last, and stays selected.
    let dies: &[u32] = match chip(nand.id()?) {
        Some(chip) if chip.dies => &[1, 0],
        _ => &[],
    };
    if dies.is_empty() {
        return nand.enable_die_ecc();
    }
    let mut was_off = Ok(false);
    for &die in dies {
        let off = nand
            .op(SELECT_DIE | WRITE, Address::Bits8(die), Data::None)
            .and_then(|()| nand.enable_die_ecc());
        was_off = was_off.and_then(|before| Ok(off? || before));
    }
    was_off
}

pub struct Nand<'a, R> {
    registers: &'a mut R,
    chip: Chip,
    /// The configuration to leave behind.
    config: u32,
}

impl<'a, R: Registers> Nand<'a, R> {
    /// `None` for an unknown chip, whose state does not change.
    pub fn open(registers: &'a mut R) -> Result<Option<Self>> {
        let mut nand = Nand {
            registers,
            chip: Chip::default(),
            config: 0,
        };
        let Some(chip) = chip(nand.id()?) else {
            return Ok(None);
        };
        nand.chip = chip;
        if chip.dies {
            nand.op(SELECT_DIE | WRITE, Address::Bits8(0), Data::None)?;
        }
        nand.config = nand.feature(CONFIG)? | CONFIG_ECC;
        Ok(Some(nand))
    }

    fn id(&mut self) -> Result<[u8; 2]> {
        let mut id = [0; 4];
        self.op(READ_ID, Address::Bits8(0), Data::In(&mut id))?;
        Ok([id[0], id[1]])
    }

    fn enable_die_ecc(&mut self) -> Result<bool> {
        let config = self.feature(CONFIG)?;
        // What no chip at all reads as.
        if config == 0xff {
            return Err(Failed);
        }
        if config & CONFIG_ECC != 0 {
            return Ok(false);
        }
        if self.set_config(config | CONFIG_ECC).is_err() {
            let _ = self.set_config(config);
            return Err(Failed);
        }
        Ok(true)
    }

    pub fn close(mut self) -> Result<()> {
        self.set_config(self.config)
    }

    /// The first page of the first good block from the block at `start` on.
    pub fn good_block(&mut self, start: u32) -> Result<Option<u32>> {
        // As U-Boot reads the mark.
        self.set_ecc(true)?;
        let end = FIRST_PAGE + BLOCKS * BLOCK_PAGES;
        for page in (start..end).step_by(BLOCK_PAGES as usize) {
            let mut mark = [0; 4];
            self.read_page(page, PAGE as u32, &mut mark)?;
            // The one byte that U-Boot takes as the mark.
            if mark[0] == 0xff {
                return Ok(Some(page));
            }
        }
        Ok(None)
    }

    pub fn next_good_block(&mut self, block: u32) -> Result<Option<u32>> {
        self.good_block(block + BLOCK_PAGES)
    }

    pub fn read(&mut self, block: u32, env: &mut [u8; ENV_LEN]) -> Result<()> {
        self.set_ecc(true)?;
        self.read_pages(block, env)
    }

    /// Reads pages that have no ECC bytes, where the ECC would damage good
    /// data.  The ECC is off only for the read.
    pub fn read_raw(&mut self, block: u32, env: &mut [u8; ENV_LEN]) -> Result<()> {
        let read = self
            .set_ecc(false)
            .and_then(|()| self.read_pages(block, env));
        self.set_ecc(true)?;
        read
    }

    fn read_pages(&mut self, block: u32, env: &mut [u8; ENV_LEN]) -> Result<()> {
        env.as_chunks_mut::<PAGE>()
            .0
            .iter_mut()
            .zip(block..)
            .try_for_each(|(data, page)| self.read_page(page, 0, data))
    }

    /// Erases `block` first.
    pub fn write(&mut self, block: u32, env: &[u8; ENV_LEN]) -> Result<()> {
        self.set_ecc(true)?;
        self.op(WRITE_ENABLE, Address::None, Data::None)?;
        self.op(ERASE | WRITE, Address::Bits24(block), Data::None)?;
        self.finish()?;
        for (data, page) in env.as_chunks::<PAGE>().0.iter().zip(block..) {
            let column = self.column(page, 0);
            self.op(WRITE_ENABLE, Address::None, Data::None)?;
            self.op(LOAD_CACHE | WRITE, Address::Bits16(column), Data::Out(data))?;
            self.op(PROGRAM | WRITE, Address::Bits24(page), Data::None)?;
            self.finish()?;
        }
        Ok(())
    }

    fn column(&self, page: u32, column: u32) -> u32 {
        if self.chip.planes {
            column | ((page / BLOCK_PAGES) & 1) << 12
        } else {
            column
        }
    }

    fn read_page(&mut self, page: u32, column: u32, data: &mut [u8]) -> Result<()> {
        self.op(READ_PAGE | WRITE, Address::Bits24(page), Data::None)?;
        self.ready()?;
        let column = self.column(page, column);
        // The low byte is a dummy.
        self.op(READ_CACHE, Address::Bits24(column << 8), Data::In(data))
    }

    fn feature(&mut self, register: u32) -> Result<u32> {
        let mut value = [0; 4];
        self.op(GET_FEATURE, Address::Bits8(register), Data::In(&mut value))?;
        Ok(value[0].into())
    }

    /// Reads the configuration back.
    fn set_config(&mut self, config: u32) -> Result<()> {
        if self.feature(CONFIG)? == config {
            return Ok(());
        }
        self.op(
            SET_FEATURE | WRITE,
            Address::Bits8(CONFIG),
            Data::Out(&[config as u8]),
        )?;
        if self.feature(CONFIG)? == config {
            Ok(())
        } else {
            Err(Failed)
        }
    }

    fn set_ecc(&mut self, on: bool) -> Result<()> {
        let mut config = self.config & !CONFIG_ECC;
        if on {
            config |= CONFIG_ECC;
        }
        if self.chip.buffer {
            config |= CONFIG_BUFFER;
        }
        self.set_config(config)
    }

    /// Waits for the chip, and returns the status.
    fn ready(&mut self) -> Result<u32> {
        // An erase takes 10 ms, and a poll more than 1 µs.
        for _ in 0..100_000 {
            let status = self.feature(STATUS)?;
            if status & STATUS_BUSY == 0 {
                return Ok(status);
            }
        }
        Err(Failed)
    }

    /// Waits for the end of an erase or a program operation.
    fn finish(&mut self) -> Result<()> {
        match self.ready()? & STATUS_FAILED {
            0 => Ok(()),
            _ => Err(Failed),
        }
    }

    fn wait(&mut self, done: impl Fn(&mut R) -> bool) -> Result<()> {
        if (0..2_000_000).any(|_| done(self.registers)) {
            Ok(())
        } else {
            Err(Failed)
        }
    }

    fn op(&mut self, command: u32, address: Address, data: Data) -> Result<()> {
        let idle = FSR_TX_EMPTY | FSR_RX_EMPTY;
        if self.registers.read(FSR) & idle != idle || self.registers.read(SR) & SR_BUSY != 0 {
            self.registers.write(RCVR, 1);
            self.wait(|r| r.read(RCVR) & 1 == 0)?;
        }
        self.registers.write(ICLR, !0);
        // One data line, and data sampled on the falling edge.
        self.registers.write(CTRL, 2);

        let (mode, address) = match address {
            Address::None => (0, None),
            Address::Bits24(a) => (1, Some(a)),
            Address::Bits8(a) => {
                self.registers.write(ABIT, 8 - 1);
                (3, Some(a))
            }
            Address::Bits16(a) => {
                self.registers.write(ABIT, 16 - 1);
                (3, Some(a))
            }
        };
        let len = match &data {
            Data::None => 0,
            Data::In(bytes) => bytes.len(),
            Data::Out(bytes) => bytes.len(),
        };
        self.registers
            .write(CMD, command | mode << 14 | (len as u32) << 16);
        if let Some(address) = address {
            self.registers.write(ADDR, address);
        }
        match data {
            Data::None => {}
            Data::In(bytes) => {
                for word in bytes.chunks_mut(4) {
                    self.wait(|r| r.read(FSR) & FSR_RX_LEVEL != 0)?;
                    let value = self.registers.read(DATA).to_le_bytes();
                    word.iter_mut().zip(value).for_each(|(b, v)| *b = v);
                }
            }
            Data::Out(bytes) => {
                for word in bytes.chunks(4) {
                    self.wait(|r| r.read(FSR) & FSR_TX_FREE != 0)?;
                    let value = word.iter().rev().fold(0, |v, &b| v << 8 | u32::from(b));
                    self.registers.write(DATA, value);
                }
            }
        }
        self.wait(|r| r.read(FSR) & FSR_TX_EMPTY != 0)?;
        self.wait(|r| r.read(SR) & SR_BUSY == 0)
    }
}
