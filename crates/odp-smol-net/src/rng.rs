//! The firmware's random number generator: ChaCha20 keyed from a saved
//! seed, the MAC address, and timing samples that interrupt handlers add.
//!
//! Call [`seed`] once at boot, [`add_sample`] from interrupt handlers (a
//! cycle counter read), and save [`next_seed`] to persistent storage each
//! boot.  Key generation should wait until [`samples`] reaches a few hundred.

use core::cell::RefCell;

use critical_section::Mutex;
use rand_chacha::ChaCha20Rng;
use rand_core::{Rng, SeedableRng};
use sha2::{Digest, Sha256};

struct State {
    rng: Option<ChaCha20Rng>,
    pool: [u32; 16],
    samples: u32,
    mixed: u32,
}

static STATE: Mutex<RefCell<State>> = Mutex::new(RefCell::new(State {
    rng: None,
    pool: [0; 16],
    samples: 0,
    mixed: 0,
}));

/// Bytes drawn per critical section, so interrupts stay short.
const CHUNK: usize = 256;

/// Mixes `saved` (the last boot's [`next_seed`]) and `mac` into the key.
pub fn seed(saved: &[u8], mac: [u8; 6]) {
    critical_section::with(|cs| STATE.borrow_ref_mut(cs).rekey(&[saved, &mac]));
}

/// Adds one timing sample; safe to call from an interrupt handler.
pub fn add_sample(sample: u32) {
    critical_section::with(|cs| {
        let mut state = STATE.borrow_ref_mut(cs);
        let i = state.samples as usize % state.pool.len();
        state.pool[i] = state.pool[i].rotate_left(7) ^ sample;
        state.samples = state.samples.wrapping_add(1);
    });
}

/// The number of samples added since boot.
pub fn samples() -> u32 {
    critical_section::with(|cs| STATE.borrow_ref(cs).samples)
}

pub fn fill(buf: &mut [u8]) {
    for chunk in buf.chunks_mut(CHUNK) {
        critical_section::with(|cs| {
            let mut state = STATE.borrow_ref_mut(cs);
            if state.rng.is_none() || state.mixed != state.samples {
                state.rekey(&[]);
            }
            state.rng.as_mut().unwrap().fill_bytes(chunk);
        });
    }
}

pub fn next_u64() -> u64 {
    let mut b = [0; 8];
    fill(&mut b);
    u64::from_le_bytes(b)
}

/// A seed for the next boot's [`seed`].
pub fn next_seed() -> [u8; 32] {
    let mut b = [0; 32];
    fill(&mut b);
    b
}

impl State {
    fn rekey(&mut self, extra: &[&[u8]]) {
        let mut h = Sha256::new();
        if let Some(rng) = &mut self.rng {
            let mut key = [0; 32];
            rng.fill_bytes(&mut key);
            h.update(key);
        }
        for word in self.pool {
            h.update(word.to_le_bytes());
        }
        h.update(self.samples.to_le_bytes());
        for e in extra {
            h.update(e);
        }
        self.rng = Some(ChaCha20Rng::from_seed(h.finalize().into()));
        self.mixed = self.samples;
    }
}

#[cfg(feature = "getrandom-custom")]
#[unsafe(no_mangle)]
unsafe extern "Rust" fn __getrandom_v03_custom(
    dest: *mut u8,
    len: usize,
) -> Result<(), getrandom::Error> {
    let mut buf = [0; CHUNK];
    for offset in (0..len).step_by(CHUNK) {
        let n = CHUNK.min(len - offset);
        fill(&mut buf[..n]);
        // SAFETY: getrandom passes a writable, possibly uninitialized
        // buffer of `len` bytes.
        unsafe { core::ptr::copy_nonoverlapping(buf.as_ptr(), dest.add(offset), n) };
    }
    Ok(())
}
