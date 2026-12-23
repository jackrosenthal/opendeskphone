//! How the stock application of each Polycom VVX drives the voice DSP and
//! the audio codec, as `polyapp` of Poly UC Software 5.9.8 does it
//! ([`Model::vvx_voice`](crate::Model::vvx_voice)).

/// How the handset reaches the audio front end: the setup type that
/// `polyapp` gives its codec driver.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VvxSetup {
    /// Type 0: the handset on a path of its own, channel 1 port B.
    SeparateHandset,
    /// Type 1: the handset on the headset's channel 1 port A, which GPIO 3
    /// switches between the jacks.
    SharedHandset,
    /// Type 2: as type 0, with the speaker amplifier's enable on GPIO 42.
    SeparateHandsetAmpGpio42,
}

impl VvxSetup {
    pub const fn handset_port_b(self) -> bool {
        !matches!(self, VvxSetup::SharedHandset)
    }
}

/// A value in dB for each of the three paths.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VvxPaths {
    pub handset: i8,
    pub headset: i8,
    pub handsfree: i8,
}

/// The facts that differ between models.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VvxVoice {
    pub setup: VvxSetup,
    /// The index that selects the acoustic path's built-in equalizers.
    /// Open Desk Phone sends no equalizer.
    pub eq_platform: u8,
    /// The rate of the acoustic path and of the sound card.
    pub rate: u32,
    /// The DSP image's LCC clients.
    pub clients: &'static [u16],
    /// The image decodes G.722; otherwise the ARM decodes G.722.
    pub dsp_g722_decode: bool,
    /// Added to each path's digital transmit gain.
    pub tx_offset_db: VvxPaths,
    /// Added to each path's analog receive and transmit gains, and to the
    /// sidetone of the handset (`[0]`) and the headset (`[1]`).
    pub analog_rx_db: VvxPaths,
    pub analog_tx_db: VvxPaths,
    pub sidetone_db: [i8; 2],
    /// The acoustic path's highest frequency with 1, 2, 3, and 4 or more
    /// calls, where the count caps the call's own.
    pub bandwidth_caps_hz: [Option<u32>; 4],
    /// The default DSP image's file in `/lib/firmware`.
    pub firmware: &'static str,
    /// The Opus image's, which runs Opus in place of G.729 and iLBC.
    pub opus_firmware: Option<&'static str>,
}

impl VvxVoice {
    /// The acoustic path's highest frequency for calls whose codecs reach
    /// `hz`.
    pub fn bandwidth(&self, hz: u32, calls: usize) -> u32 {
        match calls.checked_sub(1) {
            Some(i) => self.bandwidth_caps_hz[i.min(3)].map_or(hz, |cap| hz.min(cap)),
            None => hz,
        }
    }
}

const fn paths(handset: i8, headset: i8, handsfree: i8) -> VvxPaths {
    VvxPaths {
        handset,
        headset,
        handsfree,
    }
}

/// The VVX 300 and 400 families, the VVX 101, 201, and 150.
const GEN1: VvxVoice = VvxVoice {
    setup: VvxSetup::SeparateHandset,
    eq_platform: 4,
    rate: 16_000,
    clients: &[1, 10, 11, 12, 13],
    dsp_g722_decode: true,
    tx_offset_db: paths(7, 12, 10),
    analog_rx_db: paths(-11, -4, -6),
    analog_tx_db: paths(12, 12, 24),
    sidetone_db: [-15, -21],
    bandwidth_caps_hz: [Some(7000), Some(5000), Some(3600), Some(3600)],
    firmware: "polycom-vpm-eb0a0804.bin",
    opus_firmware: None,
};

/// The VVX 301 family, 250, 350, 450, 500, and 600.
const GEN2: VvxVoice = VvxVoice {
    clients: &[1, 10, 11, 12, 15],
    dsp_g722_decode: false,
    bandwidth_caps_hz: [None, Some(11000), Some(5000), Some(3600)],
    firmware: "polycom-vpm-73192830.bin",
    opus_firmware: Some("polycom-vpm-b59f2691.bin"),
    ..GEN1
};

pub(crate) const VVX400: VvxVoice = VvxVoice {
    setup: VvxSetup::SharedHandset,
    analog_rx_db: paths(0, 0, -6),
    ..GEN1
};
pub(crate) const VVX300: VvxVoice = VvxVoice {
    eq_platform: 3,
    ..VVX400
};
pub(crate) const VVX410: VvxVoice = GEN1;
pub(crate) const VVX310: VvxVoice = VvxVoice {
    eq_platform: 3,
    ..VVX410
};
pub(crate) const VVX101: VvxVoice = VvxVoice {
    eq_platform: 5,
    analog_rx_db: paths(-7, -4, -6),
    analog_tx_db: paths(16, 12, 23),
    firmware: "polycom-vpm-6f6e5988.bin",
    ..GEN1
};
pub(crate) const VVX201: VvxVoice = VvxVoice {
    eq_platform: 6,
    analog_rx_db: paths(-12, -4, -6),
    ..VVX101
};
pub(crate) const VVX150: VvxVoice = VvxVoice {
    eq_platform: 7,
    tx_offset_db: paths(7, 12, 17),
    analog_rx_db: paths(-7, -4, -3),
    analog_tx_db: paths(16, 12, 18),
    firmware: "polycom-vpm-00b9ee00.bin",
    ..GEN1
};
pub(crate) const VVX401: VvxVoice = VvxVoice {
    tx_offset_db: paths(7, 12, 12),
    analog_rx_db: paths(-10, -4, -6),
    analog_tx_db: paths(15, 12, 24),
    ..GEN2
};
pub(crate) const VVX301: VvxVoice = VvxVoice {
    eq_platform: 3,
    tx_offset_db: paths(7, 13, 11),
    analog_rx_db: paths(-10, -2, -6),
    ..VVX401
};
pub(crate) const VVX250: VvxVoice = VvxVoice {
    eq_platform: 8,
    analog_rx_db: paths(-7, -4, -4),
    analog_tx_db: paths(15, 12, 25),
    firmware: "polycom-vpm-0233d5c9.bin",
    opus_firmware: Some("polycom-vpm-6b32be49.bin"),
    ..GEN2
};
pub(crate) const VVX350: VvxVoice = VvxVoice {
    eq_platform: 9,
    tx_offset_db: paths(7, 12, 21),
    analog_tx_db: paths(15, 12, 17),
    firmware: "polycom-vpm-39dcfee0.bin",
    opus_firmware: Some("polycom-vpm-db0e2c90.bin"),
    ..VVX250
};
pub(crate) const VVX450: VvxVoice = VvxVoice {
    eq_platform: 10,
    tx_offset_db: paths(7, 12, 22),
    analog_rx_db: paths(-7, -4, -5),
    analog_tx_db: paths(15, 12, 16),
    firmware: "polycom-vpm-39dcfee0.bin",
    opus_firmware: Some("polycom-vpm-db0e2c90.bin"),
    ..GEN2
};
pub(crate) const VVX500: VvxVoice = VvxVoice {
    setup: VvxSetup::SeparateHandsetAmpGpio42,
    eq_platform: 0,
    rate: 48_000,
    tx_offset_db: paths(10, 12, 9),
    analog_rx_db: paths(0, 0, -6),
    analog_tx_db: paths(9, 12, 24),
    sidetone_db: [-26, -32],
    firmware: "polycom-vpm-2ada8b0b.bin",
    opus_firmware: Some("polycom-vpm-9022055a.bin"),
    ..GEN2
};
pub(crate) const VVX600: VvxVoice = VvxVoice {
    eq_platform: 2,
    tx_offset_db: paths(7, 12, 9),
    analog_rx_db: paths(0, 0, -7),
    firmware: "polycom-vpm-8042658e.bin",
    opus_firmware: Some("polycom-vpm-faa04e7c.bin"),
    ..VVX500
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn calls_cap_the_bandwidth() {
        assert_eq!(VVX400.bandwidth(7000, 1), 7000);
        assert_eq!(VVX400.bandwidth(7000, 2), 5000);
        assert_eq!(VVX400.bandwidth(4000, 2), 4000);
        assert_eq!(VVX400.bandwidth(7000, 6), 3600);
        assert_eq!(VVX401.bandwidth(7000, 1), 7000);
        assert_eq!(VVX401.bandwidth(7000, 3), 5000);
        assert_eq!(VVX401.bandwidth(7000, 0), 7000);
    }
}
