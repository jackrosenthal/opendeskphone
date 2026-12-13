//! IPv4 link-local addresses (RFC 3927): claim an address in
//! `169.254.0.0/16` with ARP, and defend it.
//!
//! Like [`crate::dhcp4`], the claimer only talks ARP: it reports the
//! address through an event channel, and the caller adds and removes it.

use std::future::pending;
use std::net::Ipv4Addr;
use std::time::Duration;

use sha2::{Digest, Sha256};
use tokio::sync::mpsc;
use tokio::time::{Instant, sleep, sleep_until, timeout_at};

use crate::dhcp4::{arp_conflicts, arp_request, jitter_ms, seed_xid};
use crate::packet::{ETH_P_ARP, PacketSocket};
use crate::sys::{self, MacAddr};

pub const PREFIX_LEN: u8 = 16;

// RFC 3927 section 9.
const PROBE_WAIT: Duration = Duration::from_secs(1);
const PROBE_NUM: u32 = 3;
const PROBE_MIN: Duration = Duration::from_secs(1);
const PROBE_MAX: Duration = Duration::from_secs(2);
const ANNOUNCE_WAIT: Duration = Duration::from_secs(2);
const ANNOUNCE_NUM: u32 = 2;
const ANNOUNCE_INTERVAL: Duration = Duration::from_secs(2);
const MAX_CONFLICTS: u32 = 10;
const RATE_LIMIT_INTERVAL: Duration = Duration::from_secs(60);
const DEFEND_INTERVAL: Duration = Duration::from_secs(10);

/// The `n`th address to try, from 169.254.1.0 to 169.254.254.255.  The
/// sequence depends only on `mac`, so the first address is the same on
/// every boot.
pub fn candidate(mac: MacAddr, n: u32) -> Ipv4Addr {
    let h = Sha256::new()
        .chain_update(mac.0)
        .chain_update(n.to_be_bytes())
        .finalize();
    let offset = u32::from_be_bytes([h[0], h[1], h[2], h[3]]) % (254 * 256);
    Ipv4Addr::from(u32::from(Ipv4Addr::new(169, 254, 1, 0)) + offset)
}

/// Whether ARP packet `p` shows another host using `ip`, or, while
/// `probing`, probing for `ip` too.
fn conflict(p: &[u8], mac: MacAddr, ip: Ipv4Addr, probing: bool) -> bool {
    arp_conflicts(p, mac, ip)
        || (probing
            && p.len() >= 28
            && p[0..8] == [0, 1, 8, 0, 6, 4, 0, 1]
            && p[8..14] != mac.0
            && p[14..18] == [0; 4]
            && p[24..28] == ip.octets())
}

/// Conflicts so far, for the rate limit.
#[derive(Default)]
struct Attempts {
    conflicts: u32,
    last_start: Option<Instant>,
}

impl Attempts {
    /// When to start probing the next address: after `jitter`, or, past
    /// `MAX_CONFLICTS` conflicts, `RATE_LIMIT_INTERVAL` after the last start.
    fn next_start(&self, now: Instant, jitter: Duration) -> Instant {
        match self.last_start {
            Some(t) if self.conflicts >= MAX_CONFLICTS => (t + RATE_LIMIT_INTERVAL).max(now),
            _ => now + jitter,
        }
    }
}

/// Whether to defend the address against a conflict at `now`, rather than
/// give it up: not when the last defense was under `DEFEND_INTERVAL` ago.
fn defend(last: &mut Option<Instant>, now: Instant) -> bool {
    if last.is_some_and(|t| now.duration_since(t) < DEFEND_INTERVAL) {
        return false;
    }
    *last = Some(now);
    true
}

/// What the claimer reports.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Event {
    /// No other host answered for the address: add it.
    Claimed(Ipv4Addr),
    /// Another host uses the address too: remove it.  The claimer goes on
    /// to the next address.
    Lost(Ipv4Addr),
}

/// Handle to a running claimer task, which stops when dropped.
pub struct Claimer {
    pub events: mpsc::Receiver<Event>,
    task: tokio::task::JoinHandle<()>,
}

impl Claimer {
    /// Start claiming an address on `ifname`, whose hardware address is
    /// `mac`.  Must be called inside a tokio runtime.
    pub fn spawn(ifname: String, mac: MacAddr) -> Self {
        let (tx, events) = mpsc::channel(4);
        let task = tokio::spawn(
            Machine {
                ifname,
                mac,
                events: tx,
                attempts: Attempts::default(),
                seed: seed_xid(),
            }
            .run(),
        );
        Self { events, task }
    }
}

impl Drop for Claimer {
    fn drop(&mut self) {
        self.task.abort();
    }
}

struct Machine {
    ifname: String,
    mac: MacAddr,
    events: mpsc::Sender<Event>,
    attempts: Attempts,
    seed: u32,
}

impl Machine {
    /// A uniformly random time from `min` to `max`.
    fn random(&mut self, min: Duration, max: Duration) -> Duration {
        self.seed = self.seed.wrapping_add(1);
        min + Duration::from_millis(jitter_ms(self.seed, (max - min).as_millis() as u64 + 1))
    }

    async fn socket(&self) -> PacketSocket {
        loop {
            match sys::if_index(&self.ifname).map(|i| PacketSocket::new(i, ETH_P_ARP)) {
                Some(Ok(s)) => return s,
                Some(Err(e)) => log::warn!("ipv4ll: cannot open {}: {e}", self.ifname),
                None => log::warn!("ipv4ll: {} is gone", self.ifname),
            }
            sleep(Duration::from_secs(2)).await;
        }
    }

    async fn run(mut self) {
        for n in 0.. {
            let addr = candidate(self.mac, n);
            let jitter = self.random(Duration::ZERO, PROBE_WAIT);
            let start = self.attempts.next_start(Instant::now(), jitter);
            sleep_until(start).await;
            self.attempts.last_start = Some(start);
            let sock = self.socket().await;
            if !self.probe(&sock, addr).await {
                log::info!("ipv4ll: {addr} is in use on {}", self.ifname);
                self.attempts.conflicts += 1;
                continue;
            }
            if self.events.send(Event::Claimed(addr)).await.is_err() {
                return;
            }
            self.hold(&sock, addr).await;
            self.attempts.conflicts += 1;
            if self.events.send(Event::Lost(addr)).await.is_err() {
                return;
            }
        }
    }

    /// Probe for `addr`.  True when no other host answered.
    async fn probe(&mut self, sock: &PacketSocket, addr: Ipv4Addr) -> bool {
        let probe = arp_request(self.mac, Ipv4Addr::UNSPECIFIED, addr);
        let mut buf = [0u8; 128];
        for i in 0..PROBE_NUM {
            if let Err(e) = sock.send(MacAddr::BROADCAST, &probe).await {
                log::debug!("ipv4ll: send on {} failed: {e}", self.ifname);
            }
            let wait = if i + 1 < PROBE_NUM {
                self.random(PROBE_MIN, PROBE_MAX)
            } else {
                ANNOUNCE_WAIT
            };
            let deadline = Instant::now() + wait;
            loop {
                match timeout_at(deadline, sock.recv(&mut buf)).await {
                    Err(_) => break,
                    Ok(Err(e)) => {
                        log::debug!("ipv4ll: receive on {} failed: {e}", self.ifname);
                        sleep_until(deadline).await;
                        break;
                    }
                    Ok(Ok((n, _))) => {
                        if conflict(&buf[..n], self.mac, addr, true) {
                            return false;
                        }
                    }
                }
            }
        }
        true
    }

    /// Announce `addr`, and defend it until another host insists on it.
    async fn hold(&mut self, sock: &PacketSocket, addr: Ipv4Addr) {
        let announcement = arp_request(self.mac, addr, addr);
        let mut announced = 0;
        let mut next = Instant::now();
        let mut defended = None;
        let mut buf = [0u8; 128];
        loop {
            let due = (announced < ANNOUNCE_NUM).then_some(next);
            let announce = async move {
                match due {
                    Some(t) => sleep_until(t).await,
                    None => pending().await,
                }
            };
            tokio::select! {
                _ = announce => {
                    if let Err(e) = sock.send(MacAddr::BROADCAST, &announcement).await {
                        log::debug!("ipv4ll: send on {} failed: {e}", self.ifname);
                    }
                    announced += 1;
                    next = Instant::now() + ANNOUNCE_INTERVAL;
                }
                r = sock.recv(&mut buf) => match r {
                    Err(e) => {
                        log::debug!("ipv4ll: receive on {} failed: {e}", self.ifname);
                        sleep(Duration::from_secs(1)).await;
                    }
                    Ok((n, _)) if conflict(&buf[..n], self.mac, addr, false) => {
                        if !defend(&mut defended, Instant::now()) {
                            log::warn!("ipv4ll: another host on {} insists on {addr}", self.ifname);
                            return;
                        }
                        log::info!("ipv4ll: defending {addr} on {}", self.ifname);
                        let _ = sock.send(MacAddr::BROADCAST, &announcement).await;
                    }
                    Ok(_) => {}
                },
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn candidates_follow_the_mac() {
        let a = MacAddr([0, 0x0f, 0xd3, 1, 2, 3]);
        let b = MacAddr([0, 0x0f, 0xd3, 1, 2, 4]);
        assert_eq!(candidate(a, 0), candidate(a, 0));
        assert_ne!(candidate(a, 0), candidate(b, 0));
        assert_ne!(candidate(a, 0), candidate(a, 1));
        for n in 0..1000 {
            let o = candidate(a, n).octets();
            assert_eq!(&o[..2], &[169, 254]);
            assert!((1..=254).contains(&o[2]));
        }
    }

    #[test]
    fn conflicts() {
        let me = MacAddr([2, 0, 0, 0, 0, 1]);
        let other = [2, 0, 0, 0, 0, 9];
        let ip = Ipv4Addr::new(169, 254, 7, 7);
        // Another host's probe for the address.
        let mut probe = vec![0, 1, 8, 0, 6, 4, 0, 1];
        probe.extend_from_slice(&other);
        probe.extend_from_slice(&[0; 10]);
        probe.extend_from_slice(&ip.octets());
        assert!(conflict(&probe, me, ip, true));
        assert!(!conflict(&probe, me, ip, false));
        // A probe from this host, as a bridge may hand it back.
        let own = arp_request(me, Ipv4Addr::UNSPECIFIED, ip);
        assert!(!conflict(&own, me, ip, true));
        // Another host announcing the address conflicts at any time.
        let mut announcement = probe.clone();
        announcement[14..18].copy_from_slice(&ip.octets());
        assert!(conflict(&announcement, me, ip, false));
    }

    #[test]
    fn rate_limit() {
        let now = Instant::now();
        let jitter = Duration::from_millis(300);
        let mut a = Attempts {
            conflicts: MAX_CONFLICTS - 1,
            last_start: Some(now),
        };
        assert_eq!(a.next_start(now, jitter), now + jitter);
        a.conflicts += 1;
        assert_eq!(
            a.next_start(now + Duration::from_secs(5), jitter),
            now + RATE_LIMIT_INTERVAL
        );
        let late = now + RATE_LIMIT_INTERVAL * 2;
        assert_eq!(a.next_start(late, jitter), late);
    }

    #[test]
    fn defense() {
        let now = Instant::now();
        let mut last = None;
        assert!(defend(&mut last, now));
        assert!(!defend(&mut last, now + DEFEND_INTERVAL / 2));
        assert!(defend(&mut last, now + DEFEND_INTERVAL));
    }
}
