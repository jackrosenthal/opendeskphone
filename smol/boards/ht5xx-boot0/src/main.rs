#![no_std]
#![no_main]
#![feature(asm_experimental_arch)]

mod image;
mod start;
mod xmodem;

use core::arch::asm;

use embedded_alloc::LlffHeap;
use odp_smol_ht5xx_boot0::flash;
use odp_smol_ht5xx_boot0::soc::{self, cache, time, uart, wdt};
use odp_smol_image::slot::{self, Choice};
use opendeskphone_ht5xx_image::{FLASH_IDS, MODEL, SLOT_SIZE, SLOTS, factory, gs};

use image::{GOLDEN_OFFSET, GOLDEN_SIZE};

const HEAP_START: usize = image::RAM_END as usize;
const HEAP_END: usize = 0x80F0_0000;
/// Holding Ctrl-C for this long after the banner enters recovery.
const RECOVERY_WINDOW_MS: u32 = 200;
const CTRL_C: u8 = 0x03;
/// `a0` of a slot's image; `a1` holds the slot index.
const MAGIC_SLOT: u32 = u32::from_le_bytes(*b"ODPS");

#[global_allocator]
static HEAP: LlffHeap = LlffHeap::empty();

struct Uniprocessor;
critical_section::set_impl!(Uniprocessor);
// boot0 runs with interrupts disabled throughout.
unsafe impl critical_section::Impl for Uniprocessor {
    unsafe fn acquire() {}
    unsafe fn release(_: ()) {}
}

fn ms(ticks: u32) -> u32 {
    ticks / time::TICKS_PER_MS
}

/// Feeds the watchdog and notes a Ctrl-C on the console.
#[derive(Default)]
struct Watch {
    interrupted: bool,
}

impl Watch {
    fn poll(&mut self) {
        wdt::poll();
        while let Some(c) = uart::try_getc() {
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

#[unsafe(no_mangle)]
extern "C" fn boot0_main() -> ! {
    wdt::feed();
    uart::init();
    uart::puts("\nodp-smol boot0 ");
    // From the identification block (see opendeskphone_ht5xx_image::boot0).
    let [major, minor, patch, _] = start::id_version().to_be_bytes();
    uart::put_dec(major.into());
    for part in [minor, patch] {
        uart::putc(b'.');
        uart::put_dec(part.into());
    }
    uart::puts("\n");
    let banner = time::now();
    let id = flash::identify(&FLASH_IDS);
    if !FLASH_IDS.contains(&id) {
        uart::puts("flash: unknown chip, ID");
        for w in id {
            uart::putc(b' ');
            uart::put_hex(w.into());
        }
        uart::puts("; erase and program are off\n");
    }
    unsafe { HEAP.init(HEAP_START, HEAP_END - HEAP_START) };

    let mut watch = Watch::default();
    let start = boot_slot(&mut watch).map_or_else(|| boot_golden(&mut watch), Ok);
    while !watch.interrupted && time::since(banner) < RECOVERY_WINDOW_MS * time::TICKS_PER_MS {
        watch.poll();
    }
    match start {
        Ok(start) if !watch.interrupted => jump(start),
        Ok(_) => uart::puts("interrupted\n"),
        Err(e) => {
            uart::puts("golden image: ");
            uart::puts(e);
            uart::puts("\n");
        }
    }
    recovery()
}

/// The board's model key, as the golden image reads the key; the build's
/// when flash holds none.
fn board_key() -> u16 {
    let record = factory::factory_record(flash::cached(factory::OFFSET, factory::SIZE));
    let len = gs::HEADER_LEN as u32;
    let trailer = flash::cached(GOLDEN_OFFSET + GOLDEN_SIZE - len, len);
    factory::model_key(&record, trailer).unwrap_or(MODEL.key)
}

/// Loads the newest good slot of the board's model, counting the try of an
/// unconfirmed one.
fn boot_slot(watch: &mut Watch) -> Option<Start> {
    let mut slots = SLOTS.map(|start| flash::Partition::new(start, SLOT_SIZE));
    let board = board_key().into();
    let Choice::Slot { index, header } = slot::choose(&mut slots, board, &mut || watch.poll())
    else {
        uart::puts("no bootable slot\n");
        return None;
    };
    let name = b'A' + index;
    uart::puts("slot ");
    uart::putc(name);
    uart::puts(", version ");
    for (i, part) in header.version.to_be_bytes()[..3].iter().enumerate() {
        if i > 0 {
            uart::putc(b'.');
        }
        uart::put_dec((*part).into());
    }
    uart::puts(", seq ");
    uart::put_dec(header.seq);
    uart::puts("\n");
    match image::slot(slots[usize::from(index)].start(), &header).and_then(|p| load(&p, watch)) {
        Ok(()) => Some(Start {
            entry: header.entry,
            a0: MAGIC_SLOT,
            a1: index.into(),
        }),
        Err(e) => {
            uart::puts("slot ");
            uart::putc(name);
            uart::puts(": ");
            uart::puts(e);
            uart::puts("\n");
            None
        }
    }
}

/// Loads the golden image, which boot0 starts as stock U-Boot does, with
/// `a0` and `a1` zero.
fn boot_golden(watch: &mut Watch) -> Result<Start, &'static str> {
    let image = image::golden(flash::cached(GOLDEN_OFFSET, GOLDEN_SIZE))?;
    uart::puts("loading ");
    image.name.iter().for_each(|&c| uart::putc(c));
    uart::puts("\n");
    load(&image.payload, watch)?;
    Ok(Start {
        entry: image.payload.entry,
        a0: 0,
        a1: 0,
    })
}

fn load(payload: &image::Payload<'_>, watch: &mut Watch) -> Result<(), &'static str> {
    let start = time::now();
    let len = image::load(payload, &mut || watch.poll())?;
    uart::put_dec(len as u32);
    uart::puts(" bytes at ");
    uart::put_hex(payload.load);
    uart::puts(" in ");
    uart::put_dec(ms(time::since(start)));
    uart::puts(" ms\n");
    Ok(())
}

fn jump(start: Start) -> ! {
    uart::puts("starting ");
    uart::put_hex(start.entry);
    uart::puts(" at ");
    uart::put_dec(ms(time::now()));
    uart::puts(" ms\n");
    uart::flush();
    cache::flush_all();
    wdt::release();
    unsafe {
        asm!(
            "mtc0 $8, $12",
            "move $6, $0",
            "move $7, $0",
            "jr $25",
            in("$8") 0x1040_0000u32,
            in("$4") start.a0,
            in("$5") start.a1,
            in("$25") start.entry,
            options(noreturn),
        )
    }
}

/// Receives a golden image over XMODEM, writes it to flash, and boots it.
/// Accepts a bare uImage or a whole 640 KiB golden partition image (with
/// its Grandstream trailer).
fn recovery() -> ! {
    let buf =
        unsafe { core::slice::from_raw_parts_mut(0x8000_2000 as *mut u8, GOLDEN_SIZE as usize) };
    loop {
        uart::puts("recovery: send the golden image by XMODEM\n");
        let len = match xmodem::receive(buf) {
            Ok(len) => len,
            Err(xmodem::Error::Cancelled) => continue,
            Err(xmodem::Error::TooLarge) => {
                uart::puts("\nlarger than the golden partition\n");
                continue;
            }
            Err(xmodem::Error::Failed) => {
                uart::puts("\ntransfer failed\n");
                continue;
            }
        };
        time::delay_ms(500);
        let write = match image::golden(&buf[..len]) {
            Ok(_) if len == GOLDEN_SIZE as usize => len,
            Ok(image) => image.len,
            Err(e) => {
                uart::puts("\nreceived image: ");
                uart::puts(e);
                uart::puts("\n");
                continue;
            }
        };
        uart::puts("\nwriting ");
        uart::put_dec(write as u32);
        uart::puts(" bytes\n");
        let result = flash::erase(GOLDEN_OFFSET, GOLDEN_OFFSET + GOLDEN_SIZE)
            .and_then(|()| flash::program(GOLDEN_OFFSET, &buf[..write]));
        cache::flush_all();
        match result {
            Err(flash::Error::UnknownChip) => {
                uart::puts("flash: unknown chip\n");
                continue;
            }
            Err(e) => {
                uart::puts("flash error at ");
                uart::put_hex(e.offset());
                uart::puts("\n");
                continue;
            }
            Ok(()) => {}
        }
        match boot_golden(&mut Watch::default()) {
            Ok(start) => jump(start),
            Err(e) => {
                uart::puts("golden image: ");
                uart::puts(e);
                uart::puts("\n");
            }
        }
    }
}

#[unsafe(no_mangle)]
extern "C" fn boot0_exception() -> ! {
    let (cause, epc, badvaddr): (u32, u32, u32);
    unsafe {
        asm!(
            ".set noat",
            "mfc0 {0}, $13",
            "mfc0 {1}, $14",
            "mfc0 {2}, $8",
            out(reg) cause,
            out(reg) epc,
            out(reg) badvaddr,
            options(nomem, nostack),
        )
    };
    uart::puts("\nboot0: exception, cause ");
    uart::put_hex(cause);
    uart::puts(" epc ");
    uart::put_hex(epc);
    uart::puts(" badvaddr ");
    uart::put_hex(badvaddr);
    uart::puts("\n");
    soc::reset()
}

#[panic_handler]
fn panic(info: &core::panic::PanicInfo) -> ! {
    uart::puts("\nboot0: panic");
    if let Some(at) = info.location() {
        uart::puts(" at ");
        uart::puts(at.file());
        uart::puts(":");
        uart::put_dec(at.line());
    }
    uart::puts("\n");
    soc::reset()
}
