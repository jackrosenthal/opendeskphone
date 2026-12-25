//! The streams of `StatusService`, `NetworkService`,
//! `ProvisioningService`, and `AccountsService`; the other RPCs of the four
//! are opendeskphone-web-services'.

use super::{shared, watch};
use crate::http::Ctx;
use crate::pb;
use crate::rpc::{ConnectError, Sink};
use opendeskphone_state::{Topic, TopicSet};

pub async fn watch_status(
    ctx: Ctx,
    _req: pb::WatchStatusRequest,
    sink: Sink<pb::WatchStatusResponse>,
) -> Result<(), ConnectError> {
    let topics = TopicSet::ALL
        .without(Topic::Log)
        .without(Topic::Ui)
        .without(Topic::Keys);
    let c = ctx.clone();
    watch(ctx, topics, sink, true, move |_| pb::WatchStatusResponse {
        status: Some(shared::status::snapshot(&c)).into(),
    })
    .await
}

// --------------------------------------------------------------- network

pub async fn watch_network(
    ctx: Ctx,
    _req: pb::WatchNetworkRequest,
    sink: Sink<pb::WatchNetworkResponse>,
) -> Result<(), ConnectError> {
    let c = ctx.clone();
    watch(
        ctx,
        [Topic::Network, Topic::System],
        sink,
        false,
        move |_| pb::WatchNetworkResponse {
            status: Some(shared::status::network_status(&c)).into(),
        },
    )
    .await
}

// ---------------------------------------------------------- provisioning

pub async fn watch_provisioning(
    ctx: Ctx,
    _req: pb::WatchProvisioningRequest,
    sink: Sink<pb::WatchProvisioningResponse>,
) -> Result<(), ConnectError> {
    let c = ctx.clone();
    watch(
        ctx,
        [Topic::Provisioning, Topic::Network, Topic::Config],
        sink,
        false,
        move |_| pb::WatchProvisioningResponse {
            status: Some(shared::status::provisioning_status(&c)).into(),
        },
    )
    .await
}

// -------------------------------------------------------------- accounts

pub async fn watch_accounts(
    ctx: Ctx,
    _req: pb::WatchAccountsRequest,
    sink: Sink<pb::WatchAccountsResponse>,
) -> Result<(), ConnectError> {
    let c = ctx.clone();
    watch(ctx, Topic::Accounts, sink, false, move |_| {
        pb::WatchAccountsResponse {
            status: shared::status::account_status(&c),
        }
    })
    .await
}
