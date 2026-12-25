//! The desk phone's SIP service on tokio.

use super::config::SipConfig;
use super::media::{MediaControl, MediaEvent};
use super::{Phone, PhoneUa, Timer};
use crate::transport::tokio::{SystemResolver, Tokio, mark};
use crate::{IncomingMessage, MessageLink, OutMessage, Resolver};
use alloc::boxed::Box;
use alloc::format;
use alloc::string::{String, ToString};
use embassy_futures::select::{Either, Either4, select, select4};
use opendeskphone_state::{Domain, Store};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::Arc;
use tokio::sync::{Mutex, mpsc, oneshot, watch};

/// What a [`SipHandle`] asks of the service.
enum Request {
    Reconfigure(Box<SipConfig>),
    Media(MediaEvent),
    SendMessage {
        msg: OutMessage,
        reply: oneshot::Sender<Result<u16, String>>,
    },
    Subscribe(mpsc::UnboundedSender<IncomingMessage>),
    Command(opendeskphone_state::Envelope),
    Shutdown(oneshot::Sender<()>),
}

/// The running service.  Cheap to clone.
#[derive(Clone)]
pub struct SipHandle {
    tx: mpsc::UnboundedSender<Request>,
    local_port: u16,
    address: Arc<watch::Sender<SocketAddr>>,
}

impl SipHandle {
    /// The signaling port in use.
    pub fn local_port(&self) -> u16 {
        self.local_port
    }

    /// Applies a new configuration (accounts, codecs, BLF list, address).
    /// Accounts that did not change keep their registrations, unless the
    /// address changed.
    pub fn reconfigure(&self, cfg: SipConfig) {
        let address = signaling_address(&cfg, self.local_port);
        let _ = self.tx.send(Request::Reconfigure(Box::new(cfg)));
        self.address.send_replace(address);
    }

    /// The address, for SIP over UDP, of the configuration last given to the
    /// service.  A
    /// MESSAGE sent once a new address shows here goes out from it.
    pub fn address(&self) -> watch::Receiver<SocketAddr> {
        self.address.subscribe()
    }

    /// Feeds a report from the media engine.
    pub fn media_event(&self, ev: MediaEvent) {
        let _ = self.tx.send(Request::Media(ev));
    }

    /// Sends an out-of-dialog MESSAGE and waits for its final status code.
    pub async fn send_message(&self, msg: OutMessage) -> Result<u16, String> {
        let (reply, rx) = oneshot::channel();
        self.tx
            .send(Request::SendMessage { msg, reply })
            .map_err(|_| "the SIP service has stopped".to_string())?;
        rx.await
            .map_err(|_| "the MESSAGE could not be sent".to_string())?
    }

    /// Incoming application MESSAGEs (those with `X-Digium-AppServer-*` or
    /// `X-Event-Name` headers).  Every subscriber gets every message.
    pub fn messages(&self) -> mpsc::UnboundedReceiver<IncomingMessage> {
        let (tx, rx) = mpsc::unbounded_channel();
        let _ = self.tx.send(Request::Subscribe(tx));
        rx
    }

    /// Sends MESSAGEs and receives the application ones, as one
    /// subscriber of [`SipHandle::messages`].
    pub fn message_link(&self) -> SipMessages {
        SipMessages {
            handle: self.clone(),
            inbox: Mutex::new(self.messages()),
        }
    }

    /// Ends calls, un-registers, and stops.
    pub async fn shutdown(&self) {
        let (tx, rx) = oneshot::channel();
        if self.tx.send(Request::Shutdown(tx)).is_ok() {
            let _ = rx.await;
        }
    }
}

/// See [`SipHandle::message_link`].
pub struct SipMessages {
    handle: SipHandle,
    inbox: Mutex<mpsc::UnboundedReceiver<IncomingMessage>>,
}

impl MessageLink for SipMessages {
    async fn send(&self, msg: OutMessage) -> Result<u16, String> {
        self.handle.send_message(msg).await
    }

    async fn recv(&self) -> Option<IncomingMessage> {
        self.inbox.lock().await.recv().await
    }
}

fn signaling_address(cfg: &SipConfig, bound: u16) -> SocketAddr {
    SocketAddr::new(cfg.local_ip, cfg.lent_ports.map_or(bound, |l| l.sip))
}

/// Starts the SIP service on the current tokio runtime.
pub async fn start(
    store: Store,
    cfg: SipConfig,
    media: Arc<dyn MediaControl>,
    resolver: Option<Arc<dyn Resolver>>,
) -> Result<SipHandle, String> {
    #[cfg(feature = "tls")]
    crate::transport::tls::install(cfg.tls.clone());

    let resolver = resolver.unwrap_or_else(|| Arc::new(SystemResolver));
    let any: IpAddr = match cfg.local_ip {
        IpAddr::V4(_) => Ipv4Addr::UNSPECIFIED.into(),
        IpAddr::V6(_) => Ipv6Addr::UNSPECIFIED.into(),
    };
    // Loopback configurations (tests, the simulator) bind loopback so two
    // instances on one machine stay apart.
    let bind_ip = if cfg.local_ip.is_loopback() {
        cfg.local_ip
    } else {
        any
    };
    // The socket is made here, not by the stack, so it can be marked.
    let socket = tokio::net::UdpSocket::bind(SocketAddr::new(bind_ip, cfg.local_port))
        .await
        .map_err(|e| format!("cannot bind the SIP port {}: {e}", cfg.local_port))?;
    mark(&socket);
    let socket = Arc::new(socket);
    let local_port = socket
        .local_addr()
        .map(|a| a.port())
        .unwrap_or(cfg.local_port);
    let transports = Arc::new(Tokio {
        udp: socket,
        udp_on: Arc::new(true.into()),
    });
    let external = signaling_address(&cfg, local_port);
    let udp = transports
        .udp_transport(external.ip(), external.port())
        .await?;
    let ua = PhoneUa::new(cfg.ua_config(), local_port, transports, resolver);
    let inner = ua.endpoint().inner.clone();
    inner.transport_layer.add_transport(udp.into());
    tokio::spawn(async move {
        let _ = inner.serve().await;
    });

    let (tx, mut rx) = mpsc::unbounded_channel::<Request>();
    let (timer_tx, mut timers) = mpsc::unbounded_channel::<Timer>();
    {
        let commands = store.handle(Domain::Calls);
        let tx = tx.clone();
        tokio::spawn(async move {
            while let Some(env) = commands.next().await {
                if tx.send(Request::Command(env)).is_err() {
                    break;
                }
            }
        });
    }
    let address = Arc::new(watch::Sender::new(external));
    // The user agent's jobs are all polled from this one task, so tokio's
    // per-task budget would starve the later ones and spin the task.
    tokio::spawn(tokio::task::unconstrained(async move {
        let ua = ua;
        let mut phone = Phone::new(&ua, store, cfg, media, timer_tx);
        phone.configured();
        phone.heartbeat();
        let serve = async {
            loop {
                let next = select4(ua.next_event(), ua.next_message(), timers.recv(), rx.recv());
                match next.await {
                    Either4::First(ev) => phone.on_event(ev),
                    Either4::Second(m) => phone.on_message(m),
                    Either4::Third(t) => phone.on_timer(t.expect("the phone holds a sender")),
                    Either4::Fourth(Some(r)) => match r {
                        Request::Reconfigure(cfg) => phone.reconfigure(*cfg).await,
                        Request::Media(m) => phone.on_media(m),
                        Request::SendMessage { msg, reply } => ua.send_message(msg, move |r| {
                            let _ = reply.send(r);
                        }),
                        Request::Subscribe(tx) => phone.subscribe(tx),
                        Request::Command(env) => phone.on_command(env),
                        Request::Shutdown(done) => {
                            phone.shutdown().await;
                            return Some(done);
                        }
                    },
                    Either4::Fourth(None) => return None,
                }
            }
        };
        let Either::Second(done) = select(ua.run(), serve).await;
        ua.endpoint().shutdown();
        if let Some(done) = done {
            let _ = done.send(());
        }
    }));
    Ok(SipHandle {
        tx,
        local_port,
        address,
    })
}
