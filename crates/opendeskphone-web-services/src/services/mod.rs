//! The handlers, by service.  Each takes the request's [`Host`] and its
//! message.

pub mod accounts;
pub mod auth;
pub mod config;
#[cfg(feature = "display")]
pub mod display;
pub mod network;
pub mod provisioning;
pub mod status;
pub mod system;

use alloc::format;
use alloc::string::ToString;

use opendeskphone_config::SettingSource;
use opendeskphone_config::nvstore::ConfigError;
use opendeskphone_state::CommandError;

use crate::{Code, Error, Host, pb};

/// The typed view of the configuration in effect.
pub fn view<H: Host>(h: &H) -> opendeskphone_config::Config {
    let model = h.store().model();
    h.read_settings(|s, generation| opendeskphone_config::Config::from_store(s, generation, model))
}

pub fn setting_source(source: SettingSource) -> pb::SettingSource {
    match source {
        SettingSource::Default => pb::SettingSource::SETTING_SOURCE_DEFAULT,
        SettingSource::Local => pb::SettingSource::SETTING_SOURCE_LOCAL,
        SettingSource::Provisioned => pb::SettingSource::SETTING_SOURCE_PROVISIONED,
    }
}

/// A change to a setting the provisioning server locks.
pub fn locked() -> Error {
    Error::new(
        Code::FailedPrecondition,
        "This setting is locked by provisioning.",
    )
}

/// A command failure as an RPC error.
pub fn command_error(e: CommandError) -> Error {
    let code = match &e {
        CommandError::NoHandler(_) | CommandError::Dropped => Code::Unavailable,
        CommandError::Timeout => Code::DeadlineExceeded,
        CommandError::Invalid(_) => Code::FailedPrecondition,
        CommandError::Failed(_) => Code::Unknown,
        CommandError::Denied(_) => Code::PermissionDenied,
    };
    let message = match e {
        CommandError::Invalid(s) | CommandError::Failed(s) | CommandError::Denied(s) => s,
        CommandError::NoHandler(d) => format!("the {d:?} subsystem is not running"),
        other => other.to_string(),
    };
    Error::new(code, message)
}

/// A refused change of the settings as an RPC error.
pub fn config_error(e: ConfigError) -> Error {
    let code = match &e {
        ConfigError::Locked(_) => Code::FailedPrecondition,
        ConfigError::Path { .. } => Code::InvalidArgument,
    };
    Error::new(code, e.to_string())
}

/// Sends a command, for a handler whose answer carries nothing back.
async fn command<H: Host>(h: &H, command: opendeskphone_state::Command) -> Result<(), Error> {
    h.command(command).await.map(drop)
}
