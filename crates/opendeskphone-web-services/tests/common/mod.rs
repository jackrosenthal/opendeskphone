//! The no-OS server on host sockets with a mock app, run by embassy's std
//! executor on its own thread.  The mock's TLS is plain TCP.

use std::io::{Read as _, Write as _};
use std::net::{Ipv4Addr, Shutdown, SocketAddrV4, TcpListener};
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use async_io::Async;
use dpma_proto::config as cfg;
use embassy_time::Duration;
use embedded_io_async::Read;
use opendeskphone_config::nvstore::{ConfigStore, Provisioning};
use opendeskphone_platform::{Net, NetConfig, NetError, Service, TcpStream, UdpSocket};
use opendeskphone_state::{self as st, Command, Reply, Store};
use opendeskphone_web_services::server::{App, Application, serve};
use opendeskphone_web_services::{Code, Error, metrics, pb};

/// Port 443 and port 80 on free local ports.
pub struct HostNet {
    https: Async<TcpListener>,
    http: Async<TcpListener>,
}

pub struct HostTcp(Async<std::net::TcpStream>);

pub struct NoUdp;

impl UdpSocket for NoUdp {
    async fn send_to(&self, _: &[u8], _: SocketAddrV4) -> Result<(), NetError> {
        unimplemented!()
    }
    async fn recv_from(&self, _: &mut [u8]) -> Result<(usize, SocketAddrV4), NetError> {
        unimplemented!()
    }
    fn local_addr(&self) -> SocketAddrV4 {
        unimplemented!()
    }
}

impl TcpStream for HostTcp {
    async fn read(&mut self, buf: &mut [u8]) -> Result<usize, NetError> {
        self.0
            .read_with(|mut s| s.read(buf))
            .await
            .map_err(|_| NetError::Reset)
    }
    async fn write_all(&mut self, mut data: &[u8]) -> Result<(), NetError> {
        while !data.is_empty() {
            let n = self
                .0
                .write_with(|mut s| s.write(data))
                .await
                .map_err(|_| NetError::Reset)?;
            data = &data[n..];
        }
        Ok(())
    }
    async fn close(&mut self) {
        let _ = self.0.get_ref().shutdown(Shutdown::Write);
        // Drain what the client still sends, as a TCP stack does after FIN,
        // so the kernel does not answer unread data with a reset.
        let mut buf = [0; 4096];
        while let Ok(n) = self.0.read_with(|mut s| s.read(&mut buf)).await {
            if n == 0 {
                break;
            }
        }
    }
    fn remote_addr(&self) -> Option<SocketAddrV4> {
        match self.0.get_ref().peer_addr() {
            Ok(std::net::SocketAddr::V4(a)) => Some(a),
            _ => None,
        }
    }
}

impl Net for HostNet {
    type Udp = NoUdp;
    type Tcp = HostTcp;
    async fn config(&self) -> NetConfig {
        NetConfig {
            address: Ipv4Addr::LOCALHOST,
            prefix_len: 8,
            gateway: None,
            dns: heapless::Vec::new(),
            ntp: None,
            tftp_server_name: None,
        }
    }
    fn link_up(&self) -> bool {
        true
    }
    fn udp_bind(&self, _: u16) -> Result<NoUdp, NetError> {
        unimplemented!()
    }
    async fn tcp_connect(&self, _: SocketAddrV4) -> Result<HostTcp, NetError> {
        unimplemented!()
    }
    async fn tcp_accept(&self, port: u16) -> Result<HostTcp, NetError> {
        let listener = match port {
            443 => &self.https,
            80 => &self.http,
            _ => unimplemented!(),
        };
        let (s, _) = listener.accept().await.map_err(|_| NetError::Reset)?;
        Ok(HostTcp(s))
    }
    async fn resolve(&self, _: &str) -> Result<Ipv4Addr, NetError> {
        unimplemented!()
    }
    async fn browse(&self, _: &str, _: Duration) -> heapless::Vec<Service, 4> {
        unimplemented!()
    }
    fn unix_time(&self) -> Option<u64> {
        None
    }
}

/// What the mock app holds, and what it saw.
pub struct Seen {
    pub store: Store,
    pub settings: Mutex<ConfigStore>,
    generation: AtomicU64,
    pub reboots: AtomicU32,
    pub resets: AtomicU32,
    /// The upload that waits for its install.
    pub received: Mutex<Option<Vec<u8>>>,
    /// The last upload installed.
    pub firmware: Mutex<Option<Vec<u8>>>,
}

impl Default for Seen {
    fn default() -> Self {
        let store = Store::new(st::Model::Ht502);
        store.update::<st::System, _>(|s| {
            s.version = "3.1.1".parse().unwrap();
            s.phase = st::Phase::Running;
            s.mac = Some([0, 0x0b, 0x82, 0, 0, 1]);
            s.hostname = "ht502-000001".into();
        });
        store.update::<st::Network, _>(|n| n.ipv4.address = Some(Ipv4Addr::LOCALHOST));
        store.update::<st::Update, _>(|u| {
            u.running_bank = Some(st::Bank::B);
            u.trial = st::TrialBoot::Pending { boots_left: 2 };
        });
        Seen {
            store,
            settings: Mutex::new(settings()),
            generation: AtomicU64::default(),
            reboots: AtomicU32::default(),
            resets: AtomicU32::default(),
            received: Mutex::default(),
            firmware: Mutex::default(),
        }
    }
}

#[derive(Default)]
pub struct Mock(pub Arc<Seen>);

impl App for Mock {
    type Tls<T: TcpStream> = T;
    type Services = Application;

    async fn tls<T: TcpStream>(&self, tcp: T) -> Option<T> {
        Some(tcp)
    }
    fn store(&self) -> &Store {
        &self.0.store
    }
    fn fill_random(&self, buf: &mut [u8]) {
        static NEXT: AtomicU32 = AtomicU32::new(1);
        for b in buf {
            *b = NEXT.fetch_add(97, Ordering::Relaxed) as u8;
        }
    }
    async fn command(&self, _: Command) -> Result<Reply, Error> {
        Err(Error::new(Code::Unimplemented, "unimplemented"))
    }
    fn read_settings<R>(&self, f: impl FnOnce(&ConfigStore, u64) -> R) -> R {
        f(
            &self.0.settings.lock().unwrap(),
            self.0.generation.load(Ordering::SeqCst),
        )
    }
    async fn change<R>(
        &self,
        _: bool,
        f: impl FnOnce(&mut ConfigStore) -> Result<R, Error>,
    ) -> Result<(R, u64), Error> {
        let r = f(&mut self.0.settings.lock().unwrap())?;
        Ok((r, self.0.generation.fetch_add(1, Ordering::SeqCst) + 1))
    }
    /// A file that starts with "stock" is stock firmware.
    async fn receive_firmware<R: Read>(
        &self,
        image: &mut R,
        allow_other_model: bool,
    ) -> Result<(String, bool), Error> {
        let mut all = Vec::new();
        let mut buf = [0; 4096];
        loop {
            let n = image
                .read(&mut buf)
                .await
                .map_err(|_| Error::new(Code::Internal, "read"))?;
            if n == 0 {
                break;
            }
            all.extend_from_slice(&buf[..n]);
        }
        if all.starts_with(b"bad") {
            return Err(Error::new(
                Code::InvalidArgument,
                "The file is not a firmware image.",
            ));
        }
        if all.starts_with(b"other") && !allow_other_model {
            return Err(Error::new(
                Code::InvalidArgument,
                "The file is for another model.",
            ));
        }
        let stock = all.starts_with(b"stock");
        *self.0.received.lock().unwrap() = Some(all);
        Ok(("3.1.9".into(), stock))
    }
    async fn install_upload(&self) -> Result<(), Error> {
        *self.0.firmware.lock().unwrap() = self.0.received.lock().unwrap().take();
        Ok(())
    }
    async fn discard_upload(&self) {
        self.0.received.lock().unwrap().take();
    }
    fn setting_choices(&self, id: &str) -> Vec<pb::SettingChoice> {
        match id {
            "region.line_country" => [("usa", "United States"), ("deu", "Germany")]
                .into_iter()
                .map(|(value, label)| pb::SettingChoice {
                    value: value.into(),
                    label: label.into(),
                    ..Default::default()
                })
                .collect(),
            _ => Vec::new(),
        }
    }
    fn fxs_lines(&self) -> Vec<pb::FxsLineStatus> {
        vec![
            pb::FxsLineStatus {
                index: 0,
                off_hook: true,
                remote: "Alice <200>".into(),
                ..Default::default()
            },
            pb::FxsLineStatus {
                index: 1,
                ringing: true,
                ..Default::default()
            },
        ]
    }
    async fn scrape(&self) -> metrics::Scrape {
        metrics::Scrape {
            links: vec![metrics::Link {
                port: metrics::Port::Lan,
                up: true,
                speed_mbps: Some(100),
                full_duplex: Some(true),
            }],
            ..Default::default()
        }
    }
    async fn reboot(&self, _: &'static str) {
        self.0.reboots.fetch_add(1, Ordering::SeqCst);
    }
    async fn factory_reset(&self) {
        self.0.resets.fetch_add(1, Ordering::SeqCst);
    }
}

#[embassy_executor::task(pool_size = 32)]
async fn web(net: &'static HostNet, app: &'static Mock) {
    serve(net, app).await;
}

/// A running server: its "HTTPS" and HTTP ports and the mock's state.
pub struct Server {
    pub https: u16,
    pub http: u16,
    pub seen: Arc<Seen>,
}

pub fn start() -> Server {
    let https = TcpListener::bind("127.0.0.1:0").unwrap();
    let http = TcpListener::bind("127.0.0.1:0").unwrap();
    let mock: &'static Mock = Box::leak(Box::default());
    let server = Server {
        https: https.local_addr().unwrap().port(),
        http: http.local_addr().unwrap().port(),
        seen: mock.0.clone(),
    };
    let net: &'static HostNet = Box::leak(Box::new(HostNet {
        https: Async::new(https).unwrap(),
        http: Async::new(http).unwrap(),
    }));
    std::thread::spawn(move || {
        let executor = Box::leak(Box::new(embassy_executor::Executor::new()));
        executor.run(|spawner| spawner.spawn(web(net, mock).unwrap()));
    });
    server
}

/// Two lines with hold on, in the United States, provisioned with an
/// account on line 1.
fn settings() -> ConfigStore {
    let mut defaults = cfg::Config::default();
    for (path, value) in [
        ("region.line_country", "usa"),
        ("lines.1.hold", "true"),
        ("lines.2.hold", "true"),
    ] {
        cfg::Fields::set_path(&mut defaults, path, value).unwrap();
    }
    let mut store = ConfigStore::open(Vec::new(), defaults);
    store.update_provisioning(|p: &mut Provisioning| {
        p.server_url = "sip:proxy@pbx.example:5060".into();
        let c = p
            .config
            .get_or_insert_default()
            .config
            .get_or_insert_default();
        c.accounts.get_or_insert_default().items = vec![cfg::Account {
            index: Some(1),
            username: Some("100".into()),
            password: Some("secret".into()),
            primary: cfg::Host {
                server: Some("pbx.example".into()),
                ..Default::default()
            }
            .into(),
            ..Default::default()
        }];
    });
    store
}
