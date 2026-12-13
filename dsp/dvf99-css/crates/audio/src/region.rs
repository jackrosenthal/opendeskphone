use core::ptr;

/// The region shared with the host.  Every access is volatile; a read out
/// of bounds or misaligned returns 0, and such a write is dropped.
pub struct Region {
    base: *mut u8,
    len: usize,
}

impl Region {
    /// # Safety
    ///
    /// `base` must be 4-byte aligned, and `base..base + len` must be memory
    /// that the program reaches only through this `Region` for the
    /// `Region`'s lifetime.
    pub const unsafe fn new(base: *mut u8, len: usize) -> Region {
        Region { base, len }
    }

    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    fn fits(&self, offset: usize, size: usize) -> bool {
        offset.is_multiple_of(size) && offset < self.len && size <= self.len - offset
    }

    pub fn read(&self, offset: usize) -> u32 {
        if !self.fits(offset, 4) {
            return 0;
        }
        // SAFETY: in bounds and aligned (`new`).
        unsafe { ptr::read_volatile(self.base.add(offset).cast::<u32>()) }
    }

    pub fn write(&mut self, offset: usize, value: u32) {
        if self.fits(offset, 4) {
            // SAFETY: in bounds and aligned (`new`).
            unsafe { ptr::write_volatile(self.base.add(offset).cast::<u32>(), value) }
        }
    }

    pub fn read_sample(&self, offset: usize) -> i16 {
        if !self.fits(offset, 2) {
            return 0;
        }
        // SAFETY: in bounds and aligned (`new`).
        unsafe { ptr::read_volatile(self.base.add(offset).cast::<i16>()) }
    }

    pub fn write_sample(&mut self, offset: usize, value: i16) {
        if self.fits(offset, 2) {
            // SAFETY: in bounds and aligned (`new`).
            unsafe { ptr::write_volatile(self.base.add(offset).cast::<i16>(), value) }
        }
    }
}
