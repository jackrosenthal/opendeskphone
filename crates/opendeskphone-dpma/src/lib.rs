//! Open Desk Phone DPMA client: the provisioning state machine and the
//! application-request transport, on `dpma-proto`.
//!
//! The stock firmware ran this as the `bootconfig` JavaScript app plus
//! native code in `core`; here it is one future, [`Client::run`], over a
//! [`Transport`] for the MESSAGEs.  With the default `std` feature,
//! [`start`] runs it on a thread of its own:
//!
//! ```ignore
//! let transport = opendeskphone_dpma::sip::transport(sip_handle.message_link(), &mac);
//! let dpma = opendeskphone_dpma::start(store.clone(), cfg, transport, sink, net, installer);
//! dpma.network(true, option_66, mdns_servers); // from opendeskphone-net
//! let reply = dpma.app_request("dasp://pbx/json", Some("100:1234"), doc).await?;
//! ```
//!
//! Without `std` the crate is `no_std` with `alloc`, and the firmware runs
//! [`Client::run`] itself.  The application requests need `std`.
//! Provisioned firmware ([`firmware`]) and the files a configuration names
//! ([`resources`]) are fetched over the device's network ([`fetch`]).
//!
//! It owns the `Provisioning` state, handles
//! [`opendeskphone_state::Domain::Provisioning`] commands, emits `Event::Push`
//! for server events, and heartbeats as
//! [`opendeskphone_state::Subsystem::Dpma`].

#![cfg_attr(not(feature = "std"), no_std)]
// The client runs on one task: its futures need no `Send`.
#![allow(async_fn_in_trait)]

extern crate alloc;

pub mod discovery;
pub mod fetch;
pub mod firmware;
#[cfg(feature = "update")]
pub mod install;
mod link;
mod machine;
pub mod resources;
#[cfg(feature = "sip")]
pub mod sip;

#[cfg(feature = "std")]
pub use dpma_proto::appdata;
pub use dpma_proto::message::Message;
#[cfg(feature = "std")]
pub use link::AppResponse;
pub use link::DpmaError;
pub use opendeskphone_config::nvstore::{Identity, Provisioning as SavedProvisioning};

use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, Ordering};
use core::time::Duration;
use dpma_proto::config::{Firmware, PhoneConfig};
use opendeskphone_state::{DiscoveredServer, Queue, Store};

/// Carries DPMA MESSAGEs.  `opendeskphone-sip` implements this through
/// [`sip::transport`].
pub trait Transport {
    /// Sends one MESSAGE to the server (a SIP URI); `Ok` once the server
    /// accepted it at the SIP level.
    async fn send(&self, server_uri: &str, message: &Message) -> Result<(), String>;
    /// The next DPMA MESSAGE that arrives; `None` once the transport is
    /// gone, which ends [`Client::run`].
    async fn recv(&self) -> Option<Message>;
}

impl<T: Transport + ?Sized> Transport for Arc<T> {
    async fn send(&self, server_uri: &str, message: &Message) -> Result<(), String> {
        T::send(self, server_uri, message).await
    }

    async fn recv(&self) -> Option<Message> {
        T::recv(self).await
    }
}

/// Where the client keeps what it learns, and how the configuration it
/// fetches takes effect.  The integrator implements it over
/// `opendeskphone-config`'s store.
pub trait ConfigSink {
    /// The provisioning record, if the device has one.
    fn provisioning(&self) -> Option<SavedProvisioning>;
    /// Changes the provisioning record, creating it.
    fn update_provisioning(&self, f: &mut dyn FnMut(&mut SavedProvisioning));
    /// A configuration was downloaded: keep it in the provisioning record
    /// with the digest it was served with, and apply it.
    fn apply(&self, config: PhoneConfig, md5: Vec<u8>) -> Result<(), String>;
    /// The firmware entries of the configuration in effect.
    fn firmwares(&self) -> Vec<Firmware> {
        Vec::new()
    }
    /// Whether provisioned firmware is ignored with the configuration in
    /// effect: the setting can come with the very configuration that
    /// offers the firmware.  `None` leaves it to
    /// [`DpmaHandle::set_ignore_provisioned_firmware`].
    fn ignore_provisioned_firmware(&self) -> Option<bool> {
        None
    }
    /// The files the configuration in effect names that the device has a
    /// use for.
    fn wanted_resources(&self) -> resources::Wanted {
        resources::Wanted::default()
    }
    /// Where those files are kept.  `None`, as on a device without file
    /// storage: resources are not fetched.
    fn files(&self) -> Option<Arc<dyn resources::Files>> {
        None
    }
    /// A resource pass changed files on disk (contact lists, ringtones):
    /// whoever reads them should read them again.
    fn resources_changed(&self) {}
    /// Provisioning was forgotten: remove the provisioning record.
    fn forget(&self) -> Result<(), String>;
    /// The device's keys.
    fn identity(&self) -> Option<Identity>;
    /// Changes the device's keys, creating the record.
    fn update_identity(&self, f: &mut dyn FnMut(&mut Identity));
}

#[derive(Clone, Debug)]
pub struct DpmaConfig {
    /// The device's MAC address: twelve lowercase hex digits.
    pub mac: String,
    /// `Digium <model> <version>`; the server reads the model from it.
    pub user_agent: String,
    /// Leave the firmware the server provisions alone: nothing is
    /// installed.
    /// For development.  Off by default: a provisioned phone runs the
    /// firmware its server names.  This is the value at start; afterward
    /// the client follows [`DpmaHandle::set_ignore_provisioned_firmware`]
    /// and [`ConfigSink::ignore_provisioned_firmware`].
    pub ignore_provisioned_firmware: bool,
    /// Send the MAC in the firmware download's User-Agent (stock
    /// `send_mac_with_useragent`).
    pub mac_in_user_agent: bool,
    /// How long to wait for an application-level reply.
    pub timeout: Duration,
    /// Body bytes per MESSAGE.  UDP needs the whole MESSAGE under the MTU.
    pub chunk_len: usize,
    /// Seconds between liveness pings while attached (0: none).
    pub ping_secs: u64,
    /// Seconds before retrying after a failure.
    pub retry_secs: u64,
    /// With no user chosen and a server that asks no PIN, ask for a token
    /// without a user, so that the server can match its phone section by
    /// the MAC.  A server that matches none leaves the device waiting for
    /// a user, and is asked again after [`retry_secs`](Self::retry_secs).
    pub match_by_mac: bool,
    /// The largest provisioning record, encoded, that the device keeps: a
    /// larger configuration is refused.
    pub max_record: Option<usize>,
    /// The random source for the protocol's keys and the identity; it
    /// must be cryptographically secure.  `None`: the operating system's,
    /// which needs `std`.
    pub fill_random: Option<fn(&mut [u8])>,
    /// The device shows the user discovery's servers to choose from (on
    /// by default).  Without a server menu, the client uses the first of
    /// [`discovery::candidates`] itself.
    pub server_menu: bool,
}

impl DpmaConfig {
    pub fn new(mac: impl Into<String>, user_agent: impl Into<String>) -> Self {
        DpmaConfig {
            mac: mac.into().to_ascii_lowercase().replace([':', '-'], ""),
            user_agent: user_agent.into(),
            ignore_provisioned_firmware: false,
            mac_in_user_agent: false,
            timeout: Duration::from_secs(15),
            chunk_len: 600,
            ping_secs: 300,
            retry_secs: 30,
            match_by_mac: false,
            max_record: None,
            fill_random: None,
            server_menu: true,
        }
    }
}

/// What the firmware check needs that is set after [`new`].
#[derive(Default)]
pub(crate) struct FirmwareCtl {
    pub ignore: AtomicBool,
}

pub(crate) enum Input {
    Network {
        up: bool,
        option66: Option<String>,
        mdns: Vec<DiscoveredServer>,
    },
}

/// What the handles and the client share.
pub(crate) struct Shared {
    pub link: link::Link,
    pub input: Arc<Queue<Input>>,
    pub firmware: FirmwareCtl,
}

/// Ends the client's input when the last handle goes.
struct Owner(Arc<Shared>);

impl Drop for Owner {
    fn drop(&mut self) {
        self.0.input.close();
    }
}

/// The running client.  Cheap to clone.
#[derive(Clone)]
pub struct DpmaHandle {
    owner: Arc<Owner>,
}

impl DpmaHandle {
    fn shared(&self) -> &Shared {
        &self.owner.0
    }

    /// Network state and discovery results, as obtained: DHCP option 66
    /// and the servers [`discovery::announced`] over mDNS.  Provisioning
    /// starts when the network first comes up.
    pub fn network(&self, up: bool, option66: Option<String>, mdns: Vec<DiscoveredServer>) {
        let _ = self
            .shared()
            .input
            .push(Input::Network { up, option66, mdns });
    }

    /// A request on behalf of an app, by URL: `file://NAME` is a
    /// FileRequest, `dasp://...` an AsteriskRequest, anything else an
    /// HTTPRequest through the server.  `credentials` is `user:secret`
    /// for the app account.
    #[cfg(feature = "std")]
    pub async fn app_request(
        &self,
        url: &str,
        credentials: Option<&str>,
        document: &[u8],
    ) -> Result<AppResponse, DpmaError> {
        if let Some(name) = url.strip_prefix("file://") {
            return self.file(name).await.map(|body| AppResponse {
                status: 200,
                headers: Vec::new(),
                body,
            });
        }
        let kind = if url.starts_with("dasp://") {
            dpma_proto::types::ASTERISK_REQUEST
        } else {
            dpma_proto::types::HTTP_REQUEST
        };
        self.shared().link.app(kind, credentials, document).await
    }

    /// One operation on the server's app data: the store of keys and
    /// values that the phones' apps share through the server
    /// (`dpma_proto::appdata`).  The server takes the user, and the tenant,
    /// from the phone's configuration token.  A server without app data
    /// (the official DPMA) does not answer: [`DpmaError::Timeout`].
    #[cfg(feature = "std")]
    pub async fn app_data(&self, op: &appdata::Op) -> Result<appdata::Response, DpmaError> {
        self.shared().link.app_data(op).await
    }

    /// A resource by name (`FileRequest` for `file://NAME`).
    #[cfg(feature = "std")]
    pub async fn file(&self, name: &str) -> Result<Vec<u8>, DpmaError> {
        self.shared().link.file(name).await
    }

    /// Turns "ignore firmware provisioned by the server" on or off: the
    /// integrator calls this whenever the setting in effect changes.  A
    /// firmware check that has not started yet sees the new value.
    pub fn set_ignore_provisioned_firmware(&self, ignore: bool) {
        self.shared()
            .firmware
            .ignore
            .store(ignore, Ordering::SeqCst);
    }

    /// Whether a session is up.
    pub fn attached(&self) -> bool {
        self.shared().link.has_session()
    }
}

/// The client, to be run with [`Client::run`].  It downloads over `N`
/// and installs provisioned firmware with `I`; without them it downloads
/// nothing and only reports provisioned firmware.
pub struct Client<S: ConfigSink + ?Sized, N = fetch::NoNet, I = firmware::NoInstaller> {
    store: Store,
    cfg: DpmaConfig,
    sink: Arc<S>,
    shared: Arc<Shared>,
    commands: opendeskphone_state::CommandReceiver,
    net: N,
    installer: Option<I>,
}

/// Makes the client and its handle.  The client takes
/// [`opendeskphone_state::Domain::Provisioning`] commands from now on, and
/// acts on them once it runs.
pub fn new<S: ConfigSink + ?Sized>(
    store: Store,
    cfg: DpmaConfig,
    sink: Arc<S>,
) -> (DpmaHandle, Client<S>) {
    if let Some(fill) = cfg.fill_random {
        dpma_proto::crypto::set_random_source(fill);
    }
    let firmware = FirmwareCtl::default();
    firmware
        .ignore
        .store(cfg.ignore_provisioned_firmware, Ordering::SeqCst);
    let shared = Arc::new(Shared {
        link: link::Link::new(cfg.clone()),
        input: Queue::new(64),
        firmware,
    });
    let commands = store.handle(opendeskphone_state::Domain::Provisioning);
    let handle = DpmaHandle {
        owner: Arc::new(Owner(shared.clone())),
    };
    let client = Client {
        store,
        cfg,
        sink,
        shared,
        commands,
        net: fetch::NoNet,
        installer: None,
    };
    (handle, client)
}

impl<S: ConfigSink + ?Sized, N, I> Client<S, N, I> {
    /// Downloads the files a configuration names, and provisioned
    /// firmware, over `net`.
    pub fn with_net<N2: fetch::Connect>(self, net: N2) -> Client<S, N2, I> {
        let Client {
            store,
            cfg,
            sink,
            shared,
            commands,
            installer,
            ..
        } = self;
        Client {
            store,
            cfg,
            sink,
            shared,
            commands,
            net,
            installer,
        }
    }

    /// Installs provisioned firmware with `installer`.
    pub fn with_installer<I2: firmware::FirmwareInstaller>(
        self,
        installer: I2,
    ) -> Client<S, N, I2> {
        let Client {
            store,
            cfg,
            sink,
            shared,
            commands,
            net,
            ..
        } = self;
        Client {
            store,
            cfg,
            sink,
            shared,
            commands,
            net,
            installer: Some(installer),
        }
    }
}

impl<S, N, I> Client<S, N, I>
where
    S: ConfigSink + ?Sized,
    N: fetch::Connect,
    I: firmware::FirmwareInstaller,
{
    /// Provisions, then stays attached, until the transport or every
    /// handle is gone.  `blocking` runs work that takes seconds on a small
    /// CPU (minting the identity), e.g., with the watchdog held off.
    pub async fn run<T: Transport>(self, transport: &T, blocking: &dyn Fn(&mut dyn FnMut())) {
        use embassy_futures::select::select3;
        let Client {
            store,
            cfg,
            sink,
            shared,
            commands,
            net,
            installer,
        } = self;
        let link = &shared.link;
        let jobs = machine::Jobs::default();
        let machine = machine::Machine::new(store, cfg, &shared, sink, blocking, &jobs);
        select3(
            link::pump(link, transport),
            link::sender(link, transport),
            machine.run(commands, &net, installer.as_ref()),
        )
        .await;
    }
}

/// Starts the client on a thread of its own.  `transport` carries every
/// DPMA MESSAGE; downloads go over `net`, and provisioned firmware is
/// installed with `installer` when there is one.
#[cfg(feature = "std")]
pub fn start<T, S, N, I>(
    store: Store,
    cfg: DpmaConfig,
    transport: T,
    sink: Arc<S>,
    net: N,
    installer: Option<I>,
) -> DpmaHandle
where
    T: Transport + Send + 'static,
    S: ConfigSink + Send + Sync + ?Sized + 'static,
    N: fetch::Connect + Send + 'static,
    I: firmware::FirmwareInstaller + Send + 'static,
{
    let (handle, client) = new(store, cfg, sink);
    let client = Client {
        store: client.store,
        cfg: client.cfg,
        sink: client.sink,
        shared: client.shared,
        commands: client.commands,
        net,
        installer,
    };
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("a runtime for the DPMA client");
    std::thread::Builder::new()
        .name("dpma".into())
        .spawn(move || runtime.block_on(client.run(&transport, &|f| f())))
        .expect("a thread for the DPMA client");
    handle
}
