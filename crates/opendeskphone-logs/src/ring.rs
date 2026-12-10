//! The in-memory log ring, with the entries a `log`-crate backend feeds
//! it.

use alloc::collections::VecDeque;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::cell::RefCell;

use critical_section::Mutex;

/// Severity, matching the `log` crate.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Level {
    Error,
    Warn,
    Info,
    Debug,
    Trace,
}

impl From<log::Level> for Level {
    fn from(l: log::Level) -> Self {
        match l {
            log::Level::Error => Level::Error,
            log::Level::Warn => Level::Warn,
            log::Level::Info => Level::Info,
            log::Level::Debug => Level::Debug,
            log::Level::Trace => Level::Trace,
        }
    }
}

impl Level {
    pub const fn as_str(self) -> &'static str {
        match self {
            Level::Error => "ERROR",
            Level::Warn => "WARN",
            Level::Info => "INFO",
            Level::Debug => "DEBUG",
            Level::Trace => "TRACE",
        }
    }
    /// Syslog severity number.
    pub const fn syslog_severity(self) -> u8 {
        match self {
            Level::Error => 3,
            Level::Warn => 4,
            Level::Info => 6,
            Level::Debug | Level::Trace => 7,
        }
    }
}

/// One log line.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LogEntry {
    /// Increases by one per entry; never reused.
    pub seq: u64,
    pub mono_ms: u64,
    pub unix_ms: u64,
    pub level: Level,
    /// Module path of the caller (`opendeskphone_sip::register`).
    pub target: String,
    pub message: String,
}

impl LogEntry {
    /// `[  12.345] INFO  target: message`
    pub fn format(&self) -> String {
        format!(
            "[{:5}.{:03}] {:5} {}: {}",
            self.mono_ms / 1000,
            self.mono_ms % 1000,
            self.level.as_str(),
            self.target,
            self.message
        )
    }
}

/// A bounded ring of log entries.
pub struct LogRing {
    inner: Mutex<RefCell<Ring>>,
}

struct Ring {
    entries: VecDeque<LogEntry>,
    next_seq: u64,
    capacity: usize,
    bytes: usize,
    max_bytes: usize,
}

impl LogRing {
    /// Keeps at most `capacity` entries and about `max_bytes` of text.
    pub const fn new(capacity: usize, max_bytes: usize) -> Self {
        LogRing {
            inner: Mutex::new(RefCell::new(Ring {
                entries: VecDeque::new(),
                next_seq: 1,
                capacity: if capacity == 0 { 1 } else { capacity },
                bytes: 0,
                max_bytes: if max_bytes < 1024 { 1024 } else { max_bytes },
            })),
        }
    }

    /// Appends a line stamped with the caller's clocks; returns its
    /// sequence number.
    pub fn push(
        &self,
        level: Level,
        target: &str,
        message: String,
        mono_ms: u64,
        unix_ms: u64,
    ) -> u64 {
        let entry = LogEntry {
            seq: 0,
            mono_ms,
            unix_ms,
            level,
            target: target.to_string(),
            message,
        };
        critical_section::with(|cs| {
            let mut g = self.inner.borrow_ref_mut(cs);
            let seq = g.next_seq;
            g.next_seq += 1;
            g.bytes += entry.message.len() + entry.target.len();
            g.entries.push_back(LogEntry { seq, ..entry });
            while g.entries.len() > g.capacity || (g.bytes > g.max_bytes && g.entries.len() > 1) {
                if let Some(old) = g.entries.pop_front() {
                    g.bytes -= old.message.len() + old.target.len();
                }
            }
            seq
        })
    }

    /// Appends a `log` record, as a `log::Log` backend does.
    pub fn record(&self, record: &log::Record<'_>, mono_ms: u64, unix_ms: u64) -> u64 {
        self.push(
            record.level().into(),
            record.target(),
            record.args().to_string(),
            mono_ms,
            unix_ms,
        )
    }

    /// Entries with `seq > after`, oldest first (pass 0 for everything
    /// held).
    pub fn since(&self, after: u64) -> Vec<LogEntry> {
        critical_section::with(|cs| {
            let g = self.inner.borrow_ref(cs);
            let start = g.entries.partition_point(|e| e.seq <= after);
            g.entries.iter().skip(start).cloned().collect()
        })
    }

    /// The newest `n` entries, oldest first.
    pub fn tail(&self, n: usize) -> Vec<LogEntry> {
        critical_section::with(|cs| {
            let g = self.inner.borrow_ref(cs);
            let skip = g.entries.len().saturating_sub(n);
            g.entries.iter().skip(skip).cloned().collect()
        })
    }

    /// Sequence number of the newest entry (0 when empty).
    pub fn last_seq(&self) -> u64 {
        critical_section::with(|cs| self.inner.borrow_ref(cs).next_seq - 1)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn evicts_the_oldest() {
        let ring = LogRing::new(3, 1 << 20);
        for i in 0..10 {
            ring.push(Level::Debug, "x", format!("{i}"), 0, 0);
        }
        let t = ring.since(0);
        assert_eq!(t.len(), 3);
        assert_eq!(t[0].message, "7");
        let ring = LogRing::new(100, 1024);
        for _ in 0..10 {
            ring.push(Level::Debug, "x", "y".repeat(299), 0, 0);
        }
        assert_eq!(ring.since(0).len(), 3);
        assert_eq!(ring.last_seq(), 10);
    }
}
