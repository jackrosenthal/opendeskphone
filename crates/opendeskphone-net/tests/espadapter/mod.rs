//! A stand-in for the ESP32-C3 Wi-Fi adapter on a pseudo-terminal: the
//! link protocol as the firmware speaks it, and behind it one access point
//! with a DHCP server and a gateway that answers ARP and pings.  An adapter
//! with a build takes firmware updates, and restarts into the image.

use std::collections::VecDeque;
use std::io;
use std::net::Ipv4Addr;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use opendeskphone_espwifi::adapter::{Action, Link, Received};
use opendeskphone_espwifi::{
    self as proto, AdapterHello, Build, Decoder, Join, Reason, ScanResult, Security, State, Status,
    ToAdapter, ToHost, UpdateError, UpdateState, UpdateStatus, capability, channel,
};
use opendeskphone_net::dhcp4::{self, MsgType};
use opendeskphone_net::packet::{build_udp4, checksum, parse_udp4};
use sha2::{Digest, Sha256};
use tokio::io::unix::AsyncFd;
use tokio::time::{Instant, sleep_until};

pub const MAC: [u8; 6] = [0x34, 0x85, 0x18, 0x00, 0x00, 0x01];
pub const SSID: &[u8] = b"testnet";
pub const PASSPHRASE: &str = "correct horse";
pub const GATEWAY: Ipv4Addr = Ipv4Addr::new(10, 98, 0, 1);
pub const LEASED: Ipv4Addr = Ipv4Addr::new(10, 98, 0, 50);
const GATEWAY_MAC: [u8; 6] = [0x02, 0x98, 0, 0, 0, 1];
const BSSID: [u8; 6] = [0x02, 0x98, 0, 0, 0, 2];

/// What the test can see and change.
#[derive(Default)]
pub struct Shared {
    /// Send and take nothing, as an unplugged adapter.
    pub silent: bool,
    /// Start over with a new boot, as a reset adapter.
    pub reboot: bool,
    pub sessions: u32,
    pub joins: Vec<(Vec<u8>, bool)>,
    pub set_baud: Vec<u32>,
    pub pings: u32,
    pub dhcp_acks: u32,
    /// The firmware the hello names, or `None` for the hello of the first
    /// firmware, which takes no updates.
    pub build: Option<Build>,
    pub updates_begun: u32,
    pub installed: u32,
    /// Go silent once an image has this many bytes.
    pub cut_at: Option<u32>,
    /// Write the image wrong, so that the hash does not match.
    pub corrupt: bool,
    /// Come back from an install with the build from before, as a firmware
    /// that fails the trial does.
    pub roll_back: bool,
}

/// A pseudo-terminal whose other end is at `path`, a link that a new
/// terminal can replace.
pub struct Pty {
    pub master: OwnedFd,
    /// Held open so that the terminal keeps its settings while the phone's
    /// side reopens it.
    _slave: OwnedFd,
}

impl Pty {
    pub fn open(path: &PathBuf) -> io::Result<Pty> {
        // SAFETY: plain calls on a descriptor this function owns; ptsname
        // returns a static buffer copied before the next call.
        unsafe {
            let m = libc::posix_openpt(
                libc::O_RDWR | libc::O_NOCTTY | libc::O_NONBLOCK | libc::O_CLOEXEC,
            );
            if m < 0 {
                return Err(io::Error::last_os_error());
            }
            let master = OwnedFd::from_raw_fd(m);
            if libc::grantpt(m) != 0 || libc::unlockpt(m) != 0 {
                return Err(io::Error::last_os_error());
            }
            let name = std::ffi::CStr::from_ptr(libc::ptsname(m)).to_owned();
            let s = libc::open(
                name.as_ptr(),
                libc::O_RDWR | libc::O_NOCTTY | libc::O_CLOEXEC,
            );
            if s < 0 {
                return Err(io::Error::last_os_error());
            }
            let slave = OwnedFd::from_raw_fd(s);
            let mut t: libc::termios = std::mem::zeroed();
            libc::tcgetattr(s, &mut t);
            libc::cfmakeraw(&mut t);
            libc::tcsetattr(s, libc::TCSANOW, &t);
            let _ = std::fs::remove_file(path);
            std::os::unix::fs::symlink(name.to_str().unwrap(), path)?;
            Ok(Pty {
                master,
                _slave: slave,
            })
        }
    }
}

struct Adapter {
    shared: Arc<Mutex<Shared>>,
    fd: AsyncFd<OwnedFd>,
    out: VecDeque<u8>,
    link: Link,
    start: Instant,
    boot_id: u32,
    wifi: VecDeque<Queued>,
    ethernet: VecDeque<Vec<u8>>,
    status: Status,
    last_status: Instant,
    /// A join that completes at this time.
    joining: Option<(Instant, bool)>,
    /// An image being received: the size, hash, and bytes so far.
    update: Option<(u32, [u8; 32], Vec<u8>)>,
    update_out: VecDeque<UpdateStatus>,
    /// After an install, when to restart.
    restart_at: Option<Instant>,
}

fn new_link(boot_id: u32, build: Option<Build>) -> Link {
    let capabilities = capability::WIFI
        | if build.is_some() {
            capability::FIRMWARE_UPDATE
        } else {
            0
        };
    let hello = AdapterHello {
        version: proto::VERSION,
        capabilities,
        mac: MAC,
        max_baud: 3_000_000,
        boot_id,
        build,
    };
    Link::new(hello, 4, 8, u16::from(build.is_some()))
}

pub async fn run(pty: Pty, shared: Arc<Mutex<Shared>>) {
    // SAFETY: the descriptor is owned by the `AsyncFd`, which neither closes
    // nor replaces it while registered.
    let fd = unsafe { AsyncFd::register(pty.master) }.unwrap();
    let _slave = pty._slave;
    let now = Instant::now();
    let build = shared.lock().unwrap().build;
    let mut a = Adapter {
        shared,
        fd,
        out: VecDeque::new(),
        link: new_link(1, build),
        start: now,
        boot_id: 1,
        wifi: VecDeque::new(),
        ethernet: VecDeque::new(),
        status: Status::default(),
        last_status: now,
        joining: None,
        update: None,
        update_out: VecDeque::new(),
        restart_at: None,
    };
    a.run().await
}

/// A frame of the Wi-Fi channel waiting for the phone's credit.
enum Queued {
    Status(Status),
    Scan {
        id: u8,
        bssid: [u8; 6],
        rssi: i8,
        freq_mhz: u16,
        security: Security,
        ssid: Vec<u8>,
    },
}

impl Adapter {
    fn now(&self) -> Duration {
        self.start.elapsed()
    }

    fn forget(&mut self) {
        self.status = Status::default();
        self.joining = None;
        self.wifi.clear();
        self.ethernet.clear();
        self.update = None;
        self.update_out.clear();
    }

    fn send_status(&mut self) {
        self.wifi.push_back(Queued::Status(self.status));
        self.last_status = Instant::now();
    }

    async fn run(&mut self) {
        let mut decoder = Decoder::<{ proto::MAX_FRAME }>::new();
        let mut buf = [0u8; 4096];
        loop {
            let restart = self.restart_at.is_some_and(|t| Instant::now() >= t);
            let (silent, reboot, build) = {
                let mut sh = self.shared.lock().unwrap();
                (
                    sh.silent,
                    std::mem::take(&mut sh.reboot) || restart,
                    sh.build,
                )
            };
            if reboot {
                self.boot_id += 1;
                self.link = new_link(self.boot_id, build);
                self.out.clear();
                self.restart_at = None;
                self.forget();
            }
            if silent {
                self.out.clear();
            } else {
                self.tick();
            }
            let wake = Instant::now() + Duration::from_millis(20);
            tokio::select! {
                r = self.fd.readable() => {
                    let mut g = r.unwrap();
                    // SAFETY: the pointer and length describe `buf`.
                    let n = unsafe { libc::read(g.get_inner().as_raw_fd(), buf.as_mut_ptr().cast(), buf.len()) };
                    if n < 0 {
                        g.clear_ready();
                        continue;
                    }
                    if silent {
                        continue;
                    }
                    for &b in &buf[..n as usize] {
                        if let Some(Ok(f)) = decoder.feed(b) {
                            let payload = f.payload.to_vec();
                            let f = proto::Frame { payload: &payload, ..f };
                            self.on_frame(f);
                        }
                    }
                }
                r = self.fd.writable(), if !self.out.is_empty() => {
                    let mut g = r.unwrap();
                    let (a, _) = self.out.as_slices();
                    // SAFETY: the pointer and length describe `a`.
                    let n = unsafe { libc::write(g.get_inner().as_raw_fd(), a.as_ptr().cast(), a.len()) };
                    if n < 0 {
                        g.clear_ready();
                    } else {
                        self.out.drain(..n as usize);
                    }
                }
                _ = sleep_until(wake) => {}
            }
        }
    }

    fn tick(&mut self) {
        let mut buf = [0u8; proto::MAX_ENCODED];
        loop {
            let now = self.now();
            match self.link.poll(now, &mut buf) {
                Action::Send(n) => self.out.extend(&buf[..n]),
                Action::SendAndSwitch(n, b) => {
                    self.out.extend(&buf[..n]);
                    self.shared.lock().unwrap().set_baud.push(b);
                    self.link.switched(b, now, true);
                }
                Action::Switch(b) => self.link.switched(b, now, false),
                Action::Ended => self.forget(),
                Action::Idle(_) => break,
            }
        }
        if !self.link.session() {
            return;
        }
        let now = Instant::now();
        if let Some((at, ok)) = self.joining
            && now >= at
        {
            self.joining = None;
            if ok {
                self.status.state = State::Connected;
                self.status.bssid = BSSID;
                self.status.rssi = -45;
                self.status.freq_mhz = 2437;
            } else {
                self.status.state = State::Disconnected;
                self.status.reason = Reason::WrongPassphrase;
                self.status.code = 15;
            }
            self.send_status();
        }
        if now >= self.last_status + Duration::from_secs(1) {
            self.send_status();
        }
        while self.link.can_send(channel::WIFI)
            && let Some(q) = self.wifi.pop_front()
        {
            let now = self.now();
            let n = match &q {
                Queued::Status(st) => self.link.encode(&ToHost::Status(*st), now, &mut buf),
                Queued::Scan {
                    id,
                    bssid,
                    rssi,
                    freq_mhz,
                    security,
                    ssid,
                } => self.link.encode(
                    &ToHost::ScanResult(ScanResult {
                        id: *id,
                        bssid: *bssid,
                        rssi: *rssi,
                        freq_mhz: *freq_mhz,
                        security: *security,
                        ssid,
                    }),
                    now,
                    &mut buf,
                ),
            };
            self.out.extend(&buf[..n]);
        }
        while self.link.can_send(channel::UPDATE)
            && let Some(st) = self.update_out.pop_front()
        {
            let n = self
                .link
                .encode(&ToHost::UpdateStatus(st), self.now(), &mut buf);
            self.out.extend(&buf[..n]);
        }
        while self.link.can_send(channel::ETHERNET)
            && let Some(f) = self.ethernet.pop_front()
        {
            let n = self
                .link
                .encode(&ToHost::Ethernet(&f), self.now(), &mut buf);
            self.out.extend(&buf[..n]);
        }
    }

    fn on_frame(&mut self, f: proto::Frame<'_>) {
        let now = Instant::now();
        let msg = match self.link.on_frame(&f, self.now()) {
            Received::Nothing => return,
            Received::Started { .. } => {
                self.shared.lock().unwrap().sessions += 1;
                self.forget();
                self.last_status = now - Duration::from_secs(1);
                return;
            }
            Received::Ethernet(e) => {
                let e = e.to_vec();
                self.link.release(channel::ETHERNET);
                if self.status.state == State::Connected
                    && let Some(reply) = self.network(&e)
                {
                    self.ethernet.push_back(reply);
                }
                return;
            }
            Received::Update(m) => {
                self.on_update(m);
                self.link.release(channel::UPDATE);
                return;
            }
            Received::Wifi(m) => m,
        };
        match msg {
            ToAdapter::Scan { id, .. } => {
                if id != self.status.scan {
                    let ap =
                        |ssid: &[u8], last: u8, rssi: i8, freq_mhz: u16, security: Security| {
                            Queued::Scan {
                                id,
                                bssid: [2, 0x98, 0, 0, 0, last],
                                rssi,
                                freq_mhz,
                                security,
                                ssid: ssid.to_vec(),
                            }
                        };
                    self.wifi.extend([
                        ap(SSID, BSSID[5], -45, 2437, Security::Wpa2Psk),
                        ap(b"cafe", 3, -60, 2412, Security::Open),
                        ap(b"wpa3only", 4, -50, 2462, Security::Unsupported),
                        // A network that hides its name.
                        ap(b"", 5, -30, 2412, Security::Wpa2Psk),
                    ]);
                    self.status.scan = id;
                }
                self.send_status();
            }
            ToAdapter::Join(Join {
                id,
                ssid,
                passphrase,
                hidden,
                ..
            }) => {
                if id != self.status.command {
                    self.shared
                        .lock()
                        .unwrap()
                        .joins
                        .push((ssid.to_vec(), hidden));
                    self.status.command = id;
                    self.status.reason = Reason::None;
                    if ssid == SSID {
                        self.status.state = State::Connecting;
                        self.joining = Some((
                            now + Duration::from_millis(300),
                            passphrase == PASSPHRASE.as_bytes(),
                        ));
                    } else {
                        self.status.state = State::Disconnected;
                        self.status.reason = Reason::NotFound;
                        self.status.code = 201;
                    }
                }
                self.send_status();
            }
            ToAdapter::Leave { id } => {
                if id != self.status.command {
                    self.status = Status {
                        command: id,
                        scan: self.status.scan,
                        reason: Reason::Left,
                        ..Status::default()
                    };
                    self.joining = None;
                }
                self.send_status();
            }
            _ => {}
        }
        self.link.release(channel::WIFI);
    }

    fn on_update(&mut self, m: ToAdapter<'_>) {
        let status = |state, received| UpdateStatus { state, received };
        let st = match (m, &mut self.update) {
            (ToAdapter::UpdateBegin { size, sha256 }, _) => {
                self.shared.lock().unwrap().updates_begun += 1;
                self.update = Some((size, sha256, Vec::new()));
                status(UpdateState::Receiving, 0)
            }
            (ToAdapter::UpdateData { offset, data }, Some((_, _, image))) => {
                if offset as usize != image.len() {
                    status(UpdateState::Receiving, image.len() as u32)
                } else {
                    image.extend_from_slice(data);
                    let mut sh = self.shared.lock().unwrap();
                    if sh.cut_at.is_some_and(|at| image.len() as u32 >= at) {
                        sh.cut_at = None;
                        sh.silent = true;
                    }
                    return;
                }
            }
            (ToAdapter::UpdateEnd, Some((size, sha256, image))) => {
                if image.len() as u32 != *size {
                    status(UpdateState::Receiving, image.len() as u32)
                } else {
                    let mut sh = self.shared.lock().unwrap();
                    if sh.corrupt {
                        image[100] ^= 1;
                    }
                    let st = if Sha256::digest(&image[..]).as_slice() != sha256 {
                        status(UpdateState::Failed(UpdateError::BadHash), 0)
                    } else {
                        sh.installed += 1;
                        if !sh.roll_back {
                            sh.build = Build::from_app_image(image);
                        }
                        self.restart_at = Some(Instant::now() + Duration::from_millis(100));
                        status(UpdateState::Installed, *size)
                    };
                    self.update = None;
                    st
                }
            }
            _ => status(UpdateState::Idle, 0),
        };
        self.update_out.push_back(st);
    }

    /// The network behind the access point: answer ARP for the gateway,
    /// pings to it, and DHCP.
    fn network(&mut self, f: &[u8]) -> Option<Vec<u8>> {
        if f.len() < 14 {
            return None;
        }
        let ethertype = u16::from_be_bytes([f[12], f[13]]);
        let p = &f[14..];
        let frame = |dst: [u8; 6], ethertype: u16, payload: &[u8]| {
            let mut out = dst.to_vec();
            out.extend_from_slice(&GATEWAY_MAC);
            out.extend_from_slice(&ethertype.to_be_bytes());
            out.extend_from_slice(payload);
            out
        };
        match ethertype {
            0x0806 if p.len() >= 28 && p[7] == 1 && p[24..28] == GATEWAY.octets() => {
                let mut r = p[..28].to_vec();
                r[7] = 2;
                r[8..14].copy_from_slice(&GATEWAY_MAC);
                r[14..18].copy_from_slice(&GATEWAY.octets());
                r[18..28].copy_from_slice(&p[8..18]);
                Some(frame(MAC, 0x0806, &r))
            }
            0x0800 if p.len() >= 28 && p[9] == 1 && p[16..20] == GATEWAY.octets() => {
                let ihl = (p[0] & 0xf) as usize * 4;
                let total = u16::from_be_bytes([p[2], p[3]]) as usize;
                if p.get(ihl) != Some(&8) || total > p.len() {
                    return None;
                }
                self.shared.lock().unwrap().pings += 1;
                let mut r = p[..total].to_vec();
                r.copy_within(12..16, 16);
                r[12..16].copy_from_slice(&GATEWAY.octets());
                r[10..12].fill(0);
                let sum = checksum(&r[..ihl], 0);
                r[10..12].copy_from_slice(&sum.to_be_bytes());
                r[ihl] = 0;
                r[ihl + 2..ihl + 4].fill(0);
                let sum = checksum(&r[ihl..], 0);
                r[ihl + 2..ihl + 4].copy_from_slice(&sum.to_be_bytes());
                Some(frame(MAC, 0x0800, &r))
            }
            0x0800 => {
                let u = parse_udp4(p)?;
                if u.dport != 67 {
                    return None;
                }
                let req = dhcp4::Message::parse(u.payload)?;
                let kind = match req.msg_type()? {
                    MsgType::Discover => MsgType::Offer,
                    MsgType::Request => {
                        self.shared.lock().unwrap().dhcp_acks += 1;
                        MsgType::Ack
                    }
                    _ => return None,
                };
                let mut reply = req.clone();
                reply.op = 2;
                reply.options.clear();
                reply.yiaddr = LEASED;
                reply.siaddr = GATEWAY;
                reply.set_type(kind);
                reply
                    .options
                    .insert(dhcp4::OPT_SERVER_ID, GATEWAY.octets().to_vec());
                reply
                    .options
                    .insert(dhcp4::OPT_LEASE_TIME, 600u32.to_be_bytes().to_vec());
                reply
                    .options
                    .insert(dhcp4::OPT_SUBNET, vec![255, 255, 255, 0]);
                reply
                    .options
                    .insert(dhcp4::OPT_ROUTER, GATEWAY.octets().to_vec());
                let ip = build_udp4(GATEWAY, 67, Ipv4Addr::BROADCAST, 68, 0, &reply.encode());
                Some(frame([0xff; 6], 0x0800, &ip))
            }
            _ => None,
        }
    }
}
