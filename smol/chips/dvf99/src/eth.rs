//! The Ethernet MAC's RMII and RGMII modes and clocks.
//!
//! Linux sets these up from the device tree, so a loader calls [`init_rmii`]
//! or [`init_rgmii`] only to use the MAC itself.  The MAC's pins are left to
//! the caller.

use crate::cmu::{self, CLKDIV1, CLKDIV2, CLKSWCTL, Clock, Reset};
use crate::regs::{self, SYSCFG};

const GCR1: usize = SYSCFG + 0x04;
const ETH_PADS: usize = SYSCFG + 0x130;

const GCR1_MODE: u32 = 7 << 5;
const GCR1_RGMII: u32 = 1 << 5;
const GCR1_RMII: u32 = 4 << 5;
const CLKSWCTL_TX_CLK_SEL: u32 = 1 << 23;
const CLKSWCTL_RX_CLK_SEL: u32 = 1 << 24;
const CLKSWCTL_REF_PLL2: u32 = 1 << 25;
const CLKSWCTL_RX_PAD_OEN: u32 = 1 << 28;
const CLKSWCTL_TX_PAD_OEN: u32 = 1 << 29;
const CLKSWCTL_TX_PAD_SRC: u32 = 3 << 30;
const CLKDIV1_ETH: u32 = 1 << 23;
const CLKDIV2_REF: u32 = 0xFF << 20;
const CLKDIV2_INT: u32 = 0x3F;
const ETH_PADS_KEEP: u32 = 0xFFF3_FF23;

/// The reference clock, delayed by half a period of PLL2.
const TX_PAD_REF_PH2: u32 = 3 << 30;

const RMII_HZ: u32 = 50_000_000;
const RGMII_HZ: u32 = 125_000_000;

/// Selects RMII and makes the 50 MHz RMII reference clock exactly as stock
/// U-Boot does: PLL2 at the stock setting divided down when PLL2's rate is
/// a multiple of 50 MHz, else the system clock divided down.  Then enables
/// the MAC's clocks and releases the MAC's reset.
pub fn init_rmii() {
    regs::modify(GCR1, |v| v & !GCR1_MODE | GCR1_RMII);
    cmu::program_pll2();
    regs::modify(CLKSWCTL, |v| v | CLKSWCTL_REF_PLL2);
    let mut parent = cmu::pll2();
    if !parent.is_multiple_of(RMII_HZ) {
        regs::modify(CLKSWCTL, |v| v & !CLKSWCTL_REF_PLL2);
        parent = cmu::sysclk();
    }
    let div = (parent / RMII_HZ).saturating_sub(1);
    regs::modify(CLKDIV2, |v| v & !CLKDIV2_REF | div << 20 & CLKDIV2_REF);
    regs::modify(CLKDIV1, |v| v & !CLKDIV1_ETH);
    cmu::enable(Clock::ETH_REF);
    regs::modify(ETH_PADS, |v| v & ETH_PADS_KEEP);
    regs::modify(CLKSWCTL, |v| {
        v & !(CLKSWCTL_TX_PAD_SRC | CLKSWCTL_TX_PAD_OEN)
            | CLKSWCTL_TX_CLK_SEL
            | CLKSWCTL_RX_CLK_SEL
            | CLKSWCTL_RX_PAD_OEN
    });
    cmu::enable(Clock::ETH_INT);
    // The internal divider halves the 50 MHz clock for 100 Mbit/s.
    regs::modify(CLKDIV2, |v| v & !CLKDIV2_INT | 1);
    cmu::enable(Clock::ETH_RMII);
    cmu::power_up(Clock::ETHMAC, Reset::ETHMAC);
}

/// Selects RGMII at 1000 Mbit/s, as Linux does for the Edge B30: the TX
/// clock pad drives the 125 MHz reference clock from PLL2, and the MAC
/// receives on the RX clock pad.  Returns `false`, with the MAC still off,
/// when PLL2 cannot make the clock.
pub fn init_rgmii() -> bool {
    cmu::program_pll2();
    let pll2 = cmu::pll2();
    if pll2 == 0 || !pll2.is_multiple_of(RGMII_HZ) {
        return false;
    }
    regs::modify(GCR1, |v| v & !GCR1_MODE | GCR1_RGMII);
    regs::modify(CLKDIV2, |v| {
        v & !(CLKDIV2_REF | CLKDIV2_INT) | (pll2 / RGMII_HZ - 1) << 20 & CLKDIV2_REF
    });
    regs::modify(CLKDIV1, |v| v & !CLKDIV1_ETH);
    regs::modify(CLKSWCTL, |v| {
        v & !(CLKSWCTL_TX_PAD_OEN | CLKSWCTL_RX_CLK_SEL)
            | CLKSWCTL_REF_PLL2
            | TX_PAD_REF_PH2
            | CLKSWCTL_RX_PAD_OEN
            | CLKSWCTL_TX_CLK_SEL
    });
    cmu::enable(Clock::ETH_REF);
    regs::modify(ETH_PADS, |v| v & ETH_PADS_KEEP);
    cmu::enable(Clock::ETH_INT);
    cmu::power_up(Clock::ETHMAC, Reset::ETHMAC);
    true
}

/// Holds the MAC in reset.
pub fn shutdown() {
    cmu::power_down(Clock::ETHMAC, Reset::ETHMAC);
}
