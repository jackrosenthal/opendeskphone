//! What a `.rom` carries for the migration from stock: the loader and the
//! migration program, which only `odp-installer` takes from the file.

use std::fmt;

use odp_t5x_boot::loader::{BLOCK, Header};
use opendeskphone_ota::Target;
use opendeskphone_yealink_image::{BlockCipher, Error as RomError, Rom};
use sha2::{Digest, Sha256};

/// The loader's image for the partition `uboot`, and `odp-t5x-migrate`,
/// each as the `.rom` stores it, checked against the manifest.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Carried {
    pub loader: Vec<u8>,
    pub program: Vec<u8>,
}

#[derive(Debug)]
pub enum CarriedError {
    Rom(RomError),
    Manifest(String),
    /// The manifest names no image of the loader, or of the migration
    /// program: a release from before the installer could install on stock
    /// 96.86.0.20.
    Missing(&'static str),
    /// The block differs from what the manifest says.
    Mismatch(String),
    /// The loader is not an image of one block that the miniloader starts.
    Loader,
}

impl fmt::Display for CarriedError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CarriedError::Rom(e) => write!(f, ".rom file: {e}"),
            CarriedError::Manifest(why) => write!(f, ".rom file: manifest: {why}"),
            CarriedError::Missing(what) => write!(f, "the .rom file carries no {what}"),
            CarriedError::Mismatch(entry) => {
                write!(
                    f,
                    "the .rom file's block {entry} does not match its manifest"
                )
            }
            CarriedError::Loader => write!(
                f,
                "the .rom file's loader is not an image of one block that the miniloader starts"
            ),
        }
    }
}

impl std::error::Error for CarriedError {}

impl From<RomError> for CarriedError {
    fn from(e: RomError) -> Self {
        CarriedError::Rom(e)
    }
}

/// The loader and the migration program that `file`, a `.rom`, carries.
pub fn carried(file: &[u8]) -> Result<Carried, CarriedError> {
    let rom = Rom::parse(file)?;
    let manifest = rom
        .block("manifest")
        .ok_or(CarriedError::Missing("manifest"))?;
    let manifest = opendeskphone_ota::decode_manifest(&manifest.data)
        .map_err(|e| CarriedError::Manifest(e.to_string()))?;
    let block = |want: fn(&Target) -> bool, what: &'static str| -> Result<Vec<u8>, CarriedError> {
        let image = manifest
            .images
            .iter()
            .find(|i| i.target.as_ref().is_some_and(want))
            .ok_or(CarriedError::Missing(what))?;
        let entry = &image.entry;
        let plain = rom
            .block(entry)
            .filter(|b| b.header.cipher == BlockCipher::None)
            .ok_or_else(|| CarriedError::Mismatch(entry.clone()))?;
        let sha: [u8; 32] = Sha256::digest(&plain.data).into();
        if plain.data.len() as u64 != image.size || sha[..] != image.sha256[..] {
            return Err(CarriedError::Mismatch(entry.clone()));
        }
        Ok(plain.data.clone())
    };
    let loader = block(
        |t| matches!(t, Target::Loader(_)),
        "boot loader for the partition `uboot`",
    )?;
    let good = Header::parse(&loader).is_some_and(|h| {
        h.is_own() && h.image_len() == loader.len() && h.check(&loader) && loader.len() <= BLOCK
    });
    if !good {
        return Err(CarriedError::Loader);
    }
    Ok(Carried {
        loader,
        program: block(
            |t| matches!(t, Target::MigrationProgram(_)),
            "migration program",
        )?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use opendeskphone_ota::Input;
    use opendeskphone_yealink_image::{Block, Header as RomHeader, Kind};

    fn image(len: usize) -> Vec<u8> {
        let body: Vec<u8> = (0..len).map(|i| i as u8).collect();
        [Header::build(&body).as_slice(), &body].concat()
    }

    /// A `.rom` whose manifest names `loader` and `program`, with blocks
    /// that hold `loader_block` and `program_block` in turn.
    fn file(loader: &[u8], program: &[u8], loader_block: &[u8], program_block: &[u8]) -> Vec<u8> {
        let block = |name: &str, data: &[u8]| {
            Block::new(
                Kind::NAND_RAW,
                0xff,
                name,
                "3.5.0.0",
                BlockCipher::None,
                data.to_vec(),
            )
            .unwrap()
        };
        use opendeskphone_ota::proto::Loader as LoaderImage;
        let images: [(&str, opendeskphone_ota::Target, &[u8]); 2] = [
            ("t5x-boot0.img", LoaderImage::default().into(), loader),
            (
                "odp-t5x-migrate",
                opendeskphone_ota::proto::MigrationProgram::default().into(),
                program,
            ),
        ];
        let inputs: Vec<_> = images
            .iter()
            .map(|(entry, target, data)| Input {
                entry,
                target: target.clone(),
                data,
            })
            .collect();
        let manifest = opendeskphone_ota::manifest(&["T54W"], Default::default(), None, &inputs)
            .map_err(|e| e.to_string())
            .unwrap();
        Rom {
            header: RomHeader::t5x("3.5.0.0").unwrap(),
            blocks: vec![
                block("manifest", &manifest),
                block("t5x-boot0.img", loader_block),
                block("odp-t5x-migrate", program_block),
            ],
            trailer: Vec::new(),
        }
        .encode()
        .unwrap()
    }

    #[test]
    fn reads_what_a_rom_carries() {
        let (loader, program) = (image(1000), vec![9; 3000]);
        assert_eq!(
            carried(&file(&loader, &program, &loader, &program)).unwrap(),
            Carried {
                loader: loader.clone(),
                program: program.clone()
            }
        );
        let block = |name: &str, data: &[u8]| {
            Block::new(
                Kind::NAND_RAW,
                0xff,
                name,
                "3.5.0.0",
                BlockCipher::None,
                data.to_vec(),
            )
            .unwrap()
        };

        // A block that is not what the manifest names.
        assert!(matches!(
            carried(&file(&loader, &program, &loader, &[8; 3000])),
            Err(CarriedError::Mismatch(entry)) if entry == "odp-t5x-migrate"
        ));
        // A release from before the installer could install on stock
        // 96.86.0.20 carries neither.
        let manifest =
            opendeskphone_ota::manifest(&["T54W"], Default::default(), None, &[]).unwrap();
        let old = Rom {
            header: RomHeader::t5x("3.5.0.0").unwrap(),
            blocks: vec![block("manifest", &manifest)],
            trailer: Vec::new(),
        }
        .encode()
        .unwrap();
        assert_eq!(
            carried(&old).unwrap_err().to_string(),
            "the .rom file carries no boot loader for the partition `uboot`"
        );
    }

    #[test]
    fn refuses_a_loader_the_miniloader_would_not_start() {
        let (loader, program) = (image(1000), vec![9; 3000]);
        for bad in ["cut", "stock's", "damaged", "two blocks", "not an image"] {
            let mut bad_loader = loader.clone();
            match bad {
                "cut" => bad_loader.truncate(0x810),
                "stock's" => bad_loader[8..12].fill(0),
                "damaged" => bad_loader[0x810] ^= 1,
                "two blocks" => bad_loader = image(BLOCK),
                _ => bad_loader = vec![0x7f; 1000],
            }
            let e = carried(&file(&bad_loader, &program, &bad_loader, &program)).unwrap_err();
            assert!(matches!(e, CarriedError::Loader), "{bad}: {e}");
        }
    }
}
