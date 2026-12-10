/// Voice codecs (plan section 8).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum Codec {
    Pcmu,
    Pcma,
    G722,
    G723,
    G726_16,
    G726_24,
    G726_32,
    G726_40,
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
            Codec::G723 => "G723",
            Codec::G726_16 => "G726-16",
            Codec::G726_24 => "G726-24",
            Codec::G726_32 => "G726-32",
            Codec::G726_40 => "G726-40",
            Codec::G729 => "G729",
            Codec::Ilbc => "iLBC",
            Codec::Opus => "opus",
            Codec::L16 => "L16",
            Codec::L16Wide => "L16-256",
        }
    }

    /// The codec a configuration names: a [`Codec::name`] in any case, or
    /// one of stock's other spellings (`ULAW`, `G711A`, `G726`, `G729A`, and
    /// so on).
    pub fn from_name(name: &str) -> Option<Codec> {
        const ALIASES: &[(&str, Codec)] = &[
            ("ULAW", Codec::Pcmu),
            ("G711U", Codec::Pcmu),
            ("ALAW", Codec::Pcma),
            ("G711A", Codec::Pcma),
            ("G723.1", Codec::G723),
            ("G726", Codec::G726_32),
            ("G729A", Codec::G729),
        ];
        const ALL: &[Codec] = &[
            Codec::Pcmu,
            Codec::Pcma,
            Codec::G722,
            Codec::G723,
            Codec::G726_16,
            Codec::G726_24,
            Codec::G726_32,
            Codec::G726_40,
            Codec::G729,
            Codec::Ilbc,
            Codec::Opus,
            Codec::L16,
            Codec::L16Wide,
        ];
        let name = name.trim();
        ALL.iter()
            .copied()
            .find(|c| c.name().eq_ignore_ascii_case(name))
            .or_else(|| {
                ALIASES
                    .iter()
                    .find(|(a, _)| a.eq_ignore_ascii_case(name))
                    .map(|(_, c)| *c)
            })
    }
}
