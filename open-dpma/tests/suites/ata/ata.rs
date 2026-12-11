//! An ATA for the suite: the DPMA client on its own thread, set up as the
//! ATA sets it up, over the simulator's SIP endpoint ([`Link`]).

use std::net::{Ipv4Addr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use anyhow::{bail, Result};
use bstr::{BString, ByteSlice};
use dpma_proto::client::sip_uri;
use dpma_proto::config::PhoneConfig;
use dpma_proto::headers;
use dpma_tests::harness::Ctx;
use dpma_tests::sim::transport::SipEndpoint;
use dpma_tests::sim::{Logger, Output, Transport};
use dpma_tests::sip::runtime;
use opendeskphone_config::store_records::ServerSource;
use opendeskphone_dpma::{
    self as dpma, ConfigSink, DpmaConfig, Identity, Message, SavedProvisioning,
};
use opendeskphone_ht5xx_image::Model;
use opendeskphone_state::{Command, ProvisionPhase, Provisioning, Store, Topic};
use tokio::sync::mpsc;

/// How long a MESSAGE waits for its final response.
const SEND_TIMEOUT: Duration = Duration::from_secs(2);

fn fill_random(buf: &mut [u8]) {
    rand::fill(buf)
}

/// One identity for every ATA of the run, as minting takes a while.
static IDENTITY: Mutex<Option<Identity>> = Mutex::new(None);

/// The ATA's MESSAGEs, on the simulator's SIP endpoint; records the type
/// of each request it sends.
pub struct Link {
    ep: SipEndpoint,
    from: String,
    contact: String,
    rx: tokio::sync::Mutex<mpsc::UnboundedReceiver<Message>>,
    sent: Mutex<Vec<String>>,
}

impl Link {
    /// The types of the requests sent so far.
    pub fn requests(&self) -> Vec<String> {
        self.sent.lock().unwrap().clone()
    }
}

impl dpma::Transport for Link {
    async fn send(&self, to: &str, message: &Message) -> Result<(), String> {
        let get = |name: &str| {
            message
                .headers
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case(name))
                .map(|(_, v)| v.as_slice())
        };
        if let (Some(t), Some(b"0")) = (get(headers::REQUEST_TYPE), get(headers::MESSAGE_SEQUENCE))
        {
            self.sent
                .lock()
                .unwrap()
                .push(t.to_str_lossy().into_owned());
        }
        let mut h: Vec<(String, BString)> = vec![
            ("Contact".into(), format!("<{}>", self.contact).into()),
            ("Content-Type".into(), "text/plain".into()),
        ];
        h.extend(
            message
                .headers
                .iter()
                .map(|(k, v)| (k.clone(), BString::from(v.as_slice()))),
        );
        let reply = tokio::time::timeout(
            SEND_TIMEOUT,
            self.ep
                .request_async("MESSAGE", to, &h, &message.body, Some(&self.from), None),
        )
        .await;
        match reply.ok().flatten().and_then(|m| m.status()) {
            Some(status) if (200..300).contains(&status) => Ok(()),
            other => Err(format!("the MESSAGE got {other:?}")),
        }
    }

    async fn recv(&self) -> Option<Message> {
        self.rx.lock().await.recv().await
    }
}

/// The ATA's settings store: the provisioning record, which it reports
/// on each configuration it applies.
struct Sink {
    record: Mutex<Option<SavedProvisioning>>,
    applied: mpsc::UnboundedSender<()>,
}

impl ConfigSink for Sink {
    fn provisioning(&self) -> Option<SavedProvisioning> {
        self.record.lock().unwrap().clone()
    }

    fn update_provisioning(&self, f: &mut dyn FnMut(&mut SavedProvisioning)) {
        f(self.record.lock().unwrap().get_or_insert_default());
    }

    fn apply(&self, config: PhoneConfig, md5: Vec<u8>) -> Result<(), String> {
        let mut record = self.record.lock().unwrap();
        let p = record.get_or_insert_default();
        p.config = config.into();
        p.config_md5 = md5;
        let _ = self.applied.send(());
        Ok(())
    }

    fn forget(&self) -> Result<(), String> {
        *self.record.lock().unwrap() = None;
        Ok(())
    }

    fn identity(&self) -> Option<Identity> {
        IDENTITY.lock().unwrap().clone()
    }

    fn update_identity(&self, f: &mut dyn FnMut(&mut Identity)) {
        f(IDENTITY.lock().unwrap().get_or_insert_default());
    }
}

/// The ATA's address, in `network1`'s CIDR, so that the record resolves
/// to that network's entries.
pub const ADDRESS: Ipv4Addr = Ipv4Addr::new(10, 10, 10, 100);

/// An ATA whose client runs until it is dropped.
pub struct Ata {
    pub link: Arc<Link>,
    pub store: Store,
    sink: Arc<Sink>,
    applied: mpsc::UnboundedReceiver<()>,
    stop: Option<tokio::sync::oneshot::Sender<()>>,
    thread: Option<JoinHandle<()>>,
}

impl Ata {
    /// Starts an ATA of `model` with `mac`, DHCP option 66, and the
    /// `saved` provisioning.  MESSAGEs go to the host and port of the
    /// saved server when the web UI set it, else to the instance.
    pub fn start(
        ctx: &Ctx,
        model: &Model,
        mac: [u8; 6],
        option66: Option<String>,
        saved: Option<SavedProvisioning>,
    ) -> Result<Ata> {
        let manual = saved
            .as_ref()
            .filter(|p| p.server_source == ServerSource::SERVER_SOURCE_LOCAL);
        let server: SocketAddr = match manual.and_then(|p| p.server_url.rsplit_once('@')) {
            Some((_, hostport)) => hostport.parse()?,
            None => SocketAddr::from(([127, 0, 0, 1], ctx.inst.sip_port)),
        };
        let mac_hex: String = mac.iter().map(|b| format!("{b:02x}")).collect();
        let (tx, rx) = mpsc::unbounded_channel();
        let log = Logger::new(i32::from(ctx.verbose), &Output::Stdout);
        let ep = SipEndpoint::start(
            server,
            SocketAddr::from(([127, 0, 0, 1], 0)),
            Transport::Udp,
            SEND_TIMEOUT,
            log,
            Box::new(move |m| {
                let _ = tx.send(Message {
                    headers: m
                        .headers
                        .iter()
                        .map(|(k, v)| (k.clone(), v.to_vec()))
                        .collect(),
                    body: m.body.to_vec(),
                });
            }),
        )?;
        let local = ep.local_addr();
        let link = Arc::new(Link {
            ep,
            from: format!("sip:{mac_hex}@{}", local.ip()),
            contact: format!("sip:{mac_hex}@{local}"),
            rx: tokio::sync::Mutex::new(rx),
            sent: Mutex::default(),
        });
        let (applied_tx, applied) = mpsc::unbounded_channel();
        let sink = Arc::new(Sink {
            record: Mutex::new(saved),
            applied: applied_tx,
        });
        let store = Store::new(model.name.parse()?);
        let mut cfg = DpmaConfig::new(mac_hex, format!("Digium {} 0.1.0", model.name));
        cfg.match_by_mac = true;
        // An NVRAM sector, less the map's headers.
        cfg.max_record = Some(8 * 1024 - 256);
        cfg.fill_random = Some(fill_random);
        let (handle, client) = dpma::new(store.clone(), cfg, sink.clone());
        handle.network(true, option66.as_deref().map(sip_uri), Vec::new());
        let (stop, stopped) = tokio::sync::oneshot::channel();
        let thread = {
            let (link, store) = (link.clone(), store.clone());
            std::thread::spawn(move || {
                let _handle = handle;
                runtime().block_on(async {
                    embassy_futures::select::select3(
                        client.run(&*link, &|f| f()),
                        pick_server(&store),
                        stopped,
                    )
                    .await;
                });
            })
        };
        Ok(Ata {
            link,
            store,
            sink,
            applied,
            stop: Some(stop),
            thread: Some(thread),
        })
    }

    /// The provisioning status once `f` takes it, within `timeout`.
    pub fn until<T>(
        &self,
        timeout: Duration,
        mut f: impl FnMut(&Provisioning) -> Option<T>,
    ) -> Option<T> {
        let sub = self.store.subscribe(Topic::Provisioning);
        runtime().block_on(async {
            tokio::time::timeout(timeout, async {
                loop {
                    if let Some(x) = f(&self.store.get::<Provisioning>()) {
                        return x;
                    }
                    sub.changed().await;
                }
            })
            .await
            .ok()
        })
    }

    /// The provisioning record once the ATA is provisioned, within 30 s.
    pub fn provisioned(&self) -> Result<SavedProvisioning> {
        let done = self.until(Duration::from_secs(30), |p| {
            (p.phase == ProvisionPhase::Provisioned).then_some(())
        });
        match (done, self.sink.provisioning()) {
            (Some(()), Some(p)) => Ok(p),
            _ => bail!(
                "the ATA was not provisioned: {:?}",
                self.store.get::<Provisioning>().phase
            ),
        }
    }

    /// The record after the next configuration the ATA applies, within
    /// 30 s.
    pub fn applied(&mut self) -> Result<SavedProvisioning> {
        let got = runtime().block_on(async {
            tokio::time::timeout(Duration::from_secs(30), self.applied.recv()).await
        });
        if !matches!(got, Ok(Some(()))) {
            bail!("the ATA applied no configuration");
        }
        self.provisioned()
    }

    /// Chooses a user from the web UI; `Err` is what the server said
    /// against the user and PIN.
    pub fn select_user(&self, id: &str, pin: &str) -> Result<Result<(), String>> {
        let sub = self.store.subscribe(Topic::Provisioning);
        runtime().block_on(async {
            self.store
                .send(Command::SelectUser {
                    id: id.into(),
                    pin: pin.into(),
                })
                .await?;
            tokio::time::timeout(Duration::from_secs(30), async {
                loop {
                    if let Some(r) = self.store.get::<Provisioning>().selection.clone() {
                        return r;
                    }
                    sub.changed().await;
                }
            })
            .await
            .map_err(|_| anyhow::anyhow!("the selection did not end"))
        })
    }
}

/// Picks the first server discovery found when the client waits for one,
/// as the ATA does: it has no menu of servers.
async fn pick_server(store: &Store) {
    let sub = store.subscribe(Topic::Provisioning);
    loop {
        let p = store.get::<Provisioning>();
        if p.phase == ProvisionPhase::AwaitingServer {
            if let Some(s) = p.discovered.first() {
                store.post(Command::StartProvisioning {
                    server: Some(s.address.clone()),
                });
            }
        }
        sub.changed().await;
    }
}

impl Drop for Ata {
    fn drop(&mut self) {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}
