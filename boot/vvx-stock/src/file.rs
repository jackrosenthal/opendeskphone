//! A stock firmware file's structure and compatibility, as stock's updater
//! reads the file, and the elements a return writes from the file.  A
//! file is one or more chained top-level images, each a `Container` of
//! `BootRom` and `Application` elements, or one element of another type.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::ops::Range;

use odp_boot_slots::image::uimage;
use odp_vvx_boot::bootblock;
use odp_vvx_boot::compat::{self, Kind, Phone};
use odp_vvx_boot::stock::{self, Element, HEADER_MAX, HEADER_MIN};

use crate::Refusal;

pub(crate) type Result<T> = core::result::Result<T, Refusal>;

/// The most chained top-level images stock's updater reads.
const CHAIN_MAX: usize = 50;
/// The largest `BootL1` payload: a block less the erased first page.
pub(crate) const BOOTL1_MAX: usize = 0x1f800;
/// `BootBlock`'s sectors.
const BOOTBLOCK_MAX: usize = 12 * odp_vvx_boot::layout::BLOCK as usize;
const XZ: &[u8] = b"\xfd7zXZ\0";
const SQUASHFS: &[u8] = b"hsqs";

/// What a return writes, as ranges of the file.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Plan {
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

/// The length of the stock firmware file that begins with `start`, unless
/// the file has several images.
pub fn len(start: &[u8]) -> Option<usize> {
    let e = Element::parse(start).ok()?;
    let is_last = stock::word(e.header(), 0x1c) == 0;
    usize::try_from(e.len()).ok().filter(|_| is_last)
}

fn image(why: impl Into<String>) -> Refusal {
    Refusal::Image(why.into())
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
    /// These keys are of another model.
    Model(String),
}

fn fit(header: &[u8], kind: Kind, phone: &Phone, force: bool) -> Fit {
    let errors = compat::check(header, kind, phone);
    let raw = compat::errors(header, phone);
    let keys = |e| compat::failed(e).collect::<Vec<_>>();
    let checksum = compat::METADATA_CHECKSUM | compat::METADATA_CHECKSUM_MISSING;
    if raw & compat::FLASH != 0 {
        Fit::Refused("Incorrect flash size".into())
    } else if errors & checksum != 0 {
        Fit::Refused(format!(
            "Invalid metadata: {}",
            keys(errors & checksum).join(", ")
        ))
    } else if errors == 0 {
        Fit::Passes
    } else if force {
        Fit::Forced(keys(errors))
    } else {
        Fit::Model(keys(errors).join(", "))
    }
}

/// Picks the first image that passes, or under `force` the first that
/// passes forced.
fn pick<T>(images: impl IntoIterator<Item = (T, Fit)>) -> Result<Option<(T, Vec<&'static str>)>> {
    let mut forced = None;
    let mut first_refusal = None;
    for (t, fit) in images {
        match fit {
            Fit::Passes => return Ok(Some((t, Vec::new()))),
            Fit::Forced(keys) => {
                forced.get_or_insert((t, keys));
            }
            Fit::Refused(why) => {
                first_refusal.get_or_insert(Refusal::Refused(why));
            }
            Fit::Model(keys) => {
                first_refusal.get_or_insert(Refusal::Model(keys));
            }
        }
    }
    match (forced, first_refusal) {
        (Some(f), _) => Ok(Some(f)),
        (None, Some(why)) => Err(why),
        (None, None) => Ok(None),
    }
}

/// Checks `file` against `phone`, whose stock layout is `layout`, and
/// returns what a return writes.  `force` lets compatibility errors past,
/// except those of `Flash` and the metadata's checksum.
pub fn plan(file: &[u8], phone: &Phone, layout: &stock::Layout, force: bool) -> Result<Plan> {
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
    let ((at, top, kind), forced) = pick(fits)?.expect("an image");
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
                return Err(Refusal::Layout(format!(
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
                return Err(Refusal::Layout(format!(
                    "the BootL1 payload is {len} bytes; a copy holds {BOOTL1_MAX}"
                )));
            }
            let start = at + top.header_len() as usize;
            plan.boot_l1 = Some(start..start + len);
        }
        Kind::FlashImage => {
            return Err(Refusal::Refused("FlashImage not supported".into()));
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
                return Err(Refusal::Refused(format!("{} not supported", kind.name())));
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
        let Some(((pos, e), forced)) = pick(candidates)? else {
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
        return Err(Refusal::Refused(format!(
            "Incorrect kernel load address.  Expected {:#x}, got {:#x}.",
            layout.load, h.load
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
                return Err(Refusal::Layout(format!(
                    "the BootRom element's kernel is {kernel} bytes and SquashFS {fs}; each half of a slot holds {slot}"
                )));
            }
        }
        None if e.len() as usize > slot => {
            return Err(Refusal::Layout(format!(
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
        return Err(Refusal::Refused(
            "SquashFS Application not supported".into(),
        ));
    }
    if !payload.starts_with(XZ) {
        return Err(image(
            "the Application payload is not an xz-compressed tar file",
        ));
    }
    Ok(())
}
