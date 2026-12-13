//! The electronic hook switch (EHS) headset adapter on UART A.
//!
//! The adapter and the serial console use the same UART and cannot share it
//! (the adapters need 9600 8N1 or 2400 8N2).  The `access.serial_console`
//! setting decides who has it.  Off (the default), the UART is the adapter's:
//! this subsystem drives the adapter that `audio.ehs` names (Plantronics,
//! Jabra IQ, or automatic), and nothing else writes to the port.  The phone boots that way: the kernel
//! keeps its messages off the port, the init role runs no shell on it, and the
//! main role's own output goes nowhere.  On, this subsystem hands the port to
//! the console: kernel messages and the main role's log copies go to it, and
//! the init role runs its shell there
//! ([`crate::paths::Paths::serial_console`]).
//!
//! The Edge B has no adapter port: its electronic hook switch is an input of
//! the hardware layer, and its UART is the console's or nobody's by the
//! same setting.
//!
//! On a model that takes one, a Wi-Fi adapter that announces itself gets
//! the port: the network runs Wi-Fi through it until its session ends.
//! Whatever `ehs` says, detection listens for the adapter along with the
//! headset adapters, and starts again after the session, so either kind of
//! adapter can be plugged in next.  With the console on, the init role's
//! relay in front of the console's shell listens
//! ([`crate::init::console`]) and reports a hello in
//! [`crate::paths::Paths::wifi_adapter_hello`]; after the session the
//! console gets the port back.
//!
//! The protocols are in `opendeskphone_hal`.  This file is the phone's side:
//! the adapter is told when the phone rings and when call audio is on the
//! headset, and its buttons press the headset and mute keys, reject the
//! ringing call, or redial, as the stock daemon's did.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use log::{info, warn};
use opendeskphone_hal::{
    Adapter, EhsHost, EhsMode, Ended, HeadsetAction, Identity, PhoneStatus, SerialConfig, Timing,
};
use opendeskphone_state::{
    Audio, AudioPath, CallState, Calls, Command, Direction, HeadsetKind, Key, Store,
};

use super::hal::SharedHal;
use super::net::NetHandle;
use crate::diag::Output;
use crate::mainrole::Context;

/// How long the init role gets to take its console shell (or the relay in
/// front of it) off the UART after the console loses it (it looks about
/// once a second).
const CONSOLE_HANDOVER: Duration = Duration::from_millis(2500);

/// How often the console's relay is checked for a Wi-Fi adapter's hello.
const CONSOLE_HELLO_POLL: Duration = Duration::from_millis(500);

/// Who the configuration gives the UART to.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Wanted {
    /// No configuration has been applied yet: the UART is left alone.
    #[default]
    Undecided,
    Console,
    /// The EHS adapter, with the protocol to run.
    Ehs(EhsMode),
}

#[derive(Default)]
struct Shared {
    wanted: Mutex<Wanted>,
    changed: Condvar,
    adapter: Mutex<Option<Adapter>>,
    /// The serial console has the UART right now.
    console: AtomicBool,
    /// A Wi-Fi adapter has the UART right now.
    wifi: AtomicBool,
}

/// Handle for configuration changes.
#[derive(Clone)]
pub struct Ehs {
    shared: Arc<Shared>,
}

/// What the configuration asks for.
fn wanted(config: &opendeskphone_config::Config) -> Wanted {
    if config.serial_console().value {
        Wanted::Console
    } else {
        use opendeskphone_config::pb::Ehs;
        Wanted::Ehs(
            match config
                .effective()
                .audio
                .ehs
                .as_ref()
                .and_then(|e| e.as_known())
            {
                Some(Ehs::EHS_PLANTRONICS) => EhsMode::Plantronics,
                Some(Ehs::EHS_JABRA_IQ) => EhsMode::Jabra,
                _ => EhsMode::Auto,
            },
        )
    }
}

impl Ehs {
    pub fn apply_config(&self, config: &opendeskphone_config::Config) {
        self.set(wanted(config));
    }

    /// Without a configuration nothing says an adapter is there, and the
    /// serial console is a way in: it gets the UART.
    pub fn no_config(&self) {
        self.set(Wanted::Console);
    }

    fn set(&self, wanted: Wanted) {
        let mut current = self.shared.wanted.lock().unwrap();
        if *current != wanted {
            info!(
                "ehs: {}",
                match wanted {
                    Wanted::Ehs(mode) => format!("the adapter has the UART; mode {mode:?}"),
                    _ => "off; the serial console has the UART (access.serial_console is on)"
                        .to_string(),
                }
            );
            *current = wanted;
            self.shared.changed.notify_all();
        }
    }
}

struct Host {
    store: Store,
    shared: Arc<Shared>,
    mode: EhsMode,
    wifi: bool,
}

impl EhsHost for Host {
    fn status(&mut self) -> PhoneStatus {
        // The ringer also sounds with no call (a ringtone tried in the
        // settings, the volume keys); that is nothing for the headset.
        let alerting = self
            .store
            .read::<Calls, _>(|c| c.ringing().next().is_some());
        self.store.read::<Audio, _>(|a| PhoneStatus {
            headset_active: a.path == AudioPath::Headset,
            muted: a.muted,
            ringing: a.ringing && alerting,
            bluetooth_headset: a.headset_kind == HeadsetKind::Bluetooth,
        })
    }

    fn action(&mut self, action: HeadsetAction) {
        info!("ehs: headset button: {action:?}");
        let press = |key: Key| {
            self.store.post(Command::InjectKey { key, down: true });
            self.store.post(Command::InjectKey { key, down: false });
        };
        match action {
            HeadsetAction::ToggleHeadset => press(Key::Headset),
            HeadsetAction::ToggleMute => press(Key::Mute),
            HeadsetAction::Redial => {
                self.store.post(Command::Redial);
            }
            HeadsetAction::RejectCall => {
                let ringing = self.store.read::<Calls, _>(|c| {
                    c.calls
                        .iter()
                        .find(|c| {
                            c.state == CallState::Ringing && c.direction == Direction::Incoming
                        })
                        .map(|c| c.id)
                });
                if let Some(call) = ringing {
                    self.store.post(Command::Reject { call, busy: false });
                }
            }
        }
    }

    fn adapter(&mut self, adapter: Option<Adapter>) {
        *self.shared.adapter.lock().unwrap() = adapter;
        self.store
            .update::<Audio, _>(|a| match (adapter, a.headset_kind) {
                (Some(_), HeadsetKind::Wired) => a.headset_kind = HeadsetKind::Ehs,
                (None, HeadsetKind::Ehs) => a.headset_kind = HeadsetKind::Wired,
                _ => {}
            });
        if adapter.is_none() {
            info!("ehs: adapter lost");
        }
    }

    fn stop(&mut self) -> bool {
        *self.shared.wanted.lock().unwrap() != Wanted::Ehs(self.mode)
    }

    fn wifi_adapter(&self) -> bool {
        self.wifi
    }
}

/// UART A is a Wi-Fi adapter's until its session ends or the configuration
/// no longer asks for `wanted_now`.
fn wifi_session(net: &NetHandle, shared: &Arc<Shared>, wanted_now: Wanted) {
    shared.wifi.store(true, Ordering::Relaxed);
    let ended = shared.clone();
    net.wifi_adapter_heard_blocking(move || {
        let _wanted = ended.wanted.lock().unwrap();
        ended.wifi.store(false, Ordering::Relaxed);
        ended.changed.notify_all();
    });
    let mut wanted = shared.wanted.lock().unwrap();
    while shared.wifi.load(Ordering::Relaxed) && *wanted == wanted_now {
        wanted = shared.changed.wait(wanted).unwrap();
    }
    drop(wanted);
    if shared.wifi.swap(false, Ordering::Relaxed) {
        net.wifi_adapter_release_blocking();
    } else if wanted_now == Wanted::Console {
        info!("ehs: the Wi-Fi adapter's session ended; the serial console gets the UART back");
    } else {
        info!("ehs: the Wi-Fi adapter's session ended; looking for an adapter again");
    }
}

fn identity(ctx: &Context) -> Identity {
    let mut firmware = [0u8; 3];
    for (slot, part) in firmware.iter_mut().zip(crate::VERSION.split('.')) {
        *slot = part.parse().unwrap_or(0);
    }
    Identity {
        model_code: opendeskphone_hal::jabra::model_code(ctx.model.name()),
        firmware,
    }
}

/// Give the UART to the console: kernel messages and this process's log
/// copies go to it, and the init role, seeing the file, runs its shell
/// there.
fn give_console(ctx: &Context, shared: &Shared) {
    // A hello from before is no sign that the adapter is still there: the
    // relay writes the file again while the adapter announces itself.
    let _ = std::fs::remove_file(ctx.paths.wifi_adapter_hello());
    if let Err(e) = std::fs::write(ctx.paths.serial_console(), b"main\n") {
        warn!("ehs: cannot hand the UART to the console: {e}");
    }
    if !ctx.sim {
        crate::sys::serial_console_output(true);
        crate::sys::stdio_to_console(true);
    }
    shared.console.store(true, Ordering::Relaxed);
}

/// Take the UART for the adapter.  Returns whether the console had it (the
/// init role then needs a moment to take its shell away).
fn take_uart(ctx: &Context, shared: &Shared) -> bool {
    // The file may also be the init role's, from after a main role failed.
    let had = shared.console.swap(false, Ordering::Relaxed) | ctx.paths.serial_console().exists();
    if !ctx.sim {
        crate::sys::stdio_to_console(false);
        crate::sys::serial_console_output(false);
    }
    let _ = std::fs::remove_file(ctx.paths.serial_console());
    had
}

fn worker(ctx: Context, hal: SharedHal, net: NetHandle, shared: Arc<Shared>) {
    let mut ehs = {
        let mut hal = hal.lock().unwrap();
        std::mem::replace(&mut hal.ehs, Box::new(opendeskphone_hal::Null("ehs")))
    };
    let identity = identity(&ctx);
    let model = crate::mainrole::state_model(ctx.model);
    let wifi = model.wifi_adapter();
    // The UART is ours: nothing else may be written to it.
    let mut ours = false;
    loop {
        // Wait until EHS is wanted, or a Wi-Fi adapter announces itself to
        // the console (`None`); meanwhile the console may be wanted.
        let mode = {
            let mut wanted = shared.wanted.lock().unwrap();
            loop {
                match *wanted {
                    Wanted::Ehs(mode) => break Some(mode),
                    Wanted::Console if !shared.console.load(Ordering::Relaxed) => {
                        give_console(&ctx, &shared);
                        ours = false;
                    }
                    Wanted::Console if wifi && ctx.paths.wifi_adapter_hello().exists() => {
                        break None;
                    }
                    _ => {}
                }
                wanted = if wifi && *wanted == Wanted::Console {
                    shared
                        .changed
                        .wait_timeout(wanted, CONSOLE_HELLO_POLL)
                        .unwrap()
                        .0
                } else {
                    shared.changed.wait(wanted).unwrap()
                };
            }
        };
        let Some(mode) = mode else {
            info!(
                "ehs: a Wi-Fi adapter announced itself to the serial console; the adapter gets the UART"
            );
            if take_uart(&ctx, &shared) && !ctx.sim {
                std::thread::sleep(CONSOLE_HANDOVER);
            }
            ours = true;
            wifi_session(&net, &shared, Wanted::Console);
            continue;
        };
        if !ours {
            if take_uart(&ctx, &shared) && !ctx.sim {
                std::thread::sleep(CONSOLE_HANDOVER);
            }
            ours = true;
        }
        if !model.serial_ehs() {
            let mut wanted = shared.wanted.lock().unwrap();
            while *wanted == Wanted::Ehs(mode) {
                wanted = shared.changed.wait(wanted).unwrap();
            }
            continue;
        }
        let mut host = Host {
            store: ctx.store.clone(),
            shared: shared.clone(),
            mode,
            wifi,
        };
        match ehs.open(SerialConfig::PLANTRONICS) {
            Ok(mut port) => {
                info!("ehs: looking for an adapter ({mode:?})");
                let ended = opendeskphone_hal::run(
                    port.as_mut(),
                    mode,
                    identity,
                    &Timing::STOCK,
                    &mut host,
                );
                host.adapter(None);
                drop(port);
                match ended {
                    Ok(Ended::WifiAdapter) => {
                        wifi_session(&net, &shared, Wanted::Ehs(mode));
                        continue;
                    }
                    Ok(Ended::Stopped) => {}
                    Err(e) => warn!("ehs: {e}"),
                }
            }
            Err(e) => warn!("ehs: cannot open the UART: {e}"),
        }
        // Dropping the port restored its line settings.  The top of the
        // loop gives the UART to the console if that is wanted now.
        if !EhsHost::stop(&mut host) {
            // Same mode: the run ended on an error; do not spin.
            std::thread::sleep(Duration::from_secs(5));
        }
    }
}

/// Start the subsystem.  It leaves the UART as it is until a configuration
/// is applied.
pub fn start(ctx: &Context, hal: Option<SharedHal>, net: NetHandle) -> Ehs {
    let shared = Arc::new(Shared::default());
    match hal {
        Some(hal) => {
            let (ctx2, shared2) = (ctx.clone(), shared.clone());
            if let Err(e) = std::thread::Builder::new()
                .name("ehs".into())
                .spawn(move || worker(ctx2, hal, net, shared2))
            {
                warn!("ehs: cannot start: {e}");
            }
        }
        None => warn!("ehs: no hardware layer; not started"),
    }
    let status = shared.clone();
    ctx.diag.register(move |_: EhsCommand, out: Output| {
        let status = status.clone();
        async move {
            let wanted = *status.wanted.lock().unwrap();
            let adapter = *status.adapter.lock().unwrap();
            let text = match wanted {
                Wanted::Undecided => "waiting for the configuration\n".to_string(),
                Wanted::Console if status.wifi.load(Ordering::Relaxed) => {
                    "off: serial_console is on\nuart: the Wi-Fi adapter's until its session ends\n"
                        .to_string()
                }
                Wanted::Console => {
                    "off: the serial console has UART A (access.serial_console is on)\n".to_string()
                }
                Wanted::Ehs(mode) if status.wifi.load(Ordering::Relaxed) => {
                    format!("mode: {mode:?}\nuart: the Wi-Fi adapter's\n")
                }
                Wanted::Ehs(mode) => format!(
                    "mode: {mode:?}\nuart: {}\nadapter: {}\n",
                    if status.console.load(Ordering::Relaxed) {
                        "still the console's"
                    } else {
                        "claimed"
                    },
                    match adapter {
                        Some(a) => format!("{a:?}"),
                        None => "none detected".to_string(),
                    }
                ),
            };
            out.out(&text).await;
            0
        }
    });
    Ehs { shared }
}

/// Show the state of the EHS headset adapter
#[derive(Debug, clap::Parser)]
#[command(name = "ehs")]
pub struct EhsCommand {}
