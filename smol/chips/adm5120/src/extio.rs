//! The external I/O buses (MPMC static banks 2 and 3, chip selects CSX0
//! and CSX1 on GPIO1 and GPIO3) and their interrupt inputs INTX0 and
//! INTX1 (GPIO2 and GPIO4).

use core::future::poll_fn;
use core::ptr::{read_volatile, write_volatile};
use core::sync::atomic::{AtomicU32, Ordering};
use core::task::Poll;

use embassy_sync::waitqueue::AtomicWaker;

use crate::{intc, regs};

/// PL172 static memory timing, in the MPMC's register units.
#[derive(Clone, Copy, Debug)]
pub struct StaticTiming {
    pub config: u32,
    pub wait_wen: u32,
    pub wait_oen: u32,
    pub wait_rd: u32,
    pub wait_page: u32,
    pub wait_wr: u32,
    pub wait_turn: u32,
}

/// GPIO_CONF2 reads back garbage, so keep what was written.
static GPIO_CONF2: AtomicU32 = AtomicU32::new(0);

/// The bytes of each bank's window.
const WINDOW: usize = 0x20_0000;

/// Byte access to external I/O bank `n` (0 or 1), or to a part of the
/// bank's window ([`ExtIo::at`]).
pub struct ExtIo {
    base: usize,
}

impl ExtIo {
    /// Sets the bank's timing and gives GPIO pins to its chip select and
    /// interrupt input.
    ///
    /// # Safety
    ///
    /// Call once per bank.
    pub unsafe fn new(n: u8, timing: StaticTiming) -> Self {
        assert!(n < 2);
        let bank = regs::MPMC + 0x200 + 0x20 * (2 + n as usize);
        for (i, v) in [
            timing.config,
            timing.wait_wen,
            timing.wait_oen,
            timing.wait_rd,
            timing.wait_page,
            timing.wait_wr,
            timing.wait_turn,
        ]
        .into_iter()
        .enumerate()
        {
            regs::write(bank + 4 * i, v);
        }
        let conf2 = GPIO_CONF2.fetch_or(1 << (4 + n), Ordering::Relaxed) | 1 << (4 + n);
        regs::write(regs::GPIO_CONF2, conf2);
        ExtIo {
            base: 0xB0C0_0000 + WINDOW * n as usize,
        }
    }

    /// The bank from `offset` of the window on, e.g., for one of several
    /// devices that the bank's upper address lines select.
    pub fn at(&self, offset: usize) -> ExtIo {
        assert!(offset < WINDOW);
        ExtIo {
            base: self.base + offset,
        }
    }

    pub fn read8(&self, offset: usize) -> u8 {
        unsafe { read_volatile((self.base + offset) as *const u8) }
    }

    pub fn write8(&self, offset: usize, value: u8) {
        unsafe { write_volatile((self.base + offset) as *mut u8, value) }
    }
}

static WAKERS: [AtomicWaker; 2] = [const { AtomicWaker::new() }; 2];

fn isr0() {
    intc::disable(intc::INTX0);
    WAKERS[0].wake();
}

fn isr1() {
    intc::disable(intc::INTX1);
    WAKERS[1].wake();
}

/// A level-triggered interrupt input, INTX0 or INTX1.
pub struct Intx {
    n: u8,
}

impl Intx {
    pub fn new(n: u8, active_low: bool) -> Self {
        assert!(n < 2);
        let irq = intc::INTX0 + n;
        intc::set_active_low(irq, active_low);
        intc::set_handler(irq, if n == 0 { isr0 } else { isr1 });
        Intx { n }
    }

    fn irq(&self) -> u8 {
        intc::INTX0 + self.n
    }

    pub fn is_asserted(&self) -> bool {
        intc::is_asserted(self.irq())
    }

    /// Resolves while the input is asserted.
    pub async fn wait(&self) {
        poll_fn(|cx| {
            WAKERS[self.n as usize].register(cx.waker());
            if self.is_asserted() {
                Poll::Ready(())
            } else {
                intc::enable(self.irq());
                Poll::Pending
            }
        })
        .await;
        crate::entropy::sample();
    }
}
