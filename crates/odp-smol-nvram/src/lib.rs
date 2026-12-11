//! odp-smol's records on NOR flash: the settings store's records, one per
//! [`Kind`], and the board's bookkeeping ([`proto::State`]), the last one
//! stored of each kind winning.
//!
//! The records live in a `sequential-storage` map over the partition,
//! keyed by kind: writes append, a full sector is compacted into the next
//! one, sectors are used in turn for wear leveling, and a power cut at any
//! point leaves each kind's previous or new record.  A partition that does
//! not hold this format (the stock configuration, or a blank chip) is
//! erased and formatted at mount.
//!
//! All records are read into RAM at mount.  [`Nvram`] is odp-smol's
//! [`Backend`] of the shared settings store.

#![no_std]

extern crate alloc;

use alloc::collections::BTreeMap;
use alloc::vec;
use alloc::vec::Vec;
use buffa::Message;
use embedded_storage_async::nor_flash::{
    MultiwriteNorFlash, NorFlash, NorFlashError, NorFlashErrorKind,
};
use opendeskphone_config::nvstore::{Backend, KINDS, Kind};
use sequential_storage::cache::{Cache, Uncached};
use sequential_storage::map::{MapConfig, MapStorage};

/// The generated `State` record.
#[allow(clippy::all)]
pub mod proto {
    include!(concat!(env!("OUT_DIR"), "/opendeskphone.smol.v1.rs"));
}

/// Kind 0 marks a formatted partition.
const FORMAT_KIND: u8 = 0;
const FORMAT: &[u8] = b"ODPN\x01";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NvramError {
    Flash(NorFlashErrorKind),
    /// The partition is not a multiple of two sectors.
    Partition,
    /// The record does not fit a sector.
    TooLarge,
    /// No room even after compaction.
    Full,
    Corrupted,
}

impl core::fmt::Display for NvramError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            NvramError::Flash(k) => write!(f, "flash error: {k:?}"),
            NvramError::Partition => f.write_str("NVRAM partition must be two sectors or more"),
            NvramError::TooLarge => f.write_str("record does not fit a flash sector"),
            NvramError::Full => f.write_str("NVRAM is full"),
            NvramError::Corrupted => f.write_str("NVRAM is corrupted"),
        }
    }
}

impl<E: NorFlashError> From<sequential_storage::Error<E>> for NvramError {
    fn from(e: sequential_storage::Error<E>) -> Self {
        use sequential_storage::Error;
        match e {
            Error::Storage { value, .. } => NvramError::Flash(value.kind()),
            Error::FullStorage => NvramError::Full,
            Error::BufferTooSmall(_) | Error::ItemTooBig => NvramError::TooLarge,
            _ => NvramError::Corrupted,
        }
    }
}

type Map<F> = MapStorage<u8, F, Cache<Uncached, Uncached, Uncached, u8>>;

pub struct Nvram<F: NorFlash> {
    map: Map<F>,
    records: BTreeMap<u8, Vec<u8>>,
    buf: Vec<u8>,
}

impl<F: NorFlash> Nvram<F> {
    /// The largest record a sector holds, with room to spare for the
    /// map's own headers.
    pub const MAX_RECORD: usize = F::ERASE_SIZE - 256;

    /// Reads every record; formats the partition when it holds none.
    pub async fn mount(flash: F) -> Result<Self, NvramError> {
        let config =
            MapConfig::try_new(0..flash.capacity() as u32).map_err(|_| NvramError::Partition)?;
        let mut nv = Self {
            map: MapStorage::new(flash, config, Cache::new_uncached()),
            records: BTreeMap::new(),
            buf: vec![0; F::ERASE_SIZE],
        };
        let formatted = matches!(
            nv.map.fetch_item::<&[u8]>(&mut nv.buf, &FORMAT_KIND).await,
            Ok(Some(f)) if f == FORMAT
        );
        if !formatted {
            nv.records.clear();
            nv.map.erase_all().await?;
            nv.map
                .store_item(&mut nv.buf, &FORMAT_KIND, &FORMAT)
                .await?;
            return Ok(nv);
        }
        for kind in KINDS.map(|k| k as u8) {
            if let Some(r) = nv.map.fetch_item::<&[u8]>(&mut nv.buf, &kind).await? {
                let r = r.to_vec();
                nv.records.insert(kind, r);
            }
        }
        Ok(nv)
    }

    /// The board's bookkeeping; a record that does not decode reads as
    /// absent.
    pub fn state(&self) -> Option<proto::State> {
        proto::State::decode_from_slice(self.records.get(&(Kind::KIND_STATE as u8))?).ok()
    }

    pub async fn store_state(&mut self, state: &proto::State) -> Result<(), NvramError> {
        self.write(Kind::KIND_STATE, &state.encode_to_vec()).await
    }

    async fn write(&mut self, kind: Kind, bytes: &[u8]) -> Result<(), NvramError> {
        if bytes.len() > Self::MAX_RECORD {
            return Err(NvramError::TooLarge);
        }
        self.map
            .store_item(&mut self.buf, &(kind as u8), &bytes)
            .await?;
        self.records.insert(kind as u8, bytes.to_vec());
        Ok(())
    }

    pub fn into_inner(self) -> F {
        self.map.destroy().0
    }
}

impl<F: NorFlash + MultiwriteNorFlash> Backend for Nvram<F> {
    type Error = NvramError;

    async fn load_all(&mut self) -> Result<Vec<(Kind, Vec<u8>)>, NvramError> {
        Ok(KINDS
            .into_iter()
            .filter_map(|k| Some((k, self.records.get(&(k as u8))?.clone())))
            .collect())
    }

    async fn store(&mut self, kind: Kind, bytes: &[u8]) -> Result<(), NvramError> {
        self.write(kind, bytes).await
    }

    async fn remove(&mut self, kind: Kind) -> Result<(), NvramError> {
        self.map.remove_item(&mut self.buf, &(kind as u8)).await?;
        self.records.remove(&(kind as u8));
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::proto::State;
    use super::*;
    use embassy_futures::block_on;
    use odp_smol_image::mock::NorMock;

    /// The HT502's: six 8 KiB sectors.
    type Flash = NorMock<0x2000>;

    fn state(n: u32) -> State {
        State {
            boot_count: n,
            rng_seed: vec![n as u8; 32],
            ..Default::default()
        }
    }

    /// A record large enough that a sector holds a few.
    fn local(n: u8) -> Vec<u8> {
        vec![n; 1500]
    }

    fn load<F: NorFlash + MultiwriteNorFlash>(nv: &mut Nvram<F>, kind: Kind) -> Option<Vec<u8>> {
        block_on(nv.load_all())
            .unwrap()
            .into_iter()
            .find_map(|(k, r)| (k == kind).then_some(r))
    }

    #[test]
    fn formats_foreign_contents() {
        let mut flash = Flash::new(6);
        // The stock configuration: "FLSH" and zlib data.
        flash.data[..4].copy_from_slice(b"FLSH");
        for (i, b) in flash.data[4..0x3000].iter_mut().enumerate() {
            *b = (i * 7) as u8;
        }
        let nv = block_on(Nvram::mount(flash)).unwrap();
        assert_eq!(nv.state(), None);
        let mut nv = block_on(Nvram::mount(nv.into_inner())).unwrap();
        block_on(nv.store_state(&state(1))).unwrap();
        let nv = block_on(Nvram::mount(nv.into_inner())).unwrap();
        assert_eq!(nv.state(), Some(state(1)));
    }

    #[test]
    fn last_record_wins_across_many_sectors() {
        let mut nv = block_on(Nvram::mount(Flash::new(6))).unwrap();
        block_on(nv.store(Kind::KIND_IDENTITY, &[1; 600])).unwrap();
        for n in 0..200 {
            block_on(nv.store(Kind::KIND_LOCAL, &local(n as u8))).unwrap();
            block_on(nv.store_state(&state(n))).unwrap();
        }
        let mut nv = block_on(Nvram::mount(nv.into_inner())).unwrap();
        assert_eq!(load(&mut nv, Kind::KIND_LOCAL), Some(local(199)));
        assert_eq!(nv.state(), Some(state(199)));
        assert_eq!(load(&mut nv, Kind::KIND_IDENTITY), Some(vec![1; 600]));
    }

    #[test]
    fn refuses_a_record_larger_than_a_sector() {
        let mut nv = block_on(Nvram::mount(Flash::new(6))).unwrap();
        let big = vec![0; Nvram::<Flash>::MAX_RECORD + 1];
        assert_eq!(
            block_on(nv.store(Kind::KIND_PROVISIONING, &big)),
            Err(NvramError::TooLarge)
        );
        let most = vec![0; Nvram::<Flash>::MAX_RECORD];
        block_on(nv.store(Kind::KIND_PROVISIONING, &most)).unwrap();
        let mut nv = block_on(Nvram::mount(nv.into_inner())).unwrap();
        assert_eq!(load(&mut nv, Kind::KIND_PROVISIONING), Some(most));
    }

    /// A power cut at every flash operation of a run of writes that goes
    /// around the sector ring leaves each kind's previous or new record.
    #[test]
    fn power_cut_at_every_operation() {
        let mut base = block_on(Nvram::mount(Flash::new(6))).unwrap();
        block_on(base.store_state(&state(0))).unwrap();
        block_on(base.store(Kind::KIND_LOCAL, &local(0))).unwrap();
        let mut flash = base.into_inner();
        flash.ops = 0;

        let writes = |nv: &mut Nvram<&mut Flash>| -> Result<(), NvramError> {
            block_on(async {
                for n in 1..=40 {
                    nv.store(Kind::KIND_LOCAL, &local(n as u8)).await?;
                    nv.store_state(&state(n)).await?;
                }
                Ok(())
            })
        };
        let mut probe = flash.clone();
        let mut nv = block_on(Nvram::mount(&mut probe)).unwrap();
        writes(&mut nv).unwrap();
        let total = probe.ops;

        for cut in 0..total {
            let mut f = flash.clone();
            f.cut_after(cut);
            if let Ok(mut nv) = block_on(Nvram::mount(&mut f)) {
                assert!(writes(&mut nv).is_err(), "cut {cut}");
            }
            f.power_on();
            let mut nv =
                block_on(Nvram::mount(&mut f)).unwrap_or_else(|e| panic!("cut {cut}: mount: {e}"));
            let l = load(&mut nv, Kind::KIND_LOCAL).expect("local");
            let s = u32::from(l[0]);
            let t = nv.state().expect("state").boot_count;
            // Local n is written before state n.
            assert!(s == t || s == t + 1, "cut {cut}: local {s}, state {t}");
            assert_eq!(l, local(s as u8), "cut {cut}");
            // The journal still takes writes.
            block_on(nv.store_state(&state(99))).unwrap_or_else(|e| panic!("cut {cut}: {e}"));
            let nv = block_on(Nvram::mount(&mut f)).unwrap();
            assert_eq!(nv.state(), Some(state(99)), "cut {cut}");
        }
    }

    mod store {
        use super::*;
        use embassy_sync::blocking_mutex::raw::NoopRawMutex;
        use opendeskphone_config::nvstore::{ConfigStore, Identity, SharedStore, Writer};

        fn open<F: NorFlash + MultiwriteNorFlash>(nv: &mut Nvram<F>) -> ConfigStore {
            ConfigStore::open(block_on(nv.load_all()).unwrap(), Default::default())
        }

        fn flush<F: NorFlash + MultiwriteNorFlash>(nv: Nvram<F>, s: ConfigStore) -> Nvram<F> {
            let shared = SharedStore::<NoopRawMutex>::new(s);
            let writer = Writer::new(&shared, nv);
            block_on(writer.flush()).unwrap();
            writer.into_backend()
        }

        fn port(s: &ConfigStore) -> Option<u32> {
            s.config().config.logging.as_option()?.port
        }

        #[test]
        fn records_survive_a_remount() {
            let mut nv = block_on(Nvram::mount(Flash::new(6))).unwrap();
            let mut s = open(&mut nv);
            s.set_identity(Identity {
                dpma_key_der: vec![1; 300],
                ..Default::default()
            });
            s.set_many(&[("logging.port", "514")]).unwrap();
            s.update_provisioning(|p| p.server_url = "sip:proxy@192.0.2.1".into());
            let nv = flush(nv, s);

            let mut nv = block_on(Nvram::mount(nv.into_inner())).unwrap();
            let mut s = open(&mut nv);
            assert_eq!(s.identity().unwrap().dpma_key_der, vec![1; 300]);
            assert_eq!(port(&s), Some(514));
            s.remove(Kind::KIND_PROVISIONING);
            let nv = flush(nv, s);

            let mut nv = block_on(Nvram::mount(nv.into_inner())).unwrap();
            let s = open(&mut nv);
            assert_eq!(s.provisioning(), None);
            assert_eq!(port(&s), Some(514));
        }

        /// A power cut during a write pass leaves each record as before or
        /// after, and a later record changes only after an earlier one.
        #[test]
        fn power_cut_during_a_write_pass() {
            let mut nv = block_on(Nvram::mount(Flash::new(6))).unwrap();
            let mut s = open(&mut nv);
            s.set_many(&[("logging.port", "1")]).unwrap();
            s.update_provisioning(|p| p.user = "a".repeat(2000));
            let mut flash = flush(nv, s).into_inner();
            flash.ops = 0;

            let pass = |mut nv: Nvram<&mut Flash>| {
                let mut s = open(&mut nv);
                s.set_many(&[("logging.port", "2")]).unwrap();
                s.remove(Kind::KIND_PROVISIONING);
                let shared = SharedStore::<NoopRawMutex>::new(s);
                block_on(Writer::new(&shared, nv).flush())
            };
            let mut probe = flash.clone();
            pass(block_on(Nvram::mount(&mut probe)).unwrap()).unwrap();
            let total = probe.ops;

            for cut in 0..total {
                let mut f = flash.clone();
                f.cut_after(cut);
                if let Ok(nv) = block_on(Nvram::mount(&mut f)) {
                    assert!(pass(nv).is_err(), "cut {cut}");
                }
                f.power_on();
                let mut nv = block_on(Nvram::mount(&mut f))
                    .unwrap_or_else(|e| panic!("cut {cut}: mount: {e}"));
                let s = open(&mut nv);
                let port = port(&s).unwrap();
                assert!(port == 1 || port == 2, "cut {cut}: {port}");
                if s.provisioning().is_none() {
                    assert_eq!(port, 2, "cut {cut}");
                }
            }
        }
    }
}
