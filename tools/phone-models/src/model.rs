//! A model: materials, pictures, and meshes in the world's frame
//! (millimeters, x across the model's front, y toward the back, z up).

use crate::geom::Mesh;

/// A material, as glTF's metallic-roughness model has one; colors are
/// linear.
#[derive(Clone)]
pub struct Material {
    pub name: String,
    pub color: [f64; 3],
    pub alpha: f64,
    pub rough: f64,
    pub metal: f64,
    pub coat: f64,
    /// The strength of the reflection at normal incidence, as a share of
    /// glTF's default.
    pub specular: f64,
    pub emissive: [f64; 3],
    pub emissive_strength: f64,
    pub base_texture: Option<usize>,
    pub emissive_texture: Option<usize>,
    /// A print: blended over what lies under the print, and casting no
    /// shadow.
    pub print: bool,
}

pub fn mat(name: &str, color: [f64; 3], rough: f64) -> Material {
    Material {
        name: name.into(),
        color,
        alpha: 1.0,
        rough,
        metal: 0.0,
        coat: 0.0,
        specular: 1.0,
        emissive: [0.0; 3],
        emissive_strength: 1.0,
        base_texture: None,
        emissive_texture: None,
        print: false,
    }
}

impl Material {
    pub fn metal(mut self, m: f64) -> Material {
        self.metal = m;
        self
    }

    pub fn coat(mut self, c: f64) -> Material {
        self.coat = c;
        self
    }

    pub fn specular(mut self, s: f64) -> Material {
        self.specular = s;
        self
    }

    pub fn emit(mut self, color: [f64; 3], strength: f64) -> Material {
        self.emissive = color;
        self.emissive_strength = strength;
        self
    }
}

/// A color written as #rrggbb, in linear values.
pub fn srgb(h: &str) -> [f64; 3] {
    let c = |i: usize| u8::from_str_radix(&h[i..i + 2], 16).unwrap() as f64 / 255.0;
    [c(1), c(3), c(5)].map(|v| {
        if v <= 0.04045 {
            v / 12.92
        } else {
            ((v + 0.055) / 1.055).powf(2.4)
        }
    })
}

/// A linear color as sRGB bytes.
pub fn srgb_bytes(c: [f64; 3]) -> [u8; 3] {
    c.map(|v| {
        let s = if v <= 0.0031308 {
            v * 12.92
        } else {
            1.055 * v.powf(1.0 / 2.4) - 0.055
        };
        (s.clamp(0.0, 1.0) * 255.0).round() as u8
    })
}

pub struct Model {
    pub materials: Vec<Material>,
    pub images: Vec<Vec<u8>>,
    /// Parts by material, in the world's frame.
    pub parts: Vec<(usize, Mesh)>,
    /// The desk's height in the world.
    pub desk_z: f64,
}

impl Model {
    pub fn new(desk_z: f64) -> Model {
        Model {
            materials: Vec::new(),
            images: Vec::new(),
            parts: Vec::new(),
            desk_z,
        }
    }

    /// The material's index, adding the material unless one of the same
    /// name is already there.
    pub fn material(&mut self, m: Material) -> usize {
        if let Some(i) = self.materials.iter().position(|o| o.name == m.name) {
            return i;
        }
        self.materials.push(m);
        self.materials.len() - 1
    }

    pub fn image(&mut self, png: Vec<u8>) -> usize {
        self.images.push(png);
        self.images.len() - 1
    }

    pub fn add(&mut self, m: usize, mesh: Mesh) {
        self.parts.push((m, mesh));
    }
}

/// Pixels, row by row, as a PNG file.
pub fn png(width: u32, height: u32, rgba: bool, pixels: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut enc = png::Encoder::new(&mut out, width, height);
    enc.set_color(if rgba {
        png::ColorType::Rgba
    } else {
        png::ColorType::Rgb
    });
    enc.set_depth(png::BitDepth::Eight);
    enc.set_compression(png::Compression::High);
    enc.write_header()
        .unwrap()
        .write_image_data(pixels)
        .unwrap();
    out
}
