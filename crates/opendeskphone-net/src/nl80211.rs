//! A small nl80211 client over generic netlink: the commands and events a
//! station on a FullMAC driver needs to scan, connect, install keys, and
//! authorize its port.

use std::collections::VecDeque;
use std::io;

use crate::netlink::{self, Msg, NLM_F_ACK, NLM_F_DUMP, attrs, cstr, u16_at, u32_at};
use crate::sys::{self, Fd, MacAddr};
use crate::wpa;

const GENL_ID_CTRL: u16 = 16;
const CTRL_CMD_GETFAMILY: u8 = 3;
const CTRL_ATTR_FAMILY_ID: u16 = 1;
const CTRL_ATTR_FAMILY_NAME: u16 = 2;
const CTRL_ATTR_MCAST_GROUPS: u16 = 7;
const CTRL_ATTR_MCAST_GRP_NAME: u16 = 1;
const CTRL_ATTR_MCAST_GRP_ID: u16 = 2;

const SOL_NETLINK: i32 = 270;
const NETLINK_ADD_MEMBERSHIP: i32 = 1;

const CMD_GET_INTERFACE: u8 = 5;
const CMD_NEW_KEY: u8 = 11;
const CMD_SET_STATION: u8 = 18;
const CMD_GET_SCAN: u8 = 32;
const CMD_TRIGGER_SCAN: u8 = 33;
const CMD_NEW_SCAN_RESULTS: u8 = 34;
const CMD_SCAN_ABORTED: u8 = 35;
const CMD_CONNECT: u8 = 46;
const CMD_DISCONNECT: u8 = 48;

const ATTR_WIPHY: u16 = 1;
const ATTR_IFINDEX: u16 = 3;
const ATTR_IFTYPE: u16 = 5;
const ATTR_MAC: u16 = 6;
const ATTR_KEY_DATA: u16 = 7;
const ATTR_KEY_IDX: u16 = 8;
const ATTR_KEY_CIPHER: u16 = 9;
const ATTR_KEY_SEQ: u16 = 10;
const ATTR_WIPHY_FREQ: u16 = 38;
const ATTR_SCAN_SSIDS: u16 = 45;
const ATTR_BSS: u16 = 47;
const ATTR_SSID: u16 = 52;
const ATTR_IE: u16 = 42;
const ATTR_AUTH_TYPE: u16 = 53;
const ATTR_REASON_CODE: u16 = 54;
const ATTR_TIMED_OUT: u16 = 65;
const ATTR_STA_FLAGS2: u16 = 67;
const ATTR_CONTROL_PORT: u16 = 68;
const ATTR_PRIVACY: u16 = 70;
const ATTR_DISCONNECTED_BY_AP: u16 = 71;
const ATTR_STATUS_CODE: u16 = 72;
const ATTR_CIPHER_SUITES_PAIRWISE: u16 = 73;
const ATTR_CIPHER_SUITE_GROUP: u16 = 74;
const ATTR_WPA_VERSIONS: u16 = 75;
const ATTR_AKM_SUITES: u16 = 76;

const BSS_BSSID: u16 = 1;
const BSS_FREQUENCY: u16 = 2;
const BSS_CAPABILITY: u16 = 5;
const BSS_INFORMATION_ELEMENTS: u16 = 6;
const BSS_SIGNAL_MBM: u16 = 7;
const BSS_BEACON_IES: u16 = 11;

const IFTYPE_STATION: u32 = 2;
const AUTHTYPE_OPEN_SYSTEM: u32 = 0;
const WPA_VERSION_2: u32 = 2;
const STA_FLAG_AUTHORIZED: u32 = 1;
const CAPABILITY_PRIVACY: u16 = 1 << 4;
/// Reason code 3: the station is leaving.
pub const REASON_DEAUTH_LEAVING: u16 = 3;

/// A Wi-Fi interface.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Interface {
    pub index: u32,
    pub wiphy: u32,
    pub mac: MacAddr,
    pub station: bool,
}

/// One access point from the scan results.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Bss {
    pub bssid: MacAddr,
    pub freq_mhz: u32,
    pub signal_mbm: i32,
    pub capability: u16,
    /// From the probe response if there was one, else from the beacon.
    pub ies: Vec<u8>,
}

impl Bss {
    pub fn ssid(&self) -> Option<&[u8]> {
        wpa::elements(&self.ies)
            .find(|(id, _)| *id == wpa::EID_SSID)
            .map(|(_, d)| d)
    }

    /// The RSN element, header included.
    pub fn rsn_element(&self) -> Option<Vec<u8>> {
        let (_, body) = wpa::elements(&self.ies).find(|(id, _)| *id == wpa::EID_RSN)?;
        let mut v = vec![wpa::EID_RSN, body.len() as u8];
        v.extend_from_slice(body);
        Some(v)
    }

    pub fn security(&self) -> crate::state::ScanSecurity {
        wpa::classify(&self.ies, self.capability & CAPABILITY_PRIVACY != 0)
    }

    pub fn signal_dbm(&self) -> i16 {
        (self.signal_mbm / 100) as i16
    }
}

/// What to join.
#[derive(Clone, Debug)]
pub struct ConnectParams<'a> {
    pub ssid: &'a [u8],
    pub bssid: MacAddr,
    pub freq_mhz: u32,
    /// The station's RSN element and the group cipher, for WPA2-PSK; `None`
    /// for an open network.
    pub rsn: Option<(&'a [u8], u32)>,
}

/// An nl80211 notification.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    ScanDone {
        ifindex: u32,
    },
    ScanAborted {
        ifindex: u32,
    },
    /// The result of a connection attempt: status 0 is success.
    Connect {
        ifindex: u32,
        status: u16,
        bssid: Option<MacAddr>,
        timed_out: bool,
    },
    Disconnect {
        ifindex: u32,
        reason: u16,
        by_ap: bool,
    },
}

fn genl(family: u16, cmd: u8, flags: u16) -> Msg {
    let mut m = Msg::new(family, flags);
    m.buf.extend_from_slice(&[cmd, 1, 0, 0]);
    m
}

fn mac_of(data: &[u8]) -> Option<MacAddr> {
    data.try_into().ok().map(MacAddr)
}

fn parse_family(p: &[u8]) -> Option<(u16, Vec<(String, u32)>)> {
    let mut id = None;
    let mut groups = Vec::new();
    for (ty, data) in attrs(p.get(4..)?) {
        match ty {
            CTRL_ATTR_FAMILY_ID if data.len() >= 2 => id = Some(u16_at(data, 0)),
            CTRL_ATTR_MCAST_GROUPS => {
                for (_, g) in attrs(data) {
                    let mut name = None;
                    let mut gid = None;
                    for (t, d) in attrs(g) {
                        match t {
                            CTRL_ATTR_MCAST_GRP_NAME => name = Some(cstr(d)),
                            CTRL_ATTR_MCAST_GRP_ID if d.len() >= 4 => gid = Some(u32_at(d, 0)),
                            _ => {}
                        }
                    }
                    if let (Some(n), Some(i)) = (name, gid) {
                        groups.push((n, i));
                    }
                }
            }
            _ => {}
        }
    }
    Some((id?, groups))
}

fn parse_bss(p: &[u8]) -> Option<Bss> {
    let (_, nested) = attrs(p.get(4..)?).find(|(ty, _)| *ty == ATTR_BSS)?;
    let mut b = Bss {
        bssid: MacAddr::default(),
        freq_mhz: 0,
        signal_mbm: 0,
        capability: 0,
        ies: Vec::new(),
    };
    let mut beacon_ies = None;
    let mut bssid = None;
    for (ty, d) in attrs(nested) {
        match ty {
            BSS_BSSID => bssid = mac_of(d),
            BSS_FREQUENCY if d.len() >= 4 => b.freq_mhz = u32_at(d, 0),
            BSS_CAPABILITY if d.len() >= 2 => b.capability = u16_at(d, 0),
            BSS_INFORMATION_ELEMENTS => b.ies = d.to_vec(),
            BSS_BEACON_IES => beacon_ies = Some(d.to_vec()),
            BSS_SIGNAL_MBM if d.len() >= 4 => b.signal_mbm = u32_at(d, 0) as i32,
            _ => {}
        }
    }
    if b.ies.is_empty() {
        b.ies = beacon_ies.unwrap_or_default();
    }
    b.bssid = bssid?;
    Some(b)
}

fn parse_event(p: &[u8]) -> Option<Event> {
    let cmd = *p.first()?;
    let mut ifindex = None;
    let mut mac = None;
    let mut status = 0;
    let mut reason = 0;
    let mut timed_out = false;
    let mut by_ap = false;
    for (ty, d) in attrs(p.get(4..)?) {
        match ty {
            ATTR_IFINDEX if d.len() >= 4 => ifindex = Some(u32_at(d, 0)),
            ATTR_MAC => mac = mac_of(d),
            ATTR_STATUS_CODE if d.len() >= 2 => status = u16_at(d, 0),
            ATTR_REASON_CODE if d.len() >= 2 => reason = u16_at(d, 0),
            ATTR_TIMED_OUT => timed_out = true,
            ATTR_DISCONNECTED_BY_AP => by_ap = true,
            _ => {}
        }
    }
    let ifindex = ifindex?;
    Some(match cmd {
        CMD_NEW_SCAN_RESULTS => Event::ScanDone { ifindex },
        CMD_SCAN_ABORTED => Event::ScanAborted { ifindex },
        CMD_CONNECT => Event::Connect {
            ifindex,
            status,
            bssid: mac,
            timed_out,
        },
        CMD_DISCONNECT => Event::Disconnect {
            ifindex,
            reason,
            by_ap,
        },
        _ => return None,
    })
}

/// A request/response nl80211 connection.
pub struct Nl80211 {
    fd: Fd,
    seq: u32,
    family: u16,
    groups: Vec<(String, u32)>,
}

impl Nl80211 {
    /// Open a connection.  Fails when the kernel has no nl80211.  Must be
    /// called inside a tokio runtime.
    pub async fn new() -> io::Result<Self> {
        let fd = netlink::netlink_socket(libc::NETLINK_GENERIC, 0)?;
        let mut m = genl(GENL_ID_CTRL, CTRL_CMD_GETFAMILY, 0);
        m.attr_str(CTRL_ATTR_FAMILY_NAME, "nl80211");
        let replies = netlink::transact(&fd, 1, m, GENL_ID_CTRL).await?;
        let (family, groups) = replies
            .iter()
            .find_map(|p| parse_family(p))
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no nl80211 family"))?;
        Ok(Self {
            fd,
            seq: 1,
            family,
            groups,
        })
    }

    async fn request(&mut self, m: Msg) -> io::Result<Vec<Vec<u8>>> {
        self.seq = self.seq.wrapping_add(1);
        netlink::transact(&self.fd, self.seq, m, self.family).await
    }

    fn msg(&self, cmd: u8, flags: u16, ifindex: u32) -> Msg {
        let mut m = genl(self.family, cmd, flags);
        m.attr_u32(ATTR_IFINDEX, ifindex);
        m
    }

    /// Subscribe to scan and connection events.
    pub fn events(&self) -> io::Result<Events> {
        let fd = netlink::netlink_socket(libc::NETLINK_GENERIC, 0)?;
        for name in ["scan", "mlme"] {
            let Some((_, id)) = self.groups.iter().find(|(n, _)| n == name) else {
                continue;
            };
            sys::setsockopt(fd.raw(), SOL_NETLINK, NETLINK_ADD_MEMBERSHIP, id)?;
        }
        Ok(Events {
            fd,
            family: self.family,
            pending: VecDeque::new(),
        })
    }

    /// The Wi-Fi interface with this index, or `None` when it is not one.
    pub async fn interface(&mut self, ifindex: u32) -> io::Result<Option<Interface>> {
        let m = self.msg(CMD_GET_INTERFACE, 0, ifindex);
        let replies = match self.request(m).await {
            Ok(r) => r,
            Err(e) if e.raw_os_error() == Some(libc::ENODEV) => return Ok(None),
            Err(e) => return Err(e),
        };
        let Some(p) = replies.first().and_then(|p| p.get(4..)) else {
            return Ok(None);
        };
        let mut wiphy = None;
        let mut mac = None;
        let mut iftype = 0;
        for (ty, d) in attrs(p) {
            match ty {
                ATTR_WIPHY if d.len() >= 4 => wiphy = Some(u32_at(d, 0)),
                ATTR_MAC => mac = mac_of(d),
                ATTR_IFTYPE if d.len() >= 4 => iftype = u32_at(d, 0),
                _ => {}
            }
        }
        Ok(match (wiphy, mac) {
            (Some(wiphy), Some(mac)) => Some(Interface {
                index: ifindex,
                wiphy,
                mac,
                station: iftype == IFTYPE_STATION,
            }),
            _ => None,
        })
    }

    /// Start a scan that probes for each of `ssids` and for any network.
    pub async fn trigger_scan(&mut self, ifindex: u32, ssids: &[&[u8]]) -> io::Result<()> {
        let mut m = self.msg(CMD_TRIGGER_SCAN, NLM_F_ACK, ifindex);
        let nest = m.nest_start(ATTR_SCAN_SSIDS);
        for (i, ssid) in ssids.iter().chain([&&b""[..]]).enumerate() {
            m.attr(i as u16 + 1, ssid);
        }
        m.nest_end(nest);
        self.request(m).await.map(|_| ())
    }

    pub async fn scan_results(&mut self, ifindex: u32) -> io::Result<Vec<Bss>> {
        let m = self.msg(CMD_GET_SCAN, NLM_F_DUMP, ifindex);
        Ok(self
            .request(m)
            .await?
            .iter()
            .filter_map(|p| parse_bss(p))
            .collect())
    }

    pub async fn connect(&mut self, ifindex: u32, c: &ConnectParams<'_>) -> io::Result<()> {
        let mut m = self.msg(CMD_CONNECT, NLM_F_ACK, ifindex);
        m.attr(ATTR_SSID, c.ssid);
        m.attr(ATTR_MAC, &c.bssid.0);
        m.attr_u32(ATTR_WIPHY_FREQ, c.freq_mhz);
        m.attr_u32(ATTR_AUTH_TYPE, AUTHTYPE_OPEN_SYSTEM);
        if let Some((ie, group)) = c.rsn {
            m.attr(ATTR_PRIVACY, &[]);
            m.attr(ATTR_CONTROL_PORT, &[]);
            m.attr_u32(ATTR_WPA_VERSIONS, WPA_VERSION_2);
            m.attr_u32(ATTR_CIPHER_SUITES_PAIRWISE, wpa::CIPHER_CCMP);
            m.attr_u32(ATTR_CIPHER_SUITE_GROUP, group);
            m.attr_u32(ATTR_AKM_SUITES, wpa::AKM_PSK);
            m.attr(ATTR_IE, ie);
        }
        self.request(m).await.map(|_| ())
    }

    pub async fn disconnect(&mut self, ifindex: u32) -> io::Result<()> {
        let mut m = self.msg(CMD_DISCONNECT, NLM_F_ACK, ifindex);
        m.attr_u16(ATTR_REASON_CODE, REASON_DEAUTH_LEAVING);
        match self.request(m).await {
            // Not connected.
            Err(e) if e.raw_os_error() == Some(libc::ENOTCONN) => Ok(()),
            r => r.map(|_| ()),
        }
    }

    /// Install a key: pairwise for the peer `mac`, otherwise a group key.
    /// `seq` is the receive sequence counter, least significant octet first.
    pub async fn new_key(
        &mut self,
        ifindex: u32,
        index: u8,
        mac: Option<MacAddr>,
        cipher: u32,
        key: &[u8],
        seq: &[u8],
    ) -> io::Result<()> {
        let mut m = self.msg(CMD_NEW_KEY, NLM_F_ACK, ifindex);
        m.attr(ATTR_KEY_DATA, key);
        m.attr_u8(ATTR_KEY_IDX, index);
        m.attr_u32(ATTR_KEY_CIPHER, cipher);
        if !seq.is_empty() {
            m.attr(ATTR_KEY_SEQ, seq);
        }
        if let Some(mac) = mac {
            m.attr(ATTR_MAC, &mac.0);
        }
        self.request(m).await.map(|_| ())
    }

    /// Open the controlled port to the access point `bssid`.
    pub async fn authorize(&mut self, ifindex: u32, bssid: MacAddr) -> io::Result<()> {
        let mut m = self.msg(CMD_SET_STATION, NLM_F_ACK, ifindex);
        m.attr(ATTR_MAC, &bssid.0);
        let mut flags = Vec::with_capacity(8);
        flags.extend_from_slice(&(1u32 << STA_FLAG_AUTHORIZED).to_ne_bytes());
        flags.extend_from_slice(&(1u32 << STA_FLAG_AUTHORIZED).to_ne_bytes());
        m.attr(ATTR_STA_FLAGS2, &flags);
        self.request(m).await.map(|_| ())
    }
}

/// A subscription to nl80211 scan and connection events.
pub struct Events {
    fd: Fd,
    family: u16,
    pending: VecDeque<Event>,
}

impl Events {
    pub async fn next(&mut self) -> io::Result<Event> {
        let mut buf = vec![0u8; 16 * 1024];
        loop {
            if let Some(e) = self.pending.pop_front() {
                return Ok(e);
            }
            let n = match self.fd.recv(&mut buf).await {
                Ok(n) => n,
                // Events were lost; callers recover by their timeouts.
                Err(e) if e.raw_os_error() == Some(libc::ENOBUFS) => continue,
                Err(e) => return Err(e),
            };
            for (ty, _, _, payload) in netlink::messages(&buf[..n]) {
                if ty == self.family {
                    if let Some(ev) = parse_event(payload) {
                        self.pending.push_back(ev);
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn nla(ty: u16, data: &[u8]) -> Vec<u8> {
        let mut v = ((4 + data.len()) as u16).to_ne_bytes().to_vec();
        v.extend_from_slice(&ty.to_ne_bytes());
        v.extend_from_slice(data);
        while !v.len().is_multiple_of(4) {
            v.push(0);
        }
        v
    }

    #[test]
    fn scan_result() {
        let mut ies = vec![0, 4];
        ies.extend_from_slice(b"Home");
        let rsn = wpa::station_rsn(wpa::CIPHER_CCMP);
        ies.extend_from_slice(&rsn);
        let mut bss = nla(BSS_BSSID, &[2, 0, 0, 0, 0, 1]);
        bss.extend(nla(BSS_FREQUENCY, &2437u32.to_ne_bytes()));
        bss.extend(nla(BSS_CAPABILITY, &0x0411u16.to_ne_bytes()));
        bss.extend(nla(BSS_SIGNAL_MBM, &(-6300i32).to_ne_bytes()));
        bss.extend(nla(BSS_BEACON_IES, &ies));
        let mut p = vec![CMD_NEW_SCAN_RESULTS, 1, 0, 0];
        p.extend(nla(ATTR_IFINDEX, &7u32.to_ne_bytes()));
        p.extend(nla(ATTR_BSS | 0x8000, &bss));
        let b = parse_bss(&p).unwrap();
        assert_eq!(b.bssid, MacAddr([2, 0, 0, 0, 0, 1]));
        assert_eq!((b.freq_mhz, b.signal_dbm()), (2437, -63));
        assert_eq!(b.ssid(), Some(&b"Home"[..]));
        assert_eq!(b.rsn_element(), Some(rsn));
        assert_eq!(b.security(), crate::state::ScanSecurity::Wpa2Psk);
        assert_eq!(parse_event(&p), Some(Event::ScanDone { ifindex: 7 }));
    }

    #[test]
    fn connect_and_disconnect_events() {
        let mut p = vec![CMD_CONNECT, 1, 0, 0];
        p.extend(nla(ATTR_IFINDEX, &7u32.to_ne_bytes()));
        p.extend(nla(ATTR_MAC, &[2, 0, 0, 0, 0, 1]));
        p.extend(nla(ATTR_STATUS_CODE, &17u16.to_ne_bytes()));
        assert_eq!(
            parse_event(&p),
            Some(Event::Connect {
                ifindex: 7,
                status: 17,
                bssid: Some(MacAddr([2, 0, 0, 0, 0, 1])),
                timed_out: false
            })
        );
        let mut p = vec![CMD_DISCONNECT, 1, 0, 0];
        p.extend(nla(ATTR_IFINDEX, &7u32.to_ne_bytes()));
        p.extend(nla(ATTR_REASON_CODE, &15u16.to_ne_bytes()));
        p.extend(nla(ATTR_DISCONNECTED_BY_AP, &[]));
        assert_eq!(
            parse_event(&p),
            Some(Event::Disconnect {
                ifindex: 7,
                reason: 15,
                by_ap: true
            })
        );
    }
}
