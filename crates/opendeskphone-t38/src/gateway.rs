//! The gateway: one fax modem data pump (half duplex: a demodulator or a
//! modulator at a time) on one side, T.38 over UDPTL on the other.

use alloc::collections::VecDeque;
use alloc::vec;
use alloc::vec::Vec;

use crate::hdlc::{self, Frame};
use crate::ifp::{self, Field, FieldType, Ifp, Indicator, Modulation};
use crate::t30::{Session, Side};
use crate::udptl;

/// Copies of an indicator or a signal end: the packets the far end must
/// not miss when no later packet carries them.
const CONTROL_COPIES: usize = 3;
/// HDLC flags before the first V.21 frame (T.30 5.3.1: 1 s ± 15 %).
const PREAMBLE_FLAGS: usize = 32;
/// The modulator ends a signal whose end never came after this long
/// without IFP packets.
const TX_IDLE_MS: u64 = 4000;
/// The most octets of ones at the end of non-ECM data that the gateway
/// takes for the turn-off of the line's modem.
const TURN_OFF: usize = 64;
/// Silence between two signals toward the line (T.30 5.3.2.4: 75 ± 20 ms
/// before TCF and image data).
const GAP_MS: u64 = 75;

/// The session parameters of the SDP exchange.
#[derive(Clone, Copy, Debug)]
pub struct Config {
    /// `T38FaxVersion`.
    pub version: u8,
    /// `T38MaxBitRate`, at most the fastest modulation of the pump.
    pub max_bit_rate: u32,
    /// The peer's `T38FaxMaxDatagram`.
    pub max_datagram: usize,
    /// Earlier IFP packets in each datagram (`t38UDPRedundancy`); 0 for
    /// `t38UDPNoEC`.
    pub redundancy: usize,
}

/// What the gateway asks of the pump.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Command {
    /// Demodulate `primary`, or `alternative` if it comes instead.  The
    /// pump reports one carrier and its end, then waits for the next
    /// command.  With `short_training`, V.17 trains short from the
    /// equalizer of the last V.17 carrier.
    Receive {
        primary: Modulation,
        alternative: Option<Modulation>,
        short_training: bool,
    },
    /// Modulate, with the bytes of [`Gateway::modulator_data`], until the
    /// last of them is out ([`PumpEvent::Sent`]).
    Send {
        modulation: Modulation,
        long_training: bool,
    },
}

/// What the pump reports.  Bytes go first bit on the line in the least
/// significant bit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PumpEvent<'a> {
    /// The demodulator trained on, or found, this modulation.
    Carrier(Modulation),
    Data(&'a [u8]),
    CarrierEnd,
    /// The modulator sent its last byte.
    Sent,
    /// An underrun or overrun stopped the pump.
    Error,
}

struct Rx {
    primary: Modulation,
    carrier: Option<Modulation>,
    /// HDLC frames, or else non-ECM data.
    hdlc: Option<hdlc::Decoder>,
    /// Octets of ones at the end of the non-ECM data so far, held back:
    /// at the carrier's end they are the modem's turn-off, not data.
    ones: usize,
}

/// One signal toward the line.
struct Tx {
    modulation: Modulation,
    indicator: Indicator,
    hdlc: bool,
    enc: hdlc::Encoder,
    raw: VecDeque<u8>,
    /// The frame that hdlc-data fields build.
    frame: Vec<u8>,
    damaged: bool,
    frames: usize,
    ended: bool,
    /// The closing flag is in the stream.
    closed: bool,
    last_ifp: u64,
}

impl Tx {
    fn ready(&self) -> usize {
        if self.hdlc {
            self.enc.len()
        } else {
            self.raw.len()
        }
    }

    fn pop(&mut self) -> Option<u8> {
        if self.hdlc {
            self.enc.pop()
        } else {
            self.raw.pop_front()
        }
    }

    fn field(&mut self, f: &Field<'_>, session: &mut Session, now: u64) {
        if self.ended {
            return;
        }
        self.last_ifp = now;
        let data = reversed(f.data);
        let (good, sig_end) = match f.kind {
            FieldType::HdlcData => {
                self.hdlc = true;
                self.frame.extend_from_slice(&data);
                return;
            }
            FieldType::T4NonEcmData | FieldType::T4NonEcmSigEnd => {
                self.hdlc = false;
                self.raw.extend(data);
                self.ended = f.kind == FieldType::T4NonEcmSigEnd;
                return;
            }
            FieldType::HdlcSigEnd => {
                self.ended = true;
                return;
            }
            FieldType::HdlcFcsOk => (true, false),
            FieldType::HdlcFcsBad => (false, false),
            FieldType::HdlcFcsOkSigEnd => (true, true),
            FieldType::HdlcFcsBadSigEnd => (false, true),
        };
        let mut frame = core::mem::take(&mut self.frame);
        let damaged = core::mem::replace(&mut self.damaged, false);
        if good && !damaged && !frame.is_empty() {
            session.frame(Side::Network, &mut frame);
            if self.frames == 0 && self.modulation == Modulation::V21 {
                while self.enc.flags < PREAMBLE_FLAGS {
                    self.enc.flag();
                }
            }
            self.enc.frame(&frame);
            self.frames += 1;
        }
        self.ended = sig_end;
    }
}

enum Mode {
    Rx(Rx),
    /// The signal on the pump first, the newest last.
    Tx(VecDeque<Tx>),
}

pub struct Gateway {
    cfg: Config,
    session: Session,
    mode: Mode,
    encoder: udptl::Encoder,
    decoder: udptl::Decoder,
    commands: VecDeque<Command>,
    /// The next signal toward the line, and when it may start.
    next_send: Option<(Command, u64)>,
    datagrams: VecDeque<Vec<u8>>,
    /// The largest field of T.30 data we send.
    chunk: usize,
}

/// The demodulated `bytes` that go on as T.38 data, given `ones` octets of
/// ones held back before them; the ones at the end of `bytes` join the
/// held ones, up to [`TURN_OFF`].
fn held_ones(ones: &mut usize, bytes: &[u8]) -> Vec<u8> {
    let trailing = bytes.iter().rev().take_while(|&&b| b == 0xFF).count();
    let mut data = Vec::new();
    if trailing < bytes.len() {
        data.resize(*ones, 0xFF);
        data.extend(
            bytes[..bytes.len() - trailing]
                .iter()
                .map(|b| b.reverse_bits()),
        );
        *ones = trailing;
    } else {
        *ones += trailing;
    }
    if *ones > TURN_OFF {
        data.resize(data.len() + *ones - TURN_OFF, 0xFF);
        *ones = TURN_OFF;
    }
    data
}

fn reversed(data: &[u8]) -> Vec<u8> {
    data.iter().map(|b| b.reverse_bits()).collect()
}

impl Gateway {
    /// Starts with the pump listening for V.21.
    pub fn new(cfg: Config) -> Gateway {
        let mut g = Gateway {
            cfg,
            session: Session::new(cfg.max_bit_rate),
            mode: Mode::Rx(Rx {
                primary: Modulation::V21,
                carrier: None,
                hdlc: None,
                ones: 0,
            }),
            encoder: udptl::Encoder::new(cfg.redundancy, cfg.max_datagram),
            decoder: udptl::Decoder::default(),
            commands: VecDeque::new(),
            next_send: None,
            datagrams: VecDeque::new(),
            // IFP, UDPTL, and field headers take up to 12 octets.
            chunk: cfg.max_datagram.saturating_sub(12).max(16),
        };
        g.listen();
        g
    }

    /// The next command for the pump.  A signal toward the line that
    /// follows another waits for silence between them: the caller asks
    /// again after [`Gateway::next_command_at`].
    pub fn command(&mut self, now: u64) -> Option<Command> {
        if let Some(c) = self.commands.pop_front() {
            return Some(c);
        }
        let (_, at) = self.next_send?;
        if now < at {
            return None;
        }
        self.next_send.take().map(|(c, _)| c)
    }

    /// When a command waits for its time.
    pub fn next_command_at(&self) -> Option<u64> {
        self.next_send.map(|(_, at)| at)
    }

    /// The next UDPTL datagram to send.
    pub fn datagram(&mut self) -> Option<Vec<u8>> {
        self.datagrams.pop_front()
    }

    /// The pump listens for the fast modulation the line's fax machine
    /// chose, and for V.21.
    fn listen(&mut self) {
        let (primary, alternative) = match self.session.line_fast {
            Some(m) => (m, Some(Modulation::V21)),
            None => (Modulation::V21, None),
        };
        self.mode = Mode::Rx(Rx {
            primary,
            carrier: None,
            hdlc: None,
            ones: 0,
        });
        self.commands.push_back(Command::Receive {
            primary,
            alternative,
            short_training: primary.is_v17() && self.session.short_train,
        });
    }

    fn send(&mut self, ifp: &Ifp<'_>, copies: usize) {
        let d = self.encoder.encode(&ifp::encode(ifp, self.cfg.version));
        for _ in 1..copies {
            self.datagrams.push_back(d.clone());
        }
        self.datagrams.push_back(d);
    }

    fn send_data(&mut self, m: Modulation, kind: FieldType, data: &[u8], copies: usize) {
        self.send(&Ifp::Data(m, vec![Field { kind, data }]), copies);
    }

    pub fn on_pump(&mut self, ev: PumpEvent<'_>, now: u64) {
        match ev {
            PumpEvent::Carrier(m) => self.carrier(m),
            PumpEvent::Data(bytes) => self.demodulated(bytes),
            PumpEvent::CarrierEnd => {
                self.carrier_end();
                self.listen();
            }
            PumpEvent::Sent => self.sent(now),
            PumpEvent::Error => {
                log::warn!("t38: the fax pump stopped with an error");
                match self.mode {
                    Mode::Rx(_) => {
                        self.carrier_end();
                        self.listen();
                    }
                    Mode::Tx(_) => self.sent(now),
                }
            }
        }
    }

    fn carrier(&mut self, m: Modulation) {
        let Mode::Rx(rx) = &mut self.mode else {
            return;
        };
        if rx.carrier.is_some() {
            return;
        }
        rx.carrier = Some(m);
        let hdlc = m == Modulation::V21 || self.session.image && self.session.ecm;
        rx.hdlc = hdlc.then(hdlc::Decoder::default);
        let long = m.is_v17() && !self.session.short_train;
        self.send(&Ifp::Indicator(m.indicator(long)), CONTROL_COPIES);
    }

    fn demodulated(&mut self, bytes: &[u8]) {
        let m = match &self.mode {
            Mode::Rx(rx) => rx.carrier.unwrap_or(rx.primary),
            Mode::Tx(_) => return,
        };
        self.carrier(m);
        let Mode::Rx(rx) = &mut self.mode else {
            return;
        };
        let Some(dec) = rx.hdlc.as_mut() else {
            let data = held_ones(&mut rx.ones, bytes);
            for piece in data.chunks(self.chunk) {
                self.send_data(m, FieldType::T4NonEcmData, piece, 1);
            }
            return;
        };
        let mut frames = Vec::new();
        dec.put(bytes, &mut frames);
        for f in frames {
            match f {
                Frame::Good(mut frame) => {
                    self.session.frame(Side::Line, &mut frame);
                    self.send_frame(m, &frame);
                }
                Frame::Bad => log::debug!("t38: a frame from the line with a bad FCS"),
            }
        }
    }

    fn send_frame(&mut self, m: Modulation, frame: &[u8]) {
        let data = reversed(frame);
        let mut pieces = data.chunks(self.chunk).peekable();
        while let Some(piece) = pieces.next() {
            let mut fields = vec![Field {
                kind: FieldType::HdlcData,
                data: piece,
            }];
            if pieces.peek().is_none() {
                fields.push(Field {
                    kind: FieldType::HdlcFcsOk,
                    data: &[],
                });
            }
            self.send(&Ifp::Data(m, fields), 1);
        }
    }

    fn carrier_end(&mut self) {
        let Mode::Rx(rx) = &mut self.mode else {
            return;
        };
        let Some(m) = rx.carrier.take() else {
            return;
        };
        if rx.ones > 0 {
            log::debug!("t38: {} octets of turn-off from the line dropped", rx.ones);
        }
        let kind = if rx.hdlc.is_some() {
            FieldType::HdlcSigEnd
        } else {
            FieldType::T4NonEcmSigEnd
        };
        self.send_data(m, kind, &[], CONTROL_COPIES);
    }

    /// The signal on the modulator is out: the next one starts, or the
    /// pump listens again.
    fn sent(&mut self, now: u64) {
        let Mode::Tx(q) = &mut self.mode else {
            return;
        };
        q.pop_front();
        match q.front() {
            Some(next) => {
                let c = Command::Send {
                    modulation: next.modulation,
                    long_training: next.indicator.modulation().is_some_and(|(_, l)| l),
                };
                self.next_send = Some((c, now + GAP_MS));
            }
            None => self.listen(),
        }
    }

    /// One datagram from the peer.
    pub fn on_datagram(&mut self, datagram: &[u8], now: u64) {
        let Ok(d) = udptl::parse(datagram) else {
            log::debug!("t38: a malformed datagram");
            return;
        };
        let got = self.decoder.receive(&d);
        if got.lost > 0 {
            log::debug!("t38: {} IFP packets lost", got.lost);
            if let Mode::Tx(q) = &mut self.mode
                && let Some(tx) = q.back_mut()
            {
                tx.damaged = true;
            }
        }
        for (_, packet) in got.packets {
            match ifp::decode(packet, self.cfg.version) {
                Ok(ifp) => self.on_ifp(ifp, now),
                Err(e) => log::debug!("t38: IFP packet {e:?}"),
            }
        }
    }

    fn newest(&self) -> Option<&Tx> {
        match &self.mode {
            Mode::Tx(q) => q.back(),
            Mode::Rx(_) => None,
        }
    }

    fn on_ifp(&mut self, ifp: Ifp<'_>, now: u64) {
        match ifp {
            Ifp::Indicator(i) => {
                let Some((m, long)) = i.modulation() else {
                    return;
                };
                if self
                    .newest()
                    .is_some_and(|tx| tx.indicator == i && !tx.ended)
                {
                    return;
                }
                self.start_tx(m, long, now);
            }
            Ifp::Data(m, fields) => {
                if self.newest().is_none_or(|tx| tx.modulation != m) {
                    // The indicator was lost.
                    self.start_tx(m, !self.session.short_train, now);
                }
                if let Mode::Tx(q) = &mut self.mode
                    && let Some(tx) = q.back_mut()
                {
                    for f in &fields {
                        tx.field(f, &mut self.session, now);
                    }
                }
            }
        }
    }

    /// Queues a signal toward the line behind the one the modulator sends,
    /// which ends with the data it has.
    fn start_tx(&mut self, m: Modulation, long: bool, now: u64) {
        if let Mode::Rx(rx) = &self.mode
            && rx.carrier.is_some()
        {
            log::debug!("t38: the peer starts {m:?} over a carrier from the line");
            self.carrier_end();
        }
        let long = long && m.is_v17();
        let tx = Tx {
            modulation: m,
            indicator: m.indicator(long),
            hdlc: m == Modulation::V21 || self.session.image && self.session.ecm,
            enc: hdlc::Encoder::default(),
            raw: VecDeque::new(),
            frame: Vec::new(),
            damaged: false,
            frames: 0,
            ended: false,
            closed: false,
            last_ifp: now,
        };
        match &mut self.mode {
            Mode::Tx(q) => {
                if let Some(prev) = q.back_mut() {
                    prev.ended = true;
                }
                q.push_back(tx);
            }
            Mode::Rx(_) => {
                self.mode = Mode::Tx(VecDeque::from([tx]));
                self.commands.push_back(Command::Send {
                    modulation: m,
                    long_training: long,
                });
            }
        }
    }

    /// Fills the modulator's request for up to `buf.len()` bytes: the
    /// count, and whether they end the signal.
    pub fn modulator_data(&mut self, buf: &mut [u8], now: u64) -> (usize, bool) {
        let Mode::Tx(q) = &mut self.mode else {
            buf[0] = 0;
            return (1.min(buf.len()), true);
        };
        let Some(tx) = q.front_mut() else {
            return (0, true);
        };
        if !tx.ended && now.saturating_sub(tx.last_ifp) > TX_IDLE_MS {
            log::info!("t38: no end of the {:?} signal came", tx.modulation);
            tx.ended = true;
        }
        if tx.ready() == 0 && !tx.ended {
            // Idle: flags between frames, and fill bits in non-ECM data.
            for _ in 0..buf.len() {
                if tx.hdlc {
                    tx.enc.flag();
                } else {
                    tx.raw.push_back(0);
                }
            }
        }
        if tx.ended && tx.hdlc && !tx.closed {
            tx.enc.flag();
            tx.enc.finish();
            tx.closed = true;
        }
        let mut n = 0;
        while n < buf.len() {
            let Some(b) = tx.pop() else { break };
            buf[n] = b;
            n += 1;
        }
        let last = tx.ended && tx.ready() == 0;
        if n == 0 {
            buf[0] = if tx.hdlc { hdlc::FLAG } else { 0 };
            n = 1;
        }
        (n, last)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn turn_off_ones_held_back() {
        let mut ones = 0;
        assert_eq!(held_ones(&mut ones, &[0x01, 0xFF, 0xFF]), [0x80]);
        assert_eq!(ones, 2);
        assert_eq!(held_ones(&mut ones, &[0xFF]), []);
        assert_eq!(ones, 3);
        // Data after the ones: they were data too.
        assert_eq!(
            held_ones(&mut ones, &[0x02, 0xFF]),
            [0xFF, 0xFF, 0xFF, 0x40]
        );
        assert_eq!(ones, 1);
        assert_eq!(held_ones(&mut ones, &[0xFF; TURN_OFF + 1]), [0xFF; 2]);
        assert_eq!(ones, TURN_OFF);
    }
}
