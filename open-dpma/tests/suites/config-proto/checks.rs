//! The checks of the config-proto suite, which the config-txtpb suite runs
//! against open_dpma.txtpb.

use std::time::Duration;

use anyhow::{bail, Context, Result};
use bstr::{BString, ByteSlice};
use dpma_proto::config::{self as pb, wire, Fields};
use dpma_proto::firmware::grandstream::{Model, MODELS};
use dpma_proto::headers as h;
use dpma_proto::message::{md5_hex, Request};
use dpma_tests::harness::{fixtures, setup, Ctx};
use dpma_tests::sim::{Exchange, Phone, Reply, RequestBuilder};

const GLOBALPIN: &str = "344486";
const MAC: &str = "0123456789ab";

/// The header value a phone sends, as [`wire::advertise`] writes it.
fn offer() -> Vec<u8> {
    let mut request = Request::default();
    wire::advertise(&mut request);
    request.headers.remove(0).1
}

fn fullphone(ctx: &Ctx, user_agent: &str) -> Result<Phone> {
    let mut opts = ctx.sim_options().mac(MAC);
    opts.user_agent = user_agent.into();
    fixtures::phone_with_token(opts, "fullphone", GLOBALPIN)
}

fn reply(ex: &Exchange) -> Result<&Reply> {
    if !ex.ok() {
        bail!("request failed:\n{}", ex.describe(1));
    }
    ex.reply().context("no reply")
}

/// A file of the setup's file directory.
fn fixture(name: &str) -> &'static [u8] {
    setup::CONFIG_XML_FILES
        .iter()
        .find(|(n, _)| *n == name)
        .map_or(&[], |(_, data)| data)
}

fn echo(r: &Reply) -> BString {
    r.header(h::CONFIG_FORMAT).cloned().unwrap_or_default()
}

fn md5(r: &Reply) -> BString {
    r.header("MD5").cloned().unwrap_or_default()
}

fn phone_config(r: &Reply) -> Result<pb::PhoneConfig> {
    let incoming = r.incoming.as_ref().context("reply not decoded")?;
    Ok(wire::decode_phone_config(incoming)?)
}

fn contact_list(r: &Reply) -> Result<pb::ContactList> {
    let incoming = r.incoming.as_ref().context("reply not decoded")?;
    Ok(wire::decode_contact_list(incoming)?)
}

fn get(config: &pb::Config, path: &str) -> Option<String> {
    config.get_path(path).ok().flatten()
}

fn profile<'a>(phone: &'a pb::PhoneConfig, id: &str) -> Option<&'a pb::Config> {
    phone
        .networks
        .iter()
        .find(|n| n.id == id)
        .map(|n| &*n.config)
}

/// The configuration of `fullphone` in both formats, and how the XML one
/// matches the document the module builds for a D65.
pub fn config(ctx: &mut Ctx) -> Result<()> {
    let p = fullphone(ctx, "Digium D65 2_9_17")?;
    let ex = p.config().send()?;
    let r = reply(&ex)?;
    let want = ctx.cli("dpmadev config fullphone D65");
    ctx.c.same_bytes(
        "without the header: the XML document",
        r.payload.trim_end_with(|c| c == '\n'),
        want.trim_end_with(|c| c == '\n'),
    );
    ctx.c
        .same_bytes("without the header: no format", echo(r), "");

    let ex = p.config().header(h::CONFIG_FORMAT, offer()).send()?;
    let r = reply(&ex)?;
    ctx.c
        .same_bytes("with the header: the format", echo(r), wire::V1);
    ctx.c.same_bytes(
        "with the header: the MD5 of the body",
        md5(r),
        md5_hex(&r.body),
    );
    let phone = phone_config(r)?;
    if ctx.verbose {
        ctx.c.say(format!("{phone:#?}"));
    }
    let xml = want.to_str_lossy();
    let xml = roxmltree::Document::parse(&xml)?;
    let elements = |tag: &'static str| {
        xml.descendants()
            .filter(move |n| n.has_tag_name(tag))
            .map(|n| (n.attribute("network_id"), n))
    };
    let ids: Vec<&str> = phone.networks.iter().map(|n| n.id.as_str()).collect();
    let want_ids: Vec<&str> = elements("network")
        .filter(|(_, n)| n.parent().is_some_and(|p| p.has_tag_name("networks")))
        .filter_map(|(_, n)| n.attribute("id"))
        .collect();
    ctx.c.same("the networks of the XML", ids, want_ids);
    ctx.c.same(
        "network1's address range",
        phone.networks.first().map(|n| n.cidr.as_str()),
        Some("10.10.10.0/24"),
    );

    let Some(net1) = profile(&phone, "network1") else {
        bail!("no network1 profile");
    };
    let accounts: Vec<&str> = net1
        .accounts
        .items
        .iter()
        .filter_map(|a| a.username.as_deref())
        .collect();
    let want_accounts: Vec<&str> = elements("account")
        .filter(|(net, _)| *net == Some("network1"))
        .filter_map(|(_, n)| n.attribute("username"))
        .collect();
    ctx.c
        .same("network1: the accounts of the XML", accounts, want_accounts);
    let host = net1.accounts.items.first().map(|a| &*a.primary);
    ctx.c.same(
        "network1: full101's host",
        host.map(|h| (h.server.as_deref(), h.port)),
        Some((Some("10.10.10.10"), Some(5060))),
    );
    ctx.c.same(
        "network1: the logging level",
        (get(net1, "logging.enabled"), get(net1, "logging.level")),
        (Some("true".into()), Some("LOG_LEVEL_ERROR".into())),
    );
    ctx.c.same(
        "network1: the RTP priority",
        get(net1, "network.qos.rtp_priority"),
        Some("5".into()),
    );
    if let Some(net2) = profile(&phone, "network2") {
        ctx.c.same(
            "network2: logging off without a level",
            get(net2, "logging.enabled"),
            Some("false".into()),
        );
    }
    if let Some(net3) = profile(&phone, "network3") {
        ctx.c.same(
            "network3: network_vlan_qos sets the RTP priority",
            get(net3, "network.qos.rtp_priority"),
            Some("4".into()),
        );
    }
    let lists: Vec<&str> = net1
        .contacts
        .lists
        .items
        .iter()
        .filter_map(|l| l.url.as_deref())
        .collect();
    let want_lists: Vec<&str> = elements("contacts")
        .filter(|(net, _)| net.is_none_or(|n| n == "network1"))
        .filter_map(|(_, n)| n.attribute("url"))
        .collect();
    ctx.c
        .same("network1: the contact lists of the XML", lists, want_lists);

    let base = &*phone.config;
    ctx.c.same(
        "the brightness",
        get(base, "display.brightness"),
        Some("5".into()),
    );
    let pcma = base
        .codecs
        .items
        .iter()
        .find(|c| c.name.as_deref() == Some("PCMA"));
    ctx.c
        .same("PCMA disabled", pcma.and_then(|c| c.enabled), Some(false));
    let blf: Vec<(Option<u32>, Option<&str>, Option<bool>)> = base
        .blf
        .items
        .items
        .iter()
        .map(|i| (i.index, i.contact_id.as_deref(), i.blank))
        .collect();
    ctx.c.same(
        "the BLF items of blf.xml",
        blf,
        vec![
            (Some(2), Some("full101"), None),
            (Some(1), None, Some(true)),
        ],
    );
    let locked: Vec<&str> = phone.locked.iter().map(|l| l.path.as_str()).collect();
    for path in [
        "display.brightness",
        "access.ssh_enabled",
        "network.static_ipv4",
        "display.idle_softkeys",
    ] {
        ctx.c.check(
            format!("locked: {path}"),
            locked.contains(&path),
            locked.join(" "),
        );
    }
    ctx.c.same(
        "the static address",
        (
            get(base, "network.dhcp"),
            get(base, "network.static_ipv4.address"),
            get(base, "network.static_ipv4.prefix_length"),
        ),
        (
            Some("false".into()),
            Some("192.0.2.20".into()),
            Some("23".into()),
        ),
    );
    Ok(())
}

/// A VerifyRequest states the digest of the configuration in the format
/// that a ConfigRequest with the same header gets.
pub fn verify(ctx: &mut Ctx) -> Result<()> {
    let p = fullphone(ctx, "Digium D65 2_9_17")?;
    for (name, header) in [("XML", None), ("protobuf", Some(offer()))] {
        fn with<'a>(b: RequestBuilder<'a>, header: &Option<Vec<u8>>) -> RequestBuilder<'a> {
            match header {
                Some(v) => b.header(h::CONFIG_FORMAT, v),
                None => b,
            }
        }
        let config = with(p.config(), &header).send()?;
        let config = reply(&config)?;
        let verify = with(p.verify(), &header).send()?;
        let verify = reply(&verify)?;
        ctx.c.same_bytes(
            format!("{name}: the digest of the configuration"),
            md5(verify),
            md5_hex(&config.payload),
        );
        ctx.c.same_bytes(
            format!("{name}: the format"),
            echo(verify),
            if header.is_some() { wire::V1 } else { "" },
        );
    }
    Ok(())
}

/// Contact lists in protobuf for a phone that names a format; other files
/// as they are.
pub fn files(ctx: &mut Ctx) -> Result<()> {
    let p = fullphone(ctx, "Digium D65 2_9_17")?;
    let ex = p.file("default").header(h::CONFIG_FORMAT, offer()).send()?;
    let r = reply(&ex)?;
    let list = contact_list(r)?;
    let groups: Vec<&str> = list.groups.iter().map(|g| g.name.as_str()).collect();
    ctx.c
        .same("default: the group", groups, vec!["Internal Extensions"]);
    let accounts: Vec<&str> = list
        .groups
        .iter()
        .flat_map(|g| &g.contacts)
        .map(|c| c.account_id.as_str())
        .collect();
    ctx.c.check(
        "default: full101's contact",
        accounts.contains(&"full101"),
        accounts.join(" "),
    );
    let ex = p.file("default").send()?;
    let r = reply(&ex)?;
    ctx.c.check(
        "default without the header: XML",
        r.payload.starts_with(b"<contacts ") && echo(r).is_empty(),
        r.payload.to_str_lossy(),
    );

    let ex = p.file("null").header(h::CONFIG_FORMAT, offer()).send()?;
    let r = reply(&ex)?;
    ctx.c.same(
        "null: an empty list",
        contact_list(r).ok(),
        Some(pb::ContactList::default()),
    );

    let ex = p
        .file("contacts-local.xml")
        .header(h::CONFIG_FORMAT, offer())
        .send()?;
    let r = reply(&ex)?;
    let list = contact_list(r)?;
    let got: Vec<(&str, Vec<(&str, &str)>)> = list
        .groups
        .iter()
        .map(|g| {
            let names = g
                .contacts
                .iter()
                .map(|c| (c.first_name.as_str(), c.last_name.as_str()))
                .collect();
            (g.name.as_str(), names)
        })
        .collect();
    ctx.c.same(
        "contacts-local.xml: the contacts",
        got,
        vec![("Local", vec![("A", "B")])],
    );
    let ex = p.file("contacts-local.xml").send()?;
    let r = reply(&ex)?;
    ctx.c.same_bytes(
        "contacts-local.xml without the header: the file",
        &r.payload,
        fixture("contacts-local.xml"),
    );

    let ex = p
        .file("d65_logo.png")
        .header(h::CONFIG_FORMAT, offer())
        .send()?;
    let r = reply(&ex)?;
    ctx.c.check(
        "d65_logo.png: the file, with no format",
        r.payload == fixture("d65_logo.png") && echo(r).is_empty(),
        echo(r),
    );
    Ok(())
}

/// Each model of the Grandstream table gets only the settings an ATA reads,
/// and a phone with more lines than the model has ports is logged.
pub fn ata(ctx: &mut Ctx) -> Result<()> {
    for model in &MODELS {
        ata_model(ctx, model)?;
    }
    Ok(())
}

fn ata_model(ctx: &mut Ctx, model: &Model) -> Result<()> {
    let name = model.name;
    let p = fullphone(ctx, &format!("Digium {name} 1.0.0"))?;
    let mark = ctx.log().mark();
    let ex = p.config().header(h::CONFIG_FORMAT, offer()).send()?;
    let phone = phone_config(reply(&ex)?)?;
    let mut configs = vec![&*phone.config];
    configs.extend(phone.networks.iter().map(|n| &*n.config));
    let stray: Vec<String> = configs
        .iter()
        .flat_map(|c| c.settings())
        .map(|(path, _)| path)
        .filter(|path| {
            [
                "display.",
                "apps.",
                "audio.",
                "blf.",
                "contacts.",
                "ringtones.",
            ]
            .iter()
            .any(|d| path.starts_with(d))
        })
        .collect();
    ctx.c.check(
        format!("{name}: no phone settings"),
        stray.is_empty(),
        stray.join(" "),
    );
    let locks: Vec<&str> = phone
        .locked
        .iter()
        .map(|l| l.path.as_str())
        .filter(|p| p.starts_with("display") || p.starts_with("apps"))
        .collect();
    ctx.c.check(
        format!("{name}: no phone locks"),
        locks.is_empty(),
        locks.join(" "),
    );
    let lines = phone
        .networks
        .iter()
        .map(|n| n.config.accounts.items.len())
        .max()
        .unwrap_or(0);
    ctx.c.check(format!("{name}: the accounts"), lines > 0, "");
    let ports = model.ports.len();
    let warning = format!("Phone 'fullphone' has {lines} lines, but the {name} has {ports} ports");
    let warned = ctx.log().wait_for(mark, &warning, Duration::from_secs(2));
    ctx.c.same(
        format!("{name}: {lines} lines on {ports} ports are logged when too many"),
        warned,
        lines > ports,
    );
    Ok(())
}
