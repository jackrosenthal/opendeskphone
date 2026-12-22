//! The blocks on the CSS's bus.  The CSS runs without an MMU, so these are
//! physical addresses.

use core::arch::asm;
use core::ptr::{read_volatile, write_volatile};
use dvf99_css_audio::{Hardware, Mode};

fn read(address: usize) -> u32 {
    // SAFETY: `address` is a register of a block below.
    unsafe { read_volatile(address as *const u32) }
}

fn write(address: usize, value: u32) {
    // SAFETY: `address` is a register of a block below.
    unsafe { write_volatile(address as *mut u32, value) }
}

fn modify(address: usize, clear: u32, set: u32) {
    write(address, read(address) & !clear | set);
}

/// Busy-waits for `loops` iterations.
pub fn delay(loops: u32) {
    for _ in 0..loops {
        // SAFETY: a no-op.
        unsafe { asm!("nop", options(nomem, nostack)) }
    }
}

pub fn wait_for_interrupt() {
    // SAFETY: the ARM926 wait-for-interrupt operation.
    unsafe { asm!("mcr p15, 0, {0}, c7, c0, 4", in(reg) 0, options(nomem, nostack)) }
}

pub fn enable_fiq() {
    // SAFETY: clears the F bit; the handler is in place.
    unsafe {
        asm!(
            "mrs {0}, cpsr",
            "bic {0}, {0}, #0x40",
            "msr cpsr_c, {0}",
            out(reg) _,
            options(nomem, nostack)
        )
    }
}

pub fn disable_interrupts() {
    // SAFETY: sets the I and F bits.
    unsafe {
        asm!(
            "mrs {0}, cpsr",
            "orr {0}, {0}, #0xc0",
            "msr cpsr_c, {0}",
            out(reg) _,
            options(nomem, nostack)
        )
    }
}

/// The mailbox to the application core: 64 one-word slots each way.
pub mod sec {
    use super::{read, write};

    const BASE: usize = 0x00a0_0000;
    /// Slots from the application core.
    const INBOX: usize = BASE;
    /// Slots to the application core.
    const OUTBOX: usize = BASE + 0x100;
    /// Inbox slots written and not yet cleared; write 1 to clear.
    const INBOX_PENDING: usize = BASE + 0x600;
    /// Outbox slots the application core has yet to clear.
    const OUTBOX_PENDING: usize = BASE + 0x640;

    fn bit(slot: usize) -> (usize, u32) {
        (4 * (slot / 32), 1 << (slot % 32))
    }

    pub fn send(slot: usize, value: u32) {
        write(OUTBOX + 4 * slot, value);
    }

    /// True while the application core has yet to clear `slot`.
    pub fn unread(slot: usize) -> bool {
        let (word, bit) = bit(slot);
        read(OUTBOX_PENDING + word) & bit != 0
    }

    pub fn received(slot: usize) -> bool {
        let (word, bit) = bit(slot);
        read(INBOX_PENDING + word) & bit != 0
    }

    /// Clears every inbox slot.
    pub fn clear_received() {
        write(INBOX_PENDING, !0);
        write(INBOX_PENDING + 4, !0);
    }

    /// Reads and clears `slot`.
    pub fn receive(slot: usize) -> u32 {
        let value = read(INBOX + 4 * slot);
        let (word, bit) = bit(slot);
        write(INBOX_PENDING + word, bit);
        value
    }
}

/// The CSS's interrupt controller: 64 lines, each register pair covering
/// lines 0-31 and 32-63.
pub mod plicu {
    use super::{modify, write};

    const BASE: usize = 0x08a0_0000;
    /// Write 1 to clear a latched edge.
    const CLEAR: usize = BASE;
    /// 1 for edge, 0 for level.
    const EDGE: usize = BASE + 0x08;
    /// Write 1 to unmask.
    const UNMASK: usize = BASE + 0x3c;
    /// Write 1 to mask.
    const MASK: usize = BASE + 0x44;
    /// Four bits a line, eight lines a register.
    const PRIORITY: usize = BASE + 0x4c;
    /// 1 for FIQ, 0 for IRQ.
    const FIQ: usize = BASE + 0x6c;
    const MIN_IRQ_PRIORITY: usize = BASE + 0x84;
    const MIN_FIQ_PRIORITY: usize = BASE + 0x88;

    /// The BMP frame sync interrupt.
    pub const FRAME: usize = 54;

    fn bit(line: usize) -> (usize, u32) {
        (4 * (line / 32), 1 << (line % 32))
    }

    /// Masks and clears every line.
    pub fn init() {
        for word in [0, 4] {
            write(MASK + word, !0);
            write(CLEAR + word, !0);
            write(EDGE + word, 0);
            write(FIQ + word, 0);
        }
        for n in 0..8 {
            write(PRIORITY + 4 * n, 0);
        }
        write(MIN_IRQ_PRIORITY, 0);
        write(MIN_FIQ_PRIORITY, 0);
    }

    /// Routes edge-triggered `line` to the FIQ, unmasked.
    pub fn route_fiq(line: usize, priority: u32) {
        let (word, bit) = bit(line);
        modify(EDGE + word, 0, bit);
        modify(FIQ + word, 0, bit);
        let shift = 4 * (line % 8);
        modify(PRIORITY + 4 * (line / 8), 0xf << shift, priority << shift);
        write(CLEAR + word, bit);
        write(UNMASK + word, bit);
    }

    pub fn clear(line: usize) {
        let (word, bit) = bit(line);
        write(CLEAR + word, bit);
    }
}

/// The burst mode processor's frame timer, which raises the frame sync
/// interrupt.
pub mod bmp {
    use super::{delay, write};

    const BASE: usize = 0x0830_0000;
    const GLOBAL: usize = BASE;
    const BCNT_REF: usize = BASE + 0x04;
    const BCNT_SREF: usize = BASE + 0x08;
    const CNT_MOD: usize = BASE + 0x14;
    const FCNT_MOD: usize = BASE + 0x54;
    const FCNT_VAL: usize = BASE + 0x58;

    const BLOCK_RESET: u32 = 1 << 1;
    const BIT_CLOCK_SHIFT: u32 = 3;

    /// The timer's settings.
    #[derive(Clone, Copy, PartialEq, Eq)]
    pub struct Timing {
        pub global: u32,
        pub cnt_mod: u32,
    }

    /// A 10 ms DECT frame: a 1.152 MHz bit clock (select 4), 11,520 bits a
    /// frame, and 480 bits a slot.
    pub const FRAME: Timing = Timing {
        global: 4 << BIT_CLOCK_SHIFT,
        cnt_mod: 480 << 16 | 11_520,
    };

    pub fn start(timing: &Timing) {
        write(GLOBAL, BLOCK_RESET);
        // About a millisecond.
        delay(150_000);
        write(GLOBAL, timing.global);
        write(BCNT_REF, 0);
        write(BCNT_SREF, 0);
        write(CNT_MOD, timing.cnt_mod);
        write(FCNT_MOD, 1 << 28);
        write(FCNT_VAL, 0);
    }
}

/// The codec filters and sample registers for the DVF9A's two codecs.
pub mod drt {
    use super::{delay, read, write};
    use dvf99_css_audio::MAX_WORDS;

    const BASE: usize = 0x0900_0000;
    const GLOBAL: usize = BASE;
    const CON: usize = BASE + 0x34;
    const CODTR: usize = BASE + 0x38;

    const ON: u32 = 1 << 0;
    const BLOCK_RESET: u32 = 1 << 1;
    const FILTERS_OFF: u32 = 1 << 2 | 1 << 3;

    const INPUT: [[usize; MAX_WORDS]; 2] = [[0x04, 0x08, 0x50, 0x54], [0x1c, 0x20, 0x6c, 0x70]];
    const OUTPUT: [[usize; MAX_WORDS]; 2] = [[0x10, 0x14, 0x5c, 0x60], [0x28, 0x2c, 0x78, 0x7c]];

    /// Resets the block and starts both codecs with `con` in `drt_con`.
    pub fn start(con: u32) {
        write(GLOBAL, BLOCK_RESET);
        while read(GLOBAL) & BLOCK_RESET != 0 {}
        delay(1024);
        write(CON, con);
        write(CODTR, 0);
        write(GLOBAL, FILTERS_OFF);
        write(GLOBAL, ON);
    }

    pub fn stop() {
        write(GLOBAL, FILTERS_OFF);
    }

    pub fn input(codec: usize, word: usize) -> u32 {
        read(BASE + INPUT[codec][word])
    }

    pub fn output(codec: usize, word: usize, value: u32) {
        write(BASE + OUTPUT[codec][word], value);
    }
}

/// The digital class-D modulator for the loudspeaker.
pub mod dclass {
    use super::{read, write};
    use dvf99_css_audio::dclass::{Config, ctrl};

    const BASE: usize = 0x0910_0000;
    const CTRL: usize = BASE;
    const STATUS: usize = BASE + 0x04;
    const MODE: usize = BASE + 0x08;
    const SAMPLE: usize = BASE + 0x0c;
    const COEFFICIENTS: usize = BASE + 0x10;

    pub fn open(config: &Config) {
        for (i, c) in config.coefficients.iter().enumerate() {
            write(COEFFICIENTS + 4 * i, *c as u32);
        }
        write(MODE, config.mode);
        let revision2 = if super::revision() > 1 {
            ctrl::REVISION2
        } else {
            0
        };
        let ctrl = config.ctrl | revision2;
        write(CTRL, ctrl);
        write(CTRL, ctrl | ctrl::ENABLE);
    }

    pub fn close() {
        write(CTRL, 0);
    }

    pub fn status() -> u32 {
        read(STATUS)
    }

    pub fn free() -> usize {
        (status() >> 4 & 0x1f) as usize
    }

    pub fn push(sample: i16) {
        write(SAMPLE, sample as i32 as u32);
    }
}

/// CSS timer 2 as a free-running counter of the CSS AHB clock, half the
/// core clock.  The layout is an SP804's, *inferred* from stock's driver
/// (`timer_init`, `timer_start`).
pub mod timer2 {
    use super::{read, write};

    const BASE: usize = 0x0890_0020;
    const LOAD: usize = BASE;
    /// Counts down.
    const VALUE: usize = BASE + 0x04;
    const CONTROL: usize = BASE + 0x08;

    const ENABLE: u32 = 1 << 7;
    /// 32 bits rather than 16.
    const WIDE: u32 = 1 << 1;

    /// Starts the counter: no prescaler, no interrupt, wrapping.
    pub fn start() {
        write(CONTROL, 0);
        write(LOAD, !0);
        write(CONTROL, ENABLE | WIDE);
    }

    /// CPU cycles, counting up two a tick; constant if the timer does not
    /// run.
    pub fn cycles() -> u32 {
        read(VALUE).wrapping_neg() << 1
    }
}

/// The chip revision.
fn revision() -> u32 {
    read(0x0520_0020)
}

/// The audio blocks for the engine.
pub struct Board;

impl Hardware for Board {
    fn drt_start(&mut self, mode: &Mode) {
        drt::start(mode.drt_con);
    }

    fn drt_stop(&mut self) {
        drt::stop();
    }

    fn drt_read(&mut self, codec: usize, word: usize) -> u32 {
        drt::input(codec, word)
    }

    fn drt_write(&mut self, codec: usize, word: usize, value: u32) {
        drt::output(codec, word, value);
    }

    fn speaker_start(&mut self, config: &dvf99_css_audio::dclass::Config) {
        dclass::open(config);
    }

    fn speaker_stop(&mut self) {
        dclass::close();
    }

    fn speaker_free(&mut self) -> usize {
        dclass::free()
    }

    fn speaker_write(&mut self, sample: i16) {
        dclass::push(sample);
    }

    fn doorbell(&mut self, payload: u32) {
        let slot = dvf99_css_shm::DOORBELL_SLOT;
        if !sec::unread(slot) {
            sec::send(slot, payload);
        }
    }
}
