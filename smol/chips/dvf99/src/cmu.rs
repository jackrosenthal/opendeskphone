//! The clock management unit: clock gates, peripheral resets, and the clock
//! rates.

use crate::regs::{self, CMU};

const PLL1: usize = CMU;
const PLL2: usize = CMU + 0x04;
const CPUCLKCTL: usize = CMU + 0x14;
pub(crate) const CLKSWCTL: usize = CMU + 0x1C;
pub(crate) const CLKDIV1: usize = CMU + 0x20;
pub(crate) const CLKDIV2: usize = CMU + 0x24;
pub(crate) const CLKDIV3: usize = CMU + 0x28;
pub(crate) const CLKDIV5: usize = CMU + 0x30;
pub(crate) const SWSYSRST: usize = CMU + 0x40;
pub(crate) const RSTSR: usize = CMU + 0x48;
const SWCHWRST: usize = CMU + 0x50;
const SWCLKENR: usize = CMU + 0x58;

const CLKSWCTL_SYSCLK_PLL1: u32 = 1 << 1;
const CLKSWCTL_SLOW_EN: u32 = 1 << 3;
const CLKSWCTL_SLOW_DIV: u32 = 0x7FF << 4;

/// What stock U-Boot writes to PLL2 before setting up the RMII clock.
const PLL2_STOCK: u32 = 0x0004_01C0;

/// The AHB clock rate that the stock preloader sets.  Loaders use this rate
/// rather than [`hclk`], whose decode of the straps and PLL registers could
/// go wrong before anything is printed.
pub const PRELOADER_HCLK: u32 = 133_333_333;

/// A clock gate, by its bit in SWCLKENR1 (0 to 31) or SWCLKENR2 (32 to 63).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Clock(pub u8);

impl Clock {
    pub const ETHMAC: Clock = Clock(3);
    pub const ETH_RMII: Clock = Clock(5);
    pub const UART1: Clock = Clock(6);
    pub const UART2: Clock = Clock(7);
    pub const NFC: Clock = Clock(14);
    /// The interface to the DVF9A.
    pub const DAIF: Clock = Clock(20);
    pub const APU: Clock = Clock(26);
    pub const TIMER1: Clock = Clock(32);
    pub const SPI2: Clock = Clock(39);
    pub const ETH_REF: Clock = Clock(48);
    pub const ETH_INT: Clock = Clock(49);
}

/// A peripheral reset, by its bit in SWCHWRST1 (0 to 31) or SWCHWRST2 (32
/// to 63).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Reset(pub u8);

impl Reset {
    pub const ETHMAC: Reset = Reset(3);
    pub const UART1: Reset = Reset(6);
    pub const UART2: Reset = Reset(7);
    pub const NFC: Reset = Reset(14);
    /// Timers 1 and 2.
    pub const TIMER1: Reset = Reset(32);
    pub const DAIF: Reset = Reset(34);
    pub const SPI2: Reset = Reset(39);
    /// Both coherency control units.
    pub const CCU: Reset = Reset(52);
}

/// Writes the bit until the bit reads back, as the stock kernel does.
fn update(base: usize, n: u8, set: bool) {
    let reg = base + (n as usize / 32) * 4;
    let mask = 1 << (n % 32);
    for _ in 0..100 {
        let v = regs::read(reg);
        let want = if set { v | mask } else { v & !mask };
        regs::write(reg, want);
        if regs::read(reg) & mask == want & mask {
            return;
        }
    }
}

fn bit(base: usize, n: u8) -> bool {
    regs::read(base + (n as usize / 32) * 4) & 1 << (n % 32) != 0
}

pub fn enable(clock: Clock) {
    update(SWCLKENR, clock.0, true);
}

/// Gates `clock`.  The SDRAM controller's clocks, 42 (MPMC) and 44 (DRAM
/// controller), must stay on.
pub fn disable(clock: Clock) {
    update(SWCLKENR, clock.0, false);
}

pub fn assert_reset(reset: Reset) {
    update(SWCHWRST, reset.0, true);
}

pub fn deassert_reset(reset: Reset) {
    update(SWCHWRST, reset.0, false);
}

/// Releases `reset`, then enables `clock`, in the preloader's order.
pub fn power_up(clock: Clock, reset: Reset) {
    deassert_reset(reset);
    enable(clock);
}

pub fn power_down(clock: Clock, reset: Reset) {
    assert_reset(reset);
    disable(clock);
}

/// Whether `clock` runs and `reset` is released, so that the block's
/// registers can be read.
pub fn is_up(clock: Clock, reset: Reset) -> bool {
    bit(SWCLKENR, clock.0) && !bit(SWCHWRST, reset.0)
}

/// The reference clock, from the boot straps: 13.824, 25, or 50 MHz.
pub fn main_clk() -> u32 {
    let rstsr = regs::read(RSTSR);
    if rstsr & 1 << 1 != 0 {
        13_824_000
    } else if rstsr & 1 << 2 != 0 {
        25_000_000
    } else {
        50_000_000
    }
}

fn pll(input: u32, ctl: u32) -> u32 {
    if ctl & 1 << 16 != 0 {
        return input;
    }
    let f = (ctl >> 5 & 0x7F) as u64 + 1;
    let r = (ctl & 0x1F) as u64 + 1;
    ((input as u64 * f / r) >> (ctl >> 12 & 3)) as u32
}

/// A PLL input or the alternative system clock: the reference clock, 13.824
/// MHz, 12 MHz, or 0 for the unused selector value.
fn source(sel: u32) -> u32 {
    match sel & 3 {
        0 => main_clk(),
        1 => 13_824_000,
        2 => 12_000_000,
        _ => 0,
    }
}

pub fn sysclk() -> u32 {
    if regs::read(CLKSWCTL) & CLKSWCTL_SYSCLK_PLL1 == 0 {
        return source(regs::read(CPUCLKCTL) >> 14);
    }
    let pll1 = regs::read(PLL1);
    pll(source(pll1 >> 19), pll1)
}

/// The AHB clock, which also clocks the peripherals.
pub fn hclk() -> u32 {
    match regs::read(CPUCLKCTL) >> 4 & 3 {
        0 => sysclk() / 3,
        n => sysclk() / (n + 1),
    }
}

pub fn pll2() -> u32 {
    pll(main_clk(), regs::read(PLL2))
}

/// Programs PLL2 as stock U-Boot does, with one write.  Stock Linux and
/// the RMII clock ([`crate::eth::init_rmii`]) expect PLL2 at this setting.
pub fn program_pll2() {
    regs::write(PLL2, PLL2_STOCK);
}

/// Runs the slow clock, which the watchdog and the RTC count, at the
/// reference clock divided as close to `hz` as the divider allows.
pub fn set_slow_clock(hz: u32) {
    let div = ((main_clk() + hz / 2) / hz).clamp(1, 0x800);
    regs::modify(CLKSWCTL, |v| {
        v & !(CLKSWCTL_SLOW_DIV | CLKSWCTL_SLOW_EN) | (div - 1) << 4
    });
    regs::modify(CLKSWCTL, |v| v | CLKSWCTL_SLOW_EN);
}
