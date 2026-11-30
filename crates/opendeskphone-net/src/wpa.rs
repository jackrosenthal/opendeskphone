//! WPA2-Personal for a station: the PSK, the RSN element, and the 4-way
//! and group key handshakes of IEEE 802.11-2020 12.7, with CCMP as the
//! pairwise cipher.

use hmac::{Hmac, KeyInit, Mac};
use sha1::Sha1;

use crate::state::ScanSecurity;
use crate::sys::MacAddr;

pub const CIPHER_TKIP: u32 = 0x000f_ac02;
pub const CIPHER_CCMP: u32 = 0x000f_ac04;
pub const AKM_PSK: u32 = 0x000f_ac02;

/// Element IDs.
pub const EID_SSID: u8 = 0;
pub const EID_RSN: u8 = 48;
pub const EID_VENDOR: u8 = 221;
const WPA_OUI_TYPE: [u8; 4] = [0x00, 0x50, 0xf2, 0x01];

/// RSN capabilities: management frame protection required.
const RSN_CAP_MFPR: u16 = 1 << 6;

// Key Information bits.
const KI_VERSION_AES: u16 = 2;
const KI_VERSION_MASK: u16 = 7;
const KI_PAIRWISE: u16 = 1 << 3;
const KI_INSTALL: u16 = 1 << 6;
const KI_ACK: u16 = 1 << 7;
const KI_MIC: u16 = 1 << 8;
const KI_SECURE: u16 = 1 << 9;
const KI_ERROR: u16 = 1 << 10;
const KI_REQUEST: u16 = 1 << 11;
const KI_ENCRYPTED: u16 = 1 << 12;

const EAPOL_KEY: u8 = 3;
const DESC_RSN: u8 = 2;
/// The EAPOL header and the fixed part of the key descriptor.
const KEY_HDR: usize = 99;
const MIC_AT: usize = 81;

/// The elements of a frame body: `(id, data)`.
pub fn elements(mut b: &[u8]) -> impl Iterator<Item = (u8, &[u8])> {
    std::iter::from_fn(move || {
        if b.len() < 2 || b.len() < 2 + b[1] as usize {
            return None;
        }
        let (id, len) = (b[0], b[1] as usize);
        let data = &b[2..2 + len];
        b = &b[2 + len..];
        Some((id, data))
    })
}

/// A parsed RSN element.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Rsn {
    pub group: u32,
    pub pairwise: Vec<u32>,
    pub akm: Vec<u32>,
    pub caps: u16,
}

/// Parse the body of an RSN element.  Absent trailing fields take the
/// defaults of 9.4.2.24: CCMP ciphers and 802.1X.
pub fn parse_rsn(b: &[u8]) -> Option<Rsn> {
    if b.len() < 2 || u16::from_le_bytes([b[0], b[1]]) != 1 {
        return None;
    }
    let suite = |s: &[u8]| u32::from_be_bytes([s[0], s[1], s[2], s[3]]);
    let mut p = &b[2..];
    let group = if p.len() >= 4 {
        let g = suite(p);
        p = &p[4..];
        g
    } else {
        CIPHER_CCMP
    };
    let list = |p: &mut &[u8], default: u32| -> Option<Vec<u32>> {
        if p.len() < 2 {
            return Some(vec![default]);
        }
        let n = u16::from_le_bytes([p[0], p[1]]) as usize;
        if p.len() < 2 + 4 * n {
            return None;
        }
        let v = p[2..2 + 4 * n].chunks(4).map(suite).collect();
        *p = &p[2 + 4 * n..];
        Some(v)
    };
    let pairwise = list(&mut p, CIPHER_CCMP)?;
    let akm = list(&mut p, 0x000f_ac01)?;
    let caps = if p.len() >= 2 {
        u16::from_le_bytes([p[0], p[1]])
    } else {
        0
    };
    Some(Rsn {
        group,
        pairwise,
        akm,
        caps,
    })
}

impl Rsn {
    /// The network can be joined with WPA2-PSK and CCMP.
    pub fn supported(&self) -> bool {
        self.pairwise.contains(&CIPHER_CCMP)
            && self.akm.contains(&AKM_PSK)
            && matches!(self.group, CIPHER_CCMP | CIPHER_TKIP)
            && self.caps & RSN_CAP_MFPR == 0
    }
}

/// How a BSS with these elements and this privacy capability is secured.
pub fn classify(ies: &[u8], privacy: bool) -> ScanSecurity {
    let mut rsn = None;
    let mut wpa = false;
    for (id, data) in elements(ies) {
        match id {
            EID_RSN => rsn = Some(parse_rsn(data)),
            EID_VENDOR if data.starts_with(&WPA_OUI_TYPE) => wpa = true,
            _ => {}
        }
    }
    match rsn {
        Some(Some(r)) if r.supported() => ScanSecurity::Wpa2Psk,
        Some(_) => ScanSecurity::Unsupported,
        None if wpa || privacy => ScanSecurity::Unsupported,
        None => ScanSecurity::Open,
    }
}

/// The RSN element a station sends: CCMP, PSK, and the network's group
/// cipher.
pub fn station_rsn(group: u32) -> Vec<u8> {
    let mut v = vec![EID_RSN, 20, 1, 0];
    v.extend_from_slice(&group.to_be_bytes());
    v.extend_from_slice(&[1, 0]);
    v.extend_from_slice(&CIPHER_CCMP.to_be_bytes());
    v.extend_from_slice(&[1, 0]);
    v.extend_from_slice(&AKM_PSK.to_be_bytes());
    v.extend_from_slice(&[0, 0]);
    v
}

/// The PMK for a passphrase of 8 to 63 characters, or for a PSK given as
/// 64 hexadecimal digits.
pub fn pmk(passphrase: &str, ssid: &[u8]) -> Option<[u8; 32]> {
    let mut out = [0u8; 32];
    if passphrase.len() == 64 {
        for (o, pair) in out.iter_mut().zip(passphrase.as_bytes().chunks(2)) {
            *o = u8::from_str_radix(std::str::from_utf8(pair).ok()?, 16).ok()?;
        }
        return Some(out);
    }
    if !(8..=63).contains(&passphrase.len()) || !passphrase.bytes().all(|b| (32..=126).contains(&b))
    {
        return None;
    }
    pbkdf2::pbkdf2_hmac::<Sha1>(passphrase.as_bytes(), ssid, 4096, &mut out);
    Some(out)
}

fn hmac_sha1(key: &[u8], parts: &[&[u8]]) -> [u8; 20] {
    let mut m = <Hmac<Sha1>>::new_from_slice(key).expect("HMAC takes any key length");
    for p in parts {
        m.update(p);
    }
    m.finalize().into_bytes().into()
}

/// PRF-n of 12.7.1.2.
fn prf(key: &[u8], label: &[u8], data: &[u8], out: &mut [u8]) {
    for (i, chunk) in out.chunks_mut(20).enumerate() {
        let h = hmac_sha1(key, &[label, &[0], data, &[i as u8]]);
        chunk.copy_from_slice(&h[..chunk.len()]);
    }
}

/// The PTK for CCMP.
#[derive(Clone, PartialEq, Eq)]
pub struct Ptk {
    pub kck: [u8; 16],
    pub kek: [u8; 16],
    pub tk: [u8; 16],
}

impl std::fmt::Debug for Ptk {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Ptk(..)")
    }
}

pub fn derive_ptk(
    pmk: &[u8; 32],
    aa: MacAddr,
    spa: MacAddr,
    anonce: &[u8; 32],
    snonce: &[u8; 32],
) -> Ptk {
    let mut data = Vec::with_capacity(76);
    let (a, s) = (aa.0, spa.0);
    data.extend_from_slice(a.min(s).as_slice());
    data.extend_from_slice(a.max(s).as_slice());
    data.extend_from_slice(anonce.min(snonce));
    data.extend_from_slice(anonce.max(snonce));
    let mut out = [0u8; 48];
    prf(pmk, b"Pairwise key expansion", &data, &mut out);
    let mut p = Ptk {
        kck: [0; 16],
        kek: [0; 16],
        tk: [0; 16],
    };
    p.kck.copy_from_slice(&out[..16]);
    p.kek.copy_from_slice(&out[16..32]);
    p.tk.copy_from_slice(&out[32..]);
    p
}

fn mic(kck: &[u8; 16], frame: &[u8]) -> [u8; 16] {
    let h = hmac_sha1(kck, &[&frame[..MIC_AT], &[0; 16], &frame[MIC_AT + 16..]]);
    let mut m = [0u8; 16];
    m.copy_from_slice(&h[..16]);
    m
}

/// AES key unwrap (RFC 3394) of EAPOL-Key data.
fn unwrap_key_data(kek: &[u8; 16], data: &[u8]) -> Option<Vec<u8>> {
    if data.len() < 24 || !data.len().is_multiple_of(8) {
        return None;
    }
    let kw = aes_kw::KwAes128::new(kek.into());
    let mut out = vec![0u8; data.len() - 8];
    kw.unwrap_key(data, &mut out).ok()?;
    Some(out)
}

/// A group key to install.
#[derive(Clone, PartialEq, Eq)]
pub struct Gtk {
    pub index: u8,
    pub cipher: u32,
    pub key: Vec<u8>,
    /// The receive sequence counter, least significant octet first.
    pub rsc: [u8; 6],
}

impl std::fmt::Debug for Gtk {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Gtk({})", self.index)
    }
}

/// Why a frame was dropped.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reject {
    /// Not an RSN EAPOL-Key frame of a kind a station handles.
    Ignored,
    Malformed,
    /// The replay counter did not advance.
    Replay,
    /// The MIC did not verify: the PMK is wrong, or the frame was forged.
    Mic,
    /// The access point's RSN element in message 3 differs from its beacon.
    RsnMismatch,
}

/// What to do after a frame.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Step {
    /// An EAPOL frame to send to the authenticator.
    pub reply: Option<Vec<u8>>,
    /// A pairwise CCMP key to install, when it differs from the one in use.
    pub pairwise: Option<[u8; 16]>,
    /// A group key to install, when it differs from the one in use.
    pub group: Option<Gtk>,
    /// The 4-way handshake completed with this frame.
    pub complete: bool,
}

struct Key<'a> {
    info: u16,
    replay: u64,
    nonce: [u8; 32],
    rsc: [u8; 6],
    mic: [u8; 16],
    data: &'a [u8],
}

fn parse_key(f: &[u8]) -> Result<Key<'_>, Reject> {
    if f.len() < 5 || f[1] != EAPOL_KEY || f[4] != DESC_RSN {
        return Err(Reject::Ignored);
    }
    let body = u16::from_be_bytes([f[2], f[3]]) as usize;
    if f.len() < KEY_HDR || f.len() < 4 + body || 4 + body < KEY_HDR {
        return Err(Reject::Malformed);
    }
    let f = &f[..4 + body];
    let data_len = u16::from_be_bytes([f[97], f[98]]) as usize;
    if KEY_HDR + data_len != f.len() {
        return Err(Reject::Malformed);
    }
    let info = u16::from_be_bytes([f[5], f[6]]);
    if info & KI_VERSION_MASK != KI_VERSION_AES || info & (KI_REQUEST | KI_ERROR) != 0 {
        return Err(Reject::Ignored);
    }
    let mut k = Key {
        info,
        replay: u64::from_be_bytes(f[9..17].try_into().unwrap()),
        nonce: [0; 32],
        rsc: [0; 6],
        mic: [0; 16],
        data: &f[KEY_HDR..],
    };
    k.nonce.copy_from_slice(&f[17..49]);
    k.rsc.copy_from_slice(&f[65..71]);
    k.mic.copy_from_slice(&f[MIC_AT..MIC_AT + 16]);
    Ok(k)
}

/// An EAPOL-Key frame from the station, MIC included when `kck` is given.
fn build_key(info: u16, replay: u64, nonce: &[u8; 32], data: &[u8], kck: &[u8; 16]) -> Vec<u8> {
    let body = KEY_HDR - 4 + data.len();
    let mut f = Vec::with_capacity(4 + body);
    f.extend_from_slice(&[1, EAPOL_KEY]);
    f.extend_from_slice(&(body as u16).to_be_bytes());
    f.push(DESC_RSN);
    f.extend_from_slice(&info.to_be_bytes());
    f.extend_from_slice(&[0, 0]);
    f.extend_from_slice(&replay.to_be_bytes());
    f.extend_from_slice(nonce);
    f.resize(MIC_AT + 16, 0);
    f.extend_from_slice(&(data.len() as u16).to_be_bytes());
    f.extend_from_slice(data);
    let m = mic(kck, &f);
    f[MIC_AT..MIC_AT + 16].copy_from_slice(&m);
    f
}

/// The GTK KDE (12.7.2) and the AP's RSN element in decrypted key data.
fn parse_key_data(
    d: &[u8],
    group_cipher: u32,
    rsc: [u8; 6],
) -> Result<(Option<Gtk>, Option<&[u8]>), Reject> {
    let mut gtk = None;
    let mut rsn = None;
    let mut p = d;
    while p.len() >= 2 {
        // Padding: 0xdd followed by zeros.
        if p[0] == EID_VENDOR && p[1] == 0 {
            break;
        }
        let len = p[1] as usize;
        if p.len() < 2 + len {
            return Err(Reject::Malformed);
        }
        let (id, body) = (p[0], &p[2..2 + len]);
        if id == EID_RSN {
            rsn = Some(&p[..2 + len]);
        } else if id == EID_VENDOR && body.len() >= 6 && body[..4] == [0x00, 0x0f, 0xac, 0x01] {
            let key = body[6..].to_vec();
            let want = if group_cipher == CIPHER_TKIP { 32 } else { 16 };
            if key.len() != want {
                return Err(Reject::Malformed);
            }
            gtk = Some(Gtk {
                index: body[4] & 3,
                cipher: group_cipher,
                key,
                rsc,
            });
        }
        p = &p[2 + len..];
    }
    Ok((gtk, rsn))
}

/// The station's side of the key handshakes with one access point.
pub struct Supplicant {
    pmk: [u8; 32],
    aa: MacAddr,
    spa: MacAddr,
    /// Sent in the association request and in message 2.
    own_rsn: Vec<u8>,
    /// From the access point's beacon or probe response.
    ap_rsn: Vec<u8>,
    group_cipher: u32,
    random: fn() -> [u8; 32],
    snonce: [u8; 32],
    /// From the last message 1.
    tptk: Option<([u8; 32], Ptk)>,
    ptk: Option<Ptk>,
    replay: Option<u64>,
    installed_tk: Option<[u8; 16]>,
    installed_gtk: Option<Gtk>,
}

impl Supplicant {
    pub fn new(
        pmk: [u8; 32],
        aa: MacAddr,
        spa: MacAddr,
        ap_rsn: Vec<u8>,
        random: fn() -> [u8; 32],
    ) -> Option<Self> {
        let rsn = parse_rsn(ap_rsn.get(2..)?)?;
        if !rsn.supported() {
            return None;
        }
        Some(Self {
            pmk,
            aa,
            spa,
            own_rsn: station_rsn(rsn.group),
            ap_rsn,
            group_cipher: rsn.group,
            random,
            snonce: random(),
            tptk: None,
            ptk: None,
            replay: None,
            installed_tk: None,
            installed_gtk: None,
        })
    }

    /// The RSN element for the association request.
    pub fn own_rsn(&self) -> &[u8] {
        &self.own_rsn
    }

    pub fn group_cipher(&self) -> u32 {
        self.group_cipher
    }

    /// Handle one EAPOL frame from the authenticator (without its Ethernet
    /// header).
    pub fn on_frame(&mut self, frame: &[u8]) -> Result<Step, Reject> {
        let k = parse_key(frame)?;
        if self.replay.is_some_and(|r| k.replay <= r) {
            return Err(Reject::Replay);
        }
        let flags =
            k.info & (KI_PAIRWISE | KI_INSTALL | KI_ACK | KI_MIC | KI_SECURE | KI_ENCRYPTED);
        if flags == KI_PAIRWISE | KI_ACK {
            Ok(self.message1(&k))
        } else if flags == KI_PAIRWISE | KI_INSTALL | KI_ACK | KI_MIC | KI_SECURE | KI_ENCRYPTED {
            self.message3(frame, &k)
        } else if flags == KI_ACK | KI_MIC | KI_SECURE | KI_ENCRYPTED {
            self.group1(frame, &k)
        } else {
            Err(Reject::Ignored)
        }
    }

    fn message1(&mut self, k: &Key) -> Step {
        let ptk = derive_ptk(&self.pmk, self.aa, self.spa, &k.nonce, &self.snonce);
        let reply = build_key(
            KI_VERSION_AES | KI_PAIRWISE | KI_MIC,
            k.replay,
            &self.snonce,
            &self.own_rsn,
            &ptk.kck,
        );
        self.tptk = Some((k.nonce, ptk));
        Step {
            reply: Some(reply),
            ..Default::default()
        }
    }

    fn message3(&mut self, frame: &[u8], k: &Key) -> Result<Step, Reject> {
        let Some((anonce, ptk)) = self.tptk.clone() else {
            return Err(Reject::Ignored);
        };
        if mic(&ptk.kck, frame) != k.mic {
            return Err(Reject::Mic);
        }
        if anonce != k.nonce {
            return Err(Reject::Malformed);
        }
        let data = unwrap_key_data(&ptk.kek, k.data).ok_or(Reject::Malformed)?;
        let (gtk, rsn) = parse_key_data(&data, self.group_cipher, k.rsc)?;
        if rsn != Some(self.ap_rsn.as_slice()) {
            return Err(Reject::RsnMismatch);
        }
        self.replay = Some(k.replay);
        let reply = build_key(
            KI_VERSION_AES | KI_PAIRWISE | KI_MIC | KI_SECURE,
            k.replay,
            &[0; 32],
            &[],
            &ptk.kck,
        );
        let pairwise = (self.installed_tk != Some(ptk.tk)).then_some(ptk.tk);
        self.installed_tk = Some(ptk.tk);
        self.ptk = Some(ptk);
        self.snonce = (self.random)();
        Ok(Step {
            reply: Some(reply),
            pairwise,
            group: self.new_gtk(gtk),
            complete: true,
        })
    }

    fn group1(&mut self, frame: &[u8], k: &Key) -> Result<Step, Reject> {
        let Some(ptk) = self.ptk.clone() else {
            return Err(Reject::Ignored);
        };
        if mic(&ptk.kck, frame) != k.mic {
            return Err(Reject::Mic);
        }
        let data = unwrap_key_data(&ptk.kek, k.data).ok_or(Reject::Malformed)?;
        let (gtk, _) = parse_key_data(&data, self.group_cipher, k.rsc)?;
        let gtk = gtk.ok_or(Reject::Malformed)?;
        self.replay = Some(k.replay);
        let reply = build_key(
            KI_VERSION_AES | KI_MIC | KI_SECURE,
            k.replay,
            &[0; 32],
            &[],
            &ptk.kck,
        );
        Ok(Step {
            reply: Some(reply),
            group: self.new_gtk(Some(gtk)),
            ..Default::default()
        })
    }

    fn new_gtk(&mut self, gtk: Option<Gtk>) -> Option<Gtk> {
        let gtk = gtk?;
        let same = self
            .installed_gtk
            .as_ref()
            .is_some_and(|g| g.index == gtk.index && g.key == gtk.key);
        if same {
            return None;
        }
        self.installed_gtk = Some(gtk.clone());
        Some(gtk)
    }
}

/// Thirty-two bytes from the kernel's random pool.
pub fn random_nonce() -> [u8; 32] {
    let mut b = [0u8; 32];
    // SAFETY: the pointer and length describe `b`.
    let n = unsafe { libc::getrandom(b.as_mut_ptr() as *mut libc::c_void, b.len(), 0) };
    assert_eq!(n, b.len() as isize, "getrandom");
    b
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(s: &str) -> Vec<u8> {
        (0..s.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
            .collect()
    }

    fn arr<const N: usize>(s: &str) -> [u8; N] {
        hex(s).try_into().unwrap()
    }

    #[test]
    fn passphrase_vectors() {
        // IEEE 802.11-2020 J.4.2.
        let cases = [
            (
                "password",
                "IEEE",
                "f42c6fc52df0ebef9ebb4b90b38a5f902e83fe1b135a70e23aed762e9710a12e",
            ),
            (
                "ThisIsAPassword",
                "ThisIsASSID",
                "0dc0d6eb90555ed6419756b9a15ec3e3209b63df707dd508d14581f8982721af",
            ),
            (
                "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                "ZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZ",
                "becb93866bb8c3832cb777c2f559807c8c59afcb6eae734885001300a981cc62",
            ),
        ];
        for (pass, ssid, psk) in cases {
            assert_eq!(
                pmk(pass, ssid.as_bytes()).unwrap().to_vec(),
                hex(psk),
                "{pass}"
            );
        }
        let raw = "f42c6fc52df0ebef9ebb4b90b38a5f902e83fe1b135a70e23aed762e9710a12e";
        assert_eq!(pmk(raw, b"anything").unwrap().to_vec(), hex(raw));
        assert_eq!(pmk("short", b"IEEE"), None);
        assert_eq!(pmk(&"g".repeat(64), b"IEEE"), None);
    }

    #[test]
    fn prf_vectors() {
        // IEEE 802.11-2020 J.3.2.
        let cases: [(&[u8], &[u8], &str); 3] = [
            (
                &[0x0b; 20],
                b"Hi There",
                "bcd4c650b30b9684951829e0d75f9d54b862175ed9f00606e17d8da35402ffee75df78c3d31e0f889f012120c0862beb67753e7439ae242edb8373698356cf5a",
            ),
            (
                b"Jefe",
                b"what do ya want for nothing?",
                "51f4de5b33f249adf81aeb713a3c20f4fe631446fabdfa58244759ae58ef9009a99abf4eac2ca5fa87e692c440eb40023e7babb206d61de7b92f41529092b8fc",
            ),
            (
                &[0xaa; 20],
                &[0xdd; 50],
                "e1ac546ec4cb636f9976487be5c86be17a0252ca5d8d8df12cfb0473525249ce9dd8d177ead710bc9b590547239107aef7b4abd43d87f0a68f1cbd9e2b6f7607",
            ),
        ];
        for (key, data, want) in cases {
            let mut out = [0u8; 64];
            prf(key, b"prefix", data, &mut out);
            assert_eq!(out.to_vec(), hex(want));
        }
    }

    #[test]
    fn key_unwrap_vector() {
        // RFC 3394 4.1.
        let kek = arr("000102030405060708090a0b0c0d0e0f");
        let wrapped = hex("1fa68b0a8112b447aef34bd8fb5a7b829d3e862371d2cfe5");
        assert_eq!(
            unwrap_key_data(&kek, &wrapped).unwrap(),
            hex("00112233445566778899aabbccddeeff")
        );
        let mut bad = wrapped.clone();
        bad[0] ^= 1;
        assert_eq!(unwrap_key_data(&kek, &bad), None);
    }

    // A recorded 4-way handshake: aircrack-ng's test/wpa2.eapol.cap, SSID
    // "Harkonen", passphrase "12345678".
    const AA: MacAddr = MacAddr([0x00, 0x14, 0x6c, 0x7e, 0x40, 0x80]);
    const SPA: MacAddr = MacAddr([0x00, 0x13, 0x46, 0xfe, 0x32, 0x0c]);
    const M1: &str = "0103005f02008a00100000000000000001225854b0444de3af06d1492b852984f04cf6274c0e3218b8681756864db7a0550000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000";
    const M2: &str = "0103007502010a0010000000000000000159168bc3a5df18d71efb6423f340088dab9e1ba2bbc58659e07b3764b0de85700000000000000000000000000000000000000000000000000000000000000000d5355382b8a9b806dcaf99cdaf564eb6001630140100000fac040100000fac040100000fac020100";
    const M3: &str = "010300970213ca00100000000000000002225854b0444de3af06d1492b852984f04cf6274c0e3218b8681756864db7a055192eeef7fd968ec80aee3dfb875e8222370000000000000000000000000000001e228672d2dee930714f688c5746028d00383ca9185462eca4ab7ff51cd3a3e6179a8391f5ad824c9e09763794c680902ad3bf0703452fbb7c1f5f1ee9f5bbd388ae559e78d27e6b121f";
    const M4: &str = "0103005f02030a00100000000000000002000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000009dc81ca6c4c729648de7f00b436335c80000";
    const AP_RSN: &str = "30140100000fac040100000fac040100000fac020100";

    fn recorded_snonce() -> [u8; 32] {
        hex(M2)[17..49].try_into().unwrap()
    }

    fn supplicant(passphrase: &str) -> Supplicant {
        let pmk = pmk(passphrase, b"Harkonen").unwrap();
        Supplicant::new(pmk, AA, SPA, hex(AP_RSN), recorded_snonce).unwrap()
    }

    #[test]
    fn recorded_handshake_mics() {
        let pmk = pmk("12345678", b"Harkonen").unwrap();
        let anonce = hex(M1)[17..49].try_into().unwrap();
        let ptk = derive_ptk(&pmk, AA, SPA, &anonce, &recorded_snonce());
        for m in [M2, M3, M4] {
            let f = hex(m);
            assert_eq!(mic(&ptk.kck, &f).as_slice(), &f[MIC_AT..MIC_AT + 16]);
        }
    }

    #[test]
    fn recorded_handshake() {
        let mut s = supplicant("12345678");
        let step = s.on_frame(&hex(M1)).unwrap();
        let m2 = step.reply.unwrap();
        // The recorded station sent its own RSN element; the MIC covers ours.
        let ptk = s.tptk.as_ref().unwrap().1.clone();
        assert_eq!(&m2[MIC_AT..MIC_AT + 16], &mic(&ptk.kck, &m2));
        assert_eq!(&m2[17..49], &recorded_snonce());

        let step = s.on_frame(&hex(M3)).unwrap();
        assert!(step.complete);
        assert_eq!(step.pairwise, Some(ptk.tk));
        let gtk = step.group.unwrap();
        assert_eq!(
            (gtk.index, gtk.key),
            (1, hex("d91cf489de428889c33d732d2e1065f7"))
        );
        let m4 = step.reply.unwrap();
        let want = hex(M4);
        // The recorded message 4 but for its key length field, which RSN
        // leaves zero.
        assert_eq!(&m4[..7], &want[..7]);
        assert_eq!(&m4[9..MIC_AT], &want[9..MIC_AT]);
        assert_eq!(&m4[MIC_AT..MIC_AT + 16], &mic(&ptk.kck, &m4));

        assert_eq!(s.on_frame(&hex(M3)), Err(Reject::Replay));
        // A retransmission with a new counter is answered, but the keys
        // are not installed again.
        let mut again = hex(M3);
        again[16] = 3;
        let m = mic(&ptk.kck, &again);
        again[MIC_AT..MIC_AT + 16].copy_from_slice(&m);
        let step = s.on_frame(&again).unwrap();
        assert!(step.reply.is_some());
        assert_eq!((step.pairwise, step.group), (None, None));
    }

    #[test]
    fn wrong_passphrase_fails_the_mic() {
        let mut s = supplicant("87654321");
        s.on_frame(&hex(M1)).unwrap();
        assert_eq!(s.on_frame(&hex(M3)), Err(Reject::Mic));
    }

    #[test]
    fn rsn_mismatch_in_message_3() {
        let pmk = pmk("12345678", b"Harkonen").unwrap();
        let mut beacon = hex(AP_RSN);
        // The same suites, but the beacon advertised no capabilities.
        let n = beacon.len();
        beacon[n - 2] = 0;
        let mut s = Supplicant::new(pmk, AA, SPA, beacon, recorded_snonce).unwrap();
        s.on_frame(&hex(M1)).unwrap();
        assert_eq!(s.on_frame(&hex(M3)), Err(Reject::RsnMismatch));
    }

    #[test]
    fn security_classes() {
        let rsn = |group: &str, pairwise: &str, akm: &str, caps: &str| {
            let body = hex(&format!("0100{group}{pairwise}{akm}{caps}"));
            let mut ie = vec![EID_RSN, body.len() as u8];
            ie.extend(body);
            ie
        };
        let ccmp = "000fac04";
        let psk = "0100000fac02";
        let wpa2 = rsn(ccmp, &format!("0100{ccmp}"), psk, "0000");
        assert_eq!(classify(&wpa2, true), ScanSecurity::Wpa2Psk);
        assert_eq!(classify(&[], false), ScanSecurity::Open);
        // WEP.
        assert_eq!(classify(&[], true), ScanSecurity::Unsupported);
        // WPA with TKIP only, as a vendor element.
        let wpa1 = hex("dd160050f20101000050f20201000050f20201000050f202");
        assert_eq!(classify(&wpa1, true), ScanSecurity::Unsupported);
        // TKIP pairwise only.
        assert_eq!(
            classify(&rsn("000fac02", "0100000fac02", psk, "0000"), true),
            ScanSecurity::Unsupported
        );
        // A TKIP group with CCMP pairwise.
        assert_eq!(
            classify(&rsn("000fac02", "0200000fac02000fac04", psk, "0000"), true),
            ScanSecurity::Wpa2Psk
        );
        // WPA3-only (SAE), transition (PSK and SAE), and Enterprise.
        let ccmp_list = format!("0100{ccmp}");
        assert_eq!(
            classify(&rsn(ccmp, &ccmp_list, "0100000fac08", "c000"), true),
            ScanSecurity::Unsupported
        );
        assert_eq!(
            classify(&rsn(ccmp, &ccmp_list, "0200000fac02000fac08", "8000"), true),
            ScanSecurity::Wpa2Psk
        );
        assert_eq!(
            classify(&rsn(ccmp, &ccmp_list, "0100000fac01", "0000"), true),
            ScanSecurity::Unsupported
        );
        // Management frame protection required.
        assert_eq!(
            classify(&rsn(ccmp, &ccmp_list, psk, "c000"), true),
            ScanSecurity::Unsupported
        );
    }

    #[test]
    fn group_rekey() {
        let mut s = supplicant("12345678");
        s.on_frame(&hex(M1)).unwrap();
        s.on_frame(&hex(M3)).unwrap();
        let ptk = s.ptk.clone().unwrap();
        // Build the authenticator's group message 1 with key index 2.
        let mut kd = hex("dd16000fac010200");
        kd.extend_from_slice(&[0x42; 16]);
        kd.extend_from_slice(&[0xdd, 0, 0, 0, 0, 0, 0, 0]);
        let kw = aes_kw::KwAes128::new(&ptk.kek.into());
        let mut wrapped = vec![0u8; kd.len() + 8];
        kw.wrap_key(&kd, &mut wrapped).unwrap();
        let mut f = build_key(
            KI_VERSION_AES | KI_ACK | KI_MIC | KI_SECURE | KI_ENCRYPTED,
            3,
            &[0; 32],
            &wrapped,
            &ptk.kck,
        );
        f[65] = 7;
        let m = mic(&ptk.kck, &f);
        f[MIC_AT..MIC_AT + 16].copy_from_slice(&m);
        let step = s.on_frame(&f).unwrap();
        let gtk = step.group.unwrap();
        assert_eq!((gtk.index, gtk.key, gtk.rsc[0]), (2, vec![0x42; 16], 7));
        let reply = step.reply.unwrap();
        assert_eq!(
            u16::from_be_bytes([reply[5], reply[6]]),
            KI_VERSION_AES | KI_MIC | KI_SECURE
        );
        assert_eq!(&reply[9..17], &3u64.to_be_bytes());
        assert_eq!(s.on_frame(&f), Err(Reject::Replay));
    }
}
