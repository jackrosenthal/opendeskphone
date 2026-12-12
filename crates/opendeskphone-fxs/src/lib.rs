//! FXS line telephony: the call control of an analog telephone line
//! ([`line`](mod@line)) over the [`Fxs`] driver interface of a board's line
//! interface hardware, the [`LineMedia`] that FXS and FXO ports share, the
//! line's media [`pump`], and the [`lifeline`] relay's policy.

#![no_std]
// The line logic and the drivers run inside one firmware on a
// single-threaded executor, so the futures of `Fxs` need no `Send`.
#![allow(async_fn_in_trait)]

extern crate alloc;

pub use opendeskphone_tones::{Tone, ToneSet};

pub mod clock;
pub mod lifeline;
pub mod line;
pub mod pump;
#[cfg(feature = "config")]
pub mod settings;

/// An FXS port, numbered from 0 to `Fxs::lines() - 1`.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub struct Line(pub u8);

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Codec {
    Pcmu,
    Pcma,
    /// G.723.1 at 6.3 kbit/s; decoders also take 5.3 kbit/s frames.
    G723,
    G726_16,
    G726_24,
    G726_32,
    G726_40,
    G729,
    /// G.729 with Annex B: VAD, DTX, and comfort noise.
    G729B,
    /// iLBC with 20 ms frames (15.2 kbit/s).
    Ilbc20,
    /// iLBC with 30 ms frames (13.33 kbit/s).
    Ilbc30,
}

#[derive(Clone, Copy, Debug)]
pub struct CallerId<'a> {
    pub number: &'a str,
    pub name: &'a str,
    /// Month, day, hour, and minute in local time.
    pub time: Option<(u8, u8, u8, u8)>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum MediaMode {
    Voice,
    Fax,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum FaxSignal {
    Ced,
    Cng,
    V21Preamble,
}

/// A modulation of a fax data pump.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub enum FaxModulation {
    /// V.21 channel 2, 300 bit/s: T.30 control.
    V21,
    V27ter2400,
    V27ter4800,
    V29_7200,
    V29_9600,
    V17_7200,
    V17_9600,
    V17_12000,
    V17_14400,
}

/// What a fax data pump reports.  Data bytes carry the first bit on the
/// line in the least significant bit.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum FaxPumpEvent {
    /// The demodulator trained on, or found, this carrier.
    Carrier(FaxModulation),
    /// This many demodulated bytes are in the buffer.
    Data(usize),
    /// The carrier ended; the demodulator stopped.
    CarrierEnd,
    /// The modulator takes up to this many more bytes.
    Request(usize),
    /// The modulator sent its last byte and stopped.
    Sent,
    /// An underrun or overrun stopped the pump.
    Error,
}

/// A coin that a coin telephone's deposit tone stands for: bursts of
/// 1700 Hz and 2200 Hz together, one 66 ms burst for a nickel, two 66 ms
/// bursts 66 ms apart for a dime, and five 33 ms bursts 33 ms apart for a
/// quarter.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Coin {
    Nickel,
    Dime,
    Quarter,
}

impl Coin {
    pub fn cents(self) -> u8 {
        match self {
            Coin::Nickel => 5,
            Coin::Dime => 10,
            Coin::Quarter => 25,
        }
    }

    /// The bursts of the deposit tone, and the length of each and of the
    /// gaps between them in ms.
    pub fn bursts(self) -> (u8, u16) {
        match self {
            Coin::Nickel => (1, 66),
            Coin::Dime => (2, 66),
            Coin::Quarter => (5, 33),
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct MediaConfig {
    pub codec: Codec,
    pub payload_type: u8,
    pub telephone_event_pt: Option<u8>,
    /// Detect coin deposit tones on the line, for
    /// [`LineMedia::coin_deposit`].
    pub coin_events: bool,
    pub ptime_ms: u8,
    pub ssrc: u32,
    pub mode: MediaMode,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum FxsEvent {
    OffHook(Line),
    OnHook(Line),
    Flash(Line),
    /// 0-9, 10 = '*', 11 = '#', 12-15 = A-D.
    Digit(Line, u8),
    Fault(Line),
    Fax(Line, FaxSignal),
}

impl FxsEvent {
    pub fn line(&self) -> Line {
        match *self {
            FxsEvent::OffHook(l)
            | FxsEvent::OnHook(l)
            | FxsEvent::Flash(l)
            | FxsEvent::Digit(l, _)
            | FxsEvent::Fault(l)
            | FxsEvent::Fax(l, _) => l,
        }
    }
}

#[derive(Debug)]
pub struct FxsError;

#[derive(Debug)]
pub struct MediaError;

impl From<FxsError> for MediaError {
    fn from(_: FxsError) -> MediaError {
        MediaError
    }
}

/// The media of a board's lines, FXS or FXO: RTP to and from the DSP, and
/// the fax data pump.  All methods take `&self`; implementations
/// synchronize inside.
pub trait LineMedia {
    async fn start_media(&self, line: Line, cfg: MediaConfig) -> Result<(), MediaError>;
    async fn stop_media(&self, line: Line) -> Result<(), MediaError>;
    async fn set_media_mode(&self, line: Line, mode: MediaMode) -> Result<(), MediaError>;
    /// One whole RTP packet toward the line.
    async fn send_rtp(&self, line: Line, packet: &[u8]) -> Result<(), MediaError>;
    /// One whole RTP packet from the line; returns the length.
    async fn recv_rtp(&self, line: Line, buf: &mut [u8]) -> usize;

    /// The media legs a line can run at once, mixed with the line and
    /// each other (three-way calling); 1 when the board cannot mix.
    /// Leg 0 is the media of `start_media`.
    fn legs(&self) -> u8 {
        1
    }
    async fn start_leg(&self, line: Line, leg: u8, cfg: MediaConfig) -> Result<(), MediaError> {
        match leg {
            0 => self.start_media(line, cfg).await,
            _ => Err(MediaError),
        }
    }
    async fn stop_leg(&self, line: Line, leg: u8) -> Result<(), MediaError> {
        match leg {
            0 => self.stop_media(line).await,
            _ => Err(MediaError),
        }
    }
    async fn send_rtp_leg(&self, line: Line, leg: u8, packet: &[u8]) -> Result<(), MediaError> {
        match leg {
            0 => self.send_rtp(line, packet).await,
            _ => Err(MediaError),
        }
    }
    /// Never resolves for a leg the board does not have.
    async fn recv_rtp_leg(&self, line: Line, leg: u8, buf: &mut [u8]) -> usize {
        match leg {
            0 => self.recv_rtp(line, buf).await,
            _ => core::future::pending().await,
        }
    }

    /// Starts RFC 4733 event `event` for `ms` in the stream of `leg`, with
    /// the stream's telephone-event payload type.
    async fn send_event(
        &self,
        _line: Line,
        _leg: u8,
        _event: u8,
        _ms: u16,
    ) -> Result<(), MediaError> {
        Err(MediaError)
    }

    /// The next coin deposit tone on the line's signal, while leg 0's
    /// media detects them; never resolves without a detector.
    async fn coin_deposit(&self, _line: Line) -> Coin {
        core::future::pending().await
    }

    /// The fastest modulation of the line's fax data pump, which T.38
    /// relays through; `None` without a pump.
    fn fax_pump(&self) -> Option<FaxModulation> {
        None
    }
    /// Starts the pump's demodulator on a line whose media stopped: one
    /// carrier of `primary`, or of `alternative`, then
    /// [`FaxPumpEvent::CarrierEnd`].  With `short_training`, V.17 trains
    /// short from the equalizer of the last V.17 carrier.
    async fn fax_receive(
        &self,
        _line: Line,
        _primary: FaxModulation,
        _alternative: Option<FaxModulation>,
        _short_training: bool,
    ) -> Result<(), MediaError> {
        Err(MediaError)
    }
    /// Starts the pump's modulator on a line whose media stopped; it asks
    /// for its bytes with [`FaxPumpEvent::Request`].
    async fn fax_send(
        &self,
        _line: Line,
        _modulation: FaxModulation,
        _long_training: bool,
    ) -> Result<(), MediaError> {
        Err(MediaError)
    }
    /// Bytes for the modulator, at most the count of the last request;
    /// `last` ends the signal.
    async fn fax_write(&self, _line: Line, _data: &[u8], _last: bool) -> Result<(), MediaError> {
        Err(MediaError)
    }
    /// The pump's next event; never resolves without a pump.
    async fn fax_event(&self, _line: Line, _buf: &mut [u8]) -> FaxPumpEvent {
        core::future::pending().await
    }
    async fn fax_stop(&self, _line: Line) -> Result<(), MediaError> {
        Ok(())
    }
}

/// The relay that hands an FXS port to the PSTN line;
/// [`lifeline::Policy`] decides when.
pub trait Lifeline {
    fn set(&self, connected: bool);
}

/// The board's FXS lines.  All methods take `&self`; implementations
/// synchronize inside.
pub trait Fxs: LineMedia {
    /// The number of lines; the board fixes it.
    fn lines(&self) -> u8;
    async fn next_event(&self) -> FxsEvent;
    fn off_hook(&self, line: Line) -> bool;
    async fn set_tone(&self, line: Line, tone: Option<Tone>) -> Result<(), FxsError>;
    /// The set of the tones that [`Fxs::set_tone`] starts from now on.
    fn set_tone_set(&self, _set: ToneSet) {}
    /// Starts or stops the ring cadence, with caller ID between the first
    /// and second ring; ring trip arrives as `OffHook`.
    async fn set_ringing(
        &self,
        line: Line,
        on: bool,
        caller_id: Option<CallerId<'_>>,
    ) -> Result<(), FxsError>;
    /// [`Tone::CallWaiting`] with off-hook (type II) caller ID after the
    /// first burst.  [`Fxs::set_tone`] ends the alert.
    async fn send_caller_id(&self, line: Line, caller_id: CallerId<'_>) -> Result<(), FxsError>;
    /// Plays 8 kHz µ-law samples to the telephone, outside any call; returns
    /// when done.
    async fn play(&self, line: Line, ulaw: &[u8]) -> Result<(), FxsError>;
    fn set_led(&self, line: Line, on: bool);
}

/// Whether the DSP runs `codec`.
pub fn runs(codec: opendeskphone_sip_core::Codec) -> bool {
    dsp_codec(codec, false, false).is_some()
}

/// The DSP codec of agreed SIP media, if the DSP has one.
pub(crate) fn media_codec(m: &opendeskphone_sip_core::call::Media) -> Option<Codec> {
    dsp_codec(m.codec, m.annexb, m.ilbc_30ms)
}

fn dsp_codec(codec: opendeskphone_sip_core::Codec, annexb: bool, ilbc_30ms: bool) -> Option<Codec> {
    use opendeskphone_sip_core::Codec as Sip;
    match codec {
        Sip::Pcmu => Some(Codec::Pcmu),
        Sip::Pcma => Some(Codec::Pcma),
        Sip::G723 => Some(Codec::G723),
        Sip::G726_16 => Some(Codec::G726_16),
        Sip::G726_24 => Some(Codec::G726_24),
        Sip::G726_32 => Some(Codec::G726_32),
        Sip::G726_40 => Some(Codec::G726_40),
        Sip::G729 if annexb => Some(Codec::G729B),
        Sip::G729 => Some(Codec::G729),
        Sip::Ilbc if ilbc_30ms => Some(Codec::Ilbc30),
        Sip::Ilbc => Some(Codec::Ilbc20),
        _ => None,
    }
}
