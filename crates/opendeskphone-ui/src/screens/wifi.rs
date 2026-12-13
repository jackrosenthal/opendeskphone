//! Wi-Fi: where Wi-Fi stands, the saved networks, the networks
//! found by the last scan, and a way to add a hidden network.  Opening the
//! screen starts a scan.
//!
//! A band under the title says where Wi-Fi stands.  Below it, the networks
//! are in two groups under small headings, the saved ones and the others
//! found, with "Add hidden network" last.  Choosing a saved network opens
//! its screen ([`saved_screen`]: connect, IP settings, forget); choosing a
//! network found joins it, asking first for the passphrase of a secured
//! one.  A network the phone cannot join is shown, and cannot be chosen.
//!
//! On the touch skin (D80) nothing is highlighted: a touch on a row
//! chooses it, a finger scrolls the list, and a button across the bottom
//! scans.

use super::*;
use crate::gfx::{Rgb, mix};
use opendeskphone_state::{
    NetPhase, Network, Skin, Uplink, Wifi, WifiAp, WifiFailure, WifiIpv4, WifiSaved, WifiSecurity,
    WifiSource, WifiStatus,
};
use std::net::Ipv4Addr;
use std::sync::{Arc, Mutex};

const SK_CHOOSE: u32 = 1;
const SK_SCAN: u32 = 2;
const SK_CONNECT: u32 = 3;

/// The signal bars at the right of a row: their number, and the signal
/// in dBm each one needs to be lit.
const BARS: [i16; 4] = [-85, -75, -67, -58];

/// How many of [`BARS`] a signal lights (at least one).
pub(crate) fn bars(dbm: i16) -> usize {
    BARS.iter().filter(|b| dbm >= **b).count().max(1)
}

/// A signal in a word: "Good".
fn signal_word(dbm: i16) -> &'static str {
    [
        tr::WIFI_WEAK,
        tr::WIFI_FAIR,
        tr::WIFI_GOOD,
        tr::WIFI_EXCELLENT,
    ][bars(dbm) - 1]
}

/// A signal in words: "Good (-61 dBm)".
pub(crate) fn signal_text(dbm: i16) -> String {
    format!("{} ({dbm} dBm)", signal_word(dbm))
}

/// Why joining failed, in plain words.
pub(crate) fn failure_text(f: &WifiFailure) -> String {
    match f {
        WifiFailure::WrongPassphrase => tr::WIFI_WRONG_PASSPHRASE.into(),
        WifiFailure::NotFound => tr::WIFI_NOT_FOUND.into(),
        WifiFailure::Rejected { detail } if !detail.is_empty() => {
            format!("{} ({detail})", tr::WIFI_REJECTED)
        }
        WifiFailure::Rejected { .. } => tr::WIFI_REJECTED.into(),
        WifiFailure::NoAddress => tr::WIFI_NO_ADDRESS.into(),
        WifiFailure::Other { detail } if !detail.is_empty() => bluetooth::sentence(detail),
        WifiFailure::Other { .. } => tr::WIFI_COULD_NOT_CONNECT.into(),
    }
}

/// The failure of joining `ssid` (if it has one), as a line.
fn failed_text(ssid: &str, f: &WifiFailure) -> String {
    if ssid.is_empty() {
        failure_text(f)
    } else {
        format!("{ssid}: {}", failure_text(f))
    }
}

/// What the boot screen says about Wi-Fi while the phone waits for the
/// network over it.  `None` once a network is joined.
pub(crate) fn boot_text(w: &Wifi) -> Option<String> {
    match &w.status {
        WifiStatus::Disconnected => Some(tr::WIFI_NO_NETWORK.into()),
        WifiStatus::Connecting { ssid } => {
            Some(format!("{} {ssid}\u{2026}", tr::WIFI_CONNECTING_TO))
        }
        WifiStatus::Failed { ssid, failure } => Some(failed_text(ssid, failure)),
        WifiStatus::Connected { .. } => None,
    }
}

/// The link the phone uses, in a word or two: "Ethernet", "Wi-Fi (Office)".
pub(crate) fn uplink_text(n: &Network) -> String {
    match (n.uplink, &n.wifi.status) {
        (Uplink::Ethernet, _) => tr::ETHERNET.into(),
        (Uplink::Wifi, WifiStatus::Connected { ssid, .. }) => format!("{} ({ssid})", tr::WIFI),
        (Uplink::Wifi, _) => tr::WIFI.into(),
    }
}

/// The phone has Wi-Fi, and its interface is there.
pub(crate) fn available(st: &State) -> bool {
    st.system.model.any_wifi() && st.network.wifi.present
}

/// Whether the link the phone uses is up: on Ethernet the LAN port's; on
/// Wi-Fi a network joined, or the network up over it.
pub(crate) fn link_up(n: &Network) -> bool {
    match n.uplink {
        Uplink::Ethernet => n.lan.up,
        Uplink::Wifi => {
            matches!(n.wifi.status, WifiStatus::Connected { .. })
                || n.phase == NetPhase::Up
                || n.ipv4.address.is_some()
        }
    }
}

/// `ssid` is the network Wi-Fi is joined to or joining.
fn joined(w: &Wifi, name: &str) -> bool {
    matches!(&w.status, WifiStatus::Connected { ssid, .. } | WifiStatus::Connecting { ssid } if ssid == name)
}

/// The saved network `ssid` can be joined now: Wi-Fi is the uplink, and
/// the phone is not on it already.
fn can_connect(n: &Network, ssid: &str) -> bool {
    n.uplink == Uplink::Wifi && !joined(&n.wifi, ssid)
}

fn saved<'a>(w: &'a Wifi, ssid: &str) -> Option<&'a WifiSaved> {
    w.saved.iter().find(|s| s.ssid == ssid)
}

/// A passphrase WPA2 takes: 8 to 63 printable ASCII characters, or 64
/// hexadecimal digits (the key itself).
fn passphrase_ok(p: &str) -> bool {
    let printable = (8..=63).contains(&p.len()) && p.chars().all(|c| (' '..='~').contains(&c));
    printable || (p.len() == 64 && p.chars().all(|c| c.is_ascii_hexdigit()))
}

/// The longest SSID: 32 bytes.
const SSID_MAX: usize = 32;

/// A row of the list.
#[derive(Clone, Copy)]
enum Row<'a> {
    /// A saved network, with what the last scan found of it.
    Saved(&'a WifiSaved, Option<&'a WifiAp>),
    /// Found by the scan and not saved.
    Found(&'a WifiAp),
    Hidden,
}

impl<'a> Row<'a> {
    /// What the highlight follows as the list changes.
    fn key(&self) -> &'a str {
        match self {
            Row::Saved(s, _) => &s.ssid,
            Row::Found(a) => &a.ssid,
            Row::Hidden => "",
        }
    }
    fn security(&self) -> WifiSecurity {
        match self {
            Row::Saved(s, _) => s.security,
            Row::Found(a) => a.security,
            Row::Hidden => WifiSecurity::Open,
        }
    }
    fn signal(&self) -> Option<i16> {
        match self {
            Row::Saved(_, a) => a.map(|a| a.signal_dbm),
            Row::Found(a) => Some(a.signal_dbm),
            Row::Hidden => None,
        }
    }
    /// The row can be chosen: anything but a network the phone cannot join.
    fn choosable(&self) -> bool {
        !matches!(self, Row::Found(a) if a.security == WifiSecurity::Unsupported)
    }
}

/// The rows in the order shown: the saved networks (in the order they are
/// tried), the others found (strongest first), and "Add hidden network".
fn rows(w: &Wifi) -> Vec<Row<'_>> {
    let mut v: Vec<Row> = w
        .saved
        .iter()
        .map(|s| Row::Saved(s, w.scan.iter().find(|a| a.ssid == s.ssid)))
        .collect();
    v.extend(
        w.scan
            .iter()
            .filter(|a| !a.ssid.is_empty() && saved(w, &a.ssid).is_none())
            .map(Row::Found),
    );
    v.push(Row::Hidden);
    v
}

/// A line of the list: a group's heading, a row, or a note in place of
/// the networks found.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Line {
    Heading(&'static str),
    Row(usize),
    Note(&'static str),
}

fn lines(w: &Wifi, rows: &[Row]) -> Vec<Line> {
    let mut v = Vec::with_capacity(rows.len() + 3);
    let saved = rows.iter().filter(|r| matches!(r, Row::Saved(..))).count();
    if saved > 0 {
        v.push(Line::Heading(tr::WIFI_SAVED));
        v.extend((0..saved).map(Line::Row));
    }
    v.push(Line::Heading(tr::WIFI_FOUND));
    let found = rows.len() - 1 - saved;
    if found == 0 {
        v.push(Line::Note(if w.scanning {
            tr::WIFI_LOOKING
        } else {
            tr::WIFI_NONE_FOUND
        }));
    }
    v.extend((saved..rows.len()).map(Line::Row));
    v
}

/// Touch: the height of a row (its name, and its state under it).
fn row_h(th: &Theme) -> i32 {
    if th.touch() {
        th.row_h + th.px(12)
    } else {
        th.row_h
    }
}

fn line_h(th: &Theme, line: &Line) -> i32 {
    match line {
        Line::Heading(_) if th.gray => th.line_h,
        Line::Heading(_) => th.px(26),
        Line::Row(_) | Line::Note(_) => row_h(th),
    }
}

/// The first line in view at the end of a list `h` pixels high.
fn last_line(th: &Theme, lines: &[Line], h: i32) -> usize {
    (0..lines.len())
        .find(|t| lines[*t..].iter().map(|l| line_h(th, l)).sum::<i32>() <= h)
        .unwrap_or(0)
}

/// The Wi-Fi screen.
pub(crate) fn screen() -> Box<dyn Screen> {
    Box::new(WifiScreen {
        opened: false,
        selected: None,
        index: 0,
        st: ListState::default(),
        list_h: 0,
    })
}

struct WifiScreen {
    opened: bool,
    /// The row the user highlighted, by SSID ("Add hidden network":
    /// empty), so that the highlight stays on it as the list changes; and
    /// its place, for when it goes.  Until a row is highlighted, the first
    /// is.  (Touch: the row touched last.)
    selected: Option<String>,
    index: usize,
    /// The first line in view, and on the touch skin how far the list is
    /// scrolled past that line's top.
    st: ListState,
    /// Touch: the list's height when it was last drawn.
    list_h: i32,
}

/// The entry of the passphrase of `ssid`, which joins it.
fn passphrase_entry(ssid: String, hidden: bool, ipv4: WifiIpv4) -> Box<dyn Screen> {
    EditScreen::boxed(
        "wifi-passphrase",
        format!("{} {ssid}", tr::WIFI_PASSPHRASE_FOR),
        "",
        InputMode::Password,
        move |cx, text| {
            if !passphrase_ok(text) {
                return Nav::Stay;
            }
            cx.post(Command::WifiSave {
                ssid: ssid.clone(),
                security: WifiSecurity::Wpa2Personal,
                passphrase: Some(text.to_string()),
                hidden,
                ipv4: ipv4.clone(),
            });
            Nav::Pop
        },
    )
    .action(tr::WIFI_JOIN)
    .hint(tr::WIFI_PASSPHRASE_HINT)
}

/// Joins a network found: an open one at once, a secured one after its
/// passphrase.
fn join(cx: &Cx, a: &WifiAp) -> Nav {
    match a.security {
        WifiSecurity::Open => {
            cx.post(Command::WifiSave {
                ssid: a.ssid.clone(),
                security: WifiSecurity::Open,
                passphrase: None,
                hidden: false,
                ipv4: WifiIpv4::Dhcp,
            });
            Nav::Stay
        }
        WifiSecurity::Wpa2Personal => {
            Nav::Push(passphrase_entry(a.ssid.clone(), false, WifiIpv4::Dhcp))
        }
        WifiSecurity::Unsupported => Nav::Stay,
    }
}

impl WifiScreen {
    fn current(&self, rows: &[Row]) -> usize {
        let Some(key) = &self.selected else { return 0 };
        rows.iter()
            .position(|r| r.key() == key)
            .unwrap_or(self.index.min(rows.len() - 1))
    }

    fn highlight(&mut self, rows: &[Row], i: usize) {
        self.index = i;
        self.selected = Some(rows[i].key().to_string());
    }

    fn choose(&mut self, cx: &Cx, row: Row) -> Nav {
        match row {
            Row::Saved(s, _) => Nav::Push(saved_screen(s.ssid.clone())),
            Row::Found(a) => join(cx, a),
            Row::Hidden => Nav::Push(hidden_form()),
        }
    }

    /// The band under the title: where Wi-Fi stands, in at most two lines,
    /// and the signal of the network joined.  Returns what is left of
    /// `body` under it.
    fn draw_status(&self, cx: &Cx, c: &mut Canvas, body: IRect) -> IRect {
        let th = cx.th;
        let n = &cx.st.network;
        let (icon, text, tint, signal): (&str, String, Rgb, Option<i16>) =
            match (n.uplink, &n.wifi.status) {
                (Uplink::Ethernet, _) => {
                    ("network", tr::WIFI_ON_ETHERNET.into(), th.secondary, None)
                }
                (
                    Uplink::Wifi,
                    WifiStatus::Connected {
                        ssid, signal_dbm, ..
                    },
                ) => (
                    "ok",
                    format!("{} {ssid}", tr::WIFI_CONNECTED_TO),
                    th.good,
                    Some(*signal_dbm),
                ),
                (Uplink::Wifi, WifiStatus::Connecting { ssid }) => (
                    "network",
                    format!("{} {ssid}\u{2026}", tr::WIFI_CONNECTING_TO),
                    th.accent,
                    None,
                ),
                (Uplink::Wifi, WifiStatus::Failed { ssid, failure }) => {
                    ("warning", failed_text(ssid, failure), th.warn, None)
                }
                (Uplink::Wifi, WifiStatus::Disconnected) => {
                    ("network", tr::WIFI_NOT_CONNECTED.into(), th.secondary, None)
                }
            };
        let f = th.font(Font::Normal);
        let inner = body.inset_xy(th.title_pad, 0);
        let (icon_r, text_r) = inner.split_left(th.icon + th.pad);
        let bars_w = if signal.is_some() {
            bars_size(th).0 + th.pad
        } else {
            0
        };
        let text_w = text_r.w - bars_w;
        let lines = f.wrap(&text, text_w).len().clamp(1, 2) as i32;
        let pad = if th.gray { 1 } else { th.px(8) };
        let (band, rest) = body.split_top(lines * th.line_h + 2 * pad);
        let mid = band.y + band.h / 2;
        if let Some(i) = th.icon(icon) {
            c.icon_in(
                i,
                IRect::new(icon_r.x, mid - th.line_h / 2, th.icon, th.line_h),
                tint,
            );
        }
        let fg = if tint == th.secondary {
            th.secondary
        } else {
            th.fg
        };
        let text_box = IRect::new(text_r.x, band.y + pad, text_w, lines * th.line_h);
        c.text_wrapped(f, text_box, &text, fg, HAlign::Left, th.line_h);
        if let Some(dbm) = signal {
            let (w, h) = bars_size(th);
            draw_bars(
                c,
                th,
                IRect::new(text_r.right() - w, mid - h / 2, w, h),
                dbm,
                th.fg,
            );
        }
        c.hline(band.x, band.bottom() - 1, band.w, th.border);
        rest
    }

    fn draw_list(&mut self, cx: &Cx, c: &mut Canvas, body: IRect, rows: &[Row]) {
        let th = cx.th;
        let w = &cx.st.network.wifi;
        let lines = lines(w, rows);
        let height = |l: &Line| line_h(th, l);
        let current = if th.touch() {
            None
        } else {
            Some(self.current(rows))
        };
        if let Some(i) = current {
            self.index = i;
        }
        if th.touch() {
            self.list_h = body.h;
            self.st.stop_at(last_line(th, &lines, body.h));
        } else {
            // Scroll so that the highlighted row is in view, with its
            // group's heading when there is room, and no room is left
            // below the end.
            let sel = lines
                .iter()
                .position(|l| Some(*l) == current.map(Line::Row))
                .unwrap_or(0);
            let first = if sel > 0 && matches!(lines[sel - 1], Line::Heading(_)) {
                sel - 1
            } else {
                sel
            };
            let top = &mut self.st.top;
            *top = (*top).min(first).min(lines.len().saturating_sub(1));
            while *top < sel && lines[*top..=sel].iter().map(height).sum::<i32>() > body.h {
                *top += 1;
            }
            while *top > 0 && lines[*top - 1..].iter().map(height).sum::<i32>() <= body.h {
                *top -= 1;
            }
        }
        let total: i32 = lines.iter().map(height).sum();
        let width = if total > body.h {
            body.w - th.scroll_w
        } else {
            body.w
        };
        let old = c.push_clip(body);
        let st = self.st;
        for (k, y) in widgets::rows_shown(body, &st, lines.len(), |k| height(&lines[k])) {
            let r = IRect::new(body.x, y, width, height(&lines[k]));
            // Gray lists show whole lines only, as the menus do.
            if th.gray && r.bottom() > body.bottom() {
                break;
            }
            match lines[k] {
                Line::Heading(text) => {
                    let small = th.font(Font::Small);
                    let descent = small.height() - small.ascent as i32;
                    c.text(
                        small,
                        r.x + th.title_pad,
                        r.bottom() - descent - if th.gray { 1 } else { th.px(6) },
                        text,
                        th.secondary,
                    );
                }
                Line::Note(text) => {
                    c.text_in(
                        th.font(Font::Normal),
                        r.inset_xy(th.title_pad, 0),
                        text,
                        th.secondary,
                        HAlign::Left,
                    );
                }
                Line::Row(i) => {
                    if th.touch() {
                        c.hit(
                            r,
                            Hit::Row {
                                list: 0,
                                row: i as u32,
                            },
                        );
                    }
                    draw_row(cx, c, r, rows[i], Some(i) == current);
                }
            }
        }
        c.restore_clip(old);
        let before: i32 = lines[..st.top].iter().map(height).sum();
        widgets::scroll_bar(c, th, body, total, body.h, before + st.drag);
    }
}

/// The size of the signal bars.
fn bars_size(th: &Theme) -> (i32, i32) {
    if th.gray {
        (11, 8)
    } else {
        (th.px(20), th.px(14))
    }
}

/// The signal bars of `dbm` in `r`: four bars, each taller than the last,
/// as many lit as the signal is strong.
fn draw_bars(c: &mut Canvas, th: &Theme, r: IRect, dbm: i16, fg: Rgb) {
    let n = BARS.len() as i32;
    let gap = if th.gray { 1 } else { th.px(2) };
    let w = (r.w - gap * (n - 1)) / n;
    let lit = bars(dbm) as i32;
    for i in 0..n {
        let h = r.h * (i + 1) / n;
        let bar = IRect::new(r.x + i * (w + gap), r.bottom() - h, w, h);
        c.fill(bar, if i < lit { fg } else { mix(th.bg, fg, 2) });
    }
}

/// A row of the list in `r`: the lock of a secured network, the name, its
/// state, and its signal.  (Touch: the state under the name.)
fn draw_row(cx: &Cx, c: &mut Canvas, r: IRect, row: Row, selected: bool) {
    let th = cx.th;
    let w = &cx.st.network.wifi;
    if selected {
        c.fill(
            if th.gray {
                r
            } else {
                IRect { h: r.h - 1, ..r }
            },
            th.sel_bg,
        );
    }
    let fg = if selected { th.sel_fg } else { th.fg };
    let (state, tint): (&str, Rgb) = match row {
        Row::Saved(s, _) if matches!(&w.status, WifiStatus::Connected { ssid, .. } if *ssid == s.ssid) => {
            (tr::WIFI_CONNECTED, th.good)
        }
        Row::Saved(s, _) if matches!(&w.status, WifiStatus::Connecting { ssid } if *ssid == s.ssid) => {
            (tr::WIFI_CONNECTING, th.accent)
        }
        Row::Saved(s, _) if matches!(&w.status, WifiStatus::Failed { ssid, .. } if *ssid == s.ssid) => {
            (tr::WIFI_FAILED, th.warn)
        }
        Row::Saved(_, None) => (tr::WIFI_OUT_OF_RANGE, th.secondary),
        Row::Found(a) if a.security == WifiSecurity::Unsupported => {
            (tr::WIFI_UNSUPPORTED, th.secondary)
        }
        _ => ("", th.secondary),
    };
    let name_fg = if row.choosable() || selected {
        fg
    } else {
        th.secondary
    };
    let (icon, rest) = r.split_left(th.icon + 2 * th.pad);
    let rest = IRect {
        w: rest.w - th.pad,
        ..rest
    };
    let name = match row {
        Row::Hidden => tr::WIFI_ADD_HIDDEN,
        r => r.key(),
    };
    if row.security() != WifiSecurity::Open
        && let Some(i) = th.icon("lock")
    {
        c.icon_in(i, icon, if selected { fg } else { th.secondary });
    }
    // The signal at the right end.
    let (bw, bh) = bars_size(th);
    let mut right = rest.right();
    if let Some(dbm) = row.signal() {
        draw_bars(
            c,
            th,
            IRect::new(right - bw, r.y + (r.h - bh) / 2, bw, bh),
            dbm,
            if selected { fg } else { th.fg },
        );
        right -= bw + th.pad * 2;
    }
    let text = IRect {
        w: right - rest.x,
        ..rest
    };
    let dim = if selected || th.gray { fg } else { tint };
    if state.is_empty() {
        c.text_in(th.font(Font::Normal), text, name, name_fg, HAlign::Left);
    } else if th.touch() {
        let (top, under) = text.split_top(r.h / 2 + th.px(4));
        c.text_in(
            th.font(Font::Normal),
            IRect {
                y: top.bottom() - th.line_h,
                h: th.line_h,
                ..top
            },
            name,
            name_fg,
            HAlign::Left,
        );
        c.text_in(
            th.font(Font::Small),
            IRect {
                h: th.line_h,
                ..under
            },
            state,
            dim,
            HAlign::Left,
        );
    } else {
        widgets::key_value(c, th, text, name, state, name_fg, dim);
    }
    if !th.gray {
        c.hline(r.x + th.px(16), r.bottom() - 1, r.w - th.px(24), th.border);
    }
}

impl Screen for WifiScreen {
    fn title_bar(&self, _cx: &Cx) -> Option<String> {
        Some(tr::WIFI.into())
    }
    fn draw_in_title_bar(&mut self, cx: &Cx, c: &mut Canvas, free: IRect) {
        let w = &cx.st.network.wifi;
        if w.present && w.scanning {
            bluetooth::searching(c, cx.th, free, cx.now_ms, tr::WIFI_SCANNING);
        }
    }
    fn name(&self) -> String {
        "wifi".into()
    }

    fn enter(&mut self, cx: &Cx) {
        if !self.opened {
            self.opened = true;
            let w = &cx.st.network.wifi;
            if w.present && !w.scanning {
                cx.post(Command::WifiScan);
            }
        }
    }

    fn softkeys(&self, cx: &Cx) -> Vec<Soft> {
        // Touch: the rows are touched, and the scan has the button across
        // the bottom.
        if cx.th.touch() {
            return Vec::new();
        }
        let n = &cx.st.network;
        let blank = || soft(0, "");
        if !n.wifi.present {
            return Vec::new();
        }
        let scan = if n.wifi.scanning {
            blank()
        } else {
            soft(SK_SCAN, tr::WIFI_SCAN)
        };
        let rows = rows(&n.wifi);
        match rows[self.current(&rows)] {
            Row::Saved(s, _) if can_connect(n, &s.ssid) => vec![
                soft(SK_CHOOSE, tr::SELECT),
                scan,
                soft(SK_CONNECT, tr::CONNECT),
            ],
            Row::Saved(..) | Row::Hidden => vec![soft(SK_CHOOSE, tr::SELECT), scan],
            Row::Found(a) if a.security == WifiSecurity::Unsupported => vec![blank(), scan],
            Row::Found(_) => vec![soft(SK_CHOOSE, tr::WIFI_JOIN), scan],
        }
    }

    fn softkey(&mut self, cx: &Cx, id: u32) -> Nav {
        let n = &cx.st.network;
        if !n.wifi.present {
            return Nav::Stay;
        }
        let rows = rows(&n.wifi);
        let row = rows[self.current(&rows)];
        match (id, row) {
            (SK_CHOOSE, row) => return self.choose(cx, row),
            (SK_SCAN, _) if !n.wifi.scanning => cx.post(Command::WifiScan),
            (SK_CONNECT, Row::Saved(s, _)) if can_connect(n, &s.ssid) => {
                cx.post(Command::WifiConnect {
                    ssid: s.ssid.clone(),
                })
            }
            _ => {}
        }
        Nav::Stay
    }

    fn key(&mut self, cx: &Cx, key: Key) -> Nav {
        let w = &cx.st.network.wifi;
        match key {
            Key::Up | Key::Down if w.present => {
                let rows = rows(w);
                let mut st = ListState {
                    selected: self.current(&rows),
                    ..Default::default()
                };
                st.step(if key == Key::Up { -1 } else { 1 }, rows.len(), true);
                self.highlight(&rows, st.selected);
                Nav::Stay
            }
            Key::Select | Key::Right if w.present => self.softkey(cx, SK_CHOOSE),
            Key::Cancel | Key::Left => Nav::Pop,
            Key::Up | Key::Down | Key::Select | Key::Right => Nav::Stay,
            _ => Nav::Ignored,
        }
    }

    fn tap(&mut self, cx: &Cx, hit: Hit, _x: i32, _y: i32) -> Nav {
        let Hit::Row { row, .. } = hit else {
            return Nav::Ignored;
        };
        let w = &cx.st.network.wifi;
        let rows = rows(w);
        let Some(r) = rows.get(row as usize).copied() else {
            return Nav::Stay;
        };
        self.highlight(&rows, row as usize);
        self.choose(cx, r)
    }

    fn drag(&mut self, cx: &Cx, _from: Option<Hit>, _dx: i32, dy: i32) -> Nav {
        let w = &cx.st.network.wifi;
        let lines = lines(w, &rows(w));
        let last = last_line(cx.th, &lines, self.list_h);
        self.st.stop_at(last);
        self.st.drag_by(dy, last, |k| line_h(cx.th, &lines[k]));
        Nav::Stay
    }

    fn draw(&mut self, cx: &Cx, c: &mut Canvas, mut body: IRect) {
        let th = cx.th;
        let w = &cx.st.network.wifi;
        c.fill(body, th.bg);
        if !w.present {
            let (text, hint) = if th.touch() {
                (tr::WIFI_UNAVAILABLE, tr::WIFI_UNAVAILABLE_HINT)
            } else {
                (tr::WIFI_UNAVAILABLE, "")
            };
            return bluetooth::message(c, th, body, text, hint);
        }
        if th.touch() {
            let (rest, buttons) = menus::bottom_buttons(th, body, 1);
            let (text, hit) = if w.scanning {
                (tr::WIFI_SCANNING_BUTTON, Hit::Nothing)
            } else {
                (tr::WIFI_SCAN_NETWORKS, Hit::Soft(SK_SCAN))
            };
            widgets::button_styled(
                c,
                th,
                buttons[0],
                text,
                widgets::ButtonStyle::Secondary,
                hit,
            );
            body = rest;
        }
        let list = self.draw_status(cx, c, body);
        let rows = rows(w);
        self.draw_list(cx, c, widgets::body_rows(th, list), &rows);
    }

    fn deadline(&self, cx: &Cx) -> Option<u64> {
        cx.st
            .network
            .wifi
            .scanning
            .then(|| bluetooth::pulse_deadline(cx.now_ms))
    }
}

// ------------------------------------------------------------ saved network

/// A saved network's screen: its state, Connect now, its passphrase (a
/// local secured one), its IP settings, and Forget (a local one) or
/// whence it came (a provisioned one).  The screen goes once the network
/// is no longer saved.
pub(crate) fn saved_screen(ssid: String) -> Box<dyn Screen> {
    let name = ssid.clone();
    let menu = Menu::boxed("wifi-network", ssid.clone(), move |cx| {
        match saved(&cx.st.network.wifi, &name) {
            Some(s) => saved_items(cx, s),
            None => Vec::new(),
        }
    });
    Box::new(SavedScreen { ssid, menu })
}

struct SavedScreen {
    ssid: String,
    menu: Box<dyn Screen>,
}

impl SavedScreen {
    fn gone(&self, cx: &Cx) -> bool {
        saved(&cx.st.network.wifi, &self.ssid).is_none()
    }
}

fn saved_items(cx: &Cx, s: &WifiSaved) -> Vec<Item> {
    let n = &cx.st.network;
    let state = match &n.wifi.status {
        // The small gray screen has no room for the dBm.
        WifiStatus::Connected {
            ssid, signal_dbm, ..
        } if *ssid == s.ssid && cx.th.skin == Skin::SmallGray => {
            format!(
                "{} \u{2013} {}",
                tr::WIFI_CONNECTED,
                signal_word(*signal_dbm)
            )
        }
        WifiStatus::Connected {
            ssid, signal_dbm, ..
        } if *ssid == s.ssid => format!(
            "{} \u{2013} {}",
            tr::WIFI_CONNECTED,
            signal_text(*signal_dbm)
        ),
        WifiStatus::Connecting { ssid } if *ssid == s.ssid => tr::WIFI_CONNECTING.into(),
        WifiStatus::Failed { ssid, failure } if *ssid == s.ssid => failure_text(failure),
        _ => tr::BT_NOT_CONNECTED.into(),
    };
    let mut v = vec![Item::new(tr::STATUS, |_| Nav::Stay).value(state)];
    let ssid = s.ssid.clone();
    if can_connect(n, &s.ssid) {
        let ssid = ssid.clone();
        v.push(Item::new(tr::WIFI_CONNECT_NOW, move |cx| {
            cx.post(Command::WifiConnect { ssid: ssid.clone() });
            Nav::Stay
        }));
    }
    let local = s.source == WifiSource::Local;
    if local && s.security == WifiSecurity::Wpa2Personal {
        let (ssid, hidden, ipv4) = (ssid.clone(), s.hidden, s.ipv4.clone());
        v.push(Item::new(tr::WIFI_CHANGE_PASSPHRASE, move |_| {
            Nav::Push(passphrase_entry(ssid.clone(), hidden, ipv4.clone()))
        }));
    }
    let addressing = if matches!(s.ipv4, WifiIpv4::Dhcp) {
        tr::DHCP
    } else {
        tr::STATIC
    };
    let draft = IpDraft::new(s, n);
    v.push(
        Item::new(tr::WIFI_IP_SETTINGS, move |_| {
            Nav::Push(ip_menu(ssid.clone(), draft.clone(), !local))
        })
        .value(addressing),
    );
    if !local {
        v.push(Item::new(tr::WIFI_FROM_SERVER, |_| Nav::Stay));
        return v;
    }
    let forget = Item::new(tr::WIFI_FORGET, forget_action(s.ssid.clone())).destructive();
    // Touch: apart from the rest.
    if cx.th.touch() {
        v.push(Item::new("", |_| Nav::Stay));
    }
    v.push(forget);
    v
}

fn forget_action(ssid: String) -> impl Fn(&Cx) -> Nav + Send + 'static {
    move |cx| {
        let a = menus::Ask {
            question: format!("{} {ssid}?", tr::BT_FORGET),
            title: tr::WIFI_FORGET_TITLE,
            sentence: format!("{ssid} {}", tr::WIFI_FORGET_SENTENCE),
            action: tr::BT_FORGET,
            destructive: true,
        };
        let ssid = ssid.clone();
        Nav::Push(menus::ask(cx, a, move |cx| {
            cx.post(Command::WifiForget { ssid: ssid.clone() });
            Nav::Pop
        }))
    }
}

impl Screen for SavedScreen {
    fn title_bar(&self, cx: &Cx) -> Option<String> {
        self.menu.title_bar(cx)
    }
    fn name(&self) -> String {
        self.menu.name()
    }
    fn softkeys(&self, cx: &Cx) -> Vec<Soft> {
        self.menu.softkeys(cx)
    }
    fn softkey(&mut self, cx: &Cx, id: u32) -> Nav {
        self.menu.softkey(cx, id)
    }
    fn key(&mut self, cx: &Cx, key: Key) -> Nav {
        self.menu.key(cx, key)
    }
    fn tap(&mut self, cx: &Cx, hit: Hit, x: i32, y: i32) -> Nav {
        self.menu.tap(cx, hit, x, y)
    }
    fn drag(&mut self, cx: &Cx, from: Option<Hit>, dx: i32, dy: i32) -> Nav {
        self.menu.drag(cx, from, dx, dy)
    }
    fn draw(&mut self, cx: &Cx, c: &mut Canvas, area: IRect) {
        self.menu.draw(cx, c, area);
    }
    fn deadline(&self, cx: &Cx) -> Option<u64> {
        // Forgotten (here or elsewhere): back to the list.
        self.gone(cx).then_some(cx.now_ms)
    }
    fn tick(&mut self, cx: &Cx) -> Nav {
        if self.gone(cx) { Nav::Pop } else { Nav::Stay }
    }
}

// ------------------------------------------------------------- IP settings

/// The IP settings of a saved network as they are edited, saved together.
#[derive(Clone, Debug, Default)]
struct IpDraft {
    dhcp: bool,
    address: String,
    mask: String,
    gateway: String,
    dns: [String; 2],
}

impl IpDraft {
    /// The settings of `s`; for one on DHCP, the addresses it has now if
    /// it is the network joined, as a start for static ones.
    fn new(s: &WifiSaved, n: &Network) -> IpDraft {
        let ip = |a: Option<&Ipv4Addr>| a.map(|a| a.to_string()).unwrap_or_default();
        match &s.ipv4 {
            WifiIpv4::Static {
                address,
                prefix_len,
                gateway,
                dns,
            } => IpDraft {
                dhcp: false,
                address: address.to_string(),
                mask: menus::prefix_to_mask(*prefix_len),
                gateway: ip(gateway.as_ref()),
                dns: [ip(dns.first()), ip(dns.get(1))],
            },
            WifiIpv4::Dhcp
                if n.uplink == Uplink::Wifi
                    && joined(&n.wifi, &s.ssid)
                    && n.ipv4.address.is_some() =>
            {
                let v4 = n.dns.iter().filter_map(|a| match a {
                    std::net::IpAddr::V4(a) => Some(*a),
                    std::net::IpAddr::V6(_) => None,
                });
                let dns: Vec<Ipv4Addr> = v4.collect();
                IpDraft {
                    dhcp: true,
                    address: ip(n.ipv4.address.as_ref()),
                    mask: menus::prefix_to_mask(n.ipv4.prefix_len),
                    gateway: ip(n.ipv4.gateway.as_ref()),
                    dns: [ip(dns.first()), ip(dns.get(1))],
                }
            }
            WifiIpv4::Dhcp => IpDraft {
                dhcp: true,
                ..Default::default()
            },
        }
    }

    /// The settings to save, if they are whole: a static address needs an
    /// address and a mask, and every address typed has to be one.
    fn ipv4(&self) -> Option<WifiIpv4> {
        if self.dhcp {
            return Some(WifiIpv4::Dhcp);
        }
        let opt = |s: &str| -> Option<Option<Ipv4Addr>> {
            let s = s.trim();
            if s.is_empty() {
                Some(None)
            } else {
                s.parse().ok().map(Some)
            }
        };
        let address = opt(&self.address)??;
        let prefix_len = mask_to_prefix(self.mask.trim())?;
        let gateway = opt(&self.gateway)?;
        let mut dns = Vec::new();
        for d in &self.dns {
            dns.extend(opt(d)?);
        }
        Some(WifiIpv4::Static {
            address,
            prefix_len,
            gateway,
            dns,
        })
    }
}

/// The prefix length of a subnet mask (`255.255.255.0`: 24).
fn mask_to_prefix(mask: &str) -> Option<u8> {
    let bits = u32::from(mask.parse::<Ipv4Addr>().ok()?);
    let n = bits.leading_ones();
    (bits.checked_shl(n).unwrap_or(0) == 0).then_some(n as u8)
}

/// The IP settings of the saved network `ssid`, edited from `draft` and
/// saved by the last item.  `locked`: the provisioning server set them,
/// and they are shown only.
fn ip_menu(ssid: String, draft: IpDraft, locked: bool) -> Box<dyn Screen> {
    let draft = Arc::new(Mutex::new(draft));
    Menu::boxed("wifi-ip", tr::WIFI_IP_SETTINGS, move |_| {
        let d = draft.lock().unwrap_or_else(|p| p.into_inner()).clone();
        let dhcp = d.dhcp;
        let toggle = draft.clone();
        let mut v = vec![
            Item::new(tr::ADDRESSING, move |_| {
                if !locked {
                    let mut d = toggle.lock().unwrap_or_else(|p| p.into_inner());
                    d.dhcp = !d.dhcp;
                }
                Nav::Stay
            })
            .value(if dhcp { tr::DHCP } else { tr::STATIC }),
        ];
        if !dhcp {
            type Field = fn(&mut IpDraft) -> &mut String;
            let fields: [(&'static str, Field); 5] = [
                (tr::IP_ADDRESS, |d| &mut d.address),
                (tr::SUBNET_MASK, |d| &mut d.mask),
                (tr::GATEWAY, |d| &mut d.gateway),
                (tr::DNS1, |d| &mut d.dns[0]),
                (tr::DNS2, |d| &mut d.dns[1]),
            ];
            for (label, field) in fields {
                let value = field(&mut d.clone()).clone();
                let draft = draft.clone();
                v.push(
                    Item::new(label, move |_| {
                        if locked {
                            return Nav::Stay;
                        }
                        let current =
                            field(&mut draft.lock().unwrap_or_else(|p| p.into_inner())).clone();
                        let draft = draft.clone();
                        Nav::Push(EditScreen::boxed(
                            "wifi-ip-edit",
                            label,
                            &current,
                            InputMode::Numeric,
                            move |_, text| {
                                *field(&mut draft.lock().unwrap_or_else(|p| p.into_inner())) =
                                    text.trim().to_string();
                                Nav::Pop
                            },
                        ))
                    })
                    .value(value),
                );
            }
        }
        if locked {
            v.push(Item::new(tr::WIFI_FROM_SERVER, |_| Nav::Stay));
            return v;
        }
        let ipv4 = d.ipv4();
        let ssid = ssid.clone();
        let save = Item::new(tr::SAVE, move |cx| {
            let (Some(ipv4), Some(s)) = (ipv4.clone(), saved(&cx.st.network.wifi, &ssid)) else {
                return Nav::Stay;
            };
            cx.post(Command::WifiSave {
                ssid: s.ssid.clone(),
                security: s.security,
                passphrase: None,
                hidden: s.hidden,
                ipv4,
            });
            Nav::Pop
        });
        v.push(if d.ipv4().is_some() {
            save
        } else {
            save.value(tr::WIFI_CHECK_ADDRESSES)
        });
        v
    })
}

// ---------------------------------------------------------- hidden network

/// A hidden network as it is typed in.
#[derive(Clone, Debug)]
struct HiddenDraft {
    ssid: String,
    secured: bool,
    passphrase: String,
}

impl HiddenDraft {
    /// What keeps it from being joined, if anything.
    fn problem(&self) -> Option<&'static str> {
        if self.ssid.is_empty() || self.ssid.len() > SSID_MAX {
            Some(tr::WIFI_NAME_NEEDED)
        } else if self.secured && !passphrase_ok(&self.passphrase) {
            Some(tr::WIFI_CHECK_PASSPHRASE)
        } else {
            None
        }
    }
}

/// The form of a hidden network: its name, its security, its passphrase,
/// and the item that joins it.
fn hidden_form() -> Box<dyn Screen> {
    let draft = Arc::new(Mutex::new(HiddenDraft {
        ssid: String::new(),
        secured: true,
        passphrase: String::new(),
    }));
    let edit = |draft: &Arc<Mutex<HiddenDraft>>,
                title: &'static str,
                mode: InputMode,
                field: fn(&mut HiddenDraft) -> &mut String| {
        let draft = draft.clone();
        move |_: &Cx| {
            let current = field(&mut draft.lock().unwrap_or_else(|p| p.into_inner())).clone();
            let draft = draft.clone();
            Nav::Push(EditScreen::boxed(
                "wifi-hidden-edit",
                title,
                &current,
                mode,
                move |_, text| {
                    *field(&mut draft.lock().unwrap_or_else(|p| p.into_inner())) = text.to_string();
                    Nav::Pop
                },
            ))
        }
    };
    Menu::boxed("wifi-hidden", tr::WIFI_ADD_HIDDEN, move |_| {
        let d = draft.lock().unwrap_or_else(|p| p.into_inner()).clone();
        let toggle = draft.clone();
        let mut v = vec![
            Item::new(
                tr::WIFI_NAME,
                edit(&draft, tr::WIFI_NAME, InputMode::Text, |d| &mut d.ssid),
            )
            .value(d.ssid.clone()),
            Item::new(tr::WIFI_SECURITY, move |_| {
                let mut d = toggle.lock().unwrap_or_else(|p| p.into_inner());
                d.secured = !d.secured;
                Nav::Stay
            })
            .value(if d.secured {
                tr::WIFI_WPA2
            } else {
                tr::WIFI_OPEN
            }),
        ];
        if d.secured {
            let shown = if d.passphrase.is_empty() {
                tr::WIFI_NOT_SET.to_string()
            } else {
                "\u{2022}".repeat(d.passphrase.chars().count())
            };
            v.push(
                Item::new(
                    tr::WIFI_PASSPHRASE,
                    edit(&draft, tr::WIFI_PASSPHRASE, InputMode::Password, |d| {
                        &mut d.passphrase
                    }),
                )
                .value(shown),
            );
        }
        let problem = d.problem();
        let join = Item::new(tr::WIFI_JOIN_NETWORK, move |cx| {
            if d.problem().is_some() {
                return Nav::Stay;
            }
            cx.post(Command::WifiSave {
                ssid: d.ssid.clone(),
                security: if d.secured {
                    WifiSecurity::Wpa2Personal
                } else {
                    WifiSecurity::Open
                },
                passphrase: d.secured.then(|| d.passphrase.clone()),
                hidden: true,
                ipv4: WifiIpv4::Dhcp,
            });
            Nav::Pop
        });
        v.push(match problem {
            Some(p) => join.value(p),
            None => join,
        });
        v
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The labels of the items of the saved network `Home`'s screen.
    fn saved_labels(source: WifiSource, uplink: Uplink) -> Vec<String> {
        let model = Model::D65;
        let store = Store::new(model);
        store.update::<Network, _>(|n| {
            n.uplink = uplink;
            n.wifi.present = true;
            n.wifi.saved = vec![WifiSaved {
                ssid: "Home".into(),
                security: WifiSecurity::Wpa2Personal,
                source,
                ..Default::default()
            }];
        });
        let st = store.snapshot();
        let cfg = UiConfig::default();
        let cx = Cx {
            store: &store,
            st: &st,
            th: Theme::for_model(model),
            model,
            cfg: &cfg,
            now_ms: 0,
            unix: 0,
            off_hook: false,
            idle_view: None,
            line_page: 0,
        };
        saved_items(&cx, &st.network.wifi.saved[0])
            .into_iter()
            .map(|i| i.label)
            .collect()
    }

    #[test]
    fn only_a_local_network_is_forgotten_and_only_wifi_connects() {
        let local = saved_labels(WifiSource::Local, Uplink::Wifi);
        assert!(
            local.iter().any(|l| l == tr::WIFI_FORGET)
                && local.iter().any(|l| l == tr::WIFI_CHANGE_PASSPHRASE)
        );
        assert!(!local.iter().any(|l| l == tr::WIFI_FROM_SERVER));
        let provisioned = saved_labels(WifiSource::Provisioned, Uplink::Wifi);
        assert!(
            !provisioned
                .iter()
                .any(|l| l == tr::WIFI_FORGET || l == tr::WIFI_CHANGE_PASSPHRASE)
        );
        assert!(provisioned.iter().any(|l| l == tr::WIFI_FROM_SERVER));
        assert!(local.iter().any(|l| l == tr::WIFI_CONNECT_NOW));
        assert!(
            !saved_labels(WifiSource::Local, Uplink::Ethernet)
                .iter()
                .any(|l| l == tr::WIFI_CONNECT_NOW)
        );
    }

    #[test]
    fn masks_and_prefixes() {
        assert_eq!(mask_to_prefix("255.255.255.0"), Some(24));
        assert_eq!(mask_to_prefix("255.255.240.0"), Some(20));
        assert_eq!(mask_to_prefix("0.0.0.0"), Some(0));
        assert_eq!(mask_to_prefix("255.255.255.255"), Some(32));
        assert_eq!(mask_to_prefix("255.0.255.0"), None);
        assert_eq!(mask_to_prefix("24"), None);
    }

    #[test]
    fn passphrases() {
        assert!(!passphrase_ok("short"));
        assert!(passphrase_ok("eight ch"));
        assert!(!passphrase_ok(&"x".repeat(64)));
        assert!(passphrase_ok(&"a1".repeat(32)));
        assert!(!passphrase_ok("caf\u{e9} au lait"));
    }

    #[test]
    fn a_static_address_needs_an_address_and_a_mask() {
        let mut d = IpDraft {
            dhcp: false,
            ..Default::default()
        };
        assert_eq!(d.ipv4(), None);
        d.address = "10.0.0.9".into();
        assert_eq!(d.ipv4(), None);
        d.mask = "255.255.255.0".into();
        let want = WifiIpv4::Static {
            address: Ipv4Addr::new(10, 0, 0, 9),
            prefix_len: 24,
            gateway: None,
            dns: vec![],
        };
        assert_eq!(d.ipv4(), Some(want));
        d.dns[1] = "10.0.0.1".into();
        d.gateway = "10.0.0".into();
        assert_eq!(d.ipv4(), None);
        d.gateway = "10.0.0.1".into();
        let want = WifiIpv4::Static {
            address: Ipv4Addr::new(10, 0, 0, 9),
            prefix_len: 24,
            gateway: Some(Ipv4Addr::new(10, 0, 0, 1)),
            dns: vec![Ipv4Addr::new(10, 0, 0, 1)],
        };
        assert_eq!(d.ipv4(), Some(want));
    }
}
