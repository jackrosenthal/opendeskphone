//! Rendering, key dispatch, and touch dispatch for [`crate::appview`] trees.

use crate::appview::*;
use crate::gfx::{Canvas, HAlign, IRect, Rgb};
use crate::multitap::Pick;
use crate::skin::Theme;
use crate::strings as tr;
use crate::widgets::{self, Edit, ListState};
use opendeskphone_state::{Key, clock};

/// What a softkey position does.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Slot {
    Empty,
    Action(Softkey),
    More,
    Delete,
    /// [`Key::Cancel`] ([`actions`]).
    Back,
}

fn softkey_set(tree: &Tree) -> &[Softkey] {
    let mut cur = tree.focus;
    while let Some(id) = cur {
        let Some(n) = tree.node(id) else { break };
        if let Some(keys) = &n.softkeys {
            return keys;
        }
        cur = n.parent;
    }
    &tree.window_softkeys
}

fn focused_input(tree: &Tree) -> Option<WidgetId> {
    tree.focus
        .filter(|f| tree.node(*f).is_some_and(|n| n.kind == WidgetKind::Input))
}

/// The labels of an app's own softkeys that leave the screen, as the
/// SDK's `nav::softkeys` names them.
const WAYS_OUT: [&str; 3] = [tr::CANCEL, tr::BACK, "Exit"];

/// The softkey actions for the current focus.  On a model with keys but no
/// Cancel key ([`opendeskphone_state::Model::has_cancel_key`]), where no
/// action is a way out ([`WAYS_OUT`]), "Back" is in the fourth place if
/// the actions leave it empty, or last if they take more than one page.
fn actions(tree: &Tree) -> Vec<Slot> {
    let set = softkey_set(tree);
    let mut v: Vec<Slot> = set.iter().cloned().map(Slot::Action).collect();
    let back = !tree.model.has_cancel_key()
        && !crate::skin::is_touch(tree.model)
        && !set.iter().any(|k| WAYS_OUT.contains(&k.label.as_str()));
    if back && v.len() < 4 {
        v.resize(3, Slot::Empty);
        v.push(Slot::Back);
    } else if back && v.len() > 4 {
        v.push(Slot::Back);
    }
    v
}

/// The focused input, if it takes multi-tap text.
fn multitap_input(tree: &Tree) -> Option<WidgetId> {
    focused_input(tree).filter(|f| {
        tree.node(*f)
            .is_some_and(|n| matches!(n.mode, InputMode::Text | InputMode::Password))
    })
}

/// The pages of softkeys for the current focus: more than four actions
/// page three at a time behind "More", or four at a time on a model with a
/// More key ([`opendeskphone_state::Model::has_more_key`]).
fn softkey_pages(tree: &Tree) -> usize {
    match actions(tree).len() {
        0..=4 => 1,
        n if tree.model.has_more_key() => n.div_ceil(4),
        n => n.div_ceil(3),
    }
}

/// The four softkey positions for the current focus and page.
///
/// Touch: there are no pages.  The first three of more than four actions
/// are shown with "More", which opens a menu of the others
/// ([`softkey_overflow`]); and an input has no "Delete" (its keyboard has
/// a backspace key).
pub(crate) fn softkey_slots(tree: &Tree) -> [Slot; 4] {
    let touch = crate::skin::is_touch(tree.model);
    let set = actions(tree);
    let mut slots = [Slot::Empty, Slot::Empty, Slot::Empty, Slot::Empty];
    let pages = softkey_pages(tree);
    let per_page = if pages > 1 && !tree.model.has_more_key() {
        3
    } else {
        4
    };
    let page = if touch {
        0
    } else {
        tree.softkey_page as usize % pages
    };
    for (i, k) in set
        .into_iter()
        .skip(page * per_page)
        .take(per_page)
        .enumerate()
    {
        slots[i] = k;
    }
    if per_page == 3 {
        slots[3] = Slot::More;
    }
    // Stock: an Input uses softkey 3 to delete.
    if !touch && focused_input(tree).is_some() && slots[2] == Slot::Empty {
        slots[2] = Slot::Delete;
    }
    slots
}

/// Touch: the actions "More" stands for, in a view with more than four:
/// all but the first three (id and label).  Empty when the softkeys have
/// room for every action.
pub(crate) fn softkey_overflow(tree: &Tree) -> Vec<(u32, String)> {
    let set = softkey_set(tree);
    if !crate::skin::is_touch(tree.model) || set.len() <= 4 {
        return Vec::new();
    }
    set.iter()
        .skip(3)
        .map(|k| (k.id, k.label.clone()))
        .collect()
}

/// The input after the focused one, among the inputs in the order of the
/// focus: where the keyboard's action key goes on to.
pub(crate) fn next_input(tree: &Tree) -> Option<WidgetId> {
    let id = focused_input(tree)?;
    let inputs: Vec<WidgetId> = focusable(tree)
        .into_iter()
        .filter(|w| tree.node(*w).is_some_and(|n| n.kind == WidgetKind::Input))
        .collect();
    let pos = inputs.iter().position(|w| *w == id)?;
    inputs.get(pos + 1).copied()
}

/// Gives the focus to the input after the focused one ([`next_input`]).
/// Returns whether there was one.
pub(crate) fn focus_next_input(view: &AppView) -> bool {
    with_tree(view, |tree, events| {
        let Some(next) = next_input(tree) else {
            return false;
        };
        tree.multitap.reset();
        tree.focus(Some(next));
        events.push(AppEvent::Focused { widget: next });
        true
    })
}

/// Touch: what looks pressed under a finger at (`x`, `y`) of the view:
/// the row of a list that a tap there would activate, where it is in the
/// view.  (A widget that takes touches is told of the finger, and shows
/// it as it likes.)
pub(crate) fn press_rect(tree: &Tree, x: i32, y: i32) -> Option<IRect> {
    let Some(Target::Row { list, row }) = locate(tree, x, y) else {
        return None;
    };
    let n = tree.node(list)?;
    let r = widget_rect(tree, list)?;
    let row_h = n.row_height.max(1) as i32;
    let bar = n.rows.len() as i32 * row_h > r.h;
    let w = r.w
        - if bar {
            tree.metrics.scroll_bar_width as i32
        } else {
            0
        };
    Some(
        IRect::new(
            r.x,
            r.y + (row as i32 - n.top_row as i32) * row_h - n.drag,
            w,
            row_h,
        )
        .intersect(&r),
    )
}

/// The labels of the four softkeys, as the softkey bar shows them
/// ([`widgets::softkey_text`]); on the touch skin, as the app gave them.
pub(crate) fn softkey_labels(tree: &Tree, th: &Theme) -> [String; 4] {
    if tree.picker.is_open() {
        return [
            tr::SELECT.into(),
            String::new(),
            String::new(),
            tr::BACK.into(),
        ];
    }
    softkey_slots(tree).map(|s| match s {
        Slot::Empty => String::new(),
        Slot::Action(k) if th.touch() => k.label,
        Slot::Action(k) => widgets::softkey_text(th, &k.label, &k.short),
        Slot::More => tr::MORE.to_string(),
        Slot::Delete => tr::DELETE.to_string(),
        Slot::Back => tr::BACK.to_string(),
    })
}

fn halign(a: Align) -> HAlign {
    match a {
        Align::Left => HAlign::Left,
        Align::Center => HAlign::Center,
        Align::Right => HAlign::Right,
    }
}

fn column_widths(cols: &[Column], total: i32) -> Vec<i32> {
    let mut w: Vec<i32> = cols
        .iter()
        .map(|c| match c.width {
            ColumnWidth::Px(p) => p as i32,
            ColumnWidth::Percent(p) => total * p as i32 / 100,
            ColumnWidth::Rest => -1,
        })
        .collect();
    let fixed: i32 = w.iter().filter(|x| **x >= 0).sum();
    let rest = w.iter().filter(|x| **x < 0).count() as i32;
    if rest > 0 {
        let each = ((total - fixed) / rest).max(0);
        for x in w.iter_mut().filter(|x| **x < 0) {
            *x = each;
        }
    }
    w
}

fn is_descendant(tree: &Tree, mut id: WidgetId, ancestor: WidgetId) -> bool {
    loop {
        if id == ancestor {
            return true;
        }
        match tree.node(id).and_then(|n| n.parent) {
            Some(p) => id = p,
            None => return false,
        }
    }
}

/// Offset of `id`'s top edge within its ancestor `scroll`'s content.
fn offset_within(tree: &Tree, id: WidgetId, scroll: WidgetId) -> i32 {
    let mut y = 0;
    let mut cur = id;
    while cur != scroll {
        let Some(n) = tree.node(cur) else { break };
        y += n.rect.y as i32;
        match n.parent {
            Some(p) => cur = p,
            None => break,
        }
    }
    y
}

fn draw_node(
    tree: &mut Tree,
    c: &mut Canvas,
    th: &Theme,
    id: WidgetId,
    ox: i32,
    oy: i32,
    now_ms: u64,
    ink: Rgb,
) {
    let Some(node) = tree.node(id).cloned() else {
        return;
    };
    if !node.visible {
        return;
    }
    let r = IRect::new(
        ox + node.rect.x as i32,
        oy + node.rect.y as i32,
        node.rect.w as i32,
        node.rect.h as i32,
    );
    let old = c.push_clip(r);
    if c.clip().is_empty() {
        c.restore_clip(old);
        return;
    }
    let focused = tree.focus == Some(id);
    if node.kind != WidgetKind::Input
        && let Some(bg) = th.resolve(node.bg, None)
    {
        c.fill(r, bg);
    }
    let fg = th.resolve(node.fg, Some(ink)).unwrap_or(ink);
    match node.kind {
        WidgetKind::Group => {
            for ch in &node.children {
                draw_node(tree, c, th, *ch, r.x, r.y, now_ms, ink);
            }
        }
        WidgetKind::Scroll => {
            let content_h = node
                .children
                .iter()
                .filter_map(|ch| tree.node(*ch))
                .filter(|n| n.visible)
                .map(|n| n.rect.y as i32 + n.rect.h as i32)
                .max()
                .unwrap_or(0);
            let mut sy = node.scroll_y as i32;
            // Follow the focused descendant.  (Touch: once, when the
            // focus has moved; after that a finger scrolls.)
            if (!th.touch() || tree.follow_focus)
                && let Some(f) = tree
                    .focus
                    .filter(|f| *f != id && is_descendant(tree, *f, id))
            {
                let top = offset_within(tree, f, id);
                let h = tree.node(f).map(|n| n.rect.h as i32).unwrap_or(0);
                if top < sy {
                    sy = top;
                }
                if top + h > sy + r.h {
                    sy = top + h - r.h;
                }
            }
            sy = sy.clamp(0, (content_h - r.h).max(0));
            if let Some(n) = tree.node_mut(id) {
                n.scroll_y = sy as u16;
                n.content_h = content_h.clamp(0, u16::MAX as i32) as u16;
            }
            for ch in &node.children {
                draw_node(tree, c, th, *ch, r.x, r.y - sy, now_ms, ink);
            }
            widgets::scroll_bar(c, th, r, content_h, r.h, sy);
        }
        WidgetKind::Text => {
            let f = th.font(node.font);
            let inner = r;
            if node.wrap {
                let lines = f.wrap(&node.text, inner.w).len() as i32;
                let h = lines * th.line_h;
                let y = match node.valign {
                    VAlign::Top => inner.y,
                    VAlign::Middle => inner.y + ((inner.h - h) / 2).max(0),
                    VAlign::Bottom => inner.y + (inner.h - h).max(0),
                };
                c.text_wrapped(
                    f,
                    IRect::new(inner.x, y, inner.w, inner.bottom() - y),
                    &node.text,
                    fg,
                    halign(node.align),
                    th.line_h,
                );
            } else {
                let lh = f.height().min(inner.h);
                let line = match node.valign {
                    VAlign::Top => IRect { h: lh, ..inner },
                    VAlign::Middle => inner,
                    VAlign::Bottom => IRect {
                        y: inner.bottom() - lh,
                        h: lh,
                        ..inner
                    },
                };
                c.text_in(f, line, &node.text, fg, halign(node.align));
            }
        }
        WidgetKind::Image => match &node.image {
            ImageSource::None => {}
            ImageSource::Icon(name) => {
                if let Some(icon) = th.icon(name) {
                    c.icon_in(icon, r, fg);
                }
            }
            ImageSource::Rgba {
                width,
                height,
                pixels,
            } => {
                let (w, h) = (*width as i32, *height as i32);
                c.rgba(r.x + (r.w - w) / 2, r.y + (r.h - h) / 2, w, h, pixels);
            }
        },
        WidgetKind::Canvas => {
            for op in node.ops.iter() {
                match op {
                    DrawOp::Fill { rect, color } => {
                        if let Some(col) = th.resolve(*color, None) {
                            c.fill(
                                IRect::new(
                                    r.x + rect.x as i32,
                                    r.y + rect.y as i32,
                                    rect.w as i32,
                                    rect.h as i32,
                                ),
                                col,
                            );
                        }
                    }
                    DrawOp::Bitmap {
                        x,
                        y,
                        width,
                        height,
                        scale,
                        color,
                        bits,
                    } => {
                        if let Some(col) = th.resolve(*color, None) {
                            c.bitmap(
                                r.x + *x as i32,
                                r.y + *y as i32,
                                *width as i32,
                                *height as i32,
                                *scale as i32,
                                bits,
                                col,
                            );
                        }
                    }
                    DrawOp::Text {
                        rect,
                        font,
                        color,
                        text,
                    } => {
                        if let Some(col) = th.resolve(*color, None) {
                            // The box around the glyphs' pixels goes in
                            // the middle of the rectangle.
                            let font = th.font(*font);
                            let (left, top, w, h) = font.ink(text);
                            let b = IRect::new(
                                r.x + rect.x as i32,
                                r.y + rect.y as i32,
                                rect.w as i32,
                                rect.h as i32,
                            );
                            let old = c.push_clip(b);
                            c.text(
                                font,
                                b.x + (b.w - w) / 2 - left,
                                b.y + (b.h - h) / 2 - top,
                                text,
                                col,
                            );
                            c.restore_clip(old);
                        }
                    }
                }
            }
        }
        WidgetKind::List => {
            let mut st = ListState {
                selected: node.selected as usize,
                top: node.top_row as usize,
                drag: node.drag,
                ..Default::default()
            };
            let bar = node.rows.len() as i32 * node.row_height as i32 > r.h;
            let widths = column_widths(&node.columns, r.w - if bar { th.scroll_w } else { 0 });
            // A list shows its selection whenever it has focus, or when
            // nothing else is focused (single-list screens).
            let show_sel = focused || tree.focus.is_none();
            widgets::list(
                c,
                th,
                r,
                node.rows.len(),
                &mut st,
                node.row_height as i32,
                show_sel,
                |c, rr, idx, sel, row_fg| {
                    let row_fg = if sel { row_fg } else { fg };
                    let mut x = rr.x;
                    let cells = &node.rows[idx];
                    if node.columns.is_empty() {
                        if let Some(Cell::Text(t)) = cells.first() {
                            c.text_in(
                                th.font(Font::Normal),
                                rr.inset_xy(th.pad, 0),
                                t,
                                row_fg,
                                HAlign::Left,
                            );
                        }
                        return;
                    }
                    for (ci, col) in node.columns.iter().enumerate() {
                        let cr = IRect::new(x, rr.y, widths[ci], rr.h);
                        x += widths[ci];
                        match cells.get(ci) {
                            Some(Cell::Text(t)) => c.text_in(
                                th.font(col.font),
                                cr.inset_xy(if th.touch() { th.pad } else { th.pad.min(4) }, 0),
                                t,
                                row_fg,
                                halign(col.align),
                            ),
                            Some(Cell::Icon(name)) => {
                                if let Some(icon) = th.icon(name) {
                                    c.icon_in(icon, cr, row_fg);
                                }
                            }
                            Some(Cell::Image(img)) => {
                                let (w, h) = (img.width as i32, img.height as i32);
                                c.rgba(
                                    cr.x + (cr.w - w) / 2,
                                    cr.y + (cr.h - h) / 2,
                                    w,
                                    h,
                                    &img.pixels,
                                );
                            }
                            _ => {}
                        }
                    }
                },
            );
            if let Some(n) = tree.node_mut(id) {
                n.selected = st.selected as u32;
                (n.top_row, n.drag) = (st.top as u32, st.drag);
            }
        }
        WidgetKind::Input => {
            let pending = focused && tree.multitap.pending(now_ms);
            widgets::text_field(
                c,
                th,
                r,
                &node.text,
                node.cursor as usize,
                node.mode,
                focused,
                pending,
                &node.placeholder,
                node.font,
            );
        }
    }
    if node.border {
        c.frame(r, th.border);
    }
    c.restore_clip(old);
}

/// With keys: over the view drawn in `area`, the symbol picker while
/// open, or else the characters of a pending key by the focused input.
pub(crate) fn typing_aids(tree: &Tree, c: &mut Canvas, th: &Theme, area: IRect, now_ms: u64) {
    let Some(r) = multitap_input(tree).and_then(|id| widget_rect(tree, id)) else {
        return;
    };
    let r = IRect {
        x: r.x + area.x,
        y: r.y + area.y,
        ..r
    };
    if tree.picker.is_open() {
        // Under the input, or at the bottom of the view.  (The box's
        // place is two pixels taller than the box: `widgets::modal`.)
        let h = widgets::symbol_grid_h(th) + 2 * th.pad + 2;
        let y = if r.bottom() + h <= area.bottom() {
            r.bottom()
        } else {
            area.bottom() - h
        };
        let inner = widgets::modal(c, th, IRect { y, h, ..area }, area.w, h);
        return widgets::symbol_grid(c, th, inner, tree.picker.selected());
    }
    if tree.multitap.cycling(now_ms).is_none() {
        return;
    }
    // Under the input, or over it where the view has no room under it.
    let h = th.line_h + 2;
    let y = if r.bottom() + h <= area.bottom() {
        r.bottom()
    } else {
        r.y - h
    };
    let band = IRect::new(area.x, y, area.w, h);
    c.fill(band, th.modal_bg);
    c.frame(band, th.border);
    widgets::tap_strip(c, th, band.inset_xy(th.pad, 1), &tree.multitap, now_ms, "");
}

/// Paints the tree into `area` (the app content area).
pub(crate) fn render(tree: &mut Tree, c: &mut Canvas, th: &Theme, area: IRect, now_ms: u64) {
    let bg = th.resolve(tree.background, Some(th.bg)).unwrap_or(th.bg);
    c.fill(area, bg);
    render_over(tree, c, th, area, now_ms, th.fg);
}

/// Touch: [`render`] for a view that is not full-screen, whose top is the
/// title bar every screen has: the first `title_h` pixels of the view are
/// on the title bar's ground, under the app's widgets, and a widget of
/// the window's own that is wholly within them (the app's title) has the
/// title's color where it sets none.  The bar's buttons are the caller's
/// ([`crate::widgets::title_buttons`]).
pub(crate) fn render_titled(tree: &mut Tree, c: &mut Canvas, th: &Theme, area: IRect, now_ms: u64) {
    let bg = th.resolve(tree.background, Some(th.bg)).unwrap_or(th.bg);
    c.fill(area, bg);
    c.fill(
        IRect {
            h: th.title_h,
            ..area
        },
        th.title_bg,
    );
    let old = c.push_clip(area);
    for id in tree.roots.clone() {
        let in_bar = tree
            .node(id)
            .is_some_and(|n| n.rect.y >= 0 && n.rect.y as i32 + n.rect.h as i32 <= th.title_h);
        draw_node(
            tree,
            c,
            th,
            id,
            area.x,
            area.y,
            now_ms,
            if in_bar { th.title_fg } else { th.fg },
        );
    }
    tree.follow_focus = false;
    c.restore_clip(old);
}

/// Paints the tree's widgets into `area` over whatever is there (the idle
/// view over the wallpaper).  `ink` is the text color of a widget that
/// sets none.
pub(crate) fn render_over(
    tree: &mut Tree,
    c: &mut Canvas,
    th: &Theme,
    area: IRect,
    now_ms: u64,
    ink: Rgb,
) {
    let old = c.push_clip(area);
    for id in tree.roots.clone() {
        draw_node(tree, c, th, id, area.x, area.y, now_ms, ink);
    }
    tree.follow_focus = false;
    c.restore_clip(old);
}

/// Result of offering a key to an app view.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Dispatch {
    Consumed,
    Ignored,
    /// `Line(1)`, where the key is beside the title bar's right end
    /// ([`Theme::title_x`]), or a Home key
    /// ([`opendeskphone_state::Model::menu_key_is_home`]): the UI must
    /// background the app.
    Background,
}

fn focusable(tree: &Tree) -> Vec<WidgetId> {
    fn walk(tree: &Tree, id: WidgetId, out: &mut Vec<WidgetId>) {
        let Some(n) = tree.node(id) else { return };
        if !n.visible {
            return;
        }
        if matches!(n.kind, WidgetKind::Input | WidgetKind::List) {
            out.push(id);
        }
        for c in &n.children {
            walk(tree, *c, out);
        }
    }
    let mut out = Vec::new();
    for r in &tree.roots {
        walk(tree, *r, &mut out);
    }
    out
}

/// Where a widget is in the view, as it is drawn (within what holds it,
/// and scrolled as a `Scroll` it is in is).
pub(crate) fn widget_rect(tree: &Tree, id: WidgetId) -> Option<IRect> {
    let mut n = tree.node(id)?;
    let mut r = IRect::new(
        n.rect.x as i32,
        n.rect.y as i32,
        n.rect.w as i32,
        n.rect.h as i32,
    );
    while let Some(parent) = n.parent {
        n = tree.node(parent)?;
        r.x += n.rect.x as i32;
        r.y += n.rect.y as i32;
        if n.kind == WidgetKind::Scroll {
            r.y -= n.scroll_y as i32;
        }
    }
    Some(r)
}

/// Deletes the character before the cursor of the focused input.  Returns
/// whether an input has the focus.
fn delete_before_cursor(tree: &mut Tree, events: &mut Vec<AppEvent>) -> bool {
    let Some(id) = focused_input(tree) else {
        return false;
    };
    let mut tap = std::mem::take(&mut tree.multitap);
    if let Some(n) = tree.node_mut(id)
        && widgets::edit_backspace(&mut n.text, &mut n.cursor, &mut tap) == Edit::Changed
    {
        events.push(AppEvent::InputChanged {
            widget: id,
            value: n.text.clone(),
        });
    }
    tree.multitap = tap;
    true
}

/// Runs `f` on the locked tree and then queues the events it made.
fn with_tree<R>(view: &AppView, f: impl FnOnce(&mut Tree, &mut Vec<AppEvent>) -> R) -> R {
    let mut events: Vec<AppEvent> = Vec::new();
    let result = {
        let mut guard = view.batch();
        f(&mut guard, &mut events)
    };
    for ev in events {
        view.push_event(ev);
    }
    result
}

pub(crate) fn backspace(view: &AppView) -> bool {
    with_tree(view, delete_before_cursor)
}

/// Whether an input of this mode takes the character.
fn mode_takes(mode: InputMode, ch: char) -> bool {
    match mode {
        InputMode::Text | InputMode::Password => !ch.is_control(),
        InputMode::Numeric => ch.is_ascii_digit() || ch == '.',
        InputMode::Pin | InputMode::Digits => ch.is_ascii_digit(),
        InputMode::Dial => ch.is_ascii_digit() || ch == '*' || ch == '#',
    }
}

pub(crate) fn type_text(view: &AppView, text: &str) -> bool {
    with_tree(view, |tree, events| insert_text(tree, events, text))
}

/// Types `text` into the focused input.  Returns whether an input has the
/// focus.
fn insert_text(tree: &mut Tree, events: &mut Vec<AppEvent>, text: &str) -> bool {
    let Some(id) = focused_input(tree) else {
        return false;
    };
    tree.multitap.reset();
    let Some(n) = tree.node_mut(id) else {
        return false;
    };
    let mut changed = false;
    for ch in text.chars().filter(|ch| mode_takes(n.mode, *ch)) {
        let len = n.text.chars().count();
        if len >= n.max_len as usize {
            break;
        }
        let cur = (n.cursor as usize).min(len);
        let at = n
            .text
            .char_indices()
            .nth(cur)
            .map_or(n.text.len(), |(i, _)| i);
        n.text.insert(at, ch);
        n.cursor = (cur + 1) as u16;
        changed = true;
    }
    if changed {
        events.push(AppEvent::InputChanged {
            widget: id,
            value: n.text.clone(),
        });
    }
    true
}

// ----------------------------------------------------------------- touch

/// What a finger came down on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Target {
    /// A widget (`None`: the window) that takes touches, and where its
    /// top-left corner is in the view.
    Claim {
        widget: Option<WidgetId>,
        x: i32,
        y: i32,
    },
    /// A row of a list.
    Row {
        list: WidgetId,
        row: u32,
    },
    /// A list, below its last row.
    List(WidgetId),
    Input(WidgetId),
    Scroll(WidgetId),
}

/// A drag under way: what the finger came down on, where (in the view),
/// and where the finger is now.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Dragging {
    target: Option<Target>,
    x0: i32,
    y0: i32,
    x: i32,
    y: i32,
}

/// What is touched at (`x`, `y`) of the view: the topmost widget there, as
/// the widgets are painted, that takes touches or does something with a
/// finger itself; under them all, the window, if it takes touches.
fn locate(tree: &Tree, x: i32, y: i32) -> Option<Target> {
    fn walk(
        tree: &Tree,
        id: WidgetId,
        ox: i32,
        oy: i32,
        x: i32,
        y: i32,
        found: &mut Option<Target>,
    ) {
        let Some(n) = tree.node(id) else { return };
        if !n.visible {
            return;
        }
        // Nothing of a widget, or of what is in it, shows outside it.
        let (rx, ry) = (ox + n.rect.x as i32, oy + n.rect.y as i32);
        if x < rx || y < ry || x >= rx + n.rect.w as i32 || y >= ry + n.rect.h as i32 {
            return;
        }
        if n.touch {
            *found = Some(Target::Claim {
                widget: Some(id),
                x: rx,
                y: ry,
            });
        } else {
            match n.kind {
                WidgetKind::List => {
                    // The rows as `widgets::list` lays them out.
                    let row_h = n.row_height.max(1) as i32;
                    let row = n.top_row as i32 + (y - ry + n.drag) / row_h;
                    *found = Some(if (row as usize) < n.rows.len() {
                        Target::Row {
                            list: id,
                            row: row as u32,
                        }
                    } else {
                        Target::List(id)
                    });
                }
                WidgetKind::Input => *found = Some(Target::Input(id)),
                WidgetKind::Scroll => *found = Some(Target::Scroll(id)),
                _ => {}
            }
        }
        let sy = match n.kind {
            WidgetKind::Group => 0,
            WidgetKind::Scroll => n.scroll_y as i32,
            // No other kind shows its children.
            _ => return,
        };
        for ch in &n.children {
            walk(tree, *ch, rx, ry - sy, x, y, found);
        }
    }
    let mut found = tree.window_touch.then_some(Target::Claim {
        widget: None,
        x: 0,
        y: 0,
    });
    for r in &tree.roots {
        walk(tree, *r, 0, 0, x, y, &mut found);
    }
    found
}

fn clamp16(v: i32) -> i16 {
    v.clamp(i16::MIN as i32, i16::MAX as i32) as i16
}

/// A finger came down at (`x`, `y`) of the view: a widget that takes
/// touches is told at once.  (The stock widgets wait for what the touch
/// becomes.)
pub(crate) fn down(view: &AppView, x: i32, y: i32) {
    // (Without marking the view as changed when nobody is told.)
    let Some(Target::Claim {
        widget,
        x: wx,
        y: wy,
    }) = locate(&view.batch_quiet(), x, y)
    else {
        return;
    };
    view.push_event(AppEvent::Touch {
        widget,
        touch: Touch::Down {
            x: clamp16(x - wx),
            y: clamp16(y - wy),
        },
    });
}

/// A tap at (`x`, `y`) of the view.
pub(crate) fn tap(view: &AppView, x: i32, y: i32) {
    with_tree(view, |tree, events| match locate(tree, x, y) {
        Some(Target::Claim {
            widget,
            x: wx,
            y: wy,
        }) => {
            events.push(AppEvent::Touch {
                widget,
                touch: Touch::Tap {
                    x: clamp16(x - wx),
                    y: clamp16(y - wy),
                },
            });
        }
        Some(Target::Row { list, row }) => {
            if tree.focus != Some(list) {
                tree.focus(Some(list));
                events.push(AppEvent::Focused { widget: list });
            }
            if let Some(n) = tree.node_mut(list) {
                if n.selected != row {
                    n.selected = row;
                    events.push(AppEvent::ListSelected { widget: list, row });
                }
                events.push(AppEvent::ListActivated { widget: list, row });
            }
        }
        Some(Target::Input(id)) => {
            if tree.focus != Some(id) {
                tree.focus(Some(id));
                events.push(AppEvent::Focused { widget: id });
            }
        }
        Some(Target::List(_) | Target::Scroll(_)) | None => {}
    });
}

/// Scrolls what a finger on widget `from` scrolls by dragging `dy` pixels
/// (up is negative): the nearest of the widget and the widgets it is in
/// that is a list with more rows than it shows, or a `Scroll` with more in
/// it than it shows.
fn scroll_by(tree: &mut Tree, from: WidgetId, dy: i32) {
    let mut cur = Some(from);
    while let Some(id) = cur {
        let Some(n) = tree.node_mut(id) else { return };
        match n.kind {
            WidgetKind::List if n.rows.len() as i32 * n.row_height as i32 > n.rect.h as i32 => {
                let visible = (n.rect.h / n.row_height.max(1)) as usize;
                let mut st = ListState {
                    selected: n.selected as usize,
                    top: n.top_row as usize,
                    drag: n.drag,
                    visible,
                };
                st.drag(dy, n.row_height as i32, n.rows.len());
                (n.top_row, n.drag) = (st.top as u32, st.drag);
                return;
            }
            WidgetKind::Scroll if n.content_h > n.rect.h => {
                let max = n.content_h as i32 - n.rect.h as i32;
                n.scroll_y = (n.scroll_y as i32 - dy).clamp(0, max) as u16;
                return;
            }
            _ => cur = n.parent,
        }
    }
}

/// One movement of a drag: the finger came down at (`x0`, `y0`) of the
/// view, and has moved `dx` and `dy` pixels since the movement before.
pub(crate) fn drag(view: &AppView, x0: i32, y0: i32, dx: i32, dy: i32) {
    with_tree(view, |tree, events| {
        let mut d = match tree.dragging {
            Some(d) => d,
            None => Dragging {
                target: locate(tree, x0, y0),
                x0,
                y0,
                x: x0,
                y: y0,
            },
        };
        (d.x, d.y) = (d.x + dx, d.y + dy);
        tree.dragging = Some(d);
        match d.target {
            Some(Target::Claim {
                widget,
                x: wx,
                y: wy,
            }) => events.push(AppEvent::Touch {
                widget,
                touch: Touch::Drag {
                    x0: clamp16(d.x0 - wx),
                    y0: clamp16(d.y0 - wy),
                    x: clamp16(d.x - wx),
                    y: clamp16(d.y - wy),
                },
            }),
            Some(
                Target::Row { list: id, .. }
                | Target::List(id)
                | Target::Input(id)
                | Target::Scroll(id),
            ) => scroll_by(tree, id, dy),
            None => {}
        }
    });
}

/// The finger of the drag was lifted (or the drag is over otherwise).
pub(crate) fn drag_end(view: &AppView) {
    // (Without marking the view as changed when there was no drag.)
    if view.batch_quiet().dragging.is_none() {
        return;
    }
    with_tree(view, |tree, events| {
        if let Some(Dragging {
            target:
                Some(Target::Claim {
                    widget,
                    x: wx,
                    y: wy,
                }),
            x0,
            y0,
            x,
            y,
        }) = tree.dragging.take()
        {
            events.push(AppEvent::Touch {
                widget,
                touch: Touch::DragEnd {
                    x0: clamp16(x0 - wx),
                    y0: clamp16(y0 - wy),
                    x: clamp16(x - wx),
                    y: clamp16(y - wy),
                },
            });
        }
    });
}

pub(crate) fn dispatch(view: &AppView, key: Key, now_ms: u64) -> Dispatch {
    let mut events: Vec<AppEvent> = Vec::new();
    let result = {
        let mut guard = view.batch();
        let tree: &mut Tree = &mut guard;
        dispatch_locked(tree, key, now_ms, &mut events)
    };
    for ev in events {
        view.push_event(ev);
    }
    result
}

fn dispatch_locked(tree: &mut Tree, key: Key, now_ms: u64, events: &mut Vec<AppEvent>) -> Dispatch {
    if tree.capture {
        // Every key is the app's, but the user can always leave: Cancel
        // three times in a row, or Home on a model with keys but no Cancel
        // key.
        let leave = if tree.model.has_cancel_key() || crate::skin::is_touch(tree.model) {
            Key::Cancel
        } else {
            Key::Menu
        };
        tree.cancels = if key == leave { tree.cancels + 1 } else { 0 };
        if tree.cancels >= 3 {
            tree.cancels = 0;
            return Dispatch::Background;
        }
        events.push(AppEvent::Key { widget: None, key });
        return Dispatch::Consumed;
    }
    if multitap_input(tree).is_none() {
        tree.picker.close();
    }
    if tree.picker.is_open() {
        match tree.picker.key(key) {
            Pick::Stay | Pick::Closed => return Dispatch::Consumed,
            Pick::Char(ch) => {
                insert_text(tree, events, ch.encode_utf8(&mut [0; 4]));
                return Dispatch::Consumed;
            }
            Pick::Pass | Pick::Ignored => {}
        }
    }
    let key = match key {
        Key::Soft(n @ 1..=4)
            if !tree.full_screen && softkey_slots(tree)[n as usize - 1] == Slot::Back =>
        {
            Key::Cancel
        }
        key => key,
    };
    match key {
        Key::Line(1) if Theme::for_model(tree.model).title_x() => return Dispatch::Background,
        Key::Menu if tree.model.menu_key_is_home() => return Dispatch::Background,
        Key::BlfPageRight if tree.model.has_more_key() && !tree.full_screen => {
            tree.softkey_page = ((tree.softkey_page as usize + 1) % softkey_pages(tree)) as u8;
            return Dispatch::Consumed;
        }
        Key::VolumeUp | Key::VolumeDown | Key::Mute | Key::Speaker | Key::Headset => {
            return Dispatch::Ignored;
        }
        // A full-screen view has no softkey bar: its softkey keys are
        // keys like any other.
        Key::Soft(n @ 1..=4) if !tree.full_screen => {
            return match softkey_slots(tree)[n as usize - 1].clone() {
                Slot::Empty => Dispatch::Ignored,
                Slot::Action(k) => {
                    events.push(AppEvent::Softkey { id: k.id });
                    Dispatch::Consumed
                }
                Slot::More => {
                    tree.softkey_page = tree.softkey_page.wrapping_add(1);
                    tree.softkey_page %= softkey_pages(tree) as u8;
                    Dispatch::Consumed
                }
                Slot::Delete => {
                    delete_before_cursor(tree, events);
                    Dispatch::Consumed
                }
                Slot::Back => unreachable!("Back is Cancel"),
            };
        }
        _ => {}
    }

    // Claims: focused widget, its parents, then the window.
    let mut cur = tree.focus;
    while let Some(id) = cur {
        let Some(n) = tree.node(id) else { break };
        if n.claims.claims(key) {
            events.push(AppEvent::Key {
                widget: Some(id),
                key,
            });
            return Dispatch::Consumed;
        }
        cur = n.parent;
    }
    if tree.window_claims.claims(key) {
        events.push(AppEvent::Key { widget: None, key });
        return Dispatch::Consumed;
    }

    // Built-in behavior of the focused widget (or of a lone list).
    let target = tree.focus.or_else(|| {
        let f = focusable(tree);
        (f.len() == 1).then(|| f[0])
    });
    if let Some(id) = target {
        let kind = tree.node(id).map(|n| n.kind);
        match kind {
            Some(WidgetKind::List) => {
                let n = tree.node_mut(id).unwrap();
                let len = n.rows.len();
                match key {
                    Key::Up | Key::Down => {
                        let mut st = ListState {
                            selected: n.selected as usize,
                            ..Default::default()
                        };
                        if st.step(if key == Key::Up { -1 } else { 1 }, len, n.wrap_selection) {
                            n.selected = st.selected as u32;
                            events.push(AppEvent::ListSelected {
                                widget: id,
                                row: n.selected,
                            });
                        }
                        return Dispatch::Consumed;
                    }
                    Key::Select if len > 0 => {
                        events.push(AppEvent::ListActivated {
                            widget: id,
                            row: n.selected,
                        });
                        return Dispatch::Consumed;
                    }
                    Key::Digit(d) if n.shortcuts => {
                        let row = if d == 0 { 9 } else { d as usize - 1 };
                        if row < len {
                            n.selected = row as u32;
                            events.push(AppEvent::ListActivated {
                                widget: id,
                                row: row as u32,
                            });
                        }
                        return Dispatch::Consumed;
                    }
                    _ => {}
                }
            }
            Some(WidgetKind::Input) => match key {
                Key::Star
                    if !crate::skin::is_touch(tree.model) && multitap_input(tree).is_some() =>
                {
                    tree.multitap.reset();
                    tree.picker.open();
                    return Dispatch::Consumed;
                }
                Key::Select => {
                    tree.multitap.reset();
                    let value = tree.node(id).map(|n| n.text.clone()).unwrap_or_default();
                    events.push(AppEvent::InputSubmitted { widget: id, value });
                    return Dispatch::Consumed;
                }
                Key::Up | Key::Down => {
                    let order = focusable(tree);
                    if let Some(pos) = order.iter().position(|w| *w == id) {
                        let next = if key == Key::Up {
                            pos.checked_sub(1)
                        } else {
                            Some(pos + 1)
                        };
                        if let Some(w) = next.and_then(|i| order.get(i)).copied() {
                            tree.focus(Some(w));
                            events.push(AppEvent::Focused { widget: w });
                        }
                    }
                    return Dispatch::Consumed;
                }
                _ => {
                    let mut tap = std::mem::take(&mut tree.multitap);
                    let n = tree.node_mut(id).unwrap();
                    let e = widgets::edit_key(
                        &mut n.text,
                        &mut n.cursor,
                        n.mode,
                        n.max_len as usize,
                        &mut tap,
                        key,
                        now_ms,
                    );
                    let value = n.text.clone();
                    tree.multitap = tap;
                    match e {
                        Edit::Changed => {
                            events.push(AppEvent::InputChanged { widget: id, value });
                            return Dispatch::Consumed;
                        }
                        Edit::Consumed => return Dispatch::Consumed,
                        Edit::Ignored => {}
                    }
                }
            },
            Some(WidgetKind::Scroll) => {
                let line = tree.metrics.line_height as i32;
                let n = tree.node_mut(id).unwrap();
                let max = (n.content_h as i32 - n.rect.h as i32).max(0);
                match key {
                    Key::Up => {
                        n.scroll_y = (n.scroll_y as i32 - line).max(0) as u16;
                        return Dispatch::Consumed;
                    }
                    Key::Down => {
                        n.scroll_y = (n.scroll_y as i32 + line).min(max) as u16;
                        return Dispatch::Consumed;
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }
    // A list that lost focus to an input above it: Up/Down from a list at
    // its ends could move focus, but stock lists wrap instead, so nothing
    // more here.
    if key == Key::Cancel {
        events.push(AppEvent::CloseRequested);
        return Dispatch::Consumed;
    }
    Dispatch::Ignored
}

pub(crate) fn dispatch_key(view: &AppView, key: Key) -> bool {
    dispatch(view, key, clock::mono_ms()) == Dispatch::Consumed
}
