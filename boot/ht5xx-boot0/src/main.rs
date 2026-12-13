#![no_std]
#![no_main]
#![feature(asm_experimental_arch)]

mod flash;
mod start;

use core::arch::asm;
use core::ops::Range;

use odp_boot0::Hal;
use odp_boot0::nor::{Board, FlashError, Golden, Payload};
use odp_smol_adm5120::{cache, cp0, reset, timer, uart, watchdog};
use opendeskphone_ht5xx_image::{
    FLASH_IDS, GOLDEN_OFFSET, GOLDEN_SIZE, MODEL, SLOT_SIZE, SLOTS, factory, gs, uimage,
};

/// GPIO7 drives WDI of the AME8510 supervisor, which resets the board about
/// 1.8 s after the last WDI edge while GPIO7 drives WDI.
const WATCHDOG_GPIO: u8 = 7;

struct Ht5xx;

impl Hal for Ht5xx {
    fn ticks() -> u32 {
        cp0::count()
    }

    fn ticks_per_ms() -> u32 {
        timer::counts_per_ms()
    }

    fn feed_watchdog() {
        watchdog::feed();
    }

    fn putc(c: u8) {
        uart::put(c);
    }

    fn try_getc() -> Option<u8> {
        uart::try_get()
    }
}

/// Images decompress below the heap, which ends at boot0's RAM (link.x).
const RAM_END: u32 = 0x8080_0000;

// SAFETY: link.x places boot0 at 0x80F00000.
unsafe impl Board for Ht5xx {
    const SLOTS: [u32; 2] = SLOTS;
    const SLOT_SIZE: u32 = SLOT_SIZE;
    const GOLDEN: u32 = GOLDEN_OFFSET;
    const GOLDEN_SIZE: u32 = GOLDEN_SIZE;
    const RAM: Range<u32> = 0x8000_1000..RAM_END;
    const RECOVERY_BUF: u32 = 0x8000_2000;
    const HEAP: Range<usize> = RAM_END as usize..0x80F0_0000;

    type Partition = flash::Partition;

    fn init() {
        let id = flash::identify(&FLASH_IDS);
        if !FLASH_IDS.contains(&id) {
            Self::puts("flash: unknown chip, ID");
            for w in id {
                Self::putc(b' ');
                Self::put_hex(w.into());
            }
            Self::puts("; erase and program are off\n");
        }
    }

    fn partition(start: u32, len: u32) -> flash::Partition {
        flash::Partition::new(start, len)
    }

    fn flash(off: u32, len: u32) -> &'static [u8] {
        flash::cached(off, len)
    }

    fn rewrite(start: u32, end: u32, data: &[u8]) -> Result<(), FlashError> {
        let result = flash::erase(start, end).and_then(|()| flash::program(start, data));
        cache::flush_all();
        result.map_err(|e| match e {
            flash::Error::UnknownChip => FlashError::UnknownChip,
            e => FlashError::At(e.offset()),
        })
    }

    /// The board's model key, as the golden image reads the key; the
    /// build's when flash holds none.
    fn board_key() -> u32 {
        let record = factory::factory_record(flash::cached(factory::OFFSET, factory::SIZE));
        let len = gs::HEADER_LEN as u32;
        let trailer = flash::cached(GOLDEN_OFFSET + GOLDEN_SIZE - len, len);
        factory::model_key(&record, trailer)
            .unwrap_or(MODEL.key)
            .into()
    }

    /// A legacy uImage, LZMA or uncompressed, as stock U-Boot boots it.
    fn golden(buf: &[u8]) -> Result<Golden<'_>, &'static str> {
        let (h, data) = uimage::parse(buf).map_err(|e| match e {
            uimage::Error::Short => "data runs past the partition",
            uimage::Error::Magic => "no uImage",
            uimage::Error::HeaderCrc => "bad header CRC",
            uimage::Error::DataCrc => "bad data CRC",
        })?;
        if h.arch != uimage::ARCH_MIPS
            || h.kind != uimage::TYPE_KERNEL
            || !matches!(h.comp, uimage::COMP_NONE | uimage::COMP_LZMA)
        {
            return Err("not a MIPS kernel image, or not LZMA or uncompressed");
        }
        let name = &buf[32..uimage::HEADER_LEN];
        Ok(Golden {
            name: &name[..name.iter().position(|&c| c == 0).unwrap_or(name.len())],
            len: uimage::HEADER_LEN + data.len(),
            payload: Payload {
                load: h.load,
                entry: h.entry,
                lzma: h.comp == uimage::COMP_LZMA,
                data,
            },
        })
    }

    /// KSEG0.
    fn load_address(load: u32) -> u32 {
        (load & 0x1FFF_FFFF) | 0x8000_0000
    }

    /// Starts the image as stock U-Boot does: WDI floating, Status = CU0 |
    /// BEV, and `a2` and `a3` zero.
    fn start(entry: u32, a0: u32, a1: u32) -> ! {
        uart::flush();
        cache::flush_all();
        watchdog::release();
        unsafe {
            asm!(
                "mtc0 $8, $12",
                "move $6, $0",
                "move $7, $0",
                "jr $25",
                in("$8") 0x1040_0000u32,
                in("$4") a0,
                in("$5") a1,
                in("$25") entry,
                options(noreturn),
            )
        }
    }

    /// Through the watchdog, as stock Linux does.
    fn reset() -> ! {
        uart::flush();
        reset::wait_for_reset()
    }
}

#[unsafe(no_mangle)]
extern "C" fn boot0_main() -> ! {
    watchdog::arm(WATCHDOG_GPIO);
    uart::init_polled();
    // From the identification block (see opendeskphone_ht5xx_image::boot0).
    odp_boot0::nor::run::<Ht5xx>(start::id_version())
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
    Ht5xx::puts("\nboot0: exception, cause ");
    Ht5xx::put_hex(cause);
    Ht5xx::puts(" epc ");
    Ht5xx::put_hex(epc);
    Ht5xx::puts(" badvaddr ");
    Ht5xx::put_hex(badvaddr);
    Ht5xx::puts("\n");
    Ht5xx::reset()
}

#[panic_handler]
fn panic(info: &core::panic::PanicInfo) -> ! {
    odp_boot0::nor::panic::<Ht5xx>(info)
}
