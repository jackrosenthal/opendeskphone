//! The T5x series, after `assets/yealink-front-panels.json` and the user
//! guide's side view: a slab of a base with a chamfer that rests on the
//! desk, a display that leans on a neck behind the base's top edge, an
//! arched handset with chamfered edges, and a stand with two legs.

use super::*;
use crate::panel::T5xParts;

pub(super) const T5X_KEY_H: f64 = 2.2;
/// The display's keys' height above the glass.
const SCREEN_KEY_H: f64 = 1.4;
/// The base's thickness, and the front shell's part of the thickness.
const THICK: f64 = 30.0;
const SHELL: f64 = 10.0;
/// How much steeper than the base the display stands, and how far the
/// display's bottom edge comes down and out toward the base's top edge.
const LEAN: f64 = 30.0;
const DROP: P2 = (6.0, 3.0);
/// The stand's top edge on the base's back, above the base's bottom edge.
const STAND_Y: f64 = 62.0;

/// The outline `pts` (y up the face, z out of the face) drawn out across
/// the face from xa to xb.
fn profile(pts: &[P2], xa: f64, xb: f64, bevel: f64) -> Mesh {
    geom::prism(pts, xa, xb, bevel, 4).map(|p| v3(p.z, p.x, p.y))
}

impl Builder<'_> {
    /// Where the desk's plane meets the base's back, above the base's
    /// bottom edge: the chamfer runs from the shell to there.
    fn t5x_chamfer(&self) -> f64 {
        (THICK - SHELL) * self.t.cos / self.t.sin
    }

    /// The height of the desk, on which the chamfer's rubber feet rest.
    pub(super) fn t5x_feet(&mut self, v: &T5xParts, m_pad: usize) -> f64 {
        let y = self.fy(v.height);
        let front = self.t.world(v3(0.0, y + 1.0, -SHELL));
        let desk_z = front.z - 1.0;
        for x in [0.14, 0.86] {
            let at = v3(self.fx(v.width * x), front.y + 16.0, 0.0);
            self.pad(m_pad, at, desk_z, 9.0, 24.0, 1.6);
        }
        desk_z
    }

    pub(super) fn t5x_base(&mut self, v: &T5xParts, m_body: usize, m_cup: usize) {
        let mm = 1.0 / self.k;
        let (w, h, r) = (v.width, v.height, v.radius);
        let inner = 5.0 * mm;
        // The shell: the cradle's column and the console, with a rounded
        // inner corner where the console's top edge meets the column.
        let arc = |cx: f64, cy: f64, r: f64, from: f64| {
            (0..=12).map(move |i| {
                let a = (from + 90.0 * i as f64 / 12.0).to_radians();
                (cx + r * a.cos(), cy + r * a.sin())
            })
        };
        let mut pts: Vec<P2> = arc(r, v.top + r, r, 180.0).collect();
        pts.extend(arc(v.cradle - r, v.top + r, r, 270.0));
        pts.extend(
            arc(v.cradle + inner, v.step - inner, inner, 90.0)
                .collect::<Vec<_>>()
                .into_iter()
                .rev(),
        );
        pts.extend(arc(w - r, v.step + r, r, 270.0));
        pts.extend(arc(w - r, h - r, r, 0.0));
        pts.extend(arc(r, h - r, r, 90.0));
        let pts = self.face(&pts);
        self.prism(pts, -SHELL, 0.0, m_body, 1.6, 4);

        // The housing behind the shell, chamfered along the desk.
        let bottom = self.fy(h);
        let foot = [
            (bottom + self.t5x_chamfer(), -THICK),
            (bottom + 1.0, -SHELL),
            (bottom + 1.0, -SHELL + 2.0),
        ];
        for (x0, x1, y) in [(0.0, v.cradle, v.top), (v.cradle - 12.0 * mm, w, v.step)] {
            let y = self.fy(y) - 1.0;
            let mut back = vec![
                (y, -SHELL + 2.0),
                (y, -SHELL - 6.0),
                (y - 4.0, -THICK + 5.0),
                (y - 11.0, -THICK),
            ];
            back.extend(foot);
            let mesh = profile(&back, self.fx(x0) + 1.0, self.fx(x1) - 1.0, 3.0);
            self.add(m_body, mesh);
        }

        let m_deep = self.material(mat("cradle", srgb("#2a3038"), 0.6));
        let [x, y, pw, ph] = v.pocket;
        let pts = self.rrect(x, y, pw, ph, [4.0 * mm; 4]);
        self.prism(pts, -0.5, 0.08, m_deep, 0.0, 0);
        let [x, y, pw, ph] = v.tab;
        let pts = self.rrect(x, y, pw, ph, [1.5 * mm; 4]);
        self.prism(pts, -0.5, 0.6, m_body, 0.3, 2);
        let [x, y, pw, ph] = v.hookswitch;
        let pts = self.rrect(x, y, pw, ph, [1.5 * mm; 4]);
        self.prism(pts, -0.5, 2.0, m_cup, 0.5, 2);
        for &(x, y) in &v.holes {
            let (hw, hh) = (1.8 * mm, 2.8 * mm);
            let pts = self.face(&geom::rrect(
                x - hw / 2.0,
                y - hh / 2.0,
                hw,
                hh,
                [hw / 2.0 - 0.01; 4],
                4,
            ));
            self.prism(pts, -0.5, 0.08, m_cup, 0.0, 0);
        }
        let [x, y, pw, ph] = v.cup;
        let (a, b) = (15.0 * mm, 3.0 * mm);
        let pts = self.rrect(x, y, pw, ph, [a, a, b, b]);
        self.prism(pts, -0.5, 0.08, m_deep, 0.0, 0);

        let m_strip = self.material(mat("strip", srgb("#bfc2c5"), 0.32).metal(0.45));
        let [x, y, pw, ph] = v.strip;
        let (a, b) = (mm, 5.5 * mm);
        let pts = self.rrect(x, y, pw, ph, [a, a, b, b]);
        self.prism(pts, -0.5, 0.2, m_strip, 0.1, 1);
    }

    /// The keys below the display.
    pub(super) fn t5x_keys(&mut self, v: &T5xParts, m_cup: usize, m_print: usize) {
        let mm = 1.0 / self.k;
        let m_key = self.material(mat("dark key", srgb("#22272d"), 0.42));
        let m_dial = self.material(mat("dial key", srgb("#a3abb2"), 0.35));
        if let Some([cx, cy, r]) = v.nav {
            let m_disc = self.material(mat("navigation disc", srgb("#b4bbbf"), 0.35).metal(0.2));
            let pts = self.face(&geom::circle(cx, cy, r, 72));
            self.prism(pts, -0.5, 0.5, m_disc, 0.2, 2);
        }
        let keys: Vec<Key> = self.p.keys.iter().filter(|k| !k.bare).cloned().collect();
        for k in keys.iter().filter(|k| !v.on_screen(k)) {
            let (x, y) = (k.cx - k.w / 2.0, k.cy - k.h / 2.0);
            let g = 0.45 * mm;
            let rim = self.key_outline(x - g, y - g, k.w + 2.0 * g, k.h + 2.0 * g, k.r + g);
            self.prism(rim, -0.5, 0.55, m_cup, 0.0, 0);
            let cap = self.key_outline(x, y, k.w, k.h, k.r);
            let m = if k.id.starts_with("dial_") {
                m_dial
            } else {
                m_key
            };
            self.add(m, geom::prism2(&cap, -0.5, T5X_KEY_H, [0.0, 0.5], 3));
        }
        let [x, y, w, h] = v.rocker;
        let pts = self.rrect(x, y, w, h, [1.6 * mm; 4]);
        self.add(m_key, geom::prism2(&pts, -0.5, T5X_KEY_H, [0.0, 0.5], 3));
        let wedge = [
            (x + w * 0.32, y + h * 0.62),
            (x + w * 0.68, y + h * 0.62),
            (x + w * 0.68, y + h * 0.3),
        ];
        let pts = self.face(&wedge);
        self.prism(pts, T5X_KEY_H - 0.2, T5X_KEY_H + 0.03, m_print, 0.0, 0);
    }

    /// A key's outline: a circle, where `r` is half the key's width.
    fn key_outline(&self, x: f64, y: f64, w: f64, h: f64, r: f64) -> Vec<P2> {
        if (w - h).abs() < 1e-6 && r >= w / 2.0 - 1e-6 {
            self.face(&geom::circle(x + w / 2.0, y + w / 2.0, w / 2.0, 32))
        } else {
            self.face(&geom::rrect(x, y, w, h, [r.min(h / 2.0 - 0.01); 4], 5))
        }
    }

    /// The display's housing with the picture and the keys on the glass,
    /// and the neck from the base.  The parts are built flat, as the front
    /// view shows them, then leaned on the housing's bottom edge.
    pub(super) fn t5x_screen(&mut self, v: &T5xParts, picture: usize, m_print: usize) {
        let mm = 1.0 / self.k;
        let [x, y, w, h] = v.screen;
        let bottom = self.fy(y + h);
        let (s, c) = LEAN.to_radians().sin_cos();
        let lean = |p: V3| {
            let (u, z) = (p.y - bottom, p.z);
            v3(p.x, bottom - DROP.0 + u * c - z * s, DROP.1 + u * s + z * c)
        };

        let from = self.parts.len();
        let m_case = self.material(mat("display case", srgb("#262a30"), 0.45));
        let m_glass = self.material(mat("glass", [0.005; 3], 0.08).coat(1.0));
        let r = v.screen_radius;
        let pts = self.rrect(x, y, w, h, [r; 4]);
        self.prism(pts, -7.0, 0.0, m_case, 1.0, 3);
        let i = 0.9 * mm;
        let pts = self.rrect(x + i, y + i, w - 2.0 * i, h - 2.0 * i, [r - i; 4]);
        self.prism(pts, -0.5, 0.15, m_glass, 0.1, 1);
        // The back bulges toward the middle.
        let top = h * self.k;
        let bulge: Vec<P2> = (0..=16)
            .map(|i| {
                let t = i as f64 / 16.0;
                (
                    bottom + 3.0 + (top - 6.0) * t,
                    -6.0 - 17.0 * (PI * t).sin().powf(0.7),
                )
            })
            .collect();
        let back = profile(&bulge, self.fx(x) + 4.0, self.fx(x + w) - 4.0, 2.0);
        self.add(m_case, back);
        self.plane(self.p.display, 0.2, picture);
        for line in &v.leaders {
            for p in line.windows(2) {
                let ((x0, y0), (x1, y1)) = (p[0], p[1]);
                let l = (x1 - x0).hypot(y1 - y0);
                let (dx, dy) = ((y0 - y1) / l * 0.15 * mm, (x1 - x0) / l * 0.15 * mm);
                let pts = self.face(&[
                    (x0 - dx, y0 - dy),
                    (x1 - dx, y1 - dy),
                    (x1 + dx, y1 + dy),
                    (x0 + dx, y0 + dy),
                ]);
                self.prism(pts, 0.0, 0.2, m_print, 0.0, 0);
            }
        }
        let m_key = self.material(mat("display key", srgb("#30343c"), 0.4));
        let keys: Vec<Key> = self
            .p
            .keys
            .iter()
            .filter(|k| v.on_screen(k))
            .cloned()
            .collect();
        for k in &keys {
            let cap = self.key_outline(k.cx - k.w / 2.0, k.cy - k.h / 2.0, k.w, k.h, k.r);
            self.add(m_key, geom::prism2(&cap, 0.0, SCREEN_KEY_H, [0.0, 0.4], 2));
        }
        let m_lens = self.material(mat("lamp", srgb("#757a7b"), 0.2).coat(0.5));
        for &[x, y, w, h] in &v.lenses {
            let pts = self.rrect(x, y, w, h, [0.5 * mm; 4]);
            self.prism(pts, SCREEN_KEY_H - 0.2, SCREEN_KEY_H + 0.03, m_lens, 0.0, 0);
        }
        let m_mwi = self
            .material(mat("message lamp", [0.5, 0.02, 0.02], 0.25).emit([1.0, 0.07, 0.04], 2.2));
        let [x, y, w, h] = v.mwi;
        let pts = self.rrect(x, y - 0.3 * mm, w, h + 0.3 * mm, [0.4 * mm; 4]);
        self.prism(pts, -4.0, 0.25, m_mwi, 0.2, 2);
        for (_, mesh) in &mut self.parts[from..] {
            *mesh = std::mem::take(mesh).map(lean);
        }

        // The neck, from the base's top edge to the display's back.
        let m_neck = if v.neck_silver {
            self.material(mat("neck", srgb("#b4b9be"), 0.35).metal(0.5))
        } else {
            self.material(mat("neck", srgb("#0c0e10"), 0.8))
        };
        let step = self.fy(v.step);
        let on_back = |u: f64, z: f64| {
            let p = lean(v3(0.0, bottom + u, z));
            (p.y, p.z)
        };
        let neck = [
            (step - 4.0, -3.0),
            (step - 4.0, -17.0),
            on_back(45.0, -24.0),
            on_back(5.0, -4.0),
        ];
        let (x0, w) = v.neck;
        let mesh = profile(&neck, self.fx(x0), self.fx(x0 + w), 0.8);
        self.add(m_neck, mesh);
    }

    /// The handset, whose ends rest in the cradle and whose middle arches
    /// clear of the cradle, with a flat, chamfered top.  Returns the
    /// opening of the cord's jack in the mouthpiece end.
    pub(super) fn t5x_handset(&mut self, m_handset: usize, m_cup: usize) -> V3 {
        // By millimeters from the earpiece end: half the width, and the
        // heights of the underside and the top above the face.
        const HALF: [(f64, f64); 4] = [(0.0, 24.0), (4.0, 25.0), (150.0, 23.0), (185.0, 22.5)];
        const UNDER: [(f64, f64); 8] = [
            (0.0, 6.0),
            (6.0, 0.5),
            (38.0, 0.5),
            (60.0, 13.0),
            (95.0, 19.0),
            (130.0, 12.0),
            (152.0, 0.5),
            (185.0, 0.5),
        ];
        const TOP: [(f64, f64); 7] = [
            (0.0, 25.0),
            (15.0, 30.0),
            (50.0, 38.0),
            (90.0, 42.0),
            (130.0, 37.0),
            (165.0, 26.0),
            (185.0, 18.0),
        ];
        const CHAMFER: f64 = 6.0;
        let [hx, hy, hw, hh] = self.p.handset;
        let cx = self.fx(hx + hw / 2.0);
        let length = hh * self.k;
        let rings = 60usize;
        let mut mouth = 0.0;
        let sections: Vec<Vec<V3>> = (0..=rings)
            .map(|i| {
                let u = length * i as f64 / rings as f64;
                let half = smooth_table(&HALF, u, 3.0);
                let (zb, zt) = (smooth_table(&UNDER, u, 6.0), smooth_table(&TOP, u, 14.0));
                mouth = zb + 5.0;
                let y = self.fy(hy) - u;
                let ring = [
                    (half, zb + 2.0),
                    (half, zt - CHAMFER),
                    (half - CHAMFER, zt),
                    (-half + CHAMFER, zt),
                    (-half, zt - CHAMFER),
                    (-half, zb + 2.0),
                    (-half + 2.0, zb),
                    (half - 2.0, zb),
                ];
                // Each corner twice, so that the facets stay flat.
                ring.iter()
                    .flat_map(|&(x, z)| [v3(cx + x, y, z); 2])
                    .collect()
            })
            .collect();
        self.loft(m_handset, &sections);
        let y = self.fy(hy + hh) - 0.02;
        let mut hole = Mesh::default();
        let n = v3(0.0, -1.0, 0.0);
        let at = |x: f64, z: f64| v3(cx + x, y, mouth + z);
        let corners = [(-6.0, -3.0), (6.0, -3.0), (6.0, 3.0), (-6.0, 3.0)]
            .map(|(x, z)| hole.vertex(at(x, z), n));
        hole.quad(corners[0], corners[1], corners[2], corners[3]);
        self.add(m_cup, hole);
        v3(cx, y + 2.0, mouth)
    }

    /// The stand: a bar across the base's back, and a tapered leg at each
    /// end of the bar down to the desk.  Returns the handset's jack in the
    /// base's back, and the way the cord leaves the jack.
    pub(super) fn t5x_stand(&mut self, v: &T5xParts, desk_z: f64, m: usize) -> (V3, V3) {
        const REACH: f64 = 155.0;
        const LEG: f64 = 24.0;
        let bottom = self.fy(v.height);
        let t = self.t;
        let front = t.world(v3(0.0, bottom, 0.0));
        let root = t.world(v3(0.0, bottom + STAND_Y - 8.0, -THICK + 2.0));
        let foot = v3(0.0, front.y + REACH, desk_z + 2.0);
        let along = (foot - root).normalized();
        let n = v3(0.0, -along.z, along.y);
        let length = (foot - root).length();
        let side = |to: f64, thick: f64| -> Vec<P2> {
            [
                (0.0, -7.0),
                (0.0, 7.0),
                (to, thick / 2.0),
                (to, -thick / 2.0),
            ]
            .map(|(u, h)| {
                let p = t.model(root + along * u + n * h);
                (p.y, p.z)
            })
            .to_vec()
        };
        let (xa, xb) = (self.fx(v.width * 0.03), self.fx(v.width * 0.97));
        for x in [xa, xb - LEG] {
            let leg = profile(&side(length, 4.0), x, x + LEG, 1.2);
            self.add(m, leg);
        }
        let bar = profile(&side(24.0, 12.0), xa + 2.0, xb - 2.0, 1.2);
        self.add(m, bar);
        let [hx, _, hw, _] = self.p.handset;
        let jack = v3(
            self.fx(hx + hw / 2.0) + 14.0,
            bottom + self.t5x_chamfer() + 10.0,
            -THICK + 1.5,
        );
        (jack, v3(0.0, 0.0, -1.0))
    }
}
