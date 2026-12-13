//! `FirmwareService`, `LogsService`, and `SystemService`.

use alloc::format;

use dpma_proto::config::layers::{Resolved, Source};
use opendeskphone_state::Command;

use super::{command, config_error, locked, status::firmware_status};
use crate::{Code, Error, Host, metrics, pb};

const METRICS_ENABLED: &str = "access.metrics_enabled";

pub async fn get_firmware<H: Host>(
    h: &H,
    _req: pb::GetFirmwareRequest,
) -> Result<pb::GetFirmwareResponse, Error> {
    Ok(pb::GetFirmwareResponse {
        status: Some(firmware_status(h)).into(),
        ..Default::default()
    })
}

/// The answer to installing an upload that no longer waits.
pub fn upload_expired() -> Error {
    Error::new(Code::NotFound, "Upload expired.  Upload the file again.")
}

/// Installs the upload that waits, then reboots.
pub async fn install_firmware<H: Host>(
    h: &H,
    req: pb::InstallFirmwareRequest,
) -> Result<pb::InstallFirmwareResponse, Error> {
    let up = h
        .uploaded_firmware()
        .filter(|u| u.upload_id == req.upload_id)
        .ok_or_else(upload_expired)?;
    if up.is_stock && !req.allow_stock {
        return Err(Error::new(
            Code::PermissionDenied,
            "This is stock firmware; installing it replaces Open Desk Phone.  Confirm to proceed.",
        ));
    }
    log::warn!(
        "firmware {} install requested from {}",
        up.version,
        h.peer()
    );
    h.install_upload(&up.upload_id).await?;
    Ok(pb::InstallFirmwareResponse::default())
}

pub async fn discard_upload<H: Host>(
    h: &H,
    req: pb::DiscardUploadRequest,
) -> Result<pb::DiscardUploadResponse, Error> {
    h.discard_upload(&req.upload_id).await;
    Ok(pb::DiscardUploadResponse::default())
}

pub async fn confirm_trial<H: Host>(
    h: &H,
    _req: pb::ConfirmTrialRequest,
) -> Result<pb::ConfirmTrialResponse, Error> {
    command(h, Command::ConfirmTrial).await?;
    Ok(pb::ConfirmTrialResponse::default())
}

pub async fn rollback<H: Host>(
    h: &H,
    _req: pb::RollbackRequest,
) -> Result<pb::RollbackResponse, Error> {
    log::warn!("firmware rollback requested from {}", h.peer());
    command(h, Command::Rollback).await?;
    Ok(pb::RollbackResponse::default())
}

pub async fn get_logs<H: Host>(
    h: &H,
    req: pb::GetLogsRequest,
) -> Result<pb::GetLogsResponse, Error> {
    Ok(opendeskphone_logs::get_logs(h.logs(), &req))
}

pub async fn reboot<H: Host>(h: &H, req: pb::RebootRequest) -> Result<pb::RebootResponse, Error> {
    if req.recovery {
        log::warn!("recovery requested from {}", h.peer());
        command(h, Command::RequestRecovery).await?;
    }
    log::warn!("reboot requested from {}", h.peer());
    command(
        h,
        Command::Reboot {
            reason: "web interface".into(),
        },
    )
    .await?;
    Ok(pb::RebootResponse::default())
}

pub async fn factory_reset<H: Host>(
    h: &H,
    req: pb::FactoryResetRequest,
) -> Result<pb::FactoryResetResponse, Error> {
    let model = h.store().model();
    if !req.confirm.trim().eq_ignore_ascii_case(model.name()) {
        return Err(Error::invalid(format!(
            "type {} to confirm the factory reset",
            model.name()
        )));
    }
    log::warn!("factory reset requested from {}", h.peer());
    command(h, Command::FactoryReset).await?;
    Ok(pb::FactoryResetResponse::default())
}

fn setting_source(r: &Resolved, path: &str) -> pb::SettingSource {
    match r.source(path) {
        Ok(Source::Local) => pb::SettingSource::SETTING_SOURCE_LOCAL,
        Ok(Source::Provisioned) => pb::SettingSource::SETTING_SOURCE_PROVISIONED,
        _ => pb::SettingSource::SETTING_SOURCE_DEFAULT,
    }
}

fn metrics_setting(r: &Resolved) -> pb::BoolSetting {
    pb::BoolSetting {
        value: r
            .config
            .access
            .metrics_enabled
            .unwrap_or(metrics::ENABLED_BY_DEFAULT),
        source: setting_source(r, METRICS_ENABLED).into(),
        locked: r.is_locked(METRICS_ENABLED),
        ..Default::default()
    }
}

pub async fn get_metrics_enabled<H: Host>(
    h: &H,
    _req: pb::GetMetricsEnabledRequest,
) -> Result<pb::GetMetricsEnabledResponse, Error> {
    let setting = h.read_settings(|s, _| metrics_setting(&s.config()));
    Ok(pb::GetMetricsEnabledResponse {
        metrics_enabled: Some(setting).into(),
        ..Default::default()
    })
}

pub async fn set_metrics_enabled<H: Host>(
    h: &H,
    req: pb::SetMetricsEnabledRequest,
) -> Result<pb::SetMetricsEnabledResponse, Error> {
    let on = req.metrics_enabled;
    let (setting, _) = h
        .change(true, move |c| {
            if c.config().is_locked(METRICS_ENABLED) {
                return Err(locked());
            }
            let value = if on { "true" } else { "false" };
            let r = c
                .set_many(&[(METRICS_ENABLED, value)])
                .map_err(config_error)?;
            Ok(metrics_setting(&r))
        })
        .await?;
    h.metrics_switched(setting.value);
    log::info!(
        "metrics endpoint switched {} from the web UI ({})",
        if on { "on" } else { "off" },
        h.peer()
    );
    Ok(pb::SetMetricsEnabledResponse {
        metrics_enabled: Some(setting).into(),
        ..Default::default()
    })
}
