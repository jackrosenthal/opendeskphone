//! Audio PCM devices and mixer controls.
//!
//! The card has three PCM devices, each mono, 16-bit, at the model's
//! [`Model::audio_rate`]: speaker (0), handset (1), headset (2).

use crate::{AudioPath, HalError, Model, Result};

/// One of the three PCM devices.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PcmDevice {
    Speaker,
    Handset,
    Headset,
}

impl PcmDevice {
    /// ALSA device number on the card.
    pub const fn index(self) -> u32 {
        match self {
            PcmDevice::Speaker => 0,
            PcmDevice::Handset => 1,
            PcmDevice::Headset => 2,
        }
    }
    /// The device behind an audio path.
    pub const fn for_path(path: AudioPath) -> Option<PcmDevice> {
        match path {
            AudioPath::None => None,
            AudioPath::Handset => Some(PcmDevice::Handset),
            AudioPath::Headset => Some(PcmDevice::Headset),
            AudioPath::Speaker => Some(PcmDevice::Speaker),
        }
    }
    /// Devices that cannot be open together: on the Edge B the speaker and
    /// the handset, which share a microphone input; on the VVX the handset
    /// and the headset, on the T5x all three, which share one PCM device,
    /// and elsewhere the speaker and the headset, which share an APM
    /// channel.
    pub const fn conflicts_with(self, other: PcmDevice, model: Model) -> bool {
        use PcmDevice::*;
        match model.family() {
            opendeskphone_state::Family::EdgeB => {
                matches!((self, other), (Speaker, Handset) | (Handset, Speaker))
            }
            opendeskphone_state::Family::Vvx => {
                matches!((self, other), (Handset, Headset) | (Headset, Handset))
            }
            opendeskphone_state::Family::T5x => self.index() != other.index(),
            _ => matches!((self, other), (Speaker, Headset) | (Headset, Speaker)),
        }
    }
}

/// Stream parameters.  Samples are always mono `i16` at [`Audio::rate`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PcmConfig {
    /// Frames per period (per `read`/`write` in the audio loop).
    pub period_frames: u32,
    /// Periods in the ring buffer.
    pub periods: u32,
    /// Open the capture direction.
    pub capture: bool,
    /// Open the playback direction.
    pub playback: bool,
}

impl PcmConfig {
    /// Duplex with 5 ms periods (the DSP frame) for `model`, and 40 ms of
    /// buffer: playback starts with 20 ms queued (two ticks of the audio
    /// loop), and capture holds up to four ticks while the loop is late.
    pub fn voice(model: Model) -> PcmConfig {
        PcmConfig {
            period_frames: model.audio_rate() / 200,
            periods: 8,
            capture: true,
            playback: true,
        }
    }
}

/// An open PCM device (one or both directions).
pub trait Pcm: Send {
    /// The configuration in force (the driver may adjust the request).
    fn config(&self) -> PcmConfig;
    /// Reads captured samples, blocking until `buf` is full.  With
    /// `period_frames` samples this paces the audio loop.
    /// [`crate::HalError::Xrun`] on overrun: call [`Pcm::recover`].
    fn read(&mut self, buf: &mut [i16]) -> Result<()>;
    /// Queues samples for playback, blocking while the buffer is full.
    /// [`crate::HalError::Xrun`] on underrun: call [`Pcm::recover`].
    fn write(&mut self, buf: &[i16]) -> Result<()>;
    /// Restarts the streams after an xrun.
    fn recover(&mut self) -> Result<()>;
    /// Playback frames queued and not yet played.
    fn playback_delay(&mut self) -> Result<u32>;
}

/// A mixer control.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ControlInfo {
    pub name: String,
    pub kind: ControlKind,
    /// Number of values (channels).
    pub count: u32,
    pub min: i32,
    pub max: i32,
    /// Item names of an enumerated control.
    pub items: Vec<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ControlKind {
    Boolean,
    Integer,
    Enumerated,
    Other,
}

/// Mixer controls, addressed by name (gains, sidetone, mic mute).
pub trait Mixer: Send {
    fn controls(&mut self) -> Result<Vec<ControlInfo>>;
    fn get(&mut self, name: &str) -> Result<Vec<i32>>;
    /// Sets all values of a control; a single value is applied to every
    /// channel.
    fn set(&mut self, name: &str, values: &[i32]) -> Result<()>;
    /// Selects an enumerated control's item by name.
    fn set_item(&mut self, name: &str, item: &str) -> Result<()> {
        let index = self
            .controls()?
            .into_iter()
            .find(|c| c.name == name)
            .and_then(|c| c.items.iter().position(|i| i == item))
            .ok_or_else(|| HalError::Invalid(format!("no item {item:?} of control {name:?}")))?;
        self.set(name, &[index as i32])
    }
}

/// Name of the ALSA card that carries Bluetooth headset audio: the D65's,
/// the VVX 600's, or the T5x series'.
pub const fn bluetooth_card(model: Model) -> &'static str {
    match model.family() {
        opendeskphone_state::Family::Vvx => "VVX Bluetooth",
        opendeskphone_state::Family::T5x => "Yealink T5x Bluetooth",
        _ => "Digium Bluetooth",
    }
}
/// Sample rate of the Bluetooth voice device.
pub const fn bluetooth_rate(wideband: bool) -> u32 {
    if wideband { 16_000 } else { 8_000 }
}

/// The sound card.
pub trait Audio: Send {
    /// Native sample rate in Hz.
    fn rate(&self) -> u32;
    /// Opens a device.  Fails with [`crate::HalError::Invalid`] if a
    /// conflicting device is open.
    fn open(&mut self, device: PcmDevice, config: PcmConfig) -> Result<Box<dyn Pcm>>;
    /// Opens the Bluetooth headset's voice device: the card named
    /// [`bluetooth_card`] (D65, VVX 600, T5x), mono, 16-bit, at
    /// [`bluetooth_rate`] (`wideband` on the T5x only).  It
    /// carries the headset's microphone and earpiece while the Bluetooth
    /// voice link is up.  Other models and backends have none.
    ///
    /// On the D80 there is no such card: the voice processor exchanges
    /// the audio with the Bluetooth module itself.  This opens the phone's
    /// own device, at [`Audio::rate`], with the voice processor on its
    /// Bluetooth path, exchanging audio with the module at 8 kHz, or with
    /// `wideband` (a wide-band speech link) at 16 kHz.
    fn open_bluetooth(&mut self, _config: PcmConfig, _wideband: bool) -> Result<Box<dyn Pcm>> {
        Err(crate::HalError::Unsupported("Bluetooth audio"))
    }
    fn mixer(&mut self) -> Result<Box<dyn Mixer>>;
}

/// Per-model analog and digital gains for one device, from the stock
/// kernels' board table (`BCMRING_CUSTOM_halaudio_dev_list`).  The mainline
/// driver does not apply these; userspace does, with
/// [`apply_board_gains`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BoardGains {
    /// APM channel: 0 or 1.
    pub channel: u8,
    /// Output driver port: `false` A, `true` B.  (The microphone input
    /// follows the same port and is selected by the card's routing.)
    pub port_b: bool,
    /// Microphone PGA gain in dB (0..=42).
    pub mic_db: i8,
    /// Output driver gain in dB (-21..=0, steps of 3).
    pub out_db: i8,
    /// ADC digital gain in dB.
    pub capture_digital_db: i8,
    /// DAC digital gain in dB.
    pub playback_digital_db: i8,
    /// Sidetone in dB, or `None` for off.
    pub sidetone_db: Option<i8>,
}

/// The board-table gains for a model and device.
///
/// The VVX's are the stock phone application's defaults on the VVX 400,
/// which set the microphone's gain again when a path opens (to +27 dB from
/// +18 for the speakerphone, to +28 from +31 for the handset and the
/// headset): these are the gains a path opens with.  Where the handset has
/// a path of its own, port B of the headset's channel, stock's output
/// control is a step higher than the headset's.  Each model's analog
/// offsets ([`VvxVoice`](opendeskphone_state::VvxVoice)) apply as their
/// difference from the VVX 400's, in dB: the receive offset to the DAC's
/// digital gain, the transmit offset to the microphone's, and the sidetone
/// offset to the sidetone.
pub fn board_gains(model: Model, device: PcmDevice) -> BoardGains {
    let new = matches!(model.family(), opendeskphone_state::Family::New);
    let g = |channel, port_b, mic_db, out_db, playback_digital_db, sidetone_db| BoardGains {
        channel,
        port_b,
        mic_db,
        out_db,
        capture_digital_db: 0,
        playback_digital_db,
        sidetone_db,
    };
    if let (Some(voice), Some(base)) = (model.vvx_voice(), Model::Vvx400.vvx_voice()) {
        let of = |p: &opendeskphone_state::VvxPaths| match device {
            PcmDevice::Handset => p.handset,
            PcmDevice::Headset => p.headset,
            PcmDevice::Speaker => p.handsfree,
        };
        let rx = of(&voice.analog_rx_db) - of(&base.analog_rx_db);
        let tx = of(&voice.analog_tx_db) - of(&base.analog_tx_db);
        let sidetone = |i: usize| Some(-18 + voice.sidetone_db[i] - base.sidetone_db[i]);
        let port_b = voice.setup.handset_port_b();
        return match device {
            PcmDevice::Speaker => g(0, false, 27 + tx, -6, rx, None),
            PcmDevice::Handset if port_b => g(1, true, 28 + tx, 0, rx, sidetone(0)),
            PcmDevice::Handset => g(1, false, 28 + tx, -3, rx, sidetone(0)),
            PcmDevice::Headset => g(1, false, 28 + tx, -3, rx, sidetone(1)),
        };
    }
    match (device, new) {
        (PcmDevice::Handset, false) => g(0, false, 26, -3, 0, Some(-25)),
        (PcmDevice::Handset, true) => g(0, false, 21, -9, 0, Some(-22)),
        (PcmDevice::Headset, false) => g(1, false, 30, -15, -3, Some(-15)),
        (PcmDevice::Headset, true) => g(1, true, 30, -9, 0, Some(-15)),
        (PcmDevice::Speaker, true) => g(1, false, 28, -12, 0, None),
        (PcmDevice::Speaker, false) => match model {
            Model::D45 => g(1, true, 33, -12, 0, None),
            Model::D50 => g(1, false, 33, -15, 0, None),
            Model::D70 => g(1, true, 35, -15, 0, None),
            _ => g(1, false, 33, -12, 0, None),
        },
    }
}

/// Offset of the driver's digital gain controls: value = dB + 50
/// (range -50..=+18 dB).
pub const DIGITAL_GAIN_OFFSET: i32 = 50;

/// Control value of an "Out" volume for a gain in dB (-21..=0 dB in 3 dB
/// steps map to 0..=7).
pub fn out_volume_value(db: i8) -> i32 {
    ((db as i32 + 21) / 3).clamp(0, 7)
}

/// Writes a device's board-table gains to the card's mixer controls
/// (`bcmring-apm` names).  Call when a path is opened.  `out_adjust_db`
/// shifts the output driver gain for the user's volume setting, in dB.
pub fn apply_board_gains(
    mixer: &mut dyn Mixer,
    model: Model,
    device: PcmDevice,
    out_adjust_db: i8,
) -> Result<()> {
    let g = board_gains(model, device);
    let ch = g.channel;
    let port = if g.port_b { 'B' } else { 'A' };
    mixer.set(&format!("CH{ch} Mic Capture Volume"), &[g.mic_db as i32])?;
    mixer.set(
        &format!("CH{ch} Digital Capture Volume"),
        &[DIGITAL_GAIN_OFFSET + g.capture_digital_db as i32],
    )?;
    mixer.set(
        &format!("CH{ch} Digital Playback Volume"),
        &[DIGITAL_GAIN_OFFSET + g.playback_digital_db as i32],
    )?;
    mixer.set(
        &format!("CH{ch} Out {port} Playback Volume"),
        &[out_volume_value(g.out_db.saturating_add(out_adjust_db))],
    )?;
    match g.sidetone_db {
        Some(db) => {
            mixer.set(
                &format!("CH{ch} Sidetone Volume"),
                &[DIGITAL_GAIN_OFFSET + db as i32],
            )?;
            mixer.set(&format!("CH{ch} Sidetone Switch"), &[1])?;
        }
        None => mixer.set(&format!("CH{ch} Sidetone Switch"), &[0])?,
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_speaker_shares_the_handset_on_the_edge_b_and_the_headset_elsewhere() {
        use PcmDevice::*;
        assert!(Speaker.conflicts_with(Handset, Model::B10));
        assert!(Handset.conflicts_with(Speaker, Model::B20));
        assert!(!Speaker.conflicts_with(Headset, Model::B30));
        assert!(Speaker.conflicts_with(Headset, Model::D60));
        assert!(Headset.conflicts_with(Speaker, Model::D40));
        assert!(!Handset.conflicts_with(Speaker, Model::D60));
    }

    #[test]
    fn a_separate_handset_is_on_port_b() {
        assert!(board_gains(Model::Vvx410, PcmDevice::Handset).port_b);
        assert!(!board_gains(Model::Vvx410, PcmDevice::Headset).port_b);
        assert!(!board_gains(Model::Vvx400, PcmDevice::Handset).port_b);
    }

    #[test]
    fn vvx_analog_offsets_apply_from_the_vvx_400_s() {
        assert_eq!(
            board_gains(Model::Vvx400, PcmDevice::Handset),
            board_gains(Model::Vvx300, PcmDevice::Handset)
        );
        let g = board_gains(Model::Vvx410, PcmDevice::Handset);
        assert_eq!((g.playback_digital_db, g.mic_db), (-11, 28));
        let g = board_gains(Model::Vvx350, PcmDevice::Speaker);
        assert_eq!((g.playback_digital_db, g.mic_db), (2, 20));
        assert_eq!(
            board_gains(Model::Vvx500, PcmDevice::Headset).sidetone_db,
            Some(-29)
        );
    }

    #[test]
    fn the_t5x_has_one_path_at_a_time() {
        use PcmDevice::*;
        for (a, b) in [(Speaker, Handset), (Handset, Headset), (Headset, Speaker)] {
            assert!(a.conflicts_with(b, Model::T54W) && b.conflicts_with(a, Model::T57));
        }
    }

    #[test]
    fn the_handset_shares_the_headset_on_the_vvx() {
        use PcmDevice::*;
        assert!(Handset.conflicts_with(Headset, Model::Vvx400));
        assert!(Headset.conflicts_with(Handset, Model::Vvx410));
        assert!(!Speaker.conflicts_with(Headset, Model::Vvx400));
        assert!(!Speaker.conflicts_with(Handset, Model::Vvx300));
    }
}
