//! The user agent's configuration.

use crate::{AccountId, Codec, SrtpMode, Transport};
use alloc::string::String;
use alloc::vec::Vec;
use core::net::IpAddr;

/// One `host_primary` / `host_alternate` record.  Stock keeps these
/// host-specific; credentials fall back host, then account.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HostConfig {
    pub server: String,
    /// 0: the transport's default (or SRV, when the resolver does it).
    pub port: u16,
    pub transport: Transport,
    /// Registration lifetime requested (`reregister`); stock default 300.
    pub expires_secs: u32,
    /// Wait before retrying a failed registration; stock default 20.
    pub retry_secs: u32,
    /// Failed attempts on this host before trying the other one.
    pub num_retries: u32,
    /// `media_encryption`: SDES SRTP with this host.
    pub srtp: SrtpMode,
    /// Host-level overrides of the account's credentials.
    pub auth_user: Option<String>,
    pub password: Option<String>,
}

impl HostConfig {
    pub fn new(server: impl Into<String>) -> Self {
        HostConfig {
            server: server.into(),
            port: 0,
            transport: Transport::Udp,
            expires_secs: 300,
            retry_secs: 20,
            num_retries: 3,
            srtp: SrtpMode::Off,
            auth_user: None,
            password: None,
        }
    }

    pub fn effective_port(&self) -> u16 {
        match (self.port, self.transport) {
            (0, Transport::Tls) => 5061,
            (0, _) => 5060,
            (p, _) => p,
        }
    }
}

/// One SIP account.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AccountConfig {
    pub id: AccountId,
    /// Stock `account id` attribute.
    pub config_id: String,
    pub label: String,
    pub display_name: String,
    /// SIP user part (`username`).
    pub user: String,
    /// `authname`; empty falls back to `user`.
    pub auth_user: String,
    pub password: String,
    pub primary: HostConfig,
    pub alternate: Option<HostConfig>,
    /// `host:port` of an outbound proxy, or empty.
    pub outbound_proxy: String,
    pub voicemail_number: String,
    /// Register at all (`register="1"`).
    pub register: bool,
    /// Subscribe to `message-summary` (unsolicited MWI is always accepted).
    pub mwi_subscribe: bool,
    /// `mwi_subscription_uri`; empty means the account's own address.
    pub mwi_uri: String,
    /// This account's registrar is the DPMA server.
    pub dpma: bool,
}

impl AccountConfig {
    pub fn new(
        id: AccountId,
        user: impl Into<String>,
        password: impl Into<String>,
        server: impl Into<String>,
    ) -> Self {
        let user = user.into();
        AccountConfig {
            id,
            config_id: user.clone(),
            label: user.clone(),
            display_name: String::new(),
            user,
            auth_user: String::new(),
            password: password.into(),
            primary: HostConfig::new(server),
            alternate: None,
            outbound_proxy: String::new(),
            voicemail_number: String::new(),
            register: true,
            mwi_subscribe: true,
            mwi_uri: String::new(),
            dpma: false,
        }
    }

    /// The primary host, or the alternate one.
    pub fn host(&self, alt: bool) -> &HostConfig {
        match (&self.alternate, alt) {
            (Some(a), true) => a,
            _ => &self.primary,
        }
    }

    /// The digest user name and password for a host.
    pub fn credentials(&self, alt: bool) -> (String, String) {
        let h = self.host(alt);
        let user = h
            .auth_user
            .clone()
            .filter(|u| !u.is_empty())
            .unwrap_or_else(|| {
                if self.auth_user.is_empty() {
                    self.user.clone()
                } else {
                    self.auth_user.clone()
                }
            });
        let pass = h
            .password
            .clone()
            .filter(|p| !p.is_empty())
            .unwrap_or_else(|| self.password.clone());
        (user, pass)
    }
}

#[cfg(feature = "config")]
mod from_view {
    use super::{AccountConfig, HostConfig, LocalCalls};
    use crate::{AccountId, SrtpMode};
    use alloc::format;
    use opendeskphone_config::view;

    impl From<&view::Host> for HostConfig {
        /// A registration lifetime or retry wait of zero is the default.
        fn from(h: &view::Host) -> Self {
            let mut out = HostConfig::new(h.server.clone());
            out.port = h.port;
            out.transport = h.transport;
            if h.reregister != 0 {
                out.expires_secs = h.reregister;
            }
            if h.retry != 0 {
                out.retry_secs = h.retry;
            }
            if let Some(n) = h.num_retries {
                out.num_retries = n;
            }
            out.srtp = if h.srtp {
                SrtpMode::Required
            } else {
                SrtpMode::Off
            };
            out.auth_user = h.authname.clone();
            out.password = h.password.clone();
            out
        }
    }

    impl LocalCalls {
        /// `sip.accept_local_calls`.
        pub fn from_view(s: &view::SipSettings) -> Self {
            match s.accept_local_calls.as_str() {
                "host" => LocalCalls::Servers,
                "none" => LocalCalls::Refused,
                _ => LocalCalls::Any,
            }
        }
    }

    impl AccountConfig {
        /// Account `a` as `id`; `None` when it is disabled or names no
        /// primary host.
        pub fn from_view(id: AccountId, a: &view::Account) -> Option<Self> {
            let primary = a.primary.as_ref().filter(|_| a.enabled)?;
            let pick =
                |first: &str, second: &str| if first.is_empty() { second } else { first }.into();
            Some(AccountConfig {
                id,
                config_id: a.account_id.clone(),
                label: pick(&a.line_label, &a.username),
                display_name: pick(&a.caller_id, &a.display),
                user: a.username.clone(),
                auth_user: a.authname.clone(),
                password: a.password.clone(),
                primary: primary.into(),
                alternate: a.alternate.as_ref().map(HostConfig::from),
                outbound_proxy: match (&a.outbound_proxy, a.outbound_port) {
                    (Some(p), Some(port)) if port != 0 => format!("{p}:{port}"),
                    (Some(p), _) => p.clone(),
                    (None, _) => Default::default(),
                },
                voicemail_number: a.voicemail.clone().unwrap_or_default(),
                register: a.register,
                mwi_subscribe: a
                    .needs_mwi_subscription
                    .or(primary.need_mwi_subscription)
                    .unwrap_or(true),
                mwi_uri: a
                    .mwi_subscription_uri
                    .clone()
                    .or(primary.mwi_subscription_uri.clone())
                    .unwrap_or_default(),
                dpma: a.kind.eq_ignore_ascii_case("dpma"),
            })
        }
    }
}

/// TLS client policy.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TlsConfig {
    /// PEM bundle of trusted roots (stock `/nvdata/certs`).  With
    /// `verify` set and no roots, every TLS connection fails.
    pub roots_pem: Vec<u8>,
    /// Check the server certificate against `roots_pem` and its name.
    /// Stock's default is not to; see `docs/device-identity-trust.md`.
    pub verify: bool,
    /// With `verify`: refuse a server whose certificate matches its name
    /// only through a wildcard (stock `tls_allow_wildcard_certs` off; RFC
    /// 5922 section 7.2 does not allow such certificates for SIP).
    pub refuse_wildcard_certs: bool,
    /// Certificate (DER) and PKCS#8 private key (DER) presented to peers
    /// that connect to our TLS port.  Empty: no TLS listener.
    pub server_cert_der: Vec<u8>,
    pub server_key_der: Vec<u8>,
}

/// One enabled codec, in preference order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CodecPref {
    pub codec: Codec,
    /// Packetization in milliseconds.
    pub ptime: u16,
}

/// A watched contact: a `presence` subscription.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Watch {
    /// Names the contact in [`crate::UaEvent::Presence`] and
    /// [`crate::UaEvent::Watching`].
    pub id: String,
    pub account: AccountId,
    /// The user part or full URI to SUBSCRIBE to.
    pub target: String,
}

/// See [`UaConfig::lent_ports`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LentPorts {
    /// UDP and TCP.
    pub sip: u16,
    /// TLS.
    pub sips: u16,
}

/// Everything the user agent needs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UaConfig {
    pub user_agent: String,
    /// The phone's address, for Via, Contact, and SDP.
    pub local_ip: IpAddr,
    /// The ports at `local_ip` for Via and Contact, when another host
    /// receives for the phone there; else the ports the phone listens on.
    pub lent_ports: Option<LentPorts>,
    pub accounts: Vec<AccountConfig>,
    pub watch: Vec<Watch>,
    pub tls: TlsConfig,
    /// SIP over UDP: off, the user agent drops the datagrams that arrive
    /// and sends none.
    pub udp: bool,
    /// Seconds between UDP keepalives to each registrar; 0 turns them off.
    pub udp_keepalive_secs: u32,
    /// Seconds between keepalives (a double CRLF, RFC 5626) on each open
    /// TCP or TLS connection, ours or the peer's; 0 turns them off.
    pub stream_keepalive_secs: u32,
    /// The expiry asked for in a `message-summary` SUBSCRIBE (presence
    /// subscriptions ask for stock's 600 seconds).
    pub subscribe_expires_secs: u32,
    /// Session timers (RFC 4028): offer and accept them.
    pub session_timers: bool,
    /// The session interval we ask for, and the smallest we accept.
    pub session_expires_secs: u32,
    pub min_se_secs: u32,
    /// Port to accept SIP over TCP on, when an account uses TCP.
    pub tcp_port: Option<u16>,
    /// Port to accept SIP over TLS on, when an account uses TLS and
    /// [`TlsConfig`] has a server certificate.
    pub tls_port: Option<u16>,
    pub local_calls: LocalCalls,
}

/// Which calls the user agent takes besides those from the server of an
/// account that registers (stock `accept_local_calls`); it refuses the
/// rest with 403.  A call comes from its top Via's address.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum LocalCalls {
    #[default]
    Any,
    /// Also from the servers and outbound proxies of accounts that do not
    /// register.
    Servers,
    Refused,
}

impl UaConfig {
    pub fn new(user_agent: impl Into<String>, local_ip: IpAddr) -> Self {
        UaConfig {
            user_agent: user_agent.into(),
            local_ip,
            lent_ports: None,
            accounts: Vec::new(),
            watch: Vec::new(),
            tls: TlsConfig::default(),
            udp: true,
            udp_keepalive_secs: 30,
            // odp-smol's TCP drops a connection after 60 s without a
            // segment from the other side.
            stream_keepalive_secs: 30,
            subscribe_expires_secs: 3600,
            session_timers: true,
            session_expires_secs: 1800,
            min_se_secs: 90,
            tcp_port: None,
            tls_port: None,
            local_calls: LocalCalls::Any,
        }
    }
}

#[cfg(all(test, feature = "config"))]
mod tests {
    use super::*;
    use opendeskphone_config::pb::{self, Fields as _};
    use opendeskphone_config::view;

    #[test]
    fn from_view() {
        let mut c = pb::Config::default();
        for (path, value) in [
            ("accounts.1.username", "100"),
            ("accounts.1.outbound_proxy", "proxy"),
            ("accounts.1.outbound_port", "0"),
            ("accounts.1.primary.server", "pbx"),
            ("accounts.1.primary.reregister_seconds", "0"),
            ("accounts.1.alternate.server", ""),
            ("accounts.2.username", "101"),
            ("accounts.2.enabled", "false"),
            ("accounts.2.primary.server", "pbx"),
        ] {
            c.set_path(path, value).unwrap();
        }
        let a = AccountConfig::from_view(AccountId(0), &view::account(&c, 0).unwrap()).unwrap();
        assert_eq!(a.outbound_proxy, "proxy");
        assert_eq!(a.primary.expires_secs, 300);
        assert_eq!(a.alternate, None);
        assert!(AccountConfig::from_view(AccountId(1), &view::account(&c, 1).unwrap()).is_none());
    }
}
