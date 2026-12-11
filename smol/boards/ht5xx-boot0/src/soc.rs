use core::arch::asm;
use core::ptr::{read_volatile, write_volatile};

const SWITCH: usize = 0xB200_0000;
const SOFT_RESET: usize = SWITCH + 0x04;
const GPIO_CONF0: usize = SWITCH + 0xB8;
const UART0: usize = 0xB260_0000;

fn rd(addr: usize) -> u32 {
    unsafe { read_volatile(addr as *const u32) }
}

fn wr(addr: usize, v: u32) {
    unsafe { write_volatile(addr as *mut u32, v) }
}

/// CP0 Count, which runs at half the 175 MHz core clock.
pub mod time {
    use super::asm;

    pub const TICKS_PER_MS: u32 = 87_500;

    pub fn now() -> u32 {
        let c: u32;
        unsafe { asm!(".set noat", "mfc0 {}, $9", out(reg) c, options(nomem, nostack)) };
        c
    }

    pub fn since(start: u32) -> u32 {
        now().wrapping_sub(start)
    }

    pub fn delay_ms(ms: u32) {
        let start = now();
        while since(start) < ms * TICKS_PER_MS {
            super::wdt::poll();
        }
    }
}

/// The AME8510 supervisor on GPIO7, which resets the board about 1.8 s after
/// the last WDI edge while GPIO7 drives it, and idles while GPIO7 is an
/// input.
pub mod wdt {
    use super::*;

    const OE: u32 = 1 << 23;
    const OUT: u32 = 1 << 31;
    const PERIOD: u32 = 50 * time::TICKS_PER_MS;

    static mut LAST: u32 = 0;

    pub fn feed() {
        let v = rd(GPIO_CONF0);
        if v & OE != 0 {
            wr(GPIO_CONF0, v ^ OUT);
            wr(GPIO_CONF0, v);
        }
        unsafe { LAST = time::now() };
    }

    /// Feeds when the last feed is 50 ms old; cheap enough for any loop.
    pub fn poll() {
        if time::since(unsafe { LAST }) >= PERIOD {
            feed();
        }
    }

    /// Feeds once more, then floats WDI, as stock U-Boot leaves it.
    pub fn release() {
        feed();
        wr(GPIO_CONF0, rd(GPIO_CONF0) & !OE);
    }
}

/// UART0 on J2: PL010-compatible, 115200 8N1.
pub mod uart {
    use super::*;

    const DR: usize = UART0;
    const LCR_H: usize = UART0 + 0x08;
    const LCR_M: usize = UART0 + 0x0C;
    const LCR_L: usize = UART0 + 0x10;
    const CR: usize = UART0 + 0x14;
    const FR: usize = UART0 + 0x18;
    const FR_TXFF: u32 = 0x20;
    const FR_RXFE: u32 = 0x10;
    const FR_BUSY: u32 = 0x08;

    pub fn init() {
        wr(CR, 0);
        wr(LCR_M, 0);
        wr(LCR_L, 33);
        wr(LCR_H, 0x70);
        wr(CR, 1);
    }

    pub fn putc(c: u8) {
        while rd(FR) & FR_TXFF != 0 {}
        wr(DR, c as u32);
    }

    pub fn try_getc() -> Option<u8> {
        if rd(FR) & FR_RXFE != 0 {
            None
        } else {
            Some(rd(DR) as u8)
        }
    }

    pub fn flush() {
        while rd(FR) & FR_BUSY != 0 {}
    }

    pub fn puts(s: &str) {
        for b in s.bytes() {
            if b == b'\n' {
                putc(b'\r');
            }
            putc(b);
        }
    }

    pub fn put_dec(mut v: u32) {
        let mut buf = [0u8; 10];
        let mut i = buf.len();
        loop {
            i -= 1;
            buf[i] = b'0' + (v % 10) as u8;
            v /= 10;
            if v == 0 {
                break;
            }
        }
        buf[i..].iter().for_each(|&c| putc(c));
    }

    pub fn put_hex(v: u32) {
        puts("0x");
        for i in (0..8).rev() {
            putc(b"0123456789abcdef"[(v >> (4 * i)) as usize & 0xF]);
        }
    }
}

pub mod cache {
    use super::asm;

    const KSEG0: u32 = 0x8000_0000;

    fn geometry(shift: u32) -> (u32, u32) {
        let config1: u32;
        unsafe { asm!(".set noat", "mfc0 {}, $16, 1", out(reg) config1, options(nomem, nostack)) };
        let line = (config1 >> (shift + 3)) & 7;
        if line == 0 {
            return (0, 0);
        }
        let line = 2 << line;
        let sets = 64 << ((config1 >> (shift + 6)) & 7);
        let ways = ((config1 >> shift) & 7) + 1;
        (line, line * sets * ways)
    }

    /// Writes back and invalidates the D-cache, then invalidates the
    /// I-cache, so code written through KSEG0 runs.
    pub fn flush_all() {
        let (line, size) = geometry(7);
        let mut a = KSEG0;
        while a < KSEG0 + size {
            unsafe { asm!(".set noat", "cache 0x01, 0({})", in(reg) a, options(nostack)) };
            a += line;
        }
        unsafe { asm!("sync", options(nostack)) };
        let (line, size) = geometry(16);
        let mut a = KSEG0;
        while a < KSEG0 + size {
            unsafe { asm!(".set noat", "cache 0x00, 0({})", in(reg) a, options(nostack)) };
            a += line;
        }
    }
}

/// Resets the board as stock Linux does: through the watchdog, then
/// SOFT_RESET if the board is still running 3 s later.
pub fn reset() -> ! {
    uart::flush();
    wr(GPIO_CONF0, rd(GPIO_CONF0) | (1 << 23));
    let start = time::now();
    while time::since(start) < 3_000 * time::TICKS_PER_MS {}
    wr(SOFT_RESET, 1);
    loop {
        core::hint::spin_loop();
    }
}
