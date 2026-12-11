//! odp-smol's IPv4 network stack: smoltcp over any `smoltcp::phy::Device`,
//! with DHCP (options 42 and 66), static addressing, DNS, mDNS-SD browsing,
//! SNTP wall time, TLS configurations, and the firmware's random number
//! generator.
//!
//! [`Stack::run`] drives everything and must be polled for sockets to make
//! progress.  The [`Net`] implementation is on `&'static Stack<D>`.

#![no_std]

extern crate alloc;

pub mod clock;
pub mod mdns;
pub mod rng;
mod sntp;
mod socket;
#[cfg(feature = "tls")]
pub mod tls;

use alloc::boxed::Box;
use alloc::vec;
use alloc::vec::Vec;
use core::cell::RefCell;
use core::future::poll_fn;
use core::net::{Ipv4Addr, SocketAddrV4};
use core::task::Poll;

use embassy_futures::select::{select, select3};
use embassy_sync::blocking_mutex::raw::NoopRawMutex;
use embassy_sync::mutex::Mutex;
use embassy_sync::signal::Signal;
use embassy_sync::waitqueue::MultiWakerRegistration;
use embassy_time::{Duration, Instant, Timer};
use opendeskphone_platform::{Net, NetConfig, NetError, Service};
use smoltcp::iface::{Config, Interface, SocketHandle, SocketSet};
use smoltcp::phy::Device;
use smoltcp::socket::{Socket, dhcpv4, dns, tcp, udp};
use smoltcp::wire::{EthernetAddress, HardwareAddress, IpAddress, IpCidr, IpEndpoint};

pub use clock::{set_unix_time, unix_micros, unix_time};
pub use sntp::Sntp;
pub use socket::{TcpSocket, UdpSocket};

const DHCP_REQUESTED: &[u8] = &[
    1,  // subnet mask
    3,  // router
    6,  // DNS servers
    42, // NTP servers
    66, // TFTP server name
];
const DHCP_OPT_NTP: u8 = 42;
const DHCP_OPT_TFTP_SERVER_NAME: u8 = 66;
const DNS_QUERY_SLOTS: usize = 4;
const EPHEMERAL_PORTS: core::ops::RangeInclusive<u16> = 49152..=65535;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
/// How long a closed TCP socket may linger for its FIN exchange.
const CLOSE_LINGER: Duration = Duration::from_secs(10);

/// One network interface and its sockets.
pub struct Stack<D> {
    core: Core,
    device: RefCell<D>,
}

pub(crate) struct Core {
    pub(crate) inner: RefCell<Inner>,
    poll_needed: Signal<NoopRawMutex, ()>,
    config_waiters: RefCell<MultiWakerRegistration<8>>,
    browse_lock: Mutex<NoopRawMutex, ()>,
    sntp: RefCell<Option<Sntp>>,
    sntp_changed: Signal<NoopRawMutex, ()>,
}

pub(crate) struct Inner {
    pub(crate) iface: Interface,
    pub(crate) sockets: SocketSet<'static>,
    dhcp: Option<SocketHandle>,
    /// The DHCP socket while static addressing is in force; it keeps the
    /// receive buffer that holds the last reply.
    parked_dhcp: Option<dhcpv4::Socket<'static>>,
    dns: SocketHandle,
    config: Option<NetConfig>,
    generation: u32,
    link_up: bool,
    next_port: u16,
    closing: Vec<(SocketHandle, Instant)>,
}

impl<D: Device> Stack<D> {
    /// Uses DHCP unless `static_ipv4` is given.  `seed` randomizes TCP
    /// sequence numbers and ports; it need not be secret.
    pub fn new(mut device: D, mac: [u8; 6], seed: u64, static_ipv4: Option<NetConfig>) -> Self {
        let mut config = Config::new(HardwareAddress::Ethernet(EthernetAddress(mac)));
        config.random_seed = seed;
        let iface = Interface::new(config, &mut device, smol_now());
        let mut sockets = SocketSet::new(Vec::new());

        let mut dhcp = dhcpv4::Socket::new();
        dhcp.set_parameter_request_list(DHCP_REQUESTED);
        dhcp.set_receive_packet_buffer(Box::leak(vec![0; 1500].into_boxed_slice()));
        let queries: Vec<Option<dns::DnsQuery>> = (0..DNS_QUERY_SLOTS).map(|_| None).collect();
        let dns = sockets.add(dns::Socket::new(&[], queries));

        let mut inner = Inner {
            iface,
            sockets,
            dhcp: None,
            parked_dhcp: Some(dhcp),
            dns,
            config: None,
            generation: 0,
            link_up: true,
            next_port: *EPHEMERAL_PORTS.start() + (seed % 16384) as u16,
            closing: Vec::new(),
        };
        inner.set_static(static_ipv4);
        Stack {
            core: Core {
                inner: RefCell::new(inner),
                poll_needed: Signal::new(),
                config_waiters: RefCell::new(MultiWakerRegistration::new()),
                browse_lock: Mutex::new(()),
                sntp: RefCell::new(None),
                sntp_changed: Signal::new(),
            },
            device: RefCell::new(device),
        }
    }

    /// Polls the interface, runs DHCP and SNTP; never returns.  `wake`
    /// resolves when the device has work (an interrupt).
    pub async fn run(&'static self, wake: impl AsyncFn()) -> ! {
        let net = async {
            loop {
                match self.poll() {
                    Some(delay) => {
                        select3(wake(), Timer::after(delay), self.core.poll_needed.wait()).await;
                    }
                    None => {
                        select(wake(), self.core.poll_needed.wait()).await;
                    }
                }
            }
        };
        select(net, sntp::run(&self.core)).await;
        unreachable!()
    }

    fn poll(&self) -> Option<Duration> {
        let now = smol_now();
        let mut inner = self.core.inner.borrow_mut();
        let inner = &mut *inner;
        inner
            .iface
            .poll(now, &mut *self.device.borrow_mut(), &mut inner.sockets);

        if let Some(handle) = inner.dhcp {
            let event = match inner.sockets.get_mut::<dhcpv4::Socket>(handle).poll() {
                Some(dhcpv4::Event::Configured(c)) => Some(Some(dhcp_config(&c))),
                Some(dhcpv4::Event::Deconfigured) => Some(None),
                None => None,
            };
            if let Some(config) = event {
                log::info!("net: DHCP {config:?}");
                inner.apply(config);
                self.core.config_waiters.borrow_mut().wake();
            }
        }

        let deadline = Instant::now();
        inner.closing.retain(|&(handle, until)| {
            let state = inner.sockets.get::<tcp::Socket>(handle).state();
            let done =
                matches!(state, tcp::State::Closed | tcp::State::TimeWait) || until <= deadline;
            if done {
                inner.sockets.remove(handle);
            }
            !done
        });

        let delay = inner
            .iface
            .poll_delay(now, &inner.sockets)
            .map(|d| Duration::from_micros(d.total_micros()));
        if inner.closing.is_empty() {
            delay
        } else {
            Some(delay.map_or(Duration::from_secs(1), |d| d.min(Duration::from_secs(1))))
        }
    }

    /// Records the link state; a link that comes back restarts DHCP.  The
    /// stack assumes the link is up until told otherwise.
    pub fn set_link_up(&self, up: bool) {
        let mut inner = self.core.inner.borrow_mut();
        if up
            && !inner.link_up
            && let Some(handle) = inner.dhcp
        {
            inner.sockets.get_mut::<dhcpv4::Socket>(handle).reset();
        }
        inner.link_up = up;
        drop(inner);
        self.core.wake_poll();
    }

    /// Switches to static addressing, or back to DHCP with `None`.
    pub fn set_static(&self, config: Option<NetConfig>) {
        self.core.inner.borrow_mut().set_static(config);
        self.core.config_waiters.borrow_mut().wake();
        self.core.wake_poll();
    }

    /// Sets the wall clock over SNTP as `sntp` says, or stops with `None`,
    /// as at start.
    pub fn set_sntp(&self, sntp: Option<Sntp>) {
        *self.core.sntp.borrow_mut() = sntp;
        self.core.sntp_changed.signal(());
    }

    /// The current configuration, if any.
    pub fn config_now(&self) -> Option<NetConfig> {
        self.core.inner.borrow().config.clone()
    }

    /// Waits for a configuration other than the one numbered `*seen`, then
    /// stores its number in `*seen`.  Start with 0.
    pub async fn config_changed(&self, seen: &mut u32) -> NetConfig {
        self.core.config_changed(seen).await
    }

    /// Joins an IPv4 multicast group, e.g., for a multicast RTP stream.
    pub fn join_multicast(&self, group: Ipv4Addr) -> Result<(), NetError> {
        self.core.join_multicast(group)
    }

    pub fn leave_multicast(&self, group: Ipv4Addr) -> Result<(), NetError> {
        self.core.leave_multicast(group)
    }
}

impl<D: Device + 'static> Net for &'static Stack<D> {
    type Udp = UdpSocket;
    type Tcp = TcpSocket;

    async fn config(&self) -> NetConfig {
        let mut seen = 0;
        self.core.config_changed(&mut seen).await
    }

    fn link_up(&self) -> bool {
        self.core.inner.borrow().link_up
    }

    fn udp_bind(&self, port: u16) -> Result<UdpSocket, NetError> {
        UdpSocket::bind(&self.core, port)
    }

    async fn tcp_connect(&self, to: SocketAddrV4) -> Result<TcpSocket, NetError> {
        TcpSocket::connect(&self.core, to).await
    }

    async fn tcp_accept(&self, port: u16) -> Result<TcpSocket, NetError> {
        TcpSocket::accept(&self.core, port).await
    }

    async fn resolve(&self, name: &str) -> Result<Ipv4Addr, NetError> {
        self.core.resolve(name).await
    }

    async fn browse(&self, service: &str, timeout: Duration) -> heapless::Vec<Service, 4> {
        mdns::browse(&self.core, service, timeout).await
    }

    fn unix_time(&self) -> Option<u64> {
        clock::unix_time()
    }
}

impl Core {
    pub(crate) fn wake_poll(&self) {
        self.poll_needed.signal(());
    }

    pub(crate) async fn config_changed(&self, seen: &mut u32) -> NetConfig {
        poll_fn(|cx| {
            let inner = self.inner.borrow();
            match &inner.config {
                Some(config) if inner.generation != *seen => {
                    *seen = inner.generation;
                    Poll::Ready(config.clone())
                }
                _ => {
                    self.config_waiters.borrow_mut().register(cx.waker());
                    Poll::Pending
                }
            }
        })
        .await
    }

    pub(crate) fn ephemeral_port(&self) -> u16 {
        let mut inner = self.inner.borrow_mut();
        loop {
            let port = inner.next_port;
            inner.next_port = if port == *EPHEMERAL_PORTS.end() {
                *EPHEMERAL_PORTS.start()
            } else {
                port + 1
            };
            if !inner.port_in_use(port) {
                return port;
            }
        }
    }

    pub(crate) async fn resolve(&self, name: &str) -> Result<Ipv4Addr, NetError> {
        if let Ok(addr) = name.parse() {
            return Ok(addr);
        }
        let query = {
            let mut inner = self.inner.borrow_mut();
            let Inner {
                iface,
                sockets,
                dns,
                ..
            } = &mut *inner;
            sockets
                .get_mut::<dns::Socket>(*dns)
                .start_query(iface.context(), name, smoltcp::wire::DnsQueryType::A)
                .map_err(|e| match e {
                    dns::StartQueryError::NoFreeSlot => NetError::NoMemory,
                    _ => NetError::NotFound,
                })?
        };
        self.wake_poll();

        struct Cancel<'a>(&'a Core, Option<dns::QueryHandle>);
        impl Drop for Cancel<'_> {
            fn drop(&mut self) {
                if let Some(query) = self.1.take() {
                    let mut inner = self.0.inner.borrow_mut();
                    let handle = inner.dns;
                    inner
                        .sockets
                        .get_mut::<dns::Socket>(handle)
                        .cancel_query(query);
                }
            }
        }
        let mut guard = Cancel(self, Some(query));

        poll_fn(|cx| {
            let mut inner = self.inner.borrow_mut();
            let handle = inner.dns;
            let socket = inner.sockets.get_mut::<dns::Socket>(handle);
            match socket.get_query_result(query) {
                Ok(addrs) => {
                    guard.1 = None;
                    Poll::Ready(
                        addrs
                            .iter()
                            .find_map(|a| match a {
                                IpAddress::Ipv4(a) => Some(*a),
                                #[allow(unreachable_patterns)]
                                _ => None,
                            })
                            .ok_or(NetError::NotFound),
                    )
                }
                Err(dns::GetQueryResultError::Pending) => {
                    socket.register_query_waker(query, cx.waker());
                    Poll::Pending
                }
                Err(dns::GetQueryResultError::Failed) => {
                    guard.1 = None;
                    Poll::Ready(Err(NetError::NotFound))
                }
            }
        })
        .await
    }

    pub(crate) fn join_multicast(&self, group: Ipv4Addr) -> Result<(), NetError> {
        let r = self.inner.borrow_mut().iface.join_multicast_group(group);
        self.wake_poll();
        r.map_err(|_| NetError::NoMemory)
    }

    pub(crate) fn leave_multicast(&self, group: Ipv4Addr) -> Result<(), NetError> {
        let r = self.inner.borrow_mut().iface.leave_multicast_group(group);
        self.wake_poll();
        r.map_err(|_| NetError::NoMemory)
    }

    pub(crate) fn local_ipv4(&self) -> Option<Ipv4Addr> {
        self.inner.borrow().iface.ipv4_addr()
    }
}

impl Inner {
    fn set_static(&mut self, config: Option<NetConfig>) {
        match config {
            Some(config) => {
                if let Some(handle) = self.dhcp.take() {
                    let Socket::Dhcpv4(mut dhcp) = self.sockets.remove(handle) else {
                        unreachable!()
                    };
                    dhcp.reset();
                    self.parked_dhcp = Some(dhcp);
                }
                self.apply(Some(config));
            }
            None => {
                if let Some(dhcp) = self.parked_dhcp.take() {
                    self.dhcp = Some(self.sockets.add(dhcp));
                    self.apply(None);
                }
            }
        }
    }

    fn apply(&mut self, config: Option<NetConfig>) {
        self.iface.update_ip_addrs(|addrs| {
            addrs.clear();
            if let Some(c) = &config {
                let _ = addrs.push(IpCidr::new(IpAddress::Ipv4(c.address), c.prefix_len));
            }
        });
        let routes = self.iface.routes_mut();
        routes.remove_default_ipv4_route();
        if let Some(gateway) = config.as_ref().and_then(|c| c.gateway) {
            let _ = routes.add_default_ipv4_route(gateway);
        }
        let servers: heapless::Vec<IpAddress, 3> = config
            .iter()
            .flat_map(|c| c.dns.iter())
            .map(|&a| IpAddress::Ipv4(a))
            .collect();
        self.sockets
            .get_mut::<dns::Socket>(self.dns)
            .update_servers(&servers);
        self.config = config;
        self.generation = self.generation.wrapping_add(1).max(1);
    }

    fn port_in_use(&self, port: u16) -> bool {
        self.sockets.iter().any(|(_, socket)| match socket {
            Socket::Udp(s) => s.endpoint().port == port,
            Socket::Tcp(s) => {
                s.local_endpoint().map(|e| e.port) == Some(port) || s.listen_endpoint().port == port
            }
            _ => false,
        })
    }

    pub(crate) fn add_udp(
        &mut self,
        port: u16,
        rx: usize,
        tx: usize,
        slots: usize,
    ) -> Result<SocketHandle, NetError> {
        if port != 0 && self.port_in_use(port) {
            return Err(NetError::Refused);
        }
        let mut socket = udp::Socket::new(
            udp::PacketBuffer::new(vec![udp::PacketMetadata::EMPTY; slots], vec![0; rx]),
            udp::PacketBuffer::new(vec![udp::PacketMetadata::EMPTY; slots], vec![0; tx]),
        );
        socket.bind(port).map_err(|_| NetError::Refused)?;
        Ok(self.sockets.add(socket))
    }

    pub(crate) fn add_tcp(&mut self, rx: usize, tx: usize) -> SocketHandle {
        let mut socket = tcp::Socket::new(
            tcp::SocketBuffer::new(vec![0; rx]),
            tcp::SocketBuffer::new(vec![0; tx]),
        );
        socket.set_timeout(Some(smoltcp::time::Duration::from_secs(60)));
        self.sockets.add(socket)
    }

    pub(crate) fn close_tcp(&mut self, handle: SocketHandle) {
        let socket = self.sockets.get_mut::<tcp::Socket>(handle);
        socket.close();
        self.closing.push((handle, Instant::now() + CLOSE_LINGER));
    }
}

fn dhcp_config(c: &dhcpv4::Config) -> NetConfig {
    let mut config = NetConfig {
        address: c.address.address(),
        prefix_len: c.address.prefix_len(),
        gateway: c.router,
        dns: c.dns_servers.iter().copied().take(3).collect(),
        ntp: None,
        tftp_server_name: None,
    };
    for option in c.packet.iter().flat_map(|p| p.options()) {
        match option.kind {
            DHCP_OPT_NTP => {
                if let Some(a) = option.data.first_chunk::<4>() {
                    config.ntp = Some(Ipv4Addr::from(*a));
                }
            }
            DHCP_OPT_TFTP_SERVER_NAME => {
                let name = option.data.split(|&b| b == 0).next().unwrap_or_default();
                config.tftp_server_name = core::str::from_utf8(name)
                    .ok()
                    .and_then(|s| heapless::String::try_from(s).ok());
            }
            _ => {}
        }
    }
    config
}

pub(crate) fn smol_now() -> smoltcp::time::Instant {
    smoltcp::time::Instant::from_micros(Instant::now().as_micros() as i64)
}

pub(crate) fn endpoint(addr: SocketAddrV4) -> IpEndpoint {
    IpEndpoint::new(IpAddress::Ipv4(*addr.ip()), addr.port())
}
