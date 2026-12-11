//! `ProvisioningService`, but for its stream.

use alloc::borrow::ToOwned;

use opendeskphone_state::Command;

use super::command;
use super::status::provisioning_status;
use crate::{Error, Host, pb};

pub async fn get_provisioning<H: Host>(
    h: &H,
    _req: pb::GetProvisioningRequest,
) -> Result<pb::GetProvisioningResponse, Error> {
    Ok(pb::GetProvisioningResponse {
        status: Some(provisioning_status(h)).into(),
        ..Default::default()
    })
}

pub async fn start_provisioning<H: Host>(
    h: &H,
    req: pb::StartProvisioningRequest,
) -> Result<pb::StartProvisioningResponse, Error> {
    let server = Some(req.server.trim().to_owned()).filter(|s| !s.is_empty());
    command(h, Command::StartProvisioning { server }).await?;
    Ok(pb::StartProvisioningResponse::default())
}

pub async fn select_user<H: Host>(
    h: &H,
    req: pb::SelectUserRequest,
) -> Result<pb::SelectUserResponse, Error> {
    command(
        h,
        Command::SelectUser {
            id: req.id,
            pin: req.pin,
        },
    )
    .await?;
    Ok(pb::SelectUserResponse::default())
}

pub async fn reprovision<H: Host>(
    h: &H,
    _req: pb::ReprovisionRequest,
) -> Result<pb::ReprovisionResponse, Error> {
    command(h, Command::Reprovision).await?;
    Ok(pb::ReprovisionResponse::default())
}

pub async fn forget_provisioning<H: Host>(
    h: &H,
    _req: pb::ForgetProvisioningRequest,
) -> Result<pb::ForgetProvisioningResponse, Error> {
    command(h, Command::ForgetProvisioning).await?;
    Ok(pb::ForgetProvisioningResponse::default())
}

pub async fn skip_provisioning<H: Host>(
    h: &H,
    _req: pb::SkipProvisioningRequest,
) -> Result<pb::SkipProvisioningResponse, Error> {
    command(h, Command::SkipProvisioning).await?;
    Ok(pb::SkipProvisioningResponse::default())
}
