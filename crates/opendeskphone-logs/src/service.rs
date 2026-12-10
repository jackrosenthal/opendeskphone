//! `opendeskphone.v1.LogsService` over a [`LogRing`].

use alloc::vec;
use alloc::vec::Vec;

use crate::pb;
use crate::{Level, LogEntry, LogRing};

/// Entries per stream message, so one message stays small.
const LOG_BATCH: usize = 200;
/// The backlog of a `TailLogs` request that asks for none.
const DEFAULT_BACKLOG: u32 = 200;
const MAX_BACKLOG: u32 = 5000;

/// The least severe level a request's `min_level` includes.
fn min_level(l: buffa::EnumValue<pb::LogLevel>) -> Level {
    match l.as_known().unwrap_or(pb::LogLevel::Unspecified) {
        pb::LogLevel::Error => Level::Error,
        pb::LogLevel::Warn => Level::Warn,
        pb::LogLevel::Info => Level::Info,
        pb::LogLevel::Debug => Level::Debug,
        pb::LogLevel::Trace | pb::LogLevel::Unspecified => Level::Trace,
    }
}

fn level(l: Level) -> pb::LogLevel {
    match l {
        Level::Error => pb::LogLevel::Error,
        Level::Warn => pb::LogLevel::Warn,
        Level::Info => pb::LogLevel::Info,
        Level::Debug => pb::LogLevel::Debug,
        Level::Trace => pb::LogLevel::Trace,
    }
}

fn entries(from: Vec<LogEntry>, min: Level) -> Vec<pb::LogEntry> {
    from.into_iter()
        .filter(|e| e.level <= min)
        .map(|e| pb::LogEntry {
            seq: e.seq,
            unix_ms: e.unix_ms,
            mono_ms: e.mono_ms,
            level: level(e.level).into(),
            target: e.target,
            message: e.message,
        })
        .collect()
}

/// `GetLogs`.
pub fn get_logs(ring: &LogRing, req: &pb::GetLogsRequest) -> pb::GetLogsResponse {
    let mut entries = entries(ring.since(req.after_seq), min_level(req.min_level));
    if req.limit > 0 && entries.len() > req.limit as usize {
        entries.drain(..entries.len() - req.limit as usize);
    }
    pb::GetLogsResponse { entries }
}

/// One `TailLogs` stream.  The server sends what [`Tail::messages`]
/// returns, then calls it again whenever the ring may have grown, until
/// the client goes away.
pub struct Tail {
    min: Level,
    /// The backlog still to send, until the first call.
    backlog: Option<usize>,
    last: u64,
}

impl Tail {
    pub fn new(req: &pb::TailLogsRequest) -> Self {
        let backlog = if req.backlog == 0 {
            DEFAULT_BACKLOG
        } else {
            req.backlog.min(MAX_BACKLOG)
        };
        Tail {
            min: min_level(req.min_level),
            backlog: Some(backlog as usize),
            last: 0,
        }
    }

    /// The messages to send now: first the backlog, in at least one
    /// message so that the page knows the stream is up, and after that
    /// the entries logged since the previous call.
    pub fn messages(&mut self, ring: &LogRing) -> Vec<pb::TailLogsResponse> {
        let backlog = self.backlog.take();
        let pending = match backlog {
            Some(n) => ring.tail(n),
            None => ring.since(self.last),
        };
        self.last = match pending.last() {
            Some(e) => e.seq,
            None if backlog.is_some() => ring.last_seq(),
            None => self.last,
        };
        let entries = entries(pending, self.min);
        if backlog.is_some() && entries.is_empty() {
            return vec![pb::TailLogsResponse::default()];
        }
        entries
            .chunks(LOG_BATCH)
            .map(|batch| pb::TailLogsResponse {
                entries: batch.to_vec(),
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::format;
    use alloc::string::ToString;

    fn ring(levels: &[Level]) -> LogRing {
        let ring = LogRing::new(100, 1 << 20);
        for (i, &l) in levels.iter().enumerate() {
            ring.push(l, "t", format!("{i}"), i as u64, 0);
        }
        ring
    }

    fn messages(r: &[pb::TailLogsResponse]) -> Vec<Vec<u64>> {
        r.iter()
            .map(|m| m.entries.iter().map(|e| e.seq).collect())
            .collect()
    }

    #[test]
    fn get_logs_filters_then_limits() {
        let ring = ring(&[Level::Error, Level::Debug, Level::Warn, Level::Info]);
        let req = |after_seq, limit, min: pb::LogLevel| pb::GetLogsRequest {
            after_seq,
            limit,
            min_level: min.into(),
        };
        let seqs = |r: pb::GetLogsResponse| r.entries.iter().map(|e| e.seq).collect::<Vec<_>>();
        assert_eq!(
            seqs(get_logs(&ring, &req(0, 0, pb::LogLevel::Unspecified))),
            [1, 2, 3, 4]
        );
        assert_eq!(
            seqs(get_logs(&ring, &req(0, 0, pb::LogLevel::Warn))),
            [1, 3]
        );
        assert_eq!(seqs(get_logs(&ring, &req(0, 1, pb::LogLevel::Warn))), [3]);
        assert_eq!(
            seqs(get_logs(&ring, &req(1, 0, pb::LogLevel::Info))),
            [3, 4]
        );
        let e = &get_logs(&ring, &req(3, 0, pb::LogLevel::Unspecified)).entries[0];
        assert_eq!(e.level.as_known(), Some(pb::LogLevel::Info));
        assert_eq!((e.target.as_str(), e.message.as_str()), ("t", "3"));
    }

    #[test]
    fn tail_sends_backlog_then_new_entries() {
        let ring = ring(&[Level::Info, Level::Info, Level::Debug]);
        let mut tail = Tail::new(&pb::TailLogsRequest {
            backlog: 2,
            min_level: pb::LogLevel::Info.into(),
        });
        assert_eq!(messages(&tail.messages(&ring)), [vec![2]]);
        assert!(tail.messages(&ring).is_empty());
        ring.push(Level::Warn, "t", "new".to_string(), 0, 0);
        ring.push(Level::Trace, "t", "quiet".to_string(), 0, 0);
        assert_eq!(messages(&tail.messages(&ring)), [vec![4]]);
        assert!(tail.messages(&ring).is_empty());
    }

    #[test]
    fn tail_announces_an_empty_backlog() {
        let ring = ring(&[Level::Debug]);
        let mut tail = Tail::new(&pb::TailLogsRequest {
            min_level: pb::LogLevel::Error.into(),
            ..Default::default()
        });
        assert_eq!(messages(&tail.messages(&ring)), [Vec::<u64>::new()]);
        ring.push(Level::Debug, "t", "skipped".to_string(), 0, 0);
        ring.push(Level::Error, "t", "sent".to_string(), 0, 0);
        assert_eq!(messages(&tail.messages(&ring)), [vec![3]]);
    }

    #[test]
    fn tail_batches() {
        let ring = LogRing::new(1000, 1 << 20);
        for i in 0..(LOG_BATCH + 1) {
            ring.push(Level::Info, "t", format!("{i}"), 0, 0);
        }
        let mut tail = Tail::new(&pb::TailLogsRequest {
            backlog: 1000,
            ..Default::default()
        });
        let sizes: Vec<usize> = tail
            .messages(&ring)
            .iter()
            .map(|m| m.entries.len())
            .collect();
        assert_eq!(sizes, [LOG_BATCH, 1]);
    }
}
