//! The UDP socket of the recovery, on any network device that is polled.

use alloc::vec;
use alloc::vec::Vec;
use core::marker::PhantomData;

use odp_boot_tftp::{Source, Udp};
use odp_boot0::Hal;
use smoltcp::iface::{Config, Interface, SocketHandle, SocketSet};
use smoltcp::phy::Device;
use smoltcp::socket::udp;
use smoltcp::time::Instant;
use smoltcp::wire::{EthernetAddress, IpCidr, Ipv4Address};

pub trait Link {
    /// Whether a cable is in the jack.
    fn has_link(&mut self) -> bool;
}

/// Somebody plugged or unplugged the cable while the phone waited for a
/// server.
#[derive(Debug)]
pub struct LinkChanged;

/// How long the hardware takes to find a cable that is there.
const LINK_MS: i64 = 5000;

pub struct Net<H, D, L> {
    hal: PhantomData<H>,
    device: D,
    jack: L,
    /// While the phone waits for a server.
    link: Option<bool>,
    interface: Interface,
    sockets: SocketSet<'static>,
    socket: SocketHandle,
    server: Ipv4Address,
    start: u32,
    ms: i64,
}

impl<H: Hal, D: Device, L: Link> Net<H, D, L> {
    /// Call this right after the setup of the jack, which then has some
    /// seconds to find a cable.
    pub fn new(mut device: D, jack: L, mac: [u8; 6]) -> Self {
        let mut config = Config::new(EthernetAddress(mac).into());
        config.random_seed = H::ticks().into();
        let interface = Interface::new(config, &mut device, Instant::ZERO);
        let buffer = |packets| {
            udp::PacketBuffer::new(vec![udp::PacketMetadata::EMPTY; packets], vec![0; 2048])
        };
        let mut sockets = SocketSet::new(Vec::new());
        // Without a cable, one request waits for the server's MAC address.
        // Several would start as many transfers at once.
        let socket = udp::Socket::new(buffer(4), buffer(1));
        let socket = sockets.add(socket);
        Net {
            hal: PhantomData,
            device,
            jack,
            link: None,
            interface,
            sockets,
            socket,
            server: Ipv4Address::UNSPECIFIED,
            start: H::ticks(),
            ms: 0,
        }
    }

    /// Takes the addresses of `source`, and a new port, so that late packets
    /// of an earlier transfer are not in the way.  Returns whether a cable is
    /// there.
    pub fn next_transfer(&mut self, source: &Source) -> bool {
        self.server = source.server;
        self.interface.update_ip_addrs(|addresses| {
            addresses.clear();
            let _ = addresses.push(IpCidr::new(source.phone.into(), source.prefix_len));
        });
        if cfg!(feature = "several") {
            let routes = self.interface.routes_mut();
            routes.remove_default_ipv4_route();
            if let Some(gateway) = source.gateway {
                let _ = routes.add_default_ipv4_route(gateway);
            }
        }
        let socket = self.sockets.get_mut::<udp::Socket>(self.socket);
        socket.close();
        let port = 0xc000 | (H::ticks() >> 8) as u16 & 0x3fff;
        // Fails only for port 0 and an open socket.
        let _ = socket.bind(port);
        let link = self.has_link();
        self.link = Some(link);
        link
    }

    fn has_link(&mut self) -> bool {
        self.ms < LINK_MS || self.jack.has_link()
    }

    fn poll(&mut self) {
        H::poll_watchdog();
        let ms = H::since(self.start) / H::ticks_per_ms();
        self.start = self.start.wrapping_add(ms * H::ticks_per_ms());
        self.ms += i64::from(ms);
        self.interface.poll(
            Instant::from_millis(self.ms),
            &mut self.device,
            &mut self.sockets,
        );
    }
}

impl<H: Hal, D: Device, L: Link> Udp for Net<H, D, L> {
    type Error = LinkChanged;

    /// A packet that does not fit is lost like any other, and sent again.
    fn send(&mut self, port: u16, packet: &[u8]) -> Result<(), LinkChanged> {
        let socket = self.sockets.get_mut::<udp::Socket>(self.socket);
        let _ = socket.send_slice(packet, (self.server, port));
        self.poll();
        Ok(())
    }

    fn receive(&mut self, buf: &mut [u8], ms: u32) -> Result<Option<(usize, u16)>, LinkChanged> {
        let start = H::ticks();
        while H::since(start) < ms * H::ticks_per_ms() {
            self.poll();
            let socket = self.sockets.get_mut::<udp::Socket>(self.socket);
            if let Ok((data, from)) = socket.recv()
                && from.endpoint.addr == self.server.into()
            {
                let len = data.len().min(buf.len());
                buf[..len].copy_from_slice(&data[..len]);
                self.link = None;
                return Ok(Some((len, from.endpoint.port)));
            }
        }
        let has_link = self.has_link();
        match self.link {
            Some(link) if link != has_link => Err(LinkChanged),
            _ => Ok(None),
        }
    }
}
