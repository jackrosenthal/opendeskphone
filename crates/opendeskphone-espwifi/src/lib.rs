//! The serial link between an Open Desk Phone (the host) and its ESP32
//! adapter.
//!
//! Each frame is COBS-encoded between two zero bytes.  Decoded, a frame is a
//! channel, a kind, a sequence number, a credit limit (both little-endian
//! `u16`), the payload, and a CRC-32 (ISO-HDLC, little-endian) of
//! everything before it.  [`encode`] makes a frame and [`Decoder`] finds
//! frames in a byte stream.
//!
//! The [`channel::LINK`] channel carries the link's own frames: hellos,
//! rate changes, and credits, which may always be sent.  Every other
//! channel has credits of its own ([`TxWindow`], [`RxWindow`]), so a busy
//! channel cannot use up another's.  A frame's sequence number and limit
//! are its channel's; a [`Credits`] frame carries those of every channel.
//! Each side ignores, and counts, a frame of a channel or kind it does not
//! know.
//!
//! The adapter announces itself with a hello at [`INITIAL_BAUD`] every
//! [`ANNOUNCE_INTERVAL`] while it has no session.  The hello carries what
//! the adapter offers ([`capability`]).  The host stays silent until it sees
//! a hello ([`find_hello`]), and answers with its own hello to start the
//! session.  In a session, each side sends a frame at least every
//! [`HEARTBEAT_INTERVAL`] and ends the session after [`SESSION_TIMEOUT`]
//! without a valid frame; the adapter then returns to [`INITIAL_BAUD`] and
//! announces again.  [`adapter::Link`] is the adapter's side of all this.
//!
//! The hello also names the adapter's firmware ([`Build`]), so that the host
//! can replace the firmware over [`channel::UPDATE`]
//! ([`ToAdapter::UpdateBegin`]).

#![no_std]

pub mod adapter;

use cobs::{CobsEncoder, DecodeResult, DecoderState};
use core::time::Duration;
use crc::{CRC_32_ISO_HDLC, Crc};

pub const VERSION: u8 = 1;

/// The rate of an adapter without a session.
pub const INITIAL_BAUD: u32 = 115_200;

/// The start of every hello's payload.  Every byte is nonzero, so the magic
/// appears unchanged on the wire, and none can occur in UTF-8 text.
pub const MAGIC: [u8; 6] = [0xC0, 0xFE, 0xC1, 0xF5, 0xFF, 0xF8];

pub const ANNOUNCE_INTERVAL: Duration = Duration::from_millis(250);
pub const HEARTBEAT_INTERVAL: Duration = Duration::from_millis(250);
pub const SESSION_TIMEOUT: Duration = Duration::from_millis(1500);

/// After a rate change, each side returns to the old rate when no valid
/// frame arrives at the new one for this long.
pub const BAUD_TIMEOUT: Duration = Duration::from_millis(1000);

/// The longest Ethernet frame, without its frame check sequence.
pub const MAX_ETHERNET: usize = 1514;

const HEADER: usize = 6;
const CRC_LEN: usize = 4;

/// The longest decoded frame.
pub const MAX_FRAME: usize = HEADER + MAX_ETHERNET + CRC_LEN;

/// The longest frame on the wire, with its two zero bytes.
pub const MAX_ENCODED: usize = cobs::max_encoding_length(MAX_FRAME) + 2;

const CRC: Crc<u32> = Crc::<u32>::new(&CRC_32_ISO_HDLC);

pub mod channel {
    /// The link's own frames, without credits.
    pub const LINK: u8 = 0;
    /// The Wi-Fi station's commands and state.
    pub const WIFI: u8 = 1;
    /// Ethernet frames through the Wi-Fi station.
    pub const ETHERNET: u8 = 2;
    /// Reserved for HCI packets, with SCO audio, of a future Bluetooth
    /// controller, e.g., on an ESP32 with Bluetooth Classic.
    pub const HCI: u8 = 3;
    /// A new firmware image for the adapter.
    pub const UPDATE: u8 = 4;
}

/// What an adapter offers, in its hello, and what the host uses, in its
/// hello.  Each side uses only what both name.
pub mod capability {
    /// A Wi-Fi station: [`super::channel::WIFI`] and
    /// [`super::channel::ETHERNET`].
    pub const WIFI: u32 = 1 << 0;
    /// Reserved for a future Bluetooth controller on
    /// [`super::channel::HCI`].
    pub const BLUETOOTH_HCI: u32 = 1 << 1;
    /// Takes a new firmware image on [`super::channel::UPDATE`].
    pub const FIRMWARE_UPDATE: u32 = 1 << 2;
}

/// Chips, by the ID an ESP app image's header gives them.
pub mod chip {
    pub const ESP32: u16 = 0x0000;
    pub const ESP32_C3: u16 = 0x0005;

    pub fn name(id: u16) -> &'static str {
        match id {
            ESP32 => "ESP32",
            ESP32_C3 => "ESP32-C3",
            _ => "an unknown chip",
        }
    }
}

/// Kinds within a channel.  Those that go one way only differ by direction,
/// so that an echoing port cannot pass a frame off as the other side's.
mod kind {
    pub const CREDIT: u8 = 0x00;
    pub const ADAPTER_HELLO: u8 = 0x01;
    pub const SET_BAUD: u8 = 0x02;
    pub const HOST_HELLO: u8 = 0x03;
    pub const BAUD_ACK: u8 = 0x04;

    pub const SCAN: u8 = 0x01;
    pub const JOIN: u8 = 0x02;
    pub const LEAVE: u8 = 0x03;
    pub const SCAN_RESULT: u8 = 0x81;
    pub const STATUS: u8 = 0x82;

    pub const UPDATE_BEGIN: u8 = 0x01;
    pub const UPDATE_DATA: u8 = 0x02;
    pub const UPDATE_END: u8 = 0x03;
    pub const UPDATE_STATUS: u8 = 0x81;

    pub const FRAME: u8 = 0x00;
}

/// Whether frames of the channel take a credit.
pub const fn sequenced(channel: u8) -> bool {
    channel != channel::LINK
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Truncated,
    UnknownChannel(u8),
    UnknownKind(u8),
    BadMagic,
    BadValue,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Security {
    Open,
    Wpa2Psk,
    /// WEP, WPA with TKIP only, WPA3-only, Enterprise, and the rest.
    Unsupported,
}

impl Security {
    fn to_byte(self) -> u8 {
        match self {
            Security::Open => 0,
            Security::Wpa2Psk => 1,
            Security::Unsupported => 2,
        }
    }

    fn from_byte(b: u8) -> Security {
        match b {
            0 => Security::Open,
            1 => Security::Wpa2Psk,
            _ => Security::Unsupported,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum State {
    #[default]
    Disconnected,
    Connecting,
    Connected,
}

/// Why the adapter last left or failed to join a network.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Reason {
    #[default]
    None,
    /// The host asked.
    Left,
    WrongPassphrase,
    NotFound,
    /// Authentication or association refused, or no answer.
    Rejected,
    /// The association ended after it was made.
    Lost,
}

impl Reason {
    fn to_byte(self) -> u8 {
        match self {
            Reason::None => 0,
            Reason::Left => 1,
            Reason::WrongPassphrase => 2,
            Reason::NotFound => 3,
            Reason::Rejected => 4,
            Reason::Lost => 5,
        }
    }

    fn from_byte(b: u8) -> Result<Reason, Error> {
        Ok(match b {
            0 => Reason::None,
            1 => Reason::Left,
            2 => Reason::WrongPassphrase,
            3 => Reason::NotFound,
            4 => Reason::Rejected,
            5 => Reason::Lost,
            _ => return Err(Error::BadValue),
        })
    }
}

/// The firmware an adapter runs, or an app image holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Build {
    /// The chip the firmware is for ([`chip`]).
    pub chip: u16,
    /// The firmware's version, padded with zero bytes.
    pub version: [u8; 32],
    /// Different for every build: the SHA-256 of the firmware's ELF file,
    /// which espflash writes into the app descriptor.
    pub id: [u8; 32],
}

impl Build {
    /// The build of an ESP app image (`espflash save-image`) from the
    /// image's first 256 bytes or more: the header's chip, and the app descriptor that
    /// starts the first segment.
    pub fn from_app_image(image: &[u8]) -> Option<Build> {
        const DESC: usize = 32;
        const DESC_MAGIC: [u8; 4] = 0xABCD_5432u32.to_le_bytes();
        if image.len() < DESC + 176 || image[0] != 0xE9 || image[DESC..DESC + 4] != DESC_MAGIC {
            return None;
        }
        Some(Build {
            chip: u16::from_le_bytes([image[12], image[13]]),
            version: image[DESC + 16..DESC + 48].try_into().unwrap(),
            id: image[DESC + 144..DESC + 176].try_into().unwrap(),
        })
    }

    pub fn version(&self) -> &str {
        let n = self
            .version
            .iter()
            .position(|&b| b == 0)
            .unwrap_or(self.version.len());
        core::str::from_utf8(&self.version[..n]).unwrap_or("?")
    }
}

/// The adapter's hello.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AdapterHello {
    pub version: u8,
    /// [`capability`] bits.
    pub capabilities: u32,
    /// The station's MAC address, which every Ethernet frame sent through
    /// the adapter must carry as its source.
    pub mac: [u8; 6],
    /// The highest rate the adapter's port takes, or 0 for a port without
    /// a rate (USB).
    pub max_baud: u32,
    /// Random at each start of the adapter.
    pub boot_id: u32,
    /// `None` from a firmware whose hello ends with the boot ID.
    pub build: Option<Build>,
}

/// One channel's numbers in a [`Credits`] frame.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Credit {
    pub channel: u8,
    /// The number the sender's next frame of the channel will have.
    pub next: u16,
    /// The sender takes frames of the channel numbered below this.
    pub limit: u16,
}

/// The numbers of up to [`Credits::MAX`] channels.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Credits {
    len: u8,
    entries: [Credit; Credits::MAX],
}

impl Credits {
    pub const MAX: usize = 8;

    /// Takes the first [`Credits::MAX`] entries.
    pub fn new(entries: &[Credit]) -> Self {
        let mut c = Credits::default();
        for e in entries.iter().take(Self::MAX) {
            c.entries[c.len as usize] = *e;
            c.len += 1;
        }
        c
    }

    pub fn iter(&self) -> impl Iterator<Item = &Credit> {
        self.entries[..self.len as usize].iter()
    }
}

/// Join a network.  The adapter answers with [`Status`] frames whose
/// `command` is `id`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Join<'a> {
    pub id: u8,
    pub ssid: &'a [u8],
    /// [`Security::Open`] or [`Security::Wpa2Psk`].
    pub security: Security,
    /// 8 to 63 characters, or 64 hexadecimal digits.  Empty when open.
    pub passphrase: &'a [u8],
    /// Probe for the SSID by name.
    pub hidden: bool,
    /// The access point to use, or any with the SSID.
    pub bssid: Option<[u8; 6]>,
    /// The access point's frequency, or 0 for any.
    pub freq_mhz: u16,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ScanResult<'a> {
    /// The scan's `id`.
    pub id: u8,
    pub bssid: [u8; 6],
    pub rssi: i8,
    pub freq_mhz: u16,
    pub security: Security,
    /// Empty for a network that hides its SSID.
    pub ssid: &'a [u8],
}

/// The adapter's state.  The adapter sends one after each change and at
/// least once a second, so a lost one is soon replaced.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Status {
    /// The `id` of the last [`Join`] or `Leave` acted on.
    pub command: u8,
    /// The `id` of the last scan completed; its results came before.
    pub scan: u8,
    pub state: State,
    /// With [`State::Connected`], the access point and its signal.
    pub bssid: [u8; 6],
    pub rssi: i8,
    pub freq_mhz: u16,
    /// Why the last association ended or failed.
    pub reason: Reason,
    /// The 802.11 reason or status code, or the adapter's own code, for
    /// logs.
    pub code: u16,
}

/// The longest [`ToAdapter::UpdateData`] the host sends.
pub const UPDATE_CHUNK: usize = 1024;

/// Why the adapter refused or dropped an update.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UpdateError {
    /// Larger than the adapter's free app slot.
    TooLarge,
    /// Not an app image for the adapter's chip.
    WrongImage,
    /// The image written does not have the SHA-256 given.
    BadHash,
    /// Writing the flash, or switching the app slot, failed.
    Flash,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UpdateState {
    Idle,
    Receiving,
    /// The image is verified and boots next; the adapter restarts into the
    /// image, and keeps the image once a session starts there.
    Installed,
    Failed(UpdateError),
}

/// The adapter's answer to a begin, to an end, and to image data at
/// another offset than the one the adapter expects.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UpdateStatus {
    pub state: UpdateState,
    /// The image's bytes written so far, which the next
    /// [`ToAdapter::UpdateData`] must start at.
    pub received: u32,
}

impl UpdateState {
    fn to_byte(self) -> u8 {
        match self {
            UpdateState::Idle => 0,
            UpdateState::Receiving => 1,
            UpdateState::Installed => 2,
            UpdateState::Failed(UpdateError::TooLarge) => 0x80,
            UpdateState::Failed(UpdateError::WrongImage) => 0x81,
            UpdateState::Failed(UpdateError::BadHash) => 0x82,
            UpdateState::Failed(UpdateError::Flash) => 0x83,
        }
    }

    fn from_byte(b: u8) -> Result<UpdateState, Error> {
        Ok(match b {
            0 => UpdateState::Idle,
            1 => UpdateState::Receiving,
            2 => UpdateState::Installed,
            0x80 => UpdateState::Failed(UpdateError::TooLarge),
            0x81 => UpdateState::Failed(UpdateError::WrongImage),
            0x82 => UpdateState::Failed(UpdateError::BadHash),
            0x83 => UpdateState::Failed(UpdateError::Flash),
            _ => return Err(Error::BadValue),
        })
    }
}

/// Frames the host sends.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToAdapter<'a> {
    /// A heartbeat and the credits of every channel.
    Credit(Credits),
    /// Starts a session; the version is [`VERSION`].
    Hello {
        capabilities: u32,
    },
    /// The adapter answers with [`ToHost::BaudAck`], then changes its rate.
    SetBaud(u32),
    /// List the networks in range, or with an SSID, probe for that one.
    Scan {
        id: u8,
        ssid: &'a [u8],
    },
    Join(Join<'a>),
    Leave {
        id: u8,
    },
    Ethernet(&'a [u8]),
    /// Replace the inactive app slot with an image of `size` bytes whose
    /// SHA-256 is `sha256`, which [`ToAdapter::UpdateData`] carries.  Starts
    /// over an update under way.
    UpdateBegin {
        size: u32,
        sha256: [u8; 32],
    },
    /// The image's bytes from `offset`, which must be the adapter's
    /// [`UpdateStatus::received`]; the adapter drops others and answers
    /// with the adapter's status.
    UpdateData {
        offset: u32,
        data: &'a [u8],
    },
    /// The whole image is sent: check the image, and with
    /// [`UpdateState::Installed`] restart into the image.
    UpdateEnd,
}

/// Frames the adapter sends.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToHost<'a> {
    Credit(Credits),
    Hello(AdapterHello),
    /// The rate the adapter changes to, or 0 when it keeps its rate.
    BaudAck(u32),
    ScanResult(ScanResult<'a>),
    Status(Status),
    Ethernet(&'a [u8]),
    UpdateStatus(UpdateStatus),
}

/// Writes a frame's bytes into the CRC and the COBS encoder at once.
struct Sink<'a, 'b> {
    cobs: CobsEncoder<'a>,
    crc: crc::Digest<'b, u32>,
}

impl Sink<'_, '_> {
    fn put(&mut self, b: &[u8]) {
        self.crc.update(b);
        self.cobs.push(b).expect("frame buffer too small");
    }

    fn u8(&mut self, v: u8) {
        self.put(&[v]);
    }

    fn u16(&mut self, v: u16) {
        self.put(&v.to_le_bytes());
    }

    fn u32(&mut self, v: u32) {
        self.put(&v.to_le_bytes());
    }

    /// A length byte and the bytes.
    fn bytes(&mut self, b: &[u8]) {
        let n = b.len().min(255);
        self.u8(n as u8);
        self.put(&b[..n]);
    }

    fn credits(&mut self, c: &Credits) {
        for e in c.iter() {
            self.u8(e.channel);
            self.u16(e.next);
            self.u16(e.limit);
        }
    }
}

mod sealed {
    pub trait Sealed {}
}

/// A frame's contents: [`ToAdapter`] or [`ToHost`].
pub trait Message: sealed::Sealed {
    fn channel(&self) -> u8;
    #[doc(hidden)]
    fn kind(&self) -> u8;
    #[doc(hidden)]
    fn write(&self, s: &mut SinkRef<'_, '_, '_>);
}

#[doc(hidden)]
pub struct SinkRef<'s, 'a, 'b>(&'s mut Sink<'a, 'b>);

impl sealed::Sealed for ToAdapter<'_> {}
impl sealed::Sealed for ToHost<'_> {}

impl Message for ToAdapter<'_> {
    fn channel(&self) -> u8 {
        match self {
            ToAdapter::Credit(_) | ToAdapter::Hello { .. } | ToAdapter::SetBaud(_) => channel::LINK,
            ToAdapter::Scan { .. } | ToAdapter::Join(_) | ToAdapter::Leave { .. } => channel::WIFI,
            ToAdapter::Ethernet(_) => channel::ETHERNET,
            ToAdapter::UpdateBegin { .. } | ToAdapter::UpdateData { .. } | ToAdapter::UpdateEnd => {
                channel::UPDATE
            }
        }
    }

    fn kind(&self) -> u8 {
        match self {
            ToAdapter::Credit(_) => kind::CREDIT,
            ToAdapter::Hello { .. } => kind::HOST_HELLO,
            ToAdapter::SetBaud(_) => kind::SET_BAUD,
            ToAdapter::Scan { .. } => kind::SCAN,
            ToAdapter::Join(_) => kind::JOIN,
            ToAdapter::Leave { .. } => kind::LEAVE,
            ToAdapter::Ethernet(_) => kind::FRAME,
            ToAdapter::UpdateBegin { .. } => kind::UPDATE_BEGIN,
            ToAdapter::UpdateData { .. } => kind::UPDATE_DATA,
            ToAdapter::UpdateEnd => kind::UPDATE_END,
        }
    }

    fn write(&self, s: &mut SinkRef<'_, '_, '_>) {
        let s = &mut *s.0;
        match self {
            ToAdapter::Credit(c) => s.credits(c),
            ToAdapter::Hello { capabilities } => {
                s.put(&MAGIC);
                s.u8(VERSION);
                s.u32(*capabilities);
            }
            ToAdapter::SetBaud(b) => s.u32(*b),
            ToAdapter::Scan { id, ssid } => {
                s.u8(*id);
                s.bytes(ssid);
            }
            ToAdapter::Join(j) => {
                s.u8(j.id);
                s.u8(u8::from(j.hidden) | (u8::from(j.bssid.is_some()) << 1));
                s.u8(j.security.to_byte());
                s.put(&j.bssid.unwrap_or_default());
                s.u16(j.freq_mhz);
                s.bytes(j.ssid);
                s.bytes(j.passphrase);
            }
            ToAdapter::Leave { id } => s.u8(*id),
            ToAdapter::Ethernet(f) => s.put(f),
            ToAdapter::UpdateBegin { size, sha256 } => {
                s.u32(*size);
                s.put(sha256);
            }
            ToAdapter::UpdateData { offset, data } => {
                s.u32(*offset);
                s.put(data);
            }
            ToAdapter::UpdateEnd => {}
        }
    }
}

impl Message for ToHost<'_> {
    fn channel(&self) -> u8 {
        match self {
            ToHost::Credit(_) | ToHost::Hello(_) | ToHost::BaudAck(_) => channel::LINK,
            ToHost::ScanResult(_) | ToHost::Status(_) => channel::WIFI,
            ToHost::Ethernet(_) => channel::ETHERNET,
            ToHost::UpdateStatus(_) => channel::UPDATE,
        }
    }

    fn kind(&self) -> u8 {
        match self {
            ToHost::Credit(_) => kind::CREDIT,
            ToHost::Hello(_) => kind::ADAPTER_HELLO,
            ToHost::BaudAck(_) => kind::BAUD_ACK,
            ToHost::ScanResult(_) => kind::SCAN_RESULT,
            ToHost::Status(_) => kind::STATUS,
            ToHost::Ethernet(_) => kind::FRAME,
            ToHost::UpdateStatus(_) => kind::UPDATE_STATUS,
        }
    }

    fn write(&self, s: &mut SinkRef<'_, '_, '_>) {
        let s = &mut *s.0;
        match self {
            ToHost::Credit(c) => s.credits(c),
            ToHost::Hello(h) => {
                s.put(&MAGIC);
                s.u8(h.version);
                s.u32(h.capabilities);
                s.put(&h.mac);
                s.u32(h.max_baud);
                s.u32(h.boot_id);
                if let Some(b) = &h.build {
                    s.u16(b.chip);
                    s.bytes(b.version().as_bytes());
                    s.put(&b.id);
                }
            }
            ToHost::BaudAck(b) => s.u32(*b),
            ToHost::ScanResult(r) => {
                s.u8(r.id);
                s.put(&r.bssid);
                s.u8(r.rssi as u8);
                s.u16(r.freq_mhz);
                s.u8(r.security.to_byte());
                s.bytes(r.ssid);
            }
            ToHost::Status(st) => {
                s.u8(st.command);
                s.u8(st.scan);
                s.u8(match st.state {
                    State::Disconnected => 0,
                    State::Connecting => 1,
                    State::Connected => 2,
                });
                s.put(&st.bssid);
                s.u8(st.rssi as u8);
                s.u16(st.freq_mhz);
                s.u8(st.reason.to_byte());
                s.u16(st.code);
            }
            ToHost::Ethernet(f) => s.put(f),
            ToHost::UpdateStatus(u) => {
                s.u8(u.state.to_byte());
                s.u32(u.received);
            }
        }
    }
}

/// Encode `msg` as a frame into `out`, which must hold [`MAX_ENCODED`]
/// bytes for an Ethernet frame.  `seq` and `limit` are those of the
/// message's channel, and 0 on [`channel::LINK`].  Returns the frame's
/// length.
///
/// # Panics
///
/// When `out` is too small for the frame.
pub fn encode(msg: &impl Message, seq: u16, limit: u16, out: &mut [u8]) -> usize {
    out[0] = 0;
    let mut sink = Sink {
        cobs: CobsEncoder::new(&mut out[1..]),
        crc: CRC.digest(),
    };
    sink.u8(msg.channel());
    sink.u8(msg.kind());
    sink.u16(seq);
    sink.u16(limit);
    msg.write(&mut SinkRef(&mut sink));
    let crc = sink.crc.finalize();
    sink.cobs
        .push(&crc.to_le_bytes())
        .expect("frame buffer too small");
    let n = sink.cobs.finalize() + 1;
    out[n] = 0;
    n + 1
}

/// A decoded frame whose CRC matched.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Frame<'a> {
    pub channel: u8,
    pub kind: u8,
    /// The frame's number in its channel.
    pub seq: u16,
    /// The sender takes frames of the channel numbered below this.
    pub limit: u16,
    pub payload: &'a [u8],
}

struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8], Error> {
        if self.0.len() < n {
            return Err(Error::Truncated);
        }
        let (a, b) = self.0.split_at(n);
        self.0 = b;
        Ok(a)
    }

    fn u8(&mut self) -> Result<u8, Error> {
        Ok(self.take(1)?[0])
    }

    fn u16(&mut self) -> Result<u16, Error> {
        Ok(u16::from_le_bytes(self.take(2)?.try_into().unwrap()))
    }

    fn u32(&mut self) -> Result<u32, Error> {
        Ok(u32::from_le_bytes(self.take(4)?.try_into().unwrap()))
    }

    fn mac(&mut self) -> Result<[u8; 6], Error> {
        Ok(self.take(6)?.try_into().unwrap())
    }

    fn bytes(&mut self) -> Result<&'a [u8], Error> {
        let n = self.u8()? as usize;
        self.take(n)
    }

    fn magic(&mut self) -> Result<(), Error> {
        if self.take(MAGIC.len()).map_err(|_| Error::BadMagic)? != MAGIC {
            return Err(Error::BadMagic);
        }
        Ok(())
    }

    fn build(&mut self) -> Result<Build, Error> {
        let chip = self.u16()?;
        let v = self.bytes()?;
        let mut version = [0u8; 32];
        let n = v.len().min(version.len());
        version[..n].copy_from_slice(&v[..n]);
        Ok(Build {
            chip,
            version,
            id: self.take(32)?.try_into().unwrap(),
        })
    }

    fn credits(&mut self) -> Result<Credits, Error> {
        let mut c = Credits::default();
        while !self.0.is_empty() {
            let e = Credit {
                channel: self.u8()?,
                next: self.u16()?,
                limit: self.u16()?,
            };
            if (c.len as usize) < Credits::MAX {
                c.entries[c.len as usize] = e;
                c.len += 1;
            }
        }
        Ok(c)
    }
}

impl<'a> Frame<'a> {
    pub fn sequenced(&self) -> bool {
        sequenced(self.channel)
    }

    pub fn to_adapter(&self) -> Result<ToAdapter<'a>, Error> {
        let mut r = Reader(self.payload);
        Ok(match (self.channel, self.kind) {
            (channel::LINK, kind::CREDIT) => ToAdapter::Credit(r.credits()?),
            (channel::LINK, kind::HOST_HELLO) => {
                r.magic()?;
                r.u8()?;
                ToAdapter::Hello {
                    capabilities: r.u32()?,
                }
            }
            (channel::LINK, kind::SET_BAUD) => ToAdapter::SetBaud(r.u32()?),
            (channel::WIFI, kind::SCAN) => ToAdapter::Scan {
                id: r.u8()?,
                ssid: r.bytes()?,
            },
            (channel::WIFI, kind::JOIN) => {
                let id = r.u8()?;
                let flags = r.u8()?;
                let security = match r.u8()? {
                    0 => Security::Open,
                    1 => Security::Wpa2Psk,
                    _ => return Err(Error::BadValue),
                };
                let bssid = r.mac()?;
                let freq_mhz = r.u16()?;
                let ssid = r.bytes()?;
                let passphrase = r.bytes()?;
                ToAdapter::Join(Join {
                    id,
                    ssid,
                    security,
                    passphrase,
                    hidden: flags & 1 != 0,
                    bssid: (flags & 2 != 0).then_some(bssid),
                    freq_mhz,
                })
            }
            (channel::WIFI, kind::LEAVE) => ToAdapter::Leave { id: r.u8()? },
            (channel::ETHERNET, kind::FRAME) => ToAdapter::Ethernet(self.payload),
            (channel::UPDATE, kind::UPDATE_BEGIN) => ToAdapter::UpdateBegin {
                size: r.u32()?,
                sha256: r.take(32)?.try_into().unwrap(),
            },
            (channel::UPDATE, kind::UPDATE_DATA) => ToAdapter::UpdateData {
                offset: r.u32()?,
                data: r.0,
            },
            (channel::UPDATE, kind::UPDATE_END) => ToAdapter::UpdateEnd,
            (channel::LINK | channel::WIFI | channel::ETHERNET | channel::UPDATE, k) => {
                return Err(Error::UnknownKind(k));
            }
            (c, _) => return Err(Error::UnknownChannel(c)),
        })
    }

    pub fn to_host(&self) -> Result<ToHost<'a>, Error> {
        let mut r = Reader(self.payload);
        Ok(match (self.channel, self.kind) {
            (channel::LINK, kind::CREDIT) => ToHost::Credit(r.credits()?),
            (channel::LINK, kind::ADAPTER_HELLO) => {
                r.magic()?;
                ToHost::Hello(AdapterHello {
                    version: r.u8()?,
                    capabilities: r.u32()?,
                    mac: r.mac()?,
                    max_baud: r.u32()?,
                    boot_id: r.u32()?,
                    build: if r.0.is_empty() {
                        None
                    } else {
                        Some(r.build()?)
                    },
                })
            }
            (channel::LINK, kind::BAUD_ACK) => ToHost::BaudAck(r.u32()?),
            (channel::WIFI, kind::SCAN_RESULT) => ToHost::ScanResult(ScanResult {
                id: r.u8()?,
                bssid: r.mac()?,
                rssi: r.u8()? as i8,
                freq_mhz: r.u16()?,
                security: Security::from_byte(r.u8()?),
                ssid: r.bytes()?,
            }),
            (channel::WIFI, kind::STATUS) => ToHost::Status(Status {
                command: r.u8()?,
                scan: r.u8()?,
                state: match r.u8()? {
                    0 => State::Disconnected,
                    1 => State::Connecting,
                    2 => State::Connected,
                    _ => return Err(Error::BadValue),
                },
                bssid: r.mac()?,
                rssi: r.u8()? as i8,
                freq_mhz: r.u16()?,
                reason: Reason::from_byte(r.u8()?)?,
                code: r.u16()?,
            }),
            (channel::ETHERNET, kind::FRAME) => ToHost::Ethernet(self.payload),
            (channel::UPDATE, kind::UPDATE_STATUS) => ToHost::UpdateStatus(UpdateStatus {
                state: UpdateState::from_byte(r.u8()?)?,
                received: r.u32()?,
            }),
            (channel::LINK | channel::WIFI | channel::ETHERNET | channel::UPDATE, k) => {
                return Err(Error::UnknownKind(k));
            }
            (c, _) => return Err(Error::UnknownChannel(c)),
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DecodeError {
    /// A zero byte inside a COBS run: bytes were lost.
    Cobs,
    TooLong,
    TooShort,
    Crc,
}

/// Finds frames in a byte stream.  `N` is the longest decoded frame
/// accepted; longer ones are dropped with [`DecodeError::TooLong`].
pub struct Decoder<const N: usize = MAX_FRAME> {
    state: DecoderState,
    buf: [u8; N],
    len: usize,
    /// Skipping the rest of a frame that is too long.
    skip: bool,
}

impl<const N: usize> Default for Decoder<N> {
    fn default() -> Self {
        Self::new()
    }
}

impl<const N: usize> Decoder<N> {
    pub const fn new() -> Self {
        Self {
            state: DecoderState::Idle,
            buf: [0; N],
            len: 0,
            skip: false,
        }
    }

    /// Forget a partly received frame, e.g., after a rate change.
    pub fn reset(&mut self) {
        self.state = DecoderState::Idle;
        self.skip = false;
    }

    /// Take one byte from the stream.  Returns a frame, or why one was
    /// dropped, when `byte` ends it.
    pub fn feed(&mut self, byte: u8) -> Option<Result<Frame<'_>, DecodeError>> {
        if self.skip {
            if byte == 0 {
                self.reset();
            }
            return None;
        }
        match self.state.feed(byte) {
            Err(_) => Some(Err(DecodeError::Cobs)),
            Ok(DecodeResult::NoData) => None,
            Ok(DecodeResult::DataStart) => {
                self.len = 0;
                None
            }
            Ok(DecodeResult::DataContinue(b)) => {
                if self.len == N {
                    self.skip = true;
                    return Some(Err(DecodeError::TooLong));
                }
                self.buf[self.len] = b;
                self.len += 1;
                None
            }
            Ok(DecodeResult::DataComplete) => Some(self.check()),
        }
    }

    fn check(&self) -> Result<Frame<'_>, DecodeError> {
        if self.len < HEADER + CRC_LEN {
            return Err(DecodeError::TooShort);
        }
        let (body, crc) = self.buf[..self.len].split_at(self.len - CRC_LEN);
        if CRC.checksum(body) != u32::from_le_bytes(crc.try_into().unwrap()) {
            return Err(DecodeError::Crc);
        }
        Ok(Frame {
            channel: body[0],
            kind: body[1],
            seq: u16::from_le_bytes([body[2], body[3]]),
            limit: u16::from_le_bytes([body[4], body[5]]),
            payload: &body[HEADER..],
        })
    }
}

/// Find an adapter's hello in bytes read from a serial port at
/// [`INITIAL_BAUD`], e.g., to tell an adapter from another device on the
/// port.
pub fn find_hello(bytes: &[u8]) -> Option<AdapterHello> {
    let mut d = Decoder::<128>::new();
    for &b in bytes {
        if let Some(Ok(f)) = d.feed(b)
            && let Ok(ToHost::Hello(h)) = f.to_host()
        {
            return Some(h);
        }
    }
    None
}

/// `a` is after `b`, in sequence space.
fn after(a: u16, b: u16) -> bool {
    (a.wrapping_sub(b) as i16) > 0
}

/// The sending side of a channel's credits: frames are numbered, and a
/// frame may be sent only while its number is below the receiver's limit.
#[derive(Clone, Copy, Debug, Default)]
pub struct TxWindow {
    next: u16,
    limit: u16,
}

impl TxWindow {
    /// A new session's window: no credit until the receiver's first frame.
    pub const fn new() -> Self {
        Self { next: 0, limit: 0 }
    }

    pub fn can_send(&self) -> bool {
        after(self.limit, self.next)
    }

    /// The number for the next frame, which is now sent.
    pub fn take(&mut self) -> u16 {
        debug_assert!(self.can_send());
        let s = self.next;
        self.next = self.next.wrapping_add(1);
        s
    }

    /// The number the next frame will have.
    pub fn next(&self) -> u16 {
        self.next
    }

    /// Take a limit the receiver sent.  Limits never go back, so a late
    /// frame cannot take credit away.
    pub fn on_limit(&mut self, limit: u16) {
        if after(limit, self.limit) {
            self.limit = limit;
        }
    }
}

/// The receiving side of a channel's credits.  The limit is the next
/// number expected plus the free slots, so a lost frame does not hold a
/// slot: the next frame to arrive, or the sender's next [`Credits`], moves
/// the expected number past it.
#[derive(Clone, Copy, Debug)]
pub struct RxWindow {
    next: u16,
    slots: u16,
    held: u16,
}

impl RxWindow {
    pub const fn new(slots: u16) -> Self {
        Self {
            next: 0,
            slots,
            held: 0,
        }
    }

    pub fn slots(&self) -> u16 {
        self.slots
    }

    pub fn limit(&self) -> u16 {
        self.next.wrapping_add(self.slots - self.held)
    }

    /// A frame arrived.  Returns whether a slot was free for it; the slot
    /// is held until [`RxWindow::release`].
    pub fn on_frame(&mut self, seq: u16) -> bool {
        // A frame from before the expected number still takes a slot.
        if after(seq.wrapping_add(1), self.next) {
            self.next = seq.wrapping_add(1);
        }
        if self.held == self.slots {
            return false;
        }
        self.held += 1;
        true
    }

    /// The sender's next number, from its [`Credits`].
    pub fn on_next(&mut self, next: u16) {
        if after(next, self.next) {
            self.next = next;
        }
    }

    /// A frame taken by [`RxWindow::on_frame`] was handled.
    pub fn release(&mut self) {
        self.held = self.held.saturating_sub(1);
    }
}

/// One channel's two windows, as each side keeps them.
#[derive(Clone, Copy, Debug)]
pub struct Channel {
    pub id: u8,
    pub tx: TxWindow,
    pub rx: RxWindow,
    /// The limit last sent.
    pub advertised: u16,
}

impl Channel {
    pub const fn new(id: u8, slots: u16) -> Self {
        Self {
            id,
            tx: TxWindow::new(),
            rx: RxWindow::new(slots),
            advertised: 0,
        }
    }

    pub fn credit(&self) -> Credit {
        Credit {
            channel: self.id,
            next: self.tx.next(),
            limit: self.rx.limit(),
        }
    }

    /// Half the slots were freed since the limit was last sent.  Never for
    /// a channel without slots.
    pub fn credit_due(&self) -> bool {
        self.rx.slots() > 0
            && self.rx.limit().wrapping_sub(self.advertised) >= self.rx.slots().div_ceil(2)
    }

    /// Take a [`Credits`] entry for this channel.
    pub fn on_credit(&mut self, c: &Credit) {
        self.rx.on_next(c.next);
        self.tx.on_limit(c.limit);
    }
}

/// The 2.4 GHz channel's center frequency.
pub fn channel_to_freq(channel: u8) -> u16 {
    match channel {
        14 => 2484,
        c => 2407 + 5 * c as u16,
    }
}

/// The 2.4 GHz channel at a center frequency, or 0.
pub fn freq_to_channel(freq_mhz: u16) -> u8 {
    match freq_mhz {
        2484 => 14,
        2412..=2472 if (freq_mhz - 2407).is_multiple_of(5) => ((freq_mhz - 2407) / 5) as u8,
        _ => 0,
    }
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use std::vec::Vec;

    pub(crate) fn wire(msg: &impl Message, seq: u16, limit: u16) -> Vec<u8> {
        let mut out = [0u8; MAX_ENCODED];
        let n = encode(msg, seq, limit, &mut out);
        out[..n].to_vec()
    }

    type Decoded = Result<(u8, u8, u16, u16, Vec<u8>), DecodeError>;

    /// Every frame `bytes` holds, or its error.
    fn frames(bytes: &[u8]) -> Vec<Decoded> {
        let mut d = Decoder::<MAX_FRAME>::new();
        let mut got = Vec::new();
        for &b in bytes {
            if let Some(r) = d.feed(b) {
                got.push(r.map(|f| (f.channel, f.kind, f.seq, f.limit, f.payload.to_vec())));
            }
        }
        got
    }

    /// `check` of each good frame in `bytes`.
    fn decoded<T>(bytes: &[u8], mut check: impl FnMut(Frame<'_>) -> T) -> Vec<T> {
        let mut d = Decoder::<MAX_FRAME>::new();
        bytes
            .iter()
            .filter_map(|&b| d.feed(b).and_then(|r| r.ok()).map(&mut check))
            .collect()
    }

    #[test]
    fn frames_round_trip() {
        let eth: Vec<u8> = (0..MAX_ETHERNET).map(|i| (i % 7) as u8).collect();
        let bytes = wire(&ToAdapter::Ethernet(&eth), 0xfffe, 3);
        assert!(bytes.len() <= MAX_ENCODED);
        assert_eq!(bytes[0], 0);
        assert_eq!(*bytes.last().unwrap(), 0);
        assert!(!bytes[1..bytes.len() - 1].contains(&0));
        assert_eq!(
            frames(&bytes),
            [Ok((channel::ETHERNET, kind::FRAME, 0xfffe, 3, eth))]
        );
    }

    #[test]
    fn corruption_is_caught() {
        let good = wire(&ToAdapter::Ethernet(&[0x55, 0, 0xaa, 1, 2, 3, 0, 0]), 1, 2);
        let mut crc_errors = 0;
        for i in 1..good.len() - 1 {
            for bit in 0..8 {
                let mut bytes = good.clone();
                bytes[i] ^= 1 << bit;
                let got = frames(&bytes);
                assert!(
                    got.iter().all(|r| r.is_err()),
                    "byte {i} bit {bit}: {got:?}"
                );
                crc_errors += got.contains(&Err(DecodeError::Crc)) as u32;
            }
        }
        assert!(crc_errors > 0);
    }

    #[test]
    fn resynchronizes_after_loss_and_noise() {
        let a = wire(&ToHost::Credit(Credits::default()), 0, 0);
        let b = wire(&ToHost::BaudAck(3_000_000), 0, 0);
        let mut stream = b"login: \r\n".to_vec();
        // The first frame loses its middle.
        stream.extend_from_slice(&a[..3]);
        stream.extend_from_slice(&a[a.len() - 2..]);
        stream.extend_from_slice(&b);
        let got = frames(&stream);
        assert_eq!(
            got.last(),
            Some(&Ok((
                channel::LINK,
                kind::BAUD_ACK,
                0,
                0,
                3_000_000u32.to_le_bytes().to_vec()
            )))
        );
        assert!(got[..got.len() - 1].iter().all(|r| r.is_err()));
    }

    #[test]
    fn long_frames_are_dropped() {
        let big = [1u8; 100];
        let mut stream = wire(&ToHost::Ethernet(&big), 0, 0);
        stream.extend(wire(&ToHost::Credit(Credits::default()), 5, 6));
        let mut d = Decoder::<40>::new();
        let got: Vec<_> = stream
            .iter()
            .filter_map(|&b| d.feed(b).map(|r| r.map(|f| f.seq)))
            .collect();
        assert_eq!(got, [Err(DecodeError::TooLong), Ok(5)]);
    }

    #[test]
    fn messages_parse() {
        let join = Join {
            id: 7,
            ssid: b"net\0work",
            security: Security::Wpa2Psk,
            passphrase: b"correct horse",
            hidden: true,
            bssid: Some([2, 0, 0, 0, 0, 1]),
            freq_mhz: 2437,
        };
        let credits = Credits::new(&[
            Credit {
                channel: channel::WIFI,
                next: 1,
                limit: 2,
            },
            Credit {
                channel: channel::ETHERNET,
                next: 0xffff,
                limit: 4,
            },
        ]);
        let to_adapter = [
            ToAdapter::Credit(credits),
            ToAdapter::Hello {
                capabilities: capability::WIFI,
            },
            ToAdapter::SetBaud(2_000_000),
            ToAdapter::Scan { id: 1, ssid: b"" },
            ToAdapter::Join(join),
            ToAdapter::Join(Join {
                security: Security::Open,
                passphrase: b"",
                hidden: false,
                bssid: None,
                ..join
            }),
            ToAdapter::Leave { id: 8 },
            ToAdapter::Ethernet(&[0xff; 60]),
            ToAdapter::UpdateBegin {
                size: 498_240,
                sha256: [0xa5; 32],
            },
            ToAdapter::UpdateData {
                offset: 4096,
                data: &[0; UPDATE_CHUNK],
            },
            ToAdapter::UpdateEnd,
        ];
        for m in to_adapter {
            assert_eq!(
                decoded(&wire(&m, 0, 0), |f| f.to_adapter() == Ok(m)),
                [true]
            );
        }
        let to_host = [
            ToHost::Credit(credits),
            ToHost::Hello(AdapterHello {
                version: 1,
                capabilities: capability::WIFI,
                mac: [0x34, 0x85, 0x18, 1, 2, 3],
                max_baud: 5_000_000,
                boot_id: 0xdead_beef,
                build: None,
            }),
            ToHost::Hello(AdapterHello {
                version: 1,
                capabilities: capability::WIFI | capability::FIRMWARE_UPDATE,
                mac: [0x34, 0x85, 0x18, 1, 2, 3],
                max_baud: 5_000_000,
                boot_id: 0xdead_beef,
                build: Some(build()),
            }),
            ToHost::BaudAck(0),
            ToHost::ScanResult(ScanResult {
                id: 3,
                bssid: [2, 0, 0, 0, 0, 9],
                rssi: -61,
                freq_mhz: 2462,
                security: Security::Unsupported,
                ssid: b"cafe",
            }),
            ToHost::Status(Status {
                command: 7,
                scan: 3,
                state: State::Connected,
                bssid: [2, 0, 0, 0, 0, 9],
                rssi: -48,
                freq_mhz: 2412,
                reason: Reason::WrongPassphrase,
                code: 15,
            }),
            ToHost::Ethernet(&[0; 14]),
            ToHost::UpdateStatus(UpdateStatus {
                state: UpdateState::Receiving,
                received: 1024,
            }),
            ToHost::UpdateStatus(UpdateStatus {
                state: UpdateState::Failed(UpdateError::BadHash),
                received: 9,
            }),
        ];
        for m in to_host {
            assert_eq!(decoded(&wire(&m, 0, 0), |f| f.to_host() == Ok(m)), [true]);
        }
    }

    #[test]
    fn bad_payloads_are_errors() {
        fn parse(channel: u8, kind: u8, payload: &[u8]) -> Result<ToHost<'_>, Error> {
            Frame {
                channel,
                kind,
                seq: 0,
                limit: 0,
                payload,
            }
            .to_host()
        }
        assert_eq!(
            parse(channel::WIFI, kind::STATUS, &[1, 2]),
            Err(Error::Truncated)
        );
        assert_eq!(
            parse(
                channel::LINK,
                kind::ADAPTER_HELLO,
                b"hello, world, and more"
            ),
            Err(Error::BadMagic)
        );
        assert_eq!(
            parse(channel::WIFI, 0x7f, &[]),
            Err(Error::UnknownKind(0x7f))
        );
        assert_eq!(
            parse(channel::HCI, 0x01, &[]),
            Err(Error::UnknownChannel(channel::HCI))
        );
        assert_eq!(
            parse(0x40, kind::FRAME, &[]),
            Err(Error::UnknownChannel(0x40))
        );
        let join = |sec: u8| {
            let mut p = [0u8; 13];
            p[2] = sec;
            Frame {
                channel: channel::WIFI,
                kind: kind::JOIN,
                seq: 0,
                limit: 0,
                payload: &p,
            }
            .to_adapter()
            .map(|_| ())
        };
        assert!(join(1).is_ok());
        assert_eq!(join(2), Err(Error::BadValue));
    }

    #[test]
    fn credits_hold_at_most_their_capacity() {
        let many: Vec<Credit> = (0..20)
            .map(|c| Credit {
                channel: c,
                next: 0,
                limit: 0,
            })
            .collect();
        let w = wire(&ToHost::Credit(Credits::new(&many)), 0, 0);
        let got = decoded(&w, |f| match f.to_host() {
            Ok(ToHost::Credit(c)) => c.iter().count(),
            _ => 0,
        });
        assert_eq!(got, [Credits::MAX]);
    }

    #[test]
    fn hello_is_found_among_console_text() {
        let hello = AdapterHello {
            version: 1,
            capabilities: capability::WIFI,
            mac: [0x34, 0x85, 0x18, 1, 2, 0],
            max_baud: 0,
            boot_id: 5,
            build: Some(build()),
        };
        let mut port = b"\r\nDigium D60 login: \x1b[0m".to_vec();
        port.extend(wire(&ToHost::Hello(hello), 0, 0));
        assert_eq!(find_hello(&port), Some(hello));
        assert_eq!(find_hello(b"\0root\0\0\x01\x02\x03\0"), None);
        // Neither side takes its own hello, echoed, for the other's.
        assert_eq!(
            find_hello(&wire(&ToAdapter::Hello { capabilities: 1 }, 0, 0)),
            None
        );
        assert_eq!(
            decoded(&wire(&ToHost::Hello(hello), 0, 0), |f| f
                .to_adapter()
                .is_ok()),
            [false]
        );
        // The magic is on the wire as it is.
        let w = wire(&ToHost::Hello(hello), 0, 0);
        assert!(w.windows(MAGIC.len()).any(|x| x == MAGIC));
    }

    fn build() -> Build {
        let mut version = [0; 32];
        version[..5].copy_from_slice(b"3.1.0");
        Build {
            chip: chip::ESP32_C3,
            version,
            id: [0x11; 32],
        }
    }

    #[test]
    fn hello_without_a_build_is_the_first_version() {
        // A hello as the first firmware sends one: the payload ends with the
        // boot ID.
        let mut p = MAGIC.to_vec();
        p.push(1);
        p.extend(capability::WIFI.to_le_bytes());
        p.extend([2, 0, 0, 0, 0, 1]);
        p.extend(3_000_000u32.to_le_bytes());
        p.extend(9u32.to_le_bytes());
        let f = Frame {
            channel: channel::LINK,
            kind: kind::ADAPTER_HELLO,
            seq: 0,
            limit: 0,
            payload: &p,
        };
        let Ok(ToHost::Hello(h)) = f.to_host() else {
            panic!()
        };
        assert_eq!((h.boot_id, h.build), (9, None));
        // A build cut short is an error, and fields after the build are
        // skipped.
        let mut cut = p.clone();
        cut.extend(chip::ESP32_C3.to_le_bytes());
        assert_eq!(
            Frame { payload: &cut, ..f }.to_host(),
            Err(Error::Truncated)
        );
        let mut more = wire(
            &ToHost::Hello(AdapterHello {
                build: Some(build()),
                ..h
            }),
            0,
            0,
        );
        more = decoded(&more, |f| f.payload.to_vec()).remove(0);
        more.extend([1, 2, 3]);
        let Ok(ToHost::Hello(h)) = (Frame {
            payload: &more,
            ..f
        })
        .to_host() else {
            panic!()
        };
        assert_eq!(h.build, Some(build()));
        assert_eq!(h.build.unwrap().version(), "3.1.0");
    }

    #[test]
    fn build_of_an_app_image() {
        // The start of an image espflash makes: the header, the first
        // segment's header, and the app descriptor.
        let mut image = std::vec![0u8; 256];
        image[0] = 0xE9;
        image[12..14].copy_from_slice(&chip::ESP32_C3.to_le_bytes());
        image[32..36].copy_from_slice(&0xABCD_5432u32.to_le_bytes());
        image[48..53].copy_from_slice(b"3.1.0");
        image[176..208].copy_from_slice(&[0x11; 32]);
        assert_eq!(Build::from_app_image(&image), Some(build()));
        assert_eq!(Build::from_app_image(&image[..200]), None);
        image[32] = 0;
        assert_eq!(Build::from_app_image(&image), None);
    }

    #[test]
    fn credits() {
        let mut tx = TxWindow::new();
        let mut rx = RxWindow::new(2);
        assert!(!tx.can_send());
        tx.on_limit(rx.limit());
        let a = tx.take();
        let b = tx.take();
        assert!(!tx.can_send());
        assert!(rx.on_frame(a) && rx.on_frame(b));
        tx.on_limit(rx.limit());
        assert!(!tx.can_send());
        rx.release();
        tx.on_limit(rx.limit());
        assert!(tx.can_send());
        // A stale limit does not take the credit back.
        tx.on_limit(0);
        assert!(tx.can_send());
    }

    #[test]
    fn overrun_is_refused() {
        let mut rx = RxWindow::new(1);
        assert!(rx.on_frame(0));
        assert!(!rx.on_frame(1));
        rx.release();
        assert!(rx.on_frame(2));
    }

    #[test]
    fn lost_frames_free_their_credit() {
        let mut tx = TxWindow::new();
        let mut rx = RxWindow::new(4);
        tx.on_limit(rx.limit());
        // All four are lost.
        for _ in 0..4 {
            tx.take();
        }
        assert!(!tx.can_send());
        // The sender's credit frame carries its next number.
        rx.on_next(tx.next());
        tx.on_limit(rx.limit());
        assert!(tx.can_send());
        // Only the last of a burst arrives.
        let mut last = 0;
        for _ in 0..4 {
            last = tx.take();
        }
        assert!(rx.on_frame(last));
        rx.release();
        tx.on_limit(rx.limit());
        assert_eq!(tx.limit.wrapping_sub(tx.next), 4);
    }

    #[test]
    fn credits_wrap() {
        let mut tx = TxWindow {
            next: u16::MAX - 1,
            limit: u16::MAX - 1,
        };
        let mut rx = RxWindow {
            next: u16::MAX - 1,
            slots: 4,
            held: 0,
        };
        for _ in 0..10 {
            tx.on_limit(rx.limit());
            assert!(tx.can_send());
            assert!(rx.on_frame(tx.take()));
            rx.release();
        }
        assert_eq!(rx.next, 8);
    }

    #[test]
    fn channels_have_their_own_credits() {
        let mut ours = [
            Channel::new(channel::WIFI, 2),
            Channel::new(channel::ETHERNET, 2),
        ];
        let mut theirs = [
            Channel::new(channel::WIFI, 2),
            Channel::new(channel::ETHERNET, 2),
        ];
        for (o, t) in ours.iter_mut().zip(&theirs) {
            o.on_credit(&t.credit());
        }
        // Ethernet fills its window, and the far side holds the frames.
        while ours[1].tx.can_send() {
            assert!(theirs[1].rx.on_frame(ours[1].tx.take()));
        }
        assert!(ours[0].tx.can_send());
        assert!(theirs[0].rx.on_frame(ours[0].tx.take()));
        // The credit is due after half the window is freed.
        theirs[1].advertised = theirs[1].rx.limit();
        assert!(!theirs[1].credit_due());
        theirs[1].rx.release();
        assert!(theirs[1].credit_due());
        assert!(!Channel::new(channel::UPDATE, 0).credit_due());
    }

    #[test]
    fn frequencies() {
        assert_eq!(channel_to_freq(1), 2412);
        assert_eq!(channel_to_freq(13), 2472);
        assert_eq!(channel_to_freq(14), 2484);
        assert_eq!(freq_to_channel(2437), 6);
        assert_eq!(freq_to_channel(2484), 14);
        assert_eq!(freq_to_channel(5180), 0);
    }
}
