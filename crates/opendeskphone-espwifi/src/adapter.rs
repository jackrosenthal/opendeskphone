//! The adapter's side of the link, for any firmware: no I/O and no clock.
//! The caller gives it each frame the port received and the time since it
//! started, sends what [`Link::poll`] returns, and chooses the data frame
//! to send next, so that it decides which channel goes first.
//!
//! The phone's port is also its bootloader's console.  After any reset, the
//! phone's boot2 reads the port for a moment and takes a `u` as an order to
//! wait for a download, after which it resets again.  So the adapter stays
//! silent while the phone starts up: from the bootloader's first words
//! ([`BootWatch`]), or from the line errors its text makes at a session's
//! rate ([`Link::line_error`]), until boot2 says it skips the download or
//! [`BOOT_QUIET`] passes.

use core::time::Duration;

use crate::{
    AdapterHello, BAUD_TIMEOUT, Channel, Credits, Frame, HEARTBEAT_INTERVAL, INITIAL_BAUD, Message,
    SESSION_TIMEOUT, ToAdapter, ToHost, channel, encode,
};

/// How long the adapter stays silent after the phone's bootloader speaks,
/// unless boot2 says sooner that it skips the download.
pub const BOOT_QUIET: Duration = Duration::from_secs(8);

/// How long the adapter listens after it starts before it announces itself,
/// in case the phone is starting up too.
pub const FIRST_LISTEN: Duration = Duration::from_secs(1);

/// Line errors in a session within [`LINE_ERROR_WINDOW`] that mean the phone
/// restarted: its bootloader speaks at [`crate::INITIAL_BAUD`].
const LINE_ERRORS: u8 = 3;
const LINE_ERROR_WINDOW: Duration = Duration::from_millis(100);

/// What the phone's bootloader said.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Boot {
    /// The phone is starting up: stay silent.
    Starting,
    /// boot2 no longer reads the port.
    PastPrompt,
}

/// Finds the phone's bootloader in the bytes the port received.
#[derive(Default)]
pub struct BootWatch {
    tail: [u8; Self::LONGEST],
    len: usize,
}

impl BootWatch {
    const STARTING: [&[u8]; 3] = [b"BRCM boot1", b"NAND boot2", b"Press 'u'"];
    const PAST: &[u8] = b"Skipping download mode";
    const LONGEST: usize = Self::PAST.len();

    /// The last of the bootloader's words that end in `bytes`.
    pub fn feed(&mut self, bytes: &[u8]) -> Option<Boot> {
        let mut found = None;
        for &b in bytes {
            if self.len == self.tail.len() {
                self.tail.copy_within(1.., 0);
                self.len -= 1;
            }
            self.tail[self.len] = b;
            self.len += 1;
            let seen = &self.tail[..self.len];
            if seen.ends_with(Self::PAST) {
                found = Some(Boot::PastPrompt);
            } else if Self::STARTING.iter().any(|w| seen.ends_with(w)) {
                found = Some(Boot::Starting);
            }
        }
        found
    }
}

/// What a received frame means to the caller.
#[derive(Debug, PartialEq, Eq)]
pub enum Received<'a> {
    Nothing,
    /// A session started, new or over an old one: drop what was queued for
    /// the host, and leave the network.  `capabilities` is what the host
    /// uses.
    Started {
        capabilities: u32,
    },
    /// A frame of [`channel::WIFI`], which holds a credit until
    /// [`Link::release`].
    Wifi(ToAdapter<'a>),
    /// A frame of [`channel::ETHERNET`], which holds a credit until
    /// [`Link::release`].
    Ethernet(&'a [u8]),
    /// A frame of [`channel::UPDATE`], which holds a credit until
    /// [`Link::release`].
    Update(ToAdapter<'a>),
}

#[derive(Debug, PartialEq, Eq)]
pub enum Action {
    /// Write this many bytes of the output buffer.
    Send(usize),
    /// Write them, wait until the port has sent them, change to the rate,
    /// and call [`Link::switched`].
    SendAndSwitch(usize, u32),
    /// Change to the rate, and call [`Link::switched`]: back from a rate
    /// that failed, or to [`INITIAL_BAUD`] after a session.
    Switch(u32),
    /// The session ended: drop what was queued for the host, and leave the
    /// network.
    Ended,
    /// Send a data frame if one waits and [`Link::can_send`] allows it;
    /// otherwise wait until a frame is queued or received, or this time.
    Idle(Duration),
}

pub struct Link {
    hello: AdapterHello,
    slots: [u16; 3],
    session: bool,
    channels: [Channel; 3],
    last_rx: Duration,
    last_tx: Duration,
    next_announce: Duration,
    baud: u32,
    /// After a rate change: the rate to return to, and when.
    probation: Option<(u32, Duration)>,
    /// A rate change to acknowledge.
    ack: Option<u32>,
    ignored: u32,
    overruns: u32,
    /// No hello before this.
    quiet_until: Duration,
    /// The session ended for a reason [`Link::poll`] has yet to report.
    ended: bool,
    /// Line errors in the current window, and when it started.
    line_errors: (u8, Duration),
}

impl Link {
    /// The slots are the frames of [`channel::WIFI`], [`channel::ETHERNET`],
    /// and [`channel::UPDATE`] the caller can hold before releasing them.
    /// An adapter that takes no updates gives the last none.
    pub fn new(
        hello: AdapterHello,
        wifi_slots: u16,
        ethernet_slots: u16,
        update_slots: u16,
    ) -> Self {
        let slots = [wifi_slots, ethernet_slots, update_slots];
        Self {
            hello,
            slots,
            session: false,
            channels: [
                Channel::new(channel::WIFI, slots[0]),
                Channel::new(channel::ETHERNET, slots[1]),
                Channel::new(channel::UPDATE, slots[2]),
            ],
            last_rx: Duration::ZERO,
            last_tx: Duration::ZERO,
            next_announce: Duration::ZERO,
            baud: INITIAL_BAUD,
            probation: None,
            ack: None,
            ignored: 0,
            overruns: 0,
            quiet_until: FIRST_LISTEN,
            ended: false,
            line_errors: (0, Duration::ZERO),
        }
    }

    /// The phone's bootloader spoke ([`BootWatch`]).
    pub fn boot(&mut self, boot: Boot, now: Duration) {
        match boot {
            Boot::Starting => self.restarted(now),
            Boot::PastPrompt => self.quiet_until = now,
        }
    }

    /// The port reported a framing error or a glitch.  At a session's rate,
    /// a few close together are the phone's bootloader.
    pub fn line_error(&mut self, now: Duration) {
        if !self.session || self.baud == INITIAL_BAUD || self.probation.is_some() {
            return;
        }
        let (n, since) = self.line_errors;
        self.line_errors = if now < since + LINE_ERROR_WINDOW {
            (n + 1, since)
        } else {
            (1, now)
        };
        if self.line_errors.0 >= LINE_ERRORS {
            self.restarted(now);
        }
    }

    fn restarted(&mut self, now: Duration) {
        if self.session {
            self.session = false;
            self.probation = None;
            self.ack = None;
            self.ended = true;
        }
        self.quiet_until = now + BOOT_QUIET;
    }

    pub fn session(&self) -> bool {
        self.session
    }

    pub fn baud(&self) -> u32 {
        self.baud
    }

    /// Frames of a channel or kind this side does not know.
    pub fn ignored(&self) -> u32 {
        self.ignored
    }

    /// Frames beyond the credits given.
    pub fn overruns(&self) -> u32 {
        self.overruns
    }

    fn channel_mut(&mut self, id: u8) -> Option<&mut Channel> {
        self.channels.iter_mut().find(|c| c.id == id)
    }

    fn start(&mut self) {
        self.session = true;
        for (c, &slots) in self.channels.iter_mut().zip(&self.slots) {
            *c = Channel::new(c.id, slots);
            // Advertise the credits at once.
            c.advertised = c.rx.limit().wrapping_sub(slots);
        }
        self.probation = None;
        self.ack = None;
    }

    pub fn on_frame<'a>(&mut self, f: &Frame<'a>, now: Duration) -> Received<'a> {
        let msg = match f.to_adapter() {
            Ok(m) => m,
            Err(_) => {
                self.ignored += 1;
                // A known channel's frame of an unknown kind still had a
                // number and a slot.
                if self.session
                    && let Some(c) = self.channel_mut(f.channel)
                    && c.rx.on_frame(f.seq)
                {
                    c.rx.release();
                }
                return Received::Nothing;
            }
        };
        if let ToAdapter::Hello { capabilities } = msg {
            self.start();
            self.last_rx = now;
            return Received::Started { capabilities };
        }
        if !self.session {
            return Received::Nothing;
        }
        self.last_rx = now;
        self.probation = None;
        match msg {
            ToAdapter::Credit(credits) => {
                for e in credits.iter() {
                    if let Some(c) = self.channel_mut(e.channel) {
                        c.on_credit(e);
                    }
                }
                Received::Nothing
            }
            ToAdapter::SetBaud(b) => {
                let max = self.hello.max_baud;
                self.ack = Some(if max != 0 && (9600..=max).contains(&b) {
                    b
                } else {
                    0
                });
                Received::Nothing
            }
            m => {
                let Some(c) = self.channel_mut(f.channel) else {
                    return Received::Nothing;
                };
                c.tx.on_limit(f.limit);
                if !c.rx.on_frame(f.seq) {
                    self.overruns += 1;
                    return Received::Nothing;
                }
                match m {
                    ToAdapter::Ethernet(e) => Received::Ethernet(e),
                    m if f.channel == channel::UPDATE => Received::Update(m),
                    m => Received::Wifi(m),
                }
            }
        }
    }

    /// A frame from [`Link::on_frame`] was handled, or dropped.
    pub fn release(&mut self, channel: u8) {
        if let Some(c) = self.channel_mut(channel) {
            c.rx.release();
        }
    }

    /// Whether a frame of the channel may be sent now.
    pub fn can_send(&self, channel: u8) -> bool {
        self.session
            && self
                .channels
                .iter()
                .any(|c| c.id == channel && c.tx.can_send())
    }

    /// Encode a frame.  A data frame takes a credit, so check
    /// [`Link::can_send`] first.
    pub fn encode(&mut self, msg: &ToHost<'_>, now: Duration, out: &mut [u8]) -> usize {
        self.last_tx = now;
        let Some(c) = self.channel_mut(msg.channel()) else {
            return encode(msg, 0, 0, out);
        };
        let seq = c.tx.take();
        let limit = c.rx.limit();
        c.advertised = limit;
        encode(msg, seq, limit, out)
    }

    fn credits(&mut self, now: Duration, out: &mut [u8]) -> usize {
        let credits = Credits::new(&self.channels.map(|c| c.credit()));
        for c in &mut self.channels {
            c.advertised = c.rx.limit();
        }
        self.encode(&ToHost::Credit(credits), now, out)
    }

    /// What to do next: hellos, credits, rate changes, and the session's
    /// end.  Data frames are the caller's, when this returns
    /// [`Action::Idle`].
    pub fn poll(&mut self, now: Duration, out: &mut [u8]) -> Action {
        if core::mem::take(&mut self.ended) {
            return Action::Ended;
        }
        if self.session && now >= self.last_rx + SESSION_TIMEOUT {
            self.session = false;
            self.probation = None;
            self.ack = None;
            self.next_announce = now;
            return Action::Ended;
        }
        if !self.session {
            if self.baud != INITIAL_BAUD {
                return Action::Switch(INITIAL_BAUD);
            }
            let next = self.next_announce.max(self.quiet_until);
            if now < next {
                return Action::Idle(next);
            }
            self.next_announce = now + crate::ANNOUNCE_INTERVAL;
            return Action::Send(self.encode(&ToHost::Hello(self.hello), now, out));
        }
        if let Some((old, at)) = self.probation
            && now >= at
        {
            self.probation = None;
            self.last_rx = now;
            return Action::Switch(old);
        }
        if let Some(b) = self.ack.take() {
            let n = self.encode(&ToHost::BaudAck(b), now, out);
            return if b != 0 && b != self.baud {
                Action::SendAndSwitch(n, b)
            } else {
                Action::Send(n)
            };
        }
        let heartbeat = self.last_tx + HEARTBEAT_INTERVAL;
        if now >= heartbeat || self.channels.iter().any(|c| c.credit_due()) {
            return Action::Send(self.credits(now, out));
        }
        let mut wake = heartbeat.min(self.last_rx + SESSION_TIMEOUT);
        if let Some((_, at)) = self.probation {
            wake = wake.min(at);
        }
        Action::Idle(wake)
    }

    /// The port changed to `baud`.  With `probation`, a frame must arrive
    /// within [`BAUD_TIMEOUT`], or [`Link::poll`] changes back.
    pub fn switched(&mut self, baud: u32, now: Duration, probation: bool) {
        let old = core::mem::replace(&mut self.baud, baud);
        self.probation = probation.then_some((old, now + BAUD_TIMEOUT));
    }
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use crate::{
        Credit, Decoder, MAX_ENCODED, MAX_FRAME, Security, Status, capability, tests::wire,
    };
    use std::vec::Vec;

    const HELLO: AdapterHello = AdapterHello {
        version: 1,
        capabilities: capability::WIFI,
        mac: [2, 0, 0, 0, 0, 1],
        max_baud: 3_000_000,
        boot_id: 9,
        build: None,
    };

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    /// The frames the link sent, as the host reads them.
    fn read(out: &[u8], n: usize) -> Vec<(u8, u16, u16, ToHost<'static>)> {
        let mut d = Decoder::<MAX_FRAME>::new();
        let mut got = Vec::new();
        for &b in &out[..n] {
            if let Some(Ok(f)) = d.feed(b) {
                let payload: &'static [u8] = std::vec::Vec::leak(f.payload.to_vec());
                let f = Frame { payload, ..f };
                got.push((f.channel, f.seq, f.limit, f.to_host().unwrap()));
            }
        }
        got
    }

    /// Feed the link one frame from the host.
    fn give<'a>(
        link: &mut Link,
        bytes: &[u8],
        now: Duration,
        buf: &'a mut Vec<u8>,
    ) -> Received<'a> {
        let mut d = Decoder::<MAX_FRAME>::new();
        for &b in bytes {
            if let Some(Ok(f)) = d.feed(b) {
                *buf = f.payload.to_vec();
                let f = Frame { payload: buf, ..f };
                return link.on_frame(&f, now);
            }
        }
        panic!("no frame");
    }

    fn started(link: &mut Link, now: Duration) {
        let mut b = Vec::new();
        let r = give(
            link,
            &wire(
                &ToAdapter::Hello {
                    capabilities: capability::WIFI,
                },
                0,
                0,
            ),
            now,
            &mut b,
        );
        assert_eq!(
            r,
            Received::Started {
                capabilities: capability::WIFI
            }
        );
    }

    fn host_credits(wifi: u16, ethernet: u16) -> Vec<u8> {
        wire(
            &ToAdapter::Credit(Credits::new(&[
                Credit {
                    channel: channel::WIFI,
                    next: 0,
                    limit: wifi,
                },
                Credit {
                    channel: channel::ETHERNET,
                    next: 0,
                    limit: ethernet,
                },
            ])),
            0,
            0,
        )
    }

    /// A link past its first listen.
    fn listened() -> Link {
        let mut link = Link::new(HELLO, 2, 4, 1);
        assert_eq!(
            link.poll(ms(0), &mut [0u8; MAX_ENCODED]),
            Action::Idle(FIRST_LISTEN)
        );
        link
    }

    #[test]
    fn announces_until_answered() {
        let mut link = listened();
        let mut out = [0u8; MAX_ENCODED];
        let t = FIRST_LISTEN;
        let Action::Send(n) = link.poll(t, &mut out) else {
            panic!()
        };
        assert_eq!(crate::find_hello(&out[..n]), Some(HELLO));
        assert_eq!(link.poll(t + ms(100), &mut out), Action::Idle(t + ms(250)));
        assert!(matches!(link.poll(t + ms(250), &mut out), Action::Send(_)));
        // Nothing but a hello starts a session.
        let mut b = Vec::new();
        assert_eq!(
            give(&mut link, &host_credits(4, 4), t + ms(260), &mut b),
            Received::Nothing
        );
        assert!(!link.session());
        started(&mut link, t + ms(300));
        // The first frame of the session gives the host its credits.
        let Action::Send(n) = link.poll(t + ms(300), &mut out) else {
            panic!()
        };
        let ToHost::Credit(c) = read(&out, n)[0].3 else {
            panic!()
        };
        let limits: Vec<_> = c.iter().map(|e| (e.channel, e.limit)).collect();
        assert_eq!(
            limits,
            [
                (channel::WIFI, 2),
                (channel::ETHERNET, 4),
                (channel::UPDATE, 1)
            ]
        );
    }

    #[test]
    fn the_phones_bootloader_keeps_the_adapter_silent() {
        let mut watch = BootWatch::default();
        assert_eq!(watch.feed(b"\r\nBRCM bo"), None);
        assert_eq!(watch.feed(b"ot1.UNKNOWN\r\n"), Some(Boot::Starting));
        let mut link = listened();
        let mut out = [0u8; MAX_ENCODED];
        let t = FIRST_LISTEN;
        link.boot(Boot::Starting, t);
        assert_eq!(link.poll(t, &mut out), Action::Idle(t + BOOT_QUIET));
        // boot2 skips the download: the adapter may speak.
        assert_eq!(
            watch.feed(b"menu[    ]....\nSkipping download mode\n"),
            Some(Boot::PastPrompt)
        );
        link.boot(Boot::PastPrompt, t + ms(2000));
        assert!(matches!(link.poll(t + ms(2000), &mut out), Action::Send(_)));
    }

    #[test]
    fn line_errors_in_a_session_end_it_quietly() {
        let mut link = listened();
        let mut out = [0u8; MAX_ENCODED];
        started(&mut link, ms(1000));
        let mut b = Vec::new();
        give(
            &mut link,
            &wire(&ToAdapter::SetBaud(3_000_000), 0, 0),
            ms(1000),
            &mut b,
        );
        assert!(matches!(
            link.poll(ms(1000), &mut out),
            Action::SendAndSwitch(_, 3_000_000)
        ));
        link.switched(3_000_000, ms(1000), true);
        give(&mut link, &host_credits(1, 1), ms(1010), &mut b);
        // Errors far apart are noise.
        link.line_error(ms(1100));
        link.line_error(ms(1300));
        link.line_error(ms(1500));
        assert!(link.session());
        // Close together, they are the phone's bootloader.
        link.line_error(ms(2000));
        link.line_error(ms(2001));
        link.line_error(ms(2002));
        assert!(!link.session());
        assert_eq!(link.poll(ms(2002), &mut out), Action::Ended);
        assert_eq!(link.poll(ms(2002), &mut out), Action::Switch(INITIAL_BAUD));
        link.switched(INITIAL_BAUD, ms(2003), false);
        assert_eq!(
            link.poll(ms(2003), &mut out),
            Action::Idle(ms(2002) + BOOT_QUIET)
        );
    }

    #[test]
    fn silence_ends_the_session_at_the_first_rate() {
        let mut link = Link::new(HELLO, 2, 4, 1);
        let mut out = [0u8; MAX_ENCODED];
        started(&mut link, ms(0));
        let mut b = Vec::new();
        give(
            &mut link,
            &wire(&ToAdapter::SetBaud(3_000_000), 0, 0),
            ms(10),
            &mut b,
        );
        let Action::SendAndSwitch(n, 3_000_000) = link.poll(ms(10), &mut out) else {
            panic!()
        };
        assert_eq!(read(&out, n)[0].3, ToHost::BaudAck(3_000_000));
        link.switched(3_000_000, ms(11), true);
        // A frame at the new rate ends the probation.
        give(&mut link, &host_credits(1, 1), ms(20), &mut b);
        assert!(matches!(link.poll(ms(1100), &mut out), Action::Send(_)));
        assert_eq!(link.poll(ms(1520), &mut out), Action::Ended);
        assert_eq!(link.poll(ms(1520), &mut out), Action::Switch(INITIAL_BAUD));
        link.switched(INITIAL_BAUD, ms(1521), false);
        assert!(matches!(
            link.poll(FIRST_LISTEN.max(ms(1521)), &mut out),
            Action::Send(_)
        ));
    }

    #[test]
    fn a_rate_that_fails_is_left() {
        let mut link = Link::new(HELLO, 2, 4, 1);
        let mut out = [0u8; MAX_ENCODED];
        started(&mut link, ms(0));
        let mut b = Vec::new();
        give(
            &mut link,
            &wire(&ToAdapter::SetBaud(3_000_000), 0, 0),
            ms(10),
            &mut b,
        );
        assert!(matches!(
            link.poll(ms(10), &mut out),
            Action::SendAndSwitch(_, 3_000_000)
        ));
        link.switched(3_000_000, ms(10), true);
        assert!(matches!(
            link.poll(ms(500), &mut out),
            Action::Send(_) | Action::Idle(_)
        ));
        assert_eq!(link.poll(ms(1010), &mut out), Action::Switch(INITIAL_BAUD));
        // A rate the port cannot take is refused.
        give(
            &mut link,
            &wire(&ToAdapter::SetBaud(9_000_000), 0, 0),
            ms(1020),
            &mut b,
        );
        let Action::Send(n) = link.poll(ms(1020), &mut out) else {
            panic!()
        };
        assert_eq!(read(&out, n)[0].3, ToHost::BaudAck(0));
    }

    #[test]
    fn channels_keep_their_own_credits() {
        let mut link = Link::new(HELLO, 2, 2, 1);
        let mut out = [0u8; MAX_ENCODED];
        started(&mut link, ms(0));
        let mut b = Vec::new();
        give(&mut link, &host_credits(1, 1), ms(0), &mut b);
        assert!(link.can_send(channel::WIFI) && link.can_send(channel::ETHERNET));
        link.encode(&ToHost::Ethernet(&[0; 20]), ms(1), &mut out);
        assert!(!link.can_send(channel::ETHERNET));
        assert!(link.can_send(channel::WIFI));
        let n = link.encode(&ToHost::Status(Status::default()), ms(1), &mut out);
        assert_eq!(read(&out, n)[0].0, channel::WIFI);
        // The host's frames of each channel take that channel's slots.
        let eth = |seq| wire(&ToAdapter::Ethernet(&[1; 14]), seq, 5);
        assert!(matches!(
            give(&mut link, &eth(0), ms(2), &mut b),
            Received::Ethernet(_)
        ));
        assert!(matches!(
            give(&mut link, &eth(1), ms(2), &mut b),
            Received::Ethernet(_)
        ));
        assert_eq!(give(&mut link, &eth(2), ms(2), &mut b), Received::Nothing);
        assert_eq!(link.overruns(), 1);
        let scan = wire(&ToAdapter::Scan { id: 1, ssid: b"" }, 0, 5);
        assert!(matches!(
            give(&mut link, &scan, ms(2), &mut b),
            Received::Wifi(ToAdapter::Scan { id: 1, .. })
        ));
        // The Ethernet frame's limit gave that channel more credit.
        assert!(link.can_send(channel::ETHERNET));
        link.release(channel::ETHERNET);
        link.release(channel::ETHERNET);
        let Action::Send(n) = link.poll(ms(3), &mut out) else {
            panic!()
        };
        assert!(matches!(read(&out, n)[0].3, ToHost::Credit(_)));
    }

    #[test]
    fn update_frames_hold_the_update_slot() {
        let mut link = Link::new(HELLO, 2, 2, 1);
        started(&mut link, ms(0));
        let mut b = Vec::new();
        let begin = ToAdapter::UpdateBegin {
            size: 2048,
            sha256: [7; 32],
        };
        assert_eq!(
            give(&mut link, &wire(&begin, 0, 5), ms(1), &mut b),
            Received::Update(begin)
        );
        // The one slot is held: the next frame is beyond the credit.
        let data = wire(
            &ToAdapter::UpdateData {
                offset: 0,
                data: &[1; 16],
            },
            1,
            5,
        );
        assert_eq!(give(&mut link, &data, ms(2), &mut b), Received::Nothing);
        assert_eq!(link.overruns(), 1);
        link.release(channel::UPDATE);
        let data = wire(
            &ToAdapter::UpdateData {
                offset: 0,
                data: &[1; 16],
            },
            2,
            5,
        );
        assert!(matches!(
            give(&mut link, &data, ms(3), &mut b),
            Received::Update(ToAdapter::UpdateData { offset: 0, .. })
        ));
        // The adapter's answer goes out on the update channel, with the
        // host's credit.
        assert!(link.can_send(channel::UPDATE));
        let mut out = [0u8; MAX_ENCODED];
        let st = ToHost::UpdateStatus(crate::UpdateStatus {
            state: crate::UpdateState::Receiving,
            received: 16,
        });
        let n = link.encode(&st, ms(4), &mut out);
        assert_eq!(read(&out, n)[0].0, channel::UPDATE);
    }

    #[test]
    fn unknown_frames_are_counted_and_ignored() {
        let mut link = Link::new(HELLO, 2, 2, 1);
        started(&mut link, ms(0));
        // A frame of the HCI channel, one of an unknown kind, and one of an
        // unknown channel.
        for (channel, kind) in [(channel::HCI, 1), (channel::WIFI, 0x7f), (0x55, 0)] {
            let f = Frame {
                channel,
                kind,
                seq: 0,
                limit: 0,
                payload: &[1, 2, 3],
            };
            assert_eq!(link.on_frame(&f, ms(1)), Received::Nothing);
        }
        assert_eq!(link.ignored(), 3);
        assert!(link.session());
        // Join still works afterwards.
        let join = crate::Join {
            id: 2,
            ssid: b"n",
            security: Security::Open,
            passphrase: b"",
            hidden: false,
            bssid: None,
            freq_mhz: 0,
        };
        let mut b = Vec::new();
        let r = give(
            &mut link,
            &wire(&ToAdapter::Join(join), 1, 0),
            ms(2),
            &mut b,
        );
        assert!(matches!(r, Received::Wifi(ToAdapter::Join(_))));
    }
}
