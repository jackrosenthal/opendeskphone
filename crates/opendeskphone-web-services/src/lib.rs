//! The web UI's Connect services, as both firmwares serve them: the message
//! types of `proto/opendeskphone/v1`, and the handlers of the services the
//! two share, as plain functions over a [`Host`].
//!
//! A handler takes the [`Host`] of its request and the request message, and
//! returns the response message or an [`Error`].  The Connect transport is
//! the caller's, or, on platforms without an OS, [`server`](mod@server)'s.

#![no_std]
#![allow(async_fn_in_trait)]
// Proto literals end in `..Default::default()` so that a new field needs
// no edit here.
#![allow(clippy::needless_update)]

extern crate alloc;

pub mod convert;
mod error;
pub mod metrics;
#[cfg(feature = "server")]
pub mod server;
pub mod services;

use alloc::string::String;
use alloc::vec::Vec;
use core::fmt::Display;

use opendeskphone_config::nvstore::ConfigStore;
use opendeskphone_logs::LogRing;
use opendeskphone_state::{Command, Reply, Store, Subsystem, SubsystemHealth};
use opendeskphone_web_auth::{Session, Sessions};

pub use error::{Code, Error, json_string};

/// The query of `POST /upload/firmware` that takes an image for another
/// model: the device skips its model check, and only that check.
pub const ALLOW_OTHER_MODEL: &str = "allow_other_model=true";

/// Whether the query of a firmware upload asks to take an image for another
/// model.
pub fn allows_other_model(query: &str) -> bool {
    query.split('&').any(|pair| pair == ALLOW_OTHER_MODEL)
}

/// The generated message types of `proto/opendeskphone/v1`.
#[allow(clippy::all, dead_code, unused_imports)]
pub mod pb {
    pub mod opendeskphone {
        pub mod v1 {
            include!(concat!(env!("OUT_DIR"), "/opendeskphone.v1.rs"));
            pub use opendeskphone_logs::pb::{
                GetLogsRequest, GetLogsResponse, LogEntry, LogLevel, TailLogsRequest,
                TailLogsResponse,
            };
        }
        pub mod settings {
            pub mod v1 {
                include!(concat!(env!("OUT_DIR"), "/opendeskphone.settings.v1.rs"));
            }
        }
    }
    pub use opendeskphone::settings::v1 as settings;
    pub use opendeskphone::v1::*;
}

/// What the handlers need from the firmware, for one request.
pub trait Host {
    /// A client's address, by which failed logins are throttled.
    type Peer: Copy + PartialEq + Display;
    /// A recovery image, which has no accounts and does not provision.
    const RECOVERY: bool = false;

    fn store(&self) -> &Store;
    fn peer(&self) -> Self::Peer;
    /// The request's session; `None` without one.
    fn session(&self) -> Option<&Session>;
    /// Runs `f` on the web sessions, given the time on their clock.
    fn sessions<R>(&self, f: impl FnOnce(&mut Sessions<Self::Peer>, u64) -> R) -> R;
    /// Adds a `Set-Cookie` header to the response.
    fn set_cookie(&self, cookie: String);
    /// The request came over HTTPS.
    fn secure(&self) -> bool;
    /// Web configuration is switched on.
    fn web_enabled(&self) -> bool {
        true
    }
    fn fill_random(&self, buf: &mut [u8]);
    async fn sleep_ms(&self, ms: u64);
    /// Sends a command to its subsystem and waits for the answer, for as
    /// long as the firmware lets an RPC wait.
    async fn command(&self, command: Command) -> Result<Reply, Error>;
    /// Runs `f` on the settings store and the configuration's generation,
    /// a counter that increases with every change.
    fn read_settings<R>(&self, f: impl FnOnce(&ConfigStore, u64) -> R) -> R;
    /// Runs `f` on the settings store, which changes all or none, and
    /// returns the new generation.  With `apply`, the firmware applies the
    /// configuration's change; the admin password needs no applying.
    async fn change<R: Send + 'static>(
        &self,
        apply: bool,
        f: impl FnOnce(&mut ConfigStore) -> Result<R, Error> + Send + 'static,
    ) -> Result<(R, u64), Error>;
    /// The HTTP Digest HA1 a stock firmware would keep for `password`,
    /// where a password migrated from one can be such a digest.
    fn stock_digest(&self, _user: &str, _password: &str) -> Option<String> {
        None
    }
    /// Seconds since the web server started.
    fn uptime_secs(&self) -> u64;
    /// The firmware upload that waits for
    /// [`install_upload`](Host::install_upload) or
    /// [`discard_upload`](Host::discard_upload).
    fn uploaded_firmware(&self) -> Option<pb::UploadedFirmware>;
    /// Installs the upload `id`, then reboots into it.
    async fn install_upload(&self, id: &str) -> Result<(), Error>;
    /// Drops the upload `id`.
    async fn discard_upload(&self, id: &str);
    /// The firmware's capabilities, other than
    /// [`AdvancedNetwork`](pb::Capability::AdvancedNetwork), which the
    /// `phone` feature decides.
    fn capabilities(&self) -> &'static [pb::Capability] {
        &[]
    }
    /// Applies the network settings without waiting: the address may
    /// change under the request's connection.
    fn reconfigure_network(&self) {
        self.store().post(Command::ReconfigureNetwork);
    }
    /// The metrics endpoint's setting changed to `on`.
    fn metrics_switched(&self, _on: bool) {}
    /// The values to choose from for the setting `id`, where the firmware
    /// has a fixed set.
    fn setting_choices(&self, _id: &str) -> Vec<pb::SettingChoice> {
        Vec::new()
    }
    /// The log the Logs page shows.
    fn logs(&self) -> &LogRing {
        self.store().log()
    }
    /// The FXS ports, in port order.
    fn fxs_lines(&self) -> Vec<pb::FxsLineStatus> {
        Vec::new()
    }
    /// The memory the firmware has and how much is available, in KiB;
    /// `None`: the state's total, without the available amount.
    fn memory_kib(&self) -> Option<(u32, u32)> {
        None
    }
    /// The SIP User-Agent the firmware sends, empty without SIP; `None`:
    /// the model's.
    fn user_agent(&self) -> Option<String> {
        None
    }
    /// The subsystems the firmware runs, which the status lists.
    fn subsystems(&self) -> &'static [Subsystem] {
        &Subsystem::ALL
    }
    /// The health of the subsystems the firmware runs, worked out when
    /// asked; `None`: the state's.
    fn health(&self) -> Option<Vec<SubsystemHealth>> {
        None
    }
}
