//! The desk phone's configuration.  Plain structs: the integrator maps
//! `opendeskphone-config`'s merged view onto these, so this crate does not
//! depend on the configuration crate.

use crate::config::{AccountConfig, CodecPref, LentPorts, LocalCalls, TlsConfig, UaConfig, Watch};
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use core::net::{IpAddr, Ipv4Addr};
use opendeskphone_state::{
    AccountId, Blink, Codec, Family, FirmwareVersion, LampColor, LampState, Model,
};

/// A BLF or rapid-dial item; with `subscribe`, a watched contact.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BlfConfig {
    /// Stable ID (the contact ID); becomes `BlfEntry::id`.
    pub id: String,
    pub label: String,
    /// What pressing the key dials.
    pub number: String,
    /// The user part or full URI to SUBSCRIBE to for `presence` (the
    /// contact's `subscribe_to`, e.g., `auto_hint_101`); empty: no
    /// subscription, plain rapid dial.
    pub subscribe: String,
    pub account: AccountId,
    /// A press while the contact rings picks the call up (the contact's
    /// `can_pickup_ringing`); otherwise it dials the contact, as in every
    /// other state.
    pub pickup_ringing: bool,
    /// The item's `location`, `index`, and `paging`, and whether it is a
    /// blank that only reserves its key (see [`crate::keys`]).
    pub location: BlfLocation,
    pub index: u8,
    pub paging: bool,
    pub blank: bool,
}

/// What to do with an incoming call that carries a server event name
/// (stock `<events><event id=".." action=".."/>`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EventAction {
    /// Answer without ringing (`auto_answer`, `auto_answer_now`).
    AutoAnswer,
    /// The call is an app's: hidden, and left for the app to answer.
    App,
    Reject,
}

/// A `<blf_item>`'s `location`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum BlfLocation {
    /// A line key.
    #[default]
    Main,
    /// The rapid-dial strip (D50, D70); on phones without one, the free
    /// line keys.
    Side,
    /// A key of an expansion module; watched here, shown there.
    Expansion,
}

/// What the message lamp shows (stock calls it the activity light and
/// takes these from `<activity_indicator>`).  When several apply, the later
/// field wins, as in stock, and the lamp is off when none does: a phone
/// with only held calls shows `new_vm` or nothing.  `None` leaves the lamp
/// to the fields before it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ActivityLamps {
    /// An account has new voicemail.
    pub new_vm: LampState,
    /// A call is alerting.
    pub ringing: Option<LampState>,
    /// A call is being dialed, is ringing at the far end, or is connected.
    pub active: Option<LampState>,
}

impl ActivityLamps {
    /// The values of the model's stock base configuration.
    pub fn for_model(model: Model) -> Self {
        match model.family() {
            Family::EdgeB => ActivityLamps {
                new_vm: LampState::solid(LampColor::Red),
                ringing: None,
                active: None,
            },
            // The lamp is red alone.
            Family::T5x => ActivityLamps {
                new_vm: LampState::blinking(LampColor::Red, Blink::Slow),
                ringing: Some(LampState::blinking(LampColor::Red, Blink::Fast)),
                active: None,
            },
            _ => ActivityLamps {
                new_vm: LampState::blinking(LampColor::Red, Blink::Slow),
                ringing: Some(LampState::blinking(LampColor::Green, Blink::Fast)),
                active: Some(LampState::solid(LampColor::Green)),
            },
        }
    }
}

/// Everything the service needs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SipConfig {
    pub model: Model,
    pub version: FirmwareVersion,
    /// The phone's address, for Via, Contact, and SDP.
    pub local_ip: IpAddr,
    /// See [`UaConfig::lent_ports`].
    pub lent_ports: Option<LentPorts>,
    /// Local UDP (and TCP source-independent) signaling port.  0 picks a
    /// free port (tests).
    pub local_port: u16,
    pub accounts: Vec<AccountConfig>,
    /// Enabled codecs in preference order.  Codecs the media engine
    /// reports unavailable are dropped at negotiation time.
    pub codecs: Vec<CodecPref>,
    /// Incoming calls treated specially by the event name they carry.
    /// Stock's base configuration has the one entry this starts with.
    pub events: Vec<(String, EventAction)>,
    /// The configured BLF and rapid-dial items, in configuration order.
    pub blf: Vec<BlfConfig>,
    /// Line keys page with the rapid-dial page (stock `page_linekeys`: on
    /// for the D65).
    pub page_line_keys: bool,
    pub activity: ActivityLamps,
    /// Seconds after a page change until the first page shows again
    /// (stock `blf_page_return_timeout`); 0: stay.
    pub blf_page_return_secs: u32,
    pub tls: TlsConfig,
    /// SIP over UDP.
    pub udp: bool,
    /// Seconds between UDP keepalives to each registrar (`udp_ka_interval`);
    /// 0 turns them off.
    pub udp_keepalive_secs: u32,
    /// Offer a second call while one is up (486 otherwise).
    pub call_waiting: bool,
    /// Calls that may exist at once.
    pub max_calls: usize,
    /// Answer `Call-Info: answer-after=0` / `Alert-Info: ...;info=alert-autoanswer`
    /// calls (intercom, paging) without ringing.
    pub allow_auto_answer: bool,
    /// Seconds a ringing call rings before the no-answer forward fires,
    /// when that forward is set.
    pub no_answer_secs: u16,
    /// Seconds an ended call lingers in the state before removal.
    pub ended_linger_secs: u16,
    /// Subscription lifetime requested for BLF and MWI.
    /// The expiry asked for in a `message-summary` SUBSCRIBE (presence
    /// subscriptions ask for stock's 600 seconds).
    pub subscribe_expires_secs: u32,
    /// The parking extension (stock `parking_lot_extension`); empty: the
    /// phone cannot park.
    pub park_extension: String,
    /// Park with a blind transfer to the parking extension (stock
    /// `parking_lot_enable_blind_transfer`).  Otherwise the parking
    /// extension is called as a consultation call, to be completed as an
    /// attended transfer.
    pub park_blind_transfer: bool,
    /// Session timers (RFC 4028): offer and accept them.
    pub session_timers: bool,
    /// The session interval we ask for, and the smallest we accept.
    pub session_expires_secs: u32,
    pub min_se_secs: u32,
    /// Act on a `check-sync` NOTIFY by fetching the configuration again
    /// (stock `enable_check_sync`).
    pub check_sync: bool,
    /// Port to accept SIP over TCP on (stock `transport_tcp_port`), when
    /// an account uses TCP.  `None`: do not listen.
    pub tcp_port: Option<u16>,
    /// Port to accept SIP over TLS on (stock `transport_tls_port`), when
    /// an account uses TLS and [`TlsConfig`] has a server certificate.
    pub tls_port: Option<u16>,
    pub local_calls: LocalCalls,
}

impl SipConfig {
    pub fn new(model: Model, local_ip: IpAddr) -> Self {
        SipConfig {
            model,
            version: FirmwareVersion::CURRENT,
            local_ip,
            lent_ports: None,
            local_port: 5060,
            accounts: Vec::new(),
            codecs: vec![
                CodecPref {
                    codec: Codec::G722,
                    ptime: 20,
                },
                CodecPref {
                    codec: Codec::Pcmu,
                    ptime: 20,
                },
                CodecPref {
                    codec: Codec::Pcma,
                    ptime: 20,
                },
                CodecPref {
                    codec: Codec::G726_32,
                    ptime: 20,
                },
            ],
            events: vec![("digium.incomingCall.voicemail".into(), EventAction::App)],
            blf: Vec::new(),
            page_line_keys: model == Model::D65,
            activity: ActivityLamps::for_model(model),
            blf_page_return_secs: 0,
            tls: TlsConfig::default(),
            udp: true,
            udp_keepalive_secs: 30,
            call_waiting: true,
            max_calls: 4,
            allow_auto_answer: true,
            no_answer_secs: 20,
            ended_linger_secs: 3,
            subscribe_expires_secs: 3600,
            park_extension: String::new(),
            park_blind_transfer: false,
            session_timers: true,
            session_expires_secs: 1800,
            min_se_secs: 90,
            check_sync: true,
            tcp_port: None,
            tls_port: None,
            local_calls: LocalCalls::Any,
        }
    }

    /// `Digium <model> <version>`: DPMA reads the model from the second
    /// word, and Asterisk adds `digium_presence` to presence documents
    /// for a User-Agent that names the vendor.
    pub fn user_agent(&self) -> String {
        self.model.user_agent(&self.version)
    }

    /// The accounts the model has room for.
    pub(crate) fn accounts(&self) -> &[AccountConfig] {
        let max = self.model.max_accounts() as usize;
        &self.accounts[..self.accounts.len().min(max)]
    }

    pub(crate) fn ua_config(&self) -> UaConfig {
        UaConfig {
            user_agent: self.user_agent(),
            local_ip: self.local_ip,
            lent_ports: self.lent_ports,
            accounts: self.accounts().to_vec(),
            watch: self
                .blf
                .iter()
                .filter(|b| !b.blank)
                .map(|b| Watch {
                    id: b.id.clone(),
                    account: b.account,
                    target: b.subscribe.clone(),
                })
                .collect(),
            tls: self.tls.clone(),
            udp: self.udp,
            udp_keepalive_secs: self.udp_keepalive_secs,
            stream_keepalive_secs: 30,
            subscribe_expires_secs: self.subscribe_expires_secs,
            session_timers: self.session_timers,
            session_expires_secs: self.session_expires_secs,
            min_se_secs: self.min_se_secs,
            tcp_port: self.tcp_port,
            tls_port: self.tls_port,
            local_calls: self.local_calls,
        }
    }
}

impl Default for SipConfig {
    fn default() -> Self {
        SipConfig::new(Model::D60, IpAddr::V4(Ipv4Addr::LOCALHOST))
    }
}
