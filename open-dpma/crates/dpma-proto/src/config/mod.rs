//! The settings of Open Desk Phone devices, package
//! `opendeskphone.config.v1` (`proto/opendeskphone/config/v1/`): what a
//! server provisions ([`PhoneConfig`]), what a device keeps, and the board
//! defaults, all as [`Config`] layers.
//!
//! - [`Fields`] overlays one layer onto another and reads and writes a
//!   setting by its path, e.g., `audio.ringer_volume` or
//!   `lines.2.call_waiting`.
//! - [`layers`] resolves the effective configuration of a device from its
//!   layers, network profiles, and locks.
//! - [`stock`] maps the setting IDs of the stock D-series firmware to paths.
//! - [`wire`] negotiates the format with a server and decodes its replies.
//! - [`server`] (feature `server`) is the configuration of Open DPMA,
//!   package `opendeskphone.dpma.v1` (`proto/opendeskphone/dpma/v1/`),
//!   which writes phone settings as [`Config`].
//!
//! The protobuf text format of these types needs the `config-text`
//! feature.

#[allow(clippy::all, missing_docs)]
mod v1 {
    include!(concat!(env!("OUT_DIR"), "/opendeskphone.config.v1.rs"));
}
pub use v1::*;

#[cfg(feature = "server")]
pub mod server;

mod fields;
pub mod layers;
pub mod stock;
pub mod wire;

pub use fields::{list_text, path_covers, path_key, Fields, PathError};
