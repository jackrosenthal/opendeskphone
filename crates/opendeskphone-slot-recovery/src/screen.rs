//! The LCD: the model and version, the phone's address, and the install's
//! progress, or why the install failed.

use std::time::Duration;

use opendeskphone_hal::phone::{DrmDisplay, SysBacklight};
use opendeskphone_hal::{Backlight, Display, HalError, Screen};
use opendeskphone_state::{Network, Store, System, Update, UpdatePhase};
use opendeskphone_ui::appview::Font;
use opendeskphone_ui::gfx::{Canvas, HAlign, IRect};
use opendeskphone_ui::skin::Theme;

const REFRESH: Duration = Duration::from_millis(500);

/// Shows the state on the LCD, on a thread of its own.
pub fn start(store: Store, dry_run: bool) {
    std::thread::spawn(move || {
        if let Err(e) = run(&store, dry_run) {
            log::error!("screen: {e}");
        }
    });
}

fn run(store: &Store, dry_run: bool) -> Result<(), HalError> {
    let model = store.model();
    let th = Theme::for_model(model);
    let mut display = DrmDisplay::open(model)?;
    let info = display
        .info(Screen::Main)
        .ok_or_else(|| HalError::Unavailable("the main screen".into()))?;
    match SysBacklight::open(model) {
        Ok(mut b) => b.set_brightness(Screen::Main, b.max_brightness(Screen::Main))?,
        Err(e) => log::warn!("screen: {e}"),
    }
    let mut canvas = Canvas::for_theme(info.width, info.height, th);
    let mut powered = false;
    loop {
        let full = IRect::new(0, 0, info.width as i32, info.height as i32);
        let (title, body) = full.split_top(th.title_h);
        canvas.fill(full, th.bg);
        canvas.fill(title, th.title_bg);
        let title = title.inset_xy(th.title_pad, 0);
        let font = th.font(Font::Title);
        canvas.text_in(font, title, "Recovery", th.title_fg, HAlign::Left);
        let mut body = body.inset_xy(th.pad, 0);
        let (head, status) = lines(store, dry_run);
        for line in &head {
            let (r, rest) = body.split_top(th.line_h);
            canvas.text_in(th.font(Font::Normal), r, line, th.fg, HAlign::Left);
            body = rest;
        }
        let font = th.font(Font::Normal);
        canvas.text_wrapped(font, body, &status, th.fg, HAlign::Left, th.line_h);
        canvas.present(&mut display, Screen::Main)?;
        if !powered {
            display.set_power(Screen::Main, true)?;
            powered = true;
        }
        std::thread::sleep(REFRESH);
    }
}

/// The lines above the install's status, and the status.
fn lines(store: &Store, dry_run: bool) -> (Vec<String>, String) {
    let system = store.get::<System>();
    let network = store.get::<Network>();
    let address = match network.ipv4.address {
        Some(a) => format!("https://{a}"),
        None if !network.lan.up => "No network link".into(),
        None => "Getting an address".into(),
    };
    let status = match &store.get::<Update>().phase {
        UpdatePhase::Idle => "Ready for an upload".into(),
        UpdatePhase::Receiving { percent } => format!("Receiving {percent}%"),
        UpdatePhase::Checking => "Checking".into(),
        UpdatePhase::Erasing { percent } => format!("Erasing {percent}%"),
        UpdatePhase::WritingKernel { percent } => format!("Writing kernel {percent}%"),
        UpdatePhase::WritingRootfs { percent } => format!("Writing system {percent}%"),
        UpdatePhase::Verifying { percent } => format!("Verifying {percent}%"),
        UpdatePhase::Committing => "Committing".into(),
        UpdatePhase::Complete => "Installed".into(),
        UpdatePhase::Failed(e) => format!("Failed: {e}"),
    };
    let mut head = vec![
        format!("{} {}", system.model, system.version.dotted()),
        address,
    ];
    if dry_run {
        head.push("Dry run".into());
    }
    (head, status)
}
