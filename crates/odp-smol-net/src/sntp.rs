use alloc::string::String;
use core::net::{Ipv4Addr, SocketAddr, SocketAddrV4};

use embassy_futures::select::{Either3, select3};
use embassy_time::{Duration, Timer, with_timeout};
use opendeskphone_config::view::{self, NtpServer};
use opendeskphone_platform::UdpSocket as _;
use sntpc::{NtpContext, NtpTimestampGenerator, NtpUdpSocket};

use crate::Core;
use crate::clock;
use crate::socket::UdpSocket;

const NTP_PORT: u16 = 123;
const RETRY_MIN: Duration = Duration::from_secs(10);
const RETRY_MAX: Duration = Duration::from_secs(600);

/// The time server and schedule the SNTP client follows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Sntp {
    /// A host name or an address.
    pub server: String,
    /// Asks DHCP's NTP server, when DHCP names one, instead of `server`.
    pub prefer_dhcp: bool,
    pub resync: Duration,
}

/// Synchronizes the wall clock at each new configuration, at each new
/// [`Sntp`] setting, and every `resync`.
pub(crate) async fn run(core: &'static Core) -> ! {
    let mut seen = 0;
    let mut config = core.config_changed(&mut seen).await;
    let mut retry = RETRY_MIN;
    loop {
        core.sntp_changed.reset();
        let sntp = core.sntp.borrow().clone();
        let wait = match &sntp {
            None => None,
            Some(s) => Some(match sync(core, s, config.ntp).await {
                Ok(()) => {
                    retry = RETRY_MIN;
                    s.resync
                }
                Err(()) => {
                    let wait = retry;
                    retry = (retry * 2).min(RETRY_MAX);
                    wait
                }
            }),
        };
        let timer = async {
            match wait {
                Some(w) => Timer::after(w).await,
                None => core::future::pending().await,
            }
        };
        let mut next = seen;
        if let Either3::Second(c) = select3(
            timer,
            core.config_changed(&mut next),
            core.sntp_changed.wait(),
        )
        .await
        {
            config = c;
        }
        seen = next;
    }
}

async fn sync(core: &'static Core, sntp: &Sntp, dhcp: Option<Ipv4Addr>) -> Result<(), ()> {
    let server = match view::ntp_server(sntp.prefer_dhcp, dhcp, Some(&sntp.server)) {
        NtpServer::Dhcp(a) => a,
        NtpServer::Host(h) => core.resolve(h).await.map_err(|_| ())?,
    };
    let socket = Socket(UdpSocket::bind(core, 0).map_err(|_| ())?);
    let addr = SocketAddr::V4(SocketAddrV4::new(server, NTP_PORT));
    let r = with_timeout(
        Duration::from_secs(5),
        sntpc::get_time(addr, &socket, NtpContext::new(Clock::default())),
    )
    .await
    .map_err(|_| ())?
    .map_err(|e| log::warn!("net: SNTP from {server}: {e:?}"))?;
    let fraction_us = (u64::from(r.seconds_fraction) * 1_000_000) >> 32;
    clock::set_unix_time(r.seconds * 1_000_000 + fraction_us + r.roundtrip / 2);
    log::info!("net: SNTP time {} from {server}", r.seconds);
    Ok(())
}

struct Socket(UdpSocket);

impl NtpUdpSocket for Socket {
    async fn send_to(&self, buf: &[u8], addr: SocketAddr) -> sntpc::Result<usize> {
        let SocketAddr::V4(addr) = addr else {
            return Err(sntpc::Error::Network);
        };
        self.0
            .send_to(buf, addr)
            .await
            .map_err(|_| sntpc::Error::Network)?;
        Ok(buf.len())
    }

    async fn recv_from(&self, buf: &mut [u8]) -> sntpc::Result<(usize, SocketAddr)> {
        let (n, from) = self
            .0
            .recv_from(buf)
            .await
            .map_err(|_| sntpc::Error::Network)?;
        Ok((n, SocketAddr::V4(from)))
    }
}

#[derive(Clone, Copy, Default)]
struct Clock(u64);

impl NtpTimestampGenerator for Clock {
    fn init(&mut self) {
        // Before the first sync, any monotonic base gives the right round
        // trip.
        self.0 = clock::unix_micros().unwrap_or_else(|| embassy_time::Instant::now().as_micros());
    }

    fn timestamp_sec(&self) -> u64 {
        self.0 / 1_000_000
    }

    fn timestamp_subsec_micros(&self) -> u32 {
        (self.0 % 1_000_000) as u32
    }
}
