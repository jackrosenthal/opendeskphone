//! The terminal interface: the scan, the devices found, and their
//! installations.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use crossterm::event::{Event, EventStream, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use futures::StreamExt;
use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style, Stylize};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Cell, Clear, Gauge, Paragraph, Row, Table, TableState, Wrap};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
use unicode_truncate::UnicodeTruncateStr;

use crate::discovery::{self, ScanEvent};
use crate::engine::{Engine, Outcome};
use crate::family::{
    CredentialCheck, Device, Firmware, Login, PasswordRefused, Progress, Step, Target,
};
use crate::model::Model;
use crate::release::{Images, Source};

enum Msg {
    Images(Result<Arc<Images>, String>),
    Probed {
        scan: u64,
        done: usize,
        total: usize,
    },
    Found(Device),
    ScanDone(u64),
    AddressParsed(Result<Target, String>),
    Checked {
        row: usize,
        login: Login,
        check: CredentialCheck,
    },
    Step {
        row: usize,
        step: Step,
    },
    /// The installation logged in and learned what the scan could not,
    /// e.g., the model.
    Identified {
        row: usize,
        device: Device,
    },
    Finished {
        row: usize,
        result: Result<Outcome, String>,
        /// The device refused the login.
        refused: bool,
    },
}

#[derive(Clone)]
enum LoginState {
    Checking,
    Default,
    Password(String),
    Needed,
    Unknown(String),
    /// The installation logs in; see [`CredentialCheck::Unchecked`].
    Unchecked,
    /// The device cannot be installed on; see [`Device::blocked`].
    None,
}

enum InstallState {
    Idle,
    /// For a password, or for the login check to finish.
    Waiting,
    Running(Step),
    Done(Outcome),
    Failed(String),
}

struct DeviceRow {
    device: Device,
    selected: bool,
    login: LoginState,
    install: InstallState,
    /// Install once the login is settled.
    queued: bool,
    cancel: Option<CancellationToken>,
}

enum Mode {
    Normal,
    Password {
        row: usize,
        input: String,
        error: Option<String>,
    },
    Address(String),
    Confirm(Vec<usize>),
    Details(usize),
    Quit,
    Summary(Vec<usize>),
}

struct App {
    engine: Arc<Engine>,
    tx: mpsc::UnboundedSender<Msg>,
    log: PathBuf,
    /// `None` while the release is fetched.
    images: Option<Result<Arc<Images>, String>>,
    rows: Vec<DeviceRow>,
    table: TableState,
    mode: Mode,
    /// Rows that wait for a password prompt.
    prompts: VecDeque<(usize, Option<String>)>,
    scans: HashMap<u64, (usize, usize)>,
    next_scan: u64,
    scan_cancel: CancellationToken,
    /// Where the scan looked, one line per subnet.
    scanned: Vec<String>,
    /// Addresses added in the TUI, probed again by each rescan.
    manual: Vec<Target>,
    /// Rows of the installation the user started last, and those of them
    /// still running.
    batch: Vec<usize>,
    running: HashSet<usize>,
    message: Option<String>,
    quit: bool,
}

pub async fn run(engine: Engine, log: PathBuf) -> anyhow::Result<()> {
    let engine = Arc::new(engine);
    let (tx, mut rx) = mpsc::unbounded_channel();
    let mut app = App {
        engine,
        tx,
        log,
        images: None,
        rows: Vec::new(),
        table: TableState::default(),
        mode: Mode::Normal,
        prompts: VecDeque::new(),
        scans: HashMap::new(),
        next_scan: 0,
        scan_cancel: CancellationToken::new(),
        scanned: Vec::new(),
        manual: Vec::new(),
        batch: Vec::new(),
        running: HashSet::new(),
        message: None,
        quit: false,
    };
    app.load_images();
    app.rescan();

    let mut terminal = ratatui::init();
    let mut events = EventStream::new();
    let mut tick = tokio::time::interval(Duration::from_millis(250));
    let result: anyhow::Result<()> = loop {
        if let Err(e) = terminal.draw(|f| app.draw(f)) {
            break Err(e.into());
        }
        tokio::select! {
            e = events.next() => match e {
                Some(Ok(Event::Key(k))) if k.kind == KeyEventKind::Press => app.key(k),
                Some(Ok(_)) => {}
                Some(Err(e)) => break Err(e.into()),
                None => break Ok(()),
            },
            Some(m) = rx.recv() => {
                app.message(m);
                while let Ok(m) = rx.try_recv() {
                    app.message(m);
                }
            }
            _ = tick.tick() => {}
        }
        if app.quit {
            break Ok(());
        }
    };
    ratatui::restore();
    app.scan_cancel.cancel();
    for r in &app.rows {
        if let Some(c) = &r.cancel {
            c.cancel();
        }
    }
    app.print_results();
    result
}

impl App {
    fn load_images(&mut self) {
        let engine = self.engine.clone();
        let tx = self.tx.clone();
        tokio::spawn(async move {
            let r = engine.images().await.map_err(|e| format!("{e:#}"));
            let _ = tx.send(Msg::Images(r));
        });
    }

    fn images_text(&self) -> Option<String> {
        match self.images.as_ref()?.as_ref().ok()?.source {
            Source::Release(ref r) => Some(format!("Release {}", r.tag)),
            Source::Files(ref f) => {
                let mut models: Vec<_> = f.keys().copied().collect();
                models.sort_unstable();
                Some(format!("Firmware files for the {}", models.join(", ")))
            }
        }
    }

    fn scanning(&self) -> Option<(usize, usize)> {
        if self.scans.is_empty() {
            return None;
        }
        Some(
            self.scans
                .values()
                .fold((0, 0), |(d, t), (d2, t2)| (d + d2, t + t2)),
        )
    }

    fn rescan(&mut self) {
        if !self.scans.is_empty() {
            return;
        }
        let (mut targets, notes) = match self.engine.targets() {
            Ok(t) => t,
            Err(e) => {
                self.message = Some(format!("{e:#}"));
                return;
            }
        };
        for t in &self.manual {
            if !targets.contains(t) {
                targets.push(t.clone());
            }
        }
        self.scanned = notes;
        self.scan_cancel = CancellationToken::new();
        self.scan(targets);
    }

    fn scan(&mut self, targets: Vec<Target>) {
        let id = self.next_scan;
        self.next_scan += 1;
        self.scans.insert(id, (0, targets.len()));
        let engine = self.engine.clone();
        let tx = self.tx.clone();
        let cancel = self.scan_cancel.clone();
        tokio::spawn(async move {
            engine
                .scan(targets, &cancel, &|e| {
                    let _ = tx.send(match e {
                        ScanEvent::Probed { done, total } => Msg::Probed {
                            scan: id,
                            done,
                            total,
                        },
                        ScanEvent::Found(d) => Msg::Found(d),
                    });
                })
                .await;
            let _ = tx.send(Msg::ScanDone(id));
        });
    }

    fn check(&mut self, row: usize, login: Login) {
        self.rows[row].login = LoginState::Checking;
        let engine = self.engine.clone();
        let tx = self.tx.clone();
        let device = self.rows[row].device.clone();
        tokio::spawn(async move {
            let check = engine.check(&device, &login).await;
            let _ = tx.send(Msg::Checked { row, login, check });
        });
    }

    fn message(&mut self, m: Msg) {
        match m {
            Msg::Images(r) => {
                if let Err(e) = &r {
                    self.message = Some(e.clone());
                }
                self.images = Some(r);
            }
            Msg::Probed { scan, done, total } => {
                self.scans.insert(scan, (done, total));
            }
            Msg::ScanDone(scan) => {
                self.scans.remove(&scan);
            }
            Msg::Found(device) => self.found(device),
            Msg::AddressParsed(Ok(t)) => {
                if !self.manual.contains(&t) {
                    self.manual.push(t.clone());
                }
                self.scan(vec![t]);
            }
            Msg::AddressParsed(Err(e)) => self.message = Some(e),
            Msg::Checked { row, login, check } => self.checked(row, login, check),
            Msg::Step { row, step } => {
                if matches!(self.rows[row].install, InstallState::Running(_)) {
                    self.rows[row].install = InstallState::Running(step);
                }
            }
            Msg::Identified { row, device } => self.rows[row].device = device,
            Msg::Finished {
                row,
                result,
                refused,
            } => {
                let r = &mut self.rows[row];
                r.cancel = None;
                if refused {
                    r.login = LoginState::Needed;
                    r.queued = true;
                    r.install = InstallState::Waiting;
                    let why = Some("The device refused the password.".into());
                    self.prompts.push_front((row, why));
                    self.next_prompt();
                    return;
                }
                r.install = match result {
                    Ok(o) => {
                        if let Outcome::Installed(v) = &o {
                            r.device.version = Some(v.clone());
                            r.device.firmware = Firmware::OpenDeskPhone;
                        }
                        InstallState::Done(o)
                    }
                    Err(e) => InstallState::Failed(e),
                };
                self.running.remove(&row);
                self.batch_progress();
            }
        }
    }

    fn found(&mut self, device: Device) {
        // A device keeps its row when it answers at another endpoint.
        if let Some(i) = self
            .rows
            .iter()
            .position(|r| address(&r.device) == address(&device))
        {
            // A rescan: keep the row's login and installation.
            let r = &mut self.rows[i];
            if !matches!(r.install, InstallState::Running(_)) {
                // Another family logs in another way.
                let recheck = device.blocked.is_none()
                    && (r.device.blocked.is_some() || r.device.family != device.family);
                r.device = device.found_again(&r.device);
                if recheck {
                    self.check(i, Login::Default);
                }
            }
            return;
        }
        let blocked = device.blocked.is_some();
        self.rows.push(DeviceRow {
            device,
            selected: false,
            login: LoginState::None,
            install: InstallState::Idle,
            queued: false,
            cancel: None,
        });
        let row = self.rows.len() - 1;
        if self.table.selected().is_none() {
            self.table.select(Some(0));
        }
        if !blocked {
            self.check(row, Login::Default);
        }
    }

    fn checked(&mut self, row: usize, login: Login, check: CredentialCheck) {
        let r = &mut self.rows[row];
        let asked = matches!(login, Login::Password(_));
        if let CredentialCheck::Works(found) = &check {
            r.device = found.clone();
        }
        r.login = match (check, login) {
            (CredentialCheck::Works(_), Login::Default) => LoginState::Default,
            (CredentialCheck::Works(_), Login::Password(p)) => LoginState::Password(p),
            (CredentialCheck::Refused, _) => LoginState::Needed,
            (CredentialCheck::Unknown(why), _) => LoginState::Unknown(why),
            (CredentialCheck::Unchecked(_), Login::Default) => LoginState::Unchecked,
            (CredentialCheck::Unchecked(_), Login::Password(p)) => LoginState::Password(p),
        };
        match (&r.login, r.queued) {
            (LoginState::Default | LoginState::Password(_) | LoginState::Unchecked, true) => {
                self.start(row)
            }
            (LoginState::Needed, _) if asked => self
                .prompts
                .push_front((row, Some("The device refused the password.".into()))),
            (LoginState::Needed, true) => self.prompts.push_back((row, None)),
            (LoginState::Unknown(why), true) => {
                let why = format!("login: {why}");
                self.fail(row, why);
            }
            _ => {}
        }
        self.next_prompt();
    }

    fn fail(&mut self, row: usize, why: String) {
        let r = &mut self.rows[row];
        r.queued = false;
        r.install = InstallState::Failed(why);
        self.running.remove(&row);
        self.batch_progress();
    }

    /// Starts installing on the rows, or queues those whose login is not
    /// settled.
    fn install(&mut self, rows: Vec<usize>) {
        self.batch = rows.clone();
        for row in rows {
            self.running.insert(row);
            let r = &mut self.rows[row];
            r.queued = true;
            match r.login.clone() {
                LoginState::Default | LoginState::Password(_) | LoginState::Unchecked => {
                    self.start(row)
                }
                LoginState::Needed => {
                    r.install = InstallState::Waiting;
                    self.prompts.push_back((row, None));
                }
                LoginState::Checking => r.install = InstallState::Waiting,
                LoginState::Unknown(_) => {
                    r.install = InstallState::Waiting;
                    self.check(row, Login::Default);
                }
                LoginState::None => {
                    let why = r.device.blocked.clone().unwrap_or_default();
                    self.fail(row, why);
                }
            }
        }
        self.next_prompt();
    }

    fn start(&mut self, row: usize) {
        let r = &mut self.rows[row];
        let login = match &r.login {
            LoginState::Password(p) => Login::Password(p.clone()),
            _ => Login::Default,
        };
        r.queued = false;
        let cancel = CancellationToken::new();
        r.cancel = Some(cancel.clone());
        r.install = InstallState::Running(Step {
            stage: "Starting".into(),
            fraction: None,
            hint: None,
        });
        let device = r.device.clone();
        let engine = self.engine.clone();
        let tx = self.tx.clone();
        tokio::spawn(async move {
            let steps = tx.clone();
            let progress = Progress::new(move |step| {
                let _ = steps.send(Msg::Step { row, step });
            });
            let found = tx.clone();
            let identified = move |device: &Device| {
                let device = device.clone();
                let _ = found.send(Msg::Identified { row, device });
            };
            let result = engine
                .install(&device, &login, identified, progress, cancel)
                .await;
            let refused = result.as_ref().is_err_and(|e| e.is::<PasswordRefused>());
            let result = result.map_err(|e| format!("{e:#}"));
            match &result {
                Ok(o) => log::info!("{}: {o:?}", device.endpoint),
                Err(e) => log::warn!("{}: {e}", device.endpoint),
            }
            let _ = tx.send(Msg::Finished {
                row,
                result,
                refused,
            });
        });
    }

    fn next_prompt(&mut self) {
        if !matches!(self.mode, Mode::Normal) {
            return;
        }
        if let Some((row, error)) = self.prompts.pop_front() {
            self.mode = Mode::Password {
                row,
                input: String::new(),
                error,
            };
        }
    }

    fn batch_progress(&mut self) {
        if !self.batch.is_empty()
            && self.batch.iter().all(|r| !self.running.contains(r))
            && matches!(self.mode, Mode::Normal)
        {
            self.mode = Mode::Summary(std::mem::take(&mut self.batch));
        }
    }

    fn installable(&self, row: usize) -> bool {
        let r = &self.rows[row];
        r.device.blocked.is_none()
            // A family that cannot tell the model without a login learns it
            // when it installs.
            && (r.device.model.is_empty() || Model::find(&r.device.model).is_some())
            && !matches!(r.install, InstallState::Running(_) | InstallState::Waiting)
    }

    fn key(&mut self, k: KeyEvent) {
        if k.modifiers.contains(KeyModifiers::CONTROL) && k.code == KeyCode::Char('c') {
            self.ask_quit();
            return;
        }
        match std::mem::replace(&mut self.mode, Mode::Normal) {
            Mode::Normal => self.key_normal(k),
            Mode::Password {
                row,
                mut input,
                error,
            } => match k.code {
                KeyCode::Enter if !input.is_empty() => self.check(row, Login::Password(input)),
                KeyCode::Esc => {
                    let r = &mut self.rows[row];
                    if r.queued {
                        self.fail(row, "no password given".into());
                    }
                }
                KeyCode::Backspace => {
                    input.pop();
                    self.mode = Mode::Password { row, input, error };
                }
                KeyCode::Char(c) => {
                    input.push(c);
                    self.mode = Mode::Password { row, input, error };
                }
                _ => self.mode = Mode::Password { row, input, error },
            },
            Mode::Address(mut input) => match k.code {
                KeyCode::Enter if !input.is_empty() => {
                    let tx = self.tx.clone();
                    tokio::spawn(async move {
                        let r = discovery::parse_target(&input)
                            .await
                            .map_err(|e| format!("{e:#}"));
                        let _ = tx.send(Msg::AddressParsed(r));
                    });
                }
                KeyCode::Esc => {}
                KeyCode::Backspace => {
                    input.pop();
                    self.mode = Mode::Address(input);
                }
                KeyCode::Char(c) => {
                    input.push(c);
                    self.mode = Mode::Address(input);
                }
                _ => self.mode = Mode::Address(input),
            },
            Mode::Confirm(rows) => match k.code {
                KeyCode::Char('y') | KeyCode::Enter => self.install(rows),
                KeyCode::Char('n') | KeyCode::Esc => {}
                _ => self.mode = Mode::Confirm(rows),
            },
            Mode::Quit => match k.code {
                KeyCode::Char('y') | KeyCode::Enter => self.quit = true,
                KeyCode::Char('n') | KeyCode::Esc => {}
                _ => self.mode = Mode::Quit,
            },
            Mode::Summary(rows) => match k.code {
                KeyCode::Enter | KeyCode::Esc | KeyCode::Char('q') => {}
                _ => self.mode = Mode::Summary(rows),
            },
            Mode::Details(row) => match k.code {
                KeyCode::Enter | KeyCode::Esc | KeyCode::Char('q') => {}
                _ => self.mode = Mode::Details(row),
            },
        }
        self.next_prompt();
    }

    fn key_normal(&mut self, k: KeyEvent) {
        let cursor = self.table.selected().filter(|&i| i < self.rows.len());
        match k.code {
            KeyCode::Char('q') | KeyCode::Esc => self.ask_quit(),
            KeyCode::Enter => {
                if let Some(i) = cursor {
                    self.mode = Mode::Details(i);
                }
            }
            KeyCode::Down | KeyCode::Char('j') => self.table.select_next(),
            KeyCode::Up | KeyCode::Char('k') => self.table.select_previous(),
            KeyCode::Char(' ') => {
                if let Some(i) = cursor {
                    self.rows[i].selected = !self.rows[i].selected;
                }
            }
            KeyCode::Char('a') => {
                let all: Vec<usize> = (0..self.rows.len())
                    .filter(|&i| self.installable(i))
                    .collect();
                let on = !all.iter().all(|&i| self.rows[i].selected);
                for i in all {
                    self.rows[i].selected = on;
                }
            }
            KeyCode::Char('i') => {
                let mut rows: Vec<usize> = (0..self.rows.len())
                    .filter(|&i| self.rows[i].selected && self.installable(i))
                    .collect();
                if rows.is_empty()
                    && let Some(i) = cursor.filter(|&i| self.installable(i))
                {
                    rows.push(i);
                }
                if rows.is_empty() {
                    self.message = Some("Select a device with a known model first.".into());
                } else if !matches!(self.images, Some(Ok(_))) {
                    self.message = Some("The firmware to install is not loaded.".into());
                } else {
                    self.mode = Mode::Confirm(rows);
                }
            }
            KeyCode::Char('p') => {
                if let Some(row) = cursor.filter(|&i| self.rows[i].device.blocked.is_none()) {
                    self.mode = Mode::Password {
                        row,
                        input: String::new(),
                        error: None,
                    };
                }
            }
            KeyCode::Char('c') => {
                if let Some(c) = cursor.and_then(|i| self.rows[i].cancel.as_ref()) {
                    c.cancel();
                }
            }
            KeyCode::Char('m') => self.mode = Mode::Address(String::new()),
            KeyCode::Char('r') => self.rescan(),
            _ => {}
        }
    }

    fn ask_quit(&mut self) {
        if self.running.is_empty() {
            self.quit = true;
        } else {
            self.mode = Mode::Quit;
        }
    }

    fn draw(&mut self, f: &mut Frame) {
        let [head, table, foot] = Layout::vertical([
            Constraint::Length(3),
            Constraint::Min(5),
            Constraint::Length(2),
        ])
        .areas(f.area());
        self.draw_head(f, head);
        self.draw_table(f, table);
        self.draw_foot(f, foot);
        match &self.mode {
            Mode::Normal => {}
            Mode::Password { row, input, error } => {
                let d = &self.rows[*row].device;
                let mut lines = vec![
                    Line::from(format!(
                        "Password for the {} at {}",
                        self.engine.model(d),
                        address(d)
                    )),
                    Line::from(""),
                    Line::from(vec![
                        Span::raw("> "),
                        Span::raw("•".repeat(input.chars().count())),
                    ]),
                ];
                if let Some(e) = error {
                    lines.push(Line::from(""));
                    lines.push(Line::from(e.clone()).red());
                }
                lines.push(Line::from(""));
                lines.push(Line::from("Enter to check it, Esc to skip").dim());
                popup(f, "Password", lines);
            }
            Mode::Address(input) => {
                let lines = vec![
                    Line::from("Address, e.g., 192.0.2.5, 192.0.2.5:8080, or https://phone"),
                    Line::from(""),
                    Line::from(format!("> {input}")),
                ];
                popup(f, "Add a device", lines);
            }
            Mode::Confirm(rows) => {
                let what = match self.images.as_ref().and_then(|i| i.as_ref().ok()) {
                    Some(i) => match &i.source {
                        Source::Release(r) => format!("Open Desk Phone {}", r.version.dotted()),
                        Source::Files(_) => "the firmware files".into(),
                    },
                    None => "Open Desk Phone".into(),
                };
                let mut lines = vec![Line::from(format!(
                    "Install {what} on {} device{}?",
                    rows.len(),
                    if rows.len() == 1 { "" } else { "s" }
                ))];
                lines.push(Line::from(""));
                for &r in rows {
                    let d = &self.rows[r].device;
                    lines.push(Line::from(format!(
                        "  {}  {}",
                        address(d),
                        self.engine.model(d)
                    )));
                    if let Some(w) = &d.warning {
                        lines.push(Line::from(format!("    Warning: {w}")).yellow());
                    }
                }
                let mut notices: Vec<&str> = Vec::new();
                for n in rows
                    .iter()
                    .filter_map(|&r| self.engine.install_notice(&self.rows[r].device))
                {
                    if !notices.contains(&n) {
                        notices.push(n);
                    }
                }
                for n in notices {
                    lines.push(Line::from(""));
                    lines.push(Line::from(n).yellow());
                }
                lines.push(Line::from(""));
                lines.push(Line::from("y to install, n to go back").dim());
                popup(f, "Install", lines);
            }
            Mode::Details(row) => {
                let r = &self.rows[*row];
                let d = &r.device;
                let mut lines = vec![
                    Line::from(format!("Address   {}", address(d))),
                    Line::from(format!("Model     {}", self.engine.model(d))),
                    Line::from(format!("Firmware  {}", firmware(d))),
                ];
                if let Some(h) = &d.hostname {
                    lines.push(Line::from(format!("Name      {h}")));
                }
                if let Some(m) = &d.mac {
                    lines.push(Line::from(format!("MAC       {m}")));
                }
                if let Some(b) = &d.blocked {
                    lines.push(Line::from(""));
                    lines.extend(b.lines().map(|l| Line::from(l.to_string())));
                }
                if let InstallState::Failed(e) = &r.install {
                    lines.push(Line::from(""));
                    lines.push(Line::from(format!("Failed: {e}")).red());
                }
                if let InstallState::Done(Outcome::Unconfirmed(why)) = &r.install {
                    lines.push(Line::from(""));
                    lines.push(Line::from(format!("Not confirmed: {why}")).yellow());
                }
                lines.push(Line::from(""));
                lines.push(Line::from("Enter to close").dim());
                popup(f, "Device", lines);
            }
            Mode::Quit => popup(
                f,
                "Quit",
                vec![
                    Line::from("Installations are running.  Quit anyway?"),
                    Line::from("A device that is writing its flash finishes by itself."),
                    Line::from(""),
                    Line::from("y to quit, n to go back").dim(),
                ],
            ),
            Mode::Summary(rows) => {
                let mut lines = Vec::new();
                for &r in rows {
                    let row = &self.rows[r];
                    lines.push(Line::from(vec![
                        Span::raw(format!(
                            "{:<22} {:<8} ",
                            address(&row.device),
                            self.engine.model(&row.device)
                        )),
                        install_span(&row.install),
                    ]));
                }
                lines.push(Line::from(""));
                lines.push(Line::from("Enter to close").dim());
                popup(f, "Summary", lines);
            }
        }
    }

    fn draw_head(&self, f: &mut Frame, area: Rect) {
        let block = Block::bordered().title(
            Line::from(concat!(
                " Open Desk Phone installer ",
                env!("CARGO_PKG_VERSION"),
                " "
            ))
            .bold(),
        );
        let inner = block.inner(area);
        f.render_widget(block, area);
        let [left, right] =
            Layout::horizontal([Constraint::Percentage(50), Constraint::Percentage(50)])
                .areas(inner);
        let images = match (&self.images, self.images_text()) {
            (None, _) => Span::raw("Fetching the release…").dim(),
            (Some(Err(e)), _) => Span::raw(format!("No firmware: {e}")).red(),
            (Some(Ok(_)), text) => Span::raw(text.unwrap_or_default()),
        };
        f.render_widget(Paragraph::new(Line::from(images)), left);
        match self.scanning() {
            Some((done, total)) => {
                let ratio = if total == 0 {
                    1.0
                } else {
                    done as f64 / total as f64
                };
                f.render_widget(
                    Gauge::default()
                        .ratio(ratio.min(1.0))
                        .label(format!("Scanning {done}/{total}"))
                        .gauge_style(Style::new().fg(Color::Cyan)),
                    right,
                );
            }
            None => {
                let n = self.rows.len();
                let text = format!(
                    "{n} device{} found{}",
                    if n == 1 { "" } else { "s" },
                    if self.scanned.is_empty() {
                        String::new()
                    } else {
                        format!(" on {}", self.scanned.join(", "))
                    }
                );
                f.render_widget(Paragraph::new(text), right);
            }
        }
    }

    fn draw_table(&mut self, f: &mut Frame, area: Rect) {
        let header = COLUMNS.map(Span::raw);
        let cells: Vec<_> = self
            .rows
            .iter()
            .map(|r| {
                let d = &r.device;
                let login = match &r.login {
                    LoginState::Checking => Span::raw("Checking…").dim(),
                    LoginState::Default => Span::raw("Default"),
                    LoginState::Password(_) => Span::raw("Password"),
                    LoginState::Needed => Span::raw("Password needed").yellow(),
                    LoginState::Unknown(w) => Span::raw(format!("Unknown: {w}")).yellow(),
                    LoginState::Unchecked => Span::raw("Checked at install").dim(),
                    LoginState::None => {
                        let why = d.blocked.as_deref().and_then(|b| b.lines().next());
                        Span::raw(why.unwrap_or_default().to_string()).dim()
                    }
                };
                let install = match (&r.install, &d.warning) {
                    (InstallState::Idle, Some(w)) => Span::raw(format!("Warning: {w}")).yellow(),
                    (i, _) => install_span(i),
                };
                [
                    Span::raw(if r.selected { "[x]" } else { "[ ]" }),
                    Span::raw(address(d)),
                    Span::raw(
                        d.hostname
                            .clone()
                            .or_else(|| d.mac.clone())
                            .unwrap_or_default(),
                    ),
                    match d.model.as_str() {
                        "" => Span::raw(self.engine.model(d)).dim(),
                        m => Span::raw(m.to_string()),
                    },
                    Span::raw(firmware(d)),
                    login,
                    install,
                ]
            })
            .collect();
        let mut natural = header.each_ref().map(|h| h.width() as u16);
        for row in &cells {
            for (n, cell) in natural.iter_mut().zip(row) {
                *n = (*n).max(cell.width() as u16);
            }
        }
        let block = Block::bordered().title(" Devices ");
        let widths = column_widths(natural, block.inner(area).width);
        let row = |cells: [Span<'static>; 7]| {
            Row::new(
                cells
                    .into_iter()
                    .zip(widths)
                    .filter_map(|(cell, width)| Some(Cell::from(truncate(cell, width?)))),
            )
        };
        let rows: Vec<_> = cells.into_iter().map(row).collect();
        let table = Table::new(rows, widths.into_iter().flatten().map(Constraint::Length))
            .header(row(header).style(Style::new().bold()))
            .block(block)
            .row_highlight_style(Style::new().add_modifier(Modifier::REVERSED));
        f.render_stateful_widget(table, area, &mut self.table);
        if self.rows.is_empty() && self.scans.is_empty() {
            let msg =
                Paragraph::new("No devices found.  Press m to add an address, r to scan again.")
                    .centered()
                    .dim();
            f.render_widget(msg, area.centered_vertically(Constraint::Length(1)));
        }
    }

    fn draw_foot(&self, f: &mut Frame, area: Rect) {
        let [msg, keys] =
            Layout::vertical([Constraint::Length(1), Constraint::Length(1)]).areas(area);
        let waiting = self
            .table
            .selected()
            .filter(|&i| i < self.rows.len())
            .and_then(|i| match &self.rows[i].install {
                InstallState::Running(step) => step
                    .hint
                    .as_ref()
                    .map(|hint| format!("{}: {hint}", address(&self.rows[i].device))),
                _ => None,
            });
        let text = match (&self.message, waiting) {
            (Some(m), _) => Line::from(m.clone()).yellow(),
            (None, Some(hint)) => Line::from(hint).cyan(),
            (None, None) => Line::from(format!("Log: {}", self.log.display())).dim(),
        };
        f.render_widget(Paragraph::new(text), msg);
        f.render_widget(
            Paragraph::new(
                "↑↓ move  space select  a all  i install  enter details  p password  m add address  r rescan  c cancel  q quit",
            )
            .dim(),
            keys,
        );
    }

    fn print_results(&self) {
        for r in &self.rows {
            let text = match &r.install {
                InstallState::Done(Outcome::Installed(v)) => format!("installed {v}"),
                InstallState::Done(Outcome::Current(v)) => format!("runs {v} already"),
                InstallState::Done(Outcome::Unconfirmed(why)) => format!("not confirmed: {why}"),
                InstallState::Failed(e) => format!("failed: {e}"),
                InstallState::Running(_) | InstallState::Waiting => "stopped watching".into(),
                InstallState::Idle => continue,
            };
            println!(
                "{} {}: {text}",
                address(&r.device),
                self.engine.model(&r.device)
            );
        }
    }
}

const COLUMNS: [&str; 7] = [
    "", "Address", "Name", "Model", "Firmware", "Login", "Install",
];
const NAME: usize = 2;
const FIRMWARE: usize = 4;
const LOGIN: usize = 5;
const INSTALL: usize = 6;
/// The narrowest Install column, e.g., for `Installed 3.10.0`.
const INSTALL_MIN: u16 = 16;
/// The columns that narrow when the table is short of room, in the order
/// they narrow, each with its narrowest width.
const NARROWING: [(usize, u16); 2] = [(LOGIN, 9), (FIRMWARE, 15)];

/// The width of each column of [`COLUMNS`] in `width`, `None` for a column
/// left out: each column as wide as its widest cell, `natural`, and Install
/// the rest.  Short of room, the table leaves out the Name column, which
/// the details window shows, and then narrows the columns of
/// [`NARROWING`].
fn column_widths(natural: [u16; 7], width: u16) -> [Option<u16>; 7] {
    let mut widths = natural.map(Some);
    // The columns before Install, each with the space after it.
    let used = |widths: &[Option<u16>; 7]| -> u16 {
        widths[..INSTALL].iter().flatten().map(|w| w + 1).sum()
    };
    if used(&widths) + INSTALL_MIN > width {
        widths[NAME] = None;
    }
    for (column, narrowest) in NARROWING {
        let short = (used(&widths) + INSTALL_MIN).saturating_sub(width);
        if let Some(w) = &mut widths[column] {
            *w = w.saturating_sub(short).max(narrowest.min(*w));
        }
    }
    widths[INSTALL] = Some(width.saturating_sub(used(&widths)));
    widths
}

/// `span` cut to `width` columns, with an ellipsis where cut.
fn truncate(span: Span<'static>, width: u16) -> Span<'static> {
    let width = usize::from(width);
    if span.width() <= width {
        return span;
    }
    let (head, _) = span.content.unicode_truncate(width.saturating_sub(1));
    Span::styled(format!("{head}…"), span.style)
}

/// The address, with the port when the endpoint names one.
fn address(d: &Device) -> String {
    let port = d
        .endpoint
        .rsplit_once(':')
        .and_then(|(_, p)| p.parse().ok());
    match port {
        Some(p) => std::net::SocketAddr::new(d.address, p).to_string(),
        None => d.address.to_string(),
    }
}

fn firmware(d: &Device) -> String {
    match (&d.firmware, &d.version) {
        (Firmware::OpenDeskPhone, Some(v)) => format!("Open Desk Phone {v}"),
        (Firmware::OpenDeskPhone, None) => "Open Desk Phone".into(),
        (Firmware::Stock, Some(v)) => format!("Stock {v}"),
        (Firmware::Stock, None) => "Stock".into(),
    }
}

fn install_span(i: &InstallState) -> Span<'static> {
    match i {
        InstallState::Idle => Span::raw(""),
        InstallState::Waiting => Span::raw("Waiting for the login").dim(),
        InstallState::Running(step) => Span::raw(match step.fraction {
            Some(f) => format!("{} {}", step.stage, bar(f)),
            None => format!("{}…", step.stage),
        })
        .cyan(),
        InstallState::Done(Outcome::Installed(v)) => Span::raw(format!("Installed {v}")).green(),
        InstallState::Done(Outcome::Current(v)) => Span::raw(format!("Runs {v} already")).green(),
        InstallState::Done(Outcome::Unconfirmed(why)) => {
            Span::raw(format!("Not confirmed: {why}")).yellow()
        }
        InstallState::Failed(e) => Span::raw(format!("Failed: {e}")).red(),
    }
}

/// `▕████░░░░▏ 50%`
fn bar(fraction: f64) -> String {
    const WIDTH: usize = 10;
    let f = fraction.clamp(0.0, 1.0);
    let full = (f * WIDTH as f64).round() as usize;
    format!(
        "▕{}{}▏ {:>3}%",
        "█".repeat(full),
        "░".repeat(WIDTH - full),
        (f * 100.0).round() as u32
    )
}

fn popup(f: &mut Frame, title: &str, lines: Vec<Line<'static>>) {
    let max = f.area().width.saturating_sub(4).min(76) as usize;
    let text = lines
        .iter()
        .map(Line::width)
        .max()
        .unwrap_or(20)
        .max(30)
        .min(max) as u16;
    let width = text + 4;
    let paragraph = Paragraph::new(lines)
        .wrap(Wrap { trim: false })
        .block(Block::bordered().title(format!(" {title} ")));
    let height = (paragraph.line_count(width - 2) as u16).min(f.area().height);
    let area = f
        .area()
        .centered(Constraint::Length(width), Constraint::Length(height));
    f.render_widget(Clear, area);
    f.render_widget(paragraph, area);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_columns_to_their_cells() {
        let natural = [3, 10, 17, 5, 25, 18, 15];
        assert_eq!(
            column_widths(natural, 132),
            [3, 10, 17, 5, 25, 18, 48].map(Some)
        );
        // An 80-column terminal.
        assert_eq!(
            column_widths(natural, 78),
            [
                Some(3),
                Some(10),
                None,
                Some(5),
                Some(25),
                Some(14),
                Some(16)
            ]
        );
        assert_eq!(
            column_widths(natural, 70),
            [
                Some(3),
                Some(10),
                None,
                Some(5),
                Some(22),
                Some(9),
                Some(16)
            ]
        );
    }

    #[test]
    fn marks_cut_cells() {
        let cut = truncate(Span::raw("Checked at install").dim(), 14);
        assert_eq!(cut, Span::raw("Checked at in…").dim());
        assert_eq!(truncate(Span::raw("Default"), 7), Span::raw("Default"));
    }
}
