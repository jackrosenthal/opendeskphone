//! mDNS-SD browsing (RFC 6762, RFC 6763): a PTR query for a service type,
//! followed through the SRV and A records of the answers.

use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;
use core::net::{Ipv4Addr, SocketAddrV4};

use embassy_time::{Duration, Instant, with_deadline, with_timeout};
use opendeskphone_platform::{Service, UdpSocket as _};
use simple_dns::rdata::RData;
use simple_dns::{CLASS, Name, Packet, Question, TYPE};

use crate::Core;
use crate::socket::UdpSocket;

pub const GROUP: Ipv4Addr = Ipv4Addr::new(224, 0, 0, 251);
pub const PORT: u16 = 5353;

/// A PTR query for `service` (e.g., "_digiumproxy._udp.local") that asks
/// for unicast replies.
pub fn query(service: &str) -> Vec<u8> {
    let mut packet = Packet::new_query(0);
    packet.questions.push(Question::new(
        Name::new_unchecked(service),
        TYPE::PTR.into(),
        CLASS::IN.into(),
        true,
    ));
    packet.build_bytes_vec().unwrap_or_default()
}

/// The records gathered from the responses to one browse.
#[derive(Default, Debug)]
pub struct Browse {
    /// Full name and instance label.
    instances: Vec<(String, String)>,
    /// Instance, target host, port.
    srv: Vec<(String, String, u16)>,
    addresses: Vec<(String, Ipv4Addr)>,
}

impl Browse {
    /// Takes the records of one response to a query for `service`; ignores
    /// a malformed packet.
    pub fn add_response(&mut self, service: &str, packet: &[u8]) {
        let Ok(packet) = Packet::parse(packet) else {
            return;
        };
        for rr in packet.answers.iter().chain(&packet.additional_records) {
            let name = normalize(&rr.name);
            match &rr.rdata {
                RData::PTR(ptr) if name == normalize_str(service) => {
                    let full = normalize(&ptr.0);
                    if !self.instances.iter().any(|(i, _)| *i == full) {
                        let label = ptr.0.get_labels().first().map(ToString::to_string);
                        self.instances.push((full, label.unwrap_or_default()));
                    }
                }
                RData::SRV(srv) if !self.srv.iter().any(|(i, ..)| *i == name) => {
                    self.srv.push((name, normalize(&srv.target), srv.port));
                }
                RData::A(a) if !self.addresses.iter().any(|(h, _)| *h == name) => {
                    self.addresses.push((name, Ipv4Addr::from(a.address)));
                }
                _ => {}
            }
        }
    }

    /// Target hosts of found instances that have no address yet.
    pub fn unresolved(&self) -> Vec<String> {
        let mut hosts = Vec::new();
        for (instance, target, _) in &self.srv {
            if self.instances.iter().any(|(i, _)| i == instance)
                && !self.addresses.iter().any(|(h, _)| h == target)
            {
                push_unique(&mut hosts, target.clone());
            }
        }
        hosts
    }

    pub fn add_address(&mut self, host: &str, addr: Ipv4Addr) {
        self.addresses.push((normalize_str(host), addr));
    }

    /// Instances with a target, port, and address, in the order found.
    pub fn services(&self) -> heapless::Vec<Service, 4> {
        let mut services = heapless::Vec::new();
        for (instance, label) in &self.instances {
            let Some((_, target, port)) = self.srv.iter().find(|(i, ..)| i == instance) else {
                continue;
            };
            let Some((_, addr)) = self.addresses.iter().find(|(h, _)| h == target) else {
                continue;
            };
            let Ok(host) = heapless::String::try_from(target.as_str()) else {
                continue;
            };
            if services
                .push(Service {
                    instance: label.as_str().try_into().unwrap_or_default(),
                    host,
                    addr: *addr,
                    port: *port,
                })
                .is_err()
            {
                break;
            }
        }
        services
    }
}

fn normalize(name: &Name) -> String {
    normalize_str(&name.to_string())
}

fn normalize_str(name: &str) -> String {
    name.trim_end_matches('.').to_ascii_lowercase()
}

fn push_unique(v: &mut Vec<String>, s: String) {
    if !v.contains(&s) {
        v.push(s);
    }
}

pub(crate) async fn browse(
    core: &'static Core,
    service: &str,
    timeout: Duration,
) -> heapless::Vec<Service, 4> {
    let _lock = core.browse_lock.lock().await;
    let deadline = Instant::now() + timeout;
    let mut browse = Browse::default();
    {
        let Ok(socket) = UdpSocket::bind(core, PORT) else {
            return heapless::Vec::new();
        };
        let _ = core.join_multicast(GROUP);
        if socket
            .send_to(&query(service), SocketAddrV4::new(GROUP, PORT))
            .await
            .is_ok()
        {
            let mut buf = vec![0; 2048];
            while let Ok(r) = with_deadline(deadline, socket.recv_from(&mut buf)).await {
                if let Ok((n, _)) = r {
                    browse.add_response(service, &buf[..n]);
                }
            }
        }
        let _ = core.leave_multicast(GROUP);
    }
    for host in browse.unresolved() {
        if let Ok(Ok(addr)) = with_timeout(Duration::from_secs(2), core.resolve(&host)).await {
            browse.add_address(&host, addr);
        }
    }
    browse.services()
}
