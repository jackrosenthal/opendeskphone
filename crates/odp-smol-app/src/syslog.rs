//! Remote syslog over the board's network: the `log` backend queues each
//! record's datagram, and one task sends them.

use alloc::string::String;
use core::cell::Cell;
use core::net::{IpAddr, SocketAddr};

use embassy_futures::select::{Either, select};
use embassy_sync::blocking_mutex::Mutex;
use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use embassy_sync::channel::Channel;
use embassy_sync::signal::Signal;
use opendeskphone_config::view;
use opendeskphone_logs::Level;
use opendeskphone_logs::syslog::{Destination, Resolver, Tracker};
use opendeskphone_platform::{Net, UdpSocket};

use crate::base::{Base, Core};

/// Datagrams not sent yet, at most 1 KiB each.  A record that finds the
/// queue full is not sent, so logging never waits for the network.
static QUEUE: Channel<CriticalSectionRawMutex, String, 16> = Channel::new();
static DEST: Mutex<CriticalSectionRawMutex, Cell<Option<Destination>>> =
    Mutex::new(Cell::new(None));
static CHANGED: Signal<CriticalSectionRawMutex, ()> = Signal::new();

/// Queues a record for the server, if the settings name one and the level
/// lets the record through.
pub fn record(level: Level, target: &str, message: &str, unix_ms: u64) {
    let Some(dest) = DEST.lock(|d| d.get()) else {
        return;
    };
    if QUEUE.is_full() {
        return;
    }
    let secs = (unix_ms / 1000) as i64;
    if let Some(line) = dest.datagram(level, secs, None, target, message) {
        let _ = QUEUE.try_send(line);
    }
}

/// The settings or the device's address may have changed.
pub fn changed() {
    CHANGED.signal(());
}

struct Dns<'a, N>(&'a N);

impl<N: Net> Resolver for Dns<'_, N> {
    async fn resolve(&self, host: &str) -> Option<IpAddr> {
        self.0.resolve(host).await.ok().map(IpAddr::V4)
    }
}

/// Sends `line` to the destination now.
async fn send<U: UdpSocket>(socket: &Option<U>, line: String) {
    let to = DEST.lock(|d| d.get()).map(|d| d.addr);
    if let (Some(s), Some(SocketAddr::V4(to))) = (socket, to) {
        let _ = s.send_to(line.as_bytes(), to).await;
    }
}

pub async fn run<K: Base>(core: &'static Core<K>) {
    let mut tracker = Tracker::default();
    let mut socket = None;
    let mut check = true;
    loop {
        let target = check.then(|| view::logging(&core.store.config().config).syslog());
        let local = core
            .net_config
            .borrow()
            .as_ref()
            .map(|c| IpAddr::V4(c.address));
        if let Some(target) = target
            && tracker.stale(target.as_ref(), local)
        {
            let dest = match tracker.update(target, local, &Dns(&core.net)).await {
                Some(Destination {
                    addr: SocketAddr::V6(_),
                    ..
                }) => {
                    log::warn!("syslog: the network has no IPv6");
                    None
                }
                d => d,
            };
            // What was logged before the change goes where it was meant to.
            while let Ok(line) = QUEUE.try_receive() {
                send(&socket, line).await;
            }
            if dest.is_none() {
                socket = None;
            } else if socket.is_none() {
                socket = core
                    .net
                    .udp_bind(0)
                    .map_err(|e| log::warn!("syslog: no socket: {e:?}"))
                    .ok();
            }
            DEST.lock(|d| d.set(dest.filter(|_| socket.is_some())));
        }
        check = match select(CHANGED.wait(), QUEUE.receive()).await {
            Either::First(()) => true,
            Either::Second(line) => {
                send(&socket, line).await;
                false
            }
        };
    }
}
