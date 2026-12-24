//! The count of starts of a bank that ended before the root file system's
//! init, in a register that keeps its value through a restart, but not
//! through a power cycle.

use std::fs::OpenOptions;
use std::io;
use std::os::unix::fs::OpenOptionsExt;

use odp_t5x_boot::Bank;
use odp_t5x_boot::mark::{self, Mark};
use rustix::mm::{MapFlags, ProtFlags, mmap};

const GRF: u64 = 0xff00_0000;
const GRF_LEN: usize = 0x1000;
/// `GRF_OS_REG4`, where the entry stub leaves `0x53540000` and its outcome.
const STUB: usize = 0x510;
/// `GRF_OS_REG5`, a [`State`].
const STATE: usize = 0x514;
/// A [`Mark`], if the loader's guard is in the flash.
const GUARD: usize = mark::REGISTER - GRF as usize;

/// Failed starts in a row before the other bank gets a turn.
const LIMIT: u32 = 3;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct State {
    bank: Bank,
    /// Starts of `bank` in a row, this one included.
    starts: u32,
    /// The fallback was used, so that two broken banks do not wear out the
    /// flash in turns.
    fell_back: bool,
}

impl State {
    const MAGIC: u32 = 0x4541_0000;
    const FELL_BACK: u32 = 1 << 8;
    const BANK_TWO: u32 = 1 << 4;
    const STARTS: u32 = 0xf;

    /// The state for a start of `running`, from the register's old value.
    fn next(old: u32, running: Bank) -> State {
        let old = if old & 0xffff_0000 == State::MAGIC {
            old
        } else {
            0
        };
        let bank = if old & State::BANK_TWO == 0 {
            Bank::One
        } else {
            Bank::Two
        };
        let before = if bank == running {
            old & State::STARTS
        } else {
            0
        };
        State {
            bank: running,
            starts: (before + 1).min(State::STARTS),
            fell_back: old & State::FELL_BACK != 0,
        }
    }

    fn to_bits(self) -> u32 {
        let mut bits = State::MAGIC | self.starts;
        if self.bank == Bank::Two {
            bits |= State::BANK_TWO;
        }
        if self.fell_back {
            bits |= State::FELL_BACK;
        }
        bits
    }

    fn take_fallback(&mut self) -> bool {
        let due = self.starts > LIMIT && !self.fell_back;
        self.fell_back |= due;
        due
    }
}

pub struct Attempts {
    /// The mapped registers.
    page: *mut u8,
    state: State,
}

impl Attempts {
    /// Counts this start of `running`.
    pub fn begin(running: Bank) -> io::Result<Attempts> {
        let mem = OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(libc::O_SYNC)
            .open("/dev/mem")?;
        // SAFETY: a new mapping, which stays until the end of the program.
        let page = unsafe {
            mmap(
                std::ptr::null_mut(),
                GRF_LEN,
                ProtFlags::READ | ProtFlags::WRITE,
                MapFlags::SHARED,
                &mem,
                GRF,
            )?
        };
        let mut attempts = Attempts {
            page: page.cast(),
            state: State::next(0, running),
        };
        say!("the entry stub left {:#x}", attempts.read(STUB));
        attempts.state = State::next(attempts.read(STATE), running);
        attempts.write(STATE, attempts.state.to_bits());
        if attempts.state.starts > 1 {
            say!("start {} in a row", attempts.state.starts);
        }
        Ok(attempts)
    }

    /// Whether this start is the one that should select the other bank.
    /// Returns `true` once, until a start succeeds or the power goes.
    pub fn take_fallback(&mut self) -> bool {
        let due = self.state.take_fallback();
        self.write(STATE, self.state.to_bits());
        due
    }

    /// Forgets the failures for `exec`, which returns only when this start
    /// fails too.
    pub fn succeed<T>(&mut self, exec: impl FnOnce() -> T) -> T {
        self.write(STATE, 0);
        // The other marks keep U-Boot in charge after a failure of the loader.
        let guard = self.read(GUARD);
        let counts = matches!(Mark::from_register(guard), Mark::Kernel(_));
        if counts {
            self.write(GUARD, 0);
        }
        let error = exec();
        self.write(STATE, self.state.to_bits());
        if counts {
            self.write(GUARD, guard);
        }
        error
    }

    fn read(&self, register: usize) -> u32 {
        // SAFETY: `page` maps the registers.
        unsafe { self.page.add(register).cast::<u32>().read_volatile() }
    }

    fn write(&mut self, register: usize, value: u32) {
        // SAFETY: as for `read`.
        unsafe { self.page.add(register).cast::<u32>().write_volatile(value) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Restarts in `bank` until the fallback, or 20 times.
    fn starts(register: &mut u32, bank: Bank) -> Option<u32> {
        (1..=20).find(|_| {
            let mut state = State::next(*register, bank);
            let due = state.take_fallback();
            *register = state.to_bits();
            due
        })
    }

    #[test]
    fn falls_back_once_after_three_failures() {
        for bank in [Bank::One, Bank::Two] {
            for power_on in [0, u32::MAX] {
                let mut register = power_on;
                assert_eq!(starts(&mut register, bank), Some(LIMIT + 1));
                assert_eq!(starts(&mut register, bank.other()), None);
                assert_eq!(starts(&mut register, bank), None);
            }
        }
    }

    #[test]
    fn failures_of_the_other_bank_do_not_count() {
        let mut register = 0;
        for _ in 0..LIMIT {
            register = State::next(register, Bank::Two).to_bits();
        }
        assert_eq!(starts(&mut register, Bank::One), Some(LIMIT + 1));
    }
}
