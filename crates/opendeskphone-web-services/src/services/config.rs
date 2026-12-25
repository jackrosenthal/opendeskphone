//! `ConfigService`.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use dpma_proto::config::Fields as _;
use dpma_proto::config::layers::Source;

use super::config_error;
use crate::{Error, Host, pb};

/// The admin password, which `AuthService` changes.
const ADMIN_PASSWORD: &str = "access.admin_password";

/// Settings whose values are not sent to the browser.
fn is_secret(id: &str) -> bool {
    let id = id.to_ascii_lowercase();
    [
        "password",
        "passcode",
        "passphrase",
        "secret",
        "credentials",
    ]
    .iter()
    .any(|w| id.rsplit('.').next().is_some_and(|leaf| leaf.contains(w)))
}

fn valid_setting_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 256
        && id
            .chars()
            .all(|c| c.is_ascii_graphic() && !c.is_ascii_whitespace())
}

/// Refuses a value that is too long or has a control character.
pub fn clean(what: &str, s: &str, max: usize) -> Result<(), Error> {
    if s.len() > max {
        return Err(Error::invalid(format!("{what} is too long.")));
    }
    if s.chars().any(char::is_control) {
        return Err(Error::invalid(format!(
            "{what} contains an invalid character."
        )));
    }
    Ok(())
}

pub async fn list_settings<H: Host>(
    h: &H,
    req: pb::ListSettingsRequest,
) -> Result<pb::ListSettingsResponse, Error> {
    let (r, generation) = h.read_settings(|s, generation| (s.config(), generation));
    let mut settings: Vec<pb::Setting> = r
        .config
        .settings()
        .into_iter()
        .filter(|(id, _)| id.starts_with(&req.prefix) && id != ADMIN_PASSWORD)
        .map(|(id, value)| {
            let secret = is_secret(&id);
            pb::Setting {
                value: if secret { String::new() } else { value },
                frozen: r.is_locked(&id),
                secret,
                provisioned: r.source(&id) == Ok(Source::Provisioned),
                choices: h.setting_choices(&id),
                id,
                ..Default::default()
            }
        })
        .collect();
    settings.sort_unstable_by(|a, b| a.id.cmp(&b.id));
    Ok(pb::ListSettingsResponse {
        settings,
        generation,
        ..Default::default()
    })
}

pub async fn set_settings<H: Host>(
    h: &H,
    req: pb::SetSettingsRequest,
) -> Result<pb::SetSettingsResponse, Error> {
    if req.changes.is_empty() {
        return Err(Error::invalid("no changes"));
    }
    for ch in &req.changes {
        if !valid_setting_id(&ch.id) {
            return Err(Error::invalid(format!("not a setting ID: {:?}", ch.id)));
        }
        if ch.id == ADMIN_PASSWORD {
            return Err(Error::invalid(
                "use ChangePassword to change the web password",
            ));
        }
        clean(&ch.id, &ch.value, 4096)?;
    }
    let ((), generation) = h
        .change(true, move |c| {
            let changes: Vec<(&str, &str)> = req
                .changes
                .iter()
                .map(|ch| (ch.id.as_str(), ch.value.as_str()))
                .collect();
            c.set_many(&changes).map(drop).map_err(config_error)
        })
        .await?;
    Ok(pb::SetSettingsResponse {
        generation,
        ..Default::default()
    })
}
