/// Index of a SIP account: 0-based.  On an ATA, the line number.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct AccountId(pub u8);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum Transport {
    #[default]
    Udp,
    Tcp,
    Tls,
}

/// SDES SRTP for an account's calls.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum SrtpMode {
    #[default]
    Off,
    /// Offers SRTP and falls back to RTP when the peer refuses it (488);
    /// answers whichever the peer offers.
    Optional,
    /// Offers and accepts only SRTP.
    Required,
}
