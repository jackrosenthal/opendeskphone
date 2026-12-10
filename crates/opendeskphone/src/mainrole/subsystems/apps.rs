//! opendeskphone-apps: the WebAssembly app runtime, on its own thread.
//!
//! The manager owns the `Apps` state and command domain.  Apps reach the
//! PBX through DPMA (`dasp://`), their store of keys and values there
//! through `appstore`, HTTP and HTTPS through the client in `apphttp`, and
//! the configuration through the merged view.

use std::sync::Arc;

use log::{error, info, warn};
use opendeskphone_apps::services::{
    AppAccount, Completion, ConfigSource, HttpClient, HttpReply, HttpRequest, PbxRequest,
    PbxRequests, Services,
};
use opendeskphone_apps::{AppManager, ManagerConfig};
use opendeskphone_config::xml::{Element, Node};
use opendeskphone_state::{HealthStatus, Subsystem};
use opendeskphone_ui::UiHandle;

use super::SharedConfig;
use super::net::NetHandle;
use super::telephony::Telephony;
use crate::mainrole::{Context, state_model};

// Installing an app compiles its WebAssembly on the phone.  A phone binary
// built without the compiler (the feature `compile` of `opendeskphone-apps`,
// which `crates/opendeskphone/Cargo.toml` turns on) runs the built-in apps and
// refuses every app file, and no test on the build machine would notice: the
// tests have the compiler for their own use.  So the build fails.
const _: () = assert!(
    opendeskphone_apps::AppEngine::can_compile(),
    "the phone binary must be built with opendeskphone-apps' feature `compile`: without it no app can be installed"
);

struct Pbx {
    telephony: Telephony,
    runtime: tokio::runtime::Handle,
}

impl PbxRequests for Pbx {
    fn request(&self, request: PbxRequest, done: Completion<Result<Vec<u8>, String>>) {
        let dpma = self.telephony.dpma.lock().unwrap().clone();
        self.runtime.spawn(async move {
            let Some(dpma) = dpma else {
                done.complete(Err("not provisioned: no DPMA session".into()));
                return;
            };
            let credentials = format!("{}:{}", request.username, request.password);
            let result = dpma
                .app_request(&request.url, Some(&credentials), request.body.as_bytes())
                .await
                .map_err(|e| e.to_string())
                .and_then(|r| {
                    if r.status < 400 {
                        Ok(r.body)
                    } else {
                        Err(format!("server answered {}", r.status))
                    }
                });
            done.complete(result);
        });
    }
}

/// HTTP and HTTPS for apps (see [`super::apphttp`]).
struct Http {
    runtime: tokio::runtime::Handle,
    net: NetHandle,
    config: Option<SharedConfig>,
}

impl Http {
    /// As on stock (libcurl with `/nvdata/certs/certs.crt`): servers are
    /// checked against the trust bundle unless `allow_insecure_ssl` is
    /// set (the same policy as SIP over TLS).
    fn tls_policy(&self) -> opendeskphone_sip::TlsConfig {
        let Some(store) = self.config.as_ref().and_then(|c| c.lock().ok()) else {
            return opendeskphone_sip::TlsConfig::default();
        };
        let cfg = store.config();
        opendeskphone_sip::TlsConfig {
            verify: !cfg.sip().allow_insecure_ssl,
            roots_pem: super::trust::roots(store.nvdata(), &cfg),
            ..Default::default()
        }
    }
}

impl HttpClient for Http {
    fn request(&self, request: HttpRequest, done: Completion<Result<HttpReply, String>>) {
        let net = self.net.clone();
        let tls = self.tls_policy();
        self.runtime.spawn(async move {
            done.complete(super::apphttp::request(Some(&net), &tls, request).await)
        });
    }
}

struct AppConfig {
    config: Option<SharedConfig>,
    mac: String,
}

impl AppConfig {
    fn merged(&self) -> Option<Arc<opendeskphone_config::Config>> {
        Some(self.config.as_ref()?.lock().ok()?.config())
    }

    fn app(&self, id: &str) -> Option<opendeskphone_config::pb::App> {
        self.merged()?.app(id).cloned()
    }
}

/// Stock's `apiformat`; JSON when the configuration names neither.
fn api_format(format: buffa::EnumValue<opendeskphone_config::pb::ApiFormat>) -> &'static str {
    match format.as_known() {
        Some(opendeskphone_config::pb::ApiFormat::API_FORMAT_XML) => "xml",
        _ => "json",
    }
}

/// An app's configuration as stock's engine hands it to a stock app
/// (`digium.app.config.xml`, which `lib/app.js` reads as `appconfig` with
/// its `account` and `settings`), without the credentials, which stay with
/// the host (it adds them to PBX requests).
fn appconfig_document(app: &opendeskphone_config::pb::App) -> String {
    let mut root = Element::new("appconfig");
    root.set_attr("id", app.id.as_deref().unwrap_or_default());
    if app.disabled == Some(true) {
        root.set_attr("disabled", "1");
    }
    if let Some(a) = app.account.as_option() {
        let mut account = Element::new("account");
        for (name, value) in [
            ("account_id", &a.account_id),
            ("username", &a.username),
            ("appserver", &a.appserver),
        ] {
            if let Some(v) = value {
                account.set_attr(name, v);
            }
        }
        if let Some(format) = a.apiformat {
            account.set_attr("apiformat", api_format(format));
        }
        root.children.push(Node::Element(account));
    }
    if !app.settings.items.is_empty() {
        let mut settings = Element::new("settings");
        for s in &app.settings.items {
            if let (Some(name), Some(value)) = (&s.name, &s.value)
                && !matches!(name.as_str(), "password" | "secret")
            {
                settings.set_attr(name, value);
            }
        }
        root.children.push(Node::Element(settings));
    }
    root.to_document()
}

impl ConfigSource for AppConfig {
    fn app_config_xml(&self, app: &str) -> String {
        self.app(app)
            .map(|a| appconfig_document(&a))
            .unwrap_or_default()
    }

    fn app_account(&self, app: &str) -> Option<AppAccount> {
        let app = self.app(app)?;
        let a = app.account.as_option()?;
        let get = |v: &Option<String>| v.clone().unwrap_or_default();
        Some(AppAccount {
            account_id: get(&a.account_id),
            username: get(&a.username),
            password: get(&a.password),
            appserver: get(&a.appserver),
            apiformat: api_format(a.apiformat.unwrap_or_default()).into(),
        })
    }

    fn app_setting(&self, app: &str, name: &str) -> Option<String> {
        self.app(app)?
            .settings
            .items
            .iter()
            .find(|s| s.name.as_deref() == Some(name))
            .and_then(|s| s.value.clone())
    }

    fn app_enabled(&self, app: &str) -> bool {
        self.merged()
            .is_none_or(|c| !c.disabled_apps().iter().any(|d| d == app))
    }

    /// A setting by the stock firmware's ID, in its spelling, as stock apps
    /// read settings.  The app interface's names for three differ, and the
    /// formats are the locale's unless the phone sets its own.
    fn setting(&self, id: &str) -> Option<String> {
        let cfg = self.merged()?;
        match id {
            "timezone" => Some(cfg.time().time_zone),
            "time_format" => Some(cfg.time_format()),
            "date_format" => Some(cfg.date_format()),
            other => {
                let setting = opendeskphone_config::pb::stock::find(other)?;
                setting.to_stock(&cfg.get(setting.path)?).ok()
            }
        }
    }

    fn mac_address(&self) -> String {
        self.mac.clone()
    }

    fn contact_lists(&self) -> Vec<(String, String)> {
        let Some(nv) = self
            .config
            .as_ref()
            .and_then(|c| c.lock().ok().map(|s| s.nvdata().clone()))
        else {
            return Vec::new();
        };
        nv.contact_list_names()
            .unwrap_or_default()
            .into_iter()
            .filter_map(|name| {
                let text = String::from_utf8(nv.contact_list(&name).ok()??).ok()?;
                Some((name, text))
            })
            .collect()
    }

    fn utc_offset_secs(&self) -> i32 {
        self.merged()
            .map(|c| crate::tz::utc_offset(&c.time().time_zone, crate::sys::now_secs()))
            .unwrap_or(0)
    }

    fn clock_24h(&self) -> bool {
        self.merged().is_some_and(|c| c.clock_24h())
    }
}

pub fn start(
    ctx: &Context,
    ui: Option<UiHandle>,
    config: Option<SharedConfig>,
    telephony: Telephony,
    net: NetHandle,
    app_store: super::appstore::AppStore,
) {
    ctx.store
        .set_health(Subsystem::Apps, HealthStatus::Starting);
    let Some(ui) = ui else {
        warn!("apps: no UI; the app runtime is not started");
        ctx.store
            .set_health(Subsystem::Apps, HealthStatus::Failed("no UI".into()));
        return;
    };
    let manager_config = if ctx.sim {
        match &ctx.paths.apps {
            Some(root) => ManagerConfig::rooted(root, &ctx.paths.nvdata),
            None => {
                info!("apps: simulator without --apps-root; no built-in apps");
                ManagerConfig::rooted(&ctx.paths.run.join("no-apps"), &ctx.paths.nvdata)
            }
        }
    } else {
        ManagerConfig::phone()
    };
    let runtime = tokio::runtime::Handle::current();
    let mac = ctx
        .store
        .read::<opendeskphone_state::System, _>(|s| s.mac)
        .map(|m| m.iter().map(|b| format!("{b:02x}")).collect::<String>())
        .unwrap_or_default();
    let services = Services {
        pbx: Arc::new(Pbx {
            telephony,
            runtime: runtime.clone(),
        }),
        store: Arc::new(app_store),
        http: Arc::new(Http {
            runtime,
            net,
            config: config.clone(),
        }),
        config: Arc::new(AppConfig { config, mac }),
    };
    let store = ctx.store.clone();
    let model = state_model(ctx.model);
    let spawned = std::thread::Builder::new()
        .name("apps".into())
        .spawn(move || {
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let shell = Box::new(opendeskphone_apps::uishell::UiShell::new(ui, model));
                let mut manager =
                    match AppManager::new(manager_config, store.clone(), shell, services) {
                        Ok(m) => m,
                        Err(e) => {
                            error!("apps: engine: {e}");
                            store.set_health(Subsystem::Apps, HealthStatus::Failed(e.to_string()));
                            return;
                        }
                    };
                manager.scan();
                manager.autostart();
                info!("apps: runtime started");
                store.set_health(Subsystem::Apps, HealthStatus::Ok);
                manager.run();
            }));
            if result.is_err() {
                error!("apps: the app runtime thread panicked");
                store.set_health(
                    Subsystem::Apps,
                    HealthStatus::Failed("the app runtime thread panicked".into()),
                );
            }
        });
    if let Err(e) = spawned {
        error!("apps: cannot start the app runtime thread: {e}");
        ctx.store
            .set_health(Subsystem::Apps, HealthStatus::Failed(e.to_string()));
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use opendeskphone_config::pb::{self, Fields as _};
    use opendeskphone_config::{ConfigStore, Model, Nvdata, phone_config};

    use super::*;

    const ACCOUNT: [(&str, &str); 5] = [
        ("account_id", "101"),
        ("username", "alice"),
        ("password", "4321"),
        ("appserver", "dasp://10.10.0.2/json"),
        ("apiformat", "API_FORMAT_JSON"),
    ];

    /// What the app host reads of the configuration of a phone (its nvdata
    /// in a temporary directory) that was provisioned `config`.
    fn phone_with(config: pb::PhoneConfig) -> (tempfile::TempDir, AppConfig) {
        let dir = tempfile::tempdir().unwrap();
        let nv = Nvdata::new(dir.path().join("nvdata"));
        nv.ensure_layout().unwrap();
        let mut store = ConfigStore::open(nv, Model::D60).unwrap();
        store.set_provisioned(config);
        let apps = AppConfig {
            config: Some(Arc::new(Mutex::new(store))),
            mac: "000fd3000001".into(),
        };
        (dir, apps)
    }

    /// A phone `alice` with PIN 4321 and line 101, and the custom app
    /// `weather` with the options `units=metric` and `password=p2`.
    fn from_open_dpma() -> pb::PhoneConfig {
        let mut config = phone_config(&[], &[]).unwrap();
        let c = config.config.get_or_insert_default();
        for app in ["voicemail", "status", "parking", "queues", "weather"] {
            for (field, value) in ACCOUNT {
                c.set_path(&format!("apps.{app}.account.{field}"), value)
                    .unwrap();
            }
        }
        let setting = |name: &str, value: &str| pb::AppSetting {
            name: Some(name.into()),
            value: Some(value.into()),
            ..Default::default()
        };
        for app in &mut c.apps.get_or_insert_default().items {
            match app.id.as_deref() {
                Some("weather") => {
                    app.settings.get_or_insert_default().items =
                        vec![setting("units", "metric"), setting("password", "p2")]
                }
                Some("voicemail") => {
                    app.settings.get_or_insert_default().items =
                        vec![setting("require_password", "1")]
                }
                _ => {}
            }
        }
        config
    }

    #[test]
    fn the_pbx_apps_get_their_accounts_as_open_dpma_provisions_them() {
        let (_dir, apps) = phone_with(from_open_dpma());
        let account = AppAccount {
            account_id: "101".into(),
            username: "alice".into(),
            password: "4321".into(),
            appserver: "dasp://10.10.0.2/json".into(),
            apiformat: "json".into(),
        };
        for app in ["voicemail", "status", "parking", "queues"] {
            assert_eq!(apps.app_account(app).as_ref(), Some(&account), "{app}");
        }
    }

    #[test]
    fn an_app_reads_its_appconfig_without_the_credentials() {
        let (_dir, apps) = phone_with(from_open_dpma());
        let expected = Element::parse(concat!(
            "<appconfig id=\"weather\">",
            "<account account_id=\"101\" username=\"alice\" appserver=\"dasp://10.10.0.2/json\" apiformat=\"json\" />",
            "<settings units=\"metric\" />",
            "</appconfig>",
        ))
        .unwrap();
        assert_eq!(
            Element::parse(&apps.app_config_xml("weather")).unwrap(),
            expected
        );
    }

    #[test]
    fn an_app_setting_is_an_entry_of_the_apps_settings() {
        let (_dir, apps) = phone_with(from_open_dpma());
        assert_eq!(
            apps.app_setting("weather", "units").as_deref(),
            Some("metric")
        );
        assert_eq!(
            apps.app_setting("voicemail", "require_password").as_deref(),
            Some("1")
        );
        assert_eq!(apps.app_setting("status", "units"), None);
    }

    #[test]
    fn a_server_disables_an_app() {
        let (_dir, apps) =
            phone_with(phone_config(&[("apps.voicemail.disabled", "true")], &[]).unwrap());
        assert!(!apps.app_enabled("voicemail"));
        assert!(apps.app_enabled("parking"));
    }

    #[test]
    fn an_app_reads_a_setting_in_the_stock_spelling() {
        let (_dir, apps) = phone_with(phone_config(&[("audio.ringer_volume", "7")], &[]).unwrap());
        assert_eq!(apps.setting("time_format").as_deref(), Some("h:mm a"));
        assert_eq!(apps.setting("date_format").as_deref(), Some("M/d/yy"));
        assert_eq!(apps.setting("ringer_volume").as_deref(), Some("7"));
        assert_eq!(apps.setting("no_such_setting"), None);
    }

    #[test]
    fn the_apps_clock_has_24_hours_when_the_time_format_has() {
        let (_dir, apps) =
            phone_with(phone_config(&[("display.time_format", "HH:mm")], &[]).unwrap());
        assert!(apps.clock_24h());
    }
}
