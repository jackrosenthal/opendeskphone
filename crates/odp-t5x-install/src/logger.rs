//! The log, on standard error and in a file of the volume `config`.

use std::fs::File;
use std::io::Write;
use std::path::Path;
use std::sync::{Mutex, MutexGuard, PoisonError};

struct Logger(Mutex<Option<File>>);

static LOGGER: Logger = Logger(Mutex::new(None));

impl Logger {
    fn file(&self) -> MutexGuard<'_, Option<File>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl log::Log for Logger {
    fn enabled(&self, _: &log::Metadata<'_>) -> bool {
        true
    }

    fn log(&self, record: &log::Record<'_>) {
        let line = format!("{}: {}", record.level(), record.args());
        eprintln!("{line}");
        if let Some(file) = self.file().as_mut() {
            let _ = writeln!(file, "{line}");
        }
    }

    fn flush(&self) {}
}

pub fn init() {
    if log::set_logger(&LOGGER).is_ok() {
        log::set_max_level(log::LevelFilter::Info);
    }
}

/// Also logs to the new file `path`.
pub fn to_file(path: &Path) {
    match File::create(path) {
        Ok(file) => *LOGGER.file() = Some(file),
        Err(e) => log::warn!("{}: {e}", path.display()),
    }
}

pub fn close_file() {
    if let Some(file) = LOGGER.file().take() {
        let _ = file.sync_all();
    }
}
