//! Firmware updates from the phone.  An image goes to the app slot that is
//! not running, and boots next once the image's hash checks out; the new
//! firmware keeps the slot once a session with the phone starts.
//!
//! The bootloader espflash flashes is built without ESP-IDF's app rollback,
//! but skips a slot whose state is aborted.  So this firmware does the
//! rest: a slot marked new is on trial when the slot boots, and a trial
//! that boots a second time, or goes a minute without a session, marks the
//! slot aborted and restarts into the slot from before.

use embassy_futures::select::{Either, select};
use embassy_time::{Duration, Instant, Timer};
use esp_bootloader_esp_idf::ota::OtaImageState;
use esp_bootloader_esp_idf::ota_updater::OtaUpdater;
use esp_bootloader_esp_idf::partitions::{
    self, AppPartitionSubType, FlashStorage, PARTITION_TABLE_MAX_LEN, PartitionEntry, PartitionType,
};
use heapless::Vec;
use opendeskphone_espwifi::{Build, UPDATE_CHUNK, UpdateError, UpdateState, UpdateStatus, channel};
use sha2::{Digest, Sha256};

use crate::link::{self, SESSION, UPDATES, UpdateCommand};

const SECTOR: usize = FlashStorage::SECTOR_SIZE as usize;
const TRIAL_TIMEOUT: Duration = Duration::from_secs(60);

/// What the running firmware is.
pub struct Boot {
    pub build: Option<Build>,
    /// The flash has OTA slots, so that an update can be taken.
    pub updatable: bool,
    /// This boot is the first of an update, not yet kept.
    pub trial: bool,
}

fn booted(
    flash: &mut FlashStorage<'_>,
) -> Result<(PartitionEntry, AppPartitionSubType), partitions::Error> {
    let mut buf = [0u8; PARTITION_TABLE_MAX_LEN];
    let pt = partitions::read_partition_table(flash, &mut buf)?;
    let entry = pt.booted_partition()?.ok_or(partitions::Error::Invalid)?;
    match entry.partition_type() {
        PartitionType::App(sub) => Ok((entry, sub)),
        _ => Err(partitions::Error::Invalid),
    }
}

/// Find out what runs, and take the bootloader's part in a trial.  Restarts
/// into the slot before when this is a trial's second boot.
pub fn boot(flash: &mut FlashStorage<'_>) -> Boot {
    let mut boot = Boot {
        build: None,
        updatable: false,
        trial: false,
    };
    let Ok((entry, sub)) = booted(flash) else {
        log::warn!("update: the running app slot is unknown");
        return boot;
    };
    let mut header = [0u8; 256];
    if entry.as_flash_region(flash).read(0, &mut header).is_ok() {
        boot.build = Build::from_app_image(&header);
    }
    let mut buf = [0u8; PARTITION_TABLE_MAX_LEN];
    let mut ota = match OtaUpdater::new(flash, &mut buf) {
        Ok(o) => o,
        Err(e) => {
            log::warn!("update: no OTA slots ({e}); flash the partition table of the README");
            return boot;
        }
    };
    boot.updatable = true;
    let result = (|| {
        let selected = ota.selected_partition()?;
        if selected == AppPartitionSubType::Factory {
            // Flashed over USB with the OTA data erased.
            ota.ota_data()?.set_current_app_partition(sub)?;
            return ota
                .set_current_ota_state(OtaImageState::Valid)
                .map(|()| false);
        }
        // The bootloader passed over the selected slot.
        if selected != sub {
            return Ok(false);
        }
        match ota.current_ota_state()? {
            OtaImageState::New => ota
                .set_current_ota_state(OtaImageState::PendingVerify)
                .map(|()| true),
            OtaImageState::PendingVerify => {
                log::warn!("update: the new firmware restarted before a session; going back");
                ota.set_current_ota_state(OtaImageState::Aborted)?;
                esp_hal::system::software_reset()
            }
            _ => Ok(false),
        }
    })();
    match result {
        Ok(trial) => boot.trial = trial,
        Err(e) => log::warn!("update: the OTA data: {e}"),
    }
    boot
}

/// An image being received.
struct Job {
    size: u32,
    sha256: [u8; 32],
    received: u32,
    slot: PartitionEntry,
    sector: Vec<u8, SECTOR>,
}

enum Outcome {
    Status(UpdateStatus),
    Silent,
    /// The image of this many bytes boots next.
    Installed(u32),
}

fn status(state: UpdateState, received: u32) -> Outcome {
    Outcome::Status(UpdateStatus { state, received })
}

fn failed(e: UpdateError) -> Outcome {
    status(UpdateState::Failed(e), 0)
}

struct Updater {
    flash: FlashStorage<'static>,
    chip: u16,
    job: Option<Job>,
}

impl Updater {
    fn begin(&mut self, size: u32, sha256: [u8; 32]) -> Outcome {
        self.job = None;
        let mut buf = [0u8; PARTITION_TABLE_MAX_LEN];
        let next = OtaUpdater::new(&mut self.flash, &mut buf).and_then(|mut o| {
            o.next_partition()
                .map(|(region, sub)| (region.partition_size(), sub))
        });
        let Ok((capacity, sub)) = next else {
            return failed(UpdateError::Flash);
        };
        if size as usize > capacity {
            return failed(UpdateError::TooLarge);
        }
        let slot = partitions::read_partition_table(&mut self.flash, &mut buf)
            .and_then(|pt| pt.find_partition(PartitionType::App(sub)));
        let Ok(Some(slot)) = slot else {
            return failed(UpdateError::Flash);
        };
        log::info!("update: receiving {size} bytes for {sub:?}");
        self.job = Some(Job {
            size,
            sha256,
            received: 0,
            slot,
            sector: Vec::new(),
        });
        status(UpdateState::Receiving, 0)
    }

    fn write_sector(&mut self) -> Result<(), UpdateError> {
        let job = self.job.as_mut().unwrap();
        let at = job.received - job.sector.len() as u32;
        if at == 0 && Build::from_app_image(&job.sector).is_none_or(|b| b.chip != self.chip) {
            return Err(UpdateError::WrongImage);
        }
        job.slot
            .as_flash_region(&mut self.flash)
            .write(at, &job.sector)
            .map_err(|_| UpdateError::Flash)?;
        job.sector.clear();
        Ok(())
    }

    fn data(&mut self, offset: u32, data: &[u8]) -> Outcome {
        let Some(job) = &mut self.job else {
            return status(UpdateState::Idle, 0);
        };
        if offset != job.received || job.received + data.len() as u32 > job.size {
            return status(UpdateState::Receiving, job.received);
        }
        let (now, rest) = data.split_at(data.len().min(SECTOR - job.sector.len()));
        let _ = job.sector.extend_from_slice(now);
        job.received += now.len() as u32;
        if job.sector.is_full() {
            if let Err(e) = self.write_sector() {
                self.job = None;
                return failed(e);
            }
            let job = self.job.as_mut().unwrap();
            let _ = job.sector.extend_from_slice(rest);
            job.received += rest.len() as u32;
        }
        Outcome::Silent
    }

    fn hash(&mut self, job: &Job) -> Result<[u8; 32], UpdateError> {
        let mut region = job.slot.as_flash_region(&mut self.flash);
        let mut sha = Sha256::new();
        let mut buf = [0u8; UPDATE_CHUNK];
        let mut at = 0;
        while at < job.size {
            let n = (job.size - at).min(buf.len() as u32) as usize;
            region
                .read(at, &mut buf[..n])
                .map_err(|_| UpdateError::Flash)?;
            sha.update(&buf[..n]);
            at += n as u32;
        }
        Ok(sha.finalize().into())
    }

    fn end(&mut self) -> Outcome {
        let Some(job) = &self.job else {
            return status(UpdateState::Idle, 0);
        };
        if job.received != job.size {
            return status(UpdateState::Receiving, job.received);
        }
        let mut size = 0;
        let result = (|| {
            if !self.job.as_ref().unwrap().sector.is_empty() {
                self.write_sector()?;
            }
            let job = self.job.take().unwrap();
            if self.hash(&job)? != job.sha256 {
                return Err(UpdateError::BadHash);
            }
            size = job.size;
            let mut buf = [0u8; PARTITION_TABLE_MAX_LEN];
            OtaUpdater::new(&mut self.flash, &mut buf)
                .and_then(|mut o| {
                    o.activate_next_partition()?;
                    o.set_current_ota_state(OtaImageState::New)
                })
                .map_err(|_| UpdateError::Flash)
        })();
        self.job = None;
        match result {
            Ok(()) => Outcome::Installed(size),
            Err(e) => failed(e),
        }
    }

    fn handle(&mut self, c: UpdateCommand) -> Outcome {
        match c {
            UpdateCommand::Begin { size, sha256 } => self.begin(size, sha256),
            UpdateCommand::Data { offset, data } => self.data(offset, &data),
            UpdateCommand::End => self.end(),
        }
    }

    fn keep(&mut self) {
        let mut buf = [0u8; PARTITION_TABLE_MAX_LEN];
        match OtaUpdater::new(&mut self.flash, &mut buf)
            .and_then(|mut o| o.set_current_ota_state(OtaImageState::Valid))
        {
            Ok(()) => log::info!("update: the new firmware has a session and is kept"),
            Err(e) => log::warn!("update: keeping the new firmware: {e}"),
        }
    }

    fn abort(&mut self) -> ! {
        log::warn!("update: no session with the new firmware; going back");
        let mut buf = [0u8; PARTITION_TABLE_MAX_LEN];
        let _ = OtaUpdater::new(&mut self.flash, &mut buf)
            .and_then(|mut o| o.set_current_ota_state(OtaImageState::Aborted));
        esp_hal::system::software_reset()
    }
}

#[embassy_executor::task]
pub async fn run(flash: FlashStorage<'static>, chip: u16, mut trial: bool) {
    let mut u = Updater {
        flash,
        chip,
        job: None,
    };
    let trial_until = Instant::now() + TRIAL_TIMEOUT;
    loop {
        let deadline = async {
            if trial {
                Timer::at(trial_until).await
            } else {
                core::future::pending().await
            }
        };
        let event = select(select(SESSION.wait(), deadline), UPDATES.receive()).await;
        let command = match event {
            Either::First(Either::First(started)) => {
                if started && trial {
                    trial = false;
                    u.keep();
                }
                u.job = None;
                continue;
            }
            Either::First(Either::Second(())) => u.abort(),
            Either::Second(c) => c,
        };
        let outcome = u.handle(command);
        link::release(channel::UPDATE);
        match outcome {
            Outcome::Status(s) => link::report(s),
            Outcome::Silent => {}
            Outcome::Installed(size) => {
                log::info!("update: installed; restarting");
                link::report(UpdateStatus {
                    state: UpdateState::Installed,
                    received: size,
                });
                Timer::after(Duration::from_millis(200)).await;
                esp_hal::system::software_reset();
            }
        }
    }
}
