//! Caller ID messages: the multiple data message format (MDMF) that Bell
//! 202 (GR-30-CORE) and ETSI EN 300 659-3 FSK share.

use heapless::Vec;
use opendeskphone_fxs::CallerId;

/// The message bytes, with the checksum.
pub type Message = Vec<u8, 80>;

const CALL_SETUP: u8 = 0x80;
const DATE_TIME: u8 = 0x01;
const NUMBER: u8 = 0x02;
const NUMBER_ABSENT: u8 = 0x04;
const NAME: u8 = 0x07;
const NAME_ABSENT: u8 = 0x08;
/// "Out of area", for an absent number or name.
const UNAVAILABLE: u8 = b'O';
const MAX_NUMBER: usize = 20;
const MAX_NAME: usize = 15;

pub fn message(cid: &CallerId) -> Message {
    let mut body: Vec<u8, 64> = Vec::new();
    let mut param = |kind: u8, value: &[u8]| {
        let _ = body.push(kind);
        let _ = body.push(value.len() as u8);
        let _ = body.extend_from_slice(value);
    };
    if let Some((month, day, hour, minute)) = cid.time {
        let mut digits = [0u8; 8];
        for (i, v) in [month, day, hour, minute].into_iter().enumerate() {
            digits[2 * i] = b'0' + v / 10 % 10;
            digits[2 * i + 1] = b'0' + v % 10;
        }
        param(DATE_TIME, &digits);
    }
    let printable = |s: &str, max: usize| -> Vec<u8, 20> {
        s.bytes()
            .filter(|b| (0x20..0x7F).contains(b))
            .take(max)
            .collect()
    };
    let number = printable(cid.number, MAX_NUMBER);
    if number.is_empty() {
        param(NUMBER_ABSENT, &[UNAVAILABLE]);
    } else {
        param(NUMBER, &number);
    }
    let name = printable(cid.name, MAX_NAME);
    if name.is_empty() {
        param(NAME_ABSENT, &[UNAVAILABLE]);
    } else {
        param(NAME, &name);
    }
    let mut out = Message::new();
    let _ = out.push(CALL_SETUP);
    let _ = out.push(body.len() as u8);
    let _ = out.extend_from_slice(&body);
    let sum = out.iter().fold(0u8, |s, b| s.wrapping_add(*b));
    let _ = out.push(sum.wrapping_neg());
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn full_message() {
        let m = message(&CallerId {
            number: "5551234",
            name: "ALICE",
            time: Some((12, 6, 9, 5)),
        });
        assert_eq!(&m[..4], &[0x80, 26, DATE_TIME, 8]);
        assert_eq!(&m[4..12], b"12060905");
        assert_eq!(&m[12..14], &[NUMBER, 7]);
        assert_eq!(&m[21..23], &[NAME, 5]);
        assert_eq!(m.iter().fold(0u8, |s, b| s.wrapping_add(*b)), 0);
    }

    #[test]
    fn absent_fields() {
        let m = message(&CallerId {
            number: "",
            name: "",
            time: None,
        });
        assert_eq!(
            &m[..8],
            &[0x80, 6, NUMBER_ABSENT, 1, b'O', NAME_ABSENT, 1, b'O']
        );
    }
}
