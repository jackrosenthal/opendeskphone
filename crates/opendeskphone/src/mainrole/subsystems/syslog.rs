//! Remote syslog (plan section 5): when the stock settings `enable_logging`
//! and `log_server` say so, every log record is also sent to that server
//! as a syslog datagram (`log_port`, default 514), filtered by `log_level`.
//!
//! This file keeps the destination current: it follows the configuration,
//! and resolves a server given by name once the network can.

use std::net::IpAddr;
use std::sync::Arc;
use std::time::Duration;

use log::warn;
use opendeskphone_config::Config;
use opendeskphone_config::view::LogSettings;
use opendeskphone_logs::syslog::{Resolver, Tracker};
use opendeskphone_state::Topic;
use tokio::sync::watch;

use super::net::NetHandle;
use crate::mainrole::Context;

struct Dns<'a>(&'a NetHandle);

impl Resolver for Dns<'_> {
    async fn resolve(&self, host: &str) -> Option<IpAddr> {
        let resolver = self.0.resolver()?;
        resolver
            .lookup_ipv4(host)
            .await
            .ok()?
            .first()
            .map(|ip| IpAddr::V4(*ip))
    }
}

fn local_address(ctx: &Context) -> Option<IpAddr> {
    ctx.store
        .read::<opendeskphone_state::Network, _>(|n| n.ipv4.address)
        .map(IpAddr::V4)
}

async fn run(ctx: Context, net: NetHandle, mut settings: watch::Receiver<LogSettings>) {
    let network = ctx.store.subscribe(Topic::Network);
    let mut tracker = Tracker::default();
    loop {
        let target = settings.borrow_and_update().syslog();
        let dest = tracker
            .update(target, local_address(&ctx), &Dns(&net))
            .await;
        // The socket is connected, which fixes its source address, so each
        // update opens a new one.
        if let Err(e) = crate::logging::set_remote(dest) {
            warn!("syslog: {e}");
        }
        loop {
            tokio::select! {
                changed = settings.changed() => {
                    if changed.is_err() {
                        return;
                    }
                    break;
                }
                _ = network.changed() => {
                    let target = settings.borrow().syslog();
                    if tracker.stale(target.as_ref(), local_address(&ctx)) {
                        // Let the resolver settle after an address change.
                        tokio::time::sleep(Duration::from_secs(1)).await;
                        break;
                    }
                }
            }
        }
    }
}
/// Handle for configuration changes.
#[derive(Clone)]
pub struct Syslog {
    settings: Arc<watch::Sender<LogSettings>>,
}

impl Syslog {
    pub fn apply_config(&self, config: &Config) {
        let new = config.logging();
        self.settings.send_if_modified(|s| {
            let changed = *s != new;
            *s = new.clone();
            changed
        });
    }
}

pub fn start(ctx: &Context, net: NetHandle, config: Option<&Config>) -> Syslog {
    let initial = config.map(Config::logging).unwrap_or(LogSettings {
        level: "information".into(),
        remote_enabled: false,
        server: None,
        port: 514,
    });
    let (tx, rx) = watch::channel(initial);
    tokio::spawn(run(ctx.clone(), net, rx));
    Syslog {
        settings: Arc::new(tx),
    }
}
