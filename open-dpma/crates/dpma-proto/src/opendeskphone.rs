//! Values of the `opendeskphone_*` options of `res_digium_phone.conf`,
//! checked by the rules that Open Desk Phone applies to them.

use std::net::Ipv4Addr;

/// A host's IPv4 address in dotted form: not the unspecified address, and
/// not a loopback, multicast, reserved, or broadcast one.
pub fn host_ipv4(value: &[u8]) -> Option<Ipv4Addr> {
    let a: Ipv4Addr = std::str::from_utf8(value).ok()?.parse().ok()?;
    let first = a.octets()[0];
    (first != 0 && first != 127 && first < 224).then_some(a)
}

/// `address/prefix length` for a host on a network: the prefix length is 1
/// to 30, and the address is neither the network's own nor its broadcast
/// address.  Returns the value as it is to be sent.
pub fn static_address(value: &[u8]) -> Option<Vec<u8>> {
    let slash = value.iter().position(|c| *c == b'/')?;
    let address = host_ipv4(&value[..slash])?;
    let digits = &value[slash + 1..];
    if digits.is_empty() || digits.len() > 2 || !digits.iter().all(u8::is_ascii_digit) {
        return None;
    }
    let prefix: u32 = std::str::from_utf8(digits).ok()?.parse().ok()?;
    if !(1..=30).contains(&prefix) {
        return None;
    }
    let host = u32::from(address) & (u32::MAX >> prefix);
    if host == 0 || host == u32::MAX >> prefix {
        return None;
    }
    Some(format!("{address}/{prefix}").into_bytes())
}

/// A Wi-Fi network for the phone to join.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WifiNetwork {
    /// 1 to 32 bytes of UTF-8 text without control characters.
    pub ssid: Vec<u8>,
    /// The WPA2-Personal passphrase, or `None` for an open network.
    pub passphrase: Option<Vec<u8>>,
    /// The network does not broadcast its SSID.
    pub hidden: bool,
    /// A static address as [`static_address`] returns it, or `None` for
    /// DHCP.
    pub address: Option<Vec<u8>>,
    /// Only with `address`.
    pub gateway: Option<Ipv4Addr>,
    /// Only with `address`; each server once.
    pub dns: Vec<Ipv4Addr>,
}

/// 1 to 32 bytes of UTF-8 text without control characters.
pub fn valid_ssid(ssid: &[u8]) -> bool {
    (1..=32).contains(&ssid.len())
        && std::str::from_utf8(ssid).is_ok_and(|s| !s.chars().any(char::is_control))
}

/// 8 to 63 printable ASCII characters, or a PSK as 64 hex digits.
pub fn valid_passphrase(p: &[u8]) -> bool {
    ((8..=63).contains(&p.len()) && p.iter().all(|c| (0x20..=0x7e).contains(c)))
        || (p.len() == 64 && p.iter().all(u8::is_ascii_hexdigit))
}

/// The `name=value` fields of `value`, separated by spaces or tabs.  A
/// value in double quotes may contain spaces, tabs, and `"`; in one, a
/// backslash stands for the character after it.  An unquoted value runs to
/// the next space or tab and may not contain `"`.
fn fields(value: &[u8]) -> Option<Vec<(&[u8], Vec<u8>)>> {
    let blank = |c: &u8| matches!(c, b' ' | b'\t');
    let mut out = Vec::new();
    let mut rest = value;
    loop {
        rest = &rest[rest.iter().take_while(|c| blank(c)).count()..];
        if rest.is_empty() {
            return Some(out);
        }
        let eq = rest.iter().position(|c| *c == b'=')?;
        let name = &rest[..eq];
        if name.is_empty() || name.iter().any(|c| blank(c) || *c == b'"') {
            return None;
        }
        rest = &rest[eq + 1..];
        let mut text = Vec::new();
        if let Some(quoted) = rest.strip_prefix(b"\"") {
            let mut i = 0;
            loop {
                match *quoted.get(i)? {
                    b'"' => break,
                    b'\\' => {
                        i += 1;
                        text.push(*quoted.get(i)?);
                    }
                    c => text.push(c),
                }
                i += 1;
            }
            rest = &quoted[i + 1..];
            if rest.first().is_some_and(|c| !blank(c)) {
                return None;
            }
        } else {
            let end = rest.iter().position(blank).unwrap_or(rest.len());
            text = rest[..end].to_vec();
            if text.contains(&b'"') {
                return None;
            }
            rest = &rest[end..];
        }
        out.push((name, text));
    }
}

/// An `opendeskphone_wifi_network` value: [`fields`] named `ssid`
/// (required), `passphrase`, `hidden` (read with `on_off`), `address`,
/// `gateway`, and `dns` (addresses separated by commas), each at most
/// once, in any order and case.  `None` when the value is not a network
/// that the phone accepts.
pub fn wifi_network(value: &[u8], on_off: fn(&[u8]) -> Option<bool>) -> Option<WifiNetwork> {
    let mut ssid = None;
    let mut passphrase = None;
    let mut hidden = None;
    let mut address = None;
    let mut gateway = None;
    let mut dns: Option<Vec<Ipv4Addr>> = None;
    for (name, text) in fields(value)? {
        let name = name.to_ascii_lowercase();
        let new = match name.as_slice() {
            b"ssid" if valid_ssid(&text) => ssid.replace(text).is_none(),
            b"passphrase" if valid_passphrase(&text) => passphrase.replace(text).is_none(),
            b"hidden" => hidden.replace(on_off(&text)?).is_none(),
            b"address" => address.replace(static_address(&text)?).is_none(),
            b"gateway" => gateway.replace(host_ipv4(&text)?).is_none(),
            b"dns" => {
                let mut servers = Vec::new();
                for item in text.split(|c| *c == b',') {
                    let a = host_ipv4(item)?;
                    if !servers.contains(&a) {
                        servers.push(a);
                    }
                }
                dns.replace(servers).is_none()
            }
            _ => false,
        };
        if !new {
            return None;
        }
    }
    if address.is_none() && (gateway.is_some() || dns.is_some()) {
        return None;
    }
    Some(WifiNetwork {
        ssid: ssid?,
        passphrase,
        hidden: hidden.unwrap_or(false),
        address,
        gateway,
        dns: dns.unwrap_or_default(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn yes_no(v: &[u8]) -> Option<bool> {
        match v {
            b"yes" => Some(true),
            b"no" => Some(false),
            _ => None,
        }
    }

    fn parse(value: &str) -> Option<WifiNetwork> {
        wifi_network(value.as_bytes(), yes_no)
    }

    fn open(ssid: &str) -> WifiNetwork {
        WifiNetwork {
            ssid: ssid.into(),
            passphrase: None,
            hidden: false,
            address: None,
            gateway: None,
            dns: Vec::new(),
        }
    }

    #[test]
    fn every_field() {
        let net = parse(
            "SSID=Lab passphrase=\"correct horse\" hidden=yes address=10.0.0.20/24 \
             gateway=10.0.0.1\tdns=10.0.0.1,10.0.0.2,10.0.0.1",
        );
        assert_eq!(
            net,
            Some(WifiNetwork {
                ssid: b"Lab".to_vec(),
                passphrase: Some(b"correct horse".to_vec()),
                hidden: true,
                address: Some(b"10.0.0.20/24".to_vec()),
                gateway: Some(Ipv4Addr::new(10, 0, 0, 1)),
                dns: vec![Ipv4Addr::new(10, 0, 0, 1), Ipv4Addr::new(10, 0, 0, 2)],
            })
        );
    }

    #[test]
    fn quoting() {
        assert_eq!(parse("ssid=a=b,c;d"), Some(open("a=b,c;d")));
        assert_eq!(parse(r#"  ssid=" Caf\"\\é "  "#), Some(open(r#" Caf"\é "#)));
        assert_eq!(parse(r#"ssid="""#), None);
        assert_eq!(parse(r#"ssid="open"#), None);
        assert_eq!(parse(r#"ssid="a"b"#), None);
        assert_eq!(parse(r#"ssid=a"b"#), None);
        assert_eq!(parse("ssid"), None);
        assert_eq!(parse("=x ssid=a"), None);
    }

    #[test]
    fn ssid() {
        assert_eq!(
            parse(&format!("ssid={}", "x".repeat(32))),
            Some(open(&"x".repeat(32)))
        );
        assert_eq!(parse(&format!("ssid={}", "x".repeat(33))), None);
        assert_eq!(parse("ssid=a\x07"), None);
        assert_eq!(wifi_network(b"ssid=\xff", yes_no), None);
        assert_eq!(parse("hidden=yes"), None);
    }

    #[test]
    fn passphrase() {
        let with = |p: &str| parse(&format!("ssid=x passphrase=\"{p}\"")).map(|n| n.passphrase);
        assert_eq!(with("1234567"), None);
        assert_eq!(with("12345678"), Some(Some(b"12345678".to_vec())));
        assert_eq!(
            with(&"~".repeat(63)),
            Some(Some("~".repeat(63).into_bytes()))
        );
        assert_eq!(
            with(&"a".repeat(64)),
            Some(Some("a".repeat(64).into_bytes()))
        );
        assert_eq!(with(&"g".repeat(64)), None);
        assert_eq!(with("tab\there!"), None);
        assert_eq!(with("café latte"), None);
    }

    #[test]
    fn invalid_fields() {
        assert_eq!(parse("ssid=x ssid=y"), None);
        assert_eq!(parse("ssid=x security=wpa2"), None);
        assert_eq!(parse("ssid=x hidden=maybe"), None);
        assert_eq!(parse("ssid=x address=10.0.0.0/24"), None);
        assert_eq!(parse("ssid=x address=10.0.0.20/24 gateway=gw"), None);
        assert_eq!(parse("ssid=x address=10.0.0.20/24 dns=10.0.0.1,"), None);
        assert_eq!(parse("ssid=x gateway=10.0.0.1"), None);
        assert_eq!(parse("ssid=x dns=10.0.0.1"), None);
    }
}
