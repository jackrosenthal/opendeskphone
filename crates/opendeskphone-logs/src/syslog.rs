//! Remote syslog: when the settings name a server, each record at or above
//! the configured level also goes there as one UDP datagram.  The firmware
//! supplies DNS ([`Resolver`]) and the socket; [`Tracker`] decides where
//! datagrams go, and [`Destination::datagram`] what they hold.

use alloc::format;
use alloc::string::String;
use core::net::{IpAddr, SocketAddr};

use jiff::Timestamp;
use jiff::tz::TimeZone;

use crate::Level;

/// The server the settings name, and the least severe level it receives.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Target {
    /// An address or a DNS name.
    pub host: String,
    pub port: u16,
    pub level: Level,
}

/// A [`Target`] with its host resolved.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Destination {
    pub addr: SocketAddr,
    pub level: Level,
}

impl Destination {
    /// The datagram for a record, or `None` when the record is less severe
    /// than the destination takes.  `pid` names the sending process, where
    /// there is one.
    pub fn datagram(
        &self,
        level: Level,
        unix_secs: i64,
        pid: Option<u32>,
        target: &str,
        message: &str,
    ) -> Option<String> {
        (level <= self.level).then(|| line(level, unix_secs, pid, target, message))
    }
}

/// The firmware's DNS.
pub trait Resolver {
    async fn resolve(&self, host: &str) -> Option<IpAddr>;
}

/// Follows the settings and the network to the current [`Destination`].
#[derive(Default)]
pub struct Tracker {
    target: Option<Target>,
    local: Option<IpAddr>,
    current: Option<Destination>,
    unresolved: bool,
}

impl Tracker {
    /// Whether [`Tracker::update`] would find something new: the target
    /// changed, the device's address changed (perhaps with new DNS
    /// servers), or the last lookup failed.
    pub fn stale(&self, target: Option<&Target>, local: Option<IpAddr>) -> bool {
        target != self.target.as_ref() || local != self.local || self.unresolved
    }

    /// Resolves `target` (`None`: remote logging off) with the device at
    /// `local`, and returns where records go now.  A name that does not
    /// resolve sends records nowhere until a later update.
    pub async fn update<R: Resolver>(
        &mut self,
        target: Option<Target>,
        local: Option<IpAddr>,
        resolver: &R,
    ) -> Option<Destination> {
        let dest = match &target {
            Some(t) => match t.host.trim().parse::<IpAddr>() {
                Ok(ip) => Some(ip),
                Err(_) => resolver.resolve(&t.host).await,
            }
            .map(|ip| Destination {
                addr: SocketAddr::new(ip, t.port),
                level: t.level,
            }),
            None => None,
        };
        self.unresolved = target.is_some() && dest.is_none();
        if dest != self.current {
            match dest {
                Some(d) => log::info!(
                    "syslog: sending to {} at level {}",
                    d.addr,
                    d.level.as_str()
                ),
                None if !self.unresolved => log::info!("syslog: remote logging off"),
                None => {}
            }
        }
        self.target = target;
        self.local = local;
        self.current = dest;
        dest
    }
}

/// The level a stock `log_level` value lets through: `error`, `warning`,
/// `information`, or `debug`; anything else is `error`, as in stock.
pub fn level_from_setting(value: &str) -> Level {
    match value.trim() {
        v if v.eq_ignore_ascii_case("warning") => Level::Warn,
        v if v.eq_ignore_ascii_case("information") => Level::Info,
        v if v.eq_ignore_ascii_case("debug") => Level::Debug,
        _ => Level::Error,
    }
}

/// One record in the BSD format (RFC 3164) that the stock firmware's
/// `syslogd -R` forwarded: priority, time, tag, message.  The facility is
/// "user"; the time is UTC.
pub fn line(level: Level, unix_secs: i64, pid: Option<u32>, target: &str, message: &str) -> String {
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let t = TimeZone::UTC.to_datetime(Timestamp::from_second(unix_secs).unwrap_or_default());
    let pid = pid.map(|p| format!("[{p}]")).unwrap_or_default();
    // One datagram, one line: line breaks in the message become spaces.
    let message = message.replace(['\n', '\r'], " ");
    let mut line = format!(
        "<{}>{} {:2} {:02}:{:02}:{:02} dphone{pid}: {target}: {message}",
        8 + level.syslog_severity(),
        MONTHS[(t.month() - 1) as usize],
        t.day(),
        t.hour(),
        t.minute(),
        t.second(),
    );
    // RFC 3164 limits a packet to 1024 bytes.
    if line.len() > 1024 {
        line.truncate(line.floor_char_boundary(1024));
    }
    line
}

#[cfg(test)]
mod tests {
    use super::*;

    // 2026-11-05 03:04:05 UTC.
    const T: i64 = 1_793_847_845;

    #[test]
    fn line_format() {
        assert_eq!(
            line(
                Level::Info,
                T,
                Some(42),
                "opendeskphone::net",
                "link up\non lan"
            ),
            "<14>Nov  5 03:04:05 dphone[42]: opendeskphone::net: link up on lan"
        );
        assert_eq!(
            line(Level::Error, 0, None, "x", "boom"),
            "<11>Jan  1 00:00:00 dphone: x: boom"
        );
        assert!(line(Level::Warn, T, None, "x", "hm").starts_with("<12>"));
        assert!(line(Level::Debug, T, None, "x", "dbg").starts_with("<15>"));
        // Cut at 1024 bytes without splitting a character.
        assert!(
            (1023..=1024).contains(&line(Level::Info, T, Some(1), "x", &"é".repeat(2000)).len())
        );
    }

    #[test]
    fn levels() {
        assert_eq!(level_from_setting("error"), Level::Error);
        assert_eq!(level_from_setting("Warning"), Level::Warn);
        assert_eq!(level_from_setting("information"), Level::Info);
        assert_eq!(level_from_setting("debug"), Level::Debug);
        assert_eq!(level_from_setting("nonsense"), Level::Error);
        let d = Destination {
            addr: "127.0.0.1:514".parse().unwrap(),
            level: Level::Warn,
        };
        assert!(d.datagram(Level::Info, 0, None, "t", "m").is_none());
        assert!(d.datagram(Level::Error, 0, None, "t", "m").is_some());
    }

    struct Dns(Option<IpAddr>);

    impl Resolver for Dns {
        async fn resolve(&self, _: &str) -> Option<IpAddr> {
            self.0
        }
    }

    fn target(host: &str) -> Option<Target> {
        Some(Target {
            host: host.into(),
            port: 514,
            level: Level::Info,
        })
    }

    #[test]
    fn tracking() {
        let poll = |f: core::pin::Pin<&mut dyn Future<Output = Option<Destination>>>| {
            let mut cx = core::task::Context::from_waker(core::task::Waker::noop());
            match f.poll(&mut cx) {
                core::task::Poll::Ready(d) => d,
                core::task::Poll::Pending => unreachable!(),
            }
        };
        let local = Some("10.0.0.2".parse().unwrap());
        let mut t = Tracker::default();
        let d = poll(core::pin::pin!(t.update(
            target("10.0.0.1"),
            local,
            &Dns(None)
        )));
        assert_eq!(d.unwrap().addr, "10.0.0.1:514".parse().unwrap());
        assert!(!t.stale(target("10.0.0.1").as_ref(), local));
        assert!(t.stale(target("10.0.0.1").as_ref(), None));
        assert!(t.stale(None, local));

        let d = poll(core::pin::pin!(t.update(
            target("logs.lan"),
            local,
            &Dns(None)
        )));
        assert_eq!(d, None);
        assert!(
            t.stale(target("logs.lan").as_ref(), local),
            "retried after a failure"
        );
        let ip = Some("10.0.0.9".parse().unwrap());
        let d = poll(core::pin::pin!(t.update(
            target("logs.lan"),
            local,
            &Dns(ip)
        )));
        assert_eq!(d.unwrap().addr, "10.0.0.9:514".parse().unwrap());
    }
}
