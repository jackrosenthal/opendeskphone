//! `ConfigService`'s idle softkeys and theme.

use alloc::borrow::ToOwned;
use alloc::boxed::Box;
use alloc::format;
use alloc::vec::Vec;

use buffa::Enumeration as _;
use opendeskphone_config::{Config, IdleFunction, IdleSoftkey, ThemeChoice};
use opendeskphone_state as st;

use super::{config_error, locked, setting_source, view};
use crate::pb::settings as settings_pb;
use crate::{Error, Host, pb};

// ---------------------------------------------------------- idle softkeys

fn pb_softkey(key: &IdleSoftkey) -> settings_pb::IdleSoftkey {
    use settings_pb::idle_softkey::{Action, Function};
    let action = match key {
        IdleSoftkey::Function(f) => Action::Function(
            Function::from_i32(f.number())
                .unwrap_or(Function::FUNCTION_UNSPECIFIED)
                .into(),
        ),
        IdleSoftkey::App(name) => Action::App(Box::new(settings_pb::App { name: name.clone() })),
    };
    settings_pb::IdleSoftkey {
        action: Some(action),
    }
}

fn softkey_from(key: &settings_pb::IdleSoftkey) -> Result<IdleSoftkey, Error> {
    use settings_pb::idle_softkey::Action;
    match &key.action {
        Some(Action::Function(f)) => {
            IdleFunction::from_number(f.to_i32()).map(IdleSoftkey::Function)
        }
        Some(Action::App(app)) => (app.name.len() <= 64
            && opendeskphone_config::settings::valid_app_name(&app.name))
        .then(|| IdleSoftkey::App(app.name.clone())),
        None => None,
    }
    .ok_or_else(|| Error::invalid("not a softkey"))
}

fn function_label(function: IdleFunction) -> &'static str {
    match function {
        IdleFunction::CallLog => "Call Log",
        IdleFunction::Contacts => "Contacts",
        IdleFunction::Status => "Status",
        IdleFunction::Menu => "Menu",
        IdleFunction::Apps => "Apps",
        IdleFunction::Dnd => "DND",
        IdleFunction::Forward => "Forward",
        IdleFunction::Redial => "Redial",
        IdleFunction::Theme => "Theme",
        IdleFunction::Voicemail => "Voicemail",
    }
}

/// The softkeys in effect and every softkey the phone offers: the
/// functions the model has (the theme selector only on a color model),
/// then an entry per app but the contacts and voicemail apps, which the
/// functions of those names stand for.
fn idle_softkeys<H: Host>(h: &H, cfg: &Config) -> pb::IdleSoftkeys {
    let set = cfg.idle_softkeys();
    let choice = |key: &IdleSoftkey, label: &str| pb::IdleSoftkeyChoice {
        softkey: Some(pb_softkey(key)).into(),
        label: label.to_owned(),
    };
    let functions = IdleFunction::ALL
        .into_iter()
        .filter(|f| f.on_model(cfg.model()));
    let mut offered: Vec<IdleSoftkey> = functions.clone().map(IdleSoftkey::Function).collect();
    let mut choices: Vec<pb::IdleSoftkeyChoice> = functions
        .map(|f| choice(&IdleSoftkey::Function(f), function_label(f)))
        .collect();
    // The apps the phone has (one that is switched off is not among them).
    let apps = h.store().get::<st::Apps>();
    let app_label = |a: &st::AppInfo| {
        format!(
            "{} (app)",
            if a.display_name.is_empty() {
                &a.name
            } else {
                &a.display_name
            }
        )
    };
    for a in apps
        .installed
        .iter()
        .filter(|a| !matches!(a.name.as_str(), "contacts" | "voicemail"))
    {
        let key = IdleSoftkey::App(a.name.clone());
        choices.push(choice(&key, &app_label(a)));
        offered.push(key);
    }
    // A softkey in effect for an app that is not offered keeps its entry:
    // one for the contacts or the voicemail app, labeled as the other apps
    // are, and one for an app the phone does not have (the phone does not
    // show it), labeled with the app's name.
    for key in &set.keys {
        if let IdleSoftkey::App(name) = key
            && !offered.contains(key)
        {
            let label = apps
                .installed
                .iter()
                .find(|a| &a.name == name)
                .map(app_label)
                .unwrap_or_else(|| name.clone());
            choices.push(choice(key, &label));
            offered.push(key.clone());
        }
    }
    pb::IdleSoftkeys {
        softkeys: set.keys.iter().map(pb_softkey).collect(),
        source: setting_source(set.source).into(),
        locked: set.locked,
        choices,
    }
}

pub async fn get_idle_softkeys<H: Host>(
    h: &H,
    _req: pb::GetIdleSoftkeysRequest,
) -> Result<pb::GetIdleSoftkeysResponse, Error> {
    Ok(pb::GetIdleSoftkeysResponse {
        idle_softkeys: Some(idle_softkeys(h, &view(h))).into(),
    })
}

pub async fn set_idle_softkeys<H: Host>(
    h: &H,
    req: pb::SetIdleSoftkeysRequest,
) -> Result<pb::SetIdleSoftkeysResponse, Error> {
    if req.softkeys.len() > 64 {
        return Err(Error::invalid("too many softkeys"));
    }
    let list = req
        .softkeys
        .iter()
        .map(softkey_from)
        .collect::<Result<Vec<IdleSoftkey>, Error>>()?;
    let model = h.store().model();
    let (config, _) = h
        .change(true, move |c| {
            if Config::from_store(c, 0, model).idle_softkeys().locked {
                return Err(locked());
            }
            // An empty list drops the phone's list.
            if list.is_empty() {
                c.unset("display.idle_softkeys").map_err(config_error)?;
            } else {
                c.update_local(|l| {
                    l.display.get_or_insert_default().idle_softkeys =
                        opendeskphone_config::pb::IdleSoftkeys {
                            items: list.iter().map(IdleSoftkey::to_config).collect(),
                            ..Default::default()
                        }
                        .into();
                })
                .map_err(config_error)?;
            }
            Ok(Config::from_store(c, 0, model))
        })
        .await?;
    Ok(pb::SetIdleSoftkeysResponse {
        idle_softkeys: Some(idle_softkeys(h, &config)).into(),
    })
}

// ------------------------------------------------------------------ theme

/// The theme in effect and every built-in one.  A name the firmware does
/// not have is the default theme, as on the phone's screen.
fn theme(cfg: &Config) -> pb::Theme {
    let set = cfg.theme();
    let (name, picture) = match &set.choice {
        ThemeChoice::Builtin(name) => (name.as_str(), false),
        ThemeChoice::Picture => (set.builtin.as_str(), true),
    };
    let id = st::THEMES
        .iter()
        .find(|w| w.id == name)
        .map_or(st::DEFAULT_THEME, |w| w.id);
    pb::Theme {
        id: id.to_owned(),
        source: setting_source(set.source).into(),
        locked: set.locked,
        choices: st::THEMES
            .iter()
            .map(|w| pb::ThemeChoice {
                id: w.id.to_owned(),
                name: w.name.to_owned(),
                category: w.category.to_owned(),
            })
            .collect(),
        picture,
    }
}

pub async fn get_theme<H: Host>(
    h: &H,
    _req: pb::GetThemeRequest,
) -> Result<pb::GetThemeResponse, Error> {
    Ok(pb::GetThemeResponse {
        theme: Some(theme(&view(h))).into(),
    })
}

pub async fn set_theme<H: Host>(
    h: &H,
    req: pb::SetThemeRequest,
) -> Result<pb::SetThemeResponse, Error> {
    let id = req.id;
    if !id.is_empty() && !st::THEMES.iter().any(|w| w.id == id) {
        return Err(Error::invalid("not a theme"));
    }
    let model = h.store().model();
    let (set, _) = h
        .change(true, move |c| {
            if Config::from_store(c, 0, model).theme().locked {
                return Err(locked());
            }
            c.update_local(|l| {
                l.display.get_or_insert_default().theme = (!id.is_empty()).then_some(id);
            })
            .map_err(config_error)?;
            Ok(theme(&Config::from_store(c, 0, model)))
        })
        .await?;
    Ok(pb::SetThemeResponse {
        theme: Some(set).into(),
    })
}
