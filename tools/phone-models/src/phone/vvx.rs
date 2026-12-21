//! The VVX, after the body, cradle, stand, and handset that
//! `assets/vvx-front-panels.json` measures and the RE notes describe: a
//! face slab, bowed or rectangular; a rear housing on the lower part of the
//! back that carries the stand; a flat stand with two legs; and a banana
//! or bar handset.

use super::*;
use crate::panel::{VvxLamp, VvxParts};

/// The keys' height above the console, and the raised display panel's.
pub(super) const VVX_KEY_H: f64 = 2.0;
const PANEL_H: f64 = 1.6;
/// The hook housing's and the cup's tops.
const HOOK_Z: f64 = -1.0;
const CUP_Z: f64 = WING_Z + 3.0;

/// Points of a cubic Bezier curve, without the first.
fn cubic(p0: P2, c0: P2, c1: P2, p1: P2, n: usize) -> Vec<P2> {
    (1..=n)
        .map(|i| {
            let t = i as f64 / n as f64;
            let u = 1.0 - t;
            let (a, b, c, d) = (u * u * u, 3.0 * u * u * t, 3.0 * u * t * t, t * t * t);
            (
                a * p0.0 + b * c0.0 + c * c1.0 + d * p1.0,
                a * p0.1 + b * c0.1 + c * c1.1 + d * p1.1,
            )
        })
        .collect()
}

/// A slot `w` wide along the polyline `pts`.
fn slot(pts: &[P2], w: f64) -> Vec<P2> {
    let n = pts.len();
    let side = |i: usize, s: f64| {
        let (a, b) = (pts[i.saturating_sub(1)], pts[(i + 1).min(n - 1)]);
        let (dx, dy) = (b.0 - a.0, b.1 - a.1);
        let l = dx.hypot(dy);
        (
            pts[i].0 - dy / l * s * w / 2.0,
            pts[i].1 + dx / l * s * w / 2.0,
        )
    };
    let mut out: Vec<P2> = (0..n).map(|i| side(i, 1.0)).collect();
    out.extend((0..n).rev().map(|i| side(i, -1.0)));
    out
}

/// A flat ring at height z between two outlines (face millimeters) of as
/// many points.
fn ring(outer: &[P2], inner: &[P2], z: f64) -> Mesh {
    let mut m = Mesh::default();
    let up = v3(0.0, 0.0, 1.0);
    let (outer, inner) = (geom::ccw(outer), geom::ccw(inner));
    let n = outer.len();
    let o: Vec<u32> = outer
        .iter()
        .map(|p| m.vertex(v3(p.0, p.1, z), up))
        .collect();
    let i: Vec<u32> = inner
        .iter()
        .map(|p| m.vertex(v3(p.0, p.1, z), up))
        .collect();
    for k in 0..n {
        let j = (k + 1) % n;
        m.quad(i[k], o[k], o[j], i[j]);
    }
    m
}

impl Builder<'_> {
    /// The face: the console, the cradle, the keys, and the display.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn vvx_face(
        &mut self,
        v: &VvxParts,
        screen: usize,
        m_body: usize,
        m_key: usize,
        m_cup: usize,
        m_tick: usize,
        m_gloss: usize,
    ) {
        let mm = 1.0 / self.k;
        let t = v.style.thick;
        let bowed = v.arcs.is_some();
        let [cx0, cy0, cx1, cy1] = v.console;
        let [wx0, wy0, wx1, wy1] = self.p.wing;
        let rc = 2.0 * mm;
        if bowed {
            let pts = self.face(&v.outline(5.0 * mm));
            self.prism(pts, -t, 0.0, m_body, 2.2, 4);
            // The cradle, sunk below the console.
            let pts = self.rrect(
                wx0,
                wy0,
                wx1 - wx0 + 10.0 * mm,
                wy1 - wy0,
                [4.0 * mm, 0.0, 0.0, 4.0 * mm],
            );
            self.prism(pts, -t + 1.5, WING_Z, m_body, 2.0, 4);
        } else {
            // The rectangular body: the console, and the cradle sunk the
            // body's full height.
            let pts = self.rrect(cx0, cy0, cx1 - cx0, cy1 - cy0, [0.0, rc, rc, 0.0]);
            self.prism(pts, -t, 0.0, m_body, 1.2, 3);
            let pts = self.rrect(wx0, wy0, wx1 - wx0 + mm, wy1 - wy0, [rc, 0.0, 0.0, rc]);
            self.prism(pts, -t, WING_Z, m_body, 1.2, 3);
        }

        // The hook housing at the cradle's top, or the pocket open at the
        // top edge; the hookswitch, and the tab below the hookswitch.
        let [x, y, w, h] = v.hook;
        if v.hook_pocket {
            let pts = self.rrect(x, y, w, h, [0.0, 0.0, 4.0 * mm, 4.0 * mm]);
            self.prism(pts, WING_Z - 0.2, WING_Z + 0.1, m_cup, 0.0, 0);
        } else {
            let pts = self.rrect(x, y, w, h, [4.0 * mm; 4]);
            self.prism(pts, -t + 1.5, HOOK_Z, m_body, 1.5, 3);
        }
        let hook_top = if v.hook_pocket { WING_Z } else { HOOK_Z };
        let [x, y, w, h] = v.hookswitch;
        let pts = self.rrect(x, y, w, h, [1.2 * mm; 4]);
        self.prism(pts, hook_top - 1.0, hook_top + 1.5, m_cup, 0.4, 2);
        if let Some([x, y, w, h]) = v.tab {
            let pts = self.rrect(x, y, w, h, [1.5 * mm; 4]);
            self.prism(pts, WING_Z - 0.2, WING_Z + 0.8, m_body, 0.4, 2);
        }
        // The cup the mouthpiece rests in: on the bowed body narrow and
        // round at the top, widening to the bottom; on the rectangular body
        // a rounded pocket.
        let [x, y, w, h] = v.cup;
        let cup = if bowed {
            let r = 3.0 * mm;
            let mut cup = vec![(x, y + h - r)];
            cup.extend(cubic(
                (x, y + h - r),
                (x, y + h * 0.35),
                (x + w * 0.2, y),
                (x + w / 2.0, y),
                16,
            ));
            cup.extend(cubic(
                (x + w / 2.0, y),
                (x + w * 0.8, y),
                (x + w, y + h * 0.35),
                (x + w, y + h - r),
                16,
            ));
            cup.extend([(x + w - r, y + h), (x + r, y + h)]);
            self.face(&cup)
        } else {
            self.rrect(x, y, w, h, [8.0 * mm; 4])
        };
        self.prism(cup, -t + 1.5, CUP_Z, m_body, 1.5, 3);

        // The grille: round holes, or nested rounded triangles, point
        // down, of slots along the sides, as phones.ts draws the grille.
        if !v.holes.is_empty() {
            for &[hx, hy, hr] in &v.holes {
                let pts = self.face(&geom::circle(hx, hy, hr, 12));
                self.prism(pts, WING_Z - 0.2, WING_Z + 0.12, m_cup, 0.0, 0);
            }
        } else {
            let [gx, gy, gw, gh] = v.grille;
            let (gcx, gcy) = (gx + gw / 2.0, gy + gh / 2.0 - 0.08 * gh);
            for i in 0..7 {
                let k = 1.0 - 0.12 * i as f64;
                let corners = [(-0.58, -0.46), (0.58, -0.46), (0.0, 0.6)]
                    .map(|(cx, cy)| (gcx + cx * gw * k, gcy + (cy + 0.08) * gh * k));
                for j in 0..3 {
                    let (a, b) = (corners[j], corners[(j + 1) % 3]);
                    let c = (
                        gcx + ((a.0 + b.0) / 2.0 - gcx) * 0.9,
                        gcy + ((a.1 + b.1) / 2.0 - gcy) * 0.9,
                    );
                    let line: Vec<P2> = (0..=16)
                        .map(|n| {
                            let t = 0.14 + 0.72 * n as f64 / 16.0;
                            let u = 1.0 - t;
                            (
                                u * u * a.0 + 2.0 * u * t * c.0 + t * t * b.0,
                                u * u * a.1 + 2.0 * u * t * c.1 + t * t * b.1,
                            )
                        })
                        .collect();
                    let pts = self.face(&slot(&line, 1.3 * mm));
                    self.prism(pts, WING_Z - 0.2, WING_Z + 0.12, m_cup, 0.0, 0);
                }
            }
        }

        // The rails down the console's sides, clear of the corners.
        let m_rail = match v.style.rails {
            Some(c) => self.material(mat("side rail", srgb(c), 0.3).metal(0.6).coat(0.3)),
            None => m_body,
        };
        let corner = |d: f64| {
            let r = 5.0 * mm;
            if d < r {
                r - (r * r - (r - d).powi(2)).sqrt()
            } else {
                0.0
            }
        };
        for &[x, y, w, h] in &v.rails {
            let (xa, xb) = (x.max(cx0 + 0.5 * mm), (x + w).min(cx1 - 0.5 * mm));
            let inset = |x: f64| 4.0 * mm + corner((x - cx0).min(cx1 - x));
            let rail = [
                (xa, y.max(v.top(xa) + inset(xa))),
                (xb, y.max(v.top(xb) + inset(xb))),
                (xb, (y + h).min(v.bottom(xb) - inset(xb))),
                (xa, (y + h).min(v.bottom(xa) - inset(xa))),
            ];
            let pts = self.face(&rail);
            self.prism(pts, -0.5, 0.3, m_rail, 0.3, 2);
        }
        if let Some(inset) = v.parting {
            for x in [cx0 + inset, cx1 - inset] {
                let pts = self.rrect(
                    x - 0.15 * mm,
                    v.top(x) + 1.2 * mm,
                    0.3 * mm,
                    v.bottom(x) - v.top(x) - 2.4 * mm,
                    [0.0; 4],
                );
                self.prism(pts, -0.2, 0.03, m_tick, 0.0, 0);
            }
        }

        // The VVX 500's and 600's center column: the logo band, the glass,
        // and the glossy keypad panel.
        let m_black = self.material(mat("center column", [0.010, 0.010, 0.011], 0.3).coat(0.5));
        if let Some([[x, _, w, _], [_, ly, _, lh], [kx, ky, kw, kh]]) = v.center_panel {
            let pts = self.face(&v.band(x, x + w, v.bottom(x + w / 2.0), 0.0, rc));
            self.prism(pts, -0.5, 0.4, m_black, 0.3, 2);
            let pts = self.rrect(x, ly + lh - 0.15 * mm, w, 0.3 * mm, [0.0; 4]);
            self.prism(pts, 0.2, 0.43, m_tick, 0.0, 0);
            let pts = self.rrect(kx, ky, kw, kh, [1.5 * mm; 4]);
            self.prism(pts, 0.0, 0.8, m_gloss, 0.4, 3);
        }
        // The keypad panel of the VVX 150, 250, 350, and 450: matte, with
        // the dark bar under Back and Home, the navigation ring's well, and
        // the groove that cuts off the corner Mute sits in.
        if let Some(
            [
                [x, y, w, h],
                [nx, ny, nw, _],
                [bx, by, bw, bh],
                [gx, gy, gw, gh],
            ],
        ) = v.keypad_panel
        {
            let m_matte = self.material(mat("keypad panel", srgb("#26272a"), 0.6));
            let right = if x + w >= cx1 - mm { rc } else { 0.0 };
            let pts = self.rrect(x, y, w, h, [0.0, 0.0, right, 0.0]);
            self.prism(pts, -0.5, 0.3, m_matte, 0.2, 2);
            let pts = self.rrect(bx, by, bw, bh, [2.0 * mm; 4]);
            self.prism(pts, 0.0, 0.55, m_cup, 0.2, 2);
            let pts = self.face(&geom::circle(nx + nw / 2.0, ny + nw / 2.0, nw / 2.0, 64));
            self.prism(pts, 0.0, 0.55, m_cup, 0.2, 2);
            let (dx, dy) = (gw / gw.hypot(gh) * 0.3 * mm, gh / gw.hypot(gh) * 0.3 * mm);
            let groove = [
                (gx - dy, gy + gh - dx),
                (gx + gw - dy, gy - dx),
                (gx + gw + dy, gy + dx),
                (gx + dy, gy + gh + dx),
            ];
            let pts = self.face(&groove);
            self.prism(pts, 0.0, 0.32, m_cup, 0.0, 0);
        }

        // The display panel: raised from the top edge down around the
        // window on the bowed body, with a lip over the window's top; flush
        // on the rectangular body; or a strip down to the window.
        let [wx, wy, ww, wh] = v.window;
        let mut window_z = 0.3;
        if let Some([px, _, pw, ph]) = v.display_panel {
            let m_panel = match v.style.panel {
                Some(c) => self.material(mat("display strip", srgb(c), 0.3).metal(0.6).coat(0.3)),
                None => m_gloss,
            };
            let around = ph > wy + wh;
            let z = if !bowed {
                0.3
            } else if around {
                PANEL_H
            } else {
                0.6
            };
            let pts = self.face(&v.band(px, px + pw, ph, 3.0 * mm, rc));
            self.prism(pts, -1.0, z, m_panel, 0.6, 3);
            if around {
                window_z = z;
                if bowed {
                    let pts = self.rrect(
                        px + 0.5 * mm,
                        wy - 1.2 * mm,
                        pw - mm,
                        1.8 * mm,
                        [0.6 * mm; 4],
                    );
                    self.prism(pts, z - 0.2, z + 0.5, m_panel, 0.3, 2);
                }
            }
        }
        // The window, the glass over the window (the VVX 500 and 600), and
        // the picture.
        let m_window = self.material(mat("display window", [0.004; 3], 0.1).coat(1.0));
        let pts = self.rrect(wx, wy, ww, wh, [0.6 * mm; 4]);
        self.prism(pts, window_z - 0.6, window_z + 0.02, m_window, 0.0, 0);
        if let Some([gx, gy, gw, gh]) = v.glass {
            window_z = 1.0;
            let pts = self.rrect(gx, gy, gw, gh, [0.6 * mm; 4]);
            self.prism(pts, 0.0, window_z, m_window, 0.3, 2);
        }
        self.plane(self.p.display, window_z + 0.04, screen);

        let [mx, my, mw, mh] = v.mwi;
        let m_mwi = self
            .material(mat("message lamp", [0.5, 0.02, 0.02], 0.25).emit([1.0, 0.07, 0.04], 2.2));
        let pts = self.rrect(mx, my, mw, mh, [mw.min(mh) / 2.0 - 0.01; 4]);
        self.prism(pts, -3.5, 0.25, m_mwi, 0.3, 3);

        // The grooves from the line keys to the display panel, or the
        // printed leaders to the window.
        let m_line = self.material(mat("leader", srgb("#55585c"), 0.5));
        let m_lines = if v.style.grooves { m_tick } else { m_line };
        for &[lx0, ly0, lx1, ly1] in &self.p.lines.clone() {
            let pts = if ly0 == ly1 {
                self.rrect(lx0, ly0 - 0.25 * mm, lx1 - lx0, 0.5 * mm, [0.0; 4])
            } else {
                self.rrect(lx0 - 0.25 * mm, ly0, 0.5 * mm, ly1 - ly0, [0.0; 4])
            };
            self.prism(pts, window_z - 0.2, window_z + 0.03, m_lines, 0.0, 0);
        }

        // The wells and rims the keys sit in, the keys, the navigation
        // ring around Select, the volume rocker, and the keys' lamps, dark.
        let m_rim = self.material(mat("key rim", srgb("#4b4d51"), 0.45));
        let m_rail_rim = self.material(mat("rail key ring", srgb("#cfd2d5"), 0.35));
        for well in &v.wells {
            let pts = self.face(well);
            self.prism(pts, -0.3, 0.15, m_cup, 0.0, 0);
        }
        for (rim, light) in &v.rims {
            let pts = self.face(rim);
            let m = if *light { m_rail_rim } else { m_rim };
            self.add(m, geom::prism2(&pts, -0.5, 0.35, [0.0, 0.2], 1));
        }
        let keys: Vec<Key> = self.p.keys.iter().filter(|k| !k.bare).cloned().collect();
        for k in &keys {
            let pts = match &k.outline {
                Some(o) => self.face(o),
                None if k.w == k.h && k.r >= k.w / 2.0 => {
                    self.face(&geom::circle(k.cx, k.cy, k.r, 32))
                }
                None => self.rrect(
                    k.cx - k.w / 2.0,
                    k.cy - k.h / 2.0,
                    k.w,
                    k.h,
                    [k.r.min(k.h / 2.0 - 0.01).max(0.01); 4],
                ),
            };
            self.add(m_key, geom::prism2(&pts, -0.5, VVX_KEY_H, [0.0, 0.6], 3));
        }
        if let Some([ncx, ncy, sr, nr]) = v.nav {
            if v.style.rims {
                let pts = self.face(&geom::circle(ncx, ncy, nr + 0.5 * mm, 96));
                self.add(m_rim, geom::prism2(&pts, -0.5, 0.35, [0.0, 0.2], 2));
            }
            let pts = self.face(&geom::circle(ncx, ncy, nr, 96));
            self.add(
                m_key,
                geom::prism2(&pts, -0.5, VVX_KEY_H - 0.3, [0.0, 0.8], 3),
            );
            let pts = self.face(&geom::circle(ncx, ncy, sr + 0.9 * mm, 48));
            self.prism(pts, VVX_KEY_H - 0.7, VVX_KEY_H - 0.25, m_cup, 0.0, 0);
            if v.nav_x {
                // The ring's split on the diagonals.
                for i in [1.0, 3.0, 5.0, 7.0] {
                    let (s, c) = (i * PI / 4.0).sin_cos();
                    let (r0, r1) = (sr + 0.9 * mm, nr - 0.6 * mm);
                    let (nx, ny) = (-s * 0.15 * mm, c * 0.15 * mm);
                    let tick = [
                        (ncx + c * r0 + nx, ncy + s * r0 + ny),
                        (ncx + c * r1 + nx, ncy + s * r1 + ny),
                        (ncx + c * r1 - nx, ncy + s * r1 - ny),
                        (ncx + c * r0 - nx, ncy + s * r0 - ny),
                    ];
                    let pts = self.face(&tick);
                    self.prism(pts, VVX_KEY_H - 0.6, VVX_KEY_H - 0.25, m_cup, 0.0, 0);
                }
            }
        }
        if let Some([rx, ry, rw, rh]) = v.rocker {
            let r = rw.min(rh) / 2.0;
            let g = 0.5 * mm;
            let rail = v.rails.iter().any(|&[x, _, w, _]| x <= rx && rx <= x + w);
            if v.style.rims || rail {
                let pts = self.rrect(
                    rx - g,
                    ry - g,
                    rw + 2.0 * g,
                    rh + 2.0 * g,
                    [r + g - 0.01; 4],
                );
                let m = if rail { m_rail_rim } else { m_rim };
                self.add(m, geom::prism2(&pts, -0.5, 0.35, [0.0, 0.2], 2));
            }
            let pts = self.rrect(rx, ry, rw, rh, [r - 0.01; 4]);
            self.add(m_key, geom::prism2(&pts, -0.5, VVX_KEY_H, [0.0, 0.6], 3));
            let pts = if rw > rh {
                self.rrect(
                    rx + rw / 2.0 - 0.15 * mm,
                    ry + 0.8 * mm,
                    0.3 * mm,
                    rh - 1.6 * mm,
                    [0.0; 4],
                )
            } else {
                self.rrect(
                    rx + 0.8 * mm,
                    ry + rh / 2.0 - 0.15 * mm,
                    rw - 1.6 * mm,
                    0.3 * mm,
                    [0.0; 4],
                )
            };
            self.prism(pts, VVX_KEY_H - 0.3, VVX_KEY_H + 0.02, m_tick, 0.0, 0);
        }
        let m_led = self.material(mat("lamp", srgb("#55585d"), 0.2).coat(0.5));
        for lamp in &v.lamps {
            match lamp {
                VvxLamp::Dot([lx, ly, lr]) => {
                    let pts = self.face(&geom::circle(*lx, *ly, *lr, 16));
                    self.prism(pts, VVX_KEY_H - 0.3, VVX_KEY_H + 0.02, m_led, 0.0, 0);
                }
                VvxLamp::Lens([lx, ly, lw, lh]) => {
                    let pts = self.rrect(*lx, *ly, *lw, *lh, [lh / 2.0 - 0.01; 4]);
                    self.prism(pts, VVX_KEY_H - 0.3, VVX_KEY_H + 0.02, m_led, 0.0, 0);
                }
                VvxLamp::Ring(outer, inner) => {
                    let mesh = ring(&self.face(outer), &self.face(inner), 0.36);
                    self.add(m_led, mesh);
                }
            }
        }
    }

    /// The handset, whose ends rest on the hook and in the cup and whose
    /// middle stands clear of the cradle: a banana, wider at the earpiece
    /// end, or a straight bar with squared ends and a scooped grip.
    /// Returns the opening of the cord's jack in the mouthpiece end.
    pub(super) fn vvx_handset(&mut self, bar: bool, m_handset: usize, m_cup: usize) -> V3 {
        // By millimeters from the earpiece end of a handset 189 long and 45
        // wide (the banana) or 206 long and 46 wide (the bar): half the
        // width, and the heights of the underside and the top above the
        // face.
        const BANANA: [&[(f64, f64)]; 3] = [
            &[
                (0.0, 22.0),
                (4.0, 23.5),
                (40.0, 23.5),
                (70.0, 20.5),
                (170.0, 20.5),
                (183.0, 18.5),
                (189.0, 12.0),
            ],
            &[
                (0.0, 2.0),
                (32.0, HOOK_Z + 0.2),
                (55.0, 1.5),
                (95.0, 12.0),
                (135.0, 6.0),
                (160.0, CUP_Z + 0.2),
                (180.0, CUP_Z + 0.2),
                (189.0, CUP_Z + 1.5),
            ],
            &[
                (0.0, 26.0),
                (30.0, 33.0),
                (70.0, 40.0),
                (100.0, 41.0),
                (130.0, 37.0),
                (160.0, 30.0),
                (180.0, 25.0),
                (189.0, 21.0),
            ],
        ];
        const BAR: [&[(f64, f64)]; 3] = [
            &[(0.0, 19.0), (4.0, 23.0), (202.0, 23.0), (206.0, 19.0)],
            &[
                (0.0, 4.0),
                (30.0, HOOK_Z + 0.2),
                (50.0, HOOK_Z + 0.2),
                (75.0, 9.0),
                (130.0, 9.0),
                (160.0, CUP_Z + 0.2),
                (200.0, CUP_Z + 0.2),
                (206.0, CUP_Z + 2.5),
            ],
            &[
                (0.0, 24.0),
                (6.0, 29.0),
                (100.0, 33.0),
                (200.0, 28.0),
                (206.0, 23.0),
            ],
        ];
        let ([half_t, under_t, top_t], size) = if bar {
            (BAR, (206.0, 46.0))
        } else {
            (BANANA, (189.0, 45.0))
        };
        let [hx, hy, hw, hh] = self.p.handset;
        let cx = self.fx(hx + hw / 2.0);
        let length = hh * self.k;
        let (along, across) = (size.0 / length, hw * self.k / size.1);
        let rings = 120usize;
        let mut sections = Vec::with_capacity(rings + 1);
        let mut mouth_mid = 0.0;
        for i in 0..=rings {
            let u = length * i as f64 / rings as f64;
            let half = smooth_table(half_t, u * along, 3.0) * across;
            let zb = smooth_table(under_t, u * along, 12.0);
            let zt = smooth_table(top_t, u * along, 15.0);
            if i == rings {
                mouth_mid = (zb + zt) / 2.0;
            }
            let (rt, rb): (f64, f64) = if bar { (6.0, 3.0) } else { (9.0, 4.0) };
            let rt = rt.min(half).min((zt - zb) / 2.0);
            let rb = rb.min(half).min((zt - zb) / 2.0);
            let y = self.fy(hy) - u;
            sections.push(section(cx, y, half, zb, zt, rt, rb, 6));
        }
        self.loft(m_handset, &sections);
        let y = self.fy(hy + hh) - 0.02;
        let mut hole = Mesh::default();
        let n = v3(0.0, -1.0, 0.0);
        let (w, h) = (11.0 / 2.0, 5.0 / 2.0);
        let a = hole.vertex(v3(cx - w, y, mouth_mid - h), n);
        let b = hole.vertex(v3(cx + w, y, mouth_mid - h), n);
        let c = hole.vertex(v3(cx + w, y, mouth_mid + h), n);
        let d = hole.vertex(v3(cx - w, y, mouth_mid + h), n);
        hole.quad(a, b, c, d);
        self.add(m_cup, hole);
        v3(cx, y + 2.0, mouth_mid)
    }

    /// The rubber feet under the bottom edge, near the back, where the
    /// body rests on the desk.  Returns the desk's height.
    pub(super) fn vvx_feet(&mut self, v: &VvxParts, m_pad: usize) -> f64 {
        let mm = 1.0 / self.k;
        let t = v.style.thick;
        let [x0, _, x1, _] = v.console;
        let mid = (x0 + x1) / 2.0;
        let corner = |b: &Builder, x: f64| b.t.world(v3(b.fx(x), b.fy(v.bottom(x)), -t + 3.5));
        let desk_z = self.t.world(v3(self.fx(mid), self.fy(v.bottom(mid)), -t)).z - 1.0;
        for x in [x0 + 30.0 * mm, x1 - 30.0 * mm] {
            let at = corner(self, x);
            self.pad(m_pad, at, desk_z, 5.0, 9.0, at.z - desk_z + 0.8);
        }
        desk_z
    }

    /// The rear housing, a wedge on the lower two-thirds of the back whose
    /// underside, the jack bay, faces the desk, and the stand, a flat
    /// molding hooked into the housing's back: a tongue, a plate across
    /// the width, and two legs to the desk with rubber feet.  Returns the
    /// handset's jack in the bay and the way the cord leaves the jack.
    pub(super) fn vvx_back(
        &mut self,
        v: &VvxParts,
        desk_z: f64,
        m_body: usize,
        m_stand: usize,
        m_pad: usize,
    ) -> (V3, V3) {
        const T: f64 = 4.0;
        let mm = 1.0 / self.k;
        let thick = v.style.thick;
        let [x0, y0, x1, y1] = v.console;
        let back = self.t.model(v3(0.0, 1.0, 0.0));
        let up = self.t.model(v3(0.0, 0.0, 1.0));
        let p1 = (self.fy(y0 + (y1 - y0) / 3.0), -thick + 1.0);
        let p2 = (self.fy(v.bottom(x0) - 6.0 * mm), -thick + 1.0);
        let p3 = (p2.0 + back.y * 40.0, p2.1 + back.z * 40.0);
        let (xa, xb) = (self.fx(v.cradle[0] + 6.0 * mm), self.fx(x1 - 6.0 * mm));
        let housing = geom::prism(&[p1, p2, p3], xa, xb, 5.0, 4).map(|p| v3(p.z, p.x, p.y));
        self.add(m_body, housing);

        // The stand, in the plate's frame: across, along from the slot
        // down to the desk, and through the plate; at most 137 mm wide,
        // and narrower than the housing.
        let xc = (xa + xb) / 2.0;
        let half = 68.5f64.min((xb - xa) / 2.0 - 4.0);
        let slot = self.t.world(v3(
            xc,
            p3.0 + 0.25 * (p1.0 - p3.0),
            p3.1 + 0.25 * (p1.1 - p3.1),
        ));
        let length = 90.0;
        let foot_z = desk_z + 2.5 + T / 2.0;
        let foot = v3(
            xc,
            slot.y + (length * length - (slot.z - foot_z).powi(2)).sqrt(),
            foot_z,
        );
        let (u, along) = (v3(1.0, 0.0, 0.0), (foot - slot).normalized());
        let n = u.cross(along);
        let leg = half - 28.0;
        let outline = [
            (-20.0, -11.0),
            (20.0, -11.0),
            (20.0, 0.0),
            (half, 0.0),
            (half, length),
            (leg, length),
            (leg, 35.0),
            (-leg, 35.0),
            (-leg, length),
            (-half, length),
            (-half, 0.0),
            (-20.0, 0.0),
        ];
        let t = self.t;
        let plate = geom::prism(&outline, 0.0, T, 1.0, 2)
            .map(|p| t.model(slot + u * p.x + along * p.y + n * (p.z - T / 2.0)));
        self.add(m_stand, plate);
        for sx in [-1.0, 1.0] {
            let at = slot + u * (sx * (half - 14.0)) + along * (length - 6.0);
            self.pad(m_pad, v3(at.x, at.y, desk_z), desk_z, 10.0, 24.0, 4.0);
        }

        let [hx, _, hw, _] = self.p.handset;
        let at = v3(self.fx(hx + hw / 2.0) + 14.0, p3.0, p3.1) - back * 6.0 + up * 3.0;
        (at, back)
    }
}
