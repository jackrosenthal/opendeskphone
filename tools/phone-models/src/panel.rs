//! The front panels of the D40, D50, D60, D65, D70, D80, Edge B30, the
//! VVX, and the T5x, as data.
//!
//! The layouts are those of `web/src/lib/phones.ts` (the drawing the web
//! interface's Screen page uses, corrected against front photographs).
//! The families:
//!
//! - New (D60, D65): `newFamily()` in phones.ts.  Units are that drawing's
//!   units: the display is 303 units wide and 95.2 mm wide (a 4.3-inch
//!   480x272 panel), so one unit is 0.3142 mm.  The D65's paging control is
//!   one rocker as wide as the two columns of line keys (phones.ts draws
//!   two keys).
//! - Old (D40, D50, D70): `oldFamily()` in phones.ts.  The drawing has no
//!   physical scale; one unit is taken as 0.36 mm, which gives the D40, D50,
//!   and D70 the datasheet's widths (8.25, 10.5, and 12.5 inches).
//! - Touch (D80): measured from a retailer's front photograph, whose pixels
//!   are the units.  One unit is 0.229 mm, which gives the datasheet's
//!   width and height (22.5 and 20.8 cm).  The D80 has no keys.
//! - Edge B (B30): measured from HP's front render of the B10 and B20
//!   (B&H Photo's copy, 1500 pixels square), whose pixels are the units;
//!   the B30 adds two line keys right of the display.  The render's
//!   camera is close: the handset, standing well in front of the face,
//!   looks 5.7% larger than the handset is (see `edge_b`).  One unit is
//!   0.166 mm, which makes the body 166 mm wide: in B&H Photo's photograph
//!   of a B30's back, the openings of the RJ45 jacks (11.8 mm, for an
//!   11.7 mm plug) and of the RJ9 jacks (7.8 mm) are 0.192 mm a pixel, and
//!   the body is 865 pixels wide.  The datasheet's 7.1 cm (2.8 inch)
//!   display would make the body 200 mm wide, with the LCD's picture
//!   where the renders put the picture; the 2.8 inches must measure more
//!   of the LCD than the picture.
//! - VVX: `assets/vvx-front-panels.json`, in millimeters, four units to the
//!   millimeter, as in phones.ts.  Any entry of the JSON builds.
//! - T5x: `assets/yealink-front-panels.json`, likewise.

use crate::geom;

pub type P2 = (f64, f64);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ModelId {
    D40,
    D50,
    D60,
    D65,
    D70,
    D80,
    B30,
    Vvx150,
    Vvx201,
    Vvx300,
    Vvx400,
    Vvx250,
    Vvx350,
    Vvx450,
    Vvx500,
    Vvx600,
    T54w,
    T57w,
    T53w,
    T53c,
}

impl ModelId {
    pub const ALL: [ModelId; 20] = [
        ModelId::D40,
        ModelId::D50,
        ModelId::D60,
        ModelId::D65,
        ModelId::D70,
        ModelId::D80,
        ModelId::B30,
        ModelId::Vvx150,
        ModelId::Vvx201,
        ModelId::Vvx300,
        ModelId::Vvx400,
        ModelId::Vvx250,
        ModelId::Vvx350,
        ModelId::Vvx450,
        ModelId::Vvx500,
        ModelId::Vvx600,
        ModelId::T54w,
        ModelId::T57w,
        ModelId::T53w,
        ModelId::T53c,
    ];

    pub fn name(self) -> &'static str {
        match self {
            ModelId::D40 => "D40",
            ModelId::D50 => "D50",
            ModelId::D60 => "D60",
            ModelId::D65 => "D65",
            ModelId::D70 => "D70",
            ModelId::D80 => "D80",
            ModelId::B30 => "B30",
            ModelId::Vvx150 => "VVX150",
            ModelId::Vvx201 => "VVX201",
            ModelId::Vvx300 => "VVX300",
            ModelId::Vvx400 => "VVX400",
            ModelId::Vvx250 => "VVX250",
            ModelId::Vvx350 => "VVX350",
            ModelId::Vvx450 => "VVX450",
            ModelId::Vvx500 => "VVX500",
            ModelId::Vvx600 => "VVX600",
            ModelId::T54w => "T54W",
            ModelId::T57w => "T57W",
            ModelId::T53w => "T53W",
            ModelId::T53c => "T53C",
        }
    }

    /// A 132x64 display, one bit a pixel.
    pub fn is_mono(self) -> bool {
        matches!(self, ModelId::B30 | ModelId::Vvx150 | ModelId::Vvx201)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fill {
    Silver,
    Black,
    Teal,
    Housing,
    OldSilver,
    /// The Edge B series': the round keys' dark gray, the line and soft
    /// keys' gray, the Page key's lighter gray, and the silver Select key.
    EdgeRound,
    EdgeGray,
    EdgePage,
    EdgeSilver,
}

#[derive(Clone, Debug)]
pub enum Legend {
    Icon(&'static str),
    Text(&'static str),
    /// A digit, and the row of letters above the digit: `Some("")` for the
    /// 1 key (a row with nothing in the row), `None` for no row.
    Digit(&'static str, Option<&'static str>),
    /// An icon toward each end of a wide key (the page rocker).
    Ends(&'static str, &'static str),
    /// The Edge B series' dial keys: a light digit, and the row of letters
    /// under the digit (`Some("")` for a row with nothing in the row).
    Under(&'static str, Option<&'static str>),
    /// The T5x series' dial keys: a digit, and the letters right of the
    /// digit.
    Beside(&'static str, &'static str),
}

#[derive(Clone, Debug)]
pub struct Key {
    pub id: String,
    pub cx: f64,
    pub cy: f64,
    pub w: f64,
    pub h: f64,
    pub r: f64,
    pub fill: Fill,
    pub ink: &'static str,
    pub legend: Option<Legend>,
    pub size: Option<f64>,
    /// Drawn as part of a bar (the volume keys, the navigation keys): no
    /// key of the key's own.
    pub bare: bool,
    /// The top and bottom edges bow outward by this much at the middle (the
    /// dial keys).
    pub arch: f64,
    /// Outline, in place of the box (the VVX's triangles); (cx, cy) then
    /// places the legend.
    pub outline: Option<Vec<P2>>,
}

pub struct NewParts {
    /// The two panels' bounding box; the panels meet at `split`.
    pub face: [f64; 4],
    pub split: f64,
    pub mwi: [f64; 4],
    pub nav_disc: [f64; 3],
}

pub struct OldParts {
    pub body: Vec<P2>,
    pub body_top: f64,
    pub body_bottom: f64,
    pub housing: Vec<P2>,
    pub housing_box: [f64; 4],
    pub bezel: [f64; 5],
    pub side_frame: Option<[f64; 5]>,
    pub paper: Vec<([f64; 4], &'static str)>,
    pub hook: [f64; 5],
    pub ring: [f64; 3],
    pub mwi: Vec<P2>,
}

pub struct TouchParts {
    /// The body's box (x0, y0, x1, y1) and the corners' radius.
    pub face: [f64; 5],
    /// The glass's inset from the body's edge.
    pub glass_inset: f64,
    /// The cradle's outline: left of the body, and under the body's left
    /// edge.
    pub cradle: Vec<P2>,
    /// The speaker's slots in the cradle: x, y, w, h.
    pub grille: Vec<[f64; 4]>,
    pub mwi: [f64; 4],
}

pub struct EdgeBParts {
    /// The body's box (x0, y0, x1, y1) and the corners' radius.
    pub face: [f64; 5],
    /// The two pockets the handset's ends rest in, the earpiece's and the
    /// mouthpiece's: where the rim leaves the face along the handset, y0
    /// and y1, and the radius of the rim's corners at the ends across the
    /// handset.  Across, the rim follows the handset's outline, and a y1 at
    /// the handset's end follows the handset's end.
    pub pockets: [[f64; 3]; 2],
    /// The two panels: x0, x1, the top, where the glossy upper panel meets
    /// the matte lower panel, the bottom, and the outer corners' radius.
    pub panels: [f64; 6],
    /// The step in the lower panel's top edge under the Page key: x, y, w, h.
    pub notch: [f64; 4],
    pub mwi: [f64; 4],
    /// The navigation ring: center, the rim's, the ring's, and the inner
    /// rim's radii.
    pub nav: [f64; 5],
    /// The dark rim each round key sits in: center and radius.
    pub rims: Vec<[f64; 3]>,
    /// The volume rocker's rim: x, y, w, h.
    pub rocker_rim: [f64; 4],
    /// The soft keys' bar, cut in four: each key's x0 and x1, and the
    /// bar's y, height, and end radius.
    pub soft: Vec<(f64, f64)>,
    pub soft_bar: [f64; 3],
    /// The line keys' lamps: x, y, w, h.
    pub leds: Vec<[f64; 4]>,
    /// The lamp rings in Headset, Speaker, and Mute: center, outer and
    /// inner radius.
    pub rings: Vec<[f64; 4]>,
    /// The grille's holes in the face between the pockets: centers.
    pub grille: Vec<P2>,
}

/// What `assets/vvx-front-panels.json` leaves out, from the RE notes: the
/// colors that phones.ts's `vvxTrims` gives, and the side profile.
#[derive(Clone, Copy)]
pub struct VvxStyle {
    pub body: &'static str,
    /// The side rails' and the display panel's colors, where they differ
    /// from the body's.
    pub rails: Option<&'static str>,
    pub panel: Option<&'static str>,
    /// Gray rims around the keys, and grooves from the line keys to the
    /// display panel.
    pub rims: bool,
    pub grooves: bool,
    /// The face slab's thickness (millimeters).
    pub thick: f64,
    /// The face's angle from the desk on the stand.
    pub tilt_deg: f64,
    /// A straight bar, not a banana.
    pub bar_handset: bool,
}

/// A lamp of a key's own, dark: a dot (center and radius), a lens in the
/// key's cap (x, y, w, h), or a ring around the key (outer and inner
/// outlines, with as many points).
pub enum VvxLamp {
    Dot([f64; 3]),
    Lens([f64; 4]),
    Ring(Vec<P2>, Vec<P2>),
}

pub struct VvxParts {
    pub style: VvxStyle,
    /// The console's box (x0, y0, x1, y1), and on the bowed body the radii
    /// of the top and bottom edges' arcs.
    pub console: [f64; 4],
    pub arcs: Option<P2>,
    /// The side rails: x, y, w, h.
    pub rails: Vec<[f64; 4]>,
    /// The parting lines' inset from the console's sides.
    pub parting: Option<f64>,
    /// The cradle and the parts in the cradle: x, y, w, h.  `hook` is the
    /// hook housing, a block, or (`hook_pocket`) a pocket open at the top
    /// edge.
    pub cradle: [f64; 4],
    pub hook: [f64; 4],
    pub hook_pocket: bool,
    pub hookswitch: [f64; 4],
    pub tab: Option<[f64; 4]>,
    pub cup: [f64; 4],
    /// The display panel: raised around the display, or a strip down to
    /// the display.
    pub display_panel: Option<[f64; 4]>,
    /// The VVX 500's and 600's center column: the column, the logo band,
    /// and the keypad panel.
    pub center_panel: Option<[[f64; 4]; 3]>,
    /// The keypad panel of the VVX 150, 250, 350, and 450: the panel, the
    /// navigation ring's well, the bar under Back and Home, and the box
    /// whose diagonal the mute groove follows.
    pub keypad_panel: Option<[[f64; 4]; 4]>,
    pub window: [f64; 4],
    pub glass: Option<[f64; 4]>,
    pub grille: [f64; 4],
    /// The grille's round holes, center and radius; none for a grille of
    /// slots.
    pub holes: Vec<[f64; 3]>,
    pub mwi: [f64; 4],
    /// The navigation ring: center, Select's radius, and the ring's
    /// radius; and whether the ring splits on the diagonals.
    pub nav: Option<[f64; 4]>,
    pub nav_x: bool,
    /// The volume rocker: x, y, w, h.
    pub rocker: Option<[f64; 4]>,
    pub lamps: Vec<VvxLamp>,
    /// Outlines under the keys: dark wells, and rims (light on a rail).
    pub wells: Vec<Vec<P2>>,
    pub rims: Vec<(Vec<P2>, bool)>,
}

impl VvxParts {
    /// The console's top edge at `x`.
    pub fn top(&self, x: f64) -> f64 {
        let [x0, y0, x1, _] = self.console;
        let Some((r, _)) = self.arcs else { return y0 };
        let m = (x0 + x1) / 2.0;
        y0 + r - (r * r - (x - m).powi(2)).sqrt()
    }

    /// The console's bottom edge at `x`.
    pub fn bottom(&self, x: f64) -> f64 {
        let [x0, _, x1, y1] = self.console;
        let Some((_, r)) = self.arcs else { return y1 };
        let m = (x0 + x1) / 2.0;
        y1 - r + (r * r - (x - m).powi(2)).sqrt()
    }

    /// The bowed console's outline: straight sides, the arcs, and rounded
    /// corners of radius `rc`.
    pub fn outline(&self, rc: f64) -> Vec<P2> {
        let [x0, _, x1, _] = self.console;
        let n = 48;
        let mut pts = Vec::new();
        let corner = |pts: &mut Vec<P2>, from: P2, at: P2, to: P2| {
            pts.push(from);
            pts.extend(quad(from, at, to, 6));
        };
        corner(
            &mut pts,
            (x0, self.top(x0) + rc),
            (x0, self.top(x0)),
            (x0 + rc, self.top(x0 + rc)),
        );
        pts.extend((1..n).map(|i| {
            let x = x0 + rc + (x1 - x0 - 2.0 * rc) * i as f64 / n as f64;
            (x, self.top(x))
        }));
        corner(
            &mut pts,
            (x1 - rc, self.top(x1 - rc)),
            (x1, self.top(x1)),
            (x1, self.top(x1) + rc),
        );
        corner(
            &mut pts,
            (x1, self.bottom(x1) - rc),
            (x1, self.bottom(x1)),
            (x1 - rc, self.bottom(x1 - rc)),
        );
        pts.extend((1..n).map(|i| {
            let x = x1 - rc - (x1 - x0 - 2.0 * rc) * i as f64 / n as f64;
            (x, self.bottom(x))
        }));
        corner(
            &mut pts,
            (x0 + rc, self.bottom(x0 + rc)),
            (x0, self.bottom(x0)),
            (x0, self.bottom(x0) - rc),
        );
        pts
    }

    /// A band across the console from the top edge down to `y1`, its
    /// lower corners rounded by `r`; on the rectangular body a corner at
    /// the body's corner follows the body's, of radius `rc`.
    pub fn band(&self, x0: f64, x1: f64, y1: f64, r: f64, rc: f64) -> Vec<P2> {
        let [_, y0, cx1, _] = self.console;
        if self.arcs.is_none() {
            let at = |x: f64| if (x - cx1).abs() < rc { rc } else { 0.0 };
            return geom::rrect(x0, y0, x1 - x0, y1 - y0, [at(x0), at(x1), r, r], 6);
        }
        let mut pts: Vec<P2> = (0..=32)
            .map(|i| {
                let x = x0 + (x1 - x0) * i as f64 / 32.0;
                (x, self.top(x))
            })
            .collect();
        pts.push((x1, y1 - r));
        pts.extend(quad((x1, y1 - r), (x1, y1), (x1 - r, y1), 6));
        pts.push((x0 + r, y1));
        pts.extend(quad((x0 + r, y1), (x0, y1), (x0, y1 - r), 6));
        pts
    }
}

/// The base is an upright column, the cradle, joined to a console whose top
/// edge is at `step`; the display stands over the console.
pub struct T5xParts {
    pub width: f64,
    pub height: f64,
    pub radius: f64,
    /// The cradle's width and top edge.
    pub cradle: f64,
    pub top: f64,
    pub step: f64,
    pub strip: [f64; 4],
    pub pocket: [f64; 4],
    pub hookswitch: [f64; 4],
    pub tab: [f64; 4],
    pub cup: [f64; 4],
    /// The centers of the grille's oval holes.
    pub holes: Vec<P2>,
    pub screen: [f64; 4],
    pub screen_radius: f64,
    /// The neck's left edge and width.
    pub neck: P2,
    pub neck_silver: bool,
    pub mwi: [f64; 4],
    /// The disc under the navigation keys: center and radius.
    pub nav: Option<[f64; 3]>,
    pub rocker: [f64; 4],
    /// The line keys' lamps.
    pub lenses: Vec<[f64; 4]>,
    /// Printed polylines from the line keys to the display.
    pub leaders: Vec<Vec<P2>>,
}

impl T5xParts {
    /// Whether `k` is on the display's housing, not on the base.
    pub fn on_screen(&self, k: &Key) -> bool {
        k.cy < self.screen[1] + self.screen[3]
    }
}

pub enum Parts {
    New(NewParts),
    Old(OldParts),
    Touch(TouchParts),
    EdgeB(EdgeBParts),
    Vvx(Box<VvxParts>),
    T5x(Box<T5xParts>),
}

/// What the display shows the picture on: a color panel, or a gray LCD,
/// backlit or not.
#[derive(Clone, Copy)]
pub enum Lcd {
    Color,
    Gray { backlight: bool },
}

pub struct Panel {
    pub parts: Parts,
    pub unit_mm: f64,
    /// The face's angle from the desk on the stand.
    pub tilt_deg: f64,
    pub lcd: Lcd,
    pub center: P2,
    pub keys: Vec<Key>,
    pub display: [f64; 4],
    pub side: Option<[f64; 4]>,
    /// The cradle's box: x0, y0, x1, y1.
    pub wing: [f64; 4],
    /// The cradle's cups: box, and the corners' radii (top left, top right,
    /// bottom right, bottom left).
    pub cups: Vec<([f64; 4], [f64; 4])>,
    pub handset: [f64; 4],
    /// The joined bars (x, y, w, h, r) and the lines across them.
    pub bars: Vec<[f64; 5]>,
    pub bar_splits: Vec<[f64; 3]>,
    /// Printed lines: x0, y0, x1, y1.
    pub lines: Vec<[f64; 4]>,
}

impl Panel {
    /// Black, on the tent stand: the new family, and the D80.
    pub fn is_new(&self) -> bool {
        matches!(self.parts, Parts::New(_) | Parts::Touch(_))
    }

    /// The box the legends cover (units): the whole outline of the phone's
    /// face.
    pub fn extent(&self) -> [f64; 4] {
        match &self.parts {
            Parts::New(n) => n.face,
            Parts::Touch(t) => [t.face[0], t.face[1], t.face[2], t.face[3]],
            Parts::EdgeB(e) => [e.face[0], e.face[1], e.face[2], e.face[3]],
            Parts::Vvx(v) => [v.cradle[0], v.console[1], v.console[2], v.console[3]],
            Parts::T5x(t) => [0.0, 0.0, t.width, t.height],
            Parts::Old(o) => {
                let (lo, hi) = x_range(&o.body);
                [lo, o.housing_box[1], hi, o.body_bottom]
            }
        }
    }
}

pub fn x_range(pts: &[P2]) -> (f64, f64) {
    pts.iter().fold((f64::MAX, f64::MIN), |(lo, hi), p| {
        (lo.min(p.0), hi.max(p.0))
    })
}

pub const WHITE: &str = "#f2f3f4";
const KEY_INK: &str = "#69727d";
const DIGITS: [&str; 12] = ["1", "2", "3", "4", "5", "6", "7", "8", "9", "*", "0", "#"];

fn letters(d: &str) -> Option<&'static str> {
    Some(match d {
        "1" => "",
        "2" => "ABC",
        "3" => "DEF",
        "4" => "GHI",
        "5" => "JKL",
        "6" => "MNO",
        "7" => "PQRS",
        "8" => "TUV",
        "9" => "WXYZ",
        _ => return None,
    })
}

fn word(id: &str) -> &'static str {
    match id {
        "msgs" => "Msgs",
        "xfer" => "Transfer",
        "redial" => "Redial",
        "hold" => "Hold",
        "conf" => "Conf",
        "info" => "Info",
        _ => unreachable!("{id}"),
    }
}

/// The star is drawn, centered; the 1 has a row for letters with none in
/// the row, so that the 1 stands where the other digits stand; the pound
/// sign, and the new family's 0, have no row and are centered.  The old
/// family prints OPER above the 0.
fn dial_legend(d: &'static str, old: bool) -> Legend {
    if d == "*" {
        return Legend::Icon("asterisk");
    }
    Legend::Digit(
        d,
        if old && d == "0" {
            Some("OPER")
        } else {
            letters(d)
        },
    )
}

#[allow(clippy::too_many_arguments)]
fn key<'a>(
    out: &'a mut Vec<Key>,
    id: &str,
    cx: f64,
    cy: f64,
    w: f64,
    h: f64,
    r: f64,
    fill: Fill,
) -> &'a mut Key {
    out.push(Key {
        id: id.into(),
        cx,
        cy,
        w,
        h,
        r,
        fill,
        ink: WHITE,
        legend: None,
        size: None,
        bare: false,
        arch: 0.0,
        outline: None,
    });
    out.last_mut().unwrap()
}

impl Key {
    fn legend(&mut self, ink: &'static str, legend: Legend, size: f64) -> &mut Key {
        self.ink = ink;
        self.legend = Some(legend);
        self.size = Some(size);
        self
    }

    fn bare(&mut self) -> &mut Key {
        self.bare = true;
        self
    }

    fn arch(&mut self, a: f64) -> &mut Key {
        self.arch = a;
        self
    }
}

/// Points of a quadratic Bezier curve, without the first.
fn quad(p0: P2, c: P2, p1: P2, n: usize) -> Vec<P2> {
    (1..=n)
        .map(|i| {
            let t = i as f64 / n as f64;
            let (a, b, d) = ((1.0 - t) * (1.0 - t), 2.0 * (1.0 - t) * t, t * t);
            (a * p0.0 + b * c.0 + d * p1.0, a * p0.1 + b * c.1 + d * p1.1)
        })
        .collect()
}

#[derive(Clone, Copy)]
enum Seg {
    L(P2),
    Q(P2, P2),
}

/// An outline from a start point and segments.
fn path(start: P2, segs: &[Seg]) -> Vec<P2> {
    let mut pts = vec![start];
    for s in segs {
        match *s {
            Seg::L(p) => pts.push(p),
            Seg::Q(c, p) => {
                let last = *pts.last().unwrap();
                pts.extend(quad(last, c, p, 16));
            }
        }
    }
    let (first, last) = (pts[0], *pts.last().unwrap());
    if (last.0 - first.0).abs() < 1e-6 && (last.1 - first.1).abs() < 1e-6 {
        pts.pop();
    }
    pts
}

// ------------------------------------------------------------ new family

/// The new family's face (x0, y0, x1, y1), and one unit in millimeters.
pub const NEW_FACE: [f64; 4] = [268.0, 112.0, 758.0, 715.0];
pub const NEW_UNIT_MM: f64 = 95.2 / 303.0;

fn new_family(line_keys: usize, rocker: bool) -> Panel {
    let mut keys = Vec::new();
    let line_pos = [
        (655.0, 168.0),
        (697.0, 190.0),
        (655.0, 215.0),
        (697.0, 240.0),
        (655.0, 265.0),
        (697.0, 289.0),
    ];
    for (i, &(cx, cy)) in line_pos[..line_keys].iter().enumerate() {
        key(
            &mut keys,
            &format!("line{}", i + 1),
            cx,
            cy,
            30.0,
            16.0,
            8.0,
            Fill::Silver,
        );
    }
    if rocker {
        // The page rocker: one key as wide as the two columns of line keys
        // together, with an arrow at each end.
        let left = line_pos.iter().map(|p| p.0).fold(f64::MAX, f64::min) - 15.0;
        let right = line_pos.iter().map(|p| p.0).fold(f64::MIN, f64::max) + 15.0;
        key(
            &mut keys,
            "page",
            (left + right) / 2.0,
            327.0,
            right - left,
            16.0,
            6.0,
            Fill::Silver,
        )
        .legend(KEY_INK, Legend::Ends("page-left", "page-right"), 11.0)
        .bare();
    }
    let soft_x = [355.0, 427.0, 500.0, 573.0];
    for (i, &cx) in soft_x.iter().enumerate() {
        key(
            &mut keys,
            &format!("sk{}", i + 1),
            cx,
            378.0,
            42.0,
            15.0,
            7.5,
            Fill::Silver,
        );
    }
    for (id, icon, cy) in [
        ("hdst", "headset", 462.0),
        ("spkr", "speaker", 514.0),
        ("mute", "mute", 566.0),
    ] {
        key(&mut keys, id, 327.0, cy, 46.0, 22.0, 11.0, Fill::Silver).legend(
            KEY_INK,
            Legend::Icon(icon),
            18.0,
        );
    }
    for (i, d) in DIGITS.iter().enumerate() {
        let (cx, cy) = (409.0 + (i % 3) as f64 * 59.0, 462.0 + (i / 3) as f64 * 51.5);
        key(&mut keys, d, cx, cy, 46.0, 35.0, 3.0, Fill::Black)
            .legend(WHITE, dial_legend(d, false), 15.5)
            .arch(1.9);
    }
    key(&mut keys, "vdn", 438.0, 670.0, 62.0, 20.0, 3.0, Fill::Black)
        .legend(WHITE, Legend::Icon("minus"), 14.0)
        .bare();
    key(&mut keys, "vup", 500.0, 670.0, 62.0, 20.0, 3.0, Fill::Black)
        .legend(WHITE, Legend::Icon("plus"), 14.0)
        .bare();
    key(
        &mut keys,
        "select",
        623.0,
        446.0,
        46.0,
        20.0,
        3.0,
        Fill::Black,
    )
    .legend(WHITE, Legend::Icon("check"), 13.0)
    .bare();
    key(
        &mut keys,
        "cancel",
        669.0,
        446.0,
        46.0,
        20.0,
        3.0,
        Fill::Black,
    )
    .legend(WHITE, Legend::Icon("x"), 12.0)
    .bare();
    for (id, cx, cy) in [
        ("up", 648.0, 490.0),
        ("left", 624.0, 514.0),
        ("right", 672.0, 514.0),
        ("down", 648.0, 538.0),
    ] {
        key(&mut keys, id, cx, cy, 26.0, 26.0, 13.0, Fill::Black)
            .legend(WHITE, Legend::Icon(icon_name(id)), 14.0)
            .bare();
    }
    for (id, cx, cy) in [
        ("msgs", 610.0, 590.0),
        ("xfer", 688.0, 590.0),
        ("redial", 610.0, 637.0),
        ("hold", 688.0, 637.0),
    ] {
        key(&mut keys, id, cx, cy, 56.0, 25.0, 12.5, Fill::Black).legend(
            WHITE,
            Legend::Icon(icon_name(id)),
            17.0,
        );
    }
    Panel {
        parts: Parts::New(NewParts {
            face: NEW_FACE,
            split: 411.0,
            mwi: [678.0, 112.0, 28.0, 6.0],
            nav_disc: [648.0, 514.0, 37.0],
        }),
        unit_mm: NEW_UNIT_MM,
        tilt_deg: 50.0,
        lcd: Lcd::Color,
        center: (410.0, 410.0),
        keys,
        display: [312.0, 155.0, 303.0, 303.0 * 272.0 / 480.0],
        side: None,
        wing: [62.0, 170.0, 276.0, 700.0],
        cups: vec![
            ([92.0, 172.0, 142.0, 92.0], [4.0, 4.0, 38.0, 38.0]),
            ([98.0, 568.0, 132.0, 132.0], [66.0, 66.0, 4.0, 4.0]),
        ],
        handset: [50.0, 63.0, 174.0, 669.0],
        bars: vec![
            [407.0, 660.0, 124.0, 20.0, 10.0],
            [600.0, 436.0, 92.0, 20.0, 10.0],
        ],
        bar_splits: vec![[469.0, 662.0, 678.0], [646.0, 438.0, 454.0]],
        lines: soft_x.iter().map(|&cx| [cx, 334.0, cx, 366.0]).collect(),
    }
}

/// The icon of a key whose icon has the key's own name.
fn icon_name(id: &str) -> &'static str {
    match id {
        "up" => "up",
        "down" => "down",
        "left" => "left",
        "right" => "right",
        "msgs" => "msgs",
        "xfer" => "xfer",
        "redial" => "redial",
        "hold" => "hold",
        "conf" => "conf",
        "info" => "info",
        "apps" => "apps",
        "dir" => "dir",
        "menu" => "menu",
        "status" => "status",
        _ => unreachable!("{id}"),
    }
}

// ------------------------------------------------------------ old family

struct Body {
    xl: f64,
    top: f64,
    xr: f64,
    yb: f64,
    bow: f64,
    wing_rise: f64,
    wing_drop: f64,
}

struct Housing {
    hr: f64,
    lift: f64,
    arch: f64,
    y1: f64,
    yc: f64,
}

struct Nav {
    x: f64,
    y: f64,
    step: P2,
    cancel: P2,
    size: f64,
    ring: f64,
}

struct WingLayout {
    dx: f64,
    y: f64,
    w: f64,
    key_x: f64,
    key: P2,
    page_y: f64,
    page: P2,
    page_x: P2,
}

/// Where the parts of each body are, from the front photographs (as in
/// phones.ts, which says what each field is).
struct Layout {
    handset: [f64; 4],
    cradle: P2,
    body: Body,
    housing: Housing,
    display: [f64; 4],
    bezel: [f64; 4],
    soft: (f64, f64, f64),
    line_x: P2,
    line_y: Option<P2>,
    side: (f64, f64, f64, f64, f64),
    dial: (f64, f64, f64, f64, f64, f64),
    volume: (f64, f64, f64),
    fx: Vec<f64>,
    top: Option<(f64, f64, f64)>,
    nav: Nav,
    beside: Option<P2>,
    feature: (f64, f64, f64, f64),
    wing: Option<WingLayout>,
}

const D40_DISPLAY: [f64; 4] = [340.0, 200.0, 196.0, 98.0];

fn layout(model: ModelId) -> Layout {
    match model {
        ModelId::D40 => Layout {
            handset: [106.0, 96.0, 152.0, 512.0],
            cradle: (232.0, 598.0),
            body: Body {
                xl: 284.0,
                top: 212.0,
                xr: 680.0,
                yb: 598.0,
                bow: 16.0,
                wing_rise: 14.0,
                wing_drop: 0.0,
            },
            housing: Housing {
                hr: 664.0,
                lift: 0.0,
                arch: 6.0,
                y1: 348.0,
                yc: 378.0,
            },
            display: D40_DISPLAY,
            bezel: [326.0, 188.0, 224.0, 122.0],
            soft: (338.0, 36.0, 15.0),
            line_x: (577.0, 610.0),
            line_y: None,
            side: (334.0, 402.0, 50.0, 37.0, 28.0),
            dial: (394.0, 402.0, 47.0, 40.0, 37.0, 29.0),
            volume: (442.0, 566.0, 112.0),
            fx: vec![568.0, 636.0],
            top: None,
            nav: Nav {
                x: 590.0,
                y: 430.0,
                step: (32.0, 30.0),
                cancel: (34.0, -32.0),
                size: 23.0,
                ring: 40.0,
            },
            beside: None,
            feature: (503.0, 40.0, 48.0, 24.0),
            wing: None,
        },
        ModelId::D50 => Layout {
            handset: [106.0, 96.0, 152.0, 512.0],
            cradle: (232.0, 598.0),
            body: Body {
                xl: 279.0,
                top: 212.0,
                xr: 853.0,
                yb: 598.0,
                bow: 16.0,
                wing_rise: 14.0,
                wing_drop: 0.0,
            },
            housing: Housing {
                hr: 664.0,
                lift: 0.0,
                arch: 6.0,
                y1: 348.0,
                yc: 378.0,
            },
            display: D40_DISPLAY,
            bezel: [326.0, 188.0, 224.0, 122.0],
            soft: (338.0, 36.0, 15.0),
            line_x: (577.0, 610.0),
            line_y: None,
            side: (313.0, 402.0, 50.0, 37.0, 28.0),
            dial: (373.0, 402.0, 47.0, 40.0, 37.0, 29.0),
            volume: (421.0, 566.0, 112.0),
            fx: vec![528.0, 589.0, 650.0],
            top: None,
            nav: Nav {
                x: 589.0,
                y: 430.0,
                step: (32.0, 30.0),
                cancel: (34.0, -32.0),
                size: 23.0,
                ring: 40.0,
            },
            beside: None,
            feature: (503.0, 40.0, 44.0, 20.0),
            wing: None,
        },
        // From a front photograph of a D70 (one photograph pixel is 1.083 units).
        ModelId::D70 => Layout {
            handset: [124.5, 28.0, 145.0, 576.0],
            cradle: (127.0, 526.5),
            body: Body {
                xl: 284.0,
                top: 107.0,
                xr: 995.4,
                yb: 584.0,
                bow: 46.0,
                wing_rise: 0.0,
                wing_drop: 17.0,
            },
            housing: Housing {
                hr: 799.4,
                lift: 86.3,
                arch: 18.4,
                y1: 326.0,
                yc: 387.0,
            },
            display: [359.5, 139.0, 282.0, 141.0],
            bezel: [337.0, 115.0, 321.0, 179.0],
            soft: (312.6, 38.0, 17.0),
            line_x: (685.6, 720.3),
            line_y: Some((144.0, 20.4)),
            side: (351.4, 404.0, 56.0, 36.0, 26.0),
            dial: (425.0, 402.5, 47.5, 45.0, 35.0, 33.0),
            volume: (470.5, 586.0, 103.0),
            fx: vec![594.0, 658.0, 723.0],
            top: Some((384.6, 42.0, 22.0)),
            nav: Nav {
                x: 626.0,
                y: 460.5,
                step: (35.0, 35.0),
                cancel: (36.8, -35.7),
                size: 20.0,
                ring: 44.7,
            },
            beside: Some((723.0, 491.3)),
            feature: (531.0, 40.0, 42.0, 23.0),
            wing: Some(WingLayout {
                dx: 16.2,
                y: 210.7,
                w: 103.0,
                key_x: 150.6,
                key: (25.0, 13.0),
                page_y: 28.5,
                page: (36.0, 16.0),
                page_x: (0.24, 0.74),
            }),
        },
        _ => unreachable!(),
    }
}

/// The D50's label card: rows alternately white and solid light gray.
const PAPER_WHITE: &str = "#fbfbfc";
const PAPER_GRAY: &str = "#c4c8cd";

#[derive(Clone, Copy, PartialEq)]
enum Wing {
    Paper,
    Display,
}

fn old_family(
    model: ModelId,
    line_keys: usize,
    features: &[&[&'static str]],
    words: bool,
    top: Option<&[&'static str]>,
    beside: Option<&'static str>,
    wing: Option<Wing>,
) -> Panel {
    let l = layout(model);
    let mut keys = Vec::new();
    let mut lines = Vec::new();
    let (hr, lift) = (l.housing.hr, l.housing.lift);
    let [dx, _dy, dw, _dh] = l.display;
    let [bx, by, bw, bh] = l.bezel;
    let [hsx, hsy, hsw, hsh] = l.handset;

    // Line keys on the housing, right of the display, staggered; a printed
    // line runs from each to the display's bezel.
    let (y0, step) = l.line_y.unwrap_or((
        if line_keys > 2 { 204.0 } else { 214.0 },
        if line_keys > 4 {
            15.0
        } else if line_keys > 2 {
            19.0
        } else {
            17.0
        },
    ));
    for i in 0..line_keys {
        let cx = if i % 2 == 0 { l.line_x.0 } else { l.line_x.1 };
        let cy = y0 + i as f64 * step;
        key(
            &mut keys,
            &format!("line{}", i + 1),
            cx,
            cy,
            27.0,
            14.0,
            7.0,
            Fill::Housing,
        );
        lines.push([bx + bw, cy, cx - 13.5, cy]);
    }
    let (soft_y, soft_w, soft_h) = l.soft;
    for i in 0..4 {
        let cx = dx + dw * (i as f64 + 0.5) / 4.0;
        key(
            &mut keys,
            &format!("sk{}", i + 1),
            cx,
            soft_y,
            soft_w,
            soft_h,
            5.0,
            Fill::Teal,
        );
        lines.push([cx, by + bh - 2.0, cx, soft_y - soft_h / 2.0]);
    }
    let (sx, sy0, sstep, sw, sh) = l.side;
    for (i, (id, icon)) in [
        ("hdst", "headset-turned"),
        ("spkr", "speaker-turned"),
        ("mute", "mute-turned"),
    ]
    .into_iter()
    .enumerate()
    {
        key(
            &mut keys,
            id,
            sx,
            sy0 + i as f64 * sstep,
            sw,
            sh,
            3.5,
            Fill::OldSilver,
        )
        .legend("#555b63", Legend::Icon(icon), 20.0)
        .arch(1.3);
    }
    let (dx0, dy0, ddx, ddy, kw, kh) = l.dial;
    for (i, d) in DIGITS.iter().enumerate() {
        let (cx, cy) = (dx0 + (i % 3) as f64 * ddx, dy0 + (i / 3) as f64 * ddy);
        key(&mut keys, d, cx, cy, kw, kh, 3.0, Fill::Black)
            .legend(WHITE, dial_legend(d, true), 12.9)
            .arch(1.4);
    }
    let (vx, vy, vw) = l.volume;
    key(
        &mut keys,
        "vdn",
        vx - vw / 4.0,
        vy,
        vw / 2.0,
        16.0,
        3.0,
        Fill::Black,
    )
    .legend(WHITE, Legend::Icon("minus"), 11.0)
    .bare();
    key(
        &mut keys,
        "vup",
        vx + vw / 4.0,
        vy,
        vw / 2.0,
        16.0,
        3.0,
        Fill::Black,
    )
    .legend(WHITE, Legend::Icon("plus"), 11.0)
    .bare();
    let (fxs, n) = (&l.fx, &l.nav);
    if let (Some(top), Some((ty, tw, th))) = (top, l.top) {
        for (i, id) in top.iter().enumerate() {
            key(&mut keys, id, fxs[i], ty, tw, th, 4.0, Fill::Black).legend(
                WHITE,
                Legend::Icon(icon_name(id)),
                16.0,
            );
        }
    }
    for (id, icon, cx, cy) in [
        ("up", "up", n.x, n.y - n.step.1),
        ("cancel", "x", n.x + n.cancel.0, n.y + n.cancel.1),
        ("left", "left", n.x - n.step.0, n.y),
        ("select", "check", n.x, n.y),
        ("right", "right", n.x + n.step.0, n.y),
        ("down", "down", n.x, n.y + n.step.1),
    ] {
        key(
            &mut keys,
            id,
            cx,
            cy,
            n.size,
            n.size,
            n.size / 2.0,
            Fill::Black,
        )
        .legend(WHITE, Legend::Icon(icon), 11.0 * n.size / 23.0);
    }
    if let (Some(beside), Some((bx_, by_)), Some((_, tw, th))) = (beside, l.beside, l.top) {
        key(&mut keys, beside, bx_, by_, tw, th, 4.0, Fill::Black).legend(
            WHITE,
            Legend::Icon(icon_name(beside)),
            16.0,
        );
    }
    let (fy0, fstep, fw, fh) = l.feature;
    for (r, row) in features.iter().enumerate() {
        for (i, id) in row.iter().enumerate() {
            let k = key(
                &mut keys,
                id,
                fxs[i],
                fy0 + r as f64 * fstep,
                fw,
                fh,
                4.0,
                Fill::Black,
            );
            if words {
                k.legend(WHITE, Legend::Text(word(id)), 9.5);
            } else {
                k.legend(WHITE, Legend::Icon(icon_name(id)), 16.0);
            }
        }
    }

    let hl = 300.0;
    let b = &l.body;
    let (xl, bt, xr, yb, bow) = (b.xl, b.top, b.xr, b.yb, b.bow);
    let (rise, drop) = (b.wing_rise, b.wing_drop);
    let cl = xl + 20.0;
    let cr = if wing.is_some() { hr } else { xr - 20.0 };
    let bottom_to = |xa: f64| -> [Seg; 2] {
        let t = (xa - cl) / (cr - cl);
        [
            Seg::Q(((cl + xa) / 2.0, yb + 2.0 * bow * t), (cl, yb)),
            Seg::Q((xl, yb), (xl, yb - 20.0)),
        ]
    };
    let body = if wing.is_some() {
        let mut segs = vec![
            Seg::L((hr, bt)),
            Seg::L((xr - 24.0, bt + drop)),
            Seg::Q((xr, bt + drop), (xr, bt + drop + 24.0)),
            Seg::L((xr, yb - rise - 24.0)),
            Seg::Q((xr, yb - rise - 2.0), (xr - 22.0, yb - rise)),
            Seg::L((hr, yb)),
        ];
        segs.extend(bottom_to(hr));
        segs.extend([Seg::L((xl, bt + 24.0)), Seg::Q((xl, bt), (xl + 24.0, bt))]);
        path((xl + 24.0, bt), &segs)
    } else {
        let mut segs = vec![
            Seg::L((xr - 24.0, bt)),
            Seg::Q((xr, bt), (xr, bt + 24.0)),
            Seg::L((xr, yb - 20.0)),
            Seg::Q((xr, yb), (cr, yb)),
        ];
        segs.extend(bottom_to(cr));
        segs.extend([Seg::L((xl, bt + 24.0)), Seg::Q((xl, bt), (xl + 24.0, bt))]);
        path((xl + 24.0, bt), &segs)
    };
    let mid = (hl + hr) / 2.0;
    // The housing: arched top edge, rounded corners, and a bottom edge that
    // bows downward between rounded corners.
    let h = &l.housing;
    let (rb, y1, yc, arch) = (20.0, h.y1, h.yc, h.arch);
    let yk = y1 - rb * (yc - y1) / (hr - rb - mid);
    let t = |v: f64| v - lift;
    let housing = path(
        (hl, t(182.0)),
        &[
            Seg::Q((hl, t(162.0)), (hl + 22.0, t(160.0))),
            Seg::Q((mid, t(160.0 - 2.0 * arch)), (hr - 22.0, t(160.0))),
            Seg::Q((hr, t(162.0)), (hr, t(182.0))),
            Seg::L((hr, yk - rb)),
            Seg::Q((hr, yk), (hr - rb, y1)),
            Seg::Q((mid, yc), (hl + rb, y1)),
            Seg::Q((hl, yk), (hl, yk - rb)),
        ],
    );
    // The message lamp is the housing's top right corner: a smoked lens
    // along the top edge and down the right edge.
    let mwi = path(
        (hr - 38.0, t(159.0)),
        &[
            Seg::L((hr - 22.0, t(160.0))),
            Seg::Q((hr, t(162.0)), (hr, t(182.0))),
            Seg::L((hr, t(188.0))),
            Seg::L((hr - 38.0, t(188.0))),
        ],
    );
    let mut side = None;
    let mut side_frame = None;
    let mut paper = Vec::new();
    match wing {
        Some(Wing::Paper) => {
            // D50: ten label rows behind a narrow window, alternately white
            // and solid light gray, a small key beside each row.
            let (wx, row_h, wy) = (hr, 24.3, 268.0);
            side_frame = Some([wx + 20.0, wy - 3.0, 90.0, 10.0 * row_h + 6.0, 2.0]);
            for i in 0..10 {
                let i_ = i as f64;
                paper.push((
                    [wx + 23.0, wy + i_ * row_h, 84.0, row_h],
                    if i % 2 == 1 { PAPER_GRAY } else { PAPER_WHITE },
                ));
                key(
                    &mut keys,
                    &format!("blf{}", i + 1),
                    wx + 139.0,
                    wy + (i_ + 0.5) * row_h,
                    27.0,
                    14.0,
                    5.5,
                    Fill::Housing,
                );
            }
        }
        Some(Wing::Display) => {
            // D70: the second display (ten entries and a page row), a key
            // beside each entry, and two teal page keys under the display.
            let g = l.wing.as_ref().unwrap();
            let wx = hr;
            let sw = g.w;
            let sh = sw * (357.0 / 113.0);
            let sy = g.y;
            side = Some([wx + g.dx, sy, sw, sh]);
            side_frame = Some([wx + g.dx - 4.0, sy - 4.0, sw + 8.0, sh + 8.0, 2.0]);
            for i in 0..10 {
                let cy = sy + (i as f64 + 0.5) * (sh / 11.0);
                key(
                    &mut keys,
                    &format!("blf{}", i + 1),
                    wx + g.key_x,
                    cy,
                    g.key.0,
                    g.key.1,
                    g.key.1 / 2.0,
                    Fill::Housing,
                );
            }
            for (id, f) in [("blfleft", g.page_x.0), ("blfright", g.page_x.1)] {
                let cx = wx + g.dx + sw * f;
                key(
                    &mut keys,
                    id,
                    cx,
                    sy + sh + g.page_y,
                    g.page.0,
                    g.page.1,
                    5.0,
                    Fill::Teal,
                );
                lines.push([cx, sy + sh + 5.0, cx, sy + sh + g.page_y - g.page.1 / 2.0]);
            }
        }
        None => {}
    }
    let (ct, cb) = l.cradle;
    let cx0 = hsx - 8.0;
    let (lo, hi) = x_range(&body);
    let housing_top = housing.iter().map(|p| p.1).fold(f64::MAX, f64::min);
    Panel {
        parts: Parts::Old(OldParts {
            body_top: bt,
            body_bottom: yb + bow,
            housing_box: [hl, housing_top - 6.0, hr, y1 + 15.0],
            body,
            housing,
            bezel: [bx, by, bw, bh, 10.0],
            side_frame,
            paper,
            hook: [cx0 + 76.0, ct + 64.0, 20.0, 9.0, 2.0],
            ring: [n.x, n.y, n.ring],
            mwi,
        }),
        unit_mm: 0.36,
        tilt_deg: 50.0,
        lcd: Lcd::Gray { backlight: true },
        center: ((lo + hi) / 2.0, 410.0),
        keys,
        display: l.display,
        side,
        wing: [cx0, ct, cx0 + 200.0, cb],
        cups: vec![
            ([cx0 + 18.0, ct + 12.0, 136.0, 72.0], [24.0; 4]),
            ([cx0 + 18.0, cb - 100.0, 136.0, 88.0], [28.0; 4]),
        ],
        handset: [hsx, hsy, hsw, hsh],
        bars: vec![[vx - vw / 2.0, vy - 8.0, vw, 16.0, 7.0]],
        bar_splits: vec![[vx, vy - 6.0, vy + 6.0]],
        lines,
    }
}

// ------------------------------------------------------------------- D80

/// The D80: a glass slab around an upright 7-inch 800x1280 display, and a
/// cradle at the slab's left that bulges out past the handset.
fn d80() -> Panel {
    const UNIT: f64 = 0.229;
    let diag = 7.0 * 25.4 / UNIT;
    let (dw, dh) = (
        diag * 800.0 / 800f64.hypot(1280.0),
        diag * 1280.0 / 800f64.hypot(1280.0),
    );
    let cradle = path(
        (380.0, 200.0),
        &[
            Seg::L((100.0, 200.0)),
            Seg::Q((70.0, 200.0), (63.0, 290.0)),
            Seg::Q((20.0, 380.0), (8.0, 580.0)),
            Seg::Q((4.0, 690.0), (50.0, 800.0)),
            Seg::Q((78.0, 845.0), (130.0, 870.0)),
            Seg::Q((170.0, 905.0), (230.0, 910.0)),
            Seg::L((380.0, 910.0)),
        ],
    );
    let (lo, hi) = x_range(&cradle);
    Panel {
        parts: Parts::Touch(TouchParts {
            face: [354.0, 61.0, 990.0, 947.0, 29.0],
            glass_inset: 3.0,
            cradle,
            grille: [
                (52.0, 470.0, 50.0),
                (62.0, 450.0, 90.0),
                (72.0, 440.0, 110.0),
            ]
            .map(|(x, y, h)| [x, y, 5.0, h])
            .to_vec(),
            mwi: [862.0, 61.0, 38.0, 6.0],
        }),
        unit_mm: UNIT,
        tilt_deg: 50.0,
        lcd: Lcd::Color,
        center: (500.0, 500.0),
        keys: Vec::new(),
        display: [672.0 - dw / 2.0, 501.0 - dh / 2.0, dw, dh],
        side: None,
        wing: [lo, 200.0, hi, 910.0],
        cups: Vec::new(),
        handset: [82.0, 48.0, 223.0, 893.0],
        bars: Vec::new(),
        bar_splits: Vec::new(),
        lines: Vec::new(),
    }
}

// ---------------------------------------------------------------- Edge B

/// The Edge B series: the handset at the left in a cradle, and right of the
/// cradle two panels, the glossy upper panel with the display, the line
/// keys, and the soft keys, and the matte lower panel with round keys.  The
/// handset and the cradle are worked out here:
///
/// - The handset's outline is the front render's, made 5.7% smaller, as
///   the side views and the back view size the handset: 240 units wide.
///   Its earpiece end stands 66 units past the body's top and its
///   mouthpiece end 50 units short of the bottom, as in the right side
///   view.
/// - The cradle, the body left of the panels, is sunk only where the
///   handset's ends rest, as a B10's owner describes the cradle: two
///   pockets hidden under the handset, as in the front render, where the
///   face beside the handset shades the same beside the pockets as between
///   them.  The rims run just inside the handset's outline, round the
///   mouthpiece's end too, and the walls fall from the rims to the floors.
///   The ends that cross the handset are the Screen page's drawing's
///   (`edgeB()` in `web/src/lib/phones.ts`, in these units).
/// - The grille, a regular hexagon of holes with its points at the top and
///   the bottom, 19 rows tall and 14 holes across, is centered in the
///   cradle, as the owner describes the grille, at the drawing's height.
///   Its right side is the five holes the front render shows beside the
///   handset, which puts the cradle's center line, and the handset's
///   middle, at x 320.45 (the back view puts the handset's middle at 331).
fn edge_b() -> Panel {
    let mut keys = Vec::new();
    let display = [651.0, 348.0, 317.0, 154.0];
    let mid = display[0] + display[2] / 2.0;
    let ink = "#ececee";
    let mut rims = Vec::new();

    // Line keys, each with its lamp between the key and the display; the
    // right ones mirror the left about the display's middle.
    let mut leds = Vec::new();
    let columns = [(573.5, 607.0), (2.0 * mid - 573.5, 2.0 * mid - 621.0)];
    for (c, &(cx, led_x)) in columns.iter().enumerate() {
        for (i, cy) in [396.5, 441.5].into_iter().enumerate() {
            key(
                &mut keys,
                &format!("line{}", 2 * c + i + 1),
                cx,
                cy,
                47.0,
                17.0,
                8.5,
                Fill::EdgeGray,
            );
            leds.push([led_x, cy - 0.5, 14.0, 5.0]);
        }
    }

    // Soft keys: one bar, cut in four.
    let soft = vec![
        (654.0, 734.0),
        (740.0, 809.0),
        (816.0, 884.0),
        (891.0, 972.0),
    ];
    for (i, &(x0, x1)) in soft.iter().enumerate() {
        key(
            &mut keys,
            &format!("sk{}", i + 1),
            (x0 + x1) / 2.0,
            557.0,
            x1 - x0,
            19.0,
            3.0,
            Fill::EdgeGray,
        )
        .bare();
    }
    key(
        &mut keys,
        "page-right",
        1049.0,
        558.5,
        46.0,
        17.0,
        8.5,
        Fill::EdgePage,
    )
    .legend("#26262a", Legend::Icon("edge-b-more"), 28.0);

    // Navigation: four directions on a ring around the Select key, with
    // Back and Home either side.
    let (nx, ny) = (812.0, 720.0);
    for (id, dx, dy) in [
        ("up", 0.0, -1.0),
        ("left", -1.0, 0.0),
        ("right", 1.0, 0.0),
        ("down", 0.0, 1.0),
    ] {
        key(
            &mut keys,
            id,
            nx + dx * 57.0,
            ny + dy * 57.0,
            30.0,
            30.0,
            15.0,
            Fill::EdgeRound,
        )
        .legend("#85858b", Legend::Icon(icon_name(id)), 11.0)
        .bare();
    }
    key(
        &mut keys,
        "select",
        nx,
        ny,
        60.0,
        60.0,
        30.0,
        Fill::EdgeSilver,
    )
    .legend("#5b5b60", Legend::Icon("edge-b-select"), 36.0);

    // Round keys, each in a dark rim 3 units wide.
    let rows = [863.0, 957.0, 1050.0, 1144.0];
    for (id, cx, cy, r, icon, size) in [
        ("cancel", 692.0, ny, 25.5, "edge-b-back", 26.0),
        ("menu", 931.0, ny, 25.5, "edge-b-home", 26.0),
        ("hold", 574.0, rows[0], 27.5, "edge-b-hold", 34.0),
        ("xfer", 574.0, rows[1], 27.5, "edge-b-xfer", 34.0),
    ] {
        key(&mut keys, id, cx, cy, 2.0 * r, 2.0 * r, r, Fill::EdgeRound).legend(
            ink,
            Legend::Icon(icon),
            size,
        );
        rims.push([cx, cy, r + 3.0]);
    }
    // Headset, Speaker, and Mute: the lamp is a ring in the key.
    let mut rings = Vec::new();
    for (id, cy, icon) in [
        ("hdst", rows[0], "edge-b-headset"),
        ("spkr", rows[1], "edge-b-speaker"),
        ("mute", rows[3], "edge-b-mute"),
    ] {
        key(&mut keys, id, 1050.0, cy, 58.0, 58.0, 29.0, Fill::EdgeRound).legend(
            ink,
            Legend::Icon(icon),
            28.0,
        );
        rims.push([1050.0, cy, 32.0]);
        rings.push([1050.0, cy, 28.5, 23.5]);
    }
    let dial_x = [702.0, 813.0, 924.0];
    for (i, d) in DIGITS.iter().enumerate() {
        let (cx, cy) = (dial_x[i % 3], rows[i / 3]);
        let legend = match *d {
            "*" => Legend::Icon("edge-b-star"),
            "#" => Legend::Under("#", None),
            _ => Legend::Under(d, Some(letters(d).unwrap_or(""))),
        };
        key(&mut keys, d, cx, cy, 63.0, 63.0, 31.5, Fill::EdgeRound).legend(ink, legend, 26.0);
        rims.push([cx, cy, 34.5]);
    }

    // Volume: one rocker, + at the top and - at the bottom.
    let (vx, vy, vw, vh) = (548.0, 1020.0, 56.0, 158.0);
    let vmid = vy + vh / 2.0;
    for (id, icon, cy) in [
        ("vup", "edge-b-plus", 1052.0),
        ("vdn", "edge-b-minus", 1145.0),
    ] {
        key(
            &mut keys,
            id,
            vx + vw / 2.0,
            cy,
            vw,
            2.0 * (cy - vmid).abs(),
            3.0,
            Fill::EdgeRound,
        )
        .legend(ink, Legend::Icon(icon), 20.0)
        .bare();
    }

    // The grille: Y-shaped holes in staggered rows 16 apart and columns
    // 18.5 apart, in a regular hexagon whose slanted sides run along the
    // holes' diagonals, centered on the cradle's center line.
    let axis = 320.45;
    let handset = [axis - 120.0, 126.0, 240.0, 1057.0];
    let gy = 658.5;
    let mut grille = Vec::new();
    for m in -9i32..=9 {
        let half = 72f64.min(144.0 - 16.0 * m.abs() as f64) * 27.75 / 16.0;
        for j in -7i32..=7 {
            let dx = if m % 2 == 0 { 9.25 } else { 0.0 } + 18.5 * j as f64;
            if dx.abs() <= half {
                grille.push((axis + dx, gy + 16.0 * m as f64));
            }
        }
    }

    Panel {
        parts: Parts::EdgeB(EdgeBParts {
            face: [130.0, 192.0, 1128.0, 1233.0, 50.0],
            pockets: [[201.0, 454.0, 24.0], [956.0, handset[1] + handset[3], 24.0]],
            panels: [505.0, 1112.0, 248.0, 614.0, 1206.0, 30.0],
            notch: [1026.0, 614.0, 46.0, 5.0],
            mwi: [649.0, 224.0, 316.0, 12.0],
            nav: [nx, ny, 80.0, 72.0, 34.0],
            rims,
            rocker_rim: [vx - 3.0, vy - 3.0, vw + 6.0, vh + 6.0],
            soft,
            soft_bar: [547.5, 19.0, 9.5],
            leds,
            rings,
            grille,
        }),
        unit_mm: 0.166,
        tilt_deg: 50.0,
        lcd: Lcd::Gray { backlight: true },
        center: (629.0, 712.5),
        keys,
        display,
        side: None,
        wing: [141.0, 201.0, 478.0, 1220.0],
        cups: Vec::new(),
        handset,
        bars: Vec::new(),
        bar_splits: Vec::new(),
        lines: Vec::new(),
    }
}

// ------------------------------------------------------------------- VVX

/// Panel units per millimeter, as in phones.ts.
const VVX_UNITS_PER_MM: f64 = 4.0;

const VVX_CHARCOAL: &str = "#2e2f33";
const VVX_BLACK: &str = "#1f2023";
const VVX_SILVER: &str = "#a9adb2";

/// The style of the entry `name` of `layout`.  The angles are the stands'
/// lowest but on the VVX 300 to 600, whose stand has three slots: the
/// middle slot's.
fn vvx_style(name: &str, layout: &str) -> VvxStyle {
    let bowed = VvxStyle {
        body: VVX_CHARCOAL,
        rails: None,
        panel: None,
        rims: true,
        grooves: true,
        thick: 25.0,
        tilt_deg: 40.7,
        bar_handset: false,
    };
    let x50 = VvxStyle {
        body: VVX_BLACK,
        rims: false,
        grooves: false,
        thick: 21.0,
        tilt_deg: 44.0,
        bar_handset: true,
        ..bowed
    };
    let vvx101 = VvxStyle {
        body: VVX_BLACK,
        grooves: false,
        thick: 22.0,
        tilt_deg: 50.0,
        ..bowed
    };
    match (name, layout) {
        ("vvx201", _) => VvxStyle {
            panel: Some(VVX_SILVER),
            ..vvx101
        },
        (_, "vvx101") => vvx101,
        (_, "vvx300") => bowed,
        (_, "vvx400") => VvxStyle {
            rails: Some(VVX_SILVER),
            ..bowed
        },
        (_, "vvx500" | "vvx600") => VvxStyle {
            body: VVX_BLACK,
            rails: Some(VVX_SILVER),
            rims: false,
            grooves: false,
            thick: 27.0,
            ..bowed
        },
        (_, "vvx350" | "vvx450") => x50,
        (_, "vvx250") => VvxStyle {
            tilt_deg: 41.0,
            ..x50
        },
        (_, "vvx150") => VvxStyle {
            thick: 20.0,
            tilt_deg: 41.0,
            ..x50
        },
        _ => panic!("no style for the VVX layout {layout}"),
    }
}

/// Each icon of the JSON as a legend icon, and the icon's size in
/// millimeters.
fn vvx_icon(icon: &str) -> (&'static str, f64) {
    match icon {
        "home" => ("vvx-home", 6.0),
        "chevron-up" => ("vvx-up", 3.4),
        "chevron-down" => ("vvx-down", 3.4),
        "chevron-left" => ("vvx-left", 3.4),
        "chevron-right" => ("vvx-right", 3.4),
        "dot" => ("vvx-dot", 2.2),
        "square" => ("vvx-square", 4.4),
        "transfer" => ("vvx-xfer", 6.6),
        "envelope" => ("vvx-msgs", 6.0),
        "hold" => ("vvx-hold", 6.6),
        "headset" => ("vvx-headset", 5.0),
        "speaker" => ("vvx-speaker", 5.0),
        "mic-slash" => ("vvx-mute", 6.4),
        _ => panic!("no VVX icon {icon}"),
    }
}

/// A convex polygon with its corners rounded by `r`, each corner in `n`
/// steps.
fn rounded_polygon(pts: &[P2], r: f64, n: usize) -> Vec<P2> {
    let m = pts.len();
    let mut out = Vec::new();
    for i in 0..m {
        let (p, v, q) = (pts[(i + m - 1) % m], pts[i], pts[(i + 1) % m]);
        let (lp, lq) = ((p.0 - v.0).hypot(p.1 - v.1), (q.0 - v.0).hypot(q.1 - v.1));
        let (u, w) = (
            ((p.0 - v.0) / lp, (p.1 - v.1) / lp),
            ((q.0 - v.0) / lq, (q.1 - v.1) / lq),
        );
        let half = (u.0 * w.0 + u.1 * w.1).clamp(-1.0, 1.0).acos() / 2.0;
        let t = (r / half.tan()).min(lp / 2.0).min(lq / 2.0);
        let a = (v.0 + u.0 * t, v.1 + u.1 * t);
        out.push(a);
        out.extend(quad(a, v, (v.0 + w.0 * t, v.1 + w.1 * t), n));
    }
    out
}

/// The outline of a key of `shape` in the box (x, y, w, h), with corner
/// radius `r`, grown by `g`; outlines of one shape have as many points.  A
/// triangle has its right angle at the bottom right.
fn vvx_outline(shape: &str, [x, y, w, h]: [f64; 4], r: f64, g: f64) -> Vec<P2> {
    match shape {
        "circle" => geom::circle(x + w / 2.0, y + h / 2.0, w / 2.0 + g, 32),
        "triangle" => {
            let l = w.hypot(h);
            rounded_polygon(
                &[
                    (x + w + g, y + h - ((w + g) * h + g * l) / w),
                    (x + w + g, y + h + g),
                    (x - (g * l + g * w) / h, y + h + g),
                ],
                r + g,
                6,
            )
        }
        _ => {
            let r = (r + g)
                .min(h / 2.0 + g - 0.01)
                .min(w / 2.0 + g - 0.01)
                .max(0.01);
            geom::rrect(x - g, y - g, w + 2.0 * g, h + 2.0 * g, [r; 4], 5)
        }
    }
}

/// The panel of the entry `name` of `assets/vvx-front-panels.json`, whose
/// millimeters are scaled to `VVX_UNITS_PER_MM`.
fn vvx(name: &str) -> Panel {
    let all: serde_json::Value =
        serde_json::from_str(include_str!("../../../assets/vvx-front-panels.json"))
            .expect("the front panels' JSON");
    let d = &all[name];
    let style = vvx_style(name, d["layout"].as_str().expect("a layout"));
    let s = VVX_UNITS_PER_MM;
    let num = |v: &serde_json::Value| v.as_f64().expect("a number") * s;
    let rect = |v: &serde_json::Value| -> [f64; 4] {
        let a = v.as_array().expect("a rect");
        [num(&a[0]), num(&a[1]), num(&a[2]), num(&a[3])]
    };
    let opt = |v: &serde_json::Value| (!v.is_null()).then(|| rect(v));
    let body = &d["body"];
    let con = &body["console"];
    let [cx, cy, cw, ch] = rect(&con["rect"]);
    let cradle = &body["cradle"];
    let rails: Vec<[f64; 4]> = con["side_rails"]
        .as_array()
        .map(|a| a.iter().map(rect).collect())
        .unwrap_or_default();
    let on_rail = |x: f64| rails.iter().any(|&[rx, _, rw, _]| rx <= x && x <= rx + rw);

    let keys_json = d["keys"].as_array().expect("the keys");
    let select = keys_json
        .iter()
        .find(|k| k["id"] == "select")
        .map(|k| rect(&k["rect"]));
    let nav = select.map(|[x, y, w, _]| {
        let (scx, scy) = (x + w / 2.0, y + w / 2.0);
        let ring = keys_json
            .iter()
            .filter(|k| k["id"].as_str().is_some_and(|id| id.starts_with("nav_")))
            .map(|k| {
                let [x, y, w, h] = rect(&k["rect"]);
                (scy - y).max(y + h - scy).max(scx - x).max(x + w - scx)
            })
            .fold(0.0, f64::max);
        [scx, scy, w / 2.0, ring]
    });

    let mut keys = Vec::new();
    let mut lamps = Vec::new();
    let mut wells = Vec::new();
    let mut rims = Vec::new();
    let mut nav_x = false;
    for k in keys_json {
        let id = k["id"].as_str().expect("a key's id");
        let b @ [x, y, w, h] = rect(&k["rect"]);
        let shape = k["shape"].as_str().expect("a key's shape");
        let r = if shape == "circle" {
            w / 2.0
        } else {
            k["corner_radius"].as_f64().unwrap_or(0.0) * s
        };
        let bare = matches!(shape, "ring-quarter" | "ring-quarter-x" | "rocker-half");
        nav_x |= shape == "ring-quarter-x";
        let triangle = shape == "triangle";
        // A triangle's legend sits toward the right angle.
        let (lx, ly) = if triangle {
            (x + w * 0.68, y + h * 0.68)
        } else {
            (x + w / 2.0, y + h / 2.0)
        };
        let key = key(&mut keys, id, lx, ly, w, h, r, Fill::Black);
        if triangle {
            key.outline = Some(vvx_outline(shape, b, r, 0.0));
        }
        if let Some(icon) = k["icon"].as_str() {
            let (name, size) = vvx_icon(icon);
            let ink = if shape == "ring-quarter" {
                "#8a8d92"
            } else if matches!(id, "headset" | "speaker" | "mute") {
                "#c3c6ca"
            } else {
                WHITE
            };
            // A chevron on a key of its own (Back) is larger than on the
            // ring.
            let mm = if bare || triangle {
                size
            } else if icon.starts_with("chevron") {
                5.4
            } else {
                size
            };
            let size = if bare || triangle {
                mm * s
            } else {
                (mm * s).min(0.62 * w.min(h))
            };
            key.legend(ink, Legend::Icon(name), size);
        } else if let Some(label) = k["label"].as_str() {
            match label {
                "-" => key.legend(WHITE, Legend::Icon("minus"), 2.6 * s),
                "+" => key.legend(WHITE, Legend::Icon("plus"), 2.6 * s),
                _ => {
                    let d = DIGITS.iter().find(|&&d| d == label).expect("a dial key");
                    key.legend(WHITE, dial_legend(d, true), 3.4 * s)
                }
            };
        }
        if bare {
            key.bare();
        }
        let led = &k["led"];
        match led["where"].as_str() {
            Some("dot") => {
                let [lx, ly, lw, _] = rect(&led["rect"]);
                lamps.push(VvxLamp::Dot([lx + lw / 2.0, ly + lw / 2.0, lw / 2.0]));
            }
            Some("lens") => lamps.push(VvxLamp::Lens(rect(&led["rect"]))),
            Some("ring") => lamps.push(VvxLamp::Ring(
                vvx_outline(shape, b, r, 1.3 * s),
                vvx_outline(shape, b, r, 0.3 * s),
            )),
            _ => {}
        }
        if let Some(well) = opt(&k["well"]) {
            wells.push(vvx_outline(shape, well, r, 0.0));
        } else if !bare && led["where"] != "ring" && (style.rims || on_rail(lx)) {
            rims.push((vvx_outline(shape, b, r, 0.5 * s), on_rail(lx)));
        }
    }
    let rocker = {
        let vol: Vec<&Key> = keys
            .iter()
            .filter(|k| k.id == "vol_down" || k.id == "vol_up")
            .collect();
        (vol.len() == 2).then(|| {
            let x0 = vol
                .iter()
                .map(|k| k.cx - k.w / 2.0)
                .fold(f64::MAX, f64::min);
            let x1 = vol
                .iter()
                .map(|k| k.cx + k.w / 2.0)
                .fold(f64::MIN, f64::max);
            let y0 = vol
                .iter()
                .map(|k| k.cy - k.h / 2.0)
                .fold(f64::MAX, f64::min);
            let y1 = vol
                .iter()
                .map(|k| k.cy + k.h / 2.0)
                .fold(f64::MIN, f64::max);
            [x0, y0, x1 - x0, y1 - y0]
        })
    };

    let grille = &d["speaker_grille"];
    let holes = if grille["holes"].is_null() {
        Vec::new()
    } else {
        // Every other row shifted half a column, and one hole short.
        let g = &grille["holes"];
        let pair = |v: &serde_json::Value| (num(&v[0]), num(&v[1]));
        let ((x0, y0), (px, py)) = (pair(&g["first"]), pair(&g["pitch"]));
        let cols = g["columns"].as_u64().expect("columns") as usize;
        let rows = g["rows"].as_u64().expect("rows") as usize;
        let stagger = g["stagger"].as_bool().unwrap_or(false);
        let r = num(&g["diameter"]) / 2.0;
        (0..rows)
            .flat_map(|row| {
                let shift = stagger && row % 2 == 1;
                let n = cols - shift as usize;
                (0..n).map(move |col| {
                    let half = if shift { 0.5 } else { 0.0 };
                    [x0 + (col as f64 + half) * px, y0 + row as f64 * py, r]
                })
            })
            .collect()
    };
    let center = &body["center_panel"];
    let keypad = &body["keypad_panel"];
    let display = &d["display"];
    let parts = VvxParts {
        style,
        console: [cx, cy, cx + cw, cy + ch],
        arcs: (!con["top_radius"].is_null())
            .then(|| (num(&con["top_radius"]), num(&con["bottom_radius"]))),
        rails,
        parting: con["parting_inset"].as_f64().map(|v| v * s),
        cradle: rect(&cradle["rect"]),
        hook: opt(&cradle["hook_housing"])
            .or_else(|| opt(&cradle["hook_pocket"]))
            .expect("a hook housing or pocket"),
        hook_pocket: !cradle["hook_pocket"].is_null(),
        hookswitch: rect(&cradle["hookswitch"]),
        tab: opt(&cradle["tab"]),
        cup: rect(&cradle["cup"]),
        display_panel: opt(&body["display_panel"]),
        center_panel: (!center.is_null()).then(|| {
            [
                rect(&center["rect"]),
                rect(&center["logo_band"]),
                rect(&center["keypad_panel"]),
            ]
        }),
        keypad_panel: (!keypad.is_null()).then(|| {
            [
                rect(&keypad["rect"]),
                rect(&keypad["nav_well"]),
                rect(&keypad["nav_bar"]),
                rect(&keypad["mute_groove"]),
            ]
        }),
        window: rect(&display["window"]),
        glass: opt(&display["glass"]),
        grille: rect(&grille["rect"]),
        holes,
        mwi: rect(&d["mwi"]["rect"]),
        nav,
        nav_x,
        rocker,
        lamps,
        wells,
        rims,
    };
    // Printed leaders from the line keys to the window, or grooves from
    // the line keys to the display panel.
    let lines = match (body["leaders"].as_array(), parts.display_panel) {
        (Some(leaders), _) => leaders
            .iter()
            .map(|l| {
                let [x, y, w, h] = rect(l);
                if w > h {
                    [x, y + h / 2.0, x + w, y + h / 2.0]
                } else {
                    [x + w / 2.0, y, x + w / 2.0, y + h]
                }
            })
            .collect(),
        (None, Some([px, _, pw, _])) if style.grooves => keys
            .iter()
            .filter(|k| k.id.starts_with("line"))
            .map(|k| {
                if k.cx < px {
                    [k.cx + k.w / 2.0, k.cy, px, k.cy]
                } else {
                    [px + pw, k.cy, k.cx - k.w / 2.0, k.cy]
                }
            })
            .collect(),
        _ => Vec::new(),
    };
    let [wx, wy, ww, wh] = parts.cradle;
    let [resx, resy] = [0, 1].map(|i| display["resolution"][i].as_f64().expect("a resolution"));
    // Without the active area, the picture fills the window's width.
    let active = opt(&display["active"]).unwrap_or_else(|| {
        let [x, y, w, h] = parts.window;
        let ph = w * resy / resx;
        [x, y + (h - ph) / 2.0, w, ph]
    });
    Panel {
        unit_mm: 1.0 / s,
        tilt_deg: style.tilt_deg,
        lcd: match display["kind"].as_str() {
            Some("grayscale") => Lcd::Gray {
                backlight: display["backlight"].as_bool().unwrap_or(true),
            },
            _ => Lcd::Color,
        },
        center: (num(&body["width"]) / 2.0, ch / 2.0),
        keys,
        display: active,
        side: None,
        wing: [wx, wy, wx + ww, wy + wh],
        cups: Vec::new(),
        handset: rect(&d["handset"]["rect"]),
        bars: Vec::new(),
        bar_splits: Vec::new(),
        lines,
        parts: Parts::Vvx(Box::new(parts)),
    }
}

// ------------------------------------------------------------------- T5x

/// Each icon or label of the JSON as a legend icon, and the icon's size in
/// millimeters.
fn t5x_icon(icon: &str) -> Option<(&'static str, f64)> {
    Some(match icon {
        "triangle-up" => ("t5x-up", 5.0),
        "triangle-down" => ("t5x-down", 5.0),
        "triangle-left" => ("t5x-left", 5.0),
        "triangle-right" => ("t5x-right", 5.0),
        "x" => ("x", 2.8),
        "headset" => ("vvx-headset", 5.4),
        "mic-slash" => ("vvx-mute", 5.6),
        "envelope" => ("t5x-msgs", 5.8),
        "hold" => ("vvx-hold", 6.2),
        "redial" => ("t5x-redial", 5.8),
        "transfer" => ("t5x-xfer", 6.6),
        "speaker" => ("vvx-speaker", 6.0),
        "-" => ("minus", 2.4),
        "+" => ("plus", 2.4),
        _ => return None,
    })
}

fn t5x(name: &str) -> Panel {
    let all: serde_json::Value =
        serde_json::from_str(include_str!("../../../assets/yealink-front-panels.json"))
            .expect("the front panels' JSON");
    let d = &all[name];
    let s = VVX_UNITS_PER_MM;
    let num = |v: &serde_json::Value| v.as_f64().expect("a number") * s;
    let point = |v: &serde_json::Value| (num(&v[0]), num(&v[1]));
    let rect = |v: &serde_json::Value| [num(&v[0]), num(&v[1]), num(&v[2]), num(&v[3])];
    let (body, cradle, screen) = (&d["body"], &d["cradle"], &d["screen"]);
    let (width, height) = (num(&body["width"]), num(&body["height"]));

    let mut keys = Vec::new();
    let mut lenses = Vec::new();
    let mut volume = Vec::new();
    for k in d["keys"].as_array().expect("the keys") {
        let id = k["id"].as_str().expect("a key's id");
        let [x, y, w, h] = rect(&k["rect"]);
        let (mut cx, cy) = (x + w / 2.0, y + h / 2.0);
        // The rocker's signs are toward the rocker's ends.
        match id {
            "vol_down" => cx = x + w * 0.24,
            "vol_up" => cx = x + w * 0.76,
            _ => {}
        }
        let r = num(&k["corner_radius"]);
        let key = key(&mut keys, id, cx, cy, w, h, r, Fill::Black);
        if id.starts_with("vol_") {
            volume.push([x, y, w, h]);
            key.bare();
        }
        let label = k["icon"].as_str().or(k["label"].as_str()).unwrap_or("");
        if let Some(&digit) = DIGITS.iter().find(|&&d| d == label) {
            let beside = match digit {
                "*" => ".",
                "#" => "SEND",
                _ => letters(digit).unwrap_or(""),
            };
            key.legend("#14171c", Legend::Beside(digit, beside), 0.0);
        } else if let Some((icon, size)) = t5x_icon(label) {
            key.legend(WHITE, Legend::Icon(icon), size * s);
        } else if label == "OK" {
            key.legend(WHITE, Legend::Text("OK"), 3.4 * s);
        }
        if !k["led"].is_null() {
            lenses.push(rect(&k["led"]));
        }
    }

    // One hole, and rings around the hole, each with six more holes than
    // the ring inside, as phones.ts draws the grille.
    let (gx, gy) = point(&cradle["grille"]["center"]);
    let radius = num(&cradle["grille"]["radius"]);
    let holes = (0..6)
        .flat_map(|ring| {
            let n = (ring * 6).max(1);
            (0..n).map(move |i| {
                let r = ring as f64 * radius / 5.6;
                let (sin, cos) = (2.0 * std::f64::consts::PI * i as f64 / n as f64).sin_cos();
                (gx + r * sin, gy - r * cos)
            })
        })
        .collect();
    let parts = T5xParts {
        width,
        height,
        radius: num(&body["corner_radius"]),
        cradle: num(&body["cradle"]["width"]),
        top: num(&body["cradle"]["top"]),
        step: num(&body["step"]),
        strip: rect(&body["strip"]),
        pocket: rect(&cradle["pocket"]),
        hookswitch: rect(&cradle["hookswitch"]),
        tab: rect(&cradle["tab"]),
        cup: rect(&cradle["cup"]),
        holes,
        screen: rect(&screen["rect"]),
        screen_radius: num(&screen["corner_radius"]),
        neck: point(&screen["neck"]),
        neck_silver: screen["neck_silver"].as_bool().unwrap_or(false),
        mwi: rect(&d["mwi"]["rect"]),
        nav: (!d["nav"].is_null()).then(|| {
            let (x, y) = point(&d["nav"]["center"]);
            [x, y, num(&d["nav"]["radius"])]
        }),
        rocker: {
            let [[x, y, w0, h], [_, _, w1, _]] = volume[..] else {
                panic!("two volume keys");
            };
            [x, y, w0 + w1, h]
        },
        lenses,
        leaders: d["leaders"]
            .as_array()
            .map(|a| {
                a.iter()
                    .map(|l| l.as_array().expect("a leader").iter().map(point).collect())
                    .collect()
            })
            .unwrap_or_default(),
    };
    Panel {
        unit_mm: 1.0 / s,
        tilt_deg: 39.0,
        lcd: match d["display"]["kind"].as_str() {
            Some("grayscale") => Lcd::Gray { backlight: true },
            _ => Lcd::Color,
        },
        center: (width / 2.0, height / 2.0),
        keys,
        display: rect(&d["display"]["active"]),
        side: None,
        wing: [0.0, parts.top, parts.cradle, height],
        cups: Vec::new(),
        handset: rect(&d["handset"]["rect"]),
        bars: Vec::new(),
        bar_splits: Vec::new(),
        lines: Vec::new(),
        parts: Parts::T5x(Box::new(parts)),
    }
}

const TWO: &[&[&str]] = &[&["msgs", "xfer"], &["redial", "hold"]];
const THREE: &[&[&str]] = &[&["msgs", "xfer", "conf"], &["redial", "hold", "info"]];

pub fn panel(model: ModelId) -> Panel {
    match model {
        ModelId::D40 => old_family(model, 2, TWO, true, None, None, None),
        ModelId::D50 => old_family(model, 4, THREE, true, None, None, Some(Wing::Paper)),
        ModelId::D60 => new_family(2, false),
        ModelId::D65 => new_family(6, true),
        ModelId::D70 => old_family(
            model,
            6,
            THREE,
            false,
            Some(&["apps", "dir", "menu"]),
            Some("status"),
            Some(Wing::Display),
        ),
        ModelId::D80 => d80(),
        ModelId::B30 => edge_b(),
        ModelId::Vvx150 => vvx("vvx150"),
        ModelId::Vvx201 => vvx("vvx201"),
        ModelId::Vvx300 => vvx("vvx300"),
        ModelId::Vvx400 => vvx("vvx400"),
        ModelId::Vvx250 => vvx("vvx250"),
        ModelId::Vvx350 => vvx("vvx350"),
        ModelId::Vvx450 => vvx("vvx450"),
        ModelId::Vvx500 => vvx("vvx500"),
        ModelId::Vvx600 => vvx("vvx600"),
        ModelId::T54w => t5x("t54w"),
        ModelId::T57w => t5x("t57w"),
        ModelId::T53w => t5x("t53w"),
        ModelId::T53c => t5x("t53c"),
    }
}
