//! Both ends of a tunnel through a TLS-terminating forwarder.

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use opendeskphone_satellite::client::{self, Tunnel};
use opendeskphone_satellite::credentials::Identity;
use opendeskphone_satellite::server::{self, Directory, Registrar, Tunnels};
use opendeskphone_satellite::{Credentials, Url, pq};
use opendeskphone_tls::{Verify, certificate};
use rustls::ClientConfig;
use rustls::time_provider::DefaultTimeProvider;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream, UdpSocket};
use tokio::time::timeout;

const LOCAL: IpAddr = IpAddr::V4(Ipv4Addr::LOCALHOST);

#[derive(Default)]
struct Phones(Mutex<Vec<(Vec<u8>, String)>>);

impl Directory for Phones {
    fn phone(&self, certificate: &[u8]) -> Option<String> {
        let phones = self.0.lock().unwrap();
        let found = phones.iter().find(|(c, _)| c == certificate);
        found.map(|(_, name)| name.clone())
    }

    fn registrar(&self) -> Registrar {
        Registrar {
            address: LOCAL,
            uri: "sip:proxy@127.0.0.1:5060".into(),
        }
    }
}

struct Site {
    proxy: SocketAddr,
    server: Identity,
    phones: Arc<Phones>,
    tunnels: Tunnels,
}

impl Site {
    async fn new() -> Self {
        let server = Identity::generate("server").unwrap();
        let phones = Arc::new(Phones::default());
        let listener = TcpListener::bind((LOCAL, 0)).await.unwrap();
        let backend = listener.local_addr().unwrap();
        let (identity, directory) = (server.clone(), phones.clone());
        let tunnels = Tunnels::default();
        let served = tunnels.clone();
        tokio::spawn(async move { server::serve(listener, &identity, directory, served).await });

        let provider = Arc::new(pq::preferred());
        let fill = |b: &mut [u8]| getrandom::fill(b).map_err(|e| e.to_string());
        let (web, _) = certificate::stored_or_new(None, "pbx.example.com", fill, |i| {
            certificate::server_config(
                provider.clone(),
                Arc::new(DefaultTimeProvider),
                &i.certificate,
                &i.key,
            )
            .ok()
        })
        .unwrap();
        let web = tokio_rustls::TlsAcceptor::from(Arc::new(web));
        let front = TcpListener::bind((LOCAL, 0)).await.unwrap();
        let proxy = front.local_addr().unwrap();
        tokio::spawn(async move {
            while let Ok((tcp, _)) = front.accept().await {
                let web = web.clone();
                tokio::spawn(async move {
                    let mut tls = web.accept(tcp).await.unwrap();
                    let mut back = TcpStream::connect(backend).await.unwrap();
                    let _ = tokio::io::copy_bidirectional(&mut tls, &mut back).await;
                });
            }
        });
        Site {
            proxy,
            server,
            phones,
            tunnels,
        }
    }

    fn enroll(&self, name: &str) -> Credentials {
        let phone = Identity::generate(name).unwrap();
        let entry = (phone.certificate().to_vec(), name.to_owned());
        self.phones.0.lock().unwrap().push(entry);
        Credentials::from_pem(&phone.credentials_pem(&self.server)).unwrap()
    }

    async fn connect(&self, credentials: &Credentials) -> Result<Arc<Tunnel>, String> {
        let url: Url = "https://pbx.example.com/".parse().unwrap();
        client::connect(
            || TcpStream::connect(self.proxy),
            &url,
            web_client(),
            credentials,
            2,
        )
        .await
        .map(Arc::new)
    }
}

fn web_client() -> Arc<ClientConfig> {
    let provider = Arc::new(pq::preferred());
    let time = Arc::new(DefaultTimeProvider);
    Arc::new(opendeskphone_tls::client_config(provider, time, Verify::Any).unwrap())
}

async fn soon<T>(f: impl Future<Output = T>) -> T {
    timeout(Duration::from_secs(10), f).await.expect("in time")
}

#[tokio::test]
async fn sip_and_connections_pass_in_both_directions() {
    let site = Site::new().await;
    let tunnel = site.connect(&site.enroll("alice")).await.unwrap();
    assert_eq!(tunnel.server(), "sip:proxy@127.0.0.1:5060");
    let sip = SocketAddr::new(tunnel.address(), tunnel.sip_port());

    let pbx = UdpSocket::bind((LOCAL, 0)).await.unwrap();
    let large = vec![7; 20_000];
    tunnel
        .send_sip(&large, pbx.local_addr().unwrap())
        .await
        .unwrap();
    let mut buf = vec![0; 65_535];
    let (n, from) = soon(pbx.recv_from(&mut buf)).await.unwrap();
    assert_eq!((&buf[..n], from), (&large[..], sip));
    pbx.send_to(b"answer", sip).await.unwrap();
    let (answer, from) = soon(tunnel.recv_sip()).await.unwrap();
    assert_eq!(
        (&answer[..], from),
        (&b"answer"[..], pbx.local_addr().unwrap())
    );

    let web = TcpListener::bind((LOCAL, 0)).await.unwrap();
    let port = web.local_addr().unwrap().port();
    let mut out = soon(tunnel.connect("localhost", port)).await.unwrap();
    let (mut far, _) = soon(web.accept()).await.unwrap();
    let body = vec![42; 3_000_000];
    let sent = body.clone();
    tokio::spawn(async move {
        far.write_all(&sent).await.unwrap();
    });
    let mut got = Vec::new();
    soon(out.read_to_end(&mut got)).await.unwrap();
    assert!(got == body);
    drop(web);
    assert!(soon(tunnel.connect("127.0.0.1", port)).await.is_err());

    for (port, tls) in [(tunnel.sip_port(), false), (tunnel.sips_port(), true)] {
        let mut dialed = TcpStream::connect((tunnel.address(), port)).await.unwrap();
        let mut incoming = soon(tunnel.accept()).await.unwrap();
        assert_eq!(
            (incoming.tls, incoming.peer),
            (tls, dialed.local_addr().unwrap())
        );
        dialed.write_all(b"ping").await.unwrap();
        let mut ping = [0; 4];
        soon(incoming.io.read_exact(&mut ping)).await.unwrap();
        assert_eq!(&ping, b"ping");
    }

    let found = soon(tunnel.resolve("localhost")).await.unwrap();
    assert!(!found.is_empty() && found.iter().all(IpAddr::is_loopback));
}

#[tokio::test]
async fn media_passes_and_ports_are_lent_again() {
    let site = Site::new().await;
    let tunnel = site.connect(&site.enroll("alice")).await.unwrap();
    // Two ports in a row on each side.
    let pair = || async {
        loop {
            let a = UdpSocket::bind((LOCAL, 0)).await.unwrap();
            let next = a.local_addr().unwrap().port().wrapping_add(1);
            if let Ok(b) = UdpSocket::bind((LOCAL, next)).await {
                return [a, b];
            }
        }
    };
    let (phone, far) = (pair().await, pair().await);
    let media = tunnel.media(phone[0].local_addr().unwrap().port()).unwrap();
    let stand_ins = media.set_peer(far[0].local_addr().unwrap());
    let mut buf = [0; 2048];
    for i in 0..2 {
        phone[i].send_to(b"out", stand_ins[i]).await.unwrap();
        let (n, from) = soon(far[i].recv_from(&mut buf)).await.unwrap();
        assert_eq!(&buf[..n], b"out");
        assert_eq!(from.port(), media.port() + i as u16);
        far[i].send_to(b"in", from).await.unwrap();
        let (n, from) = soon(phone[i].recv_from(&mut buf)).await.unwrap();
        assert_eq!((&buf[..n], from), (&b"in"[..], stand_ins[i]));
    }
    let second = tunnel.media(9).unwrap();
    assert!(tunnel.media(9).is_err());
    drop(second);
    tunnel.media(9).unwrap();
}

#[tokio::test]
async fn only_the_certificates_of_each_other_are_accepted() {
    let site = Site::new().await;
    let stranger = Identity::generate("alice").unwrap();
    let stranger = Credentials::from_pem(&stranger.credentials_pem(&site.server)).unwrap();
    assert!(site.connect(&stranger).await.is_err());

    let phone = Identity::generate("bob").unwrap();
    let entry = (phone.certificate().to_vec(), "bob".to_owned());
    site.phones.0.lock().unwrap().push(entry);
    let other_server = Identity::generate("server").unwrap();
    let misled = Credentials::from_pem(&phone.credentials_pem(&other_server)).unwrap();
    assert!(site.connect(&misled).await.is_err());

    let right = Credentials::from_pem(&phone.credentials_pem(&site.server)).unwrap();
    let first = site.connect(&right).await.unwrap();
    // The same phone's next tunnel ends the first.
    let second = site.connect(&right).await.unwrap();
    soon(first.closed()).await;
    // A certificate that is withdrawn ends the tunnel that uses it.
    assert!(site.tunnels.connected("bob"));
    site.phones.0.lock().unwrap().clear();
    site.tunnels.recheck();
    soon(second.closed()).await;
    assert!(!site.tunnels.connected("bob"));
    assert!(site.connect(&right).await.is_err());
}

#[test]
fn credentials_need_both_certificates_and_the_right_key() {
    let (server, a, b) = (
        Identity::generate("server").unwrap(),
        Identity::generate("a").unwrap(),
        Identity::generate("b").unwrap(),
    );
    let good = a.credentials_pem(&server);
    assert!(Credentials::from_pem(&good).is_ok());
    assert!(Credentials::from_pem(a.to_pem()).is_err());
    assert!(Credentials::from_pem("").is_err());
    let key = "-----BEGIN PRIVATE KEY-----";
    let swapped = format!(
        "{}{}",
        good.split(key).next().unwrap(),
        &b.credentials_pem(&server)[b.to_pem().find(key).unwrap()..]
    );
    assert!(Credentials::from_pem(&swapped).is_err());
    let kept = Identity::from_pem(a.to_pem()).unwrap();
    assert_eq!(kept.certificate(), a.certificate());
}
