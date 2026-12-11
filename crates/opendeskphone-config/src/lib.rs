//! Open Desk Phone configuration.
//!
//! - [`nvstore`]: the settings store of both firmwares, `no_std` with
//!   `alloc`: binary protobuf records held in RAM and written behind.
//! - A typed view of the effective configuration ([`Config`]), also
//!   `no_std` with `alloc`.
//! - With the `std` feature, the D-series: the store over files
//!   ([`ConfigStore`]), and the other `nvdata` files.
//!
//! ```no_run
//! use opendeskphone_config::{ConfigStore, Model, Nvdata};
//!
//! let nv = Nvdata::new("/nvdata");
//! ConfigStore::run_pending_factory_reset(&nv, &[])?;
//! nv.ensure_layout()?;
//! let mut store = ConfigStore::open(nv, Model::D60)?;
//! for account in store.config().accounts() {
//!     println!("{} at {:?}", account.username, account.primary);
//! }
//! let config = store.set("audio.ringer_volume", "7")?;
//! assert_eq!(config.get("audio.ringer_volume").as_deref(), Some("7"));
//! // The platform runs `Writer::new(&store.shared(), store.backend(blocking)).run()`.
//! # Ok::<(), Box<dyn std::error::Error>>(())
//! ```

#![cfg_attr(not(feature = "std"), no_std)]

extern crate alloc;

pub mod nvstore;
pub mod store_records;

#[cfg(feature = "std")]
pub mod contacts;
pub mod model;
#[cfg(feature = "std")]
pub mod nvdata;
#[cfg(feature = "std")]
pub mod palette;
#[cfg(feature = "std")]
pub mod saved;
pub mod settings;
#[cfg(feature = "std")]
pub mod store;
#[cfg(feature = "std")]
pub mod trust;
pub mod view;
#[cfg(feature = "std")]
pub use opendeskphone_config_xml::xml;

pub use dpma_proto::config as pb;
pub use model::Model;
#[cfg(feature = "std")]
pub use nvdata::{AuthorizedKey, EnetCfg, Nvdata, SavedTime, parse_authorized_key};
#[cfg(feature = "std")]
pub use palette::PaletteFile;
#[cfg(feature = "std")]
pub use settings::ThemeSync;
pub use settings::{
    IdleFunction, IdleSoftkey, IdleSoftkeys, Resolved, SettingSource, Theme, ThemeChoice, WifiIpv4,
    WifiNetwork, WifiSecurity,
};
#[cfg(feature = "std")]
pub use store::{AdminPassword, ConfigError, ConfigStore, SharedStore, Writer, phone_config};
pub use view::Config;
#[cfg(feature = "std")]
pub use xml::{Element, Node};
