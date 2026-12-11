//! Two simulators provision from Open DPMA by MAC (res_open_dpma in
//! Asterisk), register their lines, and call each other through
//! Asterisk with media both ways.
//!
//! Asterisk and the module are `test-inputs/asterisk` and
//! `test-inputs/asterisk-modules` (see the `test-inputs` crate).

mod common;

use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use opendeskphone_web_services::pb;

struct KillOnDrop(Child);

impl Drop for KillOnDrop {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Prints the server's log when the test fails.
struct ShowOnPanic(PathBuf);

impl Drop for ShowOnPanic {
    fn drop(&mut self) {
        if std::thread::panicking() {
            eprintln!(
                "--- {} ---\n{}",
                self.0.display(),
                std::fs::read_to_string(&self.0).unwrap_or_default()
            );
        }
    }
}

fn write(path: &Path, text: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let _ = std::fs::remove_file(path);
    std::fs::write(path, text).unwrap();
}

fn free_port() -> u16 {
    std::net::UdpSocket::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

/// A temp directory whose paths are short enough for a Unix socket.
fn temp() -> tempfile::TempDir {
    tempfile::Builder::new()
        .prefix("ss")
        .tempdir_in("/tmp")
        .unwrap()
}

/// Each ATA: its MAC and its lines.
type Atas<'a> = &'a [(&'a str, &'a [u32])];

/// Where the lines register.
#[derive(Clone, Copy)]
enum Registrar {
    Asterisk,
    /// A primary host that does not resolve, and Asterisk as the alternate.
    Failover,
}

fn phones(port: u16, atas: Atas, registrar: Registrar) -> String {
    let (network, line) = match registrar {
        Registrar::Asterisk => (
            format!("registration_address=127.0.0.1\nregistration_port={port}\n"),
            "",
        ),
        Registrar::Failover => (
            format!(
                "registration_address=primary.invalid\n\
                 alternate_registration_address=127.0.0.1\nalternate_registration_port={port}\n"
            ),
            "registration_max_retries=1\nregistration_retry_interval=1\n",
        ),
    };
    let mut text = format!(
        "\
[general]
config_auth=disabled
userlist_auth=disabled
service_discovery_enabled=no

[network1]
type=network
cidr=127.0.0.0/8
{network}transport=udp
file_url_prefix=http://127.0.0.1/
"
    );
    for (i, (mac, lines)) in atas.iter().enumerate() {
        text += &format!(
            "\n[ata{}]\ntype=phone\nmac={mac}\nnetwork=network1\n",
            i + 1
        );
        for line in *lines {
            text += &format!("line={line}\n");
        }
    }
    for l in atas.iter().flat_map(|(_, lines)| *lines) {
        text += &format!("\n[{l}]\ntype=line\ndigit_map=20xx\n{line}");
    }
    text
}

/// `pjsip` is appended to pjsip.conf.
fn configure(
    dir: &Path,
    prefix: &Path,
    modules: &Path,
    port: u16,
    atas: Atas,
    registrar: Registrar,
    pjsip: &str,
) -> PathBuf {
    let etc = dir.join("etc");
    std::fs::create_dir_all(&etc).unwrap();
    for entry in std::fs::read_dir(prefix.join("etc/asterisk")).unwrap() {
        let entry = entry.unwrap();
        if entry.path().is_file() {
            std::fs::copy(entry.path(), etc.join(entry.file_name())).unwrap();
        }
    }
    let d = dir.display();
    write(
        &etc.join("asterisk.conf"),
        &format!(
            "[directories]\nastetcdir => {d}/etc\nastmoddir => {}\nastvarlibdir => {d}/lib\nastdbdir => {d}/lib\n\
             astkeydir => {d}/lib\nastdatadir => {}\nastagidir => {d}/lib/agi-bin\nastspooldir => {d}/spool\n\
             astrundir => {d}/run\nastlogdir => {d}/log\nastsbindir => {d}/sbin\n",
            modules.display(),
            prefix.join("var/lib/asterisk").display()
        ),
    );
    let noload = [
        "chan_unistim",
        "chan_mgcp",
        "chan_skinny",
        "chan_motif",
        "res_xmpp",
        "chan_console",
        "chan_alsa",
        "chan_oss",
        "res_hep",
        "res_hep_pjsip",
        "res_hep_rtcp",
        "res_pjsip_phoneprov_provider",
        "res_phoneprov",
        "res_smdi",
        "res_config_ldap",
        "res_snmp",
        "cdr_radius",
        "cel_radius",
        "chan_dahdi",
        "res_calendar",
        "pbx_dundi",
    ];
    let mut text = String::from("[modules]\nautoload=yes\n");
    for m in noload {
        text += &format!("noload => {m}.so\n");
    }
    write(&etc.join("modules.conf"), &text);
    write(
        &etc.join("logger.conf"),
        "[general]\n[logfiles]\nmessages.log => notice,warning,error,verbose,debug\n",
    );
    write(
        &etc.join("rtp.conf"),
        "[general]\nrtpstart=32000\nrtpend=32999\n",
    );
    // res_open_dpma answers the DPMA MESSAGEs as the default outbound
    // endpoint.
    let extra = pjsip;
    let mut pjsip = format!(
        "[global]\ntype=global\ndefault_outbound_endpoint=dpma_endpoint\n\n\
         [transport-udp]\ntype=transport\nprotocol=udp\nbind=127.0.0.1:{port}\n\n\
         [dpma_endpoint]\ntype=endpoint\ncontext=default\ndisallow=all\nallow=ulaw\n\n"
    );
    for user in atas.iter().flat_map(|(_, lines)| *lines) {
        pjsip += &format!(
            "[{user}]\ntype=endpoint\ncontext=default\ndisallow=all\nallow=ulaw\nauth={user}\naors={user}\n\
             direct_media=no\nrewrite_contact=yes\ncallerid=\"Line {user}\" <{user}>\n\n\
             [{user}]\ntype=auth\nauth_type=userpass\nusername={user}\npassword=secret{user}\n\n\
             [{user}]\ntype=aor\nmax_contacts=1\nremove_existing=yes\n\n"
        );
    }
    pjsip += extra;
    write(&etc.join("pjsip.conf"), &pjsip);
    let data = Path::new(env!("CARGO_MANIFEST_DIR")).join("../opendeskphone-sip/tests/data");
    std::fs::copy(data.join("test-cert.pem"), etc.join("cert.pem")).unwrap();
    std::fs::copy(data.join("test-key.pem"), etc.join("key.pem")).unwrap();
    write(
        &etc.join("extensions.conf"),
        "[default]\nexten => _20XX,1,Dial(PJSIP/${EXTEN},30)\nsame => n,Hangup()\n",
    );
    write(
        &etc.join("res_digium_phone.conf"),
        &phones(port, atas, registrar),
    );
    for sub in ["lib/keys", "spool", "run", "log", "sbin"] {
        std::fs::create_dir_all(dir.join(sub)).unwrap();
    }
    etc.join("asterisk.conf")
}

fn start_asterisk(prefix: &Path, conf: &Path) -> KillOnDrop {
    let asterisk = KillOnDrop(
        Command::new(prefix.join("bin/asterisk"))
            .arg("-f")
            .arg("-C")
            .arg(conf)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("asterisk starts"),
    );
    let start = Instant::now();
    loop {
        let ok = Command::new(prefix.join("bin/asterisk"))
            .arg("-C")
            .arg(conf)
            .arg("-rx")
            .arg("core waitfullybooted")
            .output()
            .is_ok_and(|o| o.status.success());
        if ok {
            return asterisk;
        }
        assert!(start.elapsed() < common::HANG, "Asterisk did not boot");
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// A simulator, its stdin, and its output (stdout and the log), line by
/// line.
struct Sim {
    name: &'static str,
    ip: String,
    https: u16,
    _child: KillOnDrop,
    stdin: ChildStdin,
    out: mpsc::Receiver<String>,
}

impl Sim {
    fn start(
        name: &'static str,
        dir: &Path,
        ip: &str,
        mac: &str,
        server: &str,
        model: &str,
    ) -> Sim {
        let https = free_port();
        let mut child = Command::new(env!("CARGO_BIN_EXE_odp-smol-sim"))
            .args(["--state", &dir.join(name).display().to_string()])
            .args([
                "--ip",
                ip,
                "--mac",
                mac,
                "--dpma-server",
                server,
                "--model",
                model,
            ])
            .args(["--web-port", &free_port().to_string()])
            .args(["--https-port", &https.to_string()])
            .env("RUST_LOG", "info")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let (tx, out) = mpsc::channel();
        let stdout = child.stdout.take().unwrap();
        let stderr = child.stderr.take().unwrap();
        let tx2 = tx.clone();
        std::thread::spawn(move || {
            for l in BufReader::new(stdout).lines().map_while(Result::ok) {
                let _ = tx.send(l);
            }
        });
        std::thread::spawn(move || {
            for l in BufReader::new(stderr).lines().map_while(Result::ok) {
                let _ = tx2.send(l);
            }
        });
        Sim {
            name,
            ip: ip.into(),
            https,
            stdin: child.stdin.take().unwrap(),
            _child: KillOnDrop(child),
            out,
        }
    }

    /// Logged in to the web UI.
    fn client(&self) -> common::Client {
        let start = Instant::now();
        loop {
            match common::log_in(format!("https://{}:{}", self.ip, self.https)) {
                Ok(c) => return c,
                Err(e) => assert!(start.elapsed() < common::HANG, "no web UI: {e}"),
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    fn send(&mut self, cmd: &str) {
        writeln!(self.stdin, "{cmd}").unwrap();
    }

    /// The next output line that contains `what`.
    #[track_caller]
    fn expect(&self, what: &str, within: Duration) -> String {
        let end = Instant::now() + within;
        loop {
            let left = end.saturating_duration_since(Instant::now());
            match self.out.recv_timeout(left) {
                Ok(l) => {
                    eprintln!("{}| {l}", self.name);
                    if l.contains(what) {
                        return l;
                    }
                }
                Err(_) => panic!("{}: no \"{what}\" within {within:?}", self.name),
            }
        }
    }

    /// An output line for each of `whats`, in any order; returned in the
    /// order of `whats`.
    #[track_caller]
    fn expect_all(&self, whats: &[String], within: Duration) -> Vec<String> {
        let end = Instant::now() + within;
        let mut found: Vec<Option<String>> = vec![None; whats.len()];
        while found.iter().any(Option::is_none) {
            let left = end.saturating_duration_since(Instant::now());
            match self.out.recv_timeout(left) {
                Ok(l) => {
                    eprintln!("{}| {l}", self.name);
                    let i = (0..whats.len()).find(|&i| found[i].is_none() && l.contains(&whats[i]));
                    if let Some(i) = i {
                        found[i] = Some(l);
                    }
                }
                Err(_) => {
                    let missing: Vec<_> = (0..whats.len())
                        .filter(|&i| found[i].is_none())
                        .map(|i| &whats[i])
                        .collect();
                    panic!("{}: no {missing:?} within {within:?}", self.name)
                }
            }
        }
        found.into_iter().map(Option::unwrap).collect()
    }
}

/// `received N` of a media stop line.
fn received(line: &str) -> u32 {
    line.rsplit(' ').next().unwrap().parse().unwrap()
}

/// Asterisk with Open DPMA, configured for `atas`.
struct Pbx {
    _log: ShowOnPanic,
    _asterisk: KillOnDrop,
    dir: tempfile::TempDir,
    server: String,
    prefix: PathBuf,
    conf: PathBuf,
}

impl Pbx {
    fn start(atas: Atas, registrar: Registrar) -> Option<Pbx> {
        Pbx::start_with(atas, registrar, "")
    }

    /// `pjsip` is appended to pjsip.conf; `{etc}` in it is the
    /// configuration's directory, which holds `cert.pem` and `key.pem`.
    fn start_with(atas: Atas, registrar: Registrar, pjsip: &str) -> Option<Pbx> {
        let prefix = test_inputs::input("asterisk")?;
        let modules = test_inputs::input("asterisk-modules")?;
        let dir = temp();
        let port = free_port();
        let pjsip = pjsip.replace("{etc}", &dir.path().join("etc").display().to_string());
        let conf = configure(dir.path(), &prefix, &modules, port, atas, registrar, &pjsip);
        Some(Pbx {
            _asterisk: start_asterisk(&prefix, &conf),
            _log: ShowOnPanic(dir.path().join("log/messages.log")),
            dir,
            server: format!("sip:proxy@127.0.0.1:{port}"),
            prefix,
            conf,
        })
    }

    fn cli(&self, command: &str) -> String {
        let out = Command::new(self.prefix.join("bin/asterisk"))
            .arg("-C")
            .arg(&self.conf)
            .arg("-rx")
            .arg(command)
            .output()
            .unwrap();
        String::from_utf8_lossy(&out.stdout).into_owned()
    }

    fn sim(&self, name: &'static str, ip: &str, mac: &str, model: &str) -> Sim {
        Sim::start(name, self.dir.path(), ip, mac, &self.server, model)
    }
}

#[test]
fn provision_and_call() {
    let Some(pbx) = Pbx::start(
        &[
            ("000b82000001", &[2001, 2002]),
            ("000b82000002", &[2003, 2004]),
        ],
        Registrar::Asterisk,
    ) else {
        return;
    };
    let mut a = pbx.sim("a", "127.0.0.2", "000b82000001", "HT502");
    let mut b = pbx.sim("b", "127.0.0.3", "000b82000002", "HT502");
    let wait = common::HANG;
    a.expect("dpma: provisioned", wait);
    b.expect("dpma: provisioned", wait);
    a.expect("line 0: registered", wait);
    b.expect("line 0: registered", wait);

    a.send("offhook 1");
    a.expect("line 1: tone Dial", wait);
    a.send("dial 1 2003#");
    b.expect("line 1: ringing 2001", wait);
    a.expect("line 1: tone Ringback", wait);
    b.send("offhook 1");
    b.expect("line 1: media start leg 0", wait);
    a.expect("line 1: media start leg 0", wait);
    std::thread::sleep(Duration::from_secs(2));
    a.send("onhook 1");
    let stop = a.expect("line 1: media stop leg 0", wait);
    assert!(received(&stop) > 0, "{stop}");
    b.expect("line 1: tone Reorder", wait);
    b.send("onhook 1");
    let stop = b.expect("line 1: media stop leg 0", wait);
    assert!(received(&stop) > 0, "{stop}");
}

/// Two GXW4008s: each line of one calls a line of the other, all eight
/// calls at once.
#[test]
fn eight_lines_eight_calls() {
    let a_lines: Vec<u32> = (2001..=2008).collect();
    let b_lines: Vec<u32> = (2009..=2016).collect();
    let Some(pbx) = Pbx::start(
        &[("000b82000001", &a_lines), ("000b82000002", &b_lines)],
        Registrar::Asterisk,
    ) else {
        return;
    };
    let mut a = pbx.sim("a", "127.0.0.4", "000b82000001", "GXW4008");
    let mut b = pbx.sim("b", "127.0.0.5", "000b82000002", "GXW4008");
    let each = |f: &dyn Fn(u32) -> String| (1..=8).map(f).collect::<Vec<_>>();
    let wait = common::HANG;
    for sim in [&a, &b] {
        sim.expect("dpma: provisioned", wait);
        sim.expect_all(&each(&|n| format!("line {}: registered", n - 1)), wait);
    }

    for n in 1..=8 {
        a.send(&format!("offhook {n}"));
    }
    a.expect_all(&each(&|n| format!("line {n}: tone Dial")), wait);
    for n in 1..=8 {
        a.send(&format!("dial {n} {}#", 2008 + n));
    }
    b.expect_all(&each(&|n| format!("line {n}: ringing {}", 2000 + n)), wait);
    for n in 1..=8 {
        b.send(&format!("offhook {n}"));
    }
    for sim in [&a, &b] {
        sim.expect_all(&each(&|n| format!("line {n}: media start leg 0")), wait);
    }
    std::thread::sleep(Duration::from_secs(2));
    for n in 1..=8 {
        a.send(&format!("onhook {n}"));
    }
    for stop in a.expect_all(&each(&|n| format!("line {n}: media stop leg 0")), wait) {
        assert!(received(&stop) > 0, "{stop}");
    }
    // The far end's hang-up stops the media.
    let mut ends = each(&|n| format!("line {n}: media stop leg 0"));
    ends.extend(each(&|n| format!("line {n}: tone Reorder")));
    for stop in &b.expect_all(&ends, wait)[..8] {
        assert!(received(stop) > 0, "{stop}");
    }
    for n in 1..=8 {
        b.send(&format!("onhook {n}"));
    }
}

/// With its primary registrar unreachable, a line registers with the
/// alternate one that Open DPMA provisions.
#[test]
fn alternate_registrar() {
    let Some(pbx) = Pbx::start(&[("000b82000003", &[2021, 2022])], Registrar::Failover) else {
        return;
    };
    let a = pbx.sim("a", "127.0.0.6", "000b82000003", "HT502");
    let wait = Duration::from_secs(60);
    a.expect("dpma: provisioned", wait);
    a.expect("switching to 127.0.0.1", wait);
    a.expect("sip: account 2021 registered with 127.0.0.1", wait);
    a.expect("line 0: registered", wait);
}

fn set(c: &common::Client, id: &str, value: &str) {
    let req = pb::SetSettingsRequest {
        changes: vec![pb::SettingChange {
            id: id.into(),
            value: value.into(),
        }],
    };
    let _: pb::SetSettingsResponse = c.call("ConfigService/SetSettings", &req);
}

/// The status of the first response past 100 Trying to a request that
/// `request` writes for its source address, sent from `from` to `to`'s
/// SIP port.
fn ask(from: &str, to: &str, request: impl Fn(std::net::SocketAddr) -> String) -> u16 {
    let socket = std::net::UdpSocket::bind((from, 0)).unwrap();
    socket
        .set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    let request = request(socket.local_addr().unwrap());
    socket.send_to(request.as_bytes(), (to, 5060)).unwrap();
    let mut buf = [0u8; 4096];
    loop {
        let (len, _) = socket.recv_from(&mut buf).expect("an answer");
        let text = String::from_utf8_lossy(&buf[..len]);
        let code: u16 = text.split(' ').nth(1).unwrap().parse().unwrap();
        if code != 100 {
            return code;
        }
    }
}

fn invite(from: &str, to: &str, n: u32) -> u16 {
    ask(from, to, |me| {
        format!(
            "INVITE sip:2031@{to}:5060 SIP/2.0\r\nVia: SIP/2.0/UDP {me};branch=z9hG4bKlocal{n};rport\r\n\
             Max-Forwards: 70\r\nFrom: <sip:200@{me}>;tag=caller{n}\r\nTo: <sip:2031@{to}>\r\n\
             Call-ID: local{n}@test\r\nCSeq: 1 INVITE\r\nContact: <sip:200@{me}>\r\nContent-Length: 0\r\n\r\n"
        )
    })
}

fn check_sync(from: &str, to: &str) -> u16 {
    ask(from, to, |me| {
        format!(
            "NOTIFY sip:2031@{to}:5060 SIP/2.0\r\nVia: SIP/2.0/UDP {me};branch=z9hG4bKsync;rport\r\n\
             Max-Forwards: 70\r\nFrom: <sip:proxy@{me}>;tag=sync\r\nTo: <sip:2031@{to}>\r\n\
             Call-ID: sync@test\r\nCSeq: 1 NOTIFY\r\nEvent: check-sync\r\n\
             Subscription-State: active\r\nContent-Length: 0\r\n\r\n"
        )
    })
}

/// The web UI's SIP settings: UDP off stops registering over UDP,
/// `accept_local_calls` refuses calls that do not come from the
/// registrar, and with `check_sync` on, a check-sync NOTIFY fetches the
/// configuration again.
#[test]
fn sip_settings() {
    let Some(pbx) = Pbx::start(&[("000b82000004", &[2031, 2032])], Registrar::Asterisk) else {
        return;
    };
    let a = pbx.sim("a", "127.0.0.7", "000b82000004", "HT502");
    let wait = common::HANG;
    a.expect("dpma: provisioned", wait);
    a.expect("line 0: registered", wait);
    let web = a.client();

    set(&web, "sip.udp_enabled", "false");
    a.expect("line 0: registration failed", wait);
    set(&web, "sip.udp_enabled", "true");
    a.expect("line 0: registered", wait);

    set(&web, "sip.accept_local_calls", "ACCEPT_LOCAL_CALLS_NONE");
    assert_eq!(invite("127.0.0.8", "127.0.0.7", 1), 403);
    set(&web, "sip.accept_local_calls", "ACCEPT_LOCAL_CALLS_ANY");
    assert_eq!(invite("127.0.0.8", "127.0.0.7", 2), 180);

    // Asterisk provisions `enable_check_sync=no`.
    set(&web, "sip.check_sync", "true");
    assert_eq!(check_sync("127.0.0.8", "127.0.0.7"), 200);
    a.expect("sip: check-sync received", wait);
}

/// Asterisk calls a line over a TCP connection and another over a TLS
/// connection that it opens to the simulator's listeners.
#[test]
fn calls_over_tcp_and_tls() {
    let ip = "127.0.0.11";
    let contact = |user: u32, transport: &str, port: u16| {
        format!(
            "[{user}]\ntype=endpoint\ncontext=default\ndisallow=all\nallow=ulaw\naors={user}\n\
             transport=transport-{transport}\ndirect_media=no\n\n\
             [{user}]\ntype=aor\ncontact=sip:{user}@{ip}:{port};transport={transport}\n\n"
        )
    };
    let tls_port = free_port();
    let pjsip = format!(
        "[transport-tcp]\ntype=transport\nprotocol=tcp\nbind=127.0.0.1:{}\n\n\
         [transport-tls]\ntype=transport\nprotocol=tls\nbind=127.0.0.1:{tls_port}\n\
         method=tlsv1_2\ncert_file={{etc}}/cert.pem\npriv_key_file={{etc}}/key.pem\n\n{}{}",
        free_port(),
        contact(2041, "tcp", 5060),
        contact(2042, "tls", 5061),
    );
    let Some(pbx) = Pbx::start_with(&[], Registrar::Asterisk, &pjsip) else {
        return;
    };
    let mut a = pbx.sim("a", ip, "000b82000005", "HT502");
    let web = a.client();
    let _: pb::SkipProvisioningResponse = web.call(
        "ProvisioningService/SkipProvisioning",
        &pb::SkipProvisioningRequest::default(),
    );
    for (line, user, transport) in [(1, 2041, "TRANSPORT_TCP"), (2, 2042, "TRANSPORT_TLS")] {
        let req = pb::SetSettingsRequest {
            changes: [
                ("enabled", "true".to_string()),
                ("register", "false".into()),
                ("username", user.to_string()),
                ("primary.server", "127.0.0.1".into()),
                ("primary.transport", transport.into()),
            ]
            .into_iter()
            .map(|(id, value)| pb::SettingChange {
                id: format!("accounts.{line}.{id}"),
                value,
            })
            .collect(),
        };
        let _: pb::SetSettingsResponse = web.call("ConfigService/SetSettings", &req);
    }
    let wait = common::HANG;
    a.expect_all(
        &[
            "sip: accepting TCP on port 5060".into(),
            "sip: accepting TLS on port 5061".into(),
        ],
        wait,
    );

    for (n, user) in [(1, 2041), (2, 2042)] {
        pbx.cli(&format!(
            "channel originate PJSIP/{user} application Wait 30"
        ));
        a.expect(&format!("line {n}: ringing"), wait);
        a.send(&format!("offhook {n}"));
        a.expect(&format!("line {n}: media start leg 0"), wait);
        a.send(&format!("onhook {n}"));
        a.expect(&format!("line {n}: media stop leg 0"), wait);
    }
}
