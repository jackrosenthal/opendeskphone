//! The T57W, which has a dial pad and Hold, Transfer, Redial, and Messages
//! keys, but no arrow, OK, X, line, soft, or Home keys: with these keys and
//! a finger alone, calls are placed, answered, declined, joined, and
//! transferred, and every kind of screen can be left.

use opendeskphone_hal::Hal;
use opendeskphone_state::*;
use opendeskphone_ui::appview::{AppView, InputMode, Rect, WidgetKind};
use opendeskphone_ui::osk::Cap;
use opendeskphone_ui::skin::Theme;
use opendeskphone_ui::{AppEvent, Hit, Ui, UiConfig};

const MONO: u64 = 5_000_000;
const HOME: Hit = Hit::Home;
const BACK: Hit = Hit::Key(Key::Cancel);

struct Rig {
    store: Store,
    ui: Ui,
    sim: opendeskphone_hal::sim::SimHandle,
    calls: CommandReceiver,
}

impl Rig {
    fn new() -> Rig {
        let model = Model::T57W;
        let mut hal = Hal::sim(model);
        let sim = hal.sim.clone().unwrap();
        let store = Store::new(model);
        store.update::<System, _>(|s| s.phase = Phase::Running);
        store.update::<Accounts, _>(|a| {
            let mut acct = Account::new(AccountId(0));
            acct.label = "100".into();
            a.accounts.push(acct);
            a.default_account = Some(AccountId(0));
        });
        store.update::<Keys, _>(|k| {
            k.line_keys = (0..model.lines())
                .map(|index| LineKey {
                    index,
                    binding: match index {
                        0 => LineKeyBinding::Account(AccountId(0)),
                        _ => LineKeyBinding::Unused,
                    },
                    label: String::new(),
                    lamp: LampState::OFF,
                    calls: vec![],
                })
                .collect();
        });
        let calls = store.handle(Domain::Calls);
        let mut ui = Ui::from_hal(&mut hal, store.clone(), UiConfig::for_model(model));
        ui.set_fixed_time(Some((MONO, 1_794_607_087)));
        ui.pump();
        Rig {
            store,
            ui,
            sim,
            calls,
        }
    }
    /// Touches the region of `hit`, where every region of the picture is
    /// large enough to touch.
    fn tap(&mut self, hit: Hit) {
        let least = Theme::for_model(Model::T57W).touch_min;
        for (r, h) in self.ui.canvas().hits() {
            assert!(r.w >= least && r.h >= least, "{h:?} is {r:?}");
        }
        let r = self.ui.canvas().hit_rect(hit);
        let r = r.unwrap_or_else(|| panic!("no {hit:?} on {}", self.ui.screen_name()));
        self.sim
            .touch_tap((r.x + r.w / 2) as u16, (r.y + r.h / 2) as u16);
        self.ui.pump();
    }
    fn key(&mut self, key: Key) {
        self.sim.tap(key);
        self.ui.pump();
    }
    fn sent(&self) -> Vec<Command> {
        let mut v = Vec::new();
        while let Some(env) = self.calls.try_recv() {
            v.push(env.command.clone());
            env.done();
        }
        v
    }
    fn call(&mut self, state: CallState, number: &str) -> CallId {
        let id = self.store.next_call_id();
        self.store.update::<Calls, _>(|c| {
            let party = Party {
                number: number.into(),
                ..Default::default()
            };
            let mut call = Call::new(id, AccountId(0), Direction::Incoming, party);
            call.state = state;
            c.calls.push(call);
            c.focused = Some(id);
        });
        self.ui.pump();
        id
    }
}

/// The softkey actions of the call screen and the dialer.
fn soft(id: u32) -> Hit {
    Hit::Soft(id)
}
const HELD: CallState = CallState::Held {
    local: true,
    remote: false,
};

#[test]
fn a_line_is_touched_and_a_number_called() {
    let mut r = Rig::new();
    r.tap(Hit::Key(Key::Line(1)));
    assert_eq!(r.ui.screen_name(), "dialer");
    for d in [2, 0, 1] {
        r.key(Key::Digit(d));
    }
    r.sent();
    r.tap(soft(1));
    let sent = r.sent();
    assert!(
        matches!(&sent[..], [Command::Dial { target, .. }] if target == "201"),
        "{sent:?}"
    );
}

#[test]
fn a_ringing_call_is_answered_or_declined() {
    let mut r = Rig::new();
    let call = r.call(CallState::Ringing, "201");
    r.tap(soft(1));
    r.tap(soft(3));
    let sent = r.sent();
    assert!(
        matches!(&sent[..], [
            Command::Answer { call: a, .. },
            Command::Reject { call: b, busy: true },
        ] if *a == call && *b == call),
        "{sent:?}"
    );
}

#[test]
fn calls_are_held_joined_and_transferred() {
    let mut r = Rig::new();
    let first = r.call(CallState::Active, "201");
    r.key(Key::Hold);
    assert!(matches!(&r.sent()[..], [Command::Hold { call }] if *call == first));
    // A blind transfer, with the Transfer key.
    r.key(Key::Transfer);
    assert_eq!(r.ui.screen_name(), "dialer");
    r.key(Key::Digit(5));
    r.tap(soft(1));
    let sent = r.sent();
    assert!(
        matches!(&sent[..], [Command::TransferBlind { call, target }] if *call == first && target == "5"),
        "{sent:?}"
    );
    r.store
        .update::<Calls, _>(|c| c.get_mut(first).unwrap().state = HELD);
    let second = r.call(CallState::Active, "202");
    r.tap(soft(12));
    r.tap(soft(8));
    let sent = r.sent();
    assert!(
        matches!(&sent[..], [
            Command::Conference { .. },
            Command::TransferAttended { call, consult },
        ] if *call == first && *consult == second),
        "{sent:?}"
    );
}

/// The arrow keys choose among more than two calls on other models.
#[test]
fn a_call_is_chosen_by_its_card() {
    let mut r = Rig::new();
    let first = r.call(HELD, "201");
    let waiting = r.call(CallState::Ringing, "202");
    let active = r.call(CallState::Active, "203");
    let card = |id: CallId| Hit::Custom(0x0100_0000 | id.0);
    r.tap(card(active));
    r.sent();
    r.tap(soft(10));
    r.tap(card(waiting));
    r.tap(soft(1));
    r.tap(card(first));
    let sent = r.sent();
    assert!(
        matches!(&sent[..], [
            Command::Hangup { call: a },
            Command::Answer { call: b, .. },
            Command::Resume { call: c },
        ] if *a == active && *b == waiting && *c == first),
        "{sent:?}"
    );
}

#[test]
fn every_kind_of_screen_can_be_left() {
    let mut r = Rig::new();
    for screen in [
        "menu", "call_log", "settings", "network", "about", "forward",
    ] {
        for way in [BACK, HOME] {
            r.store.send(Command::ShowScreen {
                name: screen.into(),
            });
            r.ui.pump();
            assert_eq!(r.ui.screen_name(), screen);
            r.tap(way);
            assert_ne!(r.ui.screen_name(), screen, "{way:?}");
        }
        r.store.send(Command::ShowScreen {
            name: "idle".into(),
        });
        r.ui.pump();
    }
    // An app is asked to close, or left open behind the idle screen.
    let (view, events) = AppView::new("demo", Model::T57W);
    r.ui.handle().open_app(view);
    r.ui.pump();
    assert_eq!(events.try_recv(), Some(AppEvent::Foreground));
    r.tap(BACK);
    assert_eq!(events.try_recv(), Some(AppEvent::CloseRequested));
    r.tap(HOME);
    assert_eq!(r.ui.screen_name(), "idle");
}

#[test]
fn an_app_gets_text_from_the_screen() {
    let mut r = Rig::new();
    let (view, _events) = AppView::new("demo", Model::T57W);
    let m = view.metrics();
    let input = view.create(
        WidgetKind::Input,
        None,
        Rect::new(0, m.title_height as i16, m.width, m.row_height),
    );
    view.input_set_mode(input, InputMode::Text);
    view.focus(Some(input));
    r.ui.handle().open_app(view.clone());
    r.ui.pump();
    for ch in ['h', 'i'] {
        r.tap(Cap::Char(ch).hit());
    }
    assert_eq!(view.text(input).as_deref(), Some("hi"));
}
