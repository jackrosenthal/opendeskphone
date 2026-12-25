//! The URL of a tunnel.

use std::fmt;
use std::str::FromStr;

/// The `https` URL that a phone connects to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Url {
    host: String,
    port: u16,
    path: String,
}

impl Url {
    /// The host: a name or an address, an IPv6 one without brackets.
    pub fn host(&self) -> &str {
        &self.host
    }

    pub fn port(&self) -> u16 {
        self.port
    }

    fn bracketed(&self) -> String {
        if self.host.contains(':') {
            format!("[{}]", self.host)
        } else {
            self.host.clone()
        }
    }
}

impl FromStr for Url {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, String> {
        let s = s.trim();
        let rest = match s.split_at_checked(8) {
            Some((scheme, rest)) if scheme.eq_ignore_ascii_case("https://") => rest,
            _ => return Err("the URL must start with https://".into()),
        };
        let (authority, path) = match rest.find('/') {
            Some(at) => rest.split_at(at),
            None => (rest, "/"),
        };
        let (host, port) = if let Some(v6) = authority.strip_prefix('[') {
            let (host, after) = v6.split_once(']').ok_or("the URL has no valid host")?;
            host.parse::<std::net::Ipv6Addr>()
                .map_err(|_| "the URL has no valid host")?;
            let port = match after {
                "" => None,
                p => Some(p.strip_prefix(':').ok_or("the URL has no valid port")?),
            };
            (host, port)
        } else {
            match authority.split_once(':') {
                Some((host, port)) => (host, Some(port)),
                None => (authority, None),
            }
        };
        let valid = |c: char| c.is_ascii_alphanumeric() || "-._:".contains(c);
        if host.is_empty() || !host.chars().all(valid) {
            return Err("the URL has no valid host".into());
        }
        let port = match port {
            None => 443,
            Some(p) => match p.parse() {
                Ok(p) if p != 0 => p,
                _ => return Err("the URL has no valid port".into()),
            },
        };
        if !path.chars().all(|c| c.is_ascii_graphic() && c != '#') {
            return Err("the URL has no valid path".into());
        }
        Ok(Url {
            host: host.to_owned(),
            port,
            path: path.to_owned(),
        })
    }
}

impl fmt::Display for Url {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "https://{}", self.bracketed())?;
        if self.port != 443 {
            write!(f, ":{}", self.port)?;
        }
        f.write_str(&self.path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        let parts = |s: &str| {
            let u: Url = s.parse().unwrap();
            (u.host.clone(), u.port, u.path.clone(), u.to_string())
        };
        assert_eq!(
            parts("https://pbx.example.com"),
            (
                "pbx.example.com".into(),
                443,
                "/".into(),
                "https://pbx.example.com/".into()
            )
        );
        assert_eq!(
            parts(" HTTPS://[2001:db8::1]:8443/phones?a=b "),
            (
                "2001:db8::1".into(),
                8443,
                "/phones?a=b".into(),
                "https://[2001:db8::1]:8443/phones?a=b".into()
            )
        );
        for bad in [
            "http://pbx.example.com/",
            "pbx.example.com",
            "https://",
            "https://user@pbx.example.com/",
            "https://pbx.example.com:0/",
            "https://pbx.example.com:x/",
            "https://pbx.example.com/a b",
            "https://pbx.example.com/\r\nX: y",
            "https://[pbx]/",
        ] {
            assert!(bad.parse::<Url>().is_err(), "{bad}");
        }
    }
}
