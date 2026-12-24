//! Stock firmware files for tests.

use std::io::Write;
use std::vec::Vec;

use odp_vvx_boot::sim::sample as boot;
use odp_vvx_boot::stock::{self, Checksum};

/// The compatibility keys of the 5.9.8 images of a model.
pub const VVX400: &str = "Iter=A;Cpu=2048;Dsp=2048;Flash=524288;Gpio2=192;Key=100663296;\
    Lcd=402653184;NandEcc=8;PhoneType2=1920;Phy=49152;Region=14;TargetFlash=64;";
pub const VVX201: &str = "Iter=A;Cpu=2048;Dsp=2048;Flash=262144;Gpio2=2129920;\
    Key=1207959552;Lcd=1073741824;NandEcc=8;PhoneType2=4210688;Phy=32768;Region=14;\
    TargetFlash=32;";
pub const VVX101: &str = "Iter=A;Cpu=2048;Dsp=2048;Flash=262144;Gpio2=16384;\
    Key=134217728;Lcd=1073741824;NandEcc=8;PhoneType2=8192;Phy=2097152;Region=14;\
    TargetFlash=32;";

fn set(h: &mut [u8], at: usize, v: u32) {
    h[at..at + 4].copy_from_slice(&v.to_le_bytes());
}

/// An element as stock's files hold one: word 0 = `0xffffffff`.
pub fn element(name: &str, keys: &str, options: u32, payload: &[u8]) -> Vec<u8> {
    let mut h = boot::header(name, "5.9.8", keys, options);
    set(&mut h, 0x04, payload.len() as u32);
    set(&mut h, 0x18, stock::byte_sum(payload));
    seal(&mut h);
    h.extend_from_slice(payload);
    h
}

fn seal(h: &mut [u8]) {
    let kind = match stock::word(h, 0x20) & 0xa {
        0 => Checksum::WithPayloadSum,
        _ => Checksum::Words,
    };
    let sum = stock::checksum(h, kind);
    set(h, 0x14, sum);
}

/// A container of `elements`, with its index.
pub fn container(keys: &str, elements: &[Vec<u8>]) -> Vec<u8> {
    let header_len = |e: &[u8]| stock::word(e, 0x08) as usize;
    let mut offset: usize = elements.iter().map(|e| 12 + header_len(e)).sum();
    let mut payload = Vec::new();
    for (i, e) in elements.iter().enumerate() {
        let len = header_len(e);
        let more = match i + 1 == elements.len() {
            true => 0,
            false => len,
        };
        for v in [offset, len, more] {
            payload.extend_from_slice(&(v as u32).to_le_bytes());
        }
        payload.extend_from_slice(&e[..len]);
        offset += e.len();
    }
    payload.extend(elements.concat());
    let mut h = boot::header("Container", "BadRevision", keys, 0x80);
    set(&mut h, 0x04, payload.len() as u32);
    set(&mut h, 0x18, stock::byte_sum(elements.last().unwrap()));
    seal(&mut h);
    h.extend(payload);
    h
}

/// Top-level `images`, each but the last giving the next's offset.
pub fn chain(images: &[Vec<u8>]) -> Vec<u8> {
    let mut out = Vec::new();
    for (i, image) in images.iter().enumerate() {
        let mut image = image.clone();
        if i + 1 < images.len() {
            let len = image.len() as u32;
            set(&mut image, 0x1c, len);
        }
        out.extend(image);
    }
    out
}

/// A `BootRom` element of `layout`, with the SquashFS of a split layout.
pub fn boot_rom(keys: &str, layout: &stock::Layout) -> Vec<u8> {
    let mut payload = boot::stock_kernel(layout);
    if layout.fs.is_some() {
        payload.extend(boot::stock_fs());
    }
    element("BootRom", keys, 0x10, &payload)
}

/// The files of [`application`]'s tar file.
pub const APP_FILES: [(&str, &[u8]); 2] = [
    ("bin/phone", b"the phone application"),
    ("etc/phone.cfg", b"config"),
];

/// An `Application` element of [`APP_FILES`].
pub fn application(keys: &str) -> Vec<u8> {
    let mut tar = tar::Builder::new(Vec::new());
    for (path, data) in APP_FILES {
        let mut h = tar::Header::new_gnu();
        h.set_size(data.len() as u64);
        h.set_mode(0o755);
        tar.append_data(&mut h, path, data).unwrap();
    }
    let tar = tar.into_inner().unwrap();
    let options = lzma_rust2::XzOptions::with_preset(1);
    let mut xz = lzma_rust2::XzWriter::new(Vec::new(), options).unwrap();
    xz.write_all(&tar).unwrap();
    element("Application", keys, 0x02, &xz.finish().unwrap())
}

/// A `.sip.ld` of a `BootRom` and an `Application` element.
pub fn file(keys: &str, layout: &stock::Layout) -> Vec<u8> {
    container(keys, &[boot_rom(keys, layout), application(keys)])
}
