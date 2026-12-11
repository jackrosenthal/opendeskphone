//! `AccountsService`'s RPCs but `WatchAccounts`.

use alloc::borrow::ToOwned;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use opendeskphone_config::SettingSource;
use opendeskphone_config::pb as cfg;
use opendeskphone_config::view::{Account, Transport};
use opendeskphone_state::{self as st, Command};

use super::config::clean;
use super::{command, config_error, view};
use crate::{Error, Host, convert, pb};

fn pb_transport(t: Transport) -> buffa::EnumValue<pb::SipTransport> {
    (match t {
        Transport::Udp => pb::SipTransport::Udp,
        Transport::Tcp => pb::SipTransport::Tcp,
        Transport::Tls => pb::SipTransport::Tls,
    })
    .into()
}

fn transport(t: buffa::EnumValue<pb::SipTransport>) -> cfg::Transport {
    match t.as_known().unwrap_or(pb::SipTransport::Udp) {
        pb::SipTransport::Tcp => cfg::Transport::TRANSPORT_TCP,
        pb::SipTransport::Tls => cfg::Transport::TRANSPORT_TLS,
        _ => cfg::Transport::TRANSPORT_UDP,
    }
}

fn account_config(a: &Account) -> pb::AccountConfig {
    let primary = a.primary.clone().unwrap_or_default();
    let alt = a.alternate.clone();
    pb::AccountConfig {
        index: a.index,
        account_id: a.account_id.clone(),
        enabled: a.enabled,
        register: a.register,
        username: a.username.clone(),
        authname: a.authname.clone(),
        password: String::new(),
        has_password: !a.password.is_empty() || primary.password.is_some(),
        display_name: if a.caller_id.is_empty() {
            a.display.clone()
        } else {
            a.caller_id.clone()
        },
        line_label: a.line_label.clone(),
        server: primary.server.clone(),
        port: primary.port as u32,
        transport: pb_transport(primary.transport),
        alternate_server: alt.as_ref().map(|h| h.server.clone()).unwrap_or_default(),
        alternate_port: alt.as_ref().map(|h| h.port as u32).unwrap_or(0),
        alternate_transport: alt
            .as_ref()
            .map(|h| pb_transport(h.transport))
            .unwrap_or_default(),
        outbound_proxy: a.outbound_proxy.clone().unwrap_or_default(),
        outbound_port: a.outbound_port.map(u32::from).unwrap_or(0),
        voicemail: a.voicemail.clone().unwrap_or_default(),
        srtp: primary.srtp,
        reregister_secs: primary.reregister,
    }
}

pub async fn list_accounts<H: Host>(
    h: &H,
    _req: pb::ListAccountsRequest,
) -> Result<pb::ListAccountsResponse, Error> {
    let status = convert::accounts(&h.store().get::<st::Accounts>());
    let cfg = view(h);
    Ok(pb::ListAccountsResponse {
        accounts: cfg.accounts().iter().map(account_config).collect(),
        status,
        max_accounts: cfg.max_accounts() as u32,
        local: cfg.source("accounts") == SettingSource::Local,
    })
}

fn port(what: &str, p: u32) -> Result<u32, Error> {
    if p > 65535 {
        Err(Error::invalid(format!("{what} is not a valid port.")))
    } else {
        Ok(p)
    }
}

fn nonempty(v: &str) -> Option<String> {
    (!v.is_empty()).then(|| v.to_owned())
}

/// Fills in a host from the form, keeping what the form does not model.
fn set_host(
    h: &mut cfg::Host,
    what: &str,
    server: &str,
    p: u32,
    t: buffa::EnumValue<pb::SipTransport>,
    srtp: bool,
) -> Result<(), Error> {
    let transport = transport(t);
    let p = match port(what, p)? {
        0 if transport == cfg::Transport::TRANSPORT_TLS => 5061,
        0 => 5060,
        p => p,
    };
    h.server = Some(server.to_owned());
    h.port = Some(p);
    h.transport = Some(transport.into());
    h.media_encryption = Some(
        if srtp {
            cfg::MediaEncryption::MEDIA_ENCRYPTION_SDES
        } else {
            cfg::MediaEncryption::MEDIA_ENCRYPTION_NONE
        }
        .into(),
    );
    Ok(())
}

/// The account for an edited form, starting from the account in effect so
/// fields the form does not model survive.
fn account_message(
    a: &pb::AccountConfig,
    existing: Option<&cfg::Account>,
) -> Result<cfg::Account, Error> {
    for (what, v) in [
        ("The user name", &a.username),
        ("The authentication name", &a.authname),
        ("The password", &a.password),
        ("The display name", &a.display_name),
        ("The line label", &a.line_label),
        ("The server", &a.server),
        ("The alternate server", &a.alternate_server),
        ("The outbound proxy", &a.outbound_proxy),
        ("The voicemail number", &a.voicemail),
        ("The account ID", &a.account_id),
    ] {
        clean(what, v, 255)?;
    }
    if a.username.is_empty() {
        return Err(Error::invalid(format!(
            "Line {}: a username is required.",
            a.index + 1
        )));
    }
    if a.server.is_empty() {
        return Err(Error::invalid(format!(
            "Line {}: a server is required.",
            a.index + 1
        )));
    }
    let mut e = existing.cloned().unwrap_or_default();
    e.enabled = Some(a.enabled);
    e.register = Some(a.register);
    e.account_id = Some(if a.account_id.is_empty() {
        a.username.clone()
    } else {
        a.account_id.clone()
    });
    e.username = Some(a.username.clone());
    e.authname = if a.authname == a.username {
        None
    } else {
        nonempty(&a.authname)
    };
    if !a.password.is_empty() || existing.is_none() {
        e.password = Some(a.password.clone());
    }
    e.caller_id = nonempty(&a.display_name);
    e.display = nonempty(&a.display_name);
    e.line_label = nonempty(&a.line_label);
    e.voicemail = nonempty(&a.voicemail);
    e.outbound_proxy = nonempty(&a.outbound_proxy);
    let out_port = port("The outbound proxy port", a.outbound_port)?;
    e.outbound_port = (out_port != 0).then_some(out_port);
    let reregister = if a.reregister_secs == 0 {
        300
    } else {
        a.reregister_secs.clamp(30, 86_400)
    };
    let primary = e.primary.get_or_insert_default();
    set_host(
        primary,
        "The server port",
        &a.server,
        a.port,
        a.transport,
        a.srtp,
    )?;
    primary.reregister_seconds = Some(reregister);
    if a.alternate_server.is_empty() {
        e.alternate = Default::default();
    } else {
        let alternate = e.alternate.get_or_insert_default();
        set_host(
            alternate,
            "The backup server port",
            &a.alternate_server,
            a.alternate_port,
            a.alternate_transport,
            a.srtp,
        )?;
        alternate.reregister_seconds.get_or_insert(reregister);
    }
    Ok(e)
}

pub async fn set_accounts<H: Host>(
    h: &H,
    req: pb::SetAccountsRequest,
) -> Result<pb::SetAccountsResponse, Error> {
    let max = u32::from(h.store().model().max_accounts());
    h.change(true, move |c| {
        let resolved = c.config();
        let existing = &resolved.config.accounts.items;
        let mut items: Vec<cfg::Account> = Vec::new();
        for a in &req.accounts {
            if a.index >= max {
                return Err(Error::invalid(format!(
                    "This model supports {max} accounts."
                )));
            }
            let line = a.index + 1;
            if items.iter().any(|i| i.index == Some(line)) {
                return Err(Error::invalid(format!("account {line} is given twice")));
            }
            let mut item = account_message(a, existing.iter().find(|e| e.index == Some(line)))?;
            item.index = Some(line);
            items.push(item);
        }
        c.set_local_accounts(items).map_err(config_error)?;
        Ok(())
    })
    .await?;
    Ok(pb::SetAccountsResponse {})
}

pub async fn clear_local_accounts<H: Host>(
    h: &H,
    _req: pb::ClearLocalAccountsRequest,
) -> Result<pb::ClearLocalAccountsResponse, Error> {
    h.change(true, |c| c.unset("accounts").map_err(config_error))
        .await?;
    Ok(pb::ClearLocalAccountsResponse {})
}

pub async fn reregister<H: Host>(
    h: &H,
    req: pb::ReregisterRequest,
) -> Result<pb::ReregisterResponse, Error> {
    let account = match req.index {
        Some(i) => Some(st::AccountId(
            u8::try_from(i).map_err(|_| Error::invalid("no such account"))?,
        )),
        None => None,
    };
    command(h, Command::Reregister { account }).await?;
    Ok(pb::ReregisterResponse::default())
}
