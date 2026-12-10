//! The SIP accounts, codecs, and firmware entries of a configuration
//! document, and the attribute conventions of the stock schema.

use alloc::borrow::ToOwned;
use alloc::string::String;
use alloc::vec::Vec;
use core::str::FromStr;

use crate::xml::Element;

/// A stock boolean attribute value: `1`, `true`, `yes`, or `on`.
pub fn truthy(v: &str) -> bool {
    matches!(v.trim(), "1" | "true" | "yes" | "on")
}

/// Attribute `name`, or empty.
pub fn string(e: &Element, name: &str) -> String {
    e.attr(name).unwrap_or("").to_owned()
}

/// Attribute `name` when present and not empty.
pub fn opt(e: &Element, name: &str) -> Option<String> {
    e.attr(name).filter(|v| !v.is_empty()).map(str::to_owned)
}

/// Attribute `name` as a number.
pub fn num<T: FromStr>(e: &Element, name: &str) -> Option<T> {
    e.attr(name).and_then(|v| v.trim().parse().ok())
}

pub use opendeskphone_sip_core::Transport;

fn transport(v: Option<&str>) -> Transport {
    match v.map(str::to_ascii_lowercase).as_deref() {
        Some("tcp") => Transport::Tcp,
        Some("tls") => Transport::Tls,
        _ => Transport::Udp,
    }
}

/// A `host_primary` or `host_alternate` record of an account.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct Host {
    pub server: String,
    pub port: u16,
    pub transport: Transport,
    /// For example, `sdes`.
    pub media_encryption: Option<String>,
    /// Registration lifetime in seconds (stock default 300).
    pub reregister: u32,
    /// Seconds between registration retries (stock default 20).
    pub retry: u32,
    pub num_retries: Option<u32>,
    /// Host-specific credentials; `None` falls back to the account's.
    pub authname: Option<String>,
    pub password: Option<String>,
    pub mwi_subscription_uri: Option<String>,
    pub need_mwi_subscription: Option<bool>,
}

/// A SIP account (`<accounts><account .../></accounts>`).
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct Account {
    /// Position in the line keys, from `index` (0-based) or document order.
    pub index: u32,
    pub account_id: String,
    pub username: String,
    /// Authentication name: `authname`, else `username`.
    pub authname: String,
    pub password: String,
    pub passcode: String,
    pub caller_id: String,
    pub number: String,
    pub display: String,
    pub line_label: String,
    pub dial_plan: Option<String>,
    pub register: bool,
    /// `status="1"` means the account is enabled.
    pub enabled: bool,
    pub kind: String,
    pub outbound_proxy: Option<String>,
    pub outbound_port: Option<u16>,
    pub plar_number: Option<String>,
    pub subscription_extension: Option<String>,
    pub visual_voicemail: bool,
    pub voicemail: Option<String>,
    pub needs_mwi_subscription: Option<bool>,
    pub mwi_subscription_uri: Option<String>,
    pub primary: Option<Host>,
    pub alternate: Option<Host>,
    /// The account element, for attributes and children not modeled here.
    pub raw: Element,
}

fn host(e: &Element, account: &Element) -> Host {
    Host {
        server: string(e, "server"),
        port: num(e, "port").unwrap_or(match transport(e.attr("transport")) {
            Transport::Tls => 5061,
            _ => 5060,
        }),
        transport: transport(e.attr("transport").or(account.attr("transport"))),
        media_encryption: opt(e, "media_encryption"),
        reregister: num(e, "reregister").unwrap_or(300),
        retry: num(e, "retry").unwrap_or(20),
        num_retries: num(e, "num_retries"),
        authname: opt(e, "authname"),
        password: opt(e, "password"),
        mwi_subscription_uri: opt(e, "mwi_subscription_uri"),
        need_mwi_subscription: e.attr("needMwiSubscription").map(truthy),
    }
}

fn account(e: &Element, position: u32) -> Account {
    let username = string(e, "username");
    let mut primary = e.child("host_primary").map(|h| host(h, e));
    if primary.is_none() && e.attr("server").is_some_and(|v| !v.is_empty()) {
        // Locally edited accounts may carry only account-level attributes.
        primary = Some(Host {
            server: string(e, "server"),
            port: num(e, "port").unwrap_or(5060),
            transport: transport(e.attr("transport")),
            reregister: 300,
            retry: 20,
            ..Host::default()
        });
    }
    Account {
        index: num(e, "index").unwrap_or(position),
        account_id: opt(e, "account_id").unwrap_or_else(|| username.clone()),
        authname: opt(e, "authname").unwrap_or_else(|| username.clone()),
        password: string(e, "password"),
        passcode: string(e, "passcode"),
        caller_id: string(e, "caller_id"),
        number: opt(e, "number").unwrap_or_else(|| username.clone()),
        display: opt(e, "display").unwrap_or_else(|| username.clone()),
        line_label: opt(e, "line_label").unwrap_or_else(|| username.clone()),
        dial_plan: opt(e, "dial_plan"),
        register: e.attr("register").is_none_or(truthy),
        enabled: e.attr("status").is_none_or(truthy),
        kind: opt(e, "type").unwrap_or_else(|| "sip".to_owned()),
        outbound_proxy: opt(e, "outbound_proxy"),
        outbound_port: num(e, "outbound_port"),
        plar_number: opt(e, "plar_number"),
        subscription_extension: opt(e, "subscription_extension"),
        visual_voicemail: e.attr("visual_voicemail").is_some_and(truthy),
        voicemail: opt(e, "voicemail"),
        needs_mwi_subscription: e.attr("needMwiSubscription").map(truthy),
        mwi_subscription_uri: opt(e, "mwi_subscription_uri"),
        primary,
        alternate: e.child("host_alternate").map(|h| host(h, e)),
        username,
        raw: e.clone(),
    }
}

/// A codec entry.  [`codecs`] returns them by descending priority.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Codec {
    /// Stock name: `PCMU`, `PCMA`, `G722`, `G7221`, `G726-32`, `opus`,
    /// `G729`, `iLBC`, `L16`, `L16-256`.
    pub id: String,
    pub priority: u32,
    pub enabled: bool,
    /// Packetization time in milliseconds.
    pub packetization: u32,
    pub jitter_min: u32,
    pub jitter_max: u32,
    pub jitter_target: u32,
    pub raw: Element,
}

/// A `firmware` or `public_firmware` entry.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Firmware {
    pub model: String,
    pub version: String,
    pub url: String,
    /// Open DPMA's identity of the image; empty when the server states none.
    pub checksum: String,
}

/// The accounts of `config` (a merged document's root), in line order.
pub fn accounts(config: &Element) -> Vec<Account> {
    let Some(list) = config.child("accounts") else {
        return Vec::new();
    };
    let mut v: Vec<Account> = list
        .children_named("account")
        .enumerate()
        .map(|(i, e)| account(e, i as u32))
        .collect();
    v.sort_by_key(|a| a.index);
    v
}

/// All codecs of `config`, highest priority first.
pub fn codecs(config: &Element) -> Vec<Codec> {
    let Some(list) = config.child("codecs") else {
        return Vec::new();
    };
    let mut v: Vec<Codec> = list
        .children_named("codec")
        .map(|e| Codec {
            id: string(e, "id"),
            priority: num(e, "priority").unwrap_or(0),
            enabled: e.attr("enabled").is_some_and(truthy),
            packetization: num(e, "packetization").unwrap_or(20),
            jitter_min: num(e, "jitter_min").unwrap_or(0),
            jitter_max: num(e, "jitter_max").unwrap_or(0),
            jitter_target: num(e, "jitter_target").unwrap_or(0),
            raw: e.clone(),
        })
        .collect();
    v.sort_by_key(|c| core::cmp::Reverse(c.priority));
    v
}

/// The `item` entries of the `list` section of `config`: `firmwares` and
/// `firmware`, or `public_firmwares` and `public_firmware`.
pub fn firmwares(config: &Element, list: &str, item: &str) -> Vec<Firmware> {
    config
        .child(list)
        .map(|l| {
            l.children_named(item)
                .map(|e| Firmware {
                    model: string(e, "model"),
                    version: string(e, "version"),
                    url: string(e, "url"),
                    checksum: string(e, "checksum"),
                })
                .collect()
        })
        .unwrap_or_default()
}
