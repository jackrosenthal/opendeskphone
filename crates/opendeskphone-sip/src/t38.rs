//! T.38 fax in SDP (ITU-T T.38 annex D, RFC 3362): offers of a switch to
//! fax, and answers to them.

use alloc::string::String;
use alloc::vec::Vec;
use core::fmt::Write;
use core::net::{IpAddr, Ipv4Addr, SocketAddr};

use crate::sdp::{refused, session};
use crate::{T38Media, T38Redundancy};

/// Our offer of a switch to T.38 at `local`: version 0 with
/// `transferredTCF`, the only rate management we relay, and redundancy.
pub(crate) fn offer(local: SocketAddr, session_id: u64, version: u64) -> String {
    let mut s = session(local.ip(), session_id, version);
    let _ = write!(
        s,
        "m=image {} udptl t38\r\n\
         a=T38FaxVersion:0\r\n\
         a=T38MaxBitRate:14400\r\n\
         a=T38FaxRateManagement:transferredTCF\r\n\
         a=T38FaxMaxBuffer:{}\r\n\
         a=T38FaxMaxDatagram:{OUR_MAX_DATAGRAM}\r\n\
         a=T38FaxUdpEC:t38UDPRedundancy\r\n",
        local.port(),
        OUR_MAX_DATAGRAM * 4,
    );
    s
}

/// The largest UDPTL datagram we take.
const OUR_MAX_DATAGRAM: u32 = 400;

/// An offer or answer that holds a T.38 stream.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct T38Offer {
    pub media: T38Media,
    /// Every `m=` line's value, in order, for refusing the others.
    pub lines: Vec<String>,
    /// Index of the T.38 line in `lines`.
    pub index: usize,
}

impl T38Offer {
    /// `None` when the SDP has no T.38 stream with a port.
    pub fn parse(text: &str) -> Option<T38Offer> {
        let mut session_ip = None;
        let mut lines = Vec::new();
        let mut found: Option<(usize, T38Media)> = None;
        let mut in_t38 = false;
        for line in text.lines() {
            let line = line.trim_end();
            let Some((kind, value)) = line.split_once('=') else {
                continue;
            };
            match kind {
                "c" => {
                    let ip = value
                        .split_whitespace()
                        .nth(2)?
                        .split('/')
                        .next()?
                        .parse()
                        .ok();
                    match (&mut found, in_t38) {
                        (Some((_, m)), true) => {
                            if let Some(ip) = ip {
                                m.remote.set_ip(ip);
                            }
                        }
                        _ if lines.is_empty() => session_ip = ip,
                        _ => {}
                    }
                }
                "m" => {
                    lines.push(value.into());
                    let f: Vec<&str> = value.split_whitespace().collect();
                    in_t38 = found.is_none()
                        && f.first() == Some(&"image")
                        && f.get(2).is_some_and(|p| p.eq_ignore_ascii_case("udptl"))
                        && f.get(3).is_some_and(|p| p.eq_ignore_ascii_case("t38"));
                    let port: u16 = f.get(1).and_then(|p| p.parse().ok()).unwrap_or(0);
                    if in_t38 && port != 0 {
                        found = Some((
                            lines.len() - 1,
                            T38Media {
                                remote: SocketAddr::new(
                                    session_ip.unwrap_or(IpAddr::V4(Ipv4Addr::UNSPECIFIED)),
                                    port,
                                ),
                                version: 0,
                                max_bit_rate: 14400,
                                max_datagram: 72,
                                redundancy: T38Redundancy::None,
                                transferred_tcf: true,
                            },
                        ));
                    } else {
                        in_t38 = false;
                    }
                }
                "a" if in_t38 => {
                    let Some((_, m)) = found.as_mut() else {
                        continue;
                    };
                    let (attr, arg) = value.split_once(':').unwrap_or((value, ""));
                    let arg = arg.trim();
                    match attr.to_ascii_lowercase().as_str() {
                        "t38faxversion" => m.version = arg.parse().unwrap_or(0),
                        "t38maxbitrate" => m.max_bit_rate = arg.parse().unwrap_or(14400),
                        "t38faxmaxdatagram" => m.max_datagram = arg.parse().unwrap_or(72),
                        "t38faxratemanagement" => {
                            m.transferred_tcf = arg.eq_ignore_ascii_case("transferredTCF")
                        }
                        "t38faxudpec" => {
                            m.redundancy = if arg.eq_ignore_ascii_case("t38UDPNoEC") {
                                T38Redundancy::None
                            } else {
                                // FEC is answered with redundancy, which
                                // every gateway also takes.
                                T38Redundancy::Redundancy
                            }
                        }
                        _ => {}
                    }
                }
                _ => {}
            }
        }
        let (index, media) = found?;
        Some(T38Offer {
            media,
            lines,
            index,
        })
    }

    /// Our answer: T.38 at `local`, at most version 0 and 14400 bit/s, and
    /// every other stream refused.
    pub fn answer(&self, local: SocketAddr, session_id: u64, version: u64) -> (String, T38Media) {
        let media = T38Media {
            version: 0,
            max_bit_rate: self.media.max_bit_rate.min(14400),
            ..self.media
        };
        let mut s = session(local.ip(), session_id, version);
        for (i, line) in self.lines.iter().enumerate() {
            if i == self.index {
                let _ = write!(
                    s,
                    "m=image {} udptl t38\r\n\
                     a=T38FaxVersion:{}\r\n\
                     a=T38MaxBitRate:{}\r\n\
                     a=T38FaxRateManagement:{}\r\n\
                     a=T38FaxMaxBuffer:{}\r\n\
                     a=T38FaxMaxDatagram:{}\r\n\
                     a=T38FaxUdpEC:{}\r\n",
                    local.port(),
                    media.version,
                    media.max_bit_rate,
                    if media.transferred_tcf {
                        "transferredTCF"
                    } else {
                        "localTCF"
                    },
                    media.max_datagram.max(72) as u32 * 4,
                    media.max_datagram,
                    match media.redundancy {
                        T38Redundancy::None => "t38UDPNoEC",
                        T38Redundancy::Redundancy => "t38UDPRedundancy",
                    }
                );
            } else {
                s.push_str(&refused(line));
            }
        }
        (s, media)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ASTERISK: &str = "v=0\r\no=- 1 3 IN IP4 198.51.100.1\r\ns=Asterisk\r\nc=IN IP4 198.51.100.1\r\nt=0 0\r\n\
        m=audio 0 RTP/AVP 0\r\n\
        m=image 4000 udptl t38\r\nc=IN IP4 198.51.100.2\r\na=T38FaxVersion:0\r\na=T38MaxBitRate:9600\r\n\
        a=T38FaxRateManagement:transferredTCF\r\na=T38FaxMaxBuffer:400\r\na=T38FaxMaxDatagram:400\r\na=T38FaxUdpEC:t38UDPFEC\r\n";

    #[test]
    fn offer_and_answer() {
        let o = T38Offer::parse(ASTERISK).unwrap();
        assert_eq!(o.index, 1);
        assert_eq!(o.media.remote, "198.51.100.2:4000".parse().unwrap());
        assert_eq!(o.media.max_bit_rate, 9600);
        assert_eq!(o.media.redundancy, T38Redundancy::Redundancy);
        let (sdp, m) = o.answer("192.0.2.5:16384".parse().unwrap(), 7, 2);
        assert_eq!(m.max_datagram, 400);
        assert!(sdp.contains("m=audio 0 RTP/AVP 0\r\nm=image 16384 udptl t38\r\n"));
        assert!(sdp.contains("a=T38FaxUdpEC:t38UDPRedundancy\r\n"));
        assert!(T38Offer::parse("v=0\r\nm=audio 4000 RTP/AVP 0\r\n").is_none());
    }

    #[test]
    fn our_offer_parses() {
        let o = T38Offer::parse(&offer("192.0.2.5:16384".parse().unwrap(), 7, 3)).unwrap();
        assert_eq!(o.media.remote, "192.0.2.5:16384".parse().unwrap());
        assert_eq!(o.media.max_datagram, 400);
        assert!(o.media.transferred_tcf);
        assert_eq!(o.media.redundancy, T38Redundancy::Redundancy);
        let v6 = offer("[2001:db8::5]:16384".parse().unwrap(), 7, 3);
        assert!(v6.contains("c=IN IP6 2001:db8::5\r\n"));
        let o = T38Offer::parse(&v6).unwrap();
        assert_eq!(o.media.remote, "[2001:db8::5]:16384".parse().unwrap());
    }
}
