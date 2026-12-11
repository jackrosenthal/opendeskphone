//! The ata suite: an ATA provisioning through the DPMA client
//! (`opendeskphone-dpma`) against the module: by MAC, with a user and PIN
//! from its web UI, with a saved token, after a configuration update, with
//! eight lines (a GXW4008), and with no server; and the firmware entry's
//! checksum, by which the ATA knows the image it runs without fetching it.
//!
//! ```text
//! cargo xtask test ata
//! ```
//!
//! runs it in the test container after building the devtest module, as
//!
//! ```text
//! cargo test -p dpma-tests --test ata -- --ignored [--no-prepare] [PART...]
//! ```
//!
//! The client runs as it does on the ATA, over [`ata::Link`], a
//! `Transport` on the simulator's SIP endpoint.

mod ata;

use std::process::ExitCode;
use std::time::Duration;

use anyhow::{bail, Context, Result};
use dpma_proto::config::{layers, Config};
use dpma_proto::firmware::ImageChecksum;
use dpma_tests::harness::{fixtures, setup, ConfFile, Ctx, Suite};
use odp_smol_image::slot;
use opendeskphone_config::store_records::ServerSource;
use opendeskphone_dpma::firmware::{entries, select, Provisioned};
use opendeskphone_dpma::SavedProvisioning;
use opendeskphone_ht5xx_image::gs::{GXW4008, HT502};
use opendeskphone_ht5xx_image::{build, gs, Model};
use opendeskphone_state::ProvisionPhase;

use ata::Ata;

/// The ATA that `res_digium_phone_ata.conf` matches by MAC.
const ATA_MAC: [u8; 6] = [0x00, 0x0b, 0x82, 0x00, 0x00, 0x01];
/// The GXW4008 that `res_digium_phone_ata.conf` matches by MAC.
const GXW4008_MAC: [u8; 6] = [0x00, 0x0b, 0x82, 0x00, 0x00, 0x03];
/// An ATA that no phone section names.
const OTHER_MAC: [u8; 6] = [0x00, 0x0b, 0x82, 0x00, 0x00, 0x02];
const ATA_CONF: &str = "res_digium_phone_ata.conf";

fn ata_setup(inst: &dpma_tests::harness::Instance) -> Result<()> {
    fixtures::install_sim_conf(inst)?;
    setup::install_snippet(
        inst,
        ATA_CONF,
        "res_digium_phone.conf",
        include_bytes!("../../data/ata/res_digium_phone_ata.conf"),
    )?;
    setup::install_snippet(
        inst,
        "pjsip_ata.conf",
        "pjsip.conf",
        include_bytes!("../../data/ata/pjsip_ata.conf"),
    )?;
    let files = inst.var_lib().join("ata_files");
    std::fs::create_dir_all(&files).with_context(|| files.display().to_string())?;
    for model in [HT502, GXW4008] {
        std::fs::write(files.join(model.file_name()), firmware(model))?;
    }
    ConfFile::new(&inst.conf("res_digium_phone.conf")).set_options(
        "general",
        &[("file_directory", Some(files.to_string_lossy().as_bytes()))],
    )
}

/// `model`'s `<stem>fw.bin` as odp-smol builds it, of made-up programs, at
/// version 0.1.0: the file that the model's firmware section names.
fn firmware(model: &Model) -> Vec<u8> {
    let image = |raw| build::Image {
        raw,
        load: 0x8000_2000,
        entry: 0x8000_2000,
        footprint: 0x1_0000,
    };
    let golden: Vec<u8> = (0..4000u32).map(|i| (i * 7) as u8).collect();
    let app: Vec<u8> = (0..9000u32).map(|i| (i * 13) as u8).collect();
    let version = slot::parse_version("0.1.0").unwrap();
    build::bundle(model, &image(&golden), &image(&app), version, 0).expect("a bundle")
}

/// The image that an ATA of `model` runs after installing [`firmware`], as
/// the ATA records it: the slot header of the bundle's application entry.
fn installed_image(model: &Model) -> ImageChecksum {
    let bundle = firmware(model);
    let entries = gs::unpack_bundle(&bundle).expect("a bundle");
    let base = entries
        .iter()
        .find(|e| e.name.contains("base"))
        .expect("an application entry");
    let (_, body) = gs::decrypt_file(base.data).expect("the application entry decrypts");
    let header = slot::SlotHeader::decode(body[..slot::COMMIT_LEN].try_into().unwrap())
        .expect("a slot header");
    ImageChecksum {
        kernel_crc: header.golden_crc32,
        kernel_size: header.golden_len,
        rootfs_crc: header.crc32,
        rootfs_size: header.len,
    }
}

/// The firmware entry that an ATA of `model` acts on.
fn provisioned(config: &Config, model: &str) -> Option<Provisioned> {
    let (own, public) = entries(&config.firmwares.items);
    select(&own, &public, model)
}

/// Sets `config_auth` and reloads the module.
fn config_auth(ctx: &mut Ctx, mode: &str) -> Result<()> {
    ConfFile::new(&ctx.inst.conf("res_digium_phone.conf"))
        .set_options("general", &[("config_auth", Some(mode.as_bytes()))])?;
    ctx.cli("module reload res_open_dpma.so");
    Ok(())
}

/// The server's URI as DHCP option 66 would name it.
fn option66(ctx: &Ctx) -> String {
    format!("127.0.0.1:{}", ctx.inst.sip_port)
}

/// The configuration the ATA resolves from `p` at its address.
fn effective(p: &SavedProvisioning) -> Config {
    layers::resolve(
        &Config::default(),
        &p.config,
        Some(ata::ADDRESS),
        &Config::default(),
    )
    .config
}

/// Checks what the ATA's section gives: both lines in order, and the
/// HT502 firmware entry.
fn check_ata_config(ctx: &mut Ctx, p: &SavedProvisioning, firmware_version: &str) {
    let c = &mut ctx.c;
    let config = &effective(p);
    let lines: Vec<(Option<u32>, &str, &str, &str)> = config
        .accounts
        .items
        .iter()
        .map(|a| {
            (
                a.index,
                a.username.as_deref().unwrap_or_default(),
                a.password.as_deref().unwrap_or_default(),
                a.primary.server.as_deref().unwrap_or_default(),
            )
        })
        .collect();
    c.same(
        "two line= entries are the two FXS lines, in order",
        lines,
        vec![
            (Some(1), "2001", "secret2001", "10.10.10.10"),
            (Some(2), "2002", "secret2002", "10.10.10.10"),
        ],
    );
    let fw = provisioned(config, "HT502");
    c.same(
        "the HT502 firmware version",
        fw.as_ref().map(|f| f.version.as_str()),
        Some(firmware_version),
    );
    let url = fw.as_ref().map(|f| f.urls[0].as_str()).unwrap_or_default();
    c.check(
        "the HT502 firmware URL names ht502fw.bin",
        url.starts_with("http://10.10.10.10/") && url.ends_with("/ht502fw.bin"),
        url,
    );
    c.same(
        "the HT502 firmware checksum is what the ATA records of the image, so the ATA does not fetch the image it runs",
        fw.and_then(|f| f.checksum),
        Some(installed_image(HT502)),
    );
    c.same(
        "the web UI's admin password",
        config.access.admin_password.as_deref(),
        Some("2468"),
    );
    c.check("a token", !p.token.is_empty(), "");
    c.check("a configuration digest", !p.config_md5.is_empty(), "");
}

/// Whether the ATA waits for a user from `server`'s list.
fn awaits_user(ata: &Ata, server: &str) -> Result<(), String> {
    ata.until(Duration::from_secs(30), |p| {
        (p.phase == ProvisionPhase::AwaitingUser).then(|| p.server.clone())
    })
    .flatten()
    .filter(|s| s.address == server)
    .map(|_| ())
    .ok_or_else(|| format!("{:?}", ata.store.get::<opendeskphone_state::Provisioning>()))
}

/// Provisioning by MAC: the TokenRequest names no user, the server is
/// found through DHCP option 66, and an ATA that no section names is told
/// to provision through its web UI.
fn mac(ctx: &mut Ctx) -> Result<()> {
    config_auth(ctx, "disabled")?;
    let server = format!("sip:proxy@{}", option66(ctx));
    let ata = Ata::start(ctx, HT502, ATA_MAC, Some(option66(ctx)), None)?;
    let p = ata.provisioned()?;
    ctx.c
        .same("the server from option 66", p.server_url.as_str(), &server);
    ctx.c.same(
        "found through DHCP",
        p.server_source.as_known(),
        Some(ServerSource::SERVER_SOURCE_DHCP),
    );
    ctx.c.same("no user", p.user.as_str(), "");
    check_ata_config(ctx, &p, "0.1.0");
    ctx.c.same(
        "requests",
        ata.link.requests().join(" ").as_str(),
        "Handshake TokenRequest ConfigRequest",
    );

    let other = Ata::start(ctx, HT502, OTHER_MAC, Some(option66(ctx)), None)?;
    let waits = awaits_user(&other, &server);
    ctx.c.check(
        "an unknown MAC is told to provision through the web UI",
        waits.is_ok(),
        format!("{waits:?}"),
    );
    Ok(())
}

/// A start with the saved provisioning: a VerifyRequest with the saved
/// token, and no download when the digest is unchanged.
fn saved_token(ctx: &mut Ctx) -> Result<()> {
    config_auth(ctx, "disabled")?;
    let saved = Ata::start(ctx, HT502, ATA_MAC, Some(option66(ctx)), None)?.provisioned()?;
    let ata = Ata::start(
        ctx,
        HT502,
        ATA_MAC,
        Some(option66(ctx)),
        Some(saved.clone()),
    )?;
    let p = ata.provisioned()?;
    ctx.c.check("the saved provisioning stands", p == saved, "");
    ctx.c.same(
        "requests",
        ata.link.requests().join(" ").as_str(),
        "Handshake VerifyRequest",
    );
    Ok(())
}

/// `digium.config.update`: the ATA fetches the configuration again, and
/// applies it when it changed.
fn config_update(ctx: &mut Ctx) -> Result<()> {
    config_auth(ctx, "disabled")?;
    let conf = ConfFile::new(&ctx.inst.conf(ATA_CONF));
    let backup = conf.backup()?;
    let mut ata = Ata::start(ctx, HT502, ATA_MAC, Some(option66(ctx)), None)?;
    ata.applied()?;
    conf.set_options("firmware-ht502", &[("version", Some(b"0.2.0"))])?;
    ctx.cli("module reload res_open_dpma.so");
    let out = ctx.cli_text("digium_phones reconfigure phone ata");
    ctx.c.check(
        "reconfigure phone ata",
        out.contains("will reconfigure"),
        &out,
    );
    let p = ata.applied();
    backup.restore()?;
    ctx.cli("module reload res_open_dpma.so");
    let Ok(p) = p else {
        bail!("no configuration after digium.config.update");
    };
    check_ata_config(ctx, &p, "0.2.0");
    ctx.c.same(
        "requests",
        ata.link.requests().join(" ").as_str(),
        "Handshake TokenRequest ConfigRequest ConfigRequest",
    );
    Ok(())
}

/// The web UI's path: with `config_auth=pin` an ATA cannot provision by
/// MAC alone; it lists the users and provisions with one and its PIN.
fn web_ui(ctx: &mut Ctx) -> Result<()> {
    config_auth(ctx, "pin")?;
    let ata = Ata::start(ctx, HT502, OTHER_MAC, Some(option66(ctx)), None)?;
    let server = format!("sip:proxy@{}", option66(ctx));
    let waits = awaits_user(&ata, &server);
    ctx.c
        .check("a PIN is needed", waits.is_ok(), format!("{waits:?}"));
    let users = ata
        .store
        .get::<opendeskphone_state::Provisioning>()
        .users
        .clone();
    ctx.c.check(
        "the user list has the desk phone",
        users.iter().any(|u| u.id == "2003" && u.name == "Desk"),
        format!("{users:?}"),
    );
    let wrong = ata.select_user("2003", "0000")?;
    let code = format!("({})", dpma_proto::errors::msg::USER_NOT_FOUND);
    ctx.c.check(
        "a wrong PIN is refused",
        wrong.as_ref().is_err_and(|e| e.ends_with(&code)),
        format!("{wrong:?}"),
    );
    match ata.select_user("2003", "4321")? {
        Ok(()) => {
            let p = ata.provisioned()?;
            let config = effective(&p);
            let users: Vec<(Option<u32>, Option<&str>)> = config
                .accounts
                .items
                .iter()
                .map(|a| (a.index, a.username.as_deref()))
                .collect();
            ctx.c.same(
                "one line, on the first FXS line",
                users,
                vec![(Some(1), Some("2003"))],
            );
            ctx.c.same("the user", p.user.as_str(), "2003");
            ctx.c.same("the PIN, kept", p.pin.as_str(), "4321");
            ctx.c.same(
                "no login_password: the admin password stays",
                config.access.admin_password.as_deref(),
                None,
            );
        }
        Err(e) => ctx.c.fail("provisioning with the PIN", e),
    }
    config_auth(ctx, "disabled")
}

/// A GXW4008: a line on each of its eight ports, and the firmware entry of
/// its model, by checksum.
fn gxw4008(ctx: &mut Ctx) -> Result<()> {
    config_auth(ctx, "disabled")?;
    let ata = Ata::start(ctx, GXW4008, GXW4008_MAC, Some(option66(ctx)), None)?;
    let p = ata.provisioned()?;
    let config = effective(&p);
    let users: Vec<(Option<u32>, String)> = config
        .accounts
        .items
        .iter()
        .map(|a| (a.index, a.username.clone().unwrap_or_default()))
        .collect();
    ctx.c.same(
        "eight line= entries are the eight FXS lines, in order",
        users,
        (1..=8).map(|i| (Some(i), (2010 + i).to_string())).collect(),
    );
    let fw = provisioned(&config, GXW4008.name);
    let url = fw.as_ref().map(|f| f.urls[0].as_str()).unwrap_or_default();
    ctx.c.check(
        "the firmware URL names gxw4008fw.bin",
        url.ends_with("/gxw4008fw.bin"),
        url,
    );
    ctx.c.same(
        "the firmware checksum is what the GXW4008 records of the image",
        fw.and_then(|f| f.checksum),
        Some(installed_image(GXW4008)),
    );
    Ok(())
}

/// No server answers at the address set in the web UI: the ATA says so,
/// so that the lines register with the stored accounts.
fn unreachable(ctx: &mut Ctx) -> Result<()> {
    let saved = SavedProvisioning {
        server_url: "sip:proxy@127.0.0.1:9".into(),
        server_source: ServerSource::SERVER_SOURCE_LOCAL.into(),
        ..Default::default()
    };
    let ata = Ata::start(ctx, HT502, ATA_MAC, None, Some(saved))?;
    let failed = ata.until(Duration::from_secs(30), |p| match &p.phase {
        ProvisionPhase::Failed { reason, .. } => Some(reason.clone()),
        _ => None,
    });
    ctx.c.check(
        "unreachable",
        failed
            .as_deref()
            .is_some_and(|r| r.contains("did not answer")),
        format!("{failed:?}"),
    );
    Ok(())
}

fn main() -> ExitCode {
    Suite::new("ata")
        .prepare(|inst| fixtures::prepare(inst, ata_setup))
        .part("mac", mac)
        .part("saved-token", saved_token)
        .part("config-update", config_update)
        .part("web-ui", web_ui)
        .part("gxw4008", gxw4008)
        .part("unreachable", unreachable)
        .main()
}
