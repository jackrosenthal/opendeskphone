//! Open Desk Phone configuration: the `nvdata` file layer, the stock-compatible
//! ten-layer XML merge, and a typed view of the merged result.
//!
//! Typical use:
//!
//! ```no_run
//! use opendeskphone_config::{ConfigStore, Model, Nvdata};
//!
//! let nv = Nvdata::new("/nvdata");
//! ConfigStore::run_pending_factory_reset(&nv, &[])?;
//! nv.ensure_layout()?;
//! let mut store = ConfigStore::open(nv, Model::D60, "/tmp")?;
//! let config = store.config();
//! for account in config.accounts() {
//!     println!("{} at {:?}", account.username, account.primary);
//! }
//! let config = store.set("ringer_volume", "7")?;
//! assert_eq!(config.setting("ringer_volume"), Some("7"));
//! # Ok::<(), Box<dyn std::error::Error>>(())
//! ```

pub mod contacts;
pub use opendeskphone_config_xml::merge;
pub mod model;
pub mod nvdata;
pub mod palette;
pub mod saved;
pub mod settings;
pub mod store;
pub mod trust;
pub mod view;
pub use opendeskphone_config_xml::xml;

pub use merge::NetContext;
pub use model::Model;
pub use nvdata::{AuthorizedKey, EnetCfg, Nvdata, SavedTime, parse_authorized_key};
pub use palette::PaletteFile;
pub use settings::{
    IdleFunction, IdleSoftkey, IdleSoftkeys, OpenDeskPhoneSettings, Resolved, SettingSource,
    SettingsDocument, Theme, ThemeChoice, ThemeSync, WifiIpv4, WifiNetwork, WifiSecurity,
};
pub use store::{ConfigError, ConfigStore, Layer};
pub use view::Config;
pub use xml::{Element, Node};
