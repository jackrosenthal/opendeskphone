//! `StatusService`, `NetworkService`'s commands, and the status that
//! `NetworkService`, `ProvisioningService`, and `AccountsService` send.

use alloc::vec::Vec;

use opendeskphone_state::{self as st, Command};

use super::command;
use crate::{Error, Host, convert, pb};

pub fn firmware_status<H: Host>(h: &H) -> pb::FirmwareStatus {
    let store = h.store();
    let mut f = convert::firmware(
        &store.get::<st::Update>(),
        &store.get::<st::System>().version,
    );
    f.uploaded = h.uploaded_firmware().into();
    f
}

/// What `GetStatus` and `WatchStatus` send.
pub fn snapshot<H: Host>(h: &H) -> pb::StatusSnapshot {
    let s = h.store().snapshot();
    let (provisioning, accounts) = if H::RECOVERY {
        let standalone = pb::ProvisioningStatus {
            phase: pb::ProvisionPhase::Standalone.into(),
            ..Default::default()
        };
        (standalone, Vec::new())
    } else {
        (provisioning_status(h), convert::accounts(&s.accounts))
    };
    let mut system = convert::system(&s.system, h.uptime_secs());
    #[cfg(feature = "phone")]
    {
        system.has_bluetooth = s.bluetooth.offered(s.system.model);
    }
    if let Some((total, available)) = h.memory_kib() {
        system.mem_total_kib = total;
        system.mem_available_kib = available;
    }
    if let Some(user_agent) = h.user_agent() {
        system.user_agent = user_agent;
    }
    let reported = h.health().map(|subsystems| st::Health {
        subsystems,
        healthy: s.health.healthy,
    });
    pb::StatusSnapshot {
        system: Some(pb::SystemInfo {
            capabilities: h
                .capabilities()
                .iter()
                .copied()
                .chain(cfg!(feature = "phone").then_some(pb::Capability::AdvancedNetwork))
                .map(Into::into)
                .collect(),
            recovery_image: H::RECOVERY,
            ..system
        })
        .into(),
        network: Some(convert::network(&s.network, &s.system)).into(),
        provisioning: Some(provisioning).into(),
        accounts,
        calls: Some(convert::calls_snapshot(&s)).into(),
        firmware: Some(firmware_status(h)).into(),
        health: convert::health(reported.as_ref().unwrap_or(&s.health), h.subsystems()),
        healthy: s.health.healthy,
        config_generation: s.config.generation,
        restart_needed: s.config.restart_needed,
        config_error: s.config.error.clone(),
        fxs_lines: h.fxs_lines(),
        ..Default::default()
    }
}

pub async fn get_status<H: Host>(
    h: &H,
    _req: pb::GetStatusRequest,
) -> Result<pb::GetStatusResponse, Error> {
    Ok(pb::GetStatusResponse {
        status: Some(snapshot(h)).into(),
        ..Default::default()
    })
}

// --------------------------------------------------------------- network

pub fn network_status<H: Host>(h: &H) -> pb::NetworkStatus {
    let store = h.store();
    convert::network(&store.get::<st::Network>(), &store.get::<st::System>())
}

pub async fn renew_dhcp<H: Host>(
    h: &H,
    _req: pb::RenewDhcpRequest,
) -> Result<pb::RenewDhcpResponse, Error> {
    command(h, Command::RenewDhcp).await?;
    Ok(pb::RenewDhcpResponse::default())
}

pub async fn sync_time<H: Host>(
    h: &H,
    _req: pb::SyncTimeRequest,
) -> Result<pb::SyncTimeResponse, Error> {
    command(h, Command::SyncTime).await?;
    Ok(pb::SyncTimeResponse::default())
}

// ---------------------------------------------------------- provisioning

pub fn provisioning_status<H: Host>(h: &H) -> pb::ProvisioningStatus {
    pb::ProvisioningStatus {
        #[cfg(feature = "phone")]
        satellite: Some(convert::satellite(
            &h.store().get::<st::Network>().satellite,
            &super::view(h),
        ))
        .into(),
        ..convert::provisioning(&h.store().get::<st::Provisioning>())
    }
}

// -------------------------------------------------------------- accounts

pub fn account_status<H: Host>(h: &H) -> Vec<pb::AccountStatus> {
    convert::accounts(&h.store().get::<st::Accounts>())
}
