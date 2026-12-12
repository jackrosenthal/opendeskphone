//! The analog telephone adapters' 3D models: the HT502, whose case the HT503
//! shares, and the GXW4008, whose case the GXW4004 shares.
//!
//! Each case is measured from photographs with a rule beside the case,
//! sized to the datasheet's dimensions.  The LEDs are drawn unlit, and the
//! legends and the port labels are printed in Roboto.  No maker's name or
//! mark is modeled.
//!
//! Lengths are millimeters, in the world's frame: x across the front, y
//! toward the back, z up from the desk.

use crate::geom::{self, Mesh, P2, V3, v3};
use crate::legends;
use crate::model::{Model, mat, png, srgb};
use std::fmt::Write;
use std::path::Path;

#[derive(Clone, Copy)]
pub enum Ata {
    Ht502,
    Gxw4008,
}

impl Ata {
    pub const ALL: [Ata; 2] = [Ata::Ht502, Ata::Gxw4008];

    pub fn name(self) -> &'static str {
        match self {
            Ata::Ht502 => "HT502",
            Ata::Gxw4008 => "GXW4008",
        }
    }
}

/// A face's frame: (a, b) across the face as a viewer facing the face sees
/// them (a to the right, b up), and c out of the face, from the face's
/// plane.
#[derive(Clone, Copy)]
enum Face {
    Top(f64),
    Bottom(f64),
    Front(f64),
    Rear(f64),
    Right(f64),
    Left(f64),
    /// A side profile (a along y, b up), drawn out along x by c.
    Across,
}

impl Face {
    fn world(self, p: V3) -> V3 {
        let V3 { x: a, y: b, z: c } = p;
        match self {
            Face::Top(z) => v3(a, b, z + c),
            Face::Bottom(z) => v3(a, -b, z - c),
            Face::Front(y) => v3(a, y - c, b),
            Face::Rear(y) => v3(-a, y + c, b),
            Face::Right(x) => v3(x + c, a, b),
            Face::Left(x) => v3(x - c, -a, b),
            Face::Across => v3(c, a, b),
        }
    }
}

const PX_PER_MM: f64 = 16.0;
const TEXT: &str = r#"font-family="Roboto" text-anchor="middle""#;

/// A line of text centered on (a, b), as SVG in a print's frame.
fn text(o: &mut String, a: f64, b: f64, size: f64, weight: u32, fill: &str, t: &str) {
    let _ = write!(
        o,
        r#"<text x="{a}" y="{}" font-size="{size}" font-weight="{weight}" fill="{fill}" {TEXT}>{t}</text>"#,
        -b + size * 0.355
    );
}

struct Builder<'a> {
    m: Model,
    fonts: &'a Path,
}

impl Builder<'_> {
    fn material(&mut self, name: &str, hex: &str, rough: f64, metal: f64) -> usize {
        self.m.material(mat(name, srgb(hex), rough).metal(metal))
    }

    /// The outline `pts` (the face's a and b) from c0 to c1 out of `face`.
    fn part(&mut self, m: usize, face: Face, pts: &[P2], c: [f64; 2], bevel: f64, segs: usize) {
        let mesh = geom::prism(pts, c[0], c[1], bevel, segs).map(|p| face.world(p));
        self.m.add(m, mesh);
    }

    fn rect(&mut self, m: usize, face: Face, [a, b, w, h, r]: [f64; 5], c: [f64; 2], bevel: f64) {
        let r = r.min(w / 2.0).min(h / 2.0);
        let pts = geom::rrect(
            a - w / 2.0,
            b - h / 2.0,
            w,
            h,
            [r; 4],
            if r < 1.0 { 3 } else { 6 },
        );
        self.part(m, face, &pts, c, bevel, if bevel < 0.5 { 1 } else { 2 });
    }

    fn disc(&mut self, m: usize, face: Face, [a, b, r]: [f64; 3], c: [f64; 2], seg: usize) {
        self.part(m, face, &geom::circle(a, b, r, seg), c, 0.0, 1);
    }

    /// SVG drawn over the box (a0, b0, a1, b1) of `face`, at height c.
    fn print(
        &mut self,
        name: &str,
        face: Face,
        [a0, b0, a1, b1]: [f64; 4],
        c: f64,
        body: &str,
    ) -> Result<(), String> {
        let (w, h) = (a1 - a0, b1 - b0);
        let svg = format!(
            r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="{a0} {} {w} {h}" width="{}" height="{}">{body}</svg>"#,
            -b1,
            (w * PX_PER_MM).round(),
            (h * PX_PER_MM).round()
        );
        let pic = legends::rasterize(&svg, self.fonts)?;
        let t = self.m.image(png(pic.width, pic.height, true, &pic.pixels));
        let mut material = mat(name, [1.0; 3], 0.6);
        material.base_texture = Some(t);
        material.print = true;
        let m = self.m.material(material);
        let mut mesh = Mesh::default();
        let n = v3(0.0, 0.0, 1.0);
        let q = [
            mesh.vertex_uv(v3(a0, b0, c), n, (0.0, 1.0)),
            mesh.vertex_uv(v3(a1, b0, c), n, (1.0, 1.0)),
            mesh.vertex_uv(v3(a1, b1, c), n, (1.0, 0.0)),
            mesh.vertex_uv(v3(a0, b1, c), n, (0.0, 0.0)),
        ];
        mesh.quad(q[0], q[1], q[2], q[3]);
        self.m.add(m, mesh.map(|p| face.world(p)));
        Ok(())
    }

    fn feet(&mut self, m: usize, xs: f64, ys: f64, r: f64, h: f64) {
        for (x, y) in [(-xs, -ys), (xs, -ys), (xs, ys), (-xs, ys)] {
            self.disc(m, Face::Top(0.0), [x, y, r], [0.0, h], 48);
        }
    }

    /// An RJ45 jack centered on (a, b) of a rear face whose surface is at
    /// c: a metal shield, the socket with the latch's notch at the bottom,
    /// and the two link lamps at the top corners.
    fn rj45(&mut self, face: Face, a: f64, b: f64, c: f64) {
        let shield = self.material("jack shield", "#b9bdc1", 0.32, 0.85);
        let socket = self.material("socket", "#08090a", 0.7, 0.0);
        let green = self.material("link lamp", "#3f9b45", 0.3, 0.0);
        let amber = self.material("activity lamp", "#c9a227", 0.3, 0.0);
        self.rect(
            shield,
            face,
            [a, b, 15.6, 13.4, 0.5],
            [c - 1.0, c + 0.6],
            0.2,
        );
        let (w, h, nw, nh) = (11.6, 7.8, 5.6, 2.4);
        let (x0, y0) = (a - w / 2.0, b - h / 2.0 + 0.6);
        let pts = [
            (x0, y0 + nh),
            (a - nw / 2.0, y0 + nh),
            (a - nw / 2.0, y0),
            (a + nw / 2.0, y0),
            (a + nw / 2.0, y0 + nh),
            (x0 + w, y0 + nh),
            (x0 + w, y0 + h),
            (x0, y0 + h),
        ];
        self.part(socket, face, &pts, [c, c + 0.64], 0.0, 1);
        self.rect(
            green,
            face,
            [a - 5.4, b + 5.3, 2.6, 1.6, 0.3],
            [c, c + 0.66],
            0.0,
        );
        self.rect(
            amber,
            face,
            [a + 5.4, b + 5.3, 2.6, 1.6, 0.3],
            [c, c + 0.66],
            0.0,
        );
    }

    /// An RJ11 socket centered on (a, b), with the latch's notch at the
    /// bottom, in a housing face of `m_housing` (none: the socket alone,
    /// for a gang of sockets in one housing).
    fn rj11(&mut self, face: Face, a: f64, b: f64, c: f64, m_housing: Option<usize>) {
        let socket = self.material("socket", "#08090a", 0.7, 0.0);
        if let Some(m) = m_housing {
            self.rect(m, face, [a, b, 12.6, 10.8, 0.6], [c - 1.0, c + 0.5], 0.2);
        }
        let (w, h, nw, nh) = (9.4, 6.6, 3.6, 1.6);
        let (x0, y0) = (a - w / 2.0, b - h / 2.0);
        let pts = [
            (x0, y0 + nh),
            (a - nw / 2.0, y0 + nh),
            (a - nw / 2.0, y0),
            (a + nw / 2.0, y0),
            (a + nw / 2.0, y0 + nh),
            (x0 + w, y0 + nh),
            (x0 + w, y0 + h),
            (x0, y0 + h),
        ];
        self.part(socket, face, &pts, [c, c + 0.54], 0.0, 1);
    }

    /// The power jack: a square housing, a round socket, and the pin.
    fn dc(&mut self, face: Face, a: f64, b: f64, c: f64) {
        let housing = self.material("jack housing", "#141517", 0.5, 0.0);
        let socket = self.material("socket", "#08090a", 0.7, 0.0);
        let pin = self.material("pin", "#c8cbce", 0.25, 0.9);
        self.rect(
            housing,
            face,
            [a, b, 8.8, 10.0, 0.6],
            [c - 1.0, c + 0.6],
            0.2,
        );
        self.disc(socket, face, [a, b, 3.1], [c, c + 0.62], 32);
        self.disc(pin, face, [a, b, 1.0], [c, c + 0.64], 16);
    }

    fn reset(&mut self, face: Face, a: f64, b: f64, c: f64) {
        let socket = self.material("socket", "#08090a", 0.7, 0.0);
        self.disc(socket, face, [a, b, 0.9], [c, c + 0.05], 20);
    }

    /// A 9-pin D connector: the flange, the D-shaped shell with the
    /// sockets' face inside, and a jack screw at each side.
    fn console(&mut self, face: Face, a: f64, b: f64, c: f64) {
        let metal = self.material("jack shield", "#b9bdc1", 0.32, 0.85);
        let insert = self.material("socket", "#08090a", 0.7, 0.0);
        self.rect(
            metal,
            face,
            [a, b, 30.8, 12.5, 1.0],
            [c - 0.5, c + 0.4],
            0.15,
        );
        let d = |half_top: f64, half_bottom: f64, h: f64| {
            vec![
                (a - half_bottom, b - h / 2.0),
                (a + half_bottom, b - h / 2.0),
                (a + half_top, b + h / 2.0),
                (a - half_top, b + h / 2.0),
            ]
        };
        self.part(metal, face, &d(8.4, 6.9, 7.9), [c, c + 2.2], 0.4, 2);
        self.part(insert, face, &d(7.3, 5.8, 6.3), [c, c + 2.24], 0.0, 1);
        for s in [-12.5, 12.5] {
            self.part(
                metal,
                face,
                &geom::circle(a + s, b, 2.4, 6),
                [c, c + 3.0],
                0.2,
                1,
            );
        }
    }

    /// A strip lying on a surface, as a pill `len` long and `wide` across,
    /// centered at `along` (s, the distance along `profile`) and at `x`:
    /// `profile` is the surface's side profile, as (y, z) from the front.
    /// The strip stands `lift` off the surface.
    #[allow(clippy::too_many_arguments)]
    fn drape(
        &mut self,
        m: usize,
        profile: &[P2],
        x: f64,
        along: f64,
        len: f64,
        wide: f64,
        lift: f64,
    ) {
        let mut lengths = vec![0.0];
        for w in profile.windows(2) {
            lengths.push(lengths.last().unwrap() + (w[1].0 - w[0].0).hypot(w[1].1 - w[0].1));
        }
        let at = |s: f64| -> (P2, P2) {
            let i = (1..profile.len() - 1)
                .find(|&i| s < lengths[i])
                .unwrap_or(profile.len() - 1);
            let (p, q) = (profile[i - 1], profile[i]);
            let l = lengths[i] - lengths[i - 1];
            let t = (s - lengths[i - 1]) / l;
            let (dy, dz) = ((q.0 - p.0) / l, (q.1 - p.1) / l);
            ((p.0 + (q.0 - p.0) * t, p.1 + (q.1 - p.1) * t), (-dz, dy))
        };
        let (r, s0, s1) = (wide / 2.0, along - len / 2.0, along + len / 2.0);
        let half = |s: f64| {
            let e = (s - along).abs() - (len / 2.0 - r);
            if e <= 0.0 {
                r
            } else {
                (r * r - e * e).max(0.0).sqrt()
            }
        };
        let mut ss: Vec<f64> = (0..=48).map(|i| s0 + (s1 - s0) * i as f64 / 48.0).collect();
        ss.extend(lengths.iter().copied().filter(|&l| s0 < l && l < s1));
        ss.sort_by(f64::total_cmp);
        let cols = 6;
        let mut mesh = Mesh::default();
        for &s in &ss {
            let ((y, z), (ny, nz)) = at(s);
            let hw = half(s);
            for j in 0..=cols {
                let px = x - hw + 2.0 * hw * j as f64 / cols as f64;
                mesh.vertex(v3(px, y + ny * lift, z + nz * lift), v3(0.0, ny, nz));
            }
        }
        let row = cols as u32 + 1;
        for i in 0..ss.len() as u32 - 1 {
            for j in 0..cols as u32 {
                let (a, b) = (i * row + j, (i + 1) * row + j);
                mesh.quad(a, a + 1, b + 1, b);
            }
        }
        self.m.add(m, mesh);
    }
}

/// The HT502: a silver shell, chamfered all around the top, on
/// a dark base, with the LEDs' light pipes across the chamfer at the front
/// and the ports in a black panel at the back.  115 by 75 mm and 25 mm
/// high.
fn handytone(b: &mut Builder) -> Result<(), String> {
    const W: f64 = 115.0;
    const D: f64 = 75.0;
    const H: f64 = 25.0;
    const FOOT: f64 = 1.6;
    /// The top of the base, where the shell starts.
    const SPLIT: f64 = 8.4;
    const CHAMFER: f64 = 4.5;
    let silver =
        b.m.material(mat("shell", srgb("#a9adb2"), 0.3).metal(0.6).coat(0.3));
    let base = b.material("base", "#2c3342", 0.55, 0.0);
    let panel = b.material("rear panel", "#17191d", 0.45, 0.0);
    let rubber = b.material("feet", "#1b1b1c", 0.9, 0.0);
    let slot = b.material("slot", "#060607", 0.9, 0.0);
    let pipe = b.material("light pipe slot", "#0d0e10", 0.5, 0.0);
    let lens =
        b.m.material(mat("light pipe", srgb("#d6dadd"), 0.2).coat(0.6));

    let outline = |inset: f64| {
        geom::rrect(
            -W / 2.0 + inset,
            -D / 2.0 + inset,
            W - 2.0 * inset,
            D - 2.0 * inset,
            [10.0 - inset, 10.0 - inset, 7.0 - inset, 7.0 - inset],
            12,
        )
    };
    b.feet(rubber, W / 2.0 - 12.0, D / 2.0 - 10.0, 4.5, FOOT + 0.3);
    let mesh = geom::prism2(&outline(0.5), FOOT, SPLIT + 0.2, [2.5, 0.0], 3);
    b.m.add(base, mesh);
    let mesh = geom::prism2(&outline(0.0), SPLIT, H, [0.6, CHAMFER], 2);
    b.m.add(silver, mesh);
    // A long vent along each side, in the shell and in the base.
    for face in [Face::Right(W / 2.0), Face::Left(-W / 2.0)] {
        b.rect(slot, face, [0.0, 12.0, 48.0, 1.0, 0.5], [-0.4, 0.04], 0.0);
    }
    for face in [Face::Right(W / 2.0 - 0.5), Face::Left(-W / 2.0 + 0.5)] {
        b.rect(slot, face, [0.0, 5.2, 48.0, 0.9, 0.45], [-0.4, 0.04], 0.0);
    }

    // The light pipes: across the front chamfer and onto the top, as the
    // prism's two-segment chamfer lies.
    let k = CHAMFER * (1.0 - std::f64::consts::FRAC_1_SQRT_2);
    let profile = [
        (-D / 2.0, H - CHAMFER),
        (-D / 2.0 + k, H - k),
        (-D / 2.0 + CHAMFER, H),
        (-D / 2.0 + 30.0, H),
    ];
    let leds: [f64; 5] = [-16.8, -8.4, 0.0, 8.4, 16.8];
    for &x in &leds {
        b.drape(pipe, &profile, x, 8.8, 7.6, 2.0, 0.06);
        b.drape(lens, &profile, x, 8.8, 6.6, 0.85, 0.12);
    }
    let names = ["POWER", "WAN", "LAN", "PHONE1", "PHONE2"];
    let mut o = String::new();
    for (&x, name) in leds.iter().zip(names) {
        text(&mut o, x, 14.4, 1.75, 700, "#1d1e20", name);
    }
    b.print(
        "front print",
        Face::Front(-D / 2.0),
        [-24.0, 12.5, 24.0, 16.5],
        0.03,
        &o,
    )?;

    // The back: a black panel over most of the face, the ports in a row,
    // and their labels above them.
    let rear = Face::Rear(D / 2.0);
    let c = 0.35;
    b.rect(panel, rear, [0.0, 11.8, 102.0, 18.4, 2.0], [-1.5, c], 0.2);
    let jack = b.material("jack housing (dark)", "#34373b", 0.5, 0.0);
    let zc = 10.4;
    b.rj45(rear, -37.3, zc, c);
    b.rj45(rear, -20.2, zc, c);
    b.reset(rear, -5.9, zc, c);
    b.dc(rear, 8.7, zc, c);
    b.rj11(rear, 23.8, zc, c, Some(jack));
    b.rj11(rear, 40.6, zc, c, Some(jack));
    let labels = [
        ("LAN", -37.3),
        ("WAN", -20.2),
        ("RESET", -5.9),
        ("DC 12V", 8.7),
        ("PHONE1", 23.8),
        ("PHONE2", 40.6),
    ];
    let mut o = String::new();
    for (t, a) in labels {
        text(&mut o, a, 18.9, 1.9, 700, "#e4e6e8", t);
    }
    b.print("rear print", rear, [-50.0, 17.2, 50.0, 20.6], c + 0.02, &o)?;
    Ok(())
}

/// The GXW4008: a black case with a silver bezel across the
/// front that wraps over the top, a smoked window over the LEDs, vents
/// along the sides, and the ports in a silver plate at the back.  230 by
/// 135 mm and 35 mm high.
fn gateway(b: &mut Builder) -> Result<(), String> {
    const W: f64 = 230.0;
    const D: f64 = 135.0;
    const H: f64 = 35.0;
    const FOOT: f64 = 2.0;
    /// Where the black case meets the bezel at the sides.
    const SEAM: f64 = -55.0;
    let black =
        b.m.material(mat("case", srgb("#0d0e0f"), 0.5).specular(0.35));
    let vent = b.material("vent", "#030304", 0.35, 0.0);
    let silver =
        b.m.material(mat("bezel", srgb("#c6c9cd"), 0.28).metal(0.55).coat(0.3));
    let glass = b.m.material(mat("window", srgb("#0c0e11"), 0.06).coat(1.0));
    let lamp = b.material("lamp", "#4c5450", 0.3, 0.0);
    let plate =
        b.m.material(mat("port plate", srgb("#c3c6ca"), 0.38).metal(0.35));
    let rubber = b.material("feet", "#1b1b1c", 0.9, 0.0);
    let slot = b.material("slot", "#050506", 0.9, 0.0);
    let gang = b.material("jack housing (light)", "#dcd9d2", 0.5, 0.0);

    b.feet(rubber, W / 2.0 - 12.0, D / 2.0 - 12.0, 5.0, FOOT + 0.3);
    let case = geom::rrect(-W / 2.0, SEAM, W, D / 2.0 - SEAM, [0.5, 0.5, 4.0, 4.0], 8);
    let mesh = geom::prism2(&case, FOOT, H, [2.5, 5.0], 4);
    b.m.add(black, mesh);
    // The bezel: a side profile with a large round over the top front,
    // drawn out across the case with rounded ends; the bezel's back lies
    // inside the case.
    let profile = geom::rrect(
        -D / 2.0,
        FOOT + 0.2,
        27.5,
        H - 0.2 - FOOT - 0.2,
        [3.0, 0.0, 0.0, 10.0],
        12,
    );
    b.part(
        silver,
        Face::Across,
        &profile,
        [-W / 2.0 + 0.2, W / 2.0 - 0.2],
        6.0,
        5,
    );

    // The vents: a tall row and a short row along each side, either side
    // of the case's parting line, and five slits along the top's back.
    for face in [Face::Right(W / 2.0), Face::Left(-W / 2.0)] {
        let sign = if matches!(face, Face::Right(_)) {
            1.0
        } else {
            -1.0
        };
        for i in 0..26 {
            let y = -49.0 + 4.2 * i as f64;
            b.rect(
                vent,
                face,
                [sign * y, 22.0, 1.8, 11.0, 0.9],
                [-0.4, 0.35],
                0.3,
            );
            b.rect(
                vent,
                face,
                [sign * y, 8.8, 1.8, 5.5, 0.9],
                [-0.4, 0.35],
                0.3,
            );
        }
        b.rect(
            slot,
            face,
            [sign * 6.0, 14.2, 120.0, 0.35, 0.0],
            [-0.4, 0.03],
            0.0,
        );
    }
    for x in [-80.0, -40.0, 0.0, 40.0, 80.0] {
        b.rect(
            vent,
            Face::Top(H),
            [x, 53.5, 7.0, 1.2, 0.6],
            [-0.2, 0.25],
            0.2,
        );
    }

    // The front: the window, the LEDs behind the window, and the legends.
    let front = Face::Front(-D / 2.0);
    b.rect(
        glass,
        front,
        [0.0, 15.75, 202.0, 16.5, 1.5],
        [-1.0, 0.3],
        0.3,
    );
    let mut leds: Vec<(f64, String)> = [
        ("POWER", -85.0),
        ("READY", -65.5),
        ("CONSOLE", -45.0),
        ("WAN", -25.5),
        ("LAN", -10.6),
    ]
    .map(|(t, x)| (x, t.to_string()))
    .into();
    leds.extend((0..8).map(|i| (14.5 + 9.8 * i as f64, (i + 1).to_string())));
    let mut o = String::new();
    for (x, t) in &leds {
        b.disc(lamp, front, [*x, 16.4, 0.95], [0.25, 0.36], 24);
        text(&mut o, *x, 11.8, 2.9, 400, "#d6d9dc", t);
    }
    b.print("front print", front, [-100.0, 9.5, 100.0, 14.0], 0.33, &o)?;

    // The back: the ports in a silver plate, labeled above.
    let rear = Face::Rear(D / 2.0);
    let c = 0.3;
    b.rect(plate, rear, [0.0, 16.5, 218.0, 23.0, 1.5], [-1.0, c], 0.2);
    let zc = 14.2;
    b.rj45(rear, -96.4, zc + 0.6, c);
    b.rj45(rear, -78.6, zc + 0.6, c);
    b.reset(rear, -67.7, zc, c);
    b.dc(rear, -58.9, zc, c);
    b.console(rear, -35.6, zc, c);
    let pitch = 12.4;
    let first = -11.6;
    // The sockets in gangs: the LINE port and FXS1 to FXS4 in one, FXS5
    // to FXS8 in the other.
    for (a0, n) in [(first, 5), (first + 5.0 * pitch + 0.4, 4)] {
        let width = n as f64 * pitch;
        let mid = a0 - pitch / 2.0 + width / 2.0;
        b.rect(
            gang,
            rear,
            [mid, zc, width - 0.4, 11.2, 0.5],
            [c - 1.0, c + 0.5],
            0.2,
        );
        for i in 0..n {
            b.rj11(rear, a0 + pitch * i as f64, zc, c, None);
        }
    }
    let mut o = String::new();
    let label = 24.4;
    for (t, a) in [
        ("LAN", -96.4),
        ("WAN", -78.6),
        ("DC 12V", -58.9),
        ("CONSOLE", -35.6),
    ] {
        text(&mut o, a, label, 2.4, 400, "#1d1e20", t);
    }
    let _ = write!(
        o,
        r##"<rect x="{}" y="{}" width="8.6" height="3.0" rx="0.6" fill="#3ba557"/>"##,
        first - 4.3,
        -label - 1.5
    );
    text(&mut o, first, label, 2.4, 400, "#1d1e20", "LINE");
    for i in 0..8 {
        let a = first + pitch * (i + 1) as f64 + if i >= 4 { 0.4 } else { 0.0 };
        text(
            &mut o,
            a,
            label,
            2.4,
            400,
            "#1d1e20",
            &format!("FXS{}", i + 1),
        );
    }
    b.print(
        "rear print",
        rear,
        [-108.0, 22.4, 108.0, 26.4],
        c + 0.02,
        &o,
    )?;

    // Underneath: the two keyhole slots that hang the gateway on a wall.
    let under = Face::Bottom(FOOT);
    for x in [-64.0, 64.0] {
        b.rect(black, under, [x, 0.0, 14.0, 36.0, 4.0], [-0.5, 0.6], 0.4);
        b.disc(slot, under, [x, -8.0, 4.0], [0.6, 0.62], 32);
        b.rect(slot, under, [x, 1.0, 4.4, 18.0, 2.2], [0.6, 0.62], 0.0);
    }
    Ok(())
}

pub fn build(ata: Ata, fonts: &Path) -> Result<Model, String> {
    let mut b = Builder {
        m: Model::new(0.0),
        fonts,
    };
    match ata {
        Ata::Ht502 => handytone(&mut b)?,
        Ata::Gxw4008 => gateway(&mut b)?,
    }
    Ok(b.m)
}
