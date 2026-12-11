//! The image formats of the Grandstream HT502, HT503, GXW4004, and GXW4008
//! (the HT5xx family, [`MODELS`]), which share the HT502's board and flash
//! layout: the stock update files and bundles ([`gs`]), the U-Boot image
//! of the golden partition ([`uimage`]), the factory record ([`factory`]),
//! the odp-smol bundle that installs odp-smol over stock firmware
//! ([`build`]), and the stock bundle that takes the board back
//! ([`stock`]).
//!
//! A board build is for one model (`MODEL`, from a feature).  At boot, the
//! build compares the model's key with the key [`model_key`] finds in
//! flash.
//!
//! # Stock boot chain and installer
//!
//! The stock U-Boot 1.1.3 and the `prov_dec` installer and provisioning
//! scripts of the 1.0.12 base file system behave as follows.
//!
//! ## U-Boot's partition table
//!
//! `flash_table` holds eight entries: address, size in 64 KiB blocks, and
//! flags (1: checked at boot, 2: on the second flash chip).
//!
//! | Partition | Address | Size | Checked |
//! |---|---|---|---|
//! | boot | 0x000000 | 64 KiB | no |
//! | core | 0x020000 | 640 KiB | yes |
//! | base | 0x0C0000 | 1.5 MiB | yes |
//! | prog | 0x240000 | 1.5 MiB | yes |
//! | extra | 0x3C0000 | 256 KiB | no |
//! | supp, rcvr, buffer | second chip | | skipped: the HT502 has one 4 MiB chip, so `has_ext_flash` is 0 |
//!
//! `provision_recover` behaves as in the 2012 GPL source
//! (`common/provision.c`): for core, base, and prog it reads the
//! 32-byte trailer at the end of the partition.  Without the signature, it
//! looks for a trailer with the partition's image ID at prog + the
//! partition's size − 32 and copies prog over the partition when one is
//! there.  With the signature, a first word other than the uImage magic
//! (core) or `hsqs` (base, prog) makes it erase the partition's last
//! 64 KiB.  `bootm 0xbfc20000` follows regardless (`bootcmd=run
//! flash_flash`, `bootdelay=1`).
//!
//! ## `prov_unpack_fw`: installing a bundle
//!
//! - Files are found by name, with `strstr`: the first entry whose name
//!   contains `boot`, `core`, `base`, `prog`, or `extra` is that image;
//!   the index does not matter.
//! - A bundle without a `boot` and a `prog` entry is refused ("Prog or Boot
//!   image index is incorrect").  The `boot` entry is never installed by
//!   this path and may be empty.
//! - A bundle without a `base` entry installs nothing: `prov_unpack_fw`
//!   exits 246 ("same version") whatever the other entries hold.  An empty
//!   `base` entry is refused ("Wrong file from server").
//! - An entry is installed when its `Version` or `Actual_Size` differs
//!   from the trailer of its partition (or always, with `ignore_fw_ver`).
//!   Any installed entry other than `extra` also installs the `prog`
//!   entry, because prog is the buffer the installer copies through.
//! - Entries are handled in index order, and core is handed to
//!   `provision_loadimage` only when a later entry is handled, so the
//!   `prog` entry must come after `core`.
//! - Each installed image is written as a whole partition: the body,
//!   0xFF up to `Size` − 32, then the plaintext header.
//!
//! ## `prov_pipedec_img`: checks on each image
//!
//! - `Id` must be the partition's image ID (boot 11, core 12, base 13,
//!   prog 14, extra 19).
//! - When the partition has a trailer: `ModelKey` must equal the
//!   trailer's (unless the trailer's is 0).
//! - Version: equal `Version`, `SizeUsed`, and `Id` mean "same version"
//!   (exit 246); the bundle path installs the entry anyway.  There is no
//!   ordering: an older version installs like a newer one.
//! - `FwVerMask`: the new image's mask must contain every bit of the
//!   installed trailer's mask (exit 245), unless the user set
//!   `ignore_fw_mask`.  Every stock image of the four models
//!   has 0x0003.
//! - The body's 16-bit word sum plus `Checksum` must be 0.
//! - Only whole 32-byte chunks are decrypted; a shorter last chunk is
//!   plaintext.
//!
//! # The odp-smol bundle
//!
//! `<stem>fw.bin`, e.g., `ht502fw.bin`.  Four entries, in this order: an
//! empty `<stem>boota.bin`, the golden image as `<stem>corea.bin`, the
//! application's slot as `<stem>basea.bin`, and a 32-byte erased
//! placeholder as `<stem>proga.bin`.  Each entry's header carries the
//! model's key, and the slot header's `board` the same key.  The bundles
//! of the four models differ only in the key and the names.  Base is slot A
//! and guard-a; prog is slot B and guard-b.  The installer writes the
//! golden image to core and the slot to base, each through prog, and then
//! the placeholder over prog.
//!
//! The slot is the application's slot image with `seq` 1 and its state
//! words erased, as the odp-smol updater leaves a new install, so the
//! golden image starts slot A and the application confirms the slot as
//! after any update.  The slot ends before guard-a.  On the next boot
//! U-Boot finds each trailer over a body that is not `hsqs` (the slot
//! starts with `ODPS`) and erases the partition's last sector (`guard-a`,
//! `guard-b`).  Slot B then holds no slot.  Extra is left as it is.
//!
//! ## Updates
//!
//! odp-smol installs the same bundle, by upload or download: the `base`
//! entry goes into a slot with the next `seq`, the slot that is not
//! running, or the running slot while the running slot is unconfirmed.
//! Every entry must carry the board's model key, and the `core` entry must
//! be a uImage whose CRCs check out.  Once the slot
//! is written, a confirmed slot writes the `core` entry to the golden
//! partition when the partition differs, as `prov_unpack_fw` does: the
//! body, 0xFF up to `Size` − 32, then the plaintext header.  The recovery
//! image and an unconfirmed slot leave the golden image as it is.  The
//! `boot` and `prog` entries are checked and skipped.
//!
//! The application's slot carries the boot0 that the golden image
//! installs over stock U-Boot.  At each boot, once the running slot is
//! confirmed (60 s with an address), the slot writes its boot0 to the boot
//! sector when the installed boot0's code differs, versions aside
//! ([`boot0::plan`]).  A power cut during the half-second write leaves a
//! board that does not boot.
//!
//! # Stock firmware
//!
//! odp-smol also installs Grandstream's own `<stem>fw.bin`, by upload or
//! download, which takes the board back to stock.  Only stock fills the
//! `boot` entry ([`stock::is_stock`]).  The whole bundle is held in RAM and
//! checked before the first erase: a boot, core, base, prog, and extra
//! entry, each with its partition's ID and size and the board's model
//! key, and a body that stock boots: stage 1 and U-Boot's uImage (at
//! 0x2800), the kernel's uImage, and squashfs for the rest.
//!
//! Each partition is written as `prov_unpack_fw` writes one, and left as
//! it is when it holds the entry already.  The boot entry, which
//! `prov_unpack_fw` never installs, replaces boot0 with stock stage 1 and
//! U-Boot, whose `provision_recover` stock's own updates rely on.  The
//! order keeps the board starting an image for as long as the layout
//! allows:
//!
//! 1. extra, base, and prog.  boot0 starts a slot that is left, or the
//!    golden image.
//! 2. core.  While core is written, boot0 finds no image and waits for a
//!    golden image over the console.
//! 3. odp-smol's NVRAM, erased so that its settings, passwords, and keys
//!    do not outlive odp-smol.  Stock reads only its own format and
//!    starts from its defaults.  The factory record stays.  From here on,
//!    boot0 starts stock.
//! 4. boot.  A power cut during the write of about a second leaves a board
//!    that does not boot.
//!
//! The device then reboots, as after any install, and U-Boot starts stock.

#![no_std]

extern crate alloc;
#[cfg(any(test, feature = "std"))]
extern crate std;

pub mod boot0;
#[cfg(feature = "std")]
pub mod build;
pub mod factory;
pub mod stock;
pub mod uimage;

pub use dpma_proto::firmware::grandstream as gs;
pub use factory::{Factory, FactoryError, factory_record, model_key};
pub use gs::{MODELS, Model, Port};

/// The model a board build is for, from the feature of the model's stem.
#[cfg(feature = "ht502")]
pub const MODEL: &Model = gs::HT502;
#[cfg(feature = "ht503")]
pub const MODEL: &Model = gs::HT503;
#[cfg(feature = "gxw4004")]
pub const MODEL: &Model = gs::GXW4004;
#[cfg(feature = "gxw4008")]
pub const MODEL: &Model = gs::GXW4008;
#[cfg(any(
    all(feature = "ht502", feature = "ht503"),
    all(feature = "ht502", feature = "gxw4004"),
    all(feature = "ht502", feature = "gxw4008"),
    all(feature = "ht503", feature = "gxw4004"),
    all(feature = "ht503", feature = "gxw4008"),
    all(feature = "gxw4004", feature = "gxw4008"),
))]
compile_error!("enable at most one of the features ht502, ht503, gxw4004, and gxw4008");

/// The flash chips the boards are known to carry, by autoselect ID: the
/// manufacturer and the three device words.  Erase and write are refused
/// on any other chip.
pub const FLASH_IDS: [[u16; 4]; 1] = [
    // S29GL032N, bottom boot (model 04).
    [0x0001, 0x227E, 0x221A, 0x2200],
];

/// The stock core partition, which holds the golden image.
pub const GOLDEN_OFFSET: u32 = 0x02_0000;
pub const GOLDEN_SIZE: u32 = 0x0A_0000;
/// The stock base partition: slot A and guard-a.
pub const BASE_SIZE: u32 = 0x18_0000;
/// The stock prog partition: slot B and guard-b.
pub const PROG_SIZE: u32 = 0x18_0000;
/// Slots A and B: base and prog, each without its last sector (guard-a,
/// guard-b).
pub const SLOTS: [u32; 2] = [0x0C_0000, 0x24_0000];
pub const SLOT_SIZE: u32 = 0x17_0000;

pub(crate) const CRC32: crc::Crc<u32> = crc::Crc::<u32>::new(&crc::CRC_32_ISO_HDLC);

/// The CRC-32 and length that a slot header records of the golden image
/// installed with the slot: of the `core` entry's image, as the entry's
/// header says it is used.
pub fn golden_identity(image: &[u8]) -> (u32, u32) {
    (CRC32.checksum(image), image.len() as u32)
}
