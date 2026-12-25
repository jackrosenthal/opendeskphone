//! `ProvisioningService`'s satellite tunnel settings.

use super::{config_error, ssh::locked, with_config};
use crate::http::Ctx;
use crate::pb;
use crate::rpc::ConnectError;
use opendeskphone_satellite::{Credentials, Url};
use opendeskphone_state::Network;
use opendeskphone_web_services::convert;

pub async fn set_satellite(
    ctx: Ctx,
    req: pb::SetSatelliteRequest,
) -> Result<pb::SetSatelliteResponse, ConnectError> {
    let url = req.url.trim().to_owned();
    let cleared = url.is_empty();
    // Empty is stored, not unset: a local empty value wins over an ordinary
    // provisioned one.
    let credentials = if cleared {
        Some(String::new())
    } else {
        url.parse::<Url>()
            .map_err(|e| ConnectError::invalid_argument(format!("Invalid URL: {e}.")))?;
        if let Some(pem) = &req.credentials {
            Credentials::from_pem(pem).map_err(|e| {
                ConnectError::invalid_argument(format!("Invalid credentials: {e}."))
            })?;
        }
        req.credentials
    };
    let config = with_config(&ctx.app, true, move |c| {
        let config = c.config();
        if config.satellite_url().locked || config.satellite_credentials().locked {
            return Err(locked());
        }
        let mut changes = vec![("provisioning.satellite.url", url.as_str())];
        if let Some(pem) = &credentials {
            changes.push(("provisioning.satellite.credentials", pem));
        }
        c.set_many(&changes).map_err(config_error)
    })
    .await?;
    log::info!(
        "satellite settings {} from the web UI ({})",
        if cleared { "cleared" } else { "changed" },
        ctx.peer
    );
    let state = ctx.app.store.get::<Network>();
    Ok(pb::SetSatelliteResponse {
        satellite: Some(convert::satellite(&state.satellite, &config)).into(),
    })
}
