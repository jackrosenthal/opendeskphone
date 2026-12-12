//! UART0 (PL010-compatible) console: interrupt-driven TX and RX rings, the
//! `log` backend, and polled access for code without interrupts.

use core::cell::RefCell;
use core::fmt::{self, Write};
use core::future::poll_fn;
use core::task::Poll;

use critical_section::Mutex;
use embassy_sync::waitqueue::AtomicWaker;
use heapless::Deque;

use crate::{cp0, intc, regs, timer};

const DR: usize = regs::UART0;
const LCRH: usize = regs::UART0 + 0x08;
const LCRM: usize = regs::UART0 + 0x0C;
const LCRL: usize = regs::UART0 + 0x10;
const CR: usize = regs::UART0 + 0x14;
const FR: usize = regs::UART0 + 0x18;

const FR_RXFE: u32 = 1 << 4;
const FR_TXFF: u32 = 1 << 5;
const FR_TXFE: u32 = 1 << 7;
const FR_BUSY: u32 = 1 << 3;
const CR_UARTEN: u32 = 1 << 0;
const CR_RIE: u32 = 1 << 4;
const CR_TIE: u32 = 1 << 5;
const CR_RTIE: u32 = 1 << 6;
/// 115200 baud.
const DIVISOR: u32 = 33;
/// 8N1, FIFOs on.
const LCRH_8N1_FIFO: u32 = 0x70;

static TX: Mutex<RefCell<Deque<u8, 4096>>> = Mutex::new(RefCell::new(Deque::new()));
static RX: Mutex<RefCell<Deque<u8, 256>>> = Mutex::new(RefCell::new(Deque::new()));
static RX_WAKER: AtomicWaker = AtomicWaker::new();

fn configure(cr: u32) {
    regs::write(CR, 0);
    regs::write(LCRM, DIVISOR >> 8);
    regs::write(LCRL, DIVISOR & 0xFF);
    regs::write(LCRH, LCRH_8N1_FIFO);
    regs::write(CR, cr);
}

pub(crate) unsafe fn init() {
    configure(CR_UARTEN | CR_RIE | CR_RTIE);
    intc::set_handler(intc::UART0, isr);
    intc::enable(intc::UART0);
}

fn fill_fifo(tx: &mut Deque<u8, 4096>) {
    while regs::read(FR) & FR_TXFF == 0 {
        match tx.pop_front() {
            Some(b) => regs::write(DR, b as u32),
            None => break,
        }
    }
}

fn isr() {
    critical_section::with(|cs| {
        let mut rx = RX.borrow_ref_mut(cs);
        let mut got = false;
        while regs::read(FR) & FR_RXFE == 0 {
            let _ = rx.push_back(regs::read(DR) as u8);
            got = true;
        }
        if got {
            RX_WAKER.wake();
        }
        let mut tx = TX.borrow_ref_mut(cs);
        fill_fifo(&mut tx);
        if tx.is_empty() {
            regs::modify(CR, |v| v & !CR_TIE);
        }
    });
}

/// Queues bytes for transmission.  Waits for room when the ring is full.
pub fn write(mut bytes: &[u8]) {
    while !bytes.is_empty() {
        let n = critical_section::with(|cs| {
            let mut tx = TX.borrow_ref_mut(cs);
            let mut n = 0;
            for &b in bytes {
                if tx.push_back(b).is_err() {
                    break;
                }
                n += 1;
            }
            fill_fifo(&mut tx);
            if !tx.is_empty() {
                regs::modify(CR, |v| v | CR_TIE);
            }
            n
        });
        bytes = &bytes[n..];
        // With interrupts off the ISR cannot drain the ring, so drain it
        // here.
        if !bytes.is_empty() && !cp0::interrupts_enabled() {
            critical_section::with(|cs| {
                let mut tx = TX.borrow_ref_mut(cs);
                while !tx.is_empty() {
                    fill_fifo(&mut tx);
                }
            });
        }
    }
}

/// Waits for received bytes and copies up to `buf.len()` of them.
pub async fn read(buf: &mut [u8]) -> usize {
    poll_fn(|cx| {
        RX_WAKER.register(cx.waker());
        critical_section::with(|cs| {
            let mut rx = RX.borrow_ref_mut(cs);
            let mut n = 0;
            while n < buf.len() {
                match rx.pop_front() {
                    Some(b) => {
                        buf[n] = b;
                        n += 1;
                    }
                    None => break,
                }
            }
            if n == 0 {
                Poll::Pending
            } else {
                Poll::Ready(n)
            }
        })
    })
    .await
}

/// Writes `\n` as `\r\n` through the TX ring.
pub struct Writer;

impl Write for Writer {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        for (i, line) in s.split('\n').enumerate() {
            if i > 0 {
                write(b"\r\n");
            }
            write(line.as_bytes());
        }
        Ok(())
    }
}

/// Polled output for panics and fatal exceptions: turns interrupts off,
/// drains the TX ring, and writes straight to the FIFO.
pub struct PanicWriter(());

impl PanicWriter {
    pub fn new() -> Self {
        unsafe { cp0::set_status(cp0::status() & !cp0::STATUS_IE) };
        // A panic inside a critical section may leave the ring borrowed;
        // then its contents are dropped.
        critical_section::with(|cs| {
            if let Ok(mut tx) = TX.borrow(cs).try_borrow_mut() {
                while let Some(b) = tx.pop_front() {
                    put(b);
                }
            }
        });
        PanicWriter(())
    }

    pub fn flush(&self) {
        flush();
    }
}

impl Default for PanicWriter {
    fn default() -> Self {
        Self::new()
    }
}

/// Sets UART0 up for [`put`], [`try_get`], and [`flush`], without
/// interrupts.
pub fn init_polled() {
    configure(CR_UARTEN);
}

/// Writes a byte straight to the FIFO, waiting for room.
pub fn put(b: u8) {
    while regs::read(FR) & FR_TXFF != 0 {}
    regs::write(DR, b as u32);
}

/// A byte straight from the FIFO, without interrupts.
pub fn try_get() -> Option<u8> {
    (regs::read(FR) & FR_RXFE == 0).then(|| regs::read(DR) as u8)
}

/// Waits until the FIFO and the shift register are empty.
pub fn flush() {
    while regs::read(FR) & (FR_TXFE | FR_BUSY) != FR_TXFE {}
}

impl Write for PanicWriter {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        for b in s.bytes() {
            if b == b'\n' {
                put(b'\r');
            }
            put(b);
        }
        Ok(())
    }
}

struct Logger;

/// Sees each log record and wraps its output, e.g., to keep the record
/// elsewhere too, or to hide and restore a console's input line around
/// the record.
pub type LogHook = fn(&log::Record, &mut dyn FnMut());

static LOG_HOOK: critical_section::Mutex<core::cell::Cell<Option<LogHook>>> =
    critical_section::Mutex::new(core::cell::Cell::new(None));

pub fn set_log_hook(hook: LogHook) {
    critical_section::with(|cs| LOG_HOOK.borrow(cs).set(Some(hook)));
}

impl log::Log for Logger {
    fn enabled(&self, _: &log::Metadata) -> bool {
        true
    }

    fn log(&self, record: &log::Record) {
        let ms = timer::now_ms();
        let mut out = || {
            let _ = writeln!(
                Writer,
                "[{:>6}.{:03}] {:<5} {}: {}",
                ms / 1000,
                ms % 1000,
                record.level(),
                record.target(),
                record.args()
            );
        };
        match critical_section::with(|cs| LOG_HOOK.borrow(cs).get()) {
            Some(hook) => hook(record, &mut out),
            None => out(),
        }
    }

    fn flush(&self) {}
}

static LOGGER: Logger = Logger;

pub(crate) fn init_logger(level: log::LevelFilter) {
    let _ = log::set_logger(&LOGGER);
    log::set_max_level(level);
}
