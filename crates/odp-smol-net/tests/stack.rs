//! Two stacks joined by an in-memory Ethernet pair, on embassy-executor's
//! std platform.  Stack A is the device under test; stack B plays the
//! network's servers.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::future::Future;
use std::io::{Read as _, Write as _};
use std::net::{Ipv4Addr, SocketAddrV4};
use std::pin::Pin;
use std::rc::Rc;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration as StdDuration;

use embassy_executor::{Executor, Spawner};
use embassy_sync::blocking_mutex::raw::NoopRawMutex;
use embassy_sync::signal::Signal;
use embassy_time::{Duration, Timer, with_timeout};
use odp_smol_net::tls::client_config;
use odp_smol_net::{Sntp, Stack, TcpSocket};
use opendeskphone_platform::{Net, NetConfig, TcpStream, UdpSocket as _};
use opendeskphone_tls::{TlsError, TlsStream, Verify};
use smoltcp::phy::{Device, DeviceCapabilities, Medium, RxToken, TxToken};

const A_MAC: [u8; 6] = [0x02, 0, 0, 0, 0, 0xa];
const B_MAC: [u8; 6] = [0x02, 0, 0, 0, 0, 0xb];
const B_ADDR: Ipv4Addr = Ipv4Addr::new(10, 0, 0, 1);
const A_ADDR: Ipv4Addr = Ipv4Addr::new(10, 0, 0, 2);
const LEASED: Ipv4Addr = Ipv4Addr::new(10, 0, 0, 50);

type Queue = Rc<RefCell<VecDeque<Vec<u8>>>>;
type Wake = Rc<Signal<NoopRawMutex, ()>>;

struct PairEnd {
    inbox: Queue,
    peer_inbox: Queue,
    peer_wake: Wake,
}

struct Rx(Vec<u8>);
struct Tx<'a>(&'a PairEnd);

impl RxToken for Rx {
    fn consume<R, F: FnOnce(&[u8]) -> R>(self, f: F) -> R {
        f(&self.0)
    }
}

impl TxToken for Tx<'_> {
    fn consume<R, F: FnOnce(&mut [u8]) -> R>(self, len: usize, f: F) -> R {
        let mut frame = vec![0; len];
        let r = f(&mut frame);
        self.0.peer_inbox.borrow_mut().push_back(frame);
        self.0.peer_wake.signal(());
        r
    }
}

impl Device for PairEnd {
    type RxToken<'a> = Rx;
    type TxToken<'a> = Tx<'a>;

    fn receive(&mut self, _: smoltcp::time::Instant) -> Option<(Rx, Tx<'_>)> {
        let frame = self.inbox.borrow_mut().pop_front()?;
        Some((Rx(frame), Tx(self)))
    }

    fn transmit(&mut self, _: smoltcp::time::Instant) -> Option<Tx<'_>> {
        Some(Tx(self))
    }

    fn capabilities(&self) -> DeviceCapabilities {
        let mut caps = DeviceCapabilities::default();
        caps.medium = Medium::Ethernet;
        caps.max_transmission_unit = 1514;
        caps
    }
}

type TestStack = &'static Stack<PairEnd>;

#[embassy_executor::task(pool_size = 64)]
async fn boxed(f: Pin<Box<dyn Future<Output = ()>>>) {
    f.await
}

fn spawn(spawner: Spawner, f: impl Future<Output = ()> + 'static) {
    spawner.spawn(boxed(Box::pin(f)).unwrap());
}

/// The wall clock is the process's: a test that sets it, or that waits for
/// SNTP to, holds this.
static WALL_CLOCK: Mutex<()> = Mutex::new(());

fn wall_clock() -> MutexGuard<'static, ()> {
    WALL_CLOCK.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Runs `test` on its own executor thread; fails on a panic or after 120 s.
fn run_test<F: Future<Output = ()> + 'static>(test: impl FnOnce(Spawner) -> F + Send + 'static) {
    let (done, finished) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let executor = Box::leak(Box::new(Executor::new()));
        executor.run(move |spawner| {
            let test = test(spawner);
            spawn(spawner, async move {
                test.await;
                done.send(()).unwrap();
            });
        })
    });
    finished
        .recv_timeout(StdDuration::from_secs(120))
        .expect("the test panicked or timed out");
}

fn static_config(address: Ipv4Addr) -> NetConfig {
    NetConfig {
        address,
        prefix_len: 24,
        gateway: None,
        dns: heapless::Vec::new(),
        ntp: None,
        tftp_server_name: None,
    }
}

/// Starts both stacks; `a` is A's static configuration (DHCP when `None`).
fn stacks(spawner: Spawner, a: Option<NetConfig>) -> (TestStack, TestStack) {
    let (a_inbox, b_inbox): (Queue, Queue) = Default::default();
    let (a_wake, b_wake): (Wake, Wake) = Default::default();
    let a_dev = PairEnd {
        inbox: a_inbox.clone(),
        peer_inbox: b_inbox.clone(),
        peer_wake: b_wake.clone(),
    };
    let b_dev = PairEnd {
        inbox: b_inbox,
        peer_inbox: a_inbox,
        peer_wake: a_wake.clone(),
    };
    let a: TestStack = Box::leak(Box::new(Stack::new(a_dev, A_MAC, 1, a)));
    let b: TestStack = Box::leak(Box::new(Stack::new(
        b_dev,
        B_MAC,
        2,
        Some(static_config(B_ADDR)),
    )));
    spawn(
        spawner,
        async move { a.run(async || a_wake.wait().await).await },
    );
    spawn(
        spawner,
        async move { b.run(async || b_wake.wait().await).await },
    );
    (a, b)
}

// --- DHCP, DNS, mDNS-SD, and SNTP ---

/// 2030-01-01T00:00:00Z.
const NTP_FIXTURE_TIME: u64 = 1_893_456_000;

async fn dhcp_server(b: TestStack) {
    use smoltcp::wire::{DhcpMessageType, DhcpOption, DhcpPacket, DhcpRepr};
    let socket = b.udp_bind(67).unwrap();
    let mut buf = vec![0; 1500];
    let options = [
        DhcpOption {
            kind: 42,
            data: &B_ADDR.octets(),
        },
        DhcpOption {
            kind: 66,
            data: b"sip://10.0.0.1",
        },
    ];
    loop {
        let (n, _) = socket.recv_from(&mut buf).await.unwrap();
        let packet = DhcpPacket::new_checked(&buf[..n]).unwrap();
        let request = DhcpRepr::parse(&packet).unwrap();
        let message_type = match request.message_type {
            DhcpMessageType::Discover => DhcpMessageType::Offer,
            DhcpMessageType::Request => DhcpMessageType::Ack,
            _ => continue,
        };
        let reply = DhcpRepr {
            message_type,
            transaction_id: request.transaction_id,
            secs: 0,
            client_hardware_address: request.client_hardware_address,
            client_ip: Ipv4Addr::UNSPECIFIED,
            your_ip: LEASED,
            server_ip: B_ADDR,
            router: Some(B_ADDR),
            subnet_mask: Some(Ipv4Addr::new(255, 255, 255, 0)),
            relay_agent_ip: Ipv4Addr::UNSPECIFIED,
            broadcast: false,
            requested_ip: None,
            client_identifier: None,
            server_identifier: Some(B_ADDR),
            parameter_request_list: None,
            dns_servers: Some([B_ADDR].into_iter().collect()),
            max_size: None,
            lease_duration: Some(3600),
            renew_duration: None,
            rebind_duration: None,
            additional_options: &options,
        };
        let mut out = vec![0; reply.buffer_len()];
        reply
            .emit(&mut DhcpPacket::new_unchecked(&mut out[..]))
            .unwrap();
        socket
            .send_to(&out, SocketAddrV4::new(Ipv4Addr::BROADCAST, 68))
            .await
            .unwrap();
    }
}

fn a_record<'a>(name: simple_dns::Name<'a>, addr: Ipv4Addr) -> simple_dns::ResourceRecord<'a> {
    simple_dns::ResourceRecord::new(
        name,
        simple_dns::CLASS::IN,
        60,
        simple_dns::rdata::RData::A(simple_dns::rdata::A {
            address: addr.into(),
        }),
    )
}

async fn dns_server(b: TestStack) {
    let socket = b.udp_bind(53).unwrap();
    let mut buf = vec![0; 1500];
    loop {
        let (n, from) = socket.recv_from(&mut buf).await.unwrap();
        let query = simple_dns::Packet::parse(&buf[..n]).unwrap();
        let mut reply = query.into_reply();
        let question = reply.questions[0].clone();
        if question.qname.to_string() == "pbx.example" {
            reply.answers.push(a_record(question.qname, B_ADDR));
        } else {
            *reply.rcode_mut() = simple_dns::RCODE::NameError;
        }
        socket
            .send_to(&reply.build_bytes_vec().unwrap(), from)
            .await
            .unwrap();
    }
}

async fn mdns_responder(b: TestStack) {
    use simple_dns::rdata::{PTR, RData, SRV};
    use simple_dns::{CLASS, Name, Packet, ResourceRecord};
    let socket = b.udp_bind(5353).unwrap();
    b.join_multicast(odp_smol_net::mdns::GROUP).unwrap();
    let mut buf = vec![0; 1500];
    loop {
        let (n, _) = socket.recv_from(&mut buf).await.unwrap();
        let query = Packet::parse(&buf[..n]).unwrap();
        if query.questions[0].qname.to_string() != "_digiumproxy._udp.local" {
            continue;
        }
        let instance = Name::new_unchecked("PBX._digiumproxy._udp.local");
        let mut reply = Packet::new_reply(0);
        reply.set_flags(simple_dns::PacketFlag::AUTHORITATIVE_ANSWER);
        reply.answers.push(ResourceRecord::new(
            Name::new_unchecked("_digiumproxy._udp.local"),
            CLASS::IN,
            120,
            RData::PTR(PTR(instance.clone())),
        ));
        reply.additional_records.push(ResourceRecord::new(
            instance,
            CLASS::IN,
            120,
            RData::SRV(SRV {
                priority: 0,
                weight: 0,
                port: 5060,
                target: Name::new_unchecked("pbx.local"),
            }),
        ));
        reply
            .additional_records
            .push(a_record(Name::new_unchecked("pbx.local"), B_ADDR));
        socket
            .send_to(
                &reply.build_bytes_vec().unwrap(),
                SocketAddrV4::new(odp_smol_net::mdns::GROUP, 5353),
            )
            .await
            .unwrap();
    }
}

async fn ntp_server(b: TestStack) {
    let socket = b.udp_bind(123).unwrap();
    let mut buf = vec![0; 1500];
    let ntp_seconds = (NTP_FIXTURE_TIME + 2_208_988_800) as u32;
    loop {
        let (n, from) = socket.recv_from(&mut buf).await.unwrap();
        assert_eq!(n, 48);
        let mut reply = [0u8; 48];
        reply[0] = 0x24; // LI 0, version 4, mode 4 (server)
        reply[1] = 1; // stratum
        reply[2] = 6; // poll
        reply[3] = 0xec; // precision
        reply[12..16].copy_from_slice(b"GPS\0");
        reply[16..20].copy_from_slice(&(ntp_seconds - 1).to_be_bytes());
        reply[24..32].copy_from_slice(&buf[40..48]);
        reply[32..36].copy_from_slice(&ntp_seconds.to_be_bytes());
        reply[40..44].copy_from_slice(&ntp_seconds.to_be_bytes());
        socket.send_to(&reply, from).await.unwrap();
    }
}

#[test]
fn dhcp_dns_mdns_sntp() {
    let _clock = wall_clock();
    run_test(|spawner| async move {
        let (a, b) = stacks(spawner, None);
        a.set_sntp(Some(Sntp {
            server: "ntp.example".into(),
            prefer_dhcp: true,
            resync: Duration::from_secs(3600),
        }));
        spawn(spawner, dhcp_server(b));
        spawn(spawner, dns_server(b));
        spawn(spawner, mdns_responder(b));
        spawn(spawner, ntp_server(b));

        let config = with_timeout(Duration::from_secs(30), a.config())
            .await
            .unwrap();
        assert_eq!(config.address, LEASED);
        assert_eq!(config.prefix_len, 24);
        assert_eq!(config.gateway, Some(B_ADDR));
        assert_eq!(config.dns.as_slice(), &[B_ADDR]);
        assert_eq!(config.ntp, Some(B_ADDR));
        assert_eq!(config.tftp_server_name.as_deref(), Some("sip://10.0.0.1"));

        assert_eq!(a.resolve("pbx.example").await.unwrap(), B_ADDR);
        assert!(a.resolve("missing.example").await.is_err());
        assert_eq!(
            a.resolve("10.1.2.3").await.unwrap(),
            Ipv4Addr::new(10, 1, 2, 3)
        );

        let services = a
            .browse("_digiumproxy._udp.local", Duration::from_secs(2))
            .await;
        assert_eq!(services.len(), 1);
        assert_eq!(services[0].host.as_str(), "pbx.local");
        assert_eq!(services[0].addr, B_ADDR);
        assert_eq!(services[0].port, 5060);

        for _ in 0..100 {
            if a.unix_time()
                .is_some_and(|t| t.abs_diff(NTP_FIXTURE_TIME) < 5)
            {
                return;
            }
            Timer::after_millis(100).await;
        }
        panic!("SNTP never set the clock: {:?}", a.unix_time());
    });
}

// --- UDP ---

#[test]
fn udp_echo() {
    run_test(|spawner| async move {
        let (a, b) = stacks(spawner, Some(static_config(A_ADDR)));
        let server = b.udp_bind(7).unwrap();
        spawn(spawner, async move {
            let mut buf = vec![0; 2048];
            loop {
                let (n, from) = server.recv_from(&mut buf).await.unwrap();
                server.send_to(&buf[..n], from).await.unwrap();
            }
        });

        let client = a.udp_bind(0).unwrap();
        assert!(b.udp_bind(7).is_err());
        let mut buf = vec![0; 2048];
        for i in 0..20u8 {
            let datagram = vec![i; 100 + 50 * usize::from(i)];
            client
                .send_to(&datagram, SocketAddrV4::new(B_ADDR, 7))
                .await
                .unwrap();
            let (n, from) = client.recv_from(&mut buf).await.unwrap();
            assert_eq!(from, SocketAddrV4::new(B_ADDR, 7));
            assert_eq!(&buf[..n], &datagram[..]);
        }
    });
}

// --- TCP ---

const BODY_LEN: usize = 1 << 20;

fn body_byte(i: usize) -> u8 {
    (i * 7 % 251) as u8
}

#[test]
fn tcp_1mib() {
    run_test(|spawner| async move {
        let (a, b) = stacks(spawner, Some(static_config(A_ADDR)));
        spawn(spawner, async move {
            let mut tcp = b.tcp_accept(80).await.unwrap();
            let body: Vec<u8> = (0..BODY_LEN).map(body_byte).collect();
            for chunk in body.chunks(3000) {
                tcp.write_all(chunk).await.unwrap();
            }
            tcp.close().await;
        });

        let mut tcp = a.tcp_connect(SocketAddrV4::new(B_ADDR, 80)).await.unwrap();
        let mut received = 0;
        let mut buf = [0; 1500];
        loop {
            let n = tcp.read(&mut buf).await.unwrap();
            if n == 0 {
                break;
            }
            for (i, &byte) in buf[..n].iter().enumerate() {
                assert_eq!(byte, body_byte(received + i));
            }
            received += n;
        }
        assert_eq!(received, BODY_LEN);
    });
}

#[test]
fn tcp_connect_refused() {
    run_test(|spawner| async move {
        let (a, _) = stacks(spawner, Some(static_config(A_ADDR)));
        assert!(matches!(
            a.tcp_connect(SocketAddrV4::new(B_ADDR, 81)).await,
            Err(opendeskphone_platform::NetError::Refused)
        ));
    });
}

// --- TLS ---

struct Pki {
    ca_pem: String,
    chain: Vec<rustls::pki_types::CertificateDer<'static>>,
    key: rustls::pki_types::PrivateKeyDer<'static>,
}

/// A CA and a server certificate for `names`, signed by the CA; an RSA
/// server key when `rsa`, else ECDSA P-256.
fn pki(names: &[&str], rsa: bool) -> Pki {
    use rcgen::{BasicConstraints, CertificateParams, CertifiedIssuer, IsCa, KeyPair};
    let mut ca_params = CertificateParams::new(Vec::<String>::new()).unwrap();
    ca_params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    let ca = CertifiedIssuer::self_signed(ca_params, KeyPair::generate().unwrap()).unwrap();
    let key = if rsa {
        KeyPair::from_pem(include_str!("fixtures/rsa-2048.pem")).unwrap()
    } else {
        KeyPair::generate().unwrap()
    };
    let names: Vec<String> = names.iter().map(|s| s.to_string()).collect();
    let cert = CertificateParams::new(names)
        .unwrap()
        .signed_by(&key, &ca)
        .unwrap();
    Pki {
        ca_pem: ca.pem(),
        chain: vec![cert.der().clone(), ca.der().clone()],
        key: rustls::pki_types::PrivateKeyDer::try_from(key.serialize_der()).unwrap(),
    }
}

fn server_config(
    pki: &Pki,
    version: &'static rustls::SupportedProtocolVersion,
) -> Arc<rustls::ServerConfig> {
    #[allow(deprecated)]
    let provider = rustls::crypto::ring::default_provider();
    let config = rustls::ServerConfig::builder_with_provider(Arc::new(provider))
        .with_protocol_versions(&[version])
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(pki.chain.clone(), pki.key.clone_key())
        .unwrap();
    Arc::new(config)
}

/// Echoes application data until the client closes; records the version.
async fn tls_echo_server(
    mut tcp: TcpSocket,
    config: Arc<rustls::ServerConfig>,
    version: Rc<RefCell<Option<rustls::ProtocolVersion>>>,
) {
    let mut conn = rustls::ServerConnection::new(config).unwrap();
    let mut buf = vec![0; 32768];
    let mut out = Vec::new();
    loop {
        while conn.wants_write() {
            out.clear();
            conn.write_tls(&mut out).unwrap();
            tcp.write_all(&out).await.unwrap();
        }
        let n = tcp.read(&mut buf).await.unwrap();
        if n == 0 {
            return;
        }
        let mut input = &buf[..n];
        while !input.is_empty() {
            conn.read_tls(&mut input).unwrap();
            if conn.process_new_packets().is_err() {
                // Sends the alert, then gives up.
                out.clear();
                let _ = conn.write_tls(&mut out);
                let _ = tcp.write_all(&out).await;
                return;
            }
        }
        *version.borrow_mut() = conn.protocol_version();
        let mut plain = vec![0; 32768];
        loop {
            match conn.reader().read(&mut plain) {
                Ok(0) => {
                    conn.send_close_notify();
                    out.clear();
                    conn.write_tls(&mut out).unwrap();
                    tcp.write_all(&out).await.unwrap();
                    tcp.close().await;
                    return;
                }
                Ok(k) => conn.writer().write_all(&plain[..k]).unwrap(),
                Err(_) => break,
            }
        }
    }
}

async fn read_exact(stream: &mut impl TcpStream, mut buf: &mut [u8]) {
    while !buf.is_empty() {
        let n = stream.read(buf).await.unwrap();
        assert_ne!(n, 0, "the stream ended early");
        buf = &mut buf[n..];
    }
}

/// Connects A to a TLS echo server on B and checks that data round-trips.
async fn tls_round_trip(
    spawner: Spawner,
    pki: Pki,
    version: &'static rustls::SupportedProtocolVersion,
    client: Arc<rustls::ClientConfig>,
    server_name: &'static str,
) -> Result<rustls::ProtocolVersion, TlsError> {
    let (a, b) = stacks(spawner, Some(static_config(A_ADDR)));
    let config = server_config(&pki, version);
    let negotiated = Rc::new(RefCell::new(None));
    let n = negotiated.clone();
    spawn(spawner, async move {
        let tcp = b.tcp_accept(5061).await.unwrap();
        tls_echo_server(tcp, config, n).await;
    });

    let tcp = a
        .tcp_connect(SocketAddrV4::new(B_ADDR, 5061))
        .await
        .unwrap();
    let mut tls =
        TlsStream::connect(tcp, client, server_name, &opendeskphone_platform::Inline).await?;
    tls.write_all(b"PING\r\n").await.unwrap();
    let mut pong = [0; 6];
    read_exact(&mut tls, &mut pong).await;
    assert_eq!(&pong, b"PING\r\n");
    let message: Vec<u8> = (0..8192).map(|i| (i % 253) as u8).collect();
    for _ in 0..8 {
        tls.write_all(&message).await.unwrap();
        let mut echo = vec![0; message.len()];
        read_exact(&mut tls, &mut echo).await;
        assert_eq!(echo, message);
    }
    tls.close().await;
    let version = negotiated.borrow().unwrap();
    Ok(version)
}

fn verified(pki: &Pki) -> Arc<rustls::ClientConfig> {
    client_config(Verify::Roots {
        roots: &[pki.ca_pem.as_bytes()],
        wildcards: true,
    })
    .unwrap()
}

/// Sets the wall clock to the host's, for the certificates' dates.
fn set_clock() -> MutexGuard<'static, ()> {
    let clock = wall_clock();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap();
    odp_smol_net::set_unix_time(now.as_micros() as u64);
    clock
}

#[test]
fn tls13_verified_ecdsa() {
    let _clock = set_clock();
    run_test(|spawner| async move {
        let pki = pki(&["pbx.test"], false);
        let client = verified(&pki);
        let version = tls_round_trip(spawner, pki, &rustls::version::TLS13, client, "pbx.test")
            .await
            .unwrap();
        assert_eq!(version, rustls::ProtocolVersion::TLSv1_3);
    });
}

#[test]
fn tls12_verified_rsa_ip_name() {
    let _clock = set_clock();
    run_test(|spawner| async move {
        let pki = pki(&["10.0.0.1"], true);
        let client = verified(&pki);
        let version = tls_round_trip(spawner, pki, &rustls::version::TLS12, client, "10.0.0.1")
            .await
            .unwrap();
        assert_eq!(version, rustls::ProtocolVersion::TLSv1_2);
    });
}

#[test]
fn tls_rejects_wrong_name() {
    let _clock = set_clock();
    run_test(|spawner| async move {
        let pki = pki(&["pbx.test"], false);
        let client = verified(&pki);
        let r = tls_round_trip(spawner, pki, &rustls::version::TLS13, client, "other.test").await;
        assert!(r.is_err());
    });
}

#[test]
fn tls_unverified_accepts_unknown_ca() {
    run_test(|spawner| async move {
        let pki = pki(&["pbx.test"], true);
        let version = tls_round_trip(
            spawner,
            pki,
            &rustls::version::TLS12,
            client_config(Verify::Any).unwrap(),
            "pbx.test",
        )
        .await
        .unwrap();
        assert_eq!(version, rustls::ProtocolVersion::TLSv1_2);
    });
}
