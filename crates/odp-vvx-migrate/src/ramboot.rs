//! The RAM-boot module, which starts the loader from RAM on the stock
//! kernel: `init_module(2)` with [`patch`]'s bytes copies the boot image to
//! 0x4000 and enters the loader at 0x4010 as `BootL1` would, but with
//! [`RAM_BOOT_MARK`](odp_vvx_boot::ram::RAM_BOOT_MARK) in r4 and r5.  The
//! call returns only when the module refuses the image or the copy fails.

use object::read::elf::ElfFile32;
use object::{LittleEndian, Object, ObjectSection};
use odp_vvx_boot::bootblock::{self, BOOT_IMAGE_MAX};

pub const NAME: &str = "odp_vvx_ramboot";

/// The module as built; empty when the build lacks the module.
pub const MODULE: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/odp_vvx_ramboot.ko"));

const SECTION: &str = ".odp_image";
const MAGIC: &[u8; 4] = b"ODPI";

/// [`MODULE`] with `image`, a boot image, in its `.odp_image` section.
pub fn patch(image: &[u8]) -> Result<Vec<u8>, String> {
    patch_module(MODULE, image)
}

/// `module` with `image` in its `.odp_image` section: `ODPI`, the
/// image's length as a little-endian `u32`, the image, and zeros.
pub fn patch_module(module: &[u8], image: &[u8]) -> Result<Vec<u8>, String> {
    if module.is_empty() {
        return Err("this build lacks the RAM-boot module".into());
    }
    bootblock::check_boot_image(image).map_err(|e| format!("the loader: {e}"))?;
    let elf = ElfFile32::<LittleEndian>::parse(module)
        .map_err(|e| format!("the RAM-boot module: {e}"))?;
    let (at, len) = elf
        .section_by_name(SECTION)
        .and_then(|s| s.file_range())
        .ok_or(format!("the RAM-boot module lacks {SECTION}"))?;
    let (at, len) = (at as usize, len as usize);
    if module[at..].get(..4) != Some(MAGIC) {
        return Err(format!("the RAM-boot module's {SECTION} lacks its magic"));
    }
    if 8 + image.len() > len {
        return Err(format!(
            "the loader takes {} bytes, and {SECTION} holds {}",
            image.len(),
            len - 8
        ));
    }
    let mut out = module.to_vec();
    let slot = &mut out[at..at + len];
    slot[4..8].copy_from_slice(&(image.len() as u32).to_le_bytes());
    slot[8..8 + image.len()].copy_from_slice(image);
    slot[8 + image.len()..].fill(0);
    Ok(out)
}

const _: () = assert!(BOOT_IMAGE_MAX <= u32::MAX as usize);

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use object::elf::{
        EF_ARM_EABI_VER5, EM_ARM, ET_REL, R_ARM_ABS32, R_ARM_CALL, RelocationType, SHF_ALLOC,
        SHT_PROGBITS,
    };
    use object::read::elf::FileHeader;
    use object::{ObjectSymbol, RelocationFlags, RelocationTarget, SectionFlags, SymbolKind};
    use odp_vvx_boot::bootblock::{LoaderId, wrap};
    use odp_vvx_boot::ram::RAM_BOOT_MARK;
    use odp_vvx_boot::sim::sample;

    use super::*;

    const ID: LoaderId = LoaderId {
        major: 3,
        minor: 5,
        patch: 0,
    };

    /// The relocations of `section`, as offset, type, and symbol name.
    fn relocations(
        elf: &ElfFile32<LittleEndian>,
        name: &str,
    ) -> Vec<(u64, RelocationType, String)> {
        let section = elf.section_by_name(name).unwrap();
        section
            .relocations()
            .map(|(at, r)| {
                let RelocationFlags::Elf { r_type } = r.flags() else {
                    panic!("not an ELF relocation");
                };
                let RelocationTarget::Symbol(i) = r.target() else {
                    panic!("relocation without a symbol");
                };
                let sym = elf.symbol_by_index(i).unwrap();
                (at, r_type, sym.name().unwrap().to_owned())
            })
            .collect()
    }

    #[test]
    #[cfg_attr(odp_vvx_no_ramboot, ignore = "built without the RAM-boot module")]
    fn matches_the_stock_module_abi() {
        let elf = ElfFile32::<LittleEndian>::parse(MODULE).unwrap();
        let e = LittleEndian;
        let header = elf.elf_header();
        assert_eq!(header.e_machine(e), EM_ARM);
        assert_eq!(header.e_type(e), ET_REL);
        assert_eq!(header.e_flags(e).arm_eabi(), EF_ARM_EABI_VER5);

        let this = elf.section_by_name(".gnu.linkonce.this_module").unwrap();
        assert_eq!(this.size(), 0x140);
        assert_eq!(this.align(), 32);
        let name = &this.data().unwrap()[0x0c..0x0c + NAME.len() + 1];
        assert_eq!(name, format!("{NAME}\0").as_bytes());
        assert_eq!(
            relocations(&elf, ".gnu.linkonce.this_module"),
            [
                (0xb4, R_ARM_ABS32, "init_module".into()),
                (0x104, R_ARM_ABS32, "cleanup_module".into()),
            ]
        );

        let modinfo = elf.section_by_name(".modinfo").unwrap();
        let strings: Vec<&[u8]> = modinfo.data().unwrap().split(|&b| b == 0).collect();
        assert!(strings.contains(&&b"vermagic=2.6.27.18 preempt mod_unload ARMv6 "[..]));
        assert!(strings.contains(&&b"depends="[..]));
        assert!(elf.section_by_name("__versions").is_none());

        for section in elf.sections() {
            let name = section.name().unwrap();
            for (at, r_type, sym) in relocations(&elf, name) {
                assert!(
                    [R_ARM_ABS32, R_ARM_CALL].contains(&r_type),
                    "{name}+{at:#x}: relocation type {r_type} to {sym}"
                );
            }
        }

        let undefined: BTreeSet<&str> = elf
            .symbols()
            .filter(|s| s.is_undefined() && !s.name().unwrap().is_empty())
            .map(|s| s.name().unwrap())
            .collect();
        assert_eq!(undefined, BTreeSet::from(["__arm_ioremap", "printk"]));
        for name in ["init_module", "cleanup_module"] {
            let sym = elf.symbol_by_name(name).unwrap();
            assert!(sym.is_global() && sym.kind() == SymbolKind::Text, "{name}");
        }

        let image = elf.section_by_name(SECTION).unwrap();
        assert_eq!(
            image.flags(),
            SectionFlags::Elf {
                sh_type: SHT_PROGBITS,
                sh_flags: SHF_ALLOC
            }
        );
        let data = image.data().unwrap();
        assert_eq!(data.len(), 8 + BOOT_IMAGE_MAX);
        assert_eq!(&data[..4], MAGIC);
        assert!(data[4..].iter().all(|&b| b == 0));
    }

    /// The stub loads [`RAM_BOOT_MARK`] into r4 and r5 by PC-relative
    /// `ldr`s from literals inside the stub, which the module's copy takes
    /// along.
    #[test]
    #[cfg_attr(odp_vvx_no_ramboot, ignore = "built without the RAM-boot module")]
    fn the_stub_marks_a_ram_boot() {
        let elf = ElfFile32::<LittleEndian>::parse(MODULE).unwrap();
        let sym = |name| elf.symbol_by_name(name).unwrap();
        let (start, end) = (sym("ramboot_stub"), sym("ramboot_stub_end"));
        let text = elf
            .section_by_index(start.section_index().unwrap())
            .unwrap();
        assert_eq!(end.section_index(), start.section_index());
        let range = start.address()..end.address();
        assert!(
            relocations(&elf, text.name().unwrap())
                .iter()
                .all(|(at, ..)| !range.contains(at)),
            "the stub has relocations"
        );
        let stub = &text.data().unwrap()[range.start as usize..range.end as usize];
        let word = |at: usize| {
            Some(u32::from_le_bytes(
                stub.get(at..at + 4)?.try_into().unwrap(),
            ))
        };
        // ldr rN, [pc, #+imm12]: the register and the word loaded.
        let load = |at: usize| {
            let w = word(at)?;
            let lit = word(at + 8 + (w & 0xfff) as usize)?;
            (w & 0xffff_0000 == 0xe59f_0000).then_some((w >> 12 & 0xf, lit))
        };
        let loads: Vec<(u32, u32)> = (0..stub.len()).step_by(4).filter_map(load).collect();
        assert_eq!(
            loads,
            [(4, RAM_BOOT_MARK[0]), (5, RAM_BOOT_MARK[1])],
            "{loads:x?}"
        );
    }

    #[test]
    #[cfg_attr(odp_vvx_no_ramboot, ignore = "built without the RAM-boot module")]
    fn patches_the_image_in() {
        let image = sample::loader(ID);
        let patched = patch(&image).unwrap();
        let elf = ElfFile32::<LittleEndian>::parse(MODULE).unwrap();
        let (at, len) = elf.section_by_name(SECTION).unwrap().file_range().unwrap();
        let slot = &patched[at as usize..(at + len) as usize];
        assert_eq!(&slot[..4], MAGIC);
        assert_eq!(slot[4..8], (image.len() as u32).to_le_bytes());
        assert_eq!(&slot[8..8 + image.len()], &image[..]);
        assert!(slot[8 + image.len()..].iter().all(|&b| b == 0));
        assert_eq!(patched[..at as usize], MODULE[..at as usize]);
        assert_eq!(
            patched[(at + len) as usize..],
            MODULE[(at + len) as usize..]
        );

        let mut bad = image.clone();
        bad[0x60] ^= 1;
        assert!(patch(&bad).is_err());
        assert!(patch(&wrap(&vec![0; BOOT_IMAGE_MAX])).is_err());
    }
}
