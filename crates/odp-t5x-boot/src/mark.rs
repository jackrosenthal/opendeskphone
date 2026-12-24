//! The state of the starts under the loader's guard (`boot/t5x-boot0`), in a
//! register that a restart keeps and a power cycle clears.

/// `GRF_OS_REG6`.
pub const REGISTER: usize = 0xff00_0518;

pub const MAGIC: u32 = 0x4f44_4700;
/// The marks but `Clear` are `MAGIC` plus 1 to `MARKS`, and a count.
pub const MARKS: u32 = 5;
const COUNT: u32 = 4;
/// Starts of a kernel in a row before U-Boot gets a turn.
const LIMIT: u32 = 3;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mark {
    /// After a power cycle.
    Clear,
    /// The loader runs, for the n-th time in a row.
    Loader(u32),
    /// The loader started a kernel, for the n-th time in a row.
    Kernel(u32),
    /// The next start is U-Boot's, and every one until a power cycle.
    UBoot,
    /// The guard loads U-Boot.
    LoadingUBoot,
    /// The loader starts without the watchdog: U-Boot cannot start, or cannot
    /// start the only good bank, whose system does not feed the watchdog.
    Alone,
}

impl Mark {
    pub fn from_register(value: u32) -> Mark {
        let count = value >> COUNT & 0xf;
        match value & !(0xf << COUNT) ^ MAGIC {
            1 => Mark::Loader(count),
            2 => Mark::Kernel(count),
            3 => Mark::UBoot,
            4 => Mark::LoadingUBoot,
            5 => Mark::Alone,
            _ => Mark::Clear,
        }
    }

    pub const fn to_register(self) -> u32 {
        MAGIC
            | match self {
                Mark::Clear => return 0,
                Mark::Loader(n) => 1 | n << COUNT,
                Mark::Kernel(n) => 2 | n << COUNT,
                Mark::UBoot => 3,
                Mark::LoadingUBoot => 4,
                Mark::Alone => 5,
            }
    }

    /// What the guard starts next: `Loader`, `LoadingUBoot`, or `Alone`.
    pub fn next(self) -> Mark {
        match self {
            Mark::Clear => Mark::Loader(1),
            Mark::Kernel(n) if n < LIMIT => Mark::Loader(n + 1),
            Mark::Loader(_) | Mark::Kernel(_) | Mark::UBoot => Mark::LoadingUBoot,
            Mark::LoadingUBoot | Mark::Alone => Mark::Alone,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The register at the next start, when the program that the guard starts
    /// ends as `end` says.
    fn start(register: u32, end: impl Fn(Mark) -> Mark) -> (Mark, u32) {
        let started = Mark::from_register(register).next();
        // The register is all that a restart keeps.
        let kept = Mark::from_register(started.to_register());
        assert_eq!(kept, started);
        (started, end(started).to_register())
    }

    #[test]
    fn a_hang_of_the_loader_starts_uboot() {
        for power_on in [0, u32::MAX] {
            let (first, register) = start(power_on, |m| m);
            assert_eq!(first, Mark::Loader(1));
            let (mut second, mut register) = start(register, |_| Mark::UBoot);
            // U-Boot stays until the power goes.
            for _ in 0..5 {
                assert_eq!(second, Mark::LoadingUBoot);
                (second, register) = start(register, |_| Mark::UBoot);
            }
        }
    }

    #[test]
    fn kernels_that_never_last_start_uboot() {
        let mut register = 0;
        for n in 1..=LIMIT {
            let (started, next) = start(register, |_| Mark::Kernel(n));
            assert_eq!(started, Mark::Loader(n));
            register = next;
        }
        assert_eq!(start(register, |m| m).0, Mark::LoadingUBoot);
    }

    #[test]
    fn a_guard_that_fails_to_load_uboot_starts_the_loader() {
        let (_, register) = start(Mark::UBoot.to_register(), |m| m);
        let (started, register) = start(register, |m| m);
        assert_eq!(started, Mark::Alone);
        assert_eq!(start(register, |m| m).0, Mark::Alone);
    }
}
