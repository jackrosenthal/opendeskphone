//! The LCD: the model and version, the phone's address, and the install's
//! progress.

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
    let mut canvas = Canvas::new(info.width, info.height, th.gray);
    let mut powered = false;
    loop {
        let full = IRect::new(0, 0, info.width as i32, info.height as i32);
        let (title, body) = full.split_top(th.title_h);
        canvas.fill(full, th.bg);
        canvas.fill(title, th.title_bg);
        let title = title.inset_xy(th.title_pad, 0);
        let font = th.font(Font::Title);
        canvas.text_in(font, title, "Recovery", th.title_fg, HAlign::Left);
        let body = body.inset_xy(th.pad, 0);
        for (i, line) in lines(store, dry_run).iter().enumerate() {
            let r = IRect::new(body.x, body.y + i as i32 * th.line_h, body.w, th.line_h);
            canvas.text_in(th.font(Font::Normal), r, line, th.fg, HAlign::Left);
        }
        canvas.present(&mut display, Screen::Main)?;
        if !powered {
            display.set_power(Screen::Main, true)?;
            powered = true;
        }
        std::thread::sleep(REFRESH);
    }
}

fn lines(store: &Store, dry_run: bool) -> Vec<String> {
    let system = store.get::<System>();
    let network = store.get::<Network>();
    let address = match network.ipv4.address {
        Some(a) => a.to_string(),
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
    let mut lines = vec![
        format!("{} {}", system.model, system.version.dotted()),
        address,
        status,
    ];
    if dry_run {
        lines.push("Dry run".into());
    }
    lines
}
