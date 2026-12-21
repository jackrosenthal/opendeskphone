//! State store types to protobuf messages: those of the services both
//! firmwares serve are opendeskphone-web-services', and the rest are here.

pub use opendeskphone_web_services::convert::*;

use crate::pb;
use opendeskphone_state as st;

pub fn audio_path_from(p: buffa::EnumValue<pb::AudioPath>) -> Option<st::AudioPath> {
    match p.as_known()? {
        pb::AudioPath::Unspecified => None,
        pb::AudioPath::None => Some(st::AudioPath::None),
        pb::AudioPath::Handset => Some(st::AudioPath::Handset),
        pb::AudioPath::Headset => Some(st::AudioPath::Headset),
        pb::AudioPath::Speaker => Some(st::AudioPath::Speaker),
    }
}

pub fn call_log(l: &st::CallLog) -> Vec<pb::CallLogEntry> {
    l.entries
        .iter()
        .map(|e| pb::CallLogEntry {
            id: e.id,
            kind: match e.kind {
                st::CallLogKind::Missed => pb::CallLogKind::Missed,
                st::CallLogKind::Received => pb::CallLogKind::Received,
                st::CallLogKind::Placed => pb::CallLogKind::Placed,
            }
            .into(),
            party: Some(party(&e.party)).into(),
            account: e.account.0 as u32,
            start_unix: e.start_unix,
            duration_secs: e.duration_secs,
        })
        .collect()
}

/// The kind of an app, which the app manager gives by the names of the
/// manifest's kinds.
fn app_kind(kind: st::AppKind) -> pb::AppKind {
    match kind {
        st::AppKind::Foreground => pb::AppKind::Foreground,
        st::AppKind::Background => pb::AppKind::Background,
    }
}

pub fn apps(a: &st::Apps) -> pb::AppsSnapshot {
    // One list by name, so that an app keeps its place when it is switched
    // on or off.
    let mut all: Vec<(&st::AppInfo, bool)> = a
        .installed
        .iter()
        .map(|i| (i, false))
        .chain(a.disabled.iter().map(|i| (i, true)))
        .collect();
    all.sort_by(|x, y| x.0.name.cmp(&y.0.name));
    pb::AppsSnapshot {
        apps: all
            .into_iter()
            .map(|(i, disabled)| pb::App {
                name: i.name.clone(),
                id: i.id.clone(),
                display_name: if i.display_name.is_empty() {
                    i.name.clone()
                } else {
                    i.display_name.clone()
                },
                description: i.description.clone(),
                kind: app_kind(i.kind).into(),
                has_idle: i.has_idle,
                hidden: i.hidden,
                builtin: i.builtin,
                running: i.running,
                foreground: a.foreground.as_deref() == Some(i.name.as_str()),
                disabled,
            })
            .collect(),
        foreground: a.foreground.clone().unwrap_or_default(),
        idle_app: a.idle_app.clone().unwrap_or_default(),
    }
}

pub fn lamp_color(c: st::LampColor) -> pb::LampColor {
    match c {
        st::LampColor::Off => pb::LampColor::Off,
        st::LampColor::Red => pb::LampColor::Red,
        st::LampColor::Green => pb::LampColor::Green,
        st::LampColor::Amber => pb::LampColor::Amber,
    }
}

pub fn lamp_blink(b: st::Blink) -> pb::LampBlink {
    match b {
        st::Blink::Solid => pb::LampBlink::Solid,
        st::Blink::Slow => pb::LampBlink::Slow,
        st::Blink::Fast => pb::LampBlink::Fast,
        st::Blink::Wink => pb::LampBlink::Wink,
    }
}

pub fn key(k: st::Key) -> pb::Key {
    use pb::key::Kind as K;
    let (kind, index, module) = match k {
        st::Key::Digit(d) => (K::Digit, u32::from(d), 0),
        st::Key::Star => (K::Star, 0, 0),
        st::Key::Pound => (K::Pound, 0, 0),
        st::Key::Up => (K::Up, 0, 0),
        st::Key::Down => (K::Down, 0, 0),
        st::Key::Left => (K::Left, 0, 0),
        st::Key::Right => (K::Right, 0, 0),
        st::Key::Select => (K::Select, 0, 0),
        st::Key::Cancel => (K::Cancel, 0, 0),
        st::Key::VolumeUp => (K::VolumeUp, 0, 0),
        st::Key::VolumeDown => (K::VolumeDown, 0, 0),
        st::Key::Soft(n) => (K::Soft, u32::from(n), 0),
        st::Key::Line(n) => (K::Line, u32::from(n), 0),
        st::Key::Blf(n) => (K::Blf, u32::from(n), 0),
        st::Key::Mute => (K::Mute, 0, 0),
        st::Key::Speaker => (K::Speaker, 0, 0),
        st::Key::Headset => (K::Headset, 0, 0),
        st::Key::Hold => (K::Hold, 0, 0),
        st::Key::Transfer => (K::Transfer, 0, 0),
        st::Key::Redial => (K::Redial, 0, 0),
        st::Key::Messages => (K::Messages, 0, 0),
        st::Key::Conference => (K::Conference, 0, 0),
        st::Key::Info => (K::Info, 0, 0),
        st::Key::BlfPageLeft => (K::BlfPageLeft, 0, 0),
        st::Key::BlfPageRight => (K::BlfPageRight, 0, 0),
        st::Key::Status => (K::Status, 0, 0),
        st::Key::Contacts => (K::Contacts, 0, 0),
        st::Key::Apps => (K::Apps, 0, 0),
        st::Key::Menu => (K::Menu, 0, 0),
        st::Key::Expansion { module, key } => (K::Expansion, u32::from(key), u32::from(module)),
        st::Key::Unknown(code) => (K::Raw, u32::from(code), 0),
    };
    pb::Key {
        kind: kind.into(),
        index,
        module,
    }
}

/// The key a message names; `None` for one that no phone has (an
/// unspecified kind, or an index out of range).  `index` and `module` are
/// ignored where the kind has no use for them.
pub fn key_from(k: &pb::Key) -> Option<st::Key> {
    use pb::key::Kind as K;
    let numbered = |max: u32| (1..=max).contains(&k.index).then_some(k.index as u8);
    Some(match k.kind.as_known()? {
        K::Unspecified => return None,
        K::Digit => st::Key::Digit((k.index <= 9).then_some(k.index as u8)?),
        K::Star => st::Key::Star,
        K::Pound => st::Key::Pound,
        K::Up => st::Key::Up,
        K::Down => st::Key::Down,
        K::Left => st::Key::Left,
        K::Right => st::Key::Right,
        K::Select => st::Key::Select,
        K::Cancel => st::Key::Cancel,
        K::VolumeUp => st::Key::VolumeUp,
        K::VolumeDown => st::Key::VolumeDown,
        K::Soft => st::Key::Soft(numbered(4)?),
        K::Line => st::Key::Line(numbered(12)?),
        K::Blf => st::Key::Blf(numbered(10)?),
        K::Mute => st::Key::Mute,
        K::Speaker => st::Key::Speaker,
        K::Headset => st::Key::Headset,
        K::Hold => st::Key::Hold,
        K::Transfer => st::Key::Transfer,
        K::Redial => st::Key::Redial,
        K::Messages => st::Key::Messages,
        K::Conference => st::Key::Conference,
        K::Info => st::Key::Info,
        K::BlfPageLeft => st::Key::BlfPageLeft,
        K::BlfPageRight => st::Key::BlfPageRight,
        K::Status => st::Key::Status,
        K::Contacts => st::Key::Contacts,
        K::Apps => st::Key::Apps,
        K::Menu => st::Key::Menu,
        K::Expansion => st::Key::Expansion {
            module: u8::try_from(k.module).ok()?,
            key: u8::try_from(k.index).ok()?,
        },
        K::Raw => st::Key::Unknown(u16::try_from(k.index).ok()?),
    })
}

fn bluetooth_device(d: &st::BluetoothDevice) -> pb::BluetoothDevice {
    pb::BluetoothDevice {
        address: d.addr.clone(),
        name: d.name.clone(),
        rssi: d.rssi as i32,
    }
}

pub fn bluetooth(b: &st::Bluetooth) -> pb::BluetoothSnapshot {
    pb::BluetoothSnapshot {
        present: b.present,
        powered: b.powered,
        address: b.address.clone(),
        discovering: b.discovering,
        found: b.found.iter().map(bluetooth_device).collect(),
        paired: b.paired.iter().map(bluetooth_device).collect(),
        pairing_with: b.pairing_with.clone(),
        pairing: b
            .pairing
            .as_ref()
            .map(|p| pb::BluetoothPairing {
                address: p.addr.clone(),
                name: p.name.clone(),
                passkey: p.passkey,
                pin_needed: p.pin_needed,
            })
            .into(),
        connected: b.connected.clone(),
        audio_open: b.audio_open,
        error: b.error.clone(),
    }
}

fn page_group(g: &st::PageGroup) -> pb::PageGroup {
    pb::PageGroup {
        id: g.id.clone(),
        name: g.name.clone(),
        address: g.addr.clone(),
        port: g.port as u32,
    }
}

pub fn paging(p: &st::Paging) -> pb::PagingSnapshot {
    let (activity, group, name) = match &p.activity {
        st::PageActivity::Idle => (pb::PageActivity::PAGE_ACTIVITY_IDLE, "", ""),
        st::PageActivity::Receiving { group, name } => (
            pb::PageActivity::PAGE_ACTIVITY_RECEIVING,
            group.as_str(),
            name.as_str(),
        ),
        st::PageActivity::Blocked { group, name } => (
            pb::PageActivity::PAGE_ACTIVITY_BLOCKED,
            group.as_str(),
            name.as_str(),
        ),
        st::PageActivity::Sending { group, name } => (
            pb::PageActivity::PAGE_ACTIVITY_SENDING,
            group.as_str(),
            name.as_str(),
        ),
    };
    pb::PagingSnapshot {
        listeners: p.listeners.iter().map(page_group).collect(),
        broadcasts: p.broadcasts.iter().map(page_group).collect(),
        activity: activity.into(),
        active_group: group.to_owned(),
        active_name: name.to_owned(),
        error: p.error.clone(),
    }
}

pub fn alarm(a: &st::Alarm) -> pb::Alarm {
    pb::Alarm {
        id: a.id,
        hour: a.hour.into(),
        minute: a.minute.into(),
        days: a.days.into(),
        tone: a.tone.clone(),
        enabled: a.enabled,
    }
}

pub fn alarms(a: &st::Alarms) -> pb::AlarmsSnapshot {
    let time = |t: Option<(u32, u64)>| {
        t.map(|(id, unix_secs)| pb::AlarmTime { id, unix_secs })
            .into()
    };
    pb::AlarmsSnapshot {
        alarms: a.alarms.iter().map(alarm).collect(),
        tones: a.tones.clone(),
        next: time(a.next),
        ringing: a.ringing.as_ref().map(|r| r.id),
        snoozed: time(a.snoozed),
        snooze_secs: a.snooze_secs,
        max_alarms: st::Alarms::MAX as u32,
    }
}

pub fn expansion(e: &st::Expansion) -> pb::ExpansionSnapshot {
    pb::ExpansionSnapshot {
        enabled: e.enabled,
        modules: e
            .modules
            .iter()
            .map(|m| pb::ExpansionModule {
                node: m.node as u32,
                address: m.addr.clone(),
                version: m.version.clone(),
                page: m.page as u32,
            })
            .collect(),
        error: e.error.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_round_trip() {
        let keys = [
            st::Key::Digit(0),
            st::Key::Digit(9),
            st::Key::Star,
            st::Key::Pound,
            st::Key::Up,
            st::Key::Down,
            st::Key::Left,
            st::Key::Right,
            st::Key::Select,
            st::Key::Cancel,
            st::Key::VolumeUp,
            st::Key::VolumeDown,
            st::Key::Soft(1),
            st::Key::Soft(4),
            st::Key::Line(12),
            st::Key::Blf(10),
            st::Key::Mute,
            st::Key::Speaker,
            st::Key::Headset,
            st::Key::Hold,
            st::Key::Transfer,
            st::Key::Redial,
            st::Key::Messages,
            st::Key::Conference,
            st::Key::Info,
            st::Key::BlfPageLeft,
            st::Key::BlfPageRight,
            st::Key::Status,
            st::Key::Contacts,
            st::Key::Apps,
            st::Key::Menu,
            st::Key::Expansion { module: 1, key: 17 },
            st::Key::Unknown(700),
        ];
        for k in keys {
            assert_eq!(key_from(&key(k)), Some(k), "{k:?}");
        }
        let kind = |kind: pb::key::Kind, index: u32| pb::Key {
            kind: kind.into(),
            index,
            module: 0,
        };
        for bad in [
            pb::Key::default(),
            kind(pb::key::Kind::KIND_DIGIT, 10),
            kind(pb::key::Kind::KIND_SOFT, 0),
            kind(pb::key::Kind::KIND_SOFT, 5),
            kind(pb::key::Kind::KIND_LINE, 13),
            kind(pb::key::Kind::KIND_BLF, 11),
            kind(pb::key::Kind::KIND_EXPANSION, 256),
            kind(pb::key::Kind::KIND_RAW, 65536),
        ] {
            assert_eq!(key_from(&bad), None, "{bad:?}");
        }
    }
}
