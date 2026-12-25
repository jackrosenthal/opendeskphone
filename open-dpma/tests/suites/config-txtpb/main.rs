//! The config-txtpb suite: the module configured by open_dpma.txtpb in
//! place of res_digium_phone.conf.
//!
//! ```text
//! cargo xtask test config-txtpb
//! ```
//!
//! runs it in the test container after building the devtest module, as
//!
//! ```text
//! cargo test -p dpma-tests --test config-txtpb -- --ignored [--no-prepare] [-v] [PART...]
//! ```
//!
//! The suite prepares the instance with the setups of
//! [`dpma_tests::harness::setup::config_xml`] and
//! [`dpma_tests::harness::setup::config_txtpb`], whose open_dpma.txtpb is
//! the equivalent of the former's res_digium_phone.conf, and the
//! simulator's configuration (`--no-prepare` skips this).  The `same` part
//! compares the two files' phones; the config-proto checks follow, run
//! against open_dpma.txtpb.

#[path = "../config-proto/checks.rs"]
mod checks;

use std::process::ExitCode;
use std::time::Duration;

use anyhow::{Context, Result};
use bstr::{BString, ByteSlice};
use dpma_proto::config::{self as pb, wire};
use dpma_proto::headers as h;
use dpma_proto::message::Request;
use dpma_tests::harness::{fixtures, setup, ConfFile, Ctx, Suite};

const GLOBALPIN: &str = "344486";
const MAC: &str = "0123456789ab";

/// The phones of both files, and the models whose configuration each gets.
const PHONES: [(&str, &[&str]); 10] = [
    ("fullphone", &["D65", "HT502"]),
    ("minphone", &["D65"]),
    ("altphone", &["D65"]),
    ("cfgphone", &["D65"]),
    ("nolinephone", &["D65"]),
    ("portphone", &["D65"]),
    ("porttlsphone", &["D65"]),
    ("porttcpphone", &["D65"]),
    ("simphone", &["D65"]),
    ("simphone2", &["D65"]),
];

fn txtpb(ctx: &Ctx) -> ConfFile {
    ConfFile::new(&ctx.inst.conf("open_dpma.txtpb"))
}

fn reload(ctx: &Ctx) {
    ctx.cli("module reload res_open_dpma.so");
}

/// What a phone gets: its Open Desk Phone configuration per model, the
/// stock document, and the configuration fullphone receives on the wire.
#[derive(Default)]
struct Snapshot {
    texts: Vec<(String, BString)>,
    wire: Option<pb::PhoneConfig>,
}

fn offer() -> Vec<u8> {
    let mut request = Request::default();
    wire::advertise(&mut request);
    request.headers.remove(0).1
}

fn received(ctx: &Ctx) -> Result<pb::PhoneConfig> {
    let mut opts = ctx.sim_options().mac(MAC);
    opts.user_agent = "Digium D65 2_9_17".into();
    let p = fixtures::phone_with_token(opts, "fullphone", GLOBALPIN)?;
    let ex = p.config().header(h::CONFIG_FORMAT, offer()).send()?;
    let r = ex.reply().context("no reply")?;
    let incoming = r.incoming.as_ref().context("reply not decoded")?;
    Ok(wire::decode_phone_config(incoming)?)
}

/// The snapshot of the configuration in use.
fn snapshot(ctx: &Ctx) -> Result<Snapshot> {
    let mut s = Snapshot::default();
    for (phone, models) in PHONES {
        for model in models {
            s.texts.push((
                format!("{phone} {model}: the Open Desk Phone configuration"),
                ctx.cli(&format!("dpmadev protoconfig {phone} {model}")),
            ));
        }
        s.texts.push((
            format!("{phone}: the stock document"),
            ctx.cli(&format!("dpmadev config {phone} D65")),
        ));
    }
    s.wire = Some(received(ctx)?);
    Ok(s)
}

/// A unified diff of `want` and `got`.
fn diff(want: &[u8], got: &[u8]) -> String {
    let (want, got) = (want.to_str_lossy(), got.to_str_lossy());
    similar::TextDiff::from_lines(&*want, &*got)
        .unified_diff()
        .header("res_digium_phone.conf", "open_dpma.txtpb")
        .to_string()
}

/// The phones of open_dpma.txtpb get what the same phones of
/// res_digium_phone.conf get.
fn same(ctx: &mut Ctx) -> Result<()> {
    let file = txtpb(ctx);
    let text = file.read()?;
    std::fs::remove_file(file.path())?;
    let mark = ctx.log().mark();
    reload(ctx);
    ctx.c.check(
        "without open_dpma.txtpb: res_digium_phone.conf is read",
        ctx.log().wait_for(
            mark,
            "Reading the configuration from res_digium_phone.conf",
            Duration::from_secs(5),
        ),
        "",
    );
    let conf = snapshot(ctx);
    file.write(&text)?;
    let mark = ctx.log().mark();
    reload(ctx);
    ctx.c.check(
        "with open_dpma.txtpb: open_dpma.txtpb is read",
        ctx.log().wait_for(
            mark,
            "Reading the configuration from open_dpma.txtpb (res_digium_phone.conf is not read)",
            Duration::from_secs(5),
        ),
        "",
    );
    let conf = conf?;
    let txtpb = snapshot(ctx)?;
    for ((name, want), (_, got)) in conf.texts.iter().zip(&txtpb.texts) {
        // An empty output or an error message is the same in both.
        let real = want.starts_with(b"<") || want.starts_with(b"config");
        ctx.c
            .check_with(name, real && want == got, || diff(want, got));
    }
    ctx.c.same(
        "fullphone: the configuration received",
        txtpb.wire,
        conf.wire,
    );
    let log = ctx.log().since(mark);
    let errors: Vec<&[u8]> = log
        .lines()
        .filter(|l| l.contains_str("ERROR[") && l.contains_str("open_dpma.txtpb"))
        .collect();
    ctx.c.check(
        "open_dpma.txtpb: no errors",
        errors.is_empty(),
        BString::from(errors.join(&b"\n"[..])),
    );
    Ok(())
}

fn protoconfig(ctx: &Ctx) -> BString {
    ctx.cli("dpmadev protoconfig fullphone D65")
}

/// A reload reads open_dpma.txtpb again.
fn reloads(ctx: &mut Ctx) -> Result<()> {
    let file = txtpb(ctx);
    let backup = file.backup()?;
    let res = (|| -> Result<()> {
        let text = file.read()?.to_str_lossy().into_owned();
        file.write(text.replace("brightness: 5", "brightness: 3"))?;
        reload(ctx);
        ctx.c
            .contains("the new brightness", protoconfig(ctx), &["brightness: 3"]);
        Ok(())
    })();
    backup.restore()?;
    reload(ctx);
    ctx.c
        .contains("the brightness again", protoconfig(ctx), &["brightness: 5"]);
    res
}

/// The satellite fields, which res_digium_phone.conf does not have.
fn satellite(ctx: &mut Ctx) -> Result<()> {
    let file = txtpb(ctx);
    let backup = file.backup()?;
    let res = (|| -> Result<()> {
        let text = file.read()?.to_str_lossy().into_owned();
        let with = |url: &str| {
            text.replacen(
                "general {",
                &format!("general {{\n  satellite_url: \"{url}\""),
                1,
            )
            .replacen(
                "name: \"fullphone\"",
                "name: \"fullphone\"\n  satellite: true",
                1,
            )
        };
        file.write(with("https://pbx.example.com/phones"))?;
        reload(ctx);
        ctx.c.contains(
            "a satellite phone: the URL and the credentials, locked",
            protoconfig(ctx),
            &[
                "url: \"https://pbx.example.com/phones\"",
                "credentials: \"<set>\"",
                "provisioning.satellite.url",
                "provisioning.satellite.credentials",
            ],
        );
        for (what, config) in [
            ("another phone", ctx.cli("dpmadev protoconfig minphone D65")),
            ("an ATA", ctx.cli("dpmadev protoconfig fullphone HT502")),
            (
                "the stock document",
                ctx.cli("dpmadev config fullphone D65"),
            ),
        ] {
            ctx.c.check(
                format!("{what}: no satellite settings"),
                !config.contains_str("satellite"),
                config,
            );
        }

        file.write(with("http://pbx.example.com/phones"))?;
        let mark = ctx.log().mark();
        reload(ctx);
        ctx.c.check(
            "a satellite_url that is not https: logged",
            ctx.log().wait_for(
                mark,
                "Invalid value 'http://pbx.example.com/phones' for satellite_url in open_dpma.txtpb",
                Duration::from_secs(5),
            ),
            ctx.log().since(mark),
        );
        ctx.c.check(
            "a satellite_url that is not https: no satellite settings",
            !protoconfig(ctx).contains_str("satellite"),
            "",
        );
        Ok(())
    })();
    backup.restore()?;
    reload(ctx);
    res
}

/// A file that does not parse keeps the configuration as it was, and the
/// error names the line and column; a value that is not valid is left out,
/// and the error names its object.
fn errors(ctx: &mut Ctx) -> Result<()> {
    let file = txtpb(ctx);
    let backup = file.backup()?;
    let before = protoconfig(ctx);
    let res = (|| -> Result<()> {
        let text = file.read()?.to_str_lossy().into_owned();
        file.write(format!(
            "general {{\n  globalpin: \"1\"\n  color: 2\n}}\n{text}"
        ))?;
        let mark = ctx.log().mark();
        reload(ctx);
        ctx.c.check(
            "an unknown field: the line and column",
            ctx.log().wait_for(
                mark,
                "Invalid open_dpma.txtpb at line 3, column 3: no field named color; the configuration stays as it was",
                Duration::from_secs(5),
            ),
            ctx.log().since(mark),
        );
        ctx.c.same_bytes(
            "an unknown field: fullphone as it was",
            protoconfig(ctx),
            &before,
        );

        let bad = text.replacen(
            "locked: \"display.brightness\"",
            "locked: \"display.brightness\"\n  locked: \"display.nope\"",
            1,
        );
        file.write(bad)?;
        let mark = ctx.log().mark();
        reload(ctx);
        ctx.c.check(
            "a path that is not a setting: the phone",
            ctx.log().wait_for(
                mark,
                "Invalid locked for phone 'fullphone' in open_dpma.txtpb: no setting has the path display.nope",
                Duration::from_secs(5),
            ),
            ctx.log().since(mark),
        );
        ctx.c.same_bytes(
            "a path that is not a setting: left out",
            protoconfig(ctx),
            &before,
        );
        Ok(())
    })();
    backup.restore()?;
    reload(ctx);
    res
}

fn main() -> ExitCode {
    Suite::new("config-txtpb")
        .prepare(|inst| {
            fixtures::prepare(inst, |inst| {
                setup::config_xml(inst)?;
                setup::config_txtpb(inst)?;
                fixtures::install_sim_conf(inst)
            })
        })
        .part("same", same)
        .part("config", checks::config)
        .part("verify", checks::verify)
        .part("files", checks::files)
        .part("ata", checks::ata)
        .part("reloads", reloads)
        .part("satellite", satellite)
        .part("errors", errors)
        .main()
}
