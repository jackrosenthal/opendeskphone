//! A stock firmware file's structure and compatibility, as stock's updater
//! reads the file, and the elements a return writes from the file.  A
//! file is one or more chained top-level images, each a `Container` of
//! `BootRom` and `Application` elements, or one element of another type.

use std::ops::Range;

use odp_boot_slots::image::uimage;
use odp_vvx_boot::bootblock;
use odp_vvx_boot::compat::{self, Kind, Phone};
use odp_vvx_boot::stock::{self, Element, HEADER_MAX, HEADER_MIN};

use crate::error::{Result, UpdateError};

/// The most chained top-level images stock's updater reads.
const CHAIN_MAX: usize = 50;
/// The largest `BootL1` payload: a block less the erased first page.
const BOOTL1_MAX: usize = 0x1f800;
/// `BootBlock`'s sectors.
const BOOTBLOCK_MAX: usize = 12 * odp_vvx_boot::layout::BLOCK as usize;
const XZ: &[u8] = b"\xfd7zXZ\0";
const SQUASHFS: &[u8] = b"hsqs";

/// What a return writes, as ranges of the file.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Plan {
    /// The version of the selected image, or of a container's `BootRom`
    /// or else `Application`.
    pub version: String,
    /// The `BootRom` element.
    pub boot_rom: Option<Range<usize>>,
    /// The `Application` element.
    pub application: Option<Range<usize>>,
    /// The `BootBlock` element.
    pub boot_block: Option<Range<usize>>,
    /// The `BootL1` element's payload.
    pub boot_l1: Option<Range<usize>>,
    /// The keys whose errors `--force` let past.
    pub forced: Vec<&'static str>,
}

impl Plan {
    /// Whether the return writes a stock slot or `/ffs0`, and so the boot
    /// state first.
    pub fn writes_stock_system(&self) -> bool {
        self.boot_rom.is_some() || self.application.is_some()
    }

    /// Whether the phone needs a stock slot that passes the stock check
    /// already: the file writes `/ffs0` or `BootBlock` without a slot.
    pub fn needs_stock_slot(&self) -> bool {
        self.boot_rom.is_none() && (self.application.is_some() || self.boot_block.is_some())
    }
}

/// Whether `start`, a file's first bytes, begins as a stock firmware file:
/// an element header of a type stock's updater knows, whose options agree
/// with the name, and whose checksum holds.
pub fn is_stock_file(start: &[u8]) -> bool {
    Element::parse(start).is_ok_and(|e| {
        Kind::from_name(e.name()).is_some_and(|k| k.agrees(e.options())) && checksum_ok(&e)
    })
}

fn image(why: impl Into<String>) -> UpdateError {
    UpdateError::Image(why.into())
}

/// The header checksum as stock's updater checks it: the words, plus the
/// payload sum unless options bit 0x02 or 0x08 is set.
fn checksum_ok(e: &Element) -> bool {
    let kind = match e.options() & 0xa {
        0 => stock::Checksum::WithPayloadSum,
        _ => stock::Checksum::Words,
    };
    e.stored_checksum() == stock::checksum(e.header(), kind)
}

/// The element at `at` in `file`, whole, with its type.
fn element<'a>(file: &'a [u8], at: usize, what: &str) -> Result<(Element<'a>, Kind)> {
    let bytes = file
        .get(at..)
        .filter(|b| b.len() >= HEADER_MIN)
        .ok_or_else(|| image(format!("{what} at {at:#x} lies past the file's end")))?;
    let e = Element::parse(bytes).map_err(|err| image(format!("{what} at {at:#x}: {err}")))?;
    if e.payload().is_none() {
        return Err(image(format!(
            "{what} at {at:#x} runs {} bytes, past the file's end",
            e.len()
        )));
    }
    let name = String::from_utf8_lossy(e.name()).into_owned();
    let kind = Kind::from_name(e.name())
        .ok_or_else(|| image(format!("{what} at {at:#x} is of the unknown type {name:?}")))?;
    if !kind.agrees(e.options()) {
        return Err(image(format!(
            "{what} at {at:#x}: options {:#x} disagree with the type {name}",
            e.options()
        )));
    }
    if !checksum_ok(&e) {
        return Err(image(format!("{what} {name} at {at:#x}: header checksum")));
    }
    Ok((e, kind))
}

fn payload_sum(e: &Element, what: &str) -> Result<()> {
    match e.payload_sum_ok() {
        Some(true) => Ok(()),
        _ => Err(image(format!("{what}: the payload's byte sum"))),
    }
}

/// How an image's compatibility errors stand.
enum Fit {
    Passes,
    /// Passes under `--force`, past these keys.
    Forced(Vec<&'static str>),
    Refused(String),
}

fn fit(header: &[u8], kind: Kind, phone: &Phone, force: bool) -> Fit {
    let errors = compat::check(header, kind, phone);
    let raw = compat::errors(header, phone);
    let keys = |e| compat::failed(e).collect::<Vec<_>>();
    let checksum = compat::METADATA_CHECKSUM | compat::METADATA_CHECKSUM_MISSING;
    if raw & compat::FLASH != 0 {
        Fit::Refused("the image is for the other flash size (Flash)".into())
    } else if errors & checksum != 0 {
        Fit::Refused(format!(
            "the metadata's {}",
            keys(errors & checksum).join(", ")
        ))
    } else if errors == 0 {
        Fit::Passes
    } else if force {
        Fit::Forced(keys(errors))
    } else {
        Fit::Refused(format!(
            "the image does not fit the phone's {}",
            keys(errors).join(", ")
        ))
    }
}

/// Picks the first image that passes, or under `force` the first that
/// passes forced; `what` names the images for the refusal.
fn pick<T>(
    images: impl IntoIterator<Item = (T, Fit)>,
    what: &str,
) -> Result<Option<(T, Vec<&'static str>)>> {
    let mut forced = None;
    let mut first_refusal = None;
    for (t, fit) in images {
        match fit {
            Fit::Passes => return Ok(Some((t, Vec::new()))),
            Fit::Forced(keys) => {
                forced.get_or_insert((t, keys));
            }
            Fit::Refused(why) => {
                first_refusal.get_or_insert(why);
            }
        }
    }
    match (forced, first_refusal) {
        (Some(f), _) => Ok(Some(f)),
        (None, Some(why)) => Err(UpdateError::Refused(format!("{what}: {why}"))),
        (None, None) => Ok(None),
    }
}

/// Checks `file` against `phone`, whose stock layout is `layout`, and
/// returns what a return writes.  `force` lets compatibility errors past,
/// except those of `Flash` and the metadata's checksum.
pub(crate) fn plan(
    file: &[u8],
    phone: &Phone,
    layout: &stock::Layout,
    force: bool,
) -> Result<Plan> {
    let mut tops = Vec::new();
    let mut at = 0usize;
    loop {
        if tops.len() == CHAIN_MAX {
            return Err(image(format!(
                "the file chains more than {CHAIN_MAX} images"
            )));
        }
        let (e, kind) = element(file, at, "the image")?;
        if kind != Kind::Container {
            payload_sum(&e, kind.name())?;
        }
        let next = stock::word(e.header(), 0x1c) as usize;
        tops.push((at, e, kind));
        if next == 0 {
            break;
        }
        at = at
            .checked_add(next)
            .ok_or_else(|| image("the chain runs past the file's end"))?;
    }
    let fits = tops
        .iter()
        .map(|(at, e, kind)| ((*at, *e, *kind), fit(e.header(), *kind, phone, force)));
    let ((at, top, kind), forced) = pick(fits, "every image of the file")?.expect("an image");
    let mut plan = Plan {
        version: String::from_utf8_lossy(top.version()).into_owned(),
        forced,
        ..Plan::default()
    };
    let whole = at..at + top.len() as usize;
    match kind {
        Kind::Container => container(file, at, &top, phone, layout, force, &mut plan)?,
        Kind::BootRom => {
            boot_rom(&top, layout)?;
            plan.boot_rom = Some(whole);
        }
        Kind::Application => {
            application(&top)?;
            plan.application = Some(whole);
        }
        Kind::BootBlock => {
            if top.len() as usize > BOOTBLOCK_MAX {
                return Err(UpdateError::Layout(format!(
                    "the BootBlock element is {} bytes; BootBlock holds {BOOTBLOCK_MAX}",
                    top.len()
                )));
            }
            bootblock::broadcom_image(top.payload().unwrap_or_default())
                .map_err(|e| image(format!("the BootBlock payload: {e}")))?;
            plan.boot_block = Some(whole);
        }
        Kind::BootL1 => {
            let len = top.payload_len() as usize;
            if len > BOOTL1_MAX {
                return Err(UpdateError::Layout(format!(
                    "the BootL1 payload is {len} bytes; a copy holds {BOOTL1_MAX}"
                )));
            }
            let start = at + top.header_len() as usize;
            plan.boot_l1 = Some(start..start + len);
        }
        Kind::FlashImage => {
            return Err(UpdateError::Refused(
                "a FlashImage covers the factory data, which Open Desk Phone never writes".into(),
            ));
        }
    }
    Ok(plan)
}

/// A container's index and elements; selects the first fitting `BootRom`
/// and `Application`.  An index entry is the element's offset from the
/// index, the element's header length, a word that is 0 in the last entry,
/// and a copy of the element's header.
fn container(
    file: &[u8],
    at: usize,
    top: &Element,
    phone: &Phone,
    layout: &stock::Layout,
    force: bool,
    plan: &mut Plan,
) -> Result<()> {
    let h = top.header_len() as usize;
    let end = at + top.len() as usize;
    let index = at + h;
    let mut entry = index;
    let mut elements = Vec::new();
    let last = loop {
        let w = |i: usize| {
            file.get(entry + i..entry + i + 4)
                .filter(|_| entry + i + 4 <= end)
                .map(|b| u32::from_le_bytes(b.try_into().unwrap()) as usize)
                .ok_or_else(|| {
                    image(format!(
                        "the container's index entry at {entry:#x} lies past the container"
                    ))
                })
        };
        let (offset, len, next) = (w(0)?, w(4)?, w(8)?);
        if !(HEADER_MIN..=HEADER_MAX).contains(&len) {
            return Err(image(format!(
                "the container's index entry at {entry:#x} gives a header length of {len:#x}"
            )));
        }
        let copy = &file[(entry + 12).min(end)..(entry + 12 + len).min(end)];
        let pos = index + offset;
        let (e, kind) = element(file, pos, "a container element")?;
        if pos + e.len() as usize > end {
            return Err(image(format!(
                "the container's element at {pos:#x} runs past the container"
            )));
        }
        if copy != e.header() {
            return Err(image(format!(
                "the container's index copy of the element at {pos:#x} differs from the element's header"
            )));
        }
        payload_sum(&e, kind.name())?;
        match kind {
            Kind::BootRom | Kind::Application => elements.push((pos, e, kind)),
            _ => {
                return Err(UpdateError::Refused(format!(
                    "the container holds a {} element, which Open Desk Phone does not write",
                    kind.name()
                )));
            }
        }
        if next == 0 {
            break &file[pos..pos + e.len() as usize];
        }
        entry += 12 + len;
    };
    if stock::byte_sum(last) != top.payload_sum() {
        return Err(image(
            "the container's byte sum, of its last element, does not match",
        ));
    }
    for want in [Kind::BootRom, Kind::Application] {
        let candidates = elements
            .iter()
            .filter(|(_, _, k)| *k == want)
            .map(|(pos, e, k)| ((*pos, *e), fit(e.header(), *k, phone, force)));
        let what = format!("every {} element", want.name());
        let Some(((pos, e), forced)) = pick(candidates, &what)? else {
            continue;
        };
        let range = Some(pos..pos + e.len() as usize);
        // The container's version is `BadRevision`.
        if plan.boot_rom.is_none() {
            plan.version = String::from_utf8_lossy(e.version()).into_owned();
        }
        match want {
            Kind::BootRom => {
                boot_rom(&e, layout)?;
                plan.boot_rom = range;
            }
            _ => {
                application(&e)?;
                plan.application = range;
            }
        }
        for k in forced {
            if !plan.forced.contains(&k) {
                plan.forced.push(k);
            }
        }
    }
    if !plan.writes_stock_system() {
        return Err(image(
            "the container holds no BootRom or Application element",
        ));
    }
    Ok(())
}

/// A `BootRom` element's limits and uImage; on a split layout, the
/// SquashFS after the uImage.
fn boot_rom(e: &Element, layout: &stock::Layout) -> Result<()> {
    let payload = e.payload().unwrap_or_default();
    let (h, _) =
        uimage::parse(payload).map_err(|err| image(format!("the BootRom uImage: {err}")))?;
    if h.load != layout.load || h.entry != layout.load {
        return Err(UpdateError::Refused(format!(
            "the BootRom kernel loads at {:#x}, and this phone's stock kernels at {:#x}",
            h.load, layout.load
        )));
    }
    let kernel = e.header_len() as usize + uimage::HEADER_LEN + h.size as usize;
    let fs = payload.len() - (uimage::HEADER_LEN + h.size as usize);
    let slot = layout.kernels[0].size as usize;
    match layout.fs {
        Some(halves) => {
            if fs > 0 && !payload[uimage::HEADER_LEN + h.size as usize..].starts_with(SQUASHFS) {
                return Err(image(
                    "the BootRom payload continues past the uImage without a SquashFS",
                ));
            }
            if kernel > slot || fs > halves[0].size as usize {
                return Err(UpdateError::Layout(format!(
                    "the BootRom element's kernel is {kernel} bytes and SquashFS {fs}; each half of a slot holds {slot}"
                )));
            }
        }
        None if e.len() as usize > slot => {
            return Err(UpdateError::Layout(format!(
                "the BootRom element is {} bytes; a slot holds {slot}",
                e.len()
            )));
        }
        None => {}
    }
    Ok(())
}

fn application(e: &Element) -> Result<()> {
    let payload = e.payload().unwrap_or_default();
    if payload.starts_with(SQUASHFS) {
        return Err(UpdateError::Refused(
            "the Application element is a 4.x SquashFS, which Open Desk Phone does not write"
                .into(),
        ));
    }
    if !payload.starts_with(XZ) {
        return Err(image(
            "the Application payload is not an xz-compressed tar file",
        ));
    }
    Ok(())
}

#[cfg(test)]
pub(crate) mod sample {
    use std::io::Write;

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
}

#[cfg(test)]
mod tests {
    use odp_vvx_boot::hwdesc;
    use odp_vvx_boot::sim::sample as boot;

    use super::sample::{self, *};
    use super::{BOOTL1_MAX, Plan, compat, is_stock_file, plan};
    use crate::error::{Result, UpdateError};
    use odp_vvx_boot::compat::Phone;
    use odp_vvx_boot::stock;

    fn phone(part: &str, revision: &str) -> Phone {
        let board = hwdesc::board(part, revision).unwrap();
        Phone {
            board,
            flash: compat::flash_id(board.layout),
            region: 0,
        }
    }

    fn vvx400() -> Phone {
        phone("3111-46157-002", "3")
    }

    /// A VVX 301: a VVX 400's flash, another phone type.
    fn vvx301() -> Phone {
        phone("3111-48300-001", "1")
    }

    fn refusal(r: Result<Plan>) -> String {
        match r {
            Err(UpdateError::Refused(why)) => why,
            r => panic!("{r:?}"),
        }
    }

    #[test]
    fn plans_a_container() {
        let rom = boot_rom(VVX400, &stock::VVX400);
        let app = application(VVX400);
        let file = container(VVX400, &[rom.clone(), app.clone()]);
        assert!(is_stock_file(&file));
        let p = plan(&file, &vvx400(), &stock::VVX400, false).unwrap();
        let at = file.len() - app.len() - rom.len();
        assert_eq!(p.boot_rom, Some(at..at + rom.len()));
        assert_eq!(p.application, Some(at + rom.len()..file.len()));
        assert_eq!(p.version, "5.9.8");
        assert!(p.forced.is_empty());
    }

    #[test]
    fn another_models_file_takes_force() {
        let file = file(VVX400, &stock::VVX400);
        let why = refusal(plan(&file, &vvx301(), &stock::VVX400, false));
        assert!(why.contains("PhoneType"), "{why}");
        let p = plan(&file, &vvx301(), &stock::VVX400, true).unwrap();
        assert!(p.forced.contains(&"PhoneType"), "{:?}", p.forced);
        assert!(p.boot_rom.is_some() && p.application.is_some());
    }

    #[test]
    fn refuses_the_other_flash_size_and_a_bad_metadata_checksum_even_forced() {
        let file = file(VVX400, &stock::VVX400);
        let vvx201 = phone("3111-40450-001", "1");
        let why = refusal(plan(&file, &vvx201, &stock::VVX201, true));
        assert!(why.contains("Flash"), "{why}");

        let mut rom = boot_rom(VVX400, &stock::VVX400);
        let (at, _) = stock::metadata_checksum(&rom).unwrap();
        rom[at.start + 9] ^= 1;
        let why = refusal(plan(&rom, &vvx400(), &stock::VVX400, true));
        assert!(why.contains("Checksum"), "{why}");
    }

    #[test]
    fn a_chain_gives_the_first_image_that_fits() {
        let other = file(VVX201, &stock::VVX201);
        let own = file(VVX400, &stock::VVX400);
        let file = chain(&[other.clone(), own]);
        let p = plan(&file, &vvx400(), &stock::VVX400, false).unwrap();
        assert!(p.boot_rom.unwrap().start > other.len());

        // On the VVX 301, the second image passes forced, and the first
        // never does.
        let why = refusal(plan(&file, &vvx301(), &stock::VVX400, false));
        assert!(why.contains("Flash"), "{why}");
        let p = plan(&file, &vvx301(), &stock::VVX400, true).unwrap();
        assert!(p.boot_rom.unwrap().start > other.len());
    }

    #[test]
    fn refuses_what_open_desk_phone_does_not_write() {
        let p = vvx400();
        let block = sample::element("BootBlock", VVX400, 0x20, &boot::u_boot_image());
        let rom = boot_rom(VVX400, &stock::VVX400);
        let mixed = container(VVX400, &[rom, block]);
        let why = refusal(plan(&mixed, &p, &stock::VVX400, false));
        assert!(why.contains("BootBlock"), "{why}");

        let flash = sample::element("FlashImage", VVX400, 0x40, &[0; 64]);
        let why = refusal(plan(&flash, &p, &stock::VVX400, false));
        assert!(why.contains("FlashImage"), "{why}");

        let squashfs = sample::element("Application", VVX400, 0x02, &boot::stock_fs());
        let why = refusal(plan(&squashfs, &p, &stock::VVX400, false));
        assert!(why.contains("4.x"), "{why}");

        let vvx201 = phone("3111-40450-001", "1");
        let rom = boot_rom(VVX201, &stock::VVX400);
        let why = refusal(plan(&rom, &vvx201, &stock::VVX201, false));
        assert!(why.contains("loads at"), "{why}");
    }

    #[test]
    fn refuses_a_container_that_does_not_check() {
        let p = vvx400();
        let rom = boot_rom(VVX400, &stock::VVX400);
        let app = application(VVX400);
        let file = container(VVX400, &[rom.clone(), app.clone()]);

        // The index's copy of the BootRom header.
        let mut copy = file.clone();
        let h = stock::word(&file, 0x08) as usize;
        copy[h + 12 + 0x24] ^= 1;
        let e = plan(&copy, &p, &stock::VVX400, false).unwrap_err();
        assert!(e.to_string().contains("index copy"), "{e}");

        // A byte of the BootRom's payload.
        let mut payload = file.clone();
        let at = file.len() - app.len() - 10;
        payload[at] ^= 1;
        let e = plan(&payload, &p, &stock::VVX400, false).unwrap_err();
        assert!(e.to_string().contains("byte sum"), "{e}");
    }

    #[test]
    fn checks_a_split_boot_rom() {
        let p = phone("3111-40250-001", "1");
        let rom = boot_rom(VVX101, &stock::VVX101);
        assert!(plan(&rom, &p, &stock::VVX101, false).is_ok());
        let mut payload = boot::stock_kernel(&stock::VVX101);
        payload.extend_from_slice(b"not a SquashFS");
        let rom = sample::element("BootRom", VVX101, 0x10, &payload);
        let e = plan(&rom, &p, &stock::VVX101, false).unwrap_err();
        assert!(e.to_string().contains("SquashFS"), "{e}");
    }

    #[test]
    fn boot_l1_and_boot_block_fit_their_room() {
        let p = vvx400();
        let l1 = sample::element("BootL1", VVX400, 0x200, &[0x5a; BOOTL1_MAX]);
        let at = stock::word(&l1, 0x08) as usize;
        let planned = plan(&l1, &p, &stock::VVX400, false).unwrap();
        assert_eq!(planned.boot_l1, Some(at..at + BOOTL1_MAX));
        let l1 = sample::element("BootL1", VVX400, 0x200, &[0x5a; BOOTL1_MAX + 1]);
        let e = plan(&l1, &p, &stock::VVX400, false).unwrap_err();
        assert!(matches!(e, UpdateError::Layout(_)), "{e}");

        let block = sample::element("BootBlock", VVX400, 0x20, &[0x5a; 0x400]);
        let e = plan(&block, &p, &stock::VVX400, false).unwrap_err();
        assert!(e.to_string().contains("BootBlock payload"), "{e}");
    }
}
