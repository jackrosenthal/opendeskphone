//! Wi-Fi (D65 and D80): the scan on opening, what can be chosen and what
//! choosing sends, a saved network's IP settings and forgetting, and the
//! boot screen that opens Wi-Fi while the phone waits for the network.

use opendeskphone_hal::Hal;
use opendeskphone_state::*;
use opendeskphone_ui::osk::Cap;
use opendeskphone_ui::{Hit, Ui, UiConfig};
use std::net::Ipv4Addr;

struct Rig {
    store: Store,
    ui: Ui,
    sim: opendeskphone_hal::sim::SimHandle,
    network: CommandReceiver,
}

fn ap(ssid: &str, dbm: i16, security: WifiSecurity) -> WifiAp {
    WifiAp {
        ssid: ssid.into(),
        bssid: "02:00:00:00:00:01".into(),
        signal_dbm: dbm,
        freq_mhz: 2437,
        security,
    }
}

fn home(source: WifiSource) -> WifiSaved {
    WifiSaved {
        ssid: "Home".into(),
        security: WifiSecurity::Wpa2Personal,
        source,
        ..Default::default()
    }
}

impl Rig {
    /// A running phone with Wi-Fi hardware, its network on Ethernet.
    fn new(model: Model) -> Rig {
        let mut hal = Hal::sim(model);
        let sim = hal.sim.clone().unwrap();
        let store = Store::new(model);
        store.update::<System, _>(|s| s.phase = Phase::Running);
        store.update::<Network, _>(|n| {
            n.phase = NetPhase::Up;
            n.lan.up = true;
            n.wifi.present = true;
        });
        let network = store.handle(Domain::Network);
        let mut ui = Ui::from_hal(
            &mut hal,
            store.clone(),
            UiConfig {
                backlight_timeout_secs: 0,
                ..Default::default()
            },
        );
        ui.set_fixed_time(Some((5_000_000, 1_794_607_087)));
        ui.pump();
        Rig {
            store,
            ui,
            sim,
            network,
        }
    }
    /// The state changed, and the UI has had its turn after it (a screen
    /// that opens on a change does so at the deadline its draw set).
    fn wifi(&mut self, f: impl FnOnce(&mut Network)) {
        self.store.update::<Network, _>(f);
        self.ui.pump();
        self.ui.pump();
    }
    fn show(&mut self, screen: &str) {
        let p = self.store.send(Command::ShowScreen {
            name: screen.into(),
        });
        self.ui.pump();
        assert_eq!(p.wait(), Ok(Reply::Done), "{screen}");
    }
    fn tap(&mut self, key: Key) {
        self.sim.tap(key);
        self.ui.pump();
        self.ui.pump();
    }
    fn keys(&mut self, keys: &[Key]) {
        for k in keys {
            self.tap(*k);
        }
    }
    fn touch(&mut self, hit: Hit) {
        let r = self
            .ui
            .canvas()
            .hit_rect(hit)
            .unwrap_or_else(|| panic!("no region {hit:?} on {}", self.screen()));
        self.sim
            .touch_tap((r.x + r.w / 2) as u16, (r.y + r.h / 2) as u16);
        self.ui.pump();
        self.ui.pump();
    }
    fn screen(&self) -> String {
        self.ui.screen_name()
    }
    /// The commands the network got, each answered.
    fn sent(&self) -> Vec<Command> {
        let mut v = Vec::new();
        while let Some(env) = self.network.try_recv() {
            v.push(env.command.clone());
            env.done();
        }
        v
    }
}

/// The keys that type an address in a numeric field (`*` is the point).
fn address_keys(a: &str) -> Vec<Key> {
    a.chars()
        .map(|c| {
            if c == '.' {
                Key::Star
            } else {
                Key::Digit(c.to_digit(10).unwrap() as u8)
            }
        })
        .collect()
}

#[test]
fn opening_scans_unless_a_scan_is_under_way() {
    let mut r = Rig::new(Model::D65);
    r.show("wifi");
    assert_eq!(r.sent(), vec![Command::WifiScan]);
    r.tap(Key::Cancel);
    r.wifi(|n| n.wifi.scanning = true);
    r.show("wifi");
    assert_eq!(r.sent(), vec![]);
}

#[test]
fn choosing_a_network_joins_what_the_phone_can_join() {
    let mut r = Rig::new(Model::D65);
    r.wifi(|n| {
        n.wifi.scan = vec![
            ap("Guest", -50, WifiSecurity::Open),
            ap("Office", -60, WifiSecurity::Wpa2Personal),
            ap("Corp", -70, WifiSecurity::Unsupported),
        ]
    });
    r.show("wifi");
    r.sent();
    // An open network: saved at once.
    r.tap(Key::Select);
    assert_eq!(
        r.sent(),
        vec![Command::WifiSave {
            ssid: "Guest".into(),
            security: WifiSecurity::Open,
            passphrase: None,
            hidden: false,
            ipv4: WifiIpv4::Dhcp
        }]
    );
    assert_eq!(r.screen(), "wifi");
    // A secured one: its passphrase first, which an empty one is not.
    r.tap(Key::Down);
    r.tap(Key::Select);
    assert_eq!(r.screen(), "wifi-passphrase");
    r.tap(Key::Select);
    assert_eq!(r.screen(), "wifi-passphrase");
    assert_eq!(r.sent(), vec![]);
    r.tap(Key::Cancel);
    // One the phone cannot join: nothing.
    r.tap(Key::Down);
    r.tap(Key::Select);
    assert_eq!(r.screen(), "wifi");
    assert_eq!(r.sent(), vec![]);
}

#[test]
fn a_passphrase_is_typed_on_the_keyboard() {
    let mut r = Rig::new(Model::D80);
    r.wifi(|n| n.wifi.scan = vec![ap("Office", -60, WifiSecurity::Wpa2Personal)]);
    r.show("wifi");
    r.sent();
    r.touch(Hit::Row { list: 0, row: 0 });
    assert_eq!(r.screen(), "wifi-passphrase");
    for ch in "letmein1".chars() {
        r.touch(Cap::Char(ch).hit());
    }
    r.touch(Cap::Done.hit());
    assert_eq!(
        r.sent(),
        vec![Command::WifiSave {
            ssid: "Office".into(),
            security: WifiSecurity::Wpa2Personal,
            passphrase: Some("letmein1".into()),
            hidden: false,
            ipv4: WifiIpv4::Dhcp,
        }]
    );
    assert_eq!(r.screen(), "wifi");
}

#[test]
fn a_passphrase_is_typed_by_multitap_on_a_gray_keypad() {
    let mut r = Rig::new(Model::D40);
    r.wifi(|n| n.wifi.scan = vec![ap("Office", -60, WifiSecurity::Wpa2Personal)]);
    r.show("wifi");
    r.sent();
    r.tap(Key::Select);
    assert_eq!(r.screen(), "wifi-passphrase");
    // Two presses of each key, 2 thru 9: the second letter of each.
    for d in 2..=9 {
        r.keys(&[Key::Digit(d), Key::Digit(d)]);
    }
    r.tap(Key::Select);
    assert_eq!(
        r.sent(),
        vec![Command::WifiSave {
            ssid: "Office".into(),
            security: WifiSecurity::Wpa2Personal,
            passphrase: Some("behknqux".into()),
            hidden: false,
            ipv4: WifiIpv4::Dhcp,
        }]
    );
    assert_eq!(r.screen(), "wifi");
}

#[test]
fn a_saved_network_connects_only_over_wifi() {
    let mut r = Rig::new(Model::D65);
    r.wifi(|n| n.wifi.saved = vec![home(WifiSource::Local)]);
    r.show("wifi");
    r.sent();
    r.tap(Key::Soft(3));
    assert_eq!(r.sent(), vec![]);
    r.wifi(|n| {
        n.uplink = Uplink::Wifi;
        n.lan.up = false;
    });
    r.tap(Key::Soft(3));
    assert_eq!(
        r.sent(),
        vec![Command::WifiConnect {
            ssid: "Home".into()
        }]
    );
    r.wifi(|n| {
        n.wifi.status = WifiStatus::Connecting {
            ssid: "Home".into(),
        }
    });
    r.tap(Key::Soft(3));
    assert_eq!(r.sent(), vec![]);
}

#[test]
fn a_saved_network_takes_static_addresses_and_is_forgotten() {
    let mut r = Rig::new(Model::D65);
    r.wifi(|n| n.wifi.saved = vec![home(WifiSource::Local)]);
    r.show("wifi");
    r.tap(Key::Select);
    assert_eq!(r.screen(), "wifi-network");
    // State, Change passphrase, IP settings, and Forget network.
    r.tap(Key::Digit(3));
    assert_eq!(r.screen(), "wifi-ip");
    // Static, then the address and the mask; the last item saves.
    r.tap(Key::Select);
    r.tap(Key::Digit(2));
    r.keys(&address_keys("10.1.2.30"));
    r.tap(Key::Select);
    r.tap(Key::Digit(3));
    r.keys(&address_keys("255.255.255.0"));
    r.tap(Key::Select);
    r.sent();
    r.tap(Key::Digit(7));
    assert_eq!(
        r.sent(),
        vec![Command::WifiSave {
            ssid: "Home".into(),
            security: WifiSecurity::Wpa2Personal,
            passphrase: None,
            hidden: false,
            ipv4: WifiIpv4::Static {
                address: Ipv4Addr::new(10, 1, 2, 30),
                prefix_len: 24,
                gateway: None,
                dns: vec![]
            },
        }]
    );
    assert_eq!(r.screen(), "wifi-network");
    r.tap(Key::Digit(4));
    assert_eq!(r.screen(), "confirm");
    r.tap(Key::Soft(1));
    assert_eq!(
        r.sent(),
        vec![Command::WifiForget {
            ssid: "Home".into()
        }]
    );
    // Gone: back to the list.
    r.wifi(|n| n.wifi.saved.clear());
    assert_eq!(r.screen(), "wifi");
}

#[test]
fn a_hidden_network_is_joined_by_name() {
    let mut r = Rig::new(Model::D80);
    r.show("wifi");
    // The one row: "Add hidden network".
    r.touch(Hit::Row { list: 0, row: 0 });
    assert_eq!(r.screen(), "wifi-hidden");
    r.touch(Hit::Row { list: 0, row: 0 });
    for ch in "lab".chars() {
        r.touch(Cap::Char(ch).hit());
    }
    r.touch(Cap::Done.hit());
    // Open, and joined.
    r.touch(Hit::Row { list: 0, row: 1 });
    r.sent();
    r.touch(Hit::Row { list: 0, row: 2 });
    assert_eq!(
        r.sent(),
        vec![Command::WifiSave {
            ssid: "lab".into(),
            security: WifiSecurity::Open,
            passphrase: None,
            hidden: true,
            ipv4: WifiIpv4::Dhcp
        }]
    );
    assert_eq!(r.screen(), "wifi");
}

/// The phone waiting for its network over Wi-Fi, which is in `status`.
fn waiting(r: &mut Rig, status: WifiStatus) {
    r.store
        .update::<System, _>(|s| s.phase = Phase::NetworkWait);
    r.wifi(|n| {
        n.phase = NetPhase::Down;
        n.lan.up = false;
        n.uplink = Uplink::Wifi;
        n.wifi.status = status;
    });
}

#[test]
fn the_boot_screen_opens_wifi_when_no_network_is_joined() {
    let failed = WifiStatus::Failed {
        ssid: "Home".into(),
        failure: WifiFailure::WrongPassphrase,
    };
    for status in [WifiStatus::Disconnected, failed] {
        let mut r = Rig::new(Model::D65);
        waiting(&mut r, status);
        assert_eq!(r.screen(), "wifi");
    }
    let mut r = Rig::new(Model::D65);
    waiting(
        &mut r,
        WifiStatus::Connecting {
            ssid: "Home".into(),
        },
    );
    assert_eq!(r.screen(), "boot");
    // On Ethernet (its cable just out), the boot screen stays.
    r.wifi(|n| {
        n.uplink = Uplink::Ethernet;
        n.wifi.status = WifiStatus::Disconnected;
    });
    assert_eq!(r.screen(), "boot");
    // Without the Wi-Fi interface, the boot screen has no way to it.
    let mut r = Rig::new(Model::D65);
    r.wifi(|n| n.wifi.present = false);
    r.store
        .update::<System, _>(|s| s.phase = Phase::NetworkWait);
    r.wifi(|n| n.lan.up = false);
    r.tap(Key::Soft(2));
    assert_eq!(r.screen(), "boot");
}

#[test]
fn wifi_left_stays_closed_until_something_changes() {
    let mut r = Rig::new(Model::D65);
    waiting(&mut r, WifiStatus::Disconnected);
    assert_eq!(r.screen(), "wifi");
    r.tap(Key::Cancel);
    assert_eq!(r.screen(), "boot");
    r.ui.pump();
    assert_eq!(r.screen(), "boot");
    // The softkey opens it again.
    r.tap(Key::Soft(2));
    assert_eq!(r.screen(), "wifi");
    r.tap(Key::Cancel);
    // A try at a saved network that fails: open again.
    r.wifi(|n| {
        n.wifi.status = WifiStatus::Connecting {
            ssid: "Home".into(),
        }
    });
    assert_eq!(r.screen(), "boot");
    r.wifi(|n| {
        n.wifi.status = WifiStatus::Failed {
            ssid: "Home".into(),
            failure: WifiFailure::NotFound,
        }
    });
    assert_eq!(r.screen(), "wifi");
    // Joined, and the network up: setup goes on.
    r.wifi(|n| {
        n.wifi.status = WifiStatus::Connected {
            ssid: "Home".into(),
            bssid: String::new(),
            signal_dbm: -50,
            freq_mhz: 2437,
        }
    });
    r.store
        .update::<System, _>(|s| s.phase = Phase::Provisioning);
    r.wifi(|n| n.phase = NetPhase::Up);
    assert_eq!(r.screen(), "provisioning");
}

#[test]
fn the_touch_boot_screen_has_a_wifi_button() {
    let mut r = Rig::new(Model::D80);
    waiting(&mut r, WifiStatus::Disconnected);
    assert_eq!(r.screen(), "wifi");
    r.touch(Hit::Key(Key::Cancel));
    assert_eq!(r.screen(), "boot");
    r.touch(Hit::Soft(2));
    assert_eq!(r.screen(), "wifi");
}

#[test]
fn the_adapter_update_covers_the_screen_until_it_ends() {
    for model in [Model::D40, Model::D65] {
        let mut r = Rig::new(model);
        r.show("menu");
        assert_eq!(r.screen(), "menu");
        r.wifi(|n| n.wifi.adapter_update = Some(10));
        assert_eq!(r.screen(), "adapter-update");
        // Keys do nothing under the notice.
        r.tap(Key::Cancel);
        r.wifi(|n| n.wifi.adapter_update = Some(60));
        assert_eq!(r.screen(), "adapter-update");
        // A call goes over the notice.
        let id = r.store.next_call_id();
        r.store.update::<Calls, _>(|c| {
            let caller = Party {
                name: "Ada".into(),
                number: "201".into(),
                uri: String::new(),
            };
            c.calls
                .push(Call::new(id, AccountId(0), Direction::Incoming, caller));
        });
        r.ui.pump();
        assert_ne!(r.screen(), "adapter-update");
        r.store.update::<Calls, _>(|c| c.calls.clear());
        r.ui.pump();
        assert_eq!(r.screen(), "adapter-update");
        // The notice goes when the update ends, and leaves the screen
        // under the notice.
        r.wifi(|n| n.wifi.adapter_update = None);
        assert_eq!(r.screen(), "menu");
        assert!(r.store.get::<opendeskphone_state::Ui>().notices.is_empty());
        // A failure leaves a notice.
        r.wifi(|n| n.wifi.adapter_update = Some(80));
        r.wifi(|n| {
            n.wifi.adapter_update = None;
            n.wifi.adapter_update_failure = Some(AdapterUpdateFailure::BadHash);
        });
        let notices = r.store.get::<opendeskphone_state::Ui>().notices.clone();
        let shown: Vec<_> = notices
            .iter()
            .map(|n| (n.title.as_str(), n.text.as_str()))
            .collect();
        assert_eq!(
            shown,
            [(
                "Wi-Fi adapter update failed",
                "The new firmware arrived damaged. The adapter keeps the old firmware."
            )]
        );
    }
}
