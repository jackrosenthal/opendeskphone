//! The loader in flash: a Broadcom boot image, which `BootL1` loads at
//! [`ram::BOOT_IMAGE`] and enters at [`ram::ENTRY`], behind a `.sip.ld`
//! element header in the first good block of `loader`.
//!
//! A boot image:
//!
//! | Offset | Contents |
//! | --- | --- |
//! | 0x00 | `runAddr`: [`LINK`] |
//! | 0x04 | `size`: the image length, header and checksum included |
//! | 0x08 | [`MAGIC`]: magic 0xbabe, type 0x80, no encryption |
//! | 0x0c–0x3f | Zeros, which run as `andeq` from [`ram::ENTRY`] |
//! | 0x40 | The loader's first instruction, a branch over the [`LoaderId`] |
//! | 0x44 | [`LoaderId`]: `ODPV`, then three little-endian `u32`s |
//! | `size` − 4 | Byte sum of every byte before the checksum |

use core::fmt;

use crate::layout::BLOCK;
#[cfg(any(feature = "std", test))]
use crate::ram;
pub use crate::ram::LINK;
pub use crate::stock::Element;
#[cfg(any(feature = "std", test))]
use crate::stock::{self, Checksum};

/// The longest boot image, so that the element fits one block with a
/// header of up to [`crate::stock::HEADER_MAX`] bytes.
pub const BOOT_IMAGE_MAX: usize = 0x1f000;
pub const MAGIC: u32 = 0x0080_babe;
/// The boot image's header.
pub const HEADER_LEN: usize = 0x40;
pub const LOADER_ID_MAGIC: [u8; 4] = *b"ODPV";
const ID_AT: usize = 0x44;
const ID_LEN: usize = 16;
/// The blocks [`block`] picks from: `loader`'s.
pub const BLOCKS: core::ops::Range<u32> = 4..16;

const _: () = assert!(BOOT_IMAGE_MAX + crate::stock::HEADER_MAX <= BLOCK as usize);

/// The loader's version, in the boot image.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct LoaderId {
    pub major: u32,
    pub minor: u32,
    pub patch: u32,
}

impl fmt::Display for LoaderId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)
    }
}

/// What an element's payload is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Payload {
    Odp(LoaderId),
    /// Stock U-Boot 2010.06.
    UBoot,
    Unknown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    /// Fewer bytes than the header or the length fields need.
    Short,
    /// Word 0x08 of the boot image is not [`MAGIC`].
    Magic,
    /// The boot image's `size` is not its length, or exceeds
    /// [`BOOT_IMAGE_MAX`].
    Size,
    /// The boot image's bytes 0x0c–0x3f are not all zero.
    Padding,
    Sum,
    /// The boot image's `runAddr` is not [`LINK`].
    RunAddr,
    /// The element's header length is outside what
    /// [`crate::stock::Element`] takes.
    HeaderLength,
    /// The element is longer than one block.
    TooBig,
    /// The ELF does not make a boot image.
    Elf(&'static str),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Short => f.write_str("truncated"),
            Self::Magic => f.write_str("not a Broadcom boot image"),
            Self::Size => f.write_str("boot image size mismatch"),
            Self::Padding => f.write_str("boot image header padding is not zero"),
            Self::Sum => f.write_str("boot image checksum mismatch"),
            Self::RunAddr => write!(f, "boot image not linked at {LINK:#x}"),
            Self::HeaderLength => f.write_str("bad element header length"),
            Self::TooBig => f.write_str("element larger than a block"),
            Self::Elf(why) => write!(f, "ELF: {why}"),
        }
    }
}

#[cfg(any(feature = "std", test))]
impl std::error::Error for Error {}

/// Checks a boot image: magic, type, size, padding, sum, and `runAddr`.
/// Returns the image's [`LoaderId`], if the image has one.
pub fn check_boot_image(image: &[u8]) -> Result<Option<LoaderId>, Error> {
    let w = |at| crate::stock::word(image, at);
    if image.len() < HEADER_LEN + 4 {
        return Err(Error::Short);
    }
    if w(0x08) != MAGIC {
        return Err(Error::Magic);
    }
    if w(0x04) as usize != image.len() || image.len() > BOOT_IMAGE_MAX {
        return Err(Error::Size);
    }
    let body = &image[..image.len() - 4];
    if crate::stock::byte_sum(body) != w(image.len() - 4) {
        return Err(Error::Sum);
    }
    if w(0) != LINK {
        return Err(Error::RunAddr);
    }
    if image[0x0c..HEADER_LEN].iter().any(|&b| b != 0) {
        return Err(Error::Padding);
    }
    Ok(loader_id(body))
}

fn loader_id(body: &[u8]) -> Option<LoaderId> {
    let id = body.get(ID_AT..ID_AT + ID_LEN)?;
    let w = |at| crate::stock::word(id, at);
    (id[..4] == LOADER_ID_MAGIC).then(|| LoaderId {
        major: w(4),
        minor: w(8),
        patch: w(12),
    })
}

/// The element at the start of `block`, which must hold all of the
/// element.  The checksums are for the caller.
pub fn parse_element(block: &[u8]) -> Result<Element<'_>, Error> {
    let block = &block[..block.len().min(BLOCK as usize)];
    let e = Element::parse(block)?;
    match e.payload() {
        Some(_) => Ok(e),
        None if e.len() > u64::from(BLOCK) => Err(Error::TooBig),
        None => Err(Error::Short),
    }
}

/// The element `BootL1` loads `image` from, word 0 = 0, with a header
/// built from fixed values, whatever the block held before: the length,
/// the name `BootBlock`, the image's [`LoaderId`] as the version, a header
/// checksum with the payload sum ([`Checksum::WithPayloadSum`]), and the
/// metadata's `Checksum=`.
#[cfg(any(feature = "std", test))]
pub fn element(image: &[u8]) -> Result<Vec<u8>, Error> {
    let id = check_boot_image(image)?;
    let version = id.map(|id| id.to_string()).unwrap_or_default();
    let mut h = vec![0u8; stock::HEADER_MIN];
    for s in [
        ELEMENT_NAME,
        "",
        &version,
        "Checksum=0x00000000;",
        "Open Desk Phone",
    ] {
        h.extend_from_slice(s.as_bytes());
        h.push(0);
    }
    h.resize(ELEMENT_HEADER_LEN, 0);
    let fields = [
        (0x04, image.len() as u32),
        (0x08, h.len() as u32),
        (0x18, stock::byte_sum(image)),
        (0x20, ELEMENT_OPTIONS),
    ];
    for (at, v) in fields {
        h[at..at + 4].copy_from_slice(&v.to_le_bytes());
    }
    let sum = stock::checksum(&h, Checksum::WithPayloadSum);
    h[0x14..0x18].copy_from_slice(&sum.to_le_bytes());
    let (at, sum) = stock::metadata_checksum(&h).expect("the metadata has Checksum=");
    h[at].copy_from_slice(format!("{sum:#010x}").as_bytes());
    h.extend_from_slice(image);
    Ok(h)
}

/// The element's name, as stock's updater writes `BootBlock`.
#[cfg(any(feature = "std", test))]
const ELEMENT_NAME: &str = "BootBlock";
/// Stock's `BootBlock` options are unknown; no type bit is set.
#[cfg(any(feature = "std", test))]
const ELEMENT_OPTIONS: u32 = 0;
/// Stock's `BootBlock` header length is unknown; the strings fit with any
/// [`LoaderId`].
#[cfg(any(feature = "std", test))]
const ELEMENT_HEADER_LEN: usize = 0x80;

/// A header convention in which two elements differ.
#[cfg(any(feature = "std", test))]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Mismatch {
    pub field: &'static str,
    pub stock: String,
    pub ours: String,
}

#[cfg(any(feature = "std", test))]
impl fmt::Display for Mismatch {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{}: {} in stock's, {} in ours",
            self.field, self.stock, self.ours
        )
    }
}

/// How `stock`'s header differs from `ours` in what `BootL1` may depend
/// on: the options, what the header checksum sums, the header length, and
/// whether the payload starts with a Broadcom boot image.
#[cfg(any(feature = "std", test))]
pub fn mismatches(stock: &Element, ours: &Element) -> Vec<Mismatch> {
    const FIELDS: [&str; 4] = ["options", "header checksum", "header length", "payload"];
    let values = |e: &Element| {
        let checksum = match e.checksum() {
            Some(Checksum::Words) => "words 0x04 to 0x10",
            Some(Checksum::WithPayloadSum) => "words 0x04 to 0x10 and the payload sum",
            None => "mismatch",
        };
        let payload = match e.payload().map(broadcom_image) {
            Some(Ok(_)) => "a boot image at offset 0".into(),
            Some(Err(why)) => format!("no boot image at offset 0 ({why})"),
            None => "truncated".into(),
        };
        [
            format!("{:#x}", e.options()),
            checksum.into(),
            format!("{:#x}", e.header_len()),
            payload,
        ]
    };
    FIELDS
        .into_iter()
        .zip(values(stock).into_iter().zip(values(ours)))
        .filter(|(_, (stock, ours))| stock != ours)
        .map(|(field, (stock, ours))| Mismatch { field, stock, ours })
        .collect()
}

/// The boot image at the start of `payload` by Broadcom's boot1 checks:
/// the magic and the sum over the header's `size`.
pub fn broadcom_image(payload: &[u8]) -> Result<&[u8], Error> {
    if payload.len() < HEADER_LEN + 4 {
        return Err(Error::Short);
    }
    if crate::stock::word(payload, 0x08) != MAGIC {
        return Err(Error::Magic);
    }
    let size = crate::stock::word(payload, 0x04) as usize;
    if !(HEADER_LEN + 4..=payload.len()).contains(&size) {
        return Err(Error::Size);
    }
    let image = &payload[..size];
    match crate::stock::byte_sum(&image[..size - 4]) == crate::stock::word(image, size - 4) {
        true => Ok(image),
        false => Err(Error::Sum),
    }
}

/// The loader's block: the first good block of [`BLOCKS`], by the bad
/// block rule.
pub fn block(mut is_bad: impl FnMut(u32) -> bool) -> Option<u32> {
    BLOCKS.into_iter().find(|&b| !is_bad(b))
}

pub fn classify(payload: &[u8]) -> Payload {
    const BANNER: &[u8] = b"U-Boot 2010.06";
    match check_boot_image(payload) {
        Ok(Some(id)) => Payload::Odp(id),
        _ if payload.windows(BANNER.len()).any(|w| w == BANNER) => Payload::UBoot,
        _ => Payload::Unknown,
    }
}

/// The boot image of a loader ELF linked at [`LINK`]: the header, the
/// ELF's loaded bytes by physical address, and the sum.  The ELF must
/// start at [`LINK`], end with `.bss` by [`ram::LOADER_END`], and carry a
/// [`LoaderId`].
#[cfg(any(feature = "std", test))]
pub fn boot_image(elf_bytes: &[u8]) -> Result<Vec<u8>, Error> {
    use object::LittleEndian;
    use object::elf::{FileHeader32, PT_LOAD};
    use object::read::elf::{FileHeader, ProgramHeader};

    let e = LittleEndian;
    let header = FileHeader32::<LittleEndian>::parse(elf_bytes)
        .map_err(|_| Error::Elf("not a 32-bit little-endian ELF"))?;
    if header.e_machine(e) != object::elf::EM_ARM {
        return Err(Error::Elf("not ARM"));
    }
    if header.e_entry(e) != LINK {
        return Err(Error::Elf("entry is not the link address"));
    }
    let segments = header
        .program_headers(e, elf_bytes)
        .map_err(|_| Error::Elf("bad program headers"))?;
    let mut code = Vec::new();
    for s in segments.iter().filter(|s| s.p_type(e) == PT_LOAD) {
        let (paddr, vaddr, memsz) = (s.p_paddr(e), s.p_vaddr(e), s.p_memsz(e));
        let bytes = s
            .data(e, elf_bytes)
            .map_err(|_| Error::Elf("segment outside the file"))?;
        if vaddr
            .checked_add(memsz)
            .is_none_or(|end| end > ram::LOADER_END)
        {
            return Err(Error::Elf("loads past the loader's memory"));
        }
        if bytes.is_empty() {
            continue;
        }
        let at = paddr
            .checked_sub(LINK)
            .ok_or(Error::Elf("loads below the link address"))? as usize;
        if at + bytes.len() > BOOT_IMAGE_MAX {
            return Err(Error::Size);
        }
        code.resize(code.len().max(at + bytes.len()), 0);
        code[at..at + bytes.len()].copy_from_slice(bytes);
    }
    if HEADER_LEN + code.len() + 4 > BOOT_IMAGE_MAX {
        return Err(Error::Size);
    }
    let image = wrap(&code);
    match check_boot_image(&image)? {
        Some(_) => Ok(image),
        None => Err(Error::Elf("no loader id")),
    }
}

/// A boot image of `code`, which runs from [`LINK`].
#[cfg(any(feature = "std", test))]
pub fn wrap(code: &[u8]) -> Vec<u8> {
    let size = HEADER_LEN + code.len() + 4;
    let mut image = vec![0; HEADER_LEN];
    image[..4].copy_from_slice(&LINK.to_le_bytes());
    image[4..8].copy_from_slice(&(size as u32).to_le_bytes());
    image[8..12].copy_from_slice(&MAGIC.to_le_bytes());
    image.extend_from_slice(code);
    let sum = stock::byte_sum(&image);
    image.extend_from_slice(&sum.to_le_bytes());
    image
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sim::sample;

    const ID: LoaderId = LoaderId {
        major: 3,
        minor: 5,
        patch: 1,
    };

    #[test]
    fn checks_boot_images() {
        let image = sample::loader(ID);
        assert_eq!(check_boot_image(&image), Ok(Some(ID)));
        assert_eq!(check_boot_image(&wrap(&[0; 64])), Ok(None));

        let broken = |at: usize, f: fn(&mut u8)| {
            let mut i = image.clone();
            f(&mut i[at]);
            check_boot_image(&i)
        };
        assert_eq!(broken(0x08, |b| *b ^= 1), Err(Error::Magic));
        assert_eq!(broken(0x04, |b| *b ^= 1), Err(Error::Size));
        assert_eq!(broken(0x60, |b| *b ^= 1), Err(Error::Sum));
        // With the sum kept, the address and the padding still count.
        let fixed = |at: usize, v: u8| {
            let mut i = image.clone();
            let n = i.len();
            i[at] = v;
            let sum = stock::byte_sum(&i[..n - 4]);
            i[n - 4..].copy_from_slice(&sum.to_le_bytes());
            check_boot_image(&i)
        };
        assert_eq!(fixed(0x01, 0x80), Err(Error::RunAddr));
        assert_eq!(fixed(0x20, 1), Err(Error::Padding));
        assert_eq!(check_boot_image(&image[..0x43]), Err(Error::Short));
        assert_eq!(
            check_boot_image(&wrap(&vec![0; BOOT_IMAGE_MAX])),
            Err(Error::Size)
        );
    }

    #[test]
    fn builds_the_element() {
        let image = sample::loader(ID);
        let bytes = element(&image).unwrap();
        let e = parse_element(&bytes).unwrap();
        assert_eq!(e.commit(), 0);
        assert_eq!(e.name(), b"BootBlock");
        assert_eq!(e.version(), b"3.5.1");
        assert_eq!(e.checksum(), Some(Checksum::WithPayloadSum));
        assert_eq!(e.payload_sum_ok(), Some(true));
        assert_eq!(e.payload(), Some(&image[..]));
        assert_eq!(e.header_len() % 4, 0);
        let (at, sum) = stock::metadata_checksum(e.header()).unwrap();
        assert_eq!(&e.header()[at], format!("{sum:#010x}").as_bytes());
        assert_eq!(classify(e.payload().unwrap()), Payload::Odp(ID));

        let mut bad = image.clone();
        bad[0x60] ^= 1;
        assert_eq!(element(&bad), Err(Error::Sum));
    }

    #[test]
    fn lists_header_mismatches() {
        let ours = element(&sample::loader(ID)).unwrap();
        let ours = parse_element(&ours).unwrap();
        assert_eq!(mismatches(&ours, &ours), []);

        let mut payload = sample::u_boot_image();
        payload[0x08] ^= 1;
        let stock = sample::element("BootBlock", &payload, Checksum::Words);
        let stock = parse_element(&stock).unwrap();
        let fields: Vec<_> = mismatches(&stock, &ours).iter().map(|m| m.field).collect();
        assert_eq!(
            fields,
            ["options", "header checksum", "header length", "payload"]
        );
    }

    #[test]
    fn parses_an_element_in_a_block() {
        let bytes = element(&sample::loader(ID)).unwrap();
        assert_eq!(parse_element(&bytes[..bytes.len() - 1]), Err(Error::Short));
        let mut long = bytes.clone();
        long[4..8].copy_from_slice(&BLOCK.to_le_bytes());
        long.resize(2 * BLOCK as usize, 0);
        assert_eq!(parse_element(&long), Err(Error::TooBig));
    }

    #[test]
    fn classifies_payloads() {
        assert_eq!(classify(&sample::u_boot_image()), Payload::UBoot);
        assert_eq!(classify(&wrap(&[0; 64])), Payload::Unknown);
        assert_eq!(classify(&[0xff; 4096]), Payload::Unknown);
    }

    #[test]
    fn picks_the_first_good_block_from_4() {
        assert_eq!(block(|_| false), Some(4));
        assert_eq!(block(|b| b < 7), Some(7));
        assert_eq!(block(|b| b != 3 && b != 16), None);
    }

    struct Segment {
        paddr: u32,
        bytes: Vec<u8>,
        memsz: u32,
    }

    fn elf(entry: u32, segments: &[Segment]) -> Vec<u8> {
        let phoff = 52;
        let mut data_at = phoff + 32 * segments.len();
        let mut out = Vec::new();
        out.extend_from_slice(&[0x7f, b'E', b'L', b'F', 1, 1, 1]);
        out.resize(16, 0);
        // ET_EXEC, EM_ARM.
        for v in [2u16, 40] {
            out.extend_from_slice(&v.to_le_bytes());
        }
        for v in [1, entry, phoff as u32, 0, 0x0500_0000] {
            out.extend_from_slice(&v.to_le_bytes());
        }
        for v in [52u16, 32, segments.len() as u16, 40, 0, 0] {
            out.extend_from_slice(&v.to_le_bytes());
        }
        for s in segments {
            let len = s.bytes.len() as u32;
            for v in [1, data_at as u32, s.paddr, s.paddr, len, s.memsz, 7, 4] {
                out.extend_from_slice(&v.to_le_bytes());
            }
            data_at += s.bytes.len();
        }
        for s in segments {
            out.extend_from_slice(&s.bytes);
        }
        out
    }

    #[test]
    fn makes_a_boot_image_from_an_elf() {
        let id = &sample::loader(ID)[HEADER_LEN..HEADER_LEN + 20];
        let text = Segment {
            paddr: LINK,
            bytes: id.to_vec(),
            memsz: id.len() as u32,
        };
        let data = Segment {
            paddr: LINK + 0x20,
            bytes: vec![0xab; 8],
            memsz: 8,
        };
        let bss = Segment {
            paddr: LINK + 0x28,
            bytes: Vec::new(),
            memsz: 0x1000,
        };
        let image = boot_image(&elf(LINK, &[text, data, bss])).unwrap();
        assert_eq!(check_boot_image(&image), Ok(Some(ID)));
        let code = &image[HEADER_LEN..image.len() - 4];
        assert_eq!(&code[..20], id);
        assert_eq!(&code[20..0x20], &[0; 12]);
        assert_eq!(&code[0x20..], &[0xab; 8]);

        let seg = |paddr, bytes: &[u8], memsz| Segment {
            paddr,
            bytes: bytes.to_vec(),
            memsz,
        };
        assert_eq!(
            boot_image(&elf(LINK + 4, &[seg(LINK, id, 20)])),
            Err(Error::Elf("entry is not the link address"))
        );
        assert_eq!(
            boot_image(&elf(LINK, &[seg(LINK, id, ram::LOADER_END)])),
            Err(Error::Elf("loads past the loader's memory"))
        );
        assert_eq!(
            boot_image(&elf(LINK, &[seg(LINK, &[0; 20], 20)])),
            Err(Error::Elf("no loader id"))
        );
        assert_eq!(
            boot_image(b"not an elf"),
            Err(Error::Elf("not a 32-bit little-endian ELF"))
        );
    }
}
