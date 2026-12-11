//! An entropy pool fed by CP0 count samples taken at every INTC interrupt
//! (packets, the DSP, the console).  The pool is input for a seeded RNG,
//! not a random source by itself.

use core::cell::Cell;

use critical_section::Mutex;

use crate::cp0;

struct Pool {
    words: Cell<[u32; 8]>,
    samples: Cell<u32>,
}

static POOL: Mutex<Pool> = Mutex::new(Pool {
    words: Cell::new([0; 8]),
    samples: Cell::new(0),
});

pub(crate) fn sample() {
    let c = cp0::count();
    critical_section::with(|cs| {
        let p = POOL.borrow(cs);
        let n = p.samples.get();
        let mut w = p.words.get();
        let i = n as usize % 8;
        w[i] = (w[i].rotate_left(7) ^ c).wrapping_mul(0x9E37_79B1) ^ w[(i + 1) % 8];
        p.words.set(w);
        p.samples.set(n.wrapping_add(1));
    });
}

/// Samples taken since boot.
pub fn samples() -> u32 {
    critical_section::with(|cs| POOL.borrow(cs).samples.get())
}

/// The pool's 32 bytes, mixed with the current count.
pub fn read() -> [u8; 32] {
    sample();
    let w = critical_section::with(|cs| POOL.borrow(cs).words.get());
    let mut out = [0; 32];
    for (o, w) in out.as_chunks_mut::<4>().0.iter_mut().zip(w) {
        o.copy_from_slice(&w.to_le_bytes());
    }
    out
}
