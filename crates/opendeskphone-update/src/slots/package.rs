//! Reading an OTA package into a slot on any [`Platform`]: the checks of
//! its manifest, the slot, the writes of its images, and the commit.

use std::io::Read;

use odp_boot_slots::image::{self, HEADER_LEN, Kind};
use odp_boot_slots::{Env, Slot, policy};
use opendeskphone_hal::Mtd;
use opendeskphone_ota::proto::{Image, Manifest};
use opendeskphone_ota::{Handler, ImageReader, Target};
use opendeskphone_state::UpdatePhase;
use semver::Version;
use sha2::{Digest, Sha256};

use super::state::BootState;
use super::{LoaderHost, LoaderState, Platform, RECOVERY, Running, bank, rootfs, slot, ubi};
use crate::error::{Result, UpdateError};
use crate::flash::{self, OnBlockFailure};
use crate::install::{Options, Staged, Target as Installed};

/// An image in flash, for the read-back.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Written {
    /// The partition or UBI volume.
    pub name: String,
    pub volume: bool,
    pub size: u64,
    pub sha256: Vec<u8>,
}

/// What identifies the firmware in a slot: its kernel's and root file
/// system's sizes and SHA-256s.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SlotImage {
    pub kernel_size: u64,
    pub kernel_sha256: [u8; 32],
    pub rootfs_size: u64,
    pub rootfs_sha256: [u8; 32],
}

/// What a firmware package's manifest says.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PackageInfo {
    /// The models the package installs on.
    pub models: Vec<String>,
    pub version: String,
    pub image: SlotImage,
}

/// The loader a firmware package carries, and what the install does with
/// it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CarriedLoader {
    /// For the commit to write, before the slot.
    Pending(Vec<u8>),
    Written,
    /// The boot code loads the loader already.
    Current,
    /// Checked, and left out by a dry run.
    DryRun,
    /// Left out: the running system never writes the loader, as from a
    /// VVX's XMODEM boot.
    Kept,
}

/// A package read and checked.
#[derive(Debug)]
pub(crate) enum Package {
    /// A firmware package, in `slot` and read back.
    Firmware {
        slot: Slot,
        version: String,
        written: Vec<Written>,
        loader: Option<CarriedLoader>,
    },
    Loader {
        version: Version,
        loader: Vec<u8>,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Role {
    Kernel,
    Rootfs,
    Recovery,
    Loader,
    MigrationProgram,
}

/// What a manifest asks for.
#[derive(Debug, PartialEq, Eq)]
struct Plan {
    version: Version,
    loader: bool,
}

/// Reads a package from `reader` and checks every image's size and
/// SHA-256.  With `write`, a firmware package goes into the slot that
/// [`target`] picks, which the boot state marks invalid first, and is read
/// back; nothing commits the slot.  The package's loader waits for the
/// commit, except under [`LoaderState::First`], where the loader is written
/// as it arrives, through `host`.  Before the first write, the platform
/// settles the flash ([`Platform::settle`]), which may need `host`.  With
/// `options.dry_run` too, the root file system and the loader are left
/// out, and UBI is left alone.  `model` is the phone's model, as packages
/// name it, which a package must name unless `options.allow_other_model`,
/// and `variant` the board's variant, which picks among the images
/// ([`installs`]).
#[allow(clippy::too_many_arguments)]
pub(crate) fn read(
    platform: &dyn Platform,
    mtd: &mut dyn Mtd,
    running: &Running,
    model: &'static str,
    variant: &'static str,
    reader: impl Read,
    write: bool,
    options: &Options,
    host: Option<&mut (dyn LoaderHost + '_)>,
    phase: &mut dyn FnMut(UpdatePhase),
) -> Result<Package> {
    let mut install = Install {
        platform,
        mtd,
        running,
        host: host.map(|h| h as &mut dyn LoaderHost),
        model,
        variant,
        allow_other_model: options.allow_other_model,
        write,
        dry_run: options.dry_run,
        phase,
        failure: None,
        plan: None,
        slot: None,
        claimed: false,
        recovery: false,
        loader_state: LoaderState::AtCommit,
        ubi_ready: false,
        written: Vec::new(),
        loader: None,
        carried: None,
        skipped: Vec::new(),
    };
    if let Err(e) = opendeskphone_ota::read(reader, &mut install) {
        return Err(install.failure.take().unwrap_or(match e {
            opendeskphone_ota::Error::Io(e) => UpdateError::Io(e),
            opendeskphone_ota::Error::Invalid(m) => UpdateError::Image(m),
        }));
    }
    let Install {
        mtd,
        phase,
        plan,
        slot,
        written,
        loader,
        carried,
        ..
    } = install;
    let plan = plan.expect("the manifest comes first");
    if plan.loader {
        return Ok(Package::Loader {
            version: plan.version,
            loader: loader.expect("a loader package's image"),
        });
    }
    if write {
        verify(mtd, &written, phase)?;
    }
    Ok(Package::Firmware {
        slot: slot.expect("a firmware package's slot"),
        version: plan.version.to_string(),
        written,
        loader: carried,
    })
}

/// The slot a firmware package goes to: the slot not running, or, from
/// recovery or an XMODEM boot, the slot other than the confirmed one, or A
/// when the confirmed slot is invalid.  Refused from a slot while
/// `odp_slot` is on trial: the trial's slot or the only confirmed slot
/// would be overwritten.
pub(crate) fn target(running: &Running, env: &Env) -> Result<Slot> {
    match running.boot.slot() {
        Some(_) if policy::on_trial(env) => Err(UpdateError::Refused(format!(
            "slot {} is on trial; installing now would overwrite it or the slot to return to.  \
             Let it come up and confirm, or restart until it rolls back",
            policy::confirmed(env).other().name()
        ))),
        Some(s) => Ok(s.other()),
        None => {
            let c = policy::confirmed(env);
            Ok(match policy::version(env, c) {
                Some(_) => c.other(),
                None => Slot::A,
            })
        }
    }
}

/// Reads each image back and compares its SHA-256.
pub(crate) fn verify(
    mtd: &mut dyn Mtd,
    written: &[Written],
    phase: &mut dyn FnMut(UpdatePhase),
) -> Result<()> {
    let total: u64 = written.iter().map(|w| w.size).sum();
    let mut before = 0;
    phase(UpdatePhase::Verifying { percent: 0 });
    for w in written {
        let mut progress = |d: u64, _| {
            phase(UpdatePhase::Verifying {
                percent: flash::percent(before + d, total),
            })
        };
        let mut sha = Sha256::new();
        if w.volume {
            let mut vol = mtd.ubi_volume(&w.name)?;
            let mut buf = vec![0; CHUNK];
            let mut done = 0;
            while done < w.size {
                let n = (w.size - done).min(CHUNK as u64) as usize;
                vol.read(done, &mut buf[..n])?;
                sha.update(&buf[..n]);
                done += n as u64;
                progress(done, w.size);
            }
        } else {
            let mut part = mtd.open(&w.name)?;
            flash::read_back(part.as_mut(), w.size, true, &mut progress, |d| {
                sha.update(d)
            })?;
        }
        if sha.finalize()[..] != w.sha256[..] {
            return Err(UpdateError::Verify(format!(
                "{} does not read back as written",
                w.name
            )));
        }
        before += w.size;
    }
    Ok(())
}

/// Bytes per volume write and read.
const CHUNK: usize = 64 * 1024;

/// Reads a firmware package's manifest from `start`, the package's first
/// bytes, for a board of `variant`.
pub(crate) fn info(start: &[u8], variant: &str) -> Result<PackageInfo> {
    let m = opendeskphone_ota::read_manifest(start).map_err(|e| match e {
        opendeskphone_ota::Error::Io(e) => UpdateError::Io(e),
        opendeskphone_ota::Error::Invalid(m) => UpdateError::Image(m),
    })?;
    let image = |r: Role| {
        let i = m
            .images
            .iter()
            .filter(|i| installs(&m, i, variant))
            .find(|i| role(i).is_ok_and(|x| x == r))
            .ok_or_else(|| UpdateError::Image(format!("the package has no {r:?} image")))?;
        let sha256 = i.sha256[..]
            .try_into()
            .expect("a checked manifest's SHA-256");
        Ok::<_, UpdateError>((i.size, sha256))
    };
    let ((kernel_size, kernel_sha256), (rootfs_size, rootfs_sha256)) =
        (image(Role::Kernel)?, image(Role::Rootfs)?);
    let v = m
        .version
        .as_option()
        .ok_or_else(|| UpdateError::Image("the package has no version".into()))?;
    Ok(PackageInfo {
        models: m.models.iter().map(|x| x.name.clone()).collect(),
        version: format!("{}.{}.{}", v.major, v.minor, v.patch),
        image: SlotImage {
            kernel_size,
            kernel_sha256,
            rootfs_size,
            rootfs_sha256,
        },
    })
}

/// Reads the firmware in `slot` and hashes it.
pub(crate) fn slot_image(mtd: &mut dyn Mtd, slot: Slot) -> Result<SlotImage> {
    let mut part = mtd.open(slot.kernel_name())?;
    let mut head = [0; HEADER_LEN];
    opendeskphone_hal::read_skip_bad(part.as_mut(), 0, &mut head)?;
    let h = image::Header::parse(&head)
        .map_err(|e| UpdateError::Image(format!("{}: {e}", part.info().name)))?;
    let kernel_size = (HEADER_LEN + h.size as usize) as u64;
    let mut sha = Sha256::new();
    flash::read_back(
        part.as_mut(),
        kernel_size,
        false,
        |_, _| {},
        |d| sha.update(d),
    )?;
    let kernel_sha256 = sha.finalize().into();
    let mut vol = mtd.ubi_volume(rootfs(slot))?;
    let rootfs_size = vol.data_len()?;
    let mut sha = Sha256::new();
    let mut buf = vec![0; CHUNK];
    let mut done = 0;
    while done < rootfs_size {
        let n = (rootfs_size - done).min(CHUNK as u64) as usize;
        vol.read(done, &mut buf[..n])?;
        sha.update(&buf[..n]);
        done += n as u64;
    }
    Ok(SlotImage {
        kernel_size,
        kernel_sha256,
        rootfs_size,
        rootfs_sha256: sha.finalize().into(),
    })
}

fn plan(m: &Manifest, model: &str, variant: &str, allow_other_model: bool) -> Result<Plan> {
    let v = m
        .version
        .as_option()
        .ok_or_else(|| UpdateError::Image("the package has no version".into()))?;
    let version = Version::new(v.major.into(), v.minor.into(), v.patch.into());
    if !allow_other_model && !m.models.iter().any(|x| x.name == model) {
        let names: Vec<_> = m.models.iter().map(|x| x.name.as_str()).collect();
        return Err(UpdateError::WrongModel {
            image: match names.is_empty() {
                true => "no model".into(),
                false => names.join(", "),
            },
            phone: model.into(),
        });
    }
    let images: Vec<_> = m
        .images
        .iter()
        .filter(|i| installs(m, i, variant))
        .collect();
    let roles = images.iter().map(|i| role(i)).collect::<Result<Vec<_>>>()?;
    for (i, r) in roles.iter().enumerate() {
        if roles[..i].contains(r) {
            return Err(UpdateError::Image(format!(
                "{}: a second {r:?} image",
                images[i].entry
            )));
        }
    }
    let firmware = roles.contains(&Role::Kernel) || roles.contains(&Role::Rootfs);
    if roles.contains(&Role::Loader) && !firmware {
        if roles.len() > 1 {
            return Err(UpdateError::Image(
                "a loader package carries only the loader".into(),
            ));
        }
        return Ok(Plan {
            version,
            loader: true,
        });
    }
    for r in [Role::Kernel, Role::Rootfs] {
        if !roles.contains(&r) {
            return Err(UpdateError::Image(format!(
                "the package has no {r:?} image"
            )));
        }
    }
    Ok(Plan {
        version,
        loader: false,
    })
}

/// Refuses `m` unless `loader`, the loader the phone runs after the
/// install, meets the manifest's `min_loader`.
fn min_loader(m: &Manifest, loader: Option<&Version>) -> Result<()> {
    let Some(min) = m.min_loader.as_option() else {
        return Ok(());
    };
    let min = Version::new(min.major.into(), min.minor.into(), min.patch.into());
    match loader {
        Some(l) if *l >= min => Ok(()),
        Some(l) => Err(UpdateError::Refused(format!(
            "the package needs loader {min} or later; the phone would run {l}"
        ))),
        None => Err(UpdateError::Refused(format!(
            "the package needs loader {min} or later; the running loader's version is unknown"
        ))),
    }
}

/// Whether `image`, of `m`, installs on a board of `variant`: an image of
/// a partition for the variant takes the place of the image of the same
/// partition without a variant, and another variant's image is left out.
fn installs(m: &Manifest, image: &Image, variant: &str) -> bool {
    let Some(Target::Partition(p)) = &image.target else {
        return true;
    };
    if !p.variant.is_empty() {
        return p.variant == variant;
    }
    variant.is_empty()
        || !m.images.iter().any(|i| {
            matches!(&i.target, Some(Target::Partition(q))
                if q.name == p.name && q.slotted == p.slotted && q.variant == variant)
        })
}

fn role(image: &Image) -> Result<Role> {
    match &image.target {
        Some(Target::Partition(p)) if p.name == "kernel" && p.slotted => Ok(Role::Kernel),
        Some(Target::Partition(p)) if p.name == RECOVERY && !p.slotted => Ok(Role::Recovery),
        Some(Target::Volume(v)) if v.name == "rootfs" && v.slotted => Ok(Role::Rootfs),
        Some(Target::Loader(_)) => Ok(Role::Loader),
        Some(Target::MigrationProgram(_)) => Ok(Role::MigrationProgram),
        _ => Err(UpdateError::Image(format!(
            "{}: a target this phone does not have",
            image.entry
        ))),
    }
}

struct Install<'a, 'p> {
    platform: &'a dyn Platform,
    mtd: &'a mut dyn Mtd,
    running: &'a Running,
    host: Option<&'p mut dyn LoaderHost>,
    model: &'static str,
    variant: &'static str,
    allow_other_model: bool,
    write: bool,
    /// Leave the root file system and UBI alone.
    dry_run: bool,
    phase: &'p mut dyn FnMut(UpdatePhase),
    /// Why the read stopped, when a check or a write stopped it.
    failure: Option<UpdateError>,
    plan: Option<Plan>,
    slot: Option<Slot>,
    /// Whether the boot state marks the slot invalid.
    claimed: bool,
    /// Recovery has one copy, so only a confirmed slot, which still boots
    /// should the write be cut, rewrites it.
    recovery: bool,
    loader_state: LoaderState,
    /// Whether this install attached UBI, or formatted it.
    ubi_ready: bool,
    written: Vec<Written>,
    /// A loader package's loader.
    loader: Option<Vec<u8>>,
    carried: Option<CarriedLoader>,
    /// The entries of the images for another board variant.
    skipped: Vec<String>,
}

impl Install<'_, '_> {
    fn fail<T>(&mut self, r: Result<T>) -> std::result::Result<T, opendeskphone_ota::Error> {
        r.map_err(|e| {
            let m = e.to_string();
            self.failure = Some(e);
            opendeskphone_ota::Error::Invalid(m)
        })
    }

    fn check(&mut self, m: &Manifest) -> Result<()> {
        let plan = plan(m, self.model, self.variant, self.allow_other_model)?;
        self.skipped = m
            .images
            .iter()
            .filter(|i| !installs(m, i, self.variant))
            .map(|i| i.entry.clone())
            .collect();
        let layout = self.platform.layout();
        let carried = m
            .images
            .iter()
            .position(|i| role(i).is_ok_and(|r| r == Role::Loader));
        if let Some(i) = carried.map(|at| &m.images[at])
            && i.size > layout.loader_max
        {
            return Err(UpdateError::Layout(format!(
                "the loader is {} bytes; at most {} fit",
                i.size, layout.loader_max
            )));
        }
        if plan.loader {
            min_loader(m, self.running.loader.as_ref())?;
            self.plan = Some(plan);
            return Ok(());
        }
        let mut state = BootState::open(self.mtd)?;
        self.loader_state = self
            .platform
            .loader_state(self.mtd, self.running, &state.env())?;
        // Every install but a dry run ends with the package's loader in
        // use, where the running system writes loaders.
        let after = match carried {
            Some(_) if !self.dry_run && self.loader_state != LoaderState::Never => {
                Some(&plan.version)
            }
            _ => self.running.loader.as_ref(),
        };
        min_loader(m, after)?;
        if self.loader_state == LoaderState::First {
            self.check_first(m, carried)?;
        }
        let slot = target(self.running, &state.env())?;
        if self.write {
            self.platform
                .settle(self.mtd, self.host.as_deref_mut(), self.dry_run)?;
            // The settle can save the boot state.
            state = BootState::open(self.mtd)?;
        }
        self.recovery = self.running.confirmed(&state.env());
        for image in m.images.iter().filter(|i| installs(m, i, self.variant)) {
            let (name, size) = (image.entry.as_str(), image.size);
            let room = match role(image)? {
                Role::Kernel => self
                    .capacity(slot.kernel_name())?
                    .min(layout.kernel_max.unwrap_or(u64::MAX)),
                Role::Recovery if self.recovery => self
                    .capacity(RECOVERY)?
                    .min(layout.recovery_max.unwrap_or(u64::MAX)),
                Role::Recovery | Role::Loader | Role::MigrationProgram => continue,
                Role::Rootfs => self.rootfs_room(slot)?,
            };
            if size > room {
                return Err(UpdateError::Layout(format!(
                    "{name} is {size} bytes; slot {} holds {room}",
                    slot.name()
                )));
            }
        }
        log::info!(
            "firmware update: {} {} into slot {}",
            self.model,
            plan.version,
            slot.name()
        );
        self.slot = Some(slot);
        self.plan = Some(plan);
        Ok(())
    }

    /// Under [`LoaderState::First`], refuses a package without a loader,
    /// or whose loader follows an image that writes, and a write without
    /// `host`.
    fn check_first(&self, m: &Manifest, carried: Option<usize>) -> Result<()> {
        let Some(at) = carried else {
            return Err(UpdateError::Refused(
                "the phone runs no Open Desk Phone loader from flash yet; install a package \
                 that carries the loader"
                    .into(),
            ));
        };
        if m.images[..at]
            .iter()
            .any(|i| matches!(role(i), Ok(Role::Kernel | Role::Rootfs | Role::Recovery)))
        {
            return Err(UpdateError::Refused(format!(
                "{}: the loader goes into flash before any slot write, so the package must \
                 carry the loader before the slot's images",
                m.images[at].entry
            )));
        }
        if self.write && !self.dry_run && self.host.is_none() {
            return Err(UpdateError::Refused(
                "writing the package's loader needs the watchdog's feeder".into(),
            ));
        }
        Ok(())
    }

    /// Marks the slot invalid before its first write, so that a package
    /// refused before then leaves the slot as it was.
    fn claim(&mut self) -> Result<()> {
        if !self.claimed {
            let mut state = BootState::open(self.mtd)?;
            let mut env = state.env();
            policy::invalidate(&mut env, self.slot.expect("checked"));
            state.save(&env)?;
            self.claimed = true;
        }
        Ok(())
    }

    /// Outside a slot, nothing attached UBI at boot: a write attaches it,
    /// formatting `ubi` unless it holds the layout's volumes, and a check
    /// leaves it alone, as does a dry run.  Under [`LoaderState::First`],
    /// the attach waits for the root file system's write, after the
    /// loader's.
    fn rootfs_room(&mut self, slot: Slot) -> Result<u64> {
        let volume = self.platform.layout().rootfs(slot);
        let from_slot = self.running.boot.slot().is_some();
        let later = !from_slot && self.loader_state == LoaderState::First;
        if self.dry_run || !(self.write || from_slot) || later {
            return Ok(volume.bytes.expect("a root volume's size"));
        }
        if !from_slot {
            self.prepare_ubi()?;
        }
        let vol = self.mtd.ubi_volume(volume.name)?;
        if !vol.info().is_static {
            return Err(UpdateError::Layout(format!(
                "{} is not a static volume",
                vol.info().name
            )));
        }
        Ok(vol.info().size)
    }

    fn prepare_ubi(&mut self) -> Result<()> {
        if !self.ubi_ready {
            ubi::prepare(self.mtd, &self.platform.layout().volumes, self.phase)?;
            self.ubi_ready = true;
        }
        Ok(())
    }

    fn capacity(&mut self, name: &str) -> Result<u64> {
        Ok(flash::capacity(self.mtd.open(name)?.as_mut())?.0)
    }

    fn image(&mut self, image: &Image, data: &mut ImageReader<'_>) -> Result<()> {
        let size = image.size;
        let role = role(image)?;
        if role == Role::MigrationProgram {
            return Ok(());
        }
        if self.skipped.contains(&image.entry) {
            log::info!("firmware update: {} is for another board", image.entry);
            return Ok(());
        }
        if role == Role::Loader {
            let mut loader = Vec::new();
            data.read_to_end(&mut loader)?;
            match self.plan.as_ref().expect("checked").loader {
                true => self.loader = Some(loader),
                false => self.carried = Some(self.carried(loader)?),
            }
            return Ok(());
        }
        if role == Role::Rootfs {
            if self.write && !self.dry_run {
                self.write_volume(image, data)?;
            }
            return Ok(());
        }
        let mut head = vec![0; HEADER_LEN.min(size as usize)];
        data.read_exact(&mut head)?;
        match image::check_header(&self.platform.layout().ram, &head, size) {
            Ok((_, Kind::Kernel)) => {}
            Ok(_) => {
                return Err(UpdateError::Image(format!("{}: not a kernel", image.entry)));
            }
            Err(e) => return Err(UpdateError::Image(format!("{}: {e}", image.entry))),
        }
        if !self.write {
            return Ok(());
        }
        let slot = self.slot.expect("checked");
        let name = match role {
            Role::Kernel => slot.kernel_name(),
            _ if !self.recovery => {
                log::info!("firmware update: {RECOVERY} is skipped");
                return Ok(());
            }
            _ if self.installed(RECOVERY, size)?[..] == image.sha256[..] => {
                log::info!("firmware update: {RECOVERY} is current");
                return Ok(());
            }
            _ => RECOVERY,
        };
        if role == Role::Kernel {
            self.claim()?;
        }
        let mut part = self.mtd.open(name)?;
        let phase = &mut *self.phase;
        phase(UpdatePhase::Erasing { percent: 0 });
        flash::erase_all(part.as_mut(), OnBlockFailure::Fail, |d, t| {
            phase(UpdatePhase::Erasing {
                percent: flash::percent(d, t),
            })
        })?;
        phase(UpdatePhase::WritingKernel { percent: 0 });
        flash::program(
            part.as_mut(),
            &head,
            data,
            size,
            OnBlockFailure::Fail,
            |d, t| {
                phase(UpdatePhase::WritingKernel {
                    percent: flash::percent(d, t),
                })
            },
        )?;
        self.written.push(Written {
            name: name.into(),
            volume: false,
            size,
            sha256: image.sha256.clone(),
        });
        Ok(())
    }

    fn write_volume(&mut self, image: &Image, data: &mut ImageReader<'_>) -> Result<()> {
        if self.running.boot.slot().is_none() {
            self.prepare_ubi()?;
        }
        self.claim()?;
        let name = rootfs(self.slot.expect("checked"));
        let mut vol = self.mtd.ubi_volume(name)?;
        (self.phase)(UpdatePhase::WritingRootfs { percent: 0 });
        vol.start_update(image.size)?;
        let mut buf = vec![0; CHUNK];
        let mut done = 0;
        while done < image.size {
            let n = data.read(&mut buf)?;
            if n == 0 {
                break;
            }
            vol.write(&buf[..n])?;
            done += n as u64;
            (self.phase)(UpdatePhase::WritingRootfs {
                percent: flash::percent(done, image.size),
            });
        }
        self.written.push(Written {
            name: name.into(),
            volume: true,
            size: image.size,
            sha256: image.sha256.clone(),
        });
        Ok(())
    }

    /// What the install does with `loader`, a firmware package's, checked
    /// against the flash as it stands: the commit writes the loader unless
    /// the boot code loads it already, or [`LoaderState`] says otherwise.
    fn carried(&mut self, loader: Vec<u8>) -> Result<CarriedLoader> {
        if self.platform.in_use(self.mtd, &loader)? {
            log::info!("firmware update: the package's loader is in use already");
            return Ok(CarriedLoader::Current);
        }
        if self.loader_state == LoaderState::Never {
            log::info!("firmware update: the running system leaves the loader in flash as is");
            return Ok(CarriedLoader::Kept);
        }
        let env = BootState::open(self.mtd)?.env();
        self.platform.plan(self.mtd, &env, &loader)?;
        if self.dry_run {
            log::info!("firmware update: a dry run leaves the loader as is");
            return Ok(CarriedLoader::DryRun);
        }
        if self.loader_state == LoaderState::First && self.write {
            let host = self.host.as_deref_mut().expect("checked");
            return self.platform.install(self.mtd, &loader, host);
        }
        Ok(CarriedLoader::Pending(loader))
    }

    /// The SHA-256 of the first `size` bytes in partition `name`; zeros
    /// when they do not read.
    fn installed(&mut self, name: &str, size: u64) -> Result<[u8; 32]> {
        let mut part = self.mtd.open(name)?;
        let mut sha = Sha256::new();
        Ok(
            match flash::read_back(part.as_mut(), size, false, |_, _| {}, |d| sha.update(d)) {
                Ok(()) => sha.finalize().into(),
                Err(_) => [0; 32],
            },
        )
    }
}

impl Handler for Install<'_, '_> {
    fn manifest(&mut self, m: &Manifest) -> std::result::Result<(), opendeskphone_ota::Error> {
        let r = self.check(m);
        self.fail(r)
    }

    fn image(
        &mut self,
        image: &Image,
        data: &mut ImageReader<'_>,
    ) -> std::result::Result<(), opendeskphone_ota::Error> {
        let r = Install::image(self, image, data);
        self.fail(r)
    }
}

/// Reads a package, and, with `write`, puts a firmware package's images in
/// their slot ([`read`]).  A loader package is checked against the flash,
/// for [`commit`].
#[allow(clippy::too_many_arguments)]
pub(crate) fn stage(
    platform: &dyn Platform,
    mtd: &mut dyn Mtd,
    running: &Running,
    model: &'static str,
    variant: &'static str,
    reader: impl Read,
    write: bool,
    options: &Options,
    host: Option<&mut (dyn LoaderHost + '_)>,
    phase: &mut dyn FnMut(UpdatePhase),
) -> Result<Staged> {
    let (version, target) = match read(
        platform, mtd, running, model, variant, reader, write, options, host, phase,
    )? {
        Package::Firmware {
            slot,
            version,
            written,
            loader,
        } => (
            version,
            Installed::Slot {
                slot: bank(slot),
                written,
                loader,
            },
        ),
        Package::Loader { version, loader } => {
            let env = BootState::open(mtd)?.env();
            plan_package_loader(platform, mtd, running, &env, &loader)?;
            (version.to_string(), Installed::Loader { loader })
        }
    };
    Ok(Staged {
        version,
        is_stock: false,
        target,
    })
}

/// Refuses a loader package's `loader` unless a confirmed slot runs, out
/// of trial, and the platform would write the loader.
fn plan_package_loader(
    platform: &dyn Platform,
    mtd: &mut dyn Mtd,
    running: &Running,
    env: &Env,
    loader: &[u8],
) -> Result<()> {
    if !running.confirmed(env) {
        return Err(UpdateError::Refused(
            "a loader is written only from a confirmed slot, out of trial".into(),
        ));
    }
    platform.plan(mtd, env, loader)
}

/// Commits what [`stage`] wrote: writes a pending loader, then saves the
/// boot state that boots the slot on trial; or writes a loader package's
/// loader.  With `reverify`, a slot is read back once more first.  Returns
/// `target` as committed.
#[allow(clippy::too_many_arguments)]
pub(crate) fn commit(
    platform: &dyn Platform,
    mtd: &mut dyn Mtd,
    running: &Running,
    version: &str,
    target: &Installed,
    reverify: bool,
    host: Option<&mut (dyn LoaderHost + '_)>,
    phase: &mut dyn FnMut(UpdatePhase),
) -> Result<Installed> {
    let env = BootState::open(mtd)?.env();
    match target {
        Installed::Slot {
            slot: bank,
            written,
            loader,
        } => {
            let slot = slot(*bank);
            if running.boot.slot() == Some(slot) {
                return Err(UpdateError::Refused(format!(
                    "slot {} holds the running system",
                    slot.name()
                )));
            }
            if self::target(running, &env)? != slot || policy::version(&env, slot).is_some() {
                return Err(UpdateError::Refused(format!(
                    "the boot state changed since slot {} was written; upload the package again",
                    slot.name()
                )));
            }
            if reverify {
                verify(mtd, written, phase)?;
            }
            phase(UpdatePhase::Committing);
            let loader = match loader {
                Some(CarriedLoader::Pending(l)) => {
                    let host = host.ok_or_else(|| {
                        UpdateError::Refused(
                            "writing the package's loader needs the watchdog's feeder".into(),
                        )
                    })?;
                    Some(platform.install(mtd, l, host)?)
                }
                l => l.clone(),
            };
            // The loader's write saves the boot state.
            let mut state = BootState::open(mtd)?;
            let mut env = state.env();
            policy::install(&mut env, slot, version.as_bytes())
                .map_err(|e| UpdateError::Layout(e.to_string()))?;
            state.save(&env)?;
            log::info!(
                "firmware update: slot {} holds {version} and boots on trial next",
                slot.name()
            );
            Ok(Installed::Slot {
                slot: *bank,
                written: written.clone(),
                loader,
            })
        }
        Installed::Loader { loader } => {
            let host = host.ok_or_else(|| {
                UpdateError::Refused("a loader write needs the watchdog's feeder".into())
            })?;
            Version::parse(version)
                .map_err(|e| UpdateError::Image(format!("loader version {version}: {e}")))?;
            plan_package_loader(platform, mtd, running, &env, loader)?;
            phase(UpdatePhase::Committing);
            platform.write(mtd, loader, host)?;
            Ok(target.clone())
        }
        _ => Err(UpdateError::Refused(
            "the image is not staged for this phone".into(),
        )),
    }
}
