//! The media pump of one line: RTP and SRTP between the DSP's legs and
//! the call slots' sockets, or T.38 between the fax data pump and the
//! peer, as the line state machine sets [`PumpCtl`].

use core::cell::{Cell, RefCell};
use core::net::{IpAddr, SocketAddr, SocketAddrV4};

use embassy_futures::join::{join, join4};
use embassy_futures::select::{Either3, select, select3};
use embassy_time::{Duration, Instant, Timer};
use opendeskphone_platform::UdpSocket;
use opendeskphone_sip_core::call::T38Redundancy;
use opendeskphone_sip_core::sdp::{COIN_DEPOSIT_EVENT, SrtpKeys, SrtpSuite};
use opendeskphone_srtp::{MasterKey, SRTP_MAX_OVERHEAD, SrtpSession, Suite};
use opendeskphone_t38 as t38;

use crate::line::{FaxRelay, LegMedia, PumpCtl};
use crate::{FaxModulation, FaxPumpEvent, Line, LineMedia};

/// The platform's sockets are IPv4 only.
fn v4(addr: SocketAddr) -> Option<SocketAddrV4> {
    match addr {
        SocketAddr::V4(a) => Some(a),
        SocketAddr::V6(a) => a
            .ip()
            .to_ipv4_mapped()
            .map(|ip| SocketAddrV4::new(ip, a.port())),
    }
}

/// Packets of the RTP streams that stopped.
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub struct RtpTotals {
    pub sent: u64,
    pub received: u64,
    pub lost: u64,
}

/// Runs the media of `line` as `ctl` sets it; never returns.  `socks` are
/// the sockets of call slots 0 and 1, bound to
/// [`rtp_port`](crate::line::rtp_port).  Each RTP stream adds its packets
/// to `totals` when it stops.
pub async fn run<M: LineMedia, U: UdpSocket>(
    media: &M,
    line: Line,
    ctl: &PumpCtl,
    socks: &[U; 2],
    totals: &Cell<RtpTotals>,
) {
    loop {
        let fax = *ctl.fax.borrow();
        if let Some(relay) = fax {
            let sock = &socks[usize::from(relay.slot.min(1))];
            select(ctl.changed.wait(), fax_relay(media, line, relay, sock)).await;
            continue;
        }
        let legs = ctl.legs.borrow().clone();
        if legs.iter().all(Option::is_none) {
            ctl.changed.wait().await;
            continue;
        }
        let srtp: [RefCell<Option<SrtpSession>>; 2] = core::array::from_fn(|k| {
            RefCell::new(
                legs[k]
                    .as_ref()
                    .and_then(|l| l.media.srtp.as_ref())
                    .map(srtp_session),
            )
        });
        let counts: [RefCell<RtpCount>; 2] = Default::default();
        let leg = |k: usize, up: bool| {
            let legs = &legs;
            let srtp = &srtp[k];
            let count = &counts[k];
            async move {
                let Some(l) = &legs[k] else {
                    return core::future::pending().await;
                };
                let sock = &socks[usize::from(l.slot.min(1))];
                if up {
                    to_net(media, line, k as u8, l, sock, srtp, count).await
                } else {
                    to_line(media, line, k as u8, l, sock, srtp, count).await
                }
            }
        };
        let run = join(
            join4(leg(0, true), leg(0, false), leg(1, true), leg(1, false)),
            send_coins(media, line),
        );
        select(ctl.changed.wait(), run).await;
        for c in &counts {
            let c = c.borrow();
            let mut t = totals.get();
            t.sent += c.sent;
            t.received += c.received;
            t.lost += c.lost();
            totals.set(t);
        }
    }
}

fn srtp_session(keys: &SrtpKeys) -> SrtpSession {
    let suite = match keys.suite {
        SrtpSuite::AesCm128HmacSha1_80 => Suite::AesCm128HmacSha1_80,
        SrtpSuite::AesCm128HmacSha1_32 => Suite::AesCm128HmacSha1_32,
    };
    SrtpSession::new(
        suite,
        &MasterKey::from_raw(&keys.tx),
        &MasterKey::from_raw(&keys.rx),
    )
}

/// A jump in sequence numbers larger than this starts a new run, as in
/// RFC 3550's MAX_DROPOUT.
const MAX_DROPOUT: u64 = 3000;

/// One RTP stream's packets while the stream runs.  The far end may
/// restart its numbering mid-call (a new SSRC, or a jump when a PBX
/// re-bridges the call); each run's loss is counted on its own.
#[derive(Default)]
struct RtpCount {
    sent: u64,
    received: u64,
    /// The SSRC of the current run.
    ssrc: u32,
    /// Packets received in the current run.
    run_received: u64,
    /// The current run's lowest and highest sequence number, extended past
    /// 16 bits as the numbers wrap.
    seq: Option<(u64, u64)>,
    /// Packets lost in earlier runs.
    earlier_lost: u64,
}

impl RtpCount {
    fn receive(&mut self, packet: &[u8]) {
        let Some(&[hi, lo]) = packet.get(2..4) else {
            return;
        };
        let seq = u64::from(u16::from_be_bytes([hi, lo]));
        let ssrc = packet
            .get(8..12)
            .map_or(0, |s| u32::from_be_bytes([s[0], s[1], s[2], s[3]]));
        self.received += 1;
        let ext = self.seq.and_then(|(low, high)| {
            // The extension of `seq` nearest the highest so far; the first
            // number starts one wrap up, so an early, older packet stays
            // above zero.
            let near = (high & !0xffff) | seq;
            let ext = if near + 0x8000 < high {
                near + 0x10000
            } else if near > high + 0x8000 {
                near - 0x10000
            } else {
                near
            };
            (ssrc == self.ssrc && ext.abs_diff(high) <= MAX_DROPOUT)
                .then_some((low.min(ext), high.max(ext)))
        });
        self.seq = Some(match ext {
            Some(range) => range,
            None => {
                self.earlier_lost = self.lost();
                self.ssrc = ssrc;
                self.run_received = 0;
                (seq + 0x10000, seq + 0x10000)
            }
        });
        self.run_received += 1;
    }

    /// Packets missing from the sequence numbers received.
    fn lost(&self) -> u64 {
        self.earlier_lost
            + self.seq.map_or(0, |(low, high)| {
                (high - low + 1).saturating_sub(self.run_received)
            })
    }
}

async fn to_net<M: LineMedia, U: UdpSocket>(
    media: &M,
    line: Line,
    leg: u8,
    l: &LegMedia,
    sock: &U,
    srtp: &RefCell<Option<SrtpSession>>,
    count: &RefCell<RtpCount>,
) {
    let mut buf = [0u8; 600];
    let room = buf.len() - SRTP_MAX_OVERHEAD;
    let to = v4(l.media.remote_rtp);
    loop {
        let mut n = media.recv_rtp_leg(line, leg, &mut buf[..room]).await;
        if !l.media.send {
            continue;
        }
        if let Some(s) = srtp.borrow_mut().as_mut() {
            match s.protect(&mut buf, n) {
                Ok(len) => n = len,
                Err(_) => continue,
            }
        }
        let Some(to) = to else { continue };
        if sock.send_to(&buf[..n], to).await.is_ok() {
            count.borrow_mut().sent += 1;
        }
    }
}

/// Sends each coin deposit tone of the line in leg 0's stream as its
/// bursts, an event a burst, and 250 ms of silence between coins
/// (US 5,907,606).
async fn send_coins<M: LineMedia>(media: &M, line: Line) {
    loop {
        let coin = media.coin_deposit(line).await;
        log::info!("line {}: coin deposit, {} cents", line.0, coin.cents());
        let (bursts, ms) = coin.bursts();
        for k in 0..bursts {
            if media
                .send_event(line, 0, COIN_DEPOSIT_EVENT, ms)
                .await
                .is_err()
            {
                log::warn!("line {}: coin deposit event failed", line.0);
            }
            let silence = if k + 1 < bursts { ms } else { 250 };
            Timer::after_millis(u64::from(ms + silence)).await;
        }
    }
}

async fn to_line<M: LineMedia, U: UdpSocket>(
    media: &M,
    line: Line,
    leg: u8,
    l: &LegMedia,
    sock: &U,
    srtp: &RefCell<Option<SrtpSession>>,
    count: &RefCell<RtpCount>,
) {
    let mut buf = [0u8; 600];
    loop {
        let Ok((mut n, from)) = sock.recv_from(&mut buf).await else {
            Timer::after_millis(20).await;
            continue;
        };
        // Only the negotiated peer's address; its port may differ behind
        // NAT.
        if IpAddr::V4(*from.ip()) != l.media.remote_rtp.ip() || !l.media.recv {
            continue;
        }
        if let Some(s) = srtp.borrow_mut().as_mut() {
            match s.unprotect(&mut buf[..n]) {
                Ok(len) => n = len,
                Err(_) => continue,
            }
        }
        count.borrow_mut().receive(&buf[..n]);
        let _ = media.send_rtp_leg(line, leg, &buf[..n]).await;
    }
}

/// T.38 between the line's fax data pump and the peer, until the line
/// state machine ends it.
async fn fax_relay<M: LineMedia, U: UdpSocket>(media: &M, line: Line, relay: FaxRelay, sock: &U) {
    let Some(fastest) = media.fax_pump() else {
        return core::future::pending().await;
    };
    let m = relay.media;
    let mut gw = t38::Gateway::new(t38::Config {
        version: m.version,
        max_bit_rate: m.max_bit_rate.min(t38_modulation(fastest).bit_rate()),
        max_datagram: usize::from(m.max_datagram),
        redundancy: match m.redundancy {
            T38Redundancy::None => 0,
            T38Redundancy::Redundancy => 3,
        },
    });
    let mut pump_buf = [0u8; 512];
    let mut net_buf = [0u8; 1500];
    loop {
        let now = Instant::now().as_millis();
        while let Some(c) = gw.command(now) {
            let done = match c {
                t38::Command::Receive {
                    primary,
                    alternative,
                    short_training,
                } => {
                    media
                        .fax_receive(
                            line,
                            fax_modulation(primary),
                            alternative.map(fax_modulation),
                            short_training,
                        )
                        .await
                }
                t38::Command::Send {
                    modulation,
                    long_training,
                } => {
                    media
                        .fax_send(line, fax_modulation(modulation), long_training)
                        .await
                }
            };
            if done.is_err() {
                log::warn!("line {}: fax pump command {c:?} failed", line.0);
                gw.on_pump(t38::PumpEvent::Error, now);
            }
        }
        while let Some(d) = gw.datagram() {
            if let Some(to) = v4(m.remote) {
                let _ = sock.send_to(&d, to).await;
            }
        }
        let wake = gw.next_command_at().map_or(
            Instant::now() + Duration::from_secs(1),
            Instant::from_millis,
        );
        let ev = select3(
            media.fax_event(line, &mut pump_buf),
            sock.recv_from(&mut net_buf),
            Timer::at(wake),
        )
        .await;
        let now = Instant::now().as_millis();
        match ev {
            Either3::First(ev) => {
                let ev = match ev {
                    FaxPumpEvent::Carrier(c) => t38::PumpEvent::Carrier(t38_modulation(c)),
                    FaxPumpEvent::Data(n) => t38::PumpEvent::Data(&pump_buf[..n]),
                    FaxPumpEvent::CarrierEnd => t38::PumpEvent::CarrierEnd,
                    FaxPumpEvent::Sent => t38::PumpEvent::Sent,
                    FaxPumpEvent::Error => t38::PumpEvent::Error,
                    FaxPumpEvent::Request(n) => {
                        let mut out = [0u8; 512];
                        let n = n.min(out.len());
                        let (k, last) = gw.modulator_data(&mut out[..n], now);
                        if media.fax_write(line, &out[..k], last).await.is_err() {
                            log::warn!("line {}: fax pump write failed", line.0);
                        }
                        continue;
                    }
                };
                gw.on_pump(ev, now);
            }
            Either3::Second(Ok((n, from))) => {
                // Only the negotiated peer's address, as for RTP.
                if IpAddr::V4(*from.ip()) == m.remote.ip() {
                    gw.on_datagram(&net_buf[..n], now);
                }
            }
            Either3::Second(Err(_)) => {
                Timer::after_millis(20).await;
            }
            Either3::Third(()) => {}
        }
    }
}

fn fax_modulation(m: t38::Modulation) -> FaxModulation {
    use t38::Modulation as M;
    match m {
        M::V21 => FaxModulation::V21,
        M::V27_2400 => FaxModulation::V27ter2400,
        M::V27_4800 => FaxModulation::V27ter4800,
        M::V29_7200 => FaxModulation::V29_7200,
        M::V29_9600 => FaxModulation::V29_9600,
        M::V17_7200 => FaxModulation::V17_7200,
        M::V17_9600 => FaxModulation::V17_9600,
        M::V17_12000 => FaxModulation::V17_12000,
        M::V17_14400 => FaxModulation::V17_14400,
    }
}

fn t38_modulation(m: FaxModulation) -> t38::Modulation {
    use t38::Modulation as M;
    match m {
        FaxModulation::V21 => M::V21,
        FaxModulation::V27ter2400 => M::V27_2400,
        FaxModulation::V27ter4800 => M::V27_4800,
        FaxModulation::V29_7200 => M::V29_7200,
        FaxModulation::V29_9600 => M::V29_9600,
        FaxModulation::V17_7200 => M::V17_7200,
        FaxModulation::V17_9600 => M::V17_9600,
        FaxModulation::V17_12000 => M::V17_12000,
        FaxModulation::V17_14400 => M::V17_14400,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Coin, MediaError};
    use alloc::vec;
    use alloc::vec::Vec;
    use core::net::SocketAddrV4;
    use embassy_futures::{block_on, yield_now};
    use embassy_sync::blocking_mutex::raw::NoopRawMutex;
    use embassy_sync::channel::Channel;
    use opendeskphone_platform::NetError;
    use opendeskphone_sip_core::call::{Media, T38Media};

    const L: Line = Line(0);
    const PEER: &str = "192.0.2.1:5000";
    const T38_PEER: &str = "192.0.2.1:4002";

    struct FakeMedia {
        /// RTP packets from the line, per leg.
        up: [Channel<NoopRawMutex, Vec<u8>, 4>; 2],
        /// RTP packets to the line, with their leg.
        down: RefCell<Vec<(u8, Vec<u8>)>>,
        fax_pump: Option<FaxModulation>,
        fax_events: Channel<NoopRawMutex, FaxPumpEvent, 4>,
        fax_receives: RefCell<Vec<FaxModulation>>,
        /// Telephone events: leg, event, and milliseconds.
        events: RefCell<Vec<(u8, u8, u16)>>,
        coins: Channel<NoopRawMutex, Coin, 4>,
    }

    impl LineMedia for FakeMedia {
        async fn start_media(&self, _: Line, _: crate::MediaConfig) -> Result<(), MediaError> {
            Ok(())
        }
        async fn stop_media(&self, _: Line) -> Result<(), MediaError> {
            Ok(())
        }
        async fn set_media_mode(&self, _: Line, _: crate::MediaMode) -> Result<(), MediaError> {
            Ok(())
        }
        async fn send_rtp(&self, line: Line, packet: &[u8]) -> Result<(), MediaError> {
            self.send_rtp_leg(line, 0, packet).await
        }
        async fn recv_rtp(&self, line: Line, buf: &mut [u8]) -> usize {
            self.recv_rtp_leg(line, 0, buf).await
        }
        fn legs(&self) -> u8 {
            2
        }
        async fn send_rtp_leg(&self, _: Line, leg: u8, packet: &[u8]) -> Result<(), MediaError> {
            self.down.borrow_mut().push((leg, packet.to_vec()));
            Ok(())
        }
        async fn recv_rtp_leg(&self, _: Line, leg: u8, buf: &mut [u8]) -> usize {
            let p = self.up[usize::from(leg)].receive().await;
            buf[..p.len()].copy_from_slice(&p);
            p.len()
        }
        async fn send_event(&self, _: Line, leg: u8, event: u8, ms: u16) -> Result<(), MediaError> {
            self.events.borrow_mut().push((leg, event, ms));
            Ok(())
        }
        async fn coin_deposit(&self, _: Line) -> Coin {
            self.coins.receive().await
        }
        fn fax_pump(&self) -> Option<FaxModulation> {
            self.fax_pump
        }
        async fn fax_receive(
            &self,
            _: Line,
            primary: FaxModulation,
            _: Option<FaxModulation>,
            _: bool,
        ) -> Result<(), MediaError> {
            self.fax_receives.borrow_mut().push(primary);
            Ok(())
        }
        async fn fax_event(&self, _: Line, _: &mut [u8]) -> FaxPumpEvent {
            self.fax_events.receive().await
        }
    }

    struct FakeSock {
        inbox: Channel<NoopRawMutex, (Vec<u8>, SocketAddrV4), 4>,
        sent: RefCell<Vec<(Vec<u8>, SocketAddrV4)>>,
    }

    fn sock() -> FakeSock {
        FakeSock {
            inbox: Channel::new(),
            sent: RefCell::default(),
        }
    }

    impl UdpSocket for FakeSock {
        async fn send_to(&self, data: &[u8], to: SocketAddrV4) -> Result<(), NetError> {
            self.sent.borrow_mut().push((data.to_vec(), to));
            Ok(())
        }
        async fn recv_from(&self, buf: &mut [u8]) -> Result<(usize, SocketAddrV4), NetError> {
            let (p, from) = self.inbox.receive().await;
            buf[..p.len()].copy_from_slice(&p);
            Ok((p.len(), from))
        }
        fn local_addr(&self) -> SocketAddrV4 {
            "0.0.0.0:16384".parse().unwrap()
        }
    }

    struct T {
        media: FakeMedia,
        ctl: PumpCtl,
        socks: [FakeSock; 2],
        totals: Cell<RtpTotals>,
    }

    impl T {
        fn new(fax_pump: Option<FaxModulation>) -> T {
            T {
                media: FakeMedia {
                    up: [Channel::new(), Channel::new()],
                    down: RefCell::default(),
                    fax_pump,
                    fax_events: Channel::new(),
                    fax_receives: RefCell::default(),
                    events: RefCell::default(),
                    coins: Channel::new(),
                },
                ctl: PumpCtl::default(),
                socks: [sock(), sock()],
                totals: Cell::default(),
            }
        }

        /// Runs the pump alongside `script`.
        fn run(&self, script: impl core::future::Future<Output = ()>) {
            let pump = run(&self.media, L, &self.ctl, &self.socks, &self.totals);
            block_on(select(pump, script));
        }

        fn set_leg(&self, k: usize, leg: Option<LegMedia>) {
            self.ctl.legs.borrow_mut()[k] = leg;
            self.ctl.changed.signal(());
        }

        fn set_fax(&self, relay: Option<FaxRelay>) {
            *self.ctl.fax.borrow_mut() = relay;
            self.ctl.changed.signal(());
        }

        fn sent(&self, slot: usize) -> Vec<(Vec<u8>, SocketAddrV4)> {
            core::mem::take(&mut self.socks[slot].sent.borrow_mut())
        }

        fn down(&self) -> Vec<(u8, Vec<u8>)> {
            core::mem::take(&mut self.media.down.borrow_mut())
        }
    }

    async fn settle() {
        for _ in 0..20 {
            yield_now().await;
        }
    }

    fn leg(slot: u8, srtp: Option<SrtpKeys>) -> LegMedia {
        LegMedia {
            slot,
            media: Media {
                remote_rtp: PEER.parse().unwrap(),
                codec: opendeskphone_sip_core::Codec::Pcmu,
                tx_pt: 0,
                rx_pt: 0,
                telephone_event_tx_pt: None,
                telephone_event_rx_pt: None,
                coin_events: false,
                ptime_ms: 20,
                annexb: false,
                ilbc_30ms: false,
                send: true,
                recv: true,
                srtp,
            },
        }
    }

    fn packet(seq: u16) -> Vec<u8> {
        let mut p = vec![0x80, 0, 0, 0, 0, 0, 0, 0, 0x12, 0x34, 0x56, 0x78];
        p[2..4].copy_from_slice(&seq.to_be_bytes());
        p.extend_from_slice(&[0xd5; 160]);
        p
    }

    fn from(addr: &str) -> SocketAddrV4 {
        addr.parse().unwrap()
    }

    #[test]
    fn rtp_between_line_and_peer() {
        let t = T::new(None);
        t.run(async {
            t.set_leg(0, Some(leg(1, None)));
            settle().await;
            t.media.up[0].send(packet(1)).await;
            settle().await;
            assert_eq!(t.sent(1), [(packet(1), from(PEER))]);

            // The peer's port may differ; another address may not.
            t.socks[1]
                .inbox
                .send((packet(7), from("192.0.2.1:6000")))
                .await;
            t.socks[1]
                .inbox
                .send((packet(9), from("192.0.2.2:5000")))
                .await;
            settle().await;
            assert_eq!(t.down(), [(0, packet(7))]);

            // Held both ways.
            let mut held = leg(1, None);
            held.media.send = false;
            held.media.recv = false;
            t.set_leg(0, Some(held));
            settle().await;
            t.media.up[0].send(packet(2)).await;
            t.socks[1].inbox.send((packet(8), from(PEER))).await;
            settle().await;
            assert_eq!(t.sent(1), []);
            assert_eq!(t.down(), []);
        });
        assert_eq!(
            t.totals.get(),
            RtpTotals {
                sent: 1,
                received: 1,
                lost: 0
            }
        );
    }

    #[test]
    fn coin_deposits_become_events() {
        let t = T::new(None);
        t.run(async {
            t.set_leg(0, Some(leg(0, None)));
            settle().await;
            t.media.coins.send(Coin::Dime).await;
            t.media.coins.send(Coin::Quarter).await;
            Timer::after_millis(1000).await;
        });
        let mut events = vec![(0, 120, 66); 2];
        events.extend([(0, 120, 33); 5]);
        assert_eq!(*t.media.events.borrow(), events);
    }

    #[test]
    fn srtp_protects_both_ways() {
        let keys = SrtpKeys {
            suite: SrtpSuite::AesCm128HmacSha1_80,
            tx: [1; 30],
            rx: [2; 30],
        };
        let mut peer = srtp_session(&SrtpKeys {
            tx: keys.rx,
            rx: keys.tx,
            ..keys.clone()
        });
        let t = T::new(None);
        t.run(async {
            t.set_leg(0, Some(leg(0, Some(keys.clone()))));
            settle().await;
            t.media.up[0].send(packet(1)).await;
            settle().await;
            let [(mut p, to)] = t.sent(0).try_into().unwrap();
            assert_eq!(to, from(PEER));
            let n = peer.unprotect(&mut p).unwrap();
            assert_eq!(p[..n], packet(1));

            let mut p = packet(5);
            let len = p.len();
            p.resize(len + SRTP_MAX_OVERHEAD, 0);
            let n = peer.protect(&mut p, len).unwrap();
            p.truncate(n);
            t.socks[0].inbox.send((p, from(PEER))).await;
            // Plain RTP fails authentication.
            t.socks[0].inbox.send((packet(6), from(PEER))).await;
            settle().await;
            assert_eq!(t.down(), [(0, packet(5))]);
        });
    }

    #[test]
    fn t38_replaces_rtp_and_back() {
        let t = T::new(Some(FaxModulation::V17_14400));
        let relay = FaxRelay {
            slot: 0,
            media: T38Media {
                remote: T38_PEER.parse().unwrap(),
                version: 0,
                max_bit_rate: 14400,
                max_datagram: 400,
                redundancy: T38Redundancy::None,
                transferred_tcf: true,
            },
        };
        t.run(async {
            t.set_leg(0, Some(leg(0, None)));
            settle().await;
            t.set_fax(Some(relay));
            settle().await;
            assert_eq!(*t.media.fax_receives.borrow(), [FaxModulation::V21]);
            t.media.up[0].send(packet(1)).await;
            t.media
                .fax_events
                .send(FaxPumpEvent::Carrier(FaxModulation::V21))
                .await;
            settle().await;
            let sent = t.sent(0);
            assert!(!sent.is_empty());
            assert!(sent.iter().all(|(_, to)| *to == from(T38_PEER)));

            t.set_fax(None);
            settle().await;
            t.media.up[0].send(packet(2)).await;
            settle().await;
            assert_eq!(
                t.sent(0),
                [(packet(1), from(PEER)), (packet(2), from(PEER))]
            );
        });
    }

    #[test]
    fn rtp_loss_across_a_wrap() {
        let mut c = RtpCount::default();
        for seq in [65533, 65535, 0, 3] {
            c.receive(&packet(seq));
        }
        // 65534, 1, and 2 are missing.
        assert_eq!((c.received, c.lost()), (4, 3));
        // A late packet fills its gap.
        c.receive(&packet(65534));
        assert_eq!(c.lost(), 2);
        // So does one older than the first.
        c.receive(&packet(65532));
        assert_eq!(c.lost(), 2);
        c.receive(&[0x80]);
        assert_eq!(c.received, 6);
    }

    #[test]
    fn rtp_loss_across_a_restart() {
        let mut c = RtpCount::default();
        for seq in [100, 102] {
            c.receive(&packet(seq));
        }
        // The far end re-bridges: the numbers jump.
        for seq in [30000, 30001, 30003] {
            c.receive(&packet(seq));
        }
        assert_eq!((c.received, c.lost()), (5, 2));
        // A new SSRC restarts the count even without a jump.
        let mut p = packet(30005);
        p[8] = 0x99;
        c.receive(&p);
        assert_eq!((c.received, c.lost()), (6, 2));
    }
}
