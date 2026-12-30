//! The Grandstream factory record (`HT_FACTORYPARA` in the GPL kernel's
//! `include/provision.h`), at flash [`OFFSET`].  Little-endian 16-bit
//! words:
//!
//! ```text
//! 0   length      u32, bytes covered by the checksum
//! 4   checksum    makes the sum of the `length` bytes, read as big-endian
//!                 16-bit words, 0
//! 6   mac[6]      the LAN port's, bytes in wire order; see [`wan_mac`]
//! 12  hw_model    the model key, on records without a part number
//! 14  RevID[4][2]
//! 30  struct_ver  0xAA55, 0xBBCC, 0xAC5B, or 0xBAC5: a part number follows
//! 32  part number ASCII, NUL padded, 12 bytes
//! ```

use crate::gs::{self, ImageHeader, Model};

/// The record's flash offset.
pub const OFFSET: u32 = 0x01_2000;
/// The record's sector.
pub const SIZE: u32 = 0x2000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Factory {
    pub mac: [u8; 6],
    /// The model key: of the model whose part number the record carries,
    /// 0 when no model's matches, or `hw_model` on a record without a part
    /// number.
    pub key: u16,
    part_number: [u8; 12],
}

impl Factory {
    /// The part number, empty on records that carry none.
    pub fn part_number(&self) -> &str {
        let n = self.part_number.iter().position(|&c| c == 0).unwrap_or(12);
        core::str::from_utf8(&self.part_number[..n]).unwrap_or("")
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FactoryError {
    Length(u32),
    Checksum,
}

impl core::fmt::Display for FactoryError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            FactoryError::Length(n) => write!(f, "factory record length {n} is invalid"),
            FactoryError::Checksum => f.write_str("factory record checksum mismatch"),
        }
    }
}

const PART_NUMBER_VERSIONS: [u16; 4] = [0xAA55, 0xBBCC, 0xAC5B, 0xBAC5];

/// Parses the record from the start of its sector.
pub fn factory_record(sector: &[u8]) -> Result<Factory, FactoryError> {
    let length = u32::from_le_bytes(
        sector
            .get(..4)
            .ok_or(FactoryError::Length(0))?
            .try_into()
            .unwrap(),
    );
    let len = length as usize;
    if len < 32 || !len.is_multiple_of(2) || len > sector.len() {
        return Err(FactoryError::Length(length));
    }
    let rec = &sector[..len];
    let sum = rec.chunks(2).fold(0u16, |s, w| {
        s.wrapping_add(u16::from_be_bytes([w[0], w[1]]))
    });
    if sum != 0 {
        return Err(FactoryError::Checksum);
    }
    let mut part_number = [0; 12];
    let struct_ver = u16::from_le_bytes([rec[30], rec[31]]);
    let key = if PART_NUMBER_VERSIONS.contains(&struct_ver) && len >= 44 {
        part_number.copy_from_slice(&rec[32..44]);
        Model::from_part_number(&part_number).map_or(0, |m| m.key)
    } else {
        u16::from_le_bytes([rec[12], rec[13]])
    };
    Ok(Factory {
        mac: rec[6..12].try_into().unwrap(),
        key,
        part_number,
    })
}

/// The WAN port's MAC address under stock firmware, the one after the
/// factory record's.
pub fn wan_mac(factory: [u8; 6]) -> [u8; 6] {
    let mut n = [0; 8];
    n[2..].copy_from_slice(&factory);
    let n = u64::from_be_bytes(n) + 1;
    n.to_be_bytes()[2..].try_into().unwrap()
}

/// The board's model key: the factory record's, or, when the record does
/// not check out, the key in `core_trailer`, the last 32 bytes of the core
/// partition, where the stock installer and odp-smol write the plaintext
/// header of the image they install.  `None` when neither holds a key.
pub fn model_key(record: &Result<Factory, FactoryError>, core_trailer: &[u8]) -> Option<u16> {
    if let Ok(f) = record {
        return Some(f.key);
    }
    let h = ImageHeader::from_bytes(core_trailer.try_into().ok()?);
    (h.signature == gs::SIGNATURE && h.id == gs::ID_CORE).then_some(h.model_key)
}

#[cfg(test)]
mod tests {
    use super::*;

    const MAC: [u8; 6] = [0x00, 0x0b, 0x82, 0x00, 0x00, 0x01];

    /// Sets the checksum word so the record sums to 0.
    fn seal(r: &mut [u8]) {
        r[4..6].fill(0);
        let sum = r.chunks(2).fold(0u16, |s, w| {
            s.wrapping_add(u16::from_be_bytes([w[0], w[1]]))
        });
        r[4..6].copy_from_slice(&sum.wrapping_neg().to_be_bytes());
    }

    /// A record with `hw_model` 0xFF32, and the part number when
    /// `part_number` is `Some`.
    fn record(part_number: Option<&[u8]>) -> [u8; 0x56] {
        let mut r = [0u8; 0x56];
        r[..4].copy_from_slice(&0x56u32.to_le_bytes());
        r[6..12].copy_from_slice(&MAC);
        r[12..14].copy_from_slice(&0xFF32u16.to_le_bytes());
        if let Some(p) = part_number {
            r[30..32].copy_from_slice(&0xAA55u16.to_le_bytes());
            r[32..32 + p.len()].copy_from_slice(p);
        }
        seal(&mut r);
        r
    }

    fn trailer(key: u16) -> [u8; gs::HEADER_LEN] {
        ImageHeader {
            signature: gs::SIGNATURE,
            version: 0,
            size: 0xA_0000,
            size_used: 0,
            id: gs::ID_CORE,
            checksum: 0,
            year: 0,
            month: 0,
            day: 0,
            hour: 0,
            minute: 0,
            model_key: key,
            fw_ver_mask: 3,
            reserved: 0,
        }
        .to_bytes()
    }

    #[test]
    fn key_from_the_part_number() {
        let mut sector = [0xFF; 0x2000];
        sector[..0x56].copy_from_slice(&record(Some(b"96612004A2")));
        let f = factory_record(&sector).unwrap();
        assert_eq!(f.mac, MAC);
        assert_eq!(f.key, 0xFF40, "the part number, not hw_model");
        assert_eq!(f.part_number(), "96612004A2");
        let f = factory_record(&record(Some(b"96600010A2"))).unwrap();
        assert_eq!(f.key, 0, "no model's part number");
    }

    #[test]
    fn wan_mac_carries() {
        assert_eq!(
            wan_mac([0, 0x0b, 0x82, 0, 0, 0xff]),
            [0, 0x0b, 0x82, 0, 1, 0]
        );
    }

    #[test]
    fn key_from_hw_model() {
        let f = factory_record(&record(None)).unwrap();
        assert_eq!((f.key, f.part_number()), (0xFF32, ""));
    }

    #[test]
    fn rejects_bad_records() {
        let mut r = record(Some(b"96100006"));
        r[40] ^= 1;
        assert_eq!(factory_record(&r), Err(FactoryError::Checksum));
        assert_eq!(
            factory_record(&[0xFF; 0x2000]),
            Err(FactoryError::Length(u32::MAX))
        );
    }

    #[test]
    fn key_from_the_core_trailer() {
        let good = factory_record(&record(Some(b"96100007")));
        assert_eq!(model_key(&good, &trailer(0xFF41)), Some(0xFF33));
        let bad = Err(FactoryError::Checksum);
        assert_eq!(model_key(&bad, &trailer(0xFF41)), Some(0xFF41));
        assert_eq!(model_key(&bad, &[0xFF; gs::HEADER_LEN]), None);
        let mut base = trailer(0xFF41);
        base[16..18].copy_from_slice(&gs::ID_BASE.to_le_bytes());
        assert_eq!(model_key(&bad, &base), None);
    }
}
