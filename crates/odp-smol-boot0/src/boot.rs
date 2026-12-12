use odp_smol_image::slot::{self, Choice};

use crate::image::{self, Payload};
use crate::{Board, FlashError, Hal, xmodem};

/// Holding Ctrl-C for this long after the banner enters recovery.
const RECOVERY_WINDOW_MS: u32 = 200;
const CTRL_C: u8 = 0x03;
/// `a0` of a slot's image; `a1` holds the slot index.
const MAGIC_SLOT: u32 = u32::from_le_bytes(*b"ODPS");

#[cfg(target_os = "none")]
#[global_allocator]
static HEAP: embedded_alloc::LlffHeap = embedded_alloc::LlffHeap::empty();

fn ms<B: Hal>(ticks: u32) -> u32 {
    ticks / B::ticks_per_ms()
}

/// Feeds the watchdog and notes a Ctrl-C on the console.
#[derive(Default)]
struct Watch {
    interrupted: bool,
}

impl Watch {
    fn poll<B: Hal>(&mut self) {
        B::poll_watchdog();
        while let Some(c) = B::try_getc() {
            self.interrupted |= c == CTRL_C;
        }
    }
}

/// An image in RAM: its entry point, and its `a0` and `a1`.
struct Start {
    entry: u32,
    a0: u32,
    a1: u32,
}

/// Prints the banner with `version` (`major << 24 | minor << 16 | patch <<
/// 8`), and boots.
pub fn run<B: Board>(version: u32) -> ! {
    B::puts("\nodp-smol boot0 ");
    let [major, minor, patch, _] = version.to_be_bytes();
    B::put_dec(major.into());
    for part in [minor, patch] {
        B::putc(b'.');
        B::put_dec(part.into());
    }
    B::puts("\n");
    let banner = B::ticks();
    B::init();
    // SAFETY: once, before any allocation; `Board` sets the heap aside.
    #[cfg(target_os = "none")]
    unsafe {
        HEAP.init(B::HEAP.start, B::HEAP.end - B::HEAP.start)
    };

    let mut watch = Watch::default();
    let start = boot_slot::<B>(&mut watch).map_or_else(|| boot_golden::<B>(&mut watch), Ok);
    while !watch.interrupted && B::since(banner) < RECOVERY_WINDOW_MS * B::ticks_per_ms() {
        watch.poll::<B>();
    }
    match start {
        Ok(start) if !watch.interrupted => jump::<B>(start),
        Ok(_) => B::puts("interrupted\n"),
        Err(e) => {
            B::puts("golden image: ");
            B::puts(e);
            B::puts("\n");
        }
    }
    recovery::<B>()
}

/// Loads the newest good slot of the board's model, counting the try of an
/// unconfirmed one.
fn boot_slot<B: Board>(watch: &mut Watch) -> Option<Start> {
    let mut slots = B::SLOTS.map(|start| B::partition(start, B::SLOT_SIZE));
    let Choice::Slot { index, header } =
        slot::choose(&mut slots, B::board_key(), &mut || watch.poll::<B>())
    else {
        B::puts("no bootable slot\n");
        return None;
    };
    let name = b'A' + index;
    B::puts("slot ");
    B::putc(name);
    B::puts(", version ");
    for (i, part) in header.version.to_be_bytes()[..3].iter().enumerate() {
        if i > 0 {
            B::putc(b'.');
        }
        B::put_dec((*part).into());
    }
    B::puts(", seq ");
    B::put_dec(header.seq);
    B::puts("\n");
    match image::slot::<B>(B::SLOTS[usize::from(index)], &header).and_then(|p| load::<B>(&p, watch))
    {
        Ok(()) => Some(Start {
            entry: header.entry,
            a0: MAGIC_SLOT,
            a1: index.into(),
        }),
        Err(e) => {
            B::puts("slot ");
            B::putc(name);
            B::puts(": ");
            B::puts(e);
            B::puts("\n");
            None
        }
    }
}

/// Loads the golden image, which boot0 starts as stock U-Boot does, with
/// `a0` and `a1` zero.
fn boot_golden<B: Board>(watch: &mut Watch) -> Result<Start, &'static str> {
    let image = image::golden::<B>(B::flash(B::GOLDEN, B::GOLDEN_SIZE))?;
    B::puts("loading ");
    image.name.iter().for_each(|&c| B::putc(c));
    B::puts("\n");
    load::<B>(&image.payload, watch)?;
    Ok(Start {
        entry: image.payload.entry,
        a0: 0,
        a1: 0,
    })
}

fn load<B: Board>(payload: &Payload<'_>, watch: &mut Watch) -> Result<(), &'static str> {
    let start = B::ticks();
    let len = image::load::<B>(payload, &mut || watch.poll::<B>())?;
    B::put_dec(len as u32);
    B::puts(" bytes at ");
    B::put_hex(payload.load);
    B::puts(" in ");
    B::put_dec(ms::<B>(B::since(start)));
    B::puts(" ms\n");
    Ok(())
}

fn jump<B: Board>(start: Start) -> ! {
    B::puts("starting ");
    B::put_hex(start.entry);
    B::puts(" at ");
    B::put_dec(ms::<B>(B::ticks()));
    B::puts(" ms\n");
    B::start(start.entry, start.a0, start.a1)
}

/// Receives a golden image over XMODEM, writes it to flash, and boots it.
/// Accepts a bare image or a whole golden partition image.
fn recovery<B: Board>() -> ! {
    // SAFETY: `Board` sets the buffer aside.
    let buf = unsafe {
        core::slice::from_raw_parts_mut(B::RECOVERY_BUF as *mut u8, B::GOLDEN_SIZE as usize)
    };
    loop {
        B::puts("recovery: send the golden image by XMODEM\n");
        let len = match xmodem::receive::<B>(buf) {
            Ok(len) => len,
            Err(xmodem::Error::Cancelled) => continue,
            Err(xmodem::Error::TooLarge) => {
                B::puts("\nlarger than the golden partition\n");
                continue;
            }
            Err(xmodem::Error::Failed) => {
                B::puts("\ntransfer failed\n");
                continue;
            }
        };
        B::delay_ms(500);
        let write = match image::golden::<B>(&buf[..len]) {
            Ok(_) if len == B::GOLDEN_SIZE as usize => len,
            Ok(image) => image.len,
            Err(e) => {
                B::puts("\nreceived image: ");
                B::puts(e);
                B::puts("\n");
                continue;
            }
        };
        B::puts("\nwriting ");
        B::put_dec(write as u32);
        B::puts(" bytes\n");
        match B::rewrite(B::GOLDEN, B::GOLDEN + B::GOLDEN_SIZE, &buf[..write]) {
            Err(FlashError::UnknownChip) => {
                B::puts("flash: unknown chip\n");
                continue;
            }
            Err(FlashError::At(offset)) => {
                B::puts("flash error at ");
                B::put_hex(offset);
                B::puts("\n");
                continue;
            }
            Ok(()) => {}
        }
        match boot_golden::<B>(&mut Watch::default()) {
            Ok(start) => jump::<B>(start),
            Err(e) => {
                B::puts("golden image: ");
                B::puts(e);
                B::puts("\n");
            }
        }
    }
}

/// Prints a panic on the console and resets.  Call from the binary's
/// `#[panic_handler]`.
pub fn panic<B: Board>(info: &core::panic::PanicInfo) -> ! {
    B::puts("\nboot0: panic");
    if let Some(at) = info.location() {
        B::puts(" at ");
        B::puts(at.file());
        B::puts(":");
        B::put_dec(at.line());
    }
    B::puts("\n");
    B::reset()
}
