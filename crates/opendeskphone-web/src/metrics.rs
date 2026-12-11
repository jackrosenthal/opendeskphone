//! `GET /metrics` (opendeskphone-web-services' `metrics`), filled from the
//! state store and the kernel.

pub use opendeskphone_web_services::metrics::*;

mod linux;
pub(crate) use linux::{Metrics, respond};
