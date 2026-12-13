//! The desk phone over [`crate::Ua`]: call policy, the media engine, and
//! the store.

mod calls;
pub mod config;
pub mod keys;
pub mod media;
mod presence;
pub mod service;

use crate::transport::tokio::StdRawMutex;
use crate::util::NameAddr;
use crate::{AccountId, CallId, IncomingMessage, Ua, UaEvent};
use alloc::collections::{BTreeMap, BTreeSet};
use alloc::format;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;
use config::SipConfig;
use core::time::Duration;
use media::MediaControl;
use opendeskphone_state::{
    Account, Accounts, ActiveHost, BlfEntry, BlfState, Blink, Event, Keys, LampColor, LampState,
    LineKey, LineKeyBinding, Mwi, MwiAccount, Party, Presence, RapidDialKey, Registration, Store,
    Subsystem, clock,
};
use tokio::sync::mpsc;

pub(crate) type PhoneUa = Ua<StdRawMutex>;

pub(crate) enum Timer {
    NoAnswer { call: CallId },
    Linger { call: CallId },
    PageReturn { generation: u64 },
    Heartbeat,
}

pub(crate) struct Phone<'a> {
    ua: &'a PhoneUa,
    store: Store,
    cfg: SipConfig,
    media: Arc<dyn MediaControl>,
    timers: mpsc::UnboundedSender<Timer>,
    conference: Vec<CallId>,
    last_dialed: Option<(String, Option<AccountId>)>,
    listeners: Vec<mpsc::UnboundedSender<IncomingMessage>>,
    page_changes: u64,
    calls: BTreeMap<CallId, Rec>,
}

/// What the phone keeps about a call the store does not show.
struct Rec {
    rtp_port: u16,
    /// To ring the call again.
    alert_info: String,
}

impl<'a> Phone<'a> {
    pub fn new(
        ua: &'a PhoneUa,
        store: Store,
        cfg: SipConfig,
        media: Arc<dyn MediaControl>,
        timers: mpsc::UnboundedSender<Timer>,
    ) -> Self {
        Phone {
            ua,
            store,
            cfg,
            media,
            timers,
            conference: Vec::new(),
            last_dialed: None,
            listeners: Vec::new(),
            page_changes: 0,
            calls: BTreeMap::new(),
        }
    }

    fn after(&self, d: Duration, t: Timer) {
        let tx = self.timers.clone();
        tokio::spawn(async move {
            tokio::time::sleep(d).await;
            let _ = tx.send(t);
        });
    }

    /// Applies the store side of a configuration the user agent already
    /// has.
    pub fn configured(&mut self) {
        self.store
            .update::<opendeskphone_state::Features, _>(|f| f.call_waiting = self.cfg.call_waiting);
        self.publish_accounts(true);
        // One entry per contact, however many keys show it; blanks only
        // reserve keys.
        let prev = self.store.get::<Presence>();
        let mut seen = BTreeSet::new();
        let entries: Vec<BlfEntry> = self
            .cfg
            .blf
            .iter()
            .filter(|b| !b.blank && seen.insert(b.id.clone()))
            .map(|b| {
                let p = prev.get(&b.id);
                BlfEntry {
                    id: b.id.clone(),
                    label: b.label.clone(),
                    number: b.number.clone(),
                    uri: self
                        .ua
                        .watch_uri(b.account, &b.subscribe)
                        .unwrap_or_default(),
                    account: Some(b.account),
                    state: p.map_or(BlfState::Unknown, |p| p.state),
                    status: p.map(|p| p.status).unwrap_or_default(),
                    status_text: p.map(|p| p.status_text.clone()).unwrap_or_default(),
                    pickup_ringing: b.pickup_ringing,
                    subscribed: false,
                }
            })
            .collect();
        self.store.update::<Presence, _>(|p| p.entries = entries);
        self.sync_keys();
    }

    pub async fn reconfigure(&mut self, cfg: SipConfig) {
        self.ua.reconfigure(cfg.ua_config()).await;
        self.cfg = cfg;
        self.configured();
    }

    pub fn heartbeat(&self) {
        self.store.heartbeat(Subsystem::Sip);
        self.after(Duration::from_secs(5), Timer::Heartbeat);
    }

    pub fn on_timer(&mut self, t: Timer) {
        match t {
            Timer::NoAnswer { call } => self.on_no_answer(call),
            Timer::Linger { call } => self.on_linger(call),
            Timer::PageReturn { generation } => {
                if generation == self.page_changes {
                    self.store.update::<Keys, _>(|k| k.rapid_page = 0);
                    self.sync_keys();
                }
            }
            Timer::Heartbeat => self.heartbeat(),
        }
    }

    pub fn on_event(&mut self, ev: UaEvent) {
        match ev {
            UaEvent::Registering { account } => {
                self.set_registration(account, Registration::Registering)
            }
            UaEvent::Registered {
                account,
                alternate,
                expires,
            } => self.set_registration(
                account,
                Registration::Registered {
                    host: if alternate {
                        ActiveHost::Alternate
                    } else {
                        ActiveHost::Primary
                    },
                    expires_mono_ms: clock::mono_ms() + expires as u64 * 1000,
                },
            ),
            UaEvent::ServerChanged { account, alternate } => {
                // Stock's `digium.phone.server_change`: the account and
                // which of its hosts.
                self.store.emit(Event::Push {
                    name: "digium.phone.server_change".into(),
                    body: format!(
                        "{{\"accountSlot\":{},\"accountSubslot\":{}}}",
                        account.0, alternate as u8
                    ),
                });
            }
            UaEvent::RegistrationFailed {
                account,
                status,
                reason,
                retry_secs,
                ..
            } => self.set_registration(
                account,
                Registration::Failed {
                    code: status,
                    reason,
                    retry_mono_ms: clock::mono_ms() + retry_secs as u64 * 1000,
                },
            ),
            UaEvent::Incoming(inc) => self.on_incoming(*inc),
            UaEvent::Call(id, ev) => self.on_call(id, ev),
            UaEvent::Watching { id, subscribed } => {
                self.store.update::<Presence, _>(|p| {
                    if let Some(e) = p.entries.iter_mut().find(|e| e.id == id) {
                        e.subscribed = subscribed;
                        if !subscribed {
                            e.state = BlfState::Unknown;
                        }
                    }
                });
                self.sync_keys();
            }
            UaEvent::WatchesDropped { account } => self.store.update::<Presence, _>(|p| {
                for e in p.entries.iter_mut().filter(|e| e.account == Some(account)) {
                    e.subscribed = false;
                }
            }),
            UaEvent::Presence {
                id,
                body,
                terminated,
            } => {
                // One document says both what the contact's line does and
                // what status the user has set.
                if let Some(doc) = presence::parse_presence(&body) {
                    self.store.update::<Presence, _>(|p| {
                        if let Some(e) = p.entries.iter_mut().find(|e| e.id == id) {
                            e.state = doc.state;
                            e.status = doc.status;
                            e.status_text = doc.message.clone();
                            e.subscribed = !terminated;
                        }
                    });
                    self.sync_keys();
                }
            }
            UaEvent::Mwi { account, summary } => {
                self.store.update::<Mwi, _>(|s| {
                    let entry = MwiAccount {
                        account,
                        waiting: summary.waiting,
                        new: summary.new,
                        old: summary.old,
                        urgent_new: summary.urgent_new,
                        urgent_old: summary.urgent_old,
                    };
                    match s.accounts.iter_mut().find(|a| a.account == account) {
                        Some(a) => *a = entry,
                        None => s.accounts.push(entry),
                    }
                });
                self.sync_keys();
            }
            UaEvent::CheckSync => {
                // Polycom-style "fetch your configuration again" (stock
                // `enable_check_sync`).
                if self.cfg.check_sync {
                    log::info!("sip: check-sync received; asking for the configuration again");
                    self.store.post(opendeskphone_state::Command::Reprovision);
                }
            }
        }
    }

    /// DPMA traffic goes to the listeners; anything else becomes a store
    /// event.
    pub fn on_message(&mut self, m: IncomingMessage) {
        if m.is_app() && !self.listeners.is_empty() {
            self.listeners.retain(|l| l.send(m.clone()).is_ok());
            return;
        }
        let from = m
            .headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case("From"))
            .map(|(_, v)| NameAddr::parse(v))
            .unwrap_or_else(|| NameAddr::parse(&m.from_uri));
        self.store.emit(Event::Message {
            account: m.account.unwrap_or(AccountId(0)),
            from: Party {
                name: from.display.clone(),
                number: from.user(),
                uri: from.uri.clone(),
            },
            content_type: m.content_type,
            body: String::from_utf8_lossy(&m.body).into_owned(),
        });
    }

    pub fn subscribe(&mut self, tx: mpsc::UnboundedSender<IncomingMessage>) {
        self.listeners.push(tx);
    }

    // ---------------------------------------------------------- accounts

    /// Writes the account list (and optionally resets registration
    /// status) to the store.
    fn publish_accounts(&self, reset: bool) {
        let prev = self.store.get::<Accounts>();
        let status: Vec<_> = self
            .cfg
            .accounts()
            .iter()
            .map(|a| {
                (
                    a,
                    self.ua.account(a.id).unwrap_or(crate::AccountStatus {
                        registered: false,
                        alternate: false,
                    }),
                )
            })
            .collect();
        let accounts: Vec<Account> = status
            .iter()
            .map(|(a, s)| {
                let h = a.host(s.alternate);
                let registration = if !a.register || h.server.is_empty() {
                    Registration::Disabled
                } else {
                    match prev.get(a.id) {
                        Some(p) if !reset || s.registered => p.registration.clone(),
                        _ => Registration::Unregistered,
                    }
                };
                Account {
                    id: a.id,
                    config_id: a.config_id.clone(),
                    label: a.label.clone(),
                    display_name: a.display_name.clone(),
                    user: a.user.clone(),
                    auth_user: a.credentials(s.alternate).0,
                    server: h.server.clone(),
                    port: h.effective_port(),
                    transport: h.transport,
                    alternate_server: a
                        .alternate
                        .as_ref()
                        .map(|h| h.server.clone())
                        .unwrap_or_default(),
                    outbound_proxy: a.outbound_proxy.clone(),
                    voicemail_number: a.voicemail_number.clone(),
                    dpma: a.dpma,
                    srtp: h.srtp != crate::SrtpMode::Off,
                    registration,
                }
            })
            .collect();
        let default_account = status
            .iter()
            .find(|(_, s)| s.registered)
            .or(status.first())
            .map(|(a, _)| a.id);
        self.store.update::<Accounts, _>(|s| {
            s.accounts = accounts;
            s.default_account = default_account;
        });
    }

    fn set_registration(&self, id: AccountId, r: Registration) {
        self.store.update::<Accounts, _>(|s| {
            if let Some(a) = s.get_mut(id) {
                a.registration = r;
            }
        });
        self.publish_accounts(false);
    }

    // -------------------------------------------------------------- keys

    /// Recomputes line keys, rapid-dial keys, and the message lamp.
    fn sync_keys(&self) {
        use opendeskphone_state::CallState as S;
        let model = self.cfg.model;
        let accounts = self.cfg.accounts();
        let calls = self.store.get::<opendeskphone_state::Calls>();
        let presence = self.store.get::<Presence>();
        let mwi = self.store.get::<Mwi>();
        let busy = |s: &S| {
            matches!(
                s,
                S::Active | S::Dialing | S::Proceeding | S::Ringback { .. } | S::Transferring
            )
        };
        let mut line_keys = Vec::new();
        for i in 0..model.lines() {
            let id = AccountId(i);
            let mut key = LineKey {
                index: i,
                ..Default::default()
            };
            if let Some(a) = accounts.iter().find(|a| a.id == id) {
                key.binding = LineKeyBinding::Account(id);
                key.label = if a.label.is_empty() {
                    a.user.clone()
                } else {
                    a.label.clone()
                };
                let mine: Vec<_> = calls.visible().filter(|c| c.account == id).collect();
                key.calls = mine.iter().map(|c| c.id).collect();
                key.lamp = if mine.iter().any(|c| c.state == S::Ringing) {
                    LampState::blinking(LampColor::Green, Blink::Fast)
                } else if mine.iter().any(|c| busy(&c.state)) {
                    LampState::solid(LampColor::Green)
                } else if mine.iter().any(|c| c.state.is_held()) {
                    LampState::blinking(LampColor::Red, Blink::Slow)
                } else {
                    LampState::OFF
                };
            }
            line_keys.push(key);
        }
        // The BLF and rapid-dial items, where stock puts them.
        let layout = keys::layout(
            model,
            accounts.len(),
            self.cfg.page_line_keys,
            &self.cfg.blf,
        );
        let lamp_of = |entry: &str| {
            presence
                .get(entry)
                .map_or(LampState::OFF, |e| e.state.lamp())
        };
        let pages = layout.pages;
        let mut rapid = Vec::new();
        for (page, slots) in layout.side.iter().take(pages as usize).enumerate() {
            for (index, slot) in slots.iter().enumerate() {
                if let keys::Slot::Item(i) = slot {
                    let b = &self.cfg.blf[*i];
                    rapid.push(RapidDialKey {
                        index: index as u8,
                        page: page as u8,
                        entry: b.id.clone(),
                        label: b.label.clone(),
                        number: b.number.clone(),
                        lamp: lamp_of(&b.id),
                    });
                }
            }
        }
        // Line keys the accounts leave free, page by page.
        let line_pages: Vec<Vec<LineKey>> = layout
            .line
            .iter()
            .take(pages as usize)
            .map(|slots| {
                let mut keys = line_keys.clone();
                for (key, slot) in keys.iter_mut().zip(slots) {
                    if let (LineKeyBinding::Unused, keys::Slot::Item(i)) = (&key.binding, slot) {
                        let b = &self.cfg.blf[*i];
                        key.binding = LineKeyBinding::Blf(b.id.clone());
                        key.label = b.label.clone();
                        key.lamp = lamp_of(&b.id);
                    }
                }
                keys
            })
            .collect();
        // The message lamp is stock's activity light: the strongest of
        // new voicemail, an alerting call, and a call in progress.  Held
        // calls count for nothing.
        let act = &self.cfg.activity;
        let active = act
            .active
            .filter(|_| calls.visible().any(|c| busy(&c.state)));
        let ringing = act
            .ringing
            .filter(|_| calls.visible().any(|c| c.state == S::Ringing));
        let message_lamp = active.or(ringing).unwrap_or(if mwi.any_waiting() {
            act.new_vm
        } else {
            LampState::OFF
        });
        self.store.update::<Keys, _>(|k| {
            if k.rapid_page >= pages.max(1) {
                k.rapid_page = 0;
            }
            k.line_keys = line_pages
                .get(k.rapid_page as usize)
                .cloned()
                .unwrap_or(line_keys);
            k.rapid_dial = rapid;
            k.rapid_pages = pages;
            k.message_lamp = message_lamp;
        });
    }

    /// Our presence document for an account's entity URI.
    fn publish_presence(&self) {
        let p = self.store.get::<Presence>();
        self.ua.publish_presence(|entity| {
            presence::build_pidf(entity, p.own_status, &p.own_status_text)
        });
    }

    /// The first header named `name`.
    fn header<'h>(headers: &'h [(String, String)], name: &str) -> Option<&'h str> {
        headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }
}
