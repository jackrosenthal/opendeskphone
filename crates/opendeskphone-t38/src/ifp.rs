//! IFP packets (ITU-T T.38 clause 7): T.30 indicators and T.30 data, in
//! the aligned PER encoding of T.38's ASN.1.  The V.8, V.34, and V.33
//! extensions of version 1 and later are not sent, and are read as
//! unknown.

use alloc::vec::Vec;

/// A T.30 indicator (`Type-of-msg` t30-indicator).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Indicator {
    NoSignal,
    Cng,
    Ced,
    V21Preamble,
    V27_2400Training,
    V27_4800Training,
    V29_7200Training,
    V29_9600Training,
    V17_7200Short,
    V17_7200Long,
    V17_9600Short,
    V17_9600Long,
    V17_12000Short,
    V17_12000Long,
    V17_14400Short,
    V17_14400Long,
}

const INDICATORS: [Indicator; 16] = [
    Indicator::NoSignal,
    Indicator::Cng,
    Indicator::Ced,
    Indicator::V21Preamble,
    Indicator::V27_2400Training,
    Indicator::V27_4800Training,
    Indicator::V29_7200Training,
    Indicator::V29_9600Training,
    Indicator::V17_7200Short,
    Indicator::V17_7200Long,
    Indicator::V17_9600Short,
    Indicator::V17_9600Long,
    Indicator::V17_12000Short,
    Indicator::V17_12000Long,
    Indicator::V17_14400Short,
    Indicator::V17_14400Long,
];

/// The modulation of T.30 data (`Type-of-msg` t30-data), V.21 to V.17.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Modulation {
    V21,
    V27_2400,
    V27_4800,
    V29_7200,
    V29_9600,
    V17_7200,
    V17_9600,
    V17_12000,
    V17_14400,
}

const MODULATIONS: [Modulation; 9] = [
    Modulation::V21,
    Modulation::V27_2400,
    Modulation::V27_4800,
    Modulation::V29_7200,
    Modulation::V29_9600,
    Modulation::V17_7200,
    Modulation::V17_9600,
    Modulation::V17_12000,
    Modulation::V17_14400,
];

impl Modulation {
    pub fn bit_rate(self) -> u32 {
        match self {
            Modulation::V21 => 300,
            Modulation::V27_2400 => 2400,
            Modulation::V27_4800 => 4800,
            Modulation::V29_7200 | Modulation::V17_7200 => 7200,
            Modulation::V29_9600 | Modulation::V17_9600 => 9600,
            Modulation::V17_12000 => 12000,
            Modulation::V17_14400 => 14400,
        }
    }

    pub fn is_v17(self) -> bool {
        matches!(
            self,
            Modulation::V17_7200
                | Modulation::V17_9600
                | Modulation::V17_12000
                | Modulation::V17_14400
        )
    }

    /// The indicator of this modulation's start; `long` picks V.17's long
    /// training.
    pub fn indicator(self, long: bool) -> Indicator {
        use Indicator as I;
        match (self, long) {
            (Modulation::V21, _) => I::V21Preamble,
            (Modulation::V27_2400, _) => I::V27_2400Training,
            (Modulation::V27_4800, _) => I::V27_4800Training,
            (Modulation::V29_7200, _) => I::V29_7200Training,
            (Modulation::V29_9600, _) => I::V29_9600Training,
            (Modulation::V17_7200, false) => I::V17_7200Short,
            (Modulation::V17_7200, true) => I::V17_7200Long,
            (Modulation::V17_9600, false) => I::V17_9600Short,
            (Modulation::V17_9600, true) => I::V17_9600Long,
            (Modulation::V17_12000, false) => I::V17_12000Short,
            (Modulation::V17_12000, true) => I::V17_12000Long,
            (Modulation::V17_14400, false) => I::V17_14400Short,
            (Modulation::V17_14400, true) => I::V17_14400Long,
        }
    }
}

impl Indicator {
    /// The modulation that the indicator starts, and V.17's long training.
    pub fn modulation(self) -> Option<(Modulation, bool)> {
        use Indicator as I;
        let m = match self {
            I::NoSignal | I::Cng | I::Ced => return None,
            I::V21Preamble => (Modulation::V21, false),
            I::V27_2400Training => (Modulation::V27_2400, false),
            I::V27_4800Training => (Modulation::V27_4800, false),
            I::V29_7200Training => (Modulation::V29_7200, false),
            I::V29_9600Training => (Modulation::V29_9600, false),
            I::V17_7200Short => (Modulation::V17_7200, false),
            I::V17_7200Long => (Modulation::V17_7200, true),
            I::V17_9600Short => (Modulation::V17_9600, false),
            I::V17_9600Long => (Modulation::V17_9600, true),
            I::V17_12000Short => (Modulation::V17_12000, false),
            I::V17_12000Long => (Modulation::V17_12000, true),
            I::V17_14400Short => (Modulation::V17_14400, false),
            I::V17_14400Long => (Modulation::V17_14400, true),
        };
        Some(m)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FieldType {
    HdlcData,
    HdlcSigEnd,
    HdlcFcsOk,
    HdlcFcsBad,
    HdlcFcsOkSigEnd,
    HdlcFcsBadSigEnd,
    T4NonEcmData,
    T4NonEcmSigEnd,
}

const FIELD_TYPES: [FieldType; 8] = [
    FieldType::HdlcData,
    FieldType::HdlcSigEnd,
    FieldType::HdlcFcsOk,
    FieldType::HdlcFcsBad,
    FieldType::HdlcFcsOkSigEnd,
    FieldType::HdlcFcsBadSigEnd,
    FieldType::T4NonEcmData,
    FieldType::T4NonEcmSigEnd,
];

/// A field of T.30 data; the bytes go first bit on the line in the most
/// significant bit, as T.38 sends them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Field<'a> {
    pub kind: FieldType,
    pub data: &'a [u8],
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Ifp<'a> {
    Indicator(Indicator),
    Data(Modulation, Vec<Field<'a>>),
}

#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    Malformed,
    /// A type of version 1 or later that the gateway does not take.
    Unknown,
}

fn index<T: PartialEq + Copy>(all: &[T], v: T) -> u8 {
    all.iter().position(|x| *x == v).unwrap_or(0) as u8
}

/// Encodes `ifp` for T.38 `version` (0 or later).
pub fn encode(ifp: &Ifp<'_>, version: u8) -> Vec<u8> {
    let mut out = Vec::new();
    match ifp {
        Ifp::Indicator(i) => out.push(index(&INDICATORS, *i) << 1),
        Ifp::Data(m, fields) => {
            let present = if fields.is_empty() { 0 } else { 0x80 };
            out.push(present | 0x40 | index(&MODULATIONS, *m) << 1);
            if fields.is_empty() {
                return out;
            }
            // Fewer than 128 fields: a one-octet count.
            out.push(fields.len() as u8);
            for f in fields {
                let has = u8::from(!f.data.is_empty()) << 7;
                let kind = index(&FIELD_TYPES, f.kind);
                out.push(if version == 0 {
                    has | kind << 4
                } else {
                    has | kind << 3
                });
                if !f.data.is_empty() {
                    let n = f.data.len() - 1;
                    out.push((n >> 8) as u8);
                    out.push(n as u8);
                    out.extend_from_slice(f.data);
                }
            }
        }
    }
    out
}

pub fn decode(buf: &[u8], version: u8) -> Result<Ifp<'_>, Error> {
    let b0 = *buf.first().ok_or(Error::Malformed)?;
    let present = b0 & 0x80 != 0;
    if b0 & 0x20 != 0 {
        return Err(Error::Unknown);
    }
    let code = usize::from(b0 >> 1 & 0xF);
    if b0 & 0x40 == 0 {
        if present {
            return Err(Error::Malformed);
        }
        return Ok(Ifp::Indicator(INDICATORS[code]));
    }
    let m = *MODULATIONS.get(code).ok_or(Error::Unknown)?;
    let mut fields = Vec::new();
    if !present {
        return Ok(Ifp::Data(m, fields));
    }
    let mut rest = &buf[1..];
    let mut take = |n: usize| {
        let (head, tail) = rest.split_at_checked(n).ok_or(Error::Malformed)?;
        rest = tail;
        Ok::<&[u8], Error>(head)
    };
    let count = take(1)?[0];
    if count & 0x80 != 0 {
        return Err(Error::Unknown);
    }
    for _ in 0..count {
        let f = take(1)?[0];
        let kind = if version == 0 {
            usize::from(f >> 4 & 7)
        } else {
            if f & 0x40 != 0 {
                return Err(Error::Unknown);
            }
            usize::from(f >> 3 & 7)
        };
        let data = if f & 0x80 != 0 {
            let n = take(2)?;
            take((usize::from(n[0]) << 8 | usize::from(n[1])) + 1)?
        } else {
            &[]
        };
        fields.push(Field {
            kind: FIELD_TYPES[kind],
            data,
        });
    }
    Ok(Ifp::Data(m, fields))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip() {
        let data = [0x12; 3];
        let fields = alloc::vec![
            Field {
                kind: FieldType::HdlcData,
                data: &data,
            },
            Field {
                kind: FieldType::HdlcFcsOkSigEnd,
                data: &[],
            },
        ];
        for version in [0, 2] {
            let ifp = Ifp::Data(Modulation::V17_14400, fields.clone());
            assert_eq!(decode(&encode(&ifp, version), version), Ok(ifp));
        }
        // Version 0's field type sits one bit higher than later versions'.
        let v0 = encode(&Ifp::Data(Modulation::V21, fields[1..].to_vec()), 0);
        assert_eq!(v0, [0xC0, 1, 0x40]);
        let v2 = encode(&Ifp::Data(Modulation::V21, fields[1..].to_vec()), 2);
        assert_eq!(v2, [0xC0, 1, 0x20]);
        let ind = Ifp::Indicator(Indicator::V17_9600Long);
        assert_eq!(encode(&ind, 0), [11 << 1]);
        assert_eq!(decode(&[11 << 1], 0), Ok(ind));
        assert_eq!(decode(&[0x20, 0], 2), Err(Error::Unknown));
        assert_eq!(decode(&[0xC0, 1, 0x80, 0, 5], 0), Err(Error::Malformed));
    }
}
