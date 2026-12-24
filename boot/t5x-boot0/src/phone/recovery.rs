//! Recovery over TFTP: installs the firmware `<model>.rom` in a bank.  The
//! speakerphone LED is on, and the mute LED shows the state.

use alloc::format;

use odp_boot_recovery::{self as shared, Error, Step, View};
use odp_boot_tftp::Source;
use odp_boot_ubi::{PEB, format as write_device};
use odp_boot0::Hal;
use odp_t5x_boot::Bank;
use odp_t5x_boot::mark::{self, Mark};

use super::display::Display;
use super::flash::Nand;
use super::soc::{self, Led};
use super::{Phone, net, program, reset, say};
use crate::bank::{self, Crashes};
use crate::firmware::{self, Firmware};
use crate::model::Version;

/// For a phone whose environment is lost.
const MAC: [u8; 6] = [0x02, 0, 0, 0, 0, 1];
/// The rest of the RAM that every phone has.
const FILE: (usize, usize) = (0x00c0_0000, 0x0340_0000);

const DONE_MS: u32 = 2000;

struct Recovery {
    version: Version,
    display: Display,
    nand: Option<Nand>,
    bank: Bank,
}

/// Installs the firmware in `bank`, and restarts.
pub fn run(version: Version, mac: Option<[u8; 6]>, nand: Option<Nand>, bank: Bank) -> ! {
    let model = version.model();
    let file = format!("{}.rom", model.name);
    let mut recovery = Recovery {
        version,
        display: Display::new(model),
        nand,
        bank,
    };
    // The network takes a moment.
    let source = Source::default();
    let waiting = Step::Waiting {
        server: source.server,
        files: &[&file],
    };
    shared::Phone::show(&mut recovery, waiting, None);
    Led::Speaker.set(model.family, true);
    let mut net = net::set_up(mac.unwrap_or(MAC));
    say!("recovery of a {}: {file}\n", model.name);
    // SAFETY: only the recovery uses the memory.
    let memory = unsafe { core::slice::from_raw_parts_mut(FILE.0 as *mut u8, FILE.1) };
    shared::run(&mut recovery, &mut net, &[source], &[&file], memory);
    Led::Mute.set(model.family, false);
    net::stop();
    Phone::delay_ms(DONE_MS);
    // Failures of the old firmware do not count for the new one.
    soc::write(soc::CRASHES, Crashes::from_register(0).to_register());
    soc::write(mark::REGISTER, Mark::Clear.to_register());
    reset()
}

impl shared::Phone for Recovery {
    fn show(&mut self, step: Step<'_>, error: Option<&Error>) {
        self.display.show(&View {
            model: self.version.model().name,
            step,
            error,
        });
    }

    fn light(&mut self, on: bool) {
        Led::Mute.set(self.version.model().family, on);
    }

    fn check_start(&self, _source: usize, start: &[u8]) -> Result<Option<usize>, Error> {
        firmware::check_start(start, self.version).map(Some)
    }

    fn install(&mut self, _source: usize, memory: &mut [u8], len: usize) -> Result<(), Error> {
        self.show(Step::Verifying, None);
        let firmware =
            Firmware::check(&mut memory[..len], self.version, &mut Phone::poll_watchdog)?;

        let mut nand = match self.nand.take() {
            Some(nand) => nand,
            None => Nand::open()?,
        };
        program::unlock(&nand)?;
        say!("installing in {}\n", self.bank.partition());
        let needed = firmware.blocks_needed();
        let image = |good| firmware.image(good);
        let mut is_changed = false;
        let result = write_device(
            &mut nand,
            bank::blocks(self.bank),
            needed,
            image,
            |percent| {
                self.show(Step::Installing { percent }, None);
                // The erase comes next.  U-Boot would try only this bank, but
                // the loader tries the other one too.
                soc::write(mark::REGISTER, Mark::Clear.to_register());
                is_changed = true;
            },
        );
        let result = result
            .map_err(|e| Error::from_write(e, needed as usize * PEB))
            .map_err(|e| if is_changed { e.after_change() } else { e })
            .and_then(|()| {
                bank::load(&mut nand, self.bank, memory)
                    .map(|_| ())
                    .map_err(|e| {
                        say!("{e}\n");
                        Error::Verify
                    })
            });
        self.nand = Some(nand);
        result?;
        self.show(Step::Restarting, None);
        Ok(())
    }
}
