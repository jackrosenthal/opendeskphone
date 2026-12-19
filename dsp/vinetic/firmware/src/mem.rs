//! Access to the chip's data memory and peripheral registers.
//!
//! On the chip, `at` gives the pointer for a data address.  On a host, the
//! data memory is an array, so that tests run the handlers against it.

/// A pointer to the data word at an address of the chip.
#[cfg(target_arch = "msp430")]
pub const fn at<T>(addr: u16) -> *mut T {
    // A pointer is a byte address: twice the word address, modulo 0x10000.
    addr.rotate_left(1) as usize as *mut T
}

#[cfg(not(target_arch = "msp430"))]
pub const fn at<T>(addr: u16) -> *mut T {
    unsafe {
        (&raw mut host::DRAM)
            .cast::<u16>()
            .add(addr as usize)
            .cast()
    }
}

/// The data address of a pointer; the inverse of `at`.
#[cfg(target_arch = "msp430")]
pub fn addr<T>(p: *const T) -> u16 {
    unsafe { __carmel_addr(p.cast()) }
}

#[cfg(not(target_arch = "msp430"))]
pub fn addr<T>(p: *const T) -> u16 {
    ((p as usize - (&raw const host::DRAM) as usize) / 2) as u16
}

/// Is the pointer data address 0, which the firmware uses for "none"?
pub fn is_null<T>(p: *const T) -> bool {
    addr(p) == 0
}

/// A 32-bit value in two data words, low word first.
///
/// The firmware places these at odd addresses too, which a host's `u32`
/// does not allow.
#[repr(C, packed(2))]
#[derive(Clone, Copy)]
pub struct U32(pub u32);

/// A pointer that the firmware keeps in a data word.  The word is the data
/// address, which `get` and `set` convert with `at` and `addr`: as a raw
/// pointer, a word that the code stores as an integer could reach LLVM as
/// a byte address (docs/src/content/docs/dev-guide/carmel-cc.md, "Memory model").
#[repr(transparent)]
pub struct Ptr<T>(u16, core::marker::PhantomData<*mut T>);

impl<T> Ptr<T> {
    /// Is the word 0?  On a host, `get` of such a word is not null.
    pub fn is_null(&self) -> bool {
        self.0 == 0
    }

    pub fn get(&self) -> *mut T {
        #[cfg(target_arch = "msp430")]
        return unsafe { __carmel_ptr(self.0).cast() };
        #[cfg(not(target_arch = "msp430"))]
        return at(self.0);
    }

    /// The data address in the word.
    pub fn word(&self) -> u16 {
        self.0
    }

    pub fn set_word(&mut self, addr: u16) {
        self.0 = addr;
    }

    /// Store a pointer into the chip's data memory, or null.
    pub fn set(&mut self, p: *mut T) {
        #[cfg(target_arch = "msp430")]
        {
            self.0 = addr(p);
        }
        #[cfg(not(target_arch = "msp430"))]
        {
            self.0 = if p.is_null() { 0 } else { addr(p) };
        }
    }
}

#[cfg(target_arch = "msp430")]
unsafe extern "C" {
    /// Compiler intrinsics: a pointer for a data address, and back, which
    /// the optimizer does not see through.
    #[unsafe(ffi_const)]
    fn __carmel_ptr(addr: u16) -> *mut u8;
    #[unsafe(ffi_const)]
    fn __carmel_addr(p: *const u8) -> u16;
    /// Compiler intrinsic: the peripheral register `(ext)reg`, for a
    /// constant `reg`.
    fn __carmel_ext_read(reg: u16) -> u16;
    fn __carmel_ext_write(reg: u16, value: u16);
    fn __carmel_irq_save() -> u16;
    fn __carmel_irq_restore(saved: u16);
    fn __carmel_irq_disable();
    fn __carmel_irq_enable();
    fn __carmel_page_read(page: u16, dst: *mut u16, src: *const u16, words: u16);
    fn __carmel_page_write(page: u16, dst: *mut u16, src: *const u16, words: u16);
}

/// Peripheral register `(ext)0x7e`.
pub fn ext_7e() -> u16 {
    #[cfg(target_arch = "msp430")]
    unsafe {
        __carmel_ext_read(0x7e)
    }
    #[cfg(not(target_arch = "msp430"))]
    unsafe {
        host::EXT_7E
    }
}

/// Peripheral register `(ext)0x93`.
pub fn ext_93() -> u16 {
    #[cfg(target_arch = "msp430")]
    unsafe {
        __carmel_ext_read(0x93)
    }
    #[cfg(not(target_arch = "msp430"))]
    unsafe {
        host::EXT_93
    }
}

/// Peripheral register `(ext)0xc0`.
pub fn ext_c0() -> u16 {
    #[cfg(target_arch = "msp430")]
    unsafe {
        __carmel_ext_read(0xc0)
    }
    #[cfg(not(target_arch = "msp430"))]
    unsafe {
        host::EXT_C0
    }
}

/// Write `(ext)0x7e`.
pub fn set_ext_7e(value: u16) {
    #[cfg(target_arch = "msp430")]
    unsafe {
        __carmel_ext_write(0x7e, value)
    }
    #[cfg(not(target_arch = "msp430"))]
    unsafe {
        host::EXT_7E = value
    }
}

/// Mask interrupts; the result goes to `irq_restore`.
pub fn irq_save() -> u16 {
    #[cfg(target_arch = "msp430")]
    unsafe {
        __carmel_irq_save()
    }
    #[cfg(not(target_arch = "msp430"))]
    0
}

/// Put the interrupt mask back as `irq_save` found the mask.
pub fn irq_restore(saved: u16) {
    #[cfg(target_arch = "msp430")]
    unsafe {
        __carmel_irq_restore(saved)
    }
    #[cfg(not(target_arch = "msp430"))]
    let _ = saved;
}

/// Mask interrupts.
pub fn irq_disable() {
    #[cfg(target_arch = "msp430")]
    unsafe {
        __carmel_irq_disable()
    }
}

/// Enable interrupts; a pending interrupt is taken at once.
pub fn irq_enable() {
    #[cfg(target_arch = "msp430")]
    unsafe {
        __carmel_irq_enable()
    }
}

/// Copy `words` words from `src` in a data page to `dst` in page 0.  The
/// frame store is in page 2.  A host keeps one page: a paged word is at
/// its address in `DRAM`.
pub unsafe fn page_read(page: u16, dst: *mut u16, src: *const u16, words: u16) {
    #[cfg(target_arch = "msp430")]
    unsafe {
        __carmel_page_read(page, dst, src, words)
    }
    #[cfg(not(target_arch = "msp430"))]
    unsafe {
        let _ = page;
        core::ptr::copy_nonoverlapping(src, dst, words as usize)
    }
}

/// Copy `words` words from `src` in page 0 to `dst` in a data page.
pub unsafe fn page_write(page: u16, dst: *mut u16, src: *const u16, words: u16) {
    #[cfg(target_arch = "msp430")]
    unsafe {
        __carmel_page_write(page, dst, src, words)
    }
    #[cfg(not(target_arch = "msp430"))]
    unsafe {
        let _ = page;
        core::ptr::copy_nonoverlapping(src, dst, words as usize)
    }
}

#[cfg(target_arch = "msp430")]
#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    loop {}
}

#[cfg(not(target_arch = "msp430"))]
pub mod host {
    use std::sync::{Mutex, MutexGuard};

    pub static mut DRAM: [u16; 0x10000] = [0; 0x10000];
    pub static mut EXT_7E: u16 = 0;
    pub static mut EXT_93: u16 = 0;
    pub static mut EXT_C0: u16 = 0;
    static LOCK: Mutex<()> = Mutex::new(());

    /// Clear the memory, and keep other tests off the memory while the
    /// guard lives.
    pub fn fresh() -> MutexGuard<'static, ()> {
        let guard = LOCK.lock().unwrap_or_else(|e| e.into_inner());
        unsafe {
            (&raw mut DRAM).write([0; 0x10000]);
            EXT_7E = 0;
            EXT_93 = 0;
            EXT_C0 = 0;
        }
        guard
    }

    pub fn peek(addr: u16) -> u16 {
        unsafe { super::at::<u16>(addr).read() }
    }

    pub fn poke(addr: u16, words: &[u16]) {
        for (i, w) in words.iter().enumerate() {
            unsafe { super::at::<u16>(addr + i as u16).write(*w) };
        }
    }

    pub fn peeks(addr: u16, n: u16) -> Vec<u16> {
        (0..n).map(|i| peek(addr + i)).collect()
    }
}
