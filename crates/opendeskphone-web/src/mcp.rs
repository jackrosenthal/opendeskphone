//! The MCP (Model Context Protocol) server at `/mcp`: tools for the alarms
//! and the settings, answered by the same handlers as the web UI's RPCs.

use crate::auth::constant_time_eq;
use crate::http::Ctx;
use crate::rpc::{Body, ConnectError, ResponseHeaders};
use crate::services::{alarms, connect_error};
use crate::{App, pb};
use http::request::Parts;
use http::{HeaderValue, Request, Response, StatusCode, header};
use hyper::body::Incoming;
use opendeskphone_state as st;
use opendeskphone_web_services::services as shared;
use rmcp::handler::server::router::tool::ToolRouter;
use rmcp::handler::server::tool::Extension;
use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::{CallToolResult, Implementation, ServerCapabilities, ServerConfig};
use rmcp::transport::streamable_http_server::session::never::NeverSessionManager;
use rmcp::transport::streamable_http_server::{StreamableHttpServerConfig, StreamableHttpService};
use rmcp::{ServerHandler, schemars, tool, tool_handler, tool_router};
use serde::{Deserialize, Serialize};
use std::net::IpAddr;
use std::sync::Arc;
use std::time::Duration;

const MAX_BODY: usize = 64 << 10;

pub(crate) type Service = StreamableHttpService<Tools, NeverSessionManager>;

pub(crate) fn service() -> Service {
    let tools = Tools {
        tool_router: Tools::tool_router(),
    };
    let config = StreamableHttpServerConfig::default()
        .with_legacy_session_mode(false)
        .with_json_response(true)
        .disable_allowed_hosts()
        // MCP clients send no `Origin`; a browser always does, so this
        // refuses web pages, DNS rebinding included.
        .enforce_origin_validation()
        .with_max_request_body_bytes(MAX_BODY);
    StreamableHttpService::new(
        move || Ok(tools.clone()),
        Arc::new(NeverSessionManager::default()),
        config,
    )
}

fn status(code: StatusCode, text: &'static str) -> Response<Body> {
    let mut r = Response::new(Body::from(text));
    *r.status_mut() = code;
    r.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/plain; charset=utf-8"),
    );
    r
}

fn bearer(req: &Request<Incoming>) -> Option<&[u8]> {
    let value = req.headers().get(header::AUTHORIZATION)?.as_bytes();
    let (scheme, token) = value.split_at_checked(7)?;
    scheme.eq_ignore_ascii_case(b"bearer ").then_some(token)
}

/// Answers a request for `/mcp`.
pub(crate) async fn respond(
    app: Arc<App>,
    peer: IpAddr,
    secure: bool,
    mut req: Request<Incoming>,
) -> Response<Body> {
    if !app.switch.mcp_enabled() {
        return status(StatusCode::NOT_FOUND, "not found\n");
    }
    let Ok(password) =
        crate::services::with_config(&app, false, |c| Ok(c.config().mcp_password().value)).await
    else {
        return status(
            StatusCode::INTERNAL_SERVER_ERROR,
            "configuration unavailable\n",
        );
    };
    if !password.is_empty() {
        if let Some(wait) = app.sessions.locked_for(peer) {
            let mut r = status(StatusCode::TOO_MANY_REQUESTS, "too many failed attempts\n");
            r.headers_mut().insert(
                header::RETRY_AFTER,
                HeaderValue::from(wait.as_secs().max(1)),
            );
            return r;
        }
        if !bearer(&req).is_some_and(|t| constant_time_eq(t, password.as_bytes())) {
            app.sessions.record_failure(peer);
            log::warn!("MCP request with a missing or wrong password from {peer}");
            tokio::time::sleep(Duration::from_millis(400)).await;
            let mut r = status(StatusCode::UNAUTHORIZED, "password required\n");
            r.headers_mut()
                .insert(header::WWW_AUTHENTICATE, HeaderValue::from_static("Bearer"));
            return r;
        }
        app.sessions.record_success(peer);
    }
    let mut service = app.mcp.clone();
    req.extensions_mut().insert(Ctx {
        app,
        session: None,
        peer,
        secure,
        headers: ResponseHeaders::default(),
    });
    let Ok(resp) = tower_service::Service::call(&mut service, req).await;
    resp.map(Body::Boxed)
}

#[derive(Clone)]
pub(crate) struct Tools {
    tool_router: ToolRouter<Self>,
}

fn ctx(parts: &Parts) -> Result<Ctx, String> {
    parts
        .extensions
        .get::<Ctx>()
        .cloned()
        .ok_or_else(|| "request context missing".to_owned())
}

fn failed(e: ConnectError) -> String {
    e.message.unwrap_or_else(|| format!("{:?}", e.code))
}

fn structured(value: impl Serialize) -> Result<CallToolResult, String> {
    serde_json::to_value(value)
        .map(CallToolResult::structured)
        .map_err(|e| e.to_string())
}

fn done() -> Result<CallToolResult, String> {
    structured(serde_json::json!({}))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "lowercase")]
enum Weekday {
    Sunday,
    Monday,
    Tuesday,
    Wednesday,
    Thursday,
    Friday,
    Saturday,
}

const WEEK: [Weekday; 7] = [
    Weekday::Sunday,
    Weekday::Monday,
    Weekday::Tuesday,
    Weekday::Wednesday,
    Weekday::Thursday,
    Weekday::Friday,
    Weekday::Saturday,
];

fn days_mask(days: &[Weekday]) -> u32 {
    days.iter().fold(0, |m, d| m | 1 << *d as u32)
}

fn weekdays(mask: u32) -> Vec<Weekday> {
    WEEK.into_iter()
        .filter(|d| mask & 1 << *d as u32 != 0)
        .collect()
}

#[derive(Serialize)]
struct AlarmOut {
    id: u32,
    /// `HH:MM` in the phone's time zone.
    time: String,
    days: Vec<Weekday>,
    tone: String,
    enabled: bool,
}

#[derive(Serialize)]
struct When {
    id: u32,
    unix_secs: u64,
    utc: String,
}

#[derive(Serialize)]
struct AlarmsOut {
    #[serde(skip_serializing_if = "String::is_empty")]
    time_zone: String,
    alarms: Vec<AlarmOut>,
    tones: Vec<String>,
    next: Option<When>,
    ringing: Option<u32>,
    snoozed: Option<When>,
    snooze_secs: u32,
    max_alarms: u32,
}

fn when(t: Option<&pb::AlarmTime>) -> Option<When> {
    t.map(|t| When {
        id: t.id,
        unix_secs: t.unix_secs,
        utc: jiff::Timestamp::from_second(t.unix_secs as i64)
            .map(|t| t.to_string())
            .unwrap_or_default(),
    })
}

#[derive(Deserialize, schemars::JsonSchema)]
struct SetAlarmArgs {
    /// The alarm to change.  Omit to add an alarm.
    id: Option<u32>,
    /// Hour in the phone's time zone, 0 to 23.
    hour: u32,
    /// Minute, 0 to 59.
    minute: u32,
    /// The days the alarm rings on; empty for a one-time alarm, which rings
    /// at the next occurrence of its time and then switches off.  Omitted:
    /// the alarm's current days, or empty for a new alarm.
    days: Option<Vec<Weekday>>,
    /// One of the tones `get_alarms` lists.  Omitted: the alarm's current
    /// tone, or the phone's first for a new alarm.
    tone: Option<String>,
    /// Omitted: the alarm's current state, or on for a new alarm.
    enabled: Option<bool>,
}

#[derive(Deserialize, schemars::JsonSchema)]
struct AlarmId {
    /// The alarm's ID, from `get_alarms`.
    id: u32,
}

#[derive(Deserialize, schemars::JsonSchema)]
struct ListSettingsArgs {
    /// Only settings whose IDs start with this, e.g., `sip.` or `network.`.
    /// Omit for all.
    #[serde(default)]
    prefix: String,
}

#[derive(Deserialize, schemars::JsonSchema)]
struct SettingChange {
    /// The setting's ID, as `list_settings` gives it.
    id: String,
    value: String,
}

#[derive(Deserialize, schemars::JsonSchema)]
struct SetSettingsArgs {
    /// The settings to change, all saved together or none.
    changes: Vec<SettingChange>,
}

#[tool_router]
impl Tools {
    #[tool(
        description = "The phone's alarms, the tones they can ring with, and the next time one rings."
    )]
    async fn get_alarms(
        &self,
        Extension(parts): Extension<Parts>,
    ) -> Result<CallToolResult, String> {
        let ctx = ctx(&parts)?;
        let time_zone = ctx.app.store.get::<st::System>().timezone.clone();
        let s = alarms::get_alarms(ctx, pb::GetAlarmsRequest::default())
            .await
            .map_err(failed)?
            .snapshot
            .into_option()
            .unwrap_or_default();
        structured(AlarmsOut {
            time_zone,
            alarms: s
                .alarms
                .iter()
                .map(|a| AlarmOut {
                    id: a.id,
                    time: format!("{:02}:{:02}", a.hour, a.minute),
                    days: weekdays(a.days),
                    tone: a.tone.clone(),
                    enabled: a.enabled,
                })
                .collect(),
            next: when(s.next.as_option()),
            ringing: s.ringing,
            snoozed: when(s.snoozed.as_option()),
            tones: s.tones,
            snooze_secs: s.snooze_secs,
            max_alarms: s.max_alarms,
        })
    }

    #[tool(
        description = "Adds an alarm, or changes the alarm with the given ID.  Returns the alarm's ID."
    )]
    async fn set_alarm(
        &self,
        Extension(parts): Extension<Parts>,
        Parameters(args): Parameters<SetAlarmArgs>,
    ) -> Result<CallToolResult, String> {
        let ctx = ctx(&parts)?;
        let current = args
            .id
            .and_then(|id| ctx.app.store.get::<st::Alarms>().get(id).cloned());
        let alarm = pb::Alarm {
            id: args.id.unwrap_or(0),
            hour: args.hour,
            minute: args.minute,
            days: args
                .days
                .map(|d| days_mask(&d))
                .or(current.as_ref().map(|a| a.days.into()))
                .unwrap_or(0),
            tone: args
                .tone
                .or(current.as_ref().map(|a| a.tone.clone()))
                .unwrap_or_default(),
            enabled: args
                .enabled
                .or(current.as_ref().map(|a| a.enabled))
                .unwrap_or(true),
        };
        let r = alarms::set_alarm(
            ctx,
            pb::SetAlarmRequest {
                alarm: Some(alarm).into(),
            },
        )
        .await
        .map_err(failed)?;
        structured(serde_json::json!({ "id": r.id }))
    }

    #[tool(description = "Removes an alarm.")]
    async fn remove_alarm(
        &self,
        Extension(parts): Extension<Parts>,
        Parameters(args): Parameters<AlarmId>,
    ) -> Result<CallToolResult, String> {
        alarms::remove_alarm(ctx(&parts)?, pb::RemoveAlarmRequest { id: args.id })
            .await
            .map_err(failed)?;
        done()
    }

    #[tool(description = "Silences the ringing alarm; it rings again after the snooze time.")]
    async fn snooze_alarm(
        &self,
        Extension(parts): Extension<Parts>,
    ) -> Result<CallToolResult, String> {
        alarms::snooze_alarm(ctx(&parts)?, pb::SnoozeAlarmRequest::default())
            .await
            .map_err(failed)?;
        done()
    }

    #[tool(description = "Ends the ringing or snoozed alarm.")]
    async fn dismiss_alarm(
        &self,
        Extension(parts): Extension<Parts>,
    ) -> Result<CallToolResult, String> {
        alarms::dismiss_alarm(ctx(&parts)?, pb::DismissAlarmRequest::default())
            .await
            .map_err(failed)?;
        done()
    }

    #[tool(
        description = "The phone's settings in effect.  A setting's ID is its dotted path in the configuration, \
                          e.g., `audio.ringer_volume` or `sip.udp_port`.  Secret values (passwords) come back \
                          empty.  `frozen`: the provisioning server locks the value; `provisioned`: the value in effect \
                          is the provisioning server's."
    )]
    async fn list_settings(
        &self,
        Extension(parts): Extension<Parts>,
        Parameters(args): Parameters<ListSettingsArgs>,
    ) -> Result<CallToolResult, String> {
        let req = pb::ListSettingsRequest {
            prefix: args.prefix,
        };
        let r = shared::config::list_settings(&ctx(&parts)?, req)
            .await
            .map_err(|e| failed(connect_error(e)))?;
        structured(serde_json::json!({ "settings": r.settings }))
    }

    #[tool(
        description = "Changes settings on the phone, by ID.  A setting the provisioning server locks cannot be \
                          changed, and the access settings (`access.`: passwords, SSH, this server) are changed only \
                          from the web UI."
    )]
    async fn set_settings(
        &self,
        Extension(parts): Extension<Parts>,
        Parameters(args): Parameters<SetSettingsArgs>,
    ) -> Result<CallToolResult, String> {
        if let Some(c) = args.changes.iter().find(|c| c.id.starts_with("access.")) {
            return Err(format!("{} is changed only from the web UI.", c.id));
        }
        let changes = args
            .changes
            .into_iter()
            .map(|c| pb::SettingChange {
                id: c.id,
                value: c.value,
            })
            .collect();
        shared::config::set_settings(&ctx(&parts)?, pb::SetSettingsRequest { changes })
            .await
            .map_err(|e| failed(connect_error(e)))?;
        done()
    }
}

#[tool_handler(router = self.tool_router)]
impl ServerHandler for Tools {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::new("opendeskphone", env!("CARGO_PKG_VERSION")))
            .with_instructions(
                "A desk phone (a Digium D-series phone running Open Desk Phone firmware).  The tools read and \
                 change the phone's alarm clock and its settings.",
            )
    }
}
