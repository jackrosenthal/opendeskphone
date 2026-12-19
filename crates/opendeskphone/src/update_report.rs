//! `dphone update install` shows in the main role as a web upload does: in
//! the update status (the web interface's Firmware page and the phone's
//! screen) and in the log.
//!
//! The install still runs in the calling process ([`crate::update_cli`]),
//! so that the install works without a main role.  The install sends the
//! `Update` state the updater writes, and its log records, over the
//! diagnostics socket to the main role, which takes them into its store and
//! log.  Without a main role, or with one that stops reading, the install
//! goes on unreported.  A report that ends before the install did (e.g.,
//! the SSH session ended) marks the update failed.

use std::io::Write;
use std::net::Shutdown;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use clap::{CommandFactory, Parser};
use log::{Level, LevelFilter, Log, Metadata, Record, info, warn};
use opendeskphone_state::{CallbackGuard, Store, Topic, Update, UpdatePhase};
use serde::{Deserialize, Serialize};

use crate::diag::{FRAME_EXIT, FRAME_INPUT, Input, Output, Registry, encode_request, read_frame};

/// One frame of a report.
#[derive(Debug, Serialize, Deserialize)]
pub enum Report {
    Update {
        phase: UpdatePhase,
        incoming_version: String,
        incoming_is_stock: bool,
    },
    Log {
        level: String,
        target: String,
        message: String,
    },
}

/// Report an install that runs in another process ('dphone update install'
/// opens this itself)
#[derive(Debug, Parser)]
#[command(name = "update-report")]
pub struct UpdateReportCommand {
    /// Where the image comes from
    #[arg(allow_hyphen_values = true)]
    source: String,
}

/// How long the main role may keep the install waiting.
const WAIT: Duration = Duration::from_secs(2);

/// One install's report, sent from the process that installs.
pub struct Reporter(Mutex<Option<UnixStream>>);

impl Reporter {
    /// Starts the report of an install from `source` to the main role at
    /// `socket`.
    pub fn open(socket: &Path, source: &str) -> Reporter {
        let stream = UnixStream::connect(socket).ok().and_then(|mut s| {
            s.set_write_timeout(Some(WAIT)).ok()?;
            let name = UpdateReportCommand::command().get_name().to_string();
            s.write_all(&encode_request(&[name, source.to_string()]))
                .ok()?;
            Some(s)
        });
        Reporter(Mutex::new(stream))
    }

    pub fn send(&self, report: &Report) {
        let Ok(mut stream) = self.0.lock() else {
            return;
        };
        let Some(s) = stream.as_mut() else {
            return;
        };
        let sent = serde_json::to_vec(report)
            .is_ok_and(|data| crate::diag::write_frame(s, FRAME_INPUT, &data).is_ok());
        if !sent {
            *stream = None;
        }
    }

    /// Ends the report once the main role has taken all of it, or after a
    /// moment.
    pub fn finish(&self) {
        let Some(mut s) = self.0.lock().ok().and_then(|mut s| s.take()) else {
            return;
        };
        if s.shutdown(Shutdown::Write).is_err() || s.set_read_timeout(Some(WAIT)).is_err() {
            return;
        }
        while let Ok(Some((kind, _))) = read_frame(&mut s) {
            if kind == FRAME_EXIT {
                break;
            }
        }
    }

    /// Sends every change of `store`'s `Update` state, for as long as the
    /// guard lives.
    pub fn mirror(self: &Arc<Self>, store: &Store) -> CallbackGuard {
        let (reporter, state) = (self.clone(), store.clone());
        store.on_change(Topic::Update, move |_| {
            let u = state.get::<Update>();
            reporter.send(&Report::Update {
                phase: u.phase.clone(),
                incoming_version: u.incoming_version.clone(),
                incoming_is_stock: u.incoming_is_stock,
            });
        })
    }

    /// Sends this process's log records, `info` and above.
    pub fn forward_log(self: &Arc<Self>) {
        if log::set_boxed_logger(Box::new(Forward(self.clone()))).is_ok() {
            log::set_max_level(LevelFilter::Info);
        }
    }
}

struct Forward(Arc<Reporter>);

impl Log for Forward {
    fn enabled(&self, metadata: &Metadata) -> bool {
        metadata.level() <= log::max_level()
    }

    fn log(&self, record: &Record) {
        if self.enabled(record.metadata()) {
            self.0.send(&Report::Log {
                level: record.level().to_string(),
                target: record.target().to_string(),
                message: record.args().to_string(),
            });
        }
    }

    fn flush(&self) {}
}

/// Answers [`UpdateReportCommand`] into `store` and this process's log.
pub fn register(registry: &Registry, store: &Store) {
    let store = store.clone();
    let one = Arc::new(tokio::sync::Mutex::new(()));
    registry.register_reading(
        move |args: UpdateReportCommand, _out: Output, input: Input| {
            let (store, one) = (store.clone(), one.clone());
            async move {
                // The status stays with an update under way, and that
                // update's lock refuses this install.
                let Ok(_one) = one.try_lock() else {
                    return 1;
                };
                if !matches!(
                    store.get::<Update>().phase,
                    UpdatePhase::Idle | UpdatePhase::Complete | UpdatePhase::Failed(_)
                ) {
                    return 1;
                }
                take(&store, &args.source, input).await;
                0
            }
        },
    );
}

async fn take(store: &Store, source: &str, mut input: Input) {
    info!("update: dphone update install from {source}");
    let mut ended = false;
    while let Some(frame) = input.next().await {
        match serde_json::from_slice(&frame) {
            Ok(Report::Update {
                phase,
                incoming_version,
                incoming_is_stock,
            }) => {
                ended = matches!(phase, UpdatePhase::Complete | UpdatePhase::Failed(_));
                store.update::<Update, _>(|u| {
                    u.phase = phase;
                    u.incoming_version = incoming_version;
                    u.incoming_is_stock = incoming_is_stock;
                });
            }
            Ok(Report::Log {
                level,
                target,
                message,
            }) => {
                let level = level.parse().unwrap_or(Level::Info);
                log::log!(target: &target, level, "{message}");
            }
            Err(e) => warn!("update: a report from dphone update install: {e}"),
        }
    }
    if !ended {
        let why = "dphone update install stopped before the install ended";
        warn!("update: {why}");
        store.update::<Update, _>(|u| u.phase = UpdatePhase::Failed(why.into()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use opendeskphone_state::Model;

    /// Serves the main role's side of reports into `store` at a socket in
    /// `dir`, and returns the socket.
    fn main_role(dir: &Path, store: &Store) -> std::path::PathBuf {
        let socket = dir.join("diag.sock");
        let registry = Registry::new();
        register(&registry, store);
        tokio::spawn(crate::diag::server::serve(
            crate::diag::server::bind(&socket).unwrap(),
            registry,
        ));
        socket
    }

    fn update(phase: UpdatePhase) -> Report {
        Report::Update {
            phase,
            incoming_version: "4.1.0".into(),
            incoming_is_stock: false,
        }
    }

    /// Runs `reports` from another thread, as `dphone update install` does,
    /// and waits for the main role to take them.
    async fn report(socket: &Path, reports: Vec<Report>) {
        let socket = socket.to_path_buf();
        tokio::task::spawn_blocking(move || {
            let reporter = Reporter::open(&socket, "-");
            for r in &reports {
                reporter.send(r);
            }
            reporter.finish();
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn an_install_from_the_command_line_shows_in_the_main_role() {
        crate::logging::init_ring(LevelFilter::Info, false);
        let dir = tempfile::tempdir().unwrap();
        let store = Store::new(Model::D60);
        let socket = main_role(dir.path(), &store);
        let message = "firmware update: D60 4.1.0, reported";

        report(
            &socket,
            vec![
                update(UpdatePhase::Erasing { percent: 10 }),
                Report::Log {
                    level: "INFO".into(),
                    target: "opendeskphone_update::install".into(),
                    message: message.into(),
                },
                update(UpdatePhase::Complete),
            ],
        )
        .await;
        let u = store.get::<Update>();
        assert_eq!(
            (&u.phase, u.incoming_version.as_str()),
            (&UpdatePhase::Complete, "4.1.0")
        );
        assert!(
            crate::logging::recent(0, usize::MAX)
                .iter()
                .any(|e| e.target == "opendeskphone_update::install" && e.message == message)
        );

        // The command ended before the install did.
        report(
            &socket,
            vec![update(UpdatePhase::WritingRootfs { percent: 40 })],
        )
        .await;
        assert!(matches!(
            store.get::<Update>().phase,
            UpdatePhase::Failed(_)
        ));
    }

    #[tokio::test]
    async fn an_update_under_way_keeps_the_status() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::new(Model::D60);
        let socket = main_role(dir.path(), &store);
        let web = UpdatePhase::Receiving { percent: 5 };
        store.update::<Update, _>(|u| u.phase = web.clone());

        report(&socket, vec![update(UpdatePhase::Failed("locked".into()))]).await;
        assert_eq!(store.get::<Update>().phase, web);
    }
}
