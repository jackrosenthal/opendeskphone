//! The user agent against Asterisk on loopback: accounts of one user agent,
//! over UDP and TCP, register with digest and call each other through the
//! server, which also relays a hold; a third account takes calls with SDES
//! SRTP.  The accounts over TCP and TLS register again when their
//! connections break.
//!
//! Asterisk is `test-inputs/asterisk` (see the `test-inputs` crate).

mod common;

use common::*;
use opendeskphone_sip::{
    AccountConfig, AccountId, CallEvent, CallId, Codec, EndCause, Media, MediaOffer, SrtpMode,
    Transport, UaEvent,
};
use std::net::Ipv4Addr;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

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
    // A file copied from a read-only installation is read-only itself.
    let _ = std::fs::remove_file(path);
    std::fs::write(path, text).unwrap();
}

/// A temp directory whose paths are short enough for a Unix socket.
fn temp() -> tempfile::TempDir {
    let dir = tempfile::Builder::new().prefix("sa").tempdir().unwrap();
    if dir.path().as_os_str().len() < 60 {
        return dir;
    }
    tempfile::Builder::new()
        .prefix("sa")
        .tempdir_in("/tmp")
        .unwrap()
}

fn configure(dir: &Path, prefix: &Path, port: u16, tls: Ipv4Addr) -> PathBuf {
    let etc = dir.join("etc");
    std::fs::create_dir_all(&etc).unwrap();
    for entry in std::fs::read_dir(prefix.join("etc/asterisk")).expect("the sample configuration") {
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
            prefix.join("lib/asterisk/modules").display(),
            prefix.join("var/lib/asterisk").display()
        ),
    );
    // The modules that only complain here (hardware, other servers) stay
    // out, as in the main role's Asterisk test.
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
    let mut modules = String::from("[modules]\nautoload=yes\n");
    for m in noload {
        modules += &format!("noload => {m}.so\n");
    }
    write(&etc.join("modules.conf"), &modules);
    write(
        &etc.join("logger.conf"),
        "[general]\n[logfiles]\nmessages.log => notice,warning,error,verbose\n",
    );
    write(
        &etc.join("rtp.conf"),
        "[general]\nrtpstart=31000\nrtpend=31999\n",
    );
    let endpoint = |user: &str, name: &str, extra: &str| {
        format!(
            "[{user}]\ntype=endpoint\ncontext=default\ndisallow=all\nallow=ulaw,alaw\nauth={user}\naors={user}\n\
             direct_media=no\nrewrite_contact=yes\ncallerid=\"{name}\" <{user}>\n{extra}\n\
             [{user}]\ntype=auth\nauth_type=userpass\nusername={user}\npassword=secret{user}\n\n\
             [{user}]\ntype=aor\nmax_contacts=1\nremove_existing=yes\n\n"
        )
    };
    write(
        &etc.join("pjsip.conf"),
        &format!(
            "[transport-udp]\ntype=transport\nprotocol=udp\nbind=127.0.0.1:{port}\n\n\
             [transport-tcp]\ntype=transport\nprotocol=tcp\nbind=127.0.0.1:{port}\n\n\
             [transport-tls]\ntype=transport\nprotocol=tls\nbind={tls}:5061\nmethod=tlsv1_2\n\
             cert_file={d}/etc/cert.pem\npriv_key_file={d}/etc/key.pem\n\n{}{}{}{}",
            endpoint("1001", "Alice Example", ""),
            endpoint("1002", "Bob Example", ""),
            endpoint("1003", "Carol Secure", "media_encryption=sdes\n"),
            endpoint("1004", "Dave Example", ""),
        ),
    );
    let data = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data");
    std::fs::copy(data.join("test-cert.pem"), etc.join("cert.pem")).unwrap();
    std::fs::copy(data.join("test-key.pem"), etc.join("key.pem")).unwrap();
    write(
        &etc.join("extensions.conf"),
        "[default]\nexten => _100X,1,Dial(PJSIP/${EXTEN},30)\nsame => n,Hangup()\n",
    );
    for sub in ["lib/keys", "spool", "run", "log", "sbin"] {
        std::fs::create_dir_all(dir.join(sub)).unwrap();
    }
    etc.join("asterisk.conf")
}

fn cli(prefix: &Path, conf: &Path, command: &str) -> Option<String> {
    let out = Command::new(prefix.join("bin/asterisk"))
        .arg("-C")
        .arg(conf)
        .arg("-rx")
        .arg(command)
        .output()
        .unwrap();
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).into_owned())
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
    while cli(prefix, conf, "core waitfullybooted").is_none() {
        assert!(
            start.elapsed() < Duration::from_secs(120),
            "Asterisk did not boot"
        );
        std::thread::sleep(Duration::from_millis(100));
    }
    asterisk
}

fn account(id: u8, user: &str, transport: Transport, port: u16) -> AccountConfig {
    let mut a = AccountConfig::new(AccountId(id), user, format!("secret{user}"), "127.0.0.1");
    a.primary.port = port;
    a.primary.transport = transport;
    a.mwi_subscribe = false;
    a
}

fn offer(port: u16) -> MediaOffer {
    MediaOffer {
        local_rtp: format!("127.0.0.1:{port}").parse().unwrap(),
        codecs: vec![Codec::Pcmu, Codec::Pcma],
        ptime_ms: 20,
        t38: false,
    }
}

/// The first event `pick` takes, keeping the others for later.
#[track_caller]
fn take<T>(
    h: &Harness,
    stash: &mut Vec<UaEvent>,
    mut pick: impl FnMut(&UaEvent) -> Option<T>,
) -> T {
    if let Some(i) = stash.iter().position(|e| pick(e).is_some()) {
        return pick(&stash.remove(i)).unwrap();
    }
    loop {
        let e = h.event();
        match pick(&e) {
            Some(t) => return t,
            None => stash.push(e),
        }
    }
}

fn call_event(
    id: CallId,
    f: impl Fn(&CallEvent) -> bool,
) -> impl FnMut(&UaEvent) -> Option<CallEvent> {
    move |e| match e {
        UaEvent::Call(i, c) if *i == id && f(c) => Some(c.clone()),
        _ => None,
    }
}

#[test]
fn calls_through_asterisk() {
    let Some(prefix) = test_inputs::input("asterisk") else {
        return;
    };
    let dir = temp();
    let port = free_port();
    // TLS listens on its default port, so on an address of its own.
    let tls = Ipv4Addr::new(127, 0, 0, 2 + (port % 250) as u8);
    let conf = configure(dir.path(), &prefix, port, tls);
    let _show = ShowOnPanic(dir.path().join("log/messages.log"));
    let _asterisk = start_asterisk(&prefix, &conf);

    let h = Harness::start_with(TestTls::real());
    let mut stash = Vec::new();
    h.set_account(account(0, "1001", Transport::Udp, port));
    h.set_account(account(1, "1002", Transport::Tcp, port));
    let mut secure = account(2, "1003", Transport::Udp, port);
    secure.primary.srtp = SrtpMode::Required;
    h.set_account(secure);
    let mut tls_line = account(3, "1004", Transport::Tls, 0);
    tls_line.primary.server = tls.to_string();
    h.set_account(tls_line);
    let registered = |stash: &mut Vec<UaEvent>, want: AccountId| {
        take(&h, stash, |e| match e {
            UaEvent::Registered { account, .. } if *account == want => Some(()),
            _ => None,
        })
    };
    for want in [0, 1, 2, 3].map(AccountId) {
        registered(&mut stash, want);
    }
    // The URI leaves out the TLS port, the transport's default.
    let dialed = h.dialed();
    assert!(
        dialed.iter().all(|a| *a.ip() != tls || a.port() == 5061),
        "{dialed:?}"
    );
    let contacts = cli(&prefix, &conf, "pjsip show contacts").unwrap();
    assert!(contacts.contains("1001/sip:1001@127.0.0.1"), "{contacts}");
    assert!(contacts.contains("1002/sip:1002@127.0.0.1"), "{contacts}");

    // 1001 calls 1002, which rings and answers.
    let a = h.call(AccountId(0), "1002", offer(16384)).unwrap();
    let (b, caller) = take(&h, &mut stash, |e| match e {
        UaEvent::Incoming(i) if i.account == AccountId(1) => Some((i.call, i.caller.clone())),
        _ => None,
    });
    assert_eq!(
        (caller.name.as_str(), caller.number.as_str()),
        ("Alice Example", "1001")
    );
    h.with(move |ua| ua.ring(b)).unwrap();
    take(
        &h,
        &mut stash,
        call_event(a, |c| matches!(c, CallEvent::Progress { media: None, .. })),
    );
    let m = h
        .with(move |ua| ua.answer(b, offer(16386)))
        .unwrap()
        .unwrap();
    assert_eq!(m.codec, Codec::Pcmu);
    assert!(m.send && m.recv);
    let m = answered(&h, &mut stash, a);
    assert_eq!(m.codec, Codec::Pcmu);
    assert!(m.send && m.recv);

    // 1001 holds and resumes.
    h.with(move |ua| ua.hold(a)).unwrap();
    let m = media(&h, &mut stash, a);
    assert!(!m.recv, "{m:?}");
    h.with(move |ua| ua.resume(a)).unwrap();
    let m = media(&h, &mut stash, a);
    assert!(m.send && m.recv, "{m:?}");

    // 1002 hangs up; 1001 hears the BYE.
    h.with(move |ua| ua.hangup(b)).unwrap();
    take(
        &h,
        &mut stash,
        call_event(a, |c| *c == CallEvent::Ended(EndCause::RemoteHangup)),
    );

    // 1001 calls 1003, whose leg is SRTP.
    let a = h.call(AccountId(0), "1003", offer(16388)).unwrap();
    let c = take(&h, &mut stash, |e| match e {
        UaEvent::Incoming(i) if i.account == AccountId(2) => Some(i.call),
        _ => None,
    });
    let m = h
        .with(move |ua| ua.answer(c, offer(16390)))
        .unwrap()
        .unwrap();
    assert!(m.srtp.is_some(), "{m:?}");
    let m = answered(&h, &mut stash, a);
    assert!(m.srtp.is_none(), "{m:?}");
    h.with(move |ua| ua.hangup(a)).unwrap();
    take(
        &h,
        &mut stash,
        call_event(c, |c| *c == CallEvent::Ended(EndCause::RemoteHangup)),
    );
    // Asterisk may still count the call as the far leg's BYE reaches 1003.
    let start = Instant::now();
    loop {
        let channels = cli(&prefix, &conf, "core show channels count").unwrap();
        if channels.contains("0 active calls") {
            break;
        }
        assert!(start.elapsed() < WAIT, "{channels}");
        std::thread::sleep(Duration::from_millis(100));
    }

    h.cut();
    for want in [1, 3].map(AccountId) {
        registered(&mut stash, want);
    }
    assert_eq!(h.dialed().len(), dialed.len() + 2);
    // Asterisk forgets the old connections' contacts as it notices.
    let start = Instant::now();
    loop {
        let contacts = cli(&prefix, &conf, "pjsip show contacts").unwrap();
        if ["1002", "1004"]
            .iter()
            .all(|u| contacts.contains(&format!("{u}/sip:{u}@127.0.0.1")))
        {
            break;
        }
        assert!(start.elapsed() < WAIT, "{contacts}");
        std::thread::sleep(Duration::from_millis(100));
    }
}

#[track_caller]
fn answered(h: &Harness, stash: &mut Vec<UaEvent>, id: CallId) -> Media {
    match take(
        h,
        stash,
        call_event(id, |c| matches!(c, CallEvent::Answered { .. })),
    ) {
        CallEvent::Answered { media, .. } => media,
        _ => unreachable!(),
    }
}

#[track_caller]
fn media(h: &Harness, stash: &mut Vec<UaEvent>, id: CallId) -> Media {
    match take(
        h,
        stash,
        call_event(id, |c| matches!(c, CallEvent::Media(_))),
    ) {
        CallEvent::Media(m) => m,
        _ => unreachable!(),
    }
}
