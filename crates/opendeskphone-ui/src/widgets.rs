//! Drawing and editing helpers shared by the native screens and the app
//! view renderer.

use crate::appview::{Font, InputMode};
use crate::gfx::{Canvas, HAlign, IRect, Rgb};
use crate::multitap::{MultiTap, Tap};
use crate::skin::Theme;
use crate::touch::Hit;
use opendeskphone_state::Key;

/// Selection and scroll position of a list.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ListState {
    pub selected: usize,
    pub top: usize,
    /// On the touch skin, the list is scrolled this many pixels past the
    /// top of row `top` ([`ListState::drag`]).
    pub drag: i32,
    /// On the touch skin, this is how many whole rows the list showed when
    /// it was last drawn.
    pub visible: usize,
}

impl ListState {
    /// Moves the selection by `delta` among `len` rows, wrapping if asked.
    /// Returns whether it moved.
    pub fn step(&mut self, delta: i32, len: usize, wrap: bool) -> bool {
        if len == 0 {
            self.selected = 0;
            return false;
        }
        let old = self.selected.min(len - 1);
        let new = old as i32 + delta;
        let new = if wrap {
            new.rem_euclid(len as i32)
        } else {
            new.clamp(0, len as i32 - 1)
        } as usize;
        self.selected = new;
        new != old
    }

    /// On the touch skin, a finger dragged the list `dy` pixels, in rows of
    /// `row_h` pixels.  Up is negative: the rows follow the finger, so the
    /// list scrolls down.  The list moves as far as the finger did, by the
    /// pixel: whole rows go into `top`, and the pixels left over, always
    /// fewer than a row's, go into `drag`.  The list stops at its ends with
    /// `drag` at 0, at its first row and where its last row is the last of
    /// the [`ListState::visible`] rows, and a drag back moves it at once.
    /// Nothing moves on, or snaps to a row, when the finger is lifted.
    /// This returns whether the list moved.
    pub fn drag(&mut self, dy: i32, row_h: i32, len: usize) -> bool {
        self.drag_by(dy, len.saturating_sub(self.visible.max(1)), |_| row_h)
    }

    /// This is [`ListState::drag`] for rows of different heights, where
    /// row `i` is `h(i)` pixels high and row `last` is at the top of the
    /// list at its end.
    pub fn drag_by(&mut self, dy: i32, last: usize, h: impl Fn(usize) -> i32) -> bool {
        let h = |i| h(i).max(1);
        let before = (self.top, self.drag);
        self.drag -= dy;
        while self.drag < 0 && self.top > 0 {
            self.top -= 1;
            self.drag += h(self.top);
        }
        while self.top < last && self.drag >= h(self.top) {
            self.drag -= h(self.top);
            self.top += 1;
        }
        self.drag = self.drag.max(0);
        self.stop_at(last);
        (self.top, self.drag) != before
    }

    /// The list's end is where row `last` is at its top, and this keeps the
    /// list from scrolling past it.
    pub fn stop_at(&mut self, last: usize) {
        if self.top >= last {
            (self.top, self.drag) = (last, 0);
        }
    }

    /// The list has `len` rows, of which `visible` show at once, and this
    /// keeps it within them.
    pub fn scroll_within(&mut self, len: usize, visible: usize) {
        self.visible = visible.max(1);
        self.stop_at(len.saturating_sub(self.visible));
    }

    /// Touch: clamps to `len` rows without scrolling to the selection
    /// (the finger scrolls; nothing follows a cursor).
    pub fn settle_touch(&mut self, len: usize, visible: usize) {
        self.selected = self.selected.min(len.saturating_sub(1));
        self.scroll_within(len, visible);
    }

    /// Clamps to `len` rows and scrolls so the selection is within the
    /// `visible` rows.
    pub fn settle(&mut self, len: usize, visible: usize) {
        let visible = visible.max(1);
        self.selected = self.selected.min(len.saturating_sub(1));
        if self.selected < self.top {
            self.top = self.selected;
        }
        if self.selected >= self.top + visible {
            self.top = self.selected + 1 - visible;
        }
        self.top = self.top.min(len.saturating_sub(visible));
    }
}

/// A vertical scroll bar on the right edge of `r`.
pub fn scroll_bar(c: &mut Canvas, th: &Theme, r: IRect, total: i32, visible: i32, pos: i32) {
    if total <= visible || r.h <= 0 {
        return;
    }
    let track = IRect::new(r.right() - th.scroll_w, r.y, th.scroll_w, r.h);
    if !th.gray {
        c.fill(track, th.border);
    } else {
        c.vline(track.x, track.y, track.h, th.border);
    }
    // A long list's sizes in pixels, multiplied, are more than an i32
    // holds.
    let h = ((i64::from(r.h) * i64::from(visible) / i64::from(total)) as i32).max(th.px(6));
    let y =
        r.y + (i64::from(r.h - h) * i64::from(pos) / i64::from((total - visible).max(1))) as i32;
    let thumb = IRect::new(track.x + 1, y, th.scroll_w - 1, h);
    c.fill(thumb, if th.gray { th.fg } else { th.secondary });
}

/// Each item is a row of `len` that reaches into `r` as `st` scrolls the
/// list, with the row's top.  Row `i` is `h(i)` pixels high.
pub fn rows_shown(
    r: IRect,
    st: &ListState,
    len: usize,
    h: impl Fn(usize) -> i32,
) -> impl Iterator<Item = (usize, i32)> {
    let mut y = r.y - st.drag;
    (st.top..len).map_while(move |i| {
        let at = y;
        y += h(i);
        (at < r.bottom()).then_some((i, at))
    })
}

/// Draws rows of a list.  `draw_row(canvas, rect, index, selected, fg)`
/// paints the content of one row (its background is already painted).
/// Returns the number of visible rows.
///
/// On the touch skin each row shown is a region to touch,
/// [`Hit::Row`] of list 0 ([`list_as`] for another number), and the list
/// does not scroll to its selection: a finger scrolls it
/// ([`ListState::drag`]), and a row scrolled partly out of `r` shows,
/// and is touched, only within `r`.
pub fn list(
    c: &mut Canvas,
    th: &Theme,
    r: IRect,
    len: usize,
    state: &mut ListState,
    row_h: i32,
    focused: bool,
    draw_row: impl FnMut(&mut Canvas, IRect, usize, bool, Rgb),
) -> usize {
    list_as(c, th, r, len, state, row_h, focused, 0, draw_row)
}

/// [`list`], for a screen with more than one list: the rows' regions are
/// [`Hit::Row`] of list `list`.
pub fn list_as(
    c: &mut Canvas,
    th: &Theme,
    r: IRect,
    len: usize,
    state: &mut ListState,
    row_h: i32,
    focused: bool,
    list: u32,
    mut draw_row: impl FnMut(&mut Canvas, IRect, usize, bool, Rgb),
) -> usize {
    let row_h = row_h.max(1);
    let visible = (r.h / row_h).max(1) as usize;
    if th.touch() {
        state.settle_touch(len, visible);
    } else {
        state.settle(len, visible);
    }
    let bar = len > visible;
    let w = if bar { r.w - th.scroll_w } else { r.w };
    let old = c.push_clip(r);
    // The other skins show whole rows only.
    let shown = if th.touch() { len } else { visible };
    for (idx, y) in rows_shown(r, state, len, |_| row_h).take(shown) {
        let rr = IRect::new(r.x, y, w, row_h);
        if th.touch() {
            c.hit(
                rr,
                Hit::Row {
                    list,
                    row: idx as u32,
                },
            );
        }
        let sel = idx == state.selected && focused;
        if sel {
            if th.gray {
                c.fill(rr, th.sel_bg);
            } else {
                c.fill(IRect { h: rr.h - 1, ..rr }, th.sel_bg);
            }
        }
        draw_row(c, rr, idx, sel, if sel { th.sel_fg } else { th.fg });
        if !th.gray {
            // Stock: a hairline under each row.
            c.hline(
                rr.x + th.px(16),
                rr.bottom() - 1,
                rr.w - th.px(24),
                th.border,
            );
        }
    }
    if bar {
        scroll_bar(
            c,
            th,
            r,
            len as i32 * row_h,
            visible as i32 * row_h,
            state.top as i32 * row_h + state.drag,
        );
    }
    c.restore_clip(old);
    visible
}

/// A title bar across `r`: the title, left-aligned.
///
/// On the touch skin the bar is the same on every screen
/// ([`title_buttons`]): the back button at its left, the title after it,
/// and the home button at its right.  On the other skins, the bar ends in
/// an X ([`close_x`]) when `x` says so.  Returns the part of the bar that
/// the buttons and the X leave, which the title begins
/// [`Theme::title_pad`] into.
pub fn title_bar(c: &mut Canvas, th: &Theme, r: IRect, title: &str, x: bool) -> IRect {
    c.fill(r, th.title_bg);
    let r = if th.touch() {
        title_buttons(c, th, r, th.title_fg)
    } else if x {
        close_x(c, th, r, th.title_fg)
    } else {
        r
    };
    let f = th.font(Font::Title);
    // Stock: left-aligned on every skin (x 15 on color, 3 on gray).
    c.text_in(
        f,
        IRect {
            x: r.x + th.title_pad,
            w: r.w - 2 * th.title_pad,
            ..r
        },
        title,
        th.title_fg,
        HAlign::Left,
    );
    r
}

/// The touch skin's buttons of a title bar across `r`, in the color `fg`,
/// for a screen that draws its own title: the back button
/// ([`back_button`]) at the left and the home button ([`home_button`]) at
/// the right, each [`Theme::back_w`] wide.  The first screen (the home
/// screen, or what is in its place) has neither: there is nowhere to go.
/// Returns where the title goes, inset by [`Theme::title_pad`] as
/// [`title_bar`] insets it: a title begins right after the back button.
pub fn title_buttons(c: &mut Canvas, th: &Theme, r: IRect, fg: Rgb) -> IRect {
    if !c.nav().back {
        return r;
    }
    let (back, rest) = r.split_left(th.back_w);
    let (rest, home) = rest.split_right(th.back_w);
    back_button(c, th, back, fg);
    home_button(c, th, home, fg);
    IRect {
        x: rest.x - th.title_pad,
        w: rest.w + 2 * th.title_pad,
        ..rest
    }
}

/// The X at the right end of a title bar across `r`, in the color `fg`.
/// Returns the rest of the bar.
pub fn close_x(c: &mut Canvas, th: &Theme, r: IRect, fg: Rgb) -> IRect {
    let (rest, x) = r.split_right(r.h);
    if let Some(icon) = th.icon("close") {
        c.icon_in(icon, x, fg);
    }
    rest
}

/// The touch skin's back button, in `r`: an arrow, and a region that is
/// [`Key::Cancel`] (which leaves a screen, as the X key does).  For a
/// screen that draws its own title.
pub fn back_button(c: &mut Canvas, th: &Theme, r: IRect, fg: Rgb) {
    if let Some(icon) = th.icon("back").or_else(|| th.icon("left")) {
        c.icon_in(icon, r, fg);
    }
    c.hit(r, Hit::Key(Key::Cancel));
}

/// The touch skin's home button, in `r`: a house, and a region that is
/// [`Hit::Home`] (back to the home screen, past every screen between; a
/// call that is up stays on the screen).
pub fn home_button(c: &mut Canvas, th: &Theme, r: IRect, fg: Rgb) {
    if let Some(icon) = th.icon("home") {
        c.icon_in(icon, r, fg);
    }
    c.hit(r, Hit::Home);
}

/// A button of the touch skin in `r`: a rounded shape in `fill` (with an
/// outline in `edge`, if given) with `label` in `fg` in its middle, and a
/// region that is `hit`.  A label starting with `icon:` draws that icon
/// instead.
pub fn button(
    c: &mut Canvas,
    th: &Theme,
    r: IRect,
    label: &str,
    fill: Rgb,
    edge: Option<Rgb>,
    fg: Rgb,
    hit: Hit,
) {
    let rad = th.px(6);
    match edge {
        Some(edge) => {
            c.fill_round_aa(r, rad, edge);
            c.fill_round_aa(r.inset(2), rad - 2, fill);
        }
        None => c.fill_round_aa(r, rad, fill),
    }
    if let Some(icon) = label.strip_prefix("icon:").and_then(|n| th.icon(n)) {
        c.icon_in(icon, r, fg);
    } else {
        // The smaller font for a label the usual one has no room for.
        let inner = r.inset_xy(th.px(4), 0);
        let f = th.font(Font::Bold);
        let f = if f.width(label) > inner.w {
            th.font(Font::Small)
        } else {
            f
        };
        c.text_in(f, inner, label, fg, HAlign::Center);
    }
    c.hit(r, hit);
}

/// What a button of the touch skin is for, which is how it looks.  The
/// same everywhere: a screen has at most one [`ButtonStyle::Primary`] (or
/// [`ButtonStyle::Call`]) button, green is for calls alone, and red for
/// what ends or destroys something.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ButtonStyle {
    /// One of several things to do: an outline.
    Secondary,
    /// The main thing to do on the screen: filled.
    Primary,
    /// Starts or answers a call: green.
    Call,
    /// Ends a call, declines, erases, or deletes: red.
    Destructive,
    /// A mode that is on (mute, the speaker, Do Not Disturb): filled in
    /// the buttons' label color, with the label in the buttons' own.
    On,
}

impl ButtonStyle {
    /// The fill, the outline (if it has one), and the label's color.
    pub fn colors(self, th: &Theme) -> (Rgb, Option<Rgb>, Rgb) {
        match self {
            ButtonStyle::Secondary => (th.sk_bg, Some(th.sk_edge), th.sk_fg),
            ButtonStyle::Primary => primary(th),
            ButtonStyle::Call => (th.sk_go, None, th.sk_fg),
            ButtonStyle::Destructive => (th.sk_stop, None, th.sk_fg),
            ButtonStyle::On => (th.sk_fg, None, th.sk_bg),
        }
    }
}

/// The hue of a color in degrees, and how saturated it is (0 to 255).
fn hue_sat(c: Rgb) -> (i32, i32) {
    let (r, g, b) = (
        (c >> 16 & 255) as i32,
        (c >> 8 & 255) as i32,
        (c & 255) as i32,
    );
    let (max, min) = (r.max(g).max(b), r.min(g).min(b));
    let d = max - min;
    if d == 0 {
        return (0, 0);
    }
    let hue = if max == r {
        60 * (g - b) / d
    } else if max == g {
        120 + 60 * (b - r) / d
    } else {
        240 + 60 * (r - g) / d
    };
    (hue.rem_euclid(360), d * 255 / max)
}

/// The fill and the label of the main button: the theme's own color (the
/// selection's), unless that could be taken for the green of a call or
/// the red of what destroys (a theme of the woods, or of the desert).
/// Then it is the same color with most of its hue taken out: green and
/// red keep their meaning on every theme.
fn primary(th: &Theme) -> (Rgb, Option<Rgb>, Rgb) {
    let (hue, sat) = hue_sat(th.sel_bg);
    let near = |role: Rgb| {
        let d = (hue - hue_sat(role).0).abs();
        d.min(360 - d) <= 45
    };
    if sat < 100 || !(near(th.sk_go) || near(th.sk_stop)) {
        return (th.sel_bg, None, th.sel_fg);
    }
    let c = th.sel_bg;
    let luma = ((c >> 16 & 255) * 77 + (c >> 8 & 255) * 150 + (c & 255) * 29) >> 8;
    let fill = crate::gfx::mix(c, luma << 16 | luma << 8 | luma, 7);
    let (black, white) = (0x000001, 0xFFFFFF);
    let fg = if crate::skin::contrast(fill, th.sel_fg) >= crate::skin::TEXT_CONTRAST {
        th.sel_fg
    } else if crate::skin::contrast(fill, black) >= crate::skin::contrast(fill, white) {
        black
    } else {
        white
    };
    (fill, None, fg)
}

/// [`button`] in the colors of `style`.
pub fn button_styled(
    c: &mut Canvas,
    th: &Theme,
    r: IRect,
    label: &str,
    style: ButtonStyle,
    hit: Hit,
) {
    let (fill, edge, fg) = style.colors(th);
    button(c, th, r, label, fill, edge, fg, hit);
}

/// The width and height of a [`switch`]: 80 by 48 pixels on the touch
/// skin.
pub fn switch_size(th: &Theme) -> (i32, i32) {
    (th.px(40), th.px(24))
}

/// A switch, for a setting that is on or off (Do Not Disturb, forwarding,
/// an alarm): a track with round ends and a knob at its right when `on`,
/// at its left when not.  It is drawn at the right end of `r`, in the
/// middle of its height, and the rectangle it takes is returned.  It
/// registers no region: the row (or whatever `r` is) is what is touched,
/// and the caller says what a touch does.  The label beside it names the
/// setting, never the state.
pub fn switch(c: &mut Canvas, th: &Theme, r: IRect, on: bool) -> IRect {
    let (w, h) = switch_size(th);
    let track = IRect::new(r.right() - w, r.y + (r.h - h) / 2, w, h);
    let inset = th.px(3);
    let knob = h - 2 * inset;
    if th.gray {
        // (No phone with a gray screen shows one: a frame and a block.)
        c.frame(track, th.fg);
        let x = if on {
            track.right() - inset - knob
        } else {
            track.x + inset
        };
        c.fill(IRect::new(x, track.y + inset, knob, knob), th.fg);
        return track;
    }
    if on {
        // On is a fill in the text's color, as a button that is on.
        c.fill_round_aa(track, h / 2, th.fg);
        c.fill_round_aa(
            IRect::new(track.right() - inset - knob, track.y + inset, knob, knob),
            knob / 2,
            th.bg,
        );
    } else {
        c.fill_round_aa(track, h / 2, th.sk_edge);
        c.fill_round_aa(track.inset(th.scale), h / 2 - th.scale, th.sk_bg);
        c.fill_round_aa(
            IRect::new(track.x + inset, track.y + inset, knob, knob),
            knob / 2,
            th.secondary,
        );
    }
    track
}

/// The softkeys of the touch skin: buttons above the bottom of the screen
/// ([`Theme::soft_button`]), one for each entry, side by side with no
/// place left empty; each button's region is the entry's [`Hit`].  The
/// colors are the softkeys' of the other skins ([`soft_style`]).  The
/// background behind the buttons is the caller's.
pub fn soft_buttons(c: &mut Canvas, th: &Theme, keys: &[(Hit, String)]) {
    for (i, (hit, label)) in keys.iter().enumerate() {
        let style = match soft_style(label) {
            SoftStyle::Normal => ButtonStyle::Secondary,
            SoftStyle::Go => ButtonStyle::Call,
            SoftStyle::Stop => ButtonStyle::Destructive,
        };
        button_styled(c, th, th.soft_button(i, keys.len()), label, style, *hit);
    }
}

/// How a softkey is colored.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SoftStyle {
    Normal,
    /// Answer: green on the color skin.
    Go,
    /// End, ignore, reject: red on the color skin.
    Stop,
}

/// The style the stock firmware gives a native softkey label.
pub fn soft_style(label: &str) -> SoftStyle {
    use crate::strings as tr;
    if label == tr::ANSWER {
        SoftStyle::Go
    } else if [tr::END_CALL, tr::IGNORE, tr::REJECT].contains(&label) {
        SoftStyle::Stop
    } else {
        SoftStyle::Normal
    }
}

/// The four softkeys at the skin's measured positions
/// ([`Theme::softkey_rect`]).  All four shapes are always drawn, as on the
/// stock firmware; an empty label leaves its shape blank.  The background
/// behind the shapes is the caller's.  A label shows as [`softkey_text`]
/// gives it.  A label starting with `icon:` draws that icon instead.
pub fn softkey_bar(c: &mut Canvas, th: &Theme, labels: &[String; 4]) {
    for (i, label) in labels.iter().enumerate() {
        let r = th.softkey_rect(i);
        let (fill, edge) = match soft_style(label) {
            SoftStyle::Normal => (th.sk_bg, Some(th.sk_edge)),
            SoftStyle::Go => (th.sk_go, None),
            SoftStyle::Stop => (th.sk_stop, None),
        };
        c.softkey_shape(r, fill, if th.gray { None } else { edge });
        if label.is_empty() {
            continue;
        }
        // The label sits in the rectangular part, above the point.
        let body = if th.gray {
            IRect {
                y: r.y + 1,
                h: r.h - 1,
                ..r
            }
        } else {
            IRect {
                y: r.y + 2,
                h: r.h - 5,
                ..r
            }
        };
        if let Some(icon) = label.strip_prefix("icon:").and_then(|n| th.icon(n)) {
            c.icon_in(icon, body, th.sk_fg);
        } else {
            let text = body.inset_xy(soft_inset(th), 0);
            let label = softkey_text(th, label, "");
            c.text_in(th.softkey_font(), text, &label, th.sk_fg, HAlign::Center);
        }
    }
}

/// The columns between a softkey's sides and its label.  (On gray the shape
/// is narrow and has no slanted sides.)
fn soft_inset(th: &Theme) -> i32 {
    if th.gray { 1 } else { 4 }
}

/// What the softkey bar shows for `label`, given `short`, a short form of
/// it (empty for none): the first of the label, `short`, and the label
/// with [`crate::strings::SOFTKEY_SHORT`]'s short forms, that fits its key
/// clear of the key's sides; else the last of them, cut to fit.
pub fn softkey_text(th: &Theme, label: &str, short: &str) -> String {
    let f = th.softkey_font();
    let room = th.soft_w - 2 * soft_inset(th);
    let fits = |s: &str| f.width(s) < room;
    if fits(label) {
        return label.to_string();
    }
    if !short.is_empty() && fits(short) {
        return short.to_string();
    }
    let mut short = abbreviate(label);
    if !fits(&short) {
        short.truncate(f.fit(&short, room - 1));
        short.truncate(short.trim_end().len());
    }
    short
}

/// `label` with [`crate::strings::SOFTKEY_SHORT`]'s short forms: of the
/// whole label, or else of its words.
fn abbreviate(label: &str) -> String {
    let short = |s: &str| {
        crate::strings::SOFTKEY_SHORT
            .iter()
            .find(|(long, _)| *long == s)
            .map(|&(_, short)| short)
    };
    match short(label) {
        Some(s) => s.to_string(),
        None => label
            .split(' ')
            .map(|w| short(w).unwrap_or(w))
            .collect::<Vec<_>>()
            .join(" "),
    }
}

/// The loading bar of the boot screen: `permille` of `r` filled.  On the
/// color skin a bar with round, anti-aliased ends; on gray a pixel-fitted
/// outline with a solid fill inside, black and white only.
pub fn loading_bar(c: &mut Canvas, th: &Theme, r: IRect, permille: u32) {
    let p = permille.min(1000) as i32;
    if th.gray {
        // The outline, with its four corner pixels left out.
        c.hline(r.x + 1, r.y, r.w - 2, th.fg);
        c.hline(r.x + 1, r.bottom() - 1, r.w - 2, th.fg);
        c.vline(r.x, r.y + 1, r.h - 2, th.fg);
        c.vline(r.right() - 1, r.y + 1, r.h - 2, th.fg);
        // One pixel of background between the outline and the fill.
        let inner = r.inset(2);
        c.fill(
            IRect::new(inner.x, inner.y, inner.w * p / 1000, inner.h),
            th.fg,
        );
        return;
    }
    let rad = r.h / 2;
    c.fill_round_aa(r, rad, th.load_track);
    // The fill keeps its round ends: it is never shorter than it is tall.
    let w = r.h + (r.w - r.h) * p / 1000;
    if p > 0 {
        c.fill_round_aa(IRect::new(r.x, r.y, w, r.h), rad, th.load_fill);
    }
}

/// A horizontal progress bar.
pub fn progress(c: &mut Canvas, th: &Theme, r: IRect, percent: u32) {
    c.frame(r, if th.gray { th.fg } else { th.border });
    let inner = r.inset(2);
    let w = inner.w * percent.min(100) as i32 / 100;
    c.fill(
        IRect::new(inner.x, inner.y, w, inner.h),
        if th.gray { th.fg } else { th.sel_bg },
    );
}

/// A level meter of `max` segments with `level` lit (volume popups).
pub fn meter(c: &mut Canvas, th: &Theme, r: IRect, level: u32, max: u32) {
    let max = max.max(1) as i32;
    let gap = if th.gray { 1 } else { th.px(3) };
    let seg = (r.w - gap * (max - 1)) / max;
    for i in 0..max {
        let x = r.x + i * (seg + gap);
        let cell = IRect::new(x, r.y, seg, r.h);
        if (i as u32) < level {
            c.fill(cell, if th.gray { th.fg } else { th.sel_bg });
        } else {
            c.frame(cell, if th.gray { th.fg } else { th.border });
        }
    }
}

/// A centered modal box of the given size; returns its inner area.
pub fn modal(c: &mut Canvas, th: &Theme, area: IRect, w: i32, h: i32) -> IRect {
    let w = w.min(area.w - 4);
    let h = h.min(area.h - 2);
    let r = IRect::new(area.x + (area.w - w) / 2, area.y + (area.h - h) / 2, w, h);
    if th.gray {
        c.fill(r, th.bg);
        c.frame(r, th.fg);
        c.frame(r.inset(1), th.fg);
    } else {
        c.fill_round(r.inset(-th.scale), th.px(5), th.sk_edge);
        c.fill_round(r, th.px(4), th.modal_bg);
    }
    r.inset(th.pad)
}

// ------------------------------------------------------------ text entry

/// Result of feeding a key to a text field.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Edit {
    /// Not an editing key.
    Ignored,
    /// Consumed without changing the text (cursor moved, limit reached).
    Consumed,
    /// The text changed.
    Changed,
}

fn byte_at(text: &str, cursor: usize) -> usize {
    text.char_indices()
        .nth(cursor)
        .map(|(i, _)| i)
        .unwrap_or(text.len())
}

/// Deletes the character before the cursor.
pub fn edit_backspace(text: &mut String, cursor: &mut u16, tap: &mut MultiTap) -> Edit {
    tap.reset();
    let cur = (*cursor as usize).min(text.chars().count());
    if cur == 0 {
        return Edit::Consumed;
    }
    let a = byte_at(text, cur - 1);
    let b = byte_at(text, cur);
    text.replace_range(a..b, "");
    *cursor = (cur - 1) as u16;
    Edit::Changed
}

/// Applies a key press to a one-line text field.
pub fn edit_key(
    text: &mut String,
    cursor: &mut u16,
    mode: InputMode,
    max_len: usize,
    tap: &mut MultiTap,
    key: Key,
    now_ms: u64,
) -> Edit {
    let len = text.chars().count();
    let cur = (*cursor as usize).min(len);
    match key {
        Key::Left => {
            tap.reset();
            *cursor = cur.saturating_sub(1) as u16;
            Edit::Consumed
        }
        Key::Right => {
            tap.reset();
            *cursor = (cur + 1).min(len) as u16;
            Edit::Consumed
        }
        Key::Digit(_) | Key::Star | Key::Pound => {
            let action = match mode {
                InputMode::Text | InputMode::Password => tap.tap(key, now_ms),
                InputMode::Dial => key.dial_char().map(Tap::Insert),
                InputMode::Numeric | InputMode::Pin | InputMode::Digits => match key {
                    Key::Digit(d) => Some(Tap::Insert((b'0' + d) as char)),
                    Key::Star if mode == InputMode::Numeric => Some(Tap::Insert('.')),
                    _ => None,
                },
            };
            match action {
                None => Edit::Consumed,
                Some(Tap::Insert(ch)) => {
                    if len >= max_len {
                        tap.reset();
                        return Edit::Consumed;
                    }
                    text.insert(byte_at(text, cur), ch);
                    *cursor = (cur + 1) as u16;
                    Edit::Changed
                }
                Some(Tap::Replace(ch)) => {
                    if cur == 0 {
                        return Edit::Consumed;
                    }
                    let a = byte_at(text, cur - 1);
                    let b = byte_at(text, cur);
                    text.replace_range(a..b, ch.encode_utf8(&mut [0; 4]));
                    Edit::Changed
                }
            }
        }
        _ => Edit::Ignored,
    }
}

/// Inserts `ch` at the cursor of a one-line text field and moves the
/// cursor past it, unless the text has `max_len` characters already (the
/// on-screen keyboard, [`crate::osk`]).
pub fn edit_insert(text: &mut String, cursor: &mut u16, max_len: usize, ch: char) -> Edit {
    let len = text.chars().count();
    if len >= max_len {
        return Edit::Consumed;
    }
    let cur = (*cursor as usize).min(len);
    text.insert(byte_at(text, cur), ch);
    *cursor = (cur + 1) as u16;
    Edit::Changed
}

/// Draws a one-line text field with a cursor.  `pending` marks the
/// character before the cursor as still cycling (multi-tap).
#[allow(clippy::too_many_arguments)]
pub fn text_field(
    c: &mut Canvas,
    th: &Theme,
    r: IRect,
    text: &str,
    cursor: usize,
    mode: InputMode,
    focused: bool,
    pending: bool,
    placeholder: &str,
    font: Font,
) {
    let f = th.font(font);
    if th.gray {
        c.fill(r, th.bg);
        c.frame(r, th.fg);
    } else {
        c.fill_round(r, th.px(4), if focused { th.accent } else { th.sk_edge });
        c.fill_round(r.inset(th.scale), th.px(3), th.input_bg());
    }
    // (A box shorter than its font, as the mono skin's rows are, keeps its
    // text's capitals inside.)
    let inner = r.inset_xy(th.pad.max(4), if r.h < f.height() { 1 } else { 2 });
    if text.is_empty() && !placeholder.is_empty() {
        c.text_in(f, inner, placeholder, th.secondary, HAlign::Left);
    }
    let masked = matches!(mode, InputMode::Password | InputMode::Pin);
    let shown: String = if masked {
        let n = text.chars().count();
        text.chars()
            .enumerate()
            .map(|(i, ch)| {
                if pending && i + 1 == cursor.min(n) {
                    ch
                } else {
                    '\u{2022}'
                }
            })
            .collect()
    } else {
        text.to_string()
    };
    let cur_byte = byte_at(&shown, cursor);
    let cur_x = f.width(&shown[..cur_byte]);
    // Scroll so the cursor stays visible.
    let scroll = (cur_x - (inner.w - 2)).max(0);
    let old = c.push_clip(inner);
    let y = inner.y + (inner.h - f.height()) / 2 + f.ascent as i32;
    c.text(f, inner.x - scroll, y, &shown, th.fg);
    if focused {
        let x = inner.x - scroll + cur_x;
        if pending && cursor > 0 {
            // Underline the cycling character.
            let prev = byte_at(&shown, cursor - 1);
            let w = f.width(&shown[prev..cur_byte]);
            c.hline(x - w, y + 2, w, th.fg);
        } else {
            c.vline(
                x,
                inner.y + 1,
                inner.h - 2,
                if th.gray { th.fg } else { th.accent },
            );
        }
    }
    c.restore_clip(old);
}

/// The line under a multi-tap field: while a key is pending, the
/// characters the key cycles through, the one typed highlighted;
/// otherwise `hint`, if it fits.
pub fn tap_strip(c: &mut Canvas, th: &Theme, r: IRect, tap: &MultiTap, now_ms: u64, hint: &str) {
    let f = th.font(Font::Normal);
    let Some((chars, at)) = tap.cycling(now_ms) else {
        if f.width(hint) <= r.w {
            c.text_in(f, r, hint, th.secondary, HAlign::Center);
        }
        return;
    };
    let n = chars.chars().count() as i32;
    let widest = chars
        .chars()
        .map(|ch| f.width(ch.encode_utf8(&mut [0; 4])))
        .max()
        .unwrap_or(0);
    let cell = (widest + 2 * th.pad.max(3)).min(r.w / n.max(1));
    let x0 = r.x + (r.w - n * cell) / 2;
    for (i, ch) in chars.chars().enumerate() {
        let box_ = IRect::new(x0 + i as i32 * cell, r.y, cell, r.h);
        let fg = if i == at {
            if th.gray {
                c.fill(box_, th.sel_bg);
            } else {
                c.fill_round(box_, th.px(3), th.sel_bg);
            }
            th.sel_fg
        } else {
            th.fg
        };
        if ch == ' ' {
            // The space, as a bracket open at the top.
            let w = (cell - 2 * th.pad.max(3)).max(3);
            let (x, y) = (
                box_.x + (cell - w) / 2,
                box_.y + (r.h - f.height()) / 2 + f.ascent as i32,
            );
            let tick = (f.ascent as i32 / 3).max(2);
            c.hline(x, y, w, fg);
            c.vline(x, y - tick, tick, fg);
            c.vline(x + w - 1, y - tick, tick, fg);
        } else {
            c.text_in(f, box_, ch.encode_utf8(&mut [0; 4]), fg, HAlign::Center);
        }
    }
}

/// The height of [`symbol_grid`].
pub fn symbol_grid_h(th: &Theme) -> i32 {
    let rows = crate::multitap::SYMBOLS
        .len()
        .div_ceil(crate::multitap::SYMBOL_COLUMNS) as i32;
    rows * if th.gray { th.line_h } else { th.row_h }
}

/// The symbol picker ([`crate::multitap::SymbolPicker`]) across `r`, the
/// symbol at `sel` highlighted.
pub fn symbol_grid(c: &mut Canvas, th: &Theme, r: IRect, sel: usize) {
    use crate::multitap::{SYMBOL_COLUMNS, SYMBOLS};
    let f = th.font(Font::Normal);
    let cols = SYMBOL_COLUMNS as i32;
    let row_h = if th.gray { th.line_h } else { th.row_h };
    let cell_w = r.w / cols;
    let x0 = r.x + (r.w - cell_w * cols) / 2;
    if th.gray {
        let rows = SYMBOLS.len().div_ceil(SYMBOL_COLUMNS) as i32;
        c.frame(
            IRect::new(x0 - 1, r.y - 1, cell_w * cols + 2, row_h * rows + 2),
            th.fg,
        );
    }
    for (i, ch) in SYMBOLS.chars().enumerate() {
        let (col, row) = (i as i32 % cols, i as i32 / cols);
        let cell = IRect::new(x0 + col * cell_w, r.y + row * row_h, cell_w, row_h);
        let fg = match (i == sel, th.gray) {
            (true, true) => {
                c.fill(cell, th.sel_bg);
                th.sel_fg
            }
            (true, false) => {
                c.fill_round(cell.inset(th.scale), th.px(4), th.sel_bg);
                th.sel_fg
            }
            (false, true) => th.fg,
            (false, false) => {
                c.fill_round(cell.inset(th.scale), th.px(4), th.sk_bg);
                th.sk_fg
            }
        };
        c.text_in(f, cell, ch.encode_utf8(&mut [0; 4]), fg, HAlign::Center);
    }
}

/// Touch: the cursor position (in characters) nearest to `x`, a finger's,
/// in a text field that [`text_field`] drew with the same arguments.
#[allow(clippy::too_many_arguments)]
pub fn text_field_cursor_at(
    th: &Theme,
    r: IRect,
    text: &str,
    cursor: usize,
    mode: InputMode,
    pending: bool,
    font: Font,
    x: i32,
) -> usize {
    // Where `text_field` puts the text.
    let f = th.font(font);
    let inner = r.inset_xy(th.pad.max(4), 2);
    let n = text.chars().count();
    let shown: String = if matches!(mode, InputMode::Password | InputMode::Pin) {
        text.chars()
            .enumerate()
            .map(|(i, ch)| {
                if pending && i + 1 == cursor.min(n) {
                    ch
                } else {
                    '\u{2022}'
                }
            })
            .collect()
    } else {
        text.to_string()
    };
    let cur_x = f.width(&shown[..byte_at(&shown, cursor)]);
    let scroll = (cur_x - (inner.w - 2)).max(0);
    let x = x - (inner.x - scroll);
    (0..=n)
        .min_by_key(|i| (f.width(&shown[..byte_at(&shown, *i)]) - x).abs())
        .unwrap_or(0)
}

/// Draws `label: value` on one row, value right-aligned.
pub fn key_value(
    c: &mut Canvas,
    th: &Theme,
    r: IRect,
    label: &str,
    value: &str,
    fg: Rgb,
    dim: Rgb,
) {
    let f = th.font(Font::Normal);
    let vw = f.width(value).min(r.w * 2 / 3);
    let (l, v) = r.split_right(vw);
    c.text_in(
        f,
        IRect {
            w: (l.w - th.pad).max(0),
            ..l
        },
        label,
        fg,
        HAlign::Left,
    );
    c.text_in(f, v, value, dim, HAlign::Right);
}

/// The rows area under a title bar: stock's color lists start two pixels
/// below the title (rows at y 42, 74, ...).
pub fn body_rows(th: &Theme, body: IRect) -> IRect {
    if th.gray {
        body
    } else {
        IRect {
            y: body.y + 2,
            h: body.h - 2,
            ..body
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use opendeskphone_state::Model;

    #[test]
    fn softkey_text_takes_the_first_form_that_fits() {
        let th = Theme::for_model(Model::B10);
        let room = th.soft_w - 2 * soft_inset(th);
        // A label that fits is shown whole.
        assert_eq!(softkey_text(th, "Hold", "H"), "Hold");
        // An app's short form comes before the table's.
        assert_eq!(softkey_text(th, "Transfer", "Pass"), "Pass");
        // A label the table has whole, and one made of words it has, with
        // no short form or one too wide.
        assert_eq!(softkey_text(th, "Call Log", ""), "Log");
        assert_eq!(
            softkey_text(th, "Voicemail Transfer", "Also too wide"),
            "VM Xfer"
        );
        // What still does not fit is cut, without an ellipsis.
        let cut = softkey_text(th, "Restarting", "");
        assert!("Restarting".starts_with(&cut) && th.softkey_font().width(&cut) < room);
    }
}
