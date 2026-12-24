//! The key legends as SVG, rasterized: one picture over the whole face
//! (`Panel::extent`), transparent but for the ink.  The icons are those of
//! `web/src/lib/phoneIcons.tsx`; the type is Roboto Bold, and on the Edge B
//! series' dial keys Roboto Light.

use crate::panel::{Legend, Panel, Parts};
use resvg::{tiny_skia, usvg};
use std::fmt::Write;
use std::path::Path;

/// An RGBA picture, row by row, not premultiplied.
pub struct Rgba {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u8>,
}

const CUT: &str = "#17181a";

/// A handset as the phones print it: a C-shaped handle opening to the
/// right, and the earpiece and the mouthpiece as two caps at the handle's
/// ends, each set apart from the handle by a narrow gap.  20 high and 10
/// wide, centered on the origin, placed by `transform`.
fn handset(c: &str, transform: &str) -> String {
    format!(
        r#"<g transform="{transform}"><path d="M1.7-8.05C-4.63-8.05-4.63 8.05 1.7 8.05" fill="none" stroke="{c}" stroke-width="4.5"/><rect x="2.5" y="-10" width="2.7" height="5.4" rx="1.1" fill="{c}"/><rect x="2.5" y="4.6" width="2.7" height="5.4" rx="1.1" fill="{c}"/></g>"#
    )
}

/// The handset leaning back, earpiece up and to the left (hold, redial).
const LEANING: &str = "translate(9.6 14.2) rotate(-45) scale(.9)";

/// The Edge B series' handset: drawn in outline, leaning like `LEANING`, in
/// the lower left of the box.
fn outlined_handset(c: &str) -> String {
    format!(
        r#"<path d="M5 -9Q5 -10.5 3.5 -10.5H-.5Q-5.5 -10.5 -5.5 0T-.5 10.5H3.5Q5 10.5 5 9V6.6Q5 5.5 4 5.5H1.5Q-1.5 5.5 -1.5 0T1.5 -5.5H4Q5 -5.5 5 -6.6Z" transform="translate(9 14.6) rotate(-45) scale(.62)" fill="none" stroke="{c}" stroke-width="{}" stroke-linejoin="round"/>"#,
        1.5 / 0.62
    )
}

/// `body` crossed by the line `slash`, with a narrow gap cut out of the
/// body on each side of the line.
fn slashed(name: &str, body: &str, slash: &str, c: &str) -> String {
    format!(
        r##"<mask id="{name}-cut" maskUnits="userSpaceOnUse" x="-2" y="-2" width="28" height="28"><rect x="-2" y="-2" width="28" height="28" fill="#fff"/><path d="{slash}" stroke="#000" stroke-width="4.6" stroke-linecap="round"/></mask><g mask="url(#{name}-cut)">{body}</g><path d="{slash}" stroke="{c}" stroke-width="2" stroke-linecap="round"/>"##
    )
}

/// An icon in a 24 x 24 box.
fn icon(name: &str, c: &str) -> String {
    let s = format!(r#"fill="none" stroke="{c}" stroke-linecap="round" stroke-linejoin="round""#);
    match name {
        "check" => format!(r#"<path d="M4 13l5.5 5.5L20 6" {s} stroke-width="4"/>"#),
        "x" => format!(r#"<path d="M5 5l14 14M19 5L5 19" {s} stroke-width="4.5"/>"#),
        "up" => format!(r#"<path d="M5 16l7-7 7 7" {s} stroke-width="4"/>"#),
        "down" => format!(r#"<path d="M5 8l7 7 7-7" {s} stroke-width="4"/>"#),
        "left" => format!(r#"<path d="M16 5l-7 7 7 7" {s} stroke-width="4"/>"#),
        "right" => format!(r#"<path d="M8 5l7 7-7 7" {s} stroke-width="4"/>"#),
        "page-left" => format!(r#"<path d="M17 4.5L6 12l11 7.5z" fill="{c}"/>"#),
        "page-right" => format!(r#"<path d="M7 4.5L18 12 7 19.5z" fill="{c}"/>"#),
        "minus" => format!(r#"<path d="M4 12h16" {s} stroke-width="4"/>"#),
        "plus" => format!(r#"<path d="M4 12h16M12 4v16" {s} stroke-width="4"/>"#),
        // The dial pad's star: six square-ended arms.
        "asterisk" => format!(
            r#"<path d="M12 2v20M3.34 7l17.32 10M3.34 17l17.32-10" fill="none" stroke="{c}" stroke-width="3.4"/>"#
        ),
        "msgs" => format!(
            r#"<rect x="1" y="5" width="22" height="14" rx="1.5" fill="{c}"/><path d="M1.5 6l10.5 8L22.5 6" fill="none" stroke="{CUT}" stroke-width="1.6"/>"#
        ),
        "xfer" => format!(
            r#"{}<path d="M9.6 12h5.6M13 8.8l3.2 3.2-3.2 3.2" {s} stroke-width="2.2"/>{}"#,
            handset(c, "translate(3 12) scale(.9)"),
            handset(c, "translate(21 12) scale(.9)")
        ),
        "redial" => format!(
            r#"{}<path d="M14.4 6.06A4.2 4.2 0 1 0 19.8 3.56" fill="none" stroke="{c}" stroke-width="2"/><path d="M16.15 3.3L19.8.9v4.8z" fill="{c}"/>"#,
            handset(c, LEANING)
        ),
        "hold" => format!(
            r#"{}<path d="M16.3 2.8v6.4M20.1 2.8v6.4" fill="none" stroke="{c}" stroke-width="2.2"/>"#,
            handset(c, LEANING)
        ),
        "conf" => format!(
            "{}{}{}",
            handset(c, "translate(3.8 12) scale(.8)"),
            handset(c, "translate(12 12) scale(.8)"),
            handset(c, "translate(20.2 12) scale(.8)")
        ),
        "info" => format!(
            r#"<circle cx="12" cy="12" r="10" fill="{c}"/><path d="M12 10.5v7" stroke="{CUT}" stroke-width="3.2" stroke-linecap="round"/><circle cx="12" cy="6.2" r="1.9" fill="{CUT}"/>"#
        ),
        "apps" => format!(
            r#"<path d="M4 10.5l8-3 8 3v8.5l-8 3-8-3z" fill="{c}"/><path d="M4 10.5L1 6.5l8-3 3 4M20 10.5l3-4-8-3-3 4" {s} stroke-width="1.8"/><path d="M12 13.5V22" stroke="{CUT}" stroke-width="1.4"/>"#
        ),
        "dir" => format!(
            r#"<circle cx="7.5" cy="7" r="3.4" fill="{c}"/><circle cx="16.5" cy="7" r="3.4" fill="{c}"/><path d="M1.5 21q0-9 6-9t6 9zM10.5 21q0-9 6-9t6 9z" fill="{c}"/>"#
        ),
        "menu" => format!(
            r#"<path d="M5 11.5h14M5 16h14M5 20.5h14" fill="none" stroke="{c}" stroke-width="2.6"/><path d="M10 5l2.5 2.5L17.5 2" {s} stroke-width="2.2"/>"#
        ),
        "status" => format!(
            r#"<circle cx="12" cy="12" r="9" {s} stroke-width="2.4"/><path d="M7 12h10" {s} stroke-width="3"/>"#
        ),
        // New family (D60, D65): drawn face on.
        "headset" => format!(
            r#"<path d="M5.4 11.5v-1a6.6 7.4 0 0 1 13.2 0v1" {s} stroke-width="1.5"/><rect x="3.6" y="9.4" width="3.6" height="7.8" rx="1.3" fill="{c}"/><rect x="16.8" y="9.4" width="3.6" height="7.8" rx="1.3" fill="{c}"/><path d="M3.1 11.5L1 13.3l2.1 1.8zM20.9 11.5l2.1 1.8-2.1 1.8z" fill="{c}"/><path d="M18.6 17.2q0 2.9-3.3 3.5" {s} stroke-width="1.4"/><circle cx="14.2" cy="20.8" r="1.25" fill="none" stroke="{c}" stroke-width="1.1"/>"#
        ),
        "speaker" => format!(
            r#"<path d="M2.2 10.7l1.5-1.9h2.4v6.4H3.7l-1.5-1.9z" fill="{c}"/><path d="M6.1 10.1Q7.2 4.8 9.6 4.8a4.4 7.2 0 0 1 0 14.4Q7.2 19.2 6.1 13.9z" {s} stroke-width="1.5"/><path d="M15.6 6.6a8.6 8.6 0 0 1 0 10.8M19 4a12 12 0 0 1 0 16" {s} stroke-width="1.8"/>"#
        ),
        "mute" => slashed(
            "mute",
            &format!(
                r#"<path d="M8.7 11.2V5.2q0-3.2 3.3-3.2t3.3 3.2v6z" fill="{c}"/><rect x="8.7" y="12.1" width="6.6" height="2.5" fill="{c}"/><path d="M6.9 13.2q0 4.6 5.1 4.6t5.1-4.6M8.3 21.1q3.7 1.9 7.4 0" {s} stroke-width="1.6"/>"#
            ),
            "M3.6 14.6L20.6 4.4",
            c,
        ),
        // Old family (D40, D50, D70): drawn turned, as on those phones.
        "headset-turned" => format!(
            r#"<path d="M5.3 14.6C4.1 7.3 10.1 2.4 15.6 5.4" {s} stroke-width="1.5"/><circle cx="7.6" cy="16" r="3.5" fill="{c}"/><circle cx="16.4" cy="8.9" r="3" fill="{c}"/><path d="M8.1 19.9q4.3 2.4 9.2-.6" {s} stroke-width="1.5"/>"#
        ),
        "speaker-turned" => format!(
            r#"<ellipse cx="9.6" cy="14.6" rx="4.4" ry="5.2" transform="rotate(-35 9.6 14.6)" {s} stroke-width="1.5"/><circle cx="6.7" cy="17.3" r="2.1" {s} stroke-width="1.5"/><path d="M9.1 5.6a9 9 0 0 1 9.4 9.4M10.2 1.9a12.6 12.6 0 0 1 11.9 12" {s} stroke-width="1.6"/>"#
        ),
        "mute-turned" => slashed(
            "mute-turned",
            &format!(
                r#"<rect x="9.3" y="2.4" width="5.4" height="10.8" rx="2.7" fill="{c}"/><path d="M7.3 10.6q0 5.9 4.7 5.9t4.7-5.9M12 16.5v2.6M8.7 20.6q3.3 1.8 6.6 0" {s} stroke-width="1.6"/>"#
            ),
            "M4.4 14.8L19.8 5.4",
            c,
        ),
        // Edge B series: thin lines.
        "edge-b-home" => format!(
            r#"<path d="M3.2 11.6L12 3.6l8.8 8M6.6 12.4L12 7.5l5.4 4.9V20h-3.6v-4.6h-3.6V20H6.6z" {s} stroke-width="1.5"/>"#
        ),
        "edge-b-back" => format!(r#"<path d="M15 4.8L8 12l7 7.2" {s} stroke-width="1.6"/>"#),
        "edge-b-hold" => format!(
            r#"{}<path d="M16.4 3.4v5.2M19.6 3.4v5.2" {s} stroke-width="1.6"/>"#,
            outlined_handset(c)
        ),
        "edge-b-xfer" => format!(
            r#"{}<path d="M14.4 6h6.4M18.2 3.4L20.8 6l-2.6 2.6" {s} stroke-width="1.5"/>"#,
            outlined_handset(c)
        ),
        "edge-b-headset" => format!(
            r#"<path d="M5.8 13v-1.6a6.2 6.2 0 0 1 12.4 0V13" {s} stroke-width="1.5"/><rect x="4.2" y="12" width="3.6" height="6.6" rx="1.6" {s} stroke-width="1.4"/><rect x="16.2" y="12" width="3.6" height="6.6" rx="1.6" {s} stroke-width="1.4"/><path d="M18 18.6q0 2.6-3.6 2.8" {s} stroke-width="1.4"/><circle cx="13.4" cy="21.4" r="1.2" fill="{c}"/>"#
        ),
        "edge-b-speaker" => format!(
            r#"<path d="M3.6 9.6h3.2l4.6-4v12.8l-4.6-4H3.6z" {s} stroke-width="1.5"/><path d="M14.6 9.2a4 4 0 0 1 0 5.6M17.4 6.6a7.6 7.6 0 0 1 0 10.8" {s} stroke-width="1.5"/>"#
        ),
        "edge-b-mute" => format!(
            r#"<rect x="9.6" y="3" width="4.8" height="10" rx="2.4" {s} stroke-width="1.5"/><path d="M6.8 11.4a5.2 5.2 0 0 0 10.4 0M12 16.6v3.6" {s} stroke-width="1.5"/><path d="M5 19.6L19 4.4" {s} stroke-width="1.5"/>"#
        ),
        // A check in a ring, on the silver key.
        "edge-b-select" => format!(
            r#"<circle cx="12" cy="12" r="9.4" {s} stroke-width="1.1"/><path d="M8.2 12l2.8 3 5-5.6" {s} stroke-width="1.3"/>"#
        ),
        "edge-b-more" => format!(
            r#"<circle cx="6" cy="12" r="1.6" fill="{c}"/><circle cx="12" cy="12" r="1.6" fill="{c}"/><circle cx="18" cy="12" r="1.6" fill="{c}"/>"#
        ),
        "edge-b-star" => {
            format!(r#"<path d="M12 4v16M5.07 8l13.86 8M5.07 16l13.86-8" {s} stroke-width="1.5"/>"#)
        }
        "edge-b-plus" => format!(r#"<path d="M5 12h14M12 5v14" {s} stroke-width="1.5"/>"#),
        "edge-b-minus" => format!(r#"<path d="M5 12h14" {s} stroke-width="1.5"/>"#),
        // VVX: bold outlines; thin chevrons on the navigation ring.
        "vvx-home" => format!(
            r#"<path d="M3 12.2L12 4.2l9 8M6.2 10.2V20h4.3v-5.4h3V20h4.3v-9.8" {s} stroke-width="2.1"/>"#
        ),
        "vvx-up" => format!(r#"<path d="M5 15.5l7-7 7 7" {s} stroke-width="1.6"/>"#),
        "vvx-down" => format!(r#"<path d="M5 8.5l7 7 7-7" {s} stroke-width="1.6"/>"#),
        "vvx-left" => format!(r#"<path d="M15.5 5l-7 7 7 7" {s} stroke-width="1.6"/>"#),
        "vvx-right" => format!(r#"<path d="M8.5 5l7 7-7 7" {s} stroke-width="1.6"/>"#),
        "vvx-dot" => format!(r#"<circle cx="12" cy="12" r="6" fill="{c}"/>"#),
        "vvx-square" => {
            format!(r#"<rect x="5" y="5" width="14" height="14" rx="1.6" {s} stroke-width="2.2"/>"#)
        }
        "vvx-xfer" => format!(
            r#"{}<path d="M9.2 12h5.4M12.6 9.6L15 12l-2.4 2.4" {s} stroke-width="2"/>{}"#,
            handset(c, "translate(4.6 12) scale(.9)"),
            handset(c, "translate(19.4 12) scale(-.9 .9)")
        ),
        "vvx-msgs" => format!(
            r#"<rect x="2.5" y="5.5" width="19" height="13" rx="1.4" {s} stroke-width="1.8"/><path d="M3.2 6.4l8.8 7 8.8-7" {s} stroke-width="1.8"/>"#
        ),
        "vvx-hold" => format!(
            r#"<circle cx="8" cy="16" r="5.2" {s} stroke-width="1.7"/><path d="M6.6 13.8v4.4M9.4 13.8v4.4" {s} stroke-width="1.7"/>{}"#,
            handset(c, "translate(15.6 9.6) rotate(-45) scale(.78)")
        ),
        "vvx-headset" => format!(
            r#"<path d="M5.4 13v-1.4a6.6 6.6 0 0 1 13.2 0V13" {s} stroke-width="2"/><rect x="3.6" y="11.6" width="4" height="7" rx="1.8" fill="{c}"/><rect x="16.4" y="11.6" width="4" height="7" rx="1.8" fill="{c}"/><path d="M18.4 18.6q0 2.8-3.8 3" {s} stroke-width="1.6"/>"#
        ),
        "vvx-speaker" => format!(
            r#"<path d="M3 9.4h3.6l5.2-4.4v14l-5.2-4.4H3z" fill="{c}"/><path d="M15 9a4.2 4.2 0 0 1 0 6M17.8 6.4a8 8 0 0 1 0 11.2" {s} stroke-width="1.9"/>"#
        ),
        "vvx-mute" => slashed(
            "vvx-mute",
            &format!(
                r#"<rect x="9.2" y="2.6" width="5.6" height="11" rx="2.8" fill="{c}"/><path d="M6.6 11.4a5.4 5.4 0 0 0 10.8 0M12 16.8v3.4M8.8 20.6h6.4" {s} stroke-width="1.7"/>"#
            ),
            "M5 19.4L19 4.6",
            c,
        ),
        "t5x-up" => format!(r#"<path d="M12 7l6 9H6z" fill="{c}"/>"#),
        "t5x-down" => format!(r#"<path d="M12 17l6-9H6z" fill="{c}"/>"#),
        "t5x-left" => format!(r#"<path d="M7 12l9-6v12z" fill="{c}"/>"#),
        "t5x-right" => format!(r#"<path d="M17 12L8 6v12z" fill="{c}"/>"#),
        "t5x-msgs" => {
            format!(r#"<path d="M3 5h18l-9 7.2zM1.5 7.2L12 15.6l10.5-8.4V19h-21z" fill="{c}"/>"#)
        }
        "t5x-xfer" => format!(
            r#"{}<path d="M7.6 13.4q1.3-1.5 3.4-1.5" {s} stroke-width="1.8"/><path d="M10.8 9.2l3.6 2.7-3.6 2.7z" fill="{c}"/>{}"#,
            handset(c, "translate(4.6 12) scale(.75)"),
            handset(c, "translate(20 12) scale(.75)")
        ),
        "t5x-redial" => format!(
            r#"<path d="M3.6 10.4C5.4 5 14 3.4 18.6 8M20.4 13.6C18.6 19 10 20.6 5.4 16" {s} stroke-width="2"/><path d="M21.6 11.4L15.6 10l4.6-4.8zM2.4 12.6L8.4 14l-4.6 4.8z" fill="{c}"/>"#
        ),
        _ => panic!("no icon {name}"),
    }
}

/// The legends alone, on a transparent ground, over `p.extent()`: every
/// key's but the page rocker's, or (`rocker`) the page rocker's alone,
/// which the model prints on the rocker's surface.
pub fn svg(p: &Panel, px_per_unit: f64, rocker: bool) -> String {
    let [x0, y0, x1, y1] = p.extent();
    let (w, h) = (x1 - x0, y1 - y0);
    let mut o = format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="{x0} {y0} {w} {h}" width="{}" height="{}">"#,
        (w * px_per_unit).round(),
        (h * px_per_unit).round()
    );
    let text = r#"font-family="Roboto" font-weight="700" text-anchor="middle""#;
    for k in &p.keys {
        let Some(l) = &k.legend else { continue };
        if matches!(l, Legend::Ends(..)) != rocker {
            continue;
        }
        let ink = k.ink;
        match l {
            Legend::Ends(a, b) => {
                // An icon toward each end of a wide key, and a fine line
                // across the middle, where the key pivots.
                let s = k.size.unwrap();
                for (name, cx) in [(a, k.cx - k.w / 2.0 + 11.0), (b, k.cx + k.w / 2.0 - 11.0)] {
                    let _ = write!(
                        o,
                        r#"<g transform="translate({} {}) scale({})">{}</g>"#,
                        cx - s / 2.0,
                        k.cy - s / 2.0,
                        s / 24.0,
                        icon(name, ink)
                    );
                }
                let _ = write!(
                    o,
                    r##"<rect x="{}" y="{}" width="0.9" height="{}" fill="#9aa1a8"/>"##,
                    k.cx - 0.45,
                    k.cy - k.h / 2.0,
                    k.h
                );
            }
            Legend::Icon(name) => {
                let s = k.size.unwrap_or(16.0);
                let _ = write!(
                    o,
                    r#"<g transform="translate({} {}) scale({})">{}</g>"#,
                    k.cx - s / 2.0,
                    k.cy - s / 2.0,
                    s / 24.0,
                    icon(name, ink)
                );
            }
            Legend::Text(t) => {
                let fs = k.size.unwrap();
                let _ = write!(
                    o,
                    r#"<text x="{}" y="{}" font-size="{fs}" fill="{ink}" {text}>{t}</text>"#,
                    k.cx,
                    k.cy + fs * 0.355
                );
            }
            Legend::Under(d, letters) => {
                // A light digit, and a row of letters under the digit; a
                // key without the row has the digit in the middle.
                if let Some(letters) = letters.filter(|l| !l.is_empty()) {
                    let fs = k.h * 0.16;
                    let y = k.cy + k.h * 0.22 + fs * 0.355;
                    let _ = write!(
                        o,
                        r#"<text x="{}" y="{y}" font-size="{fs}" fill="{ink}" font-family="Roboto" font-weight="600" text-anchor="middle">{letters}</text>"#,
                        k.cx
                    );
                }
                let fs = k.h * 0.5;
                let yc = k.cy - if letters.is_some() { k.h * 0.11 } else { 0.0 };
                let _ = write!(
                    o,
                    r#"<text x="{}" y="{}" font-size="{fs}" fill="{ink}" font-family="Roboto" font-weight="300" text-anchor="middle">{d}</text>"#,
                    k.cx,
                    yc + fs * 0.355
                );
            }
            Legend::Beside(d, letters) => {
                // The digit and the letters share a baseline.
                let y = k.cy + k.h * 0.19;
                let star = *d == "*";
                if star {
                    let s = k.h * 0.44;
                    let _ = write!(
                        o,
                        r#"<g transform="translate({} {}) scale({})">{}</g>"#,
                        k.cx - k.w * 0.1 - s / 2.0,
                        k.cy - s / 2.0,
                        s / 24.0,
                        icon("asterisk", ink)
                    );
                }
                let (digit, small) = if star { ("", 0.4) } else { (*d, 0.2) };
                for (word, dx, size) in [(digit, -0.2, 0.52), (*letters, 0.2, small)] {
                    let _ = write!(
                        o,
                        r#"<text x="{}" y="{y}" font-size="{}" fill="{ink}" {text}>{word}</text>"#,
                        k.cx + k.w * dx,
                        k.h * size
                    );
                }
            }
            Legend::Digit(d, letters) => {
                if let Some(letters) = letters.filter(|l| !l.is_empty()) {
                    let fs = k.h * 0.23;
                    let y = k.cy - k.h * 0.27 + fs * 0.355;
                    let _ = write!(
                        o,
                        r#"<text x="{}" y="{y}" font-size="{fs}" fill="{ink}" {text}>{letters}</text>"#,
                        k.cx
                    );
                }
                // A key with a row for letters (empty on the 1 key) has the
                // digit below the row; a key without, in the middle.
                let fs = k.h * 0.52;
                let yc = k.cy + if letters.is_some() { k.h * 0.16 } else { 0.0 };
                let _ = write!(
                    o,
                    r#"<text x="{}" y="{}" font-size="{fs}" fill="{ink}" {text}>{d}</text>"#,
                    k.cx,
                    yc + fs * 0.355
                );
            }
        }
    }
    // The Edge B series' lamp rings, dark, in Headset, Speaker, and Mute.
    if let (Parts::EdgeB(e), false) = (&p.parts, rocker) {
        for &[cx, cy, r_out, r_in] in &e.rings {
            let _ = write!(
                o,
                r##"<circle cx="{cx}" cy="{cy}" r="{}" fill="none" stroke="#2b2b30" stroke-width="{}"/>"##,
                (r_out + r_in) / 2.0,
                r_out - r_in
            );
        }
    }
    o.push_str("</svg>");
    o
}

/// Draws `svg` with the repository's Roboto Bold, Regular, and Light.
pub fn rasterize(svg: &str, fonts: &Path) -> Result<Rgba, String> {
    let mut db = usvg::fontdb::Database::new();
    for name in ["Roboto-Bold.ttf", "Roboto-Regular.ttf", "Roboto-Light.ttf"] {
        let font = fonts.join(name);
        db.load_font_data(std::fs::read(&font).map_err(|e| format!("{}: {e}", font.display()))?);
    }
    let fonts = usvg::FontdbResolver::new(move || db);
    let resolvers = usvg::Resolvers {
        font: &fonts,
        ..Default::default()
    };
    let tree = usvg::Tree::from_str(svg, &usvg::Options::default(), &resolvers)
        .map_err(|e| e.to_string())?;
    let size = tree.size().to_int_size();
    let mut pm = tiny_skia::Pixmap::new(size.width(), size.height()).ok_or("an empty picture")?;
    resvg::render(&tree, tiny_skia::Transform::default(), &mut pm.as_mut());
    let mut px = pm.take();
    for p in px.as_chunks_mut::<4>().0 {
        let a = p[3] as u32;
        if a != 0 && a != 255 {
            for c in &mut p[..3] {
                *c = ((*c as u32 * 255 + a / 2) / a).min(255) as u8;
            }
        }
    }
    Ok(Rgba {
        width: size.width(),
        height: size.height(),
        pixels: px,
    })
}
