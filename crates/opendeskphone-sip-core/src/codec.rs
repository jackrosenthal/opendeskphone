/// Voice codecs (plan section 8).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum Codec {
    Pcmu,
    Pcma,
    G722,
    G726_32,
    G729,
    Ilbc,
    Opus,
    L16,
    L16Wide,
}

impl Codec {
    pub const fn name(self) -> &'static str {
        match self {
            Codec::Pcmu => "PCMU",
            Codec::Pcma => "PCMA",
            Codec::G722 => "G722",
            Codec::G726_32 => "G726-32",
            Codec::G729 => "G729",
            Codec::Ilbc => "iLBC",
            Codec::Opus => "opus",
            Codec::L16 => "L16",
            Codec::L16Wide => "L16-256",
        }
    }
}
