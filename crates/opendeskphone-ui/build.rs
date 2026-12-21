//! Build-time asset pipeline: rasterizes the TrueType fonts in
//! `assets/fonts` into glyph atlases (color skin), converts the bitmap
//! fonts in `assets/fonts/bitmap` into one-bit glyph tables (gray skins),
//! rasterizes the SVG artwork in `assets/icons` and `assets/art` into
//! per-skin bitmaps, and converts the one-bit pictures in
//! `assets/icons/mono` for the mono skin and some of the gray skins'
//! icons, so the phone renders with integer blits only.
//! (Floating point is used here, on the build host.)
//!
//! Output: `$OUT_DIR/assets_gen.rs` plus one blob per table.
//!
//! The touch skin's tables (`FONTS_TOUCH`, `ICONS_TOUCH`, and
//! `ICON_DATA_TOUCH`) are made only with the feature `touch`: a build
//! without it has nothing of that skin.  Its icon data begins with
//! [`TOUCH_MARK`], by which a program that has the skin is told from one
//! that has not.

use opendeskphone_svg::resvg::usvg;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::{env, fs};

/// The last, `SMALL_GRAY_VVX`, is a set of fonts only: the small gray
/// skin's at 208x104, which takes the small gray skin's icons.
const SKINS: [&str; 7] = [
    "SMALL_GRAY",
    "LARGE_GRAY",
    "COLOR",
    "TOUCH",
    "SMALL_COLOR",
    "MONO",
    "SMALL_GRAY_VVX",
];
/// The skins' names in asset file names (`splash.small-gray.svg`), for the
/// skins with icons of their own.  The mono skin has pictures of its own
/// ([`MONO_DIRS`]).
const SKIN_FILE_TAGS: [&str; 5] = ["small-gray", "large-gray", "color", "touch", "small-color"];

/// The mono skin's pictures, by directory of `assets/icons/mono`, with the
/// prefix of their names: one-bit PNG files drawn for its pixels, black
/// where the picture is.  `status` has the icons, at most 7 pixels tall
/// for its 9-pixel rows; `tab` has taller ones by the same names for the
/// line-key tabs and the call cards (`Theme::icon_fit`); `app` has the app
/// icons, at most 9 by 7 for the rows of the Applications menu; `art` has
/// the boot screen's mark.  Every name of the small gray skin's icons must
/// be among them.  `large-gray` has pictures for [`GRAY_PICTURES`] only.
const MONO_DIRS: [(&str, &str); 4] = [("status", ""), ("tab", ""), ("app", "app-"), ("art", "")];

/// Icons of the gray skins drawn from pictures of `assets/icons/mono`, in
/// place of the SVG file's soft edges, centered in the SVG file's size:
/// (skin, icon, picture).  Each picture is about as large as the SVG
/// file's drawing at that size.
const GRAY_PICTURES: [(&str, &str, &str); 16] = [
    ("SMALL_GRAY", "contacts", "tab/contacts"),
    ("SMALL_GRAY", "handset", "tab/phone"),
    ("SMALL_GRAY", "hold", "tab/hold"),
    ("SMALL_GRAY", "phone", "tab/phone"),
    ("SMALL_GRAY", "registered", "status/registered"),
    ("SMALL_GRAY", "ring", "tab/ring"),
    ("SMALL_GRAY", "unregistered", "status/unregistered"),
    ("SMALL_GRAY", "warning", "tab/warning"),
    ("LARGE_GRAY", "contacts", "large-gray/contacts"),
    ("LARGE_GRAY", "handset", "tab/phone"),
    ("LARGE_GRAY", "hold", "large-gray/hold"),
    ("LARGE_GRAY", "phone", "tab/phone"),
    ("LARGE_GRAY", "registered", "status/registered"),
    ("LARGE_GRAY", "ring", "large-gray/ring"),
    ("LARGE_GRAY", "unregistered", "tab/unregistered"),
    ("LARGE_GRAY", "warning", "large-gray/warning"),
];

/// (font file, pixel size, digits only) per skin, in role order: Normal,
/// Bold, Small, Title, Large, then the two idle-screen roles: Clock (the
/// big time; digits and the colon only), Sub (meridiem and date), Number
/// (the number line of a call card), Meridiem (AM/PM beside the clock),
/// and Softkey (softkey labels).
///
/// Color sizes follow the stock screenshots: 14 px body text (cap height
/// 10), a 16 px title, and a clock whose digits are 64 px tall.
///
/// The gray skins (the first two rows) take bitmap fonts, drawn pixel for
/// pixel in solid levels: on a 240x120 four-level panel, scaled outline
/// text is blurry.  A file name ending in `.bdf` is a bitmap font in
/// `assets/fonts/bitmap` (the pixel size here is then only a note: a
/// bitmap font has one size).  The faces are the X11 Adobe Helvetica
/// bitmaps: proportional, with digits of one width; body text has a cap
/// height of 8 pixels on the small panels (stock's 10 px text: 7) and 9
/// on the D70.  The clock is the largest size there is (digits 25 pixels
/// tall).
///
/// The small color skin (VVX 400 and 410: 320x240, about 114 pixels to the
/// inch, against the color skin's 128) has the color skin's faces a pixel
/// or two smaller, and a clock that fits between its two columns of
/// line-key tabs.
///
/// The mono skin (132x64, one bit a pixel) sets text in the smallest face,
/// bold roles included, with a clock and large text that fit its height.
/// Its titles and softkey labels are in the X11 "misc-fixed" 4x6 font,
/// whose capitals are 5 pixels tall, so that its title bar and softkey bar
/// are 8 pixels tall.
///
/// The small gray skin at 208x104 (the VVX 300 series) sets body text and
/// softkey labels in the 8 pixel face, as stock does, with the small gray
/// skin's bold and title faces, and a clock that fits between its two
/// columns of line-key tabs.
const FONTS: [[(&str, f32, bool); 10]; 7] = [
    [
        ("helvR10-75dpi.bdf", 10.0, false),
        ("helvB10-75dpi.bdf", 10.0, false),
        ("helvR08-75dpi.bdf", 8.0, false),
        ("helvB10-75dpi.bdf", 10.0, false),
        ("helvB18-75dpi.bdf", 18.0, false),
        ("helvB24-100dpi.bdf", 34.0, true),
        ("helvR10-75dpi.bdf", 10.0, false),
        ("helvR10-75dpi.bdf", 10.0, false),
        ("helvR10-75dpi.bdf", 10.0, false),
        ("helvR10-75dpi.bdf", 10.0, false),
    ],
    [
        ("helvR12-75dpi.bdf", 12.0, false),
        ("helvB12-75dpi.bdf", 12.0, false),
        ("helvR10-75dpi.bdf", 10.0, false),
        ("helvB12-75dpi.bdf", 12.0, false),
        ("helvB24-75dpi.bdf", 24.0, false),
        ("helvB24-100dpi.bdf", 34.0, true),
        ("helvR12-75dpi.bdf", 12.0, false),
        ("helvR12-75dpi.bdf", 12.0, false),
        ("helvR12-75dpi.bdf", 12.0, false),
        ("helvR12-75dpi.bdf", 12.0, false),
    ],
    [
        ("Roboto-Regular.ttf", 14.0, false),
        ("Roboto-Medium.ttf", 15.0, false),
        ("Roboto-Regular.ttf", 12.0, false),
        ("Roboto-Bold.ttf", 16.0, false),
        ("Roboto-Regular.ttf", 30.0, false),
        ("Roboto-Thin.ttf", 89.0, true),
        ("Roboto-Light.ttf", 22.0, false),
        ("Roboto-Regular.ttf", 17.0, false),
        ("Roboto-Regular.ttf", 22.0, false),
        ("Roboto-Regular.ttf", 14.0, false),
    ],
    // The touch skin (D80, about 216 pixels to the inch), read at arm's
    // length: four sizes of text and no more.  Rows and buttons are 30
    // pixels (Normal, and Bold for a button's label), titles 40, what is
    // read first on a screen (a number being dialed, a level) 64, and
    // nothing is smaller than 24 (Small: a second line, a hint).  The
    // clock is as large as a glyph table holds (`GlyphRec` and `FontData`
    // keep a font's ascent in eight bits).
    [
        ("Roboto-Regular.ttf", 30.0, false),
        ("Roboto-Medium.ttf", 30.0, false),
        ("Roboto-Regular.ttf", 24.0, false),
        ("Roboto-Bold.ttf", 40.0, false),
        ("Roboto-Regular.ttf", 64.0, false),
        ("Roboto-Thin.ttf", 130.0, true),
        ("Roboto-Light.ttf", 44.0, false),
        ("Roboto-Regular.ttf", 34.0, false),
        ("Roboto-Regular.ttf", 44.0, false),
        ("Roboto-Regular.ttf", 30.0, false),
    ],
    [
        ("Roboto-Regular.ttf", 13.0, false),
        ("Roboto-Medium.ttf", 13.0, false),
        ("Roboto-Regular.ttf", 11.0, false),
        ("Roboto-Bold.ttf", 14.0, false),
        ("Roboto-Regular.ttf", 24.0, false),
        ("Roboto-Light.ttf", 48.0, true),
        ("Roboto-Light.ttf", 16.0, false),
        ("Roboto-Regular.ttf", 14.0, false),
        ("Roboto-Regular.ttf", 16.0, false),
        ("Roboto-Regular.ttf", 12.0, false),
    ],
    [
        ("helvR08-75dpi.bdf", 8.0, false),
        ("helvR08-75dpi.bdf", 8.0, false),
        ("helvR08-75dpi.bdf", 8.0, false),
        ("4x6.bdf", 6.0, false),
        ("helvB12-75dpi.bdf", 12.0, false),
        ("helvB18-75dpi.bdf", 18.0, true),
        ("helvR08-75dpi.bdf", 8.0, false),
        ("helvR08-75dpi.bdf", 8.0, false),
        ("helvR08-75dpi.bdf", 8.0, false),
        ("4x6.bdf", 6.0, false),
    ],
    [
        ("helvR08-75dpi.bdf", 8.0, false),
        ("helvB10-75dpi.bdf", 10.0, false),
        ("helvR08-75dpi.bdf", 8.0, false),
        ("helvB10-75dpi.bdf", 10.0, false),
        ("helvB12-75dpi.bdf", 12.0, false),
        ("helvB18-75dpi.bdf", 18.0, true),
        ("helvR08-75dpi.bdf", 8.0, false),
        ("helvR10-75dpi.bdf", 10.0, false),
        ("helvR08-75dpi.bdf", 8.0, false),
        ("helvR08-75dpi.bdf", 8.0, false),
    ],
];

/// The fallback of each bitmap face: a fixed-width X11 "misc" font of
/// about the same height with far more characters (Greek, Cyrillic,
/// Hebrew, Armenian, Georgian, symbols, ...), used for one character at a
/// time when the face lacks it.  A character neither has is drawn as the
/// fallback's replacement character (U+FFFD).  None of these fonts has
/// Chinese, Japanese, or Korean.  The 4x6 font is a "misc" font itself,
/// and has no fallback.
const BITMAP_FALLBACKS: [(&str, &str); 8] = [
    ("helvR08-75dpi.bdf", "6x10.bdf"),
    ("helvR10-75dpi.bdf", "6x10.bdf"),
    ("helvB10-75dpi.bdf", "6x10.bdf"),
    ("helvR12-75dpi.bdf", "6x13.bdf"),
    ("helvB12-75dpi.bdf", "6x13.bdf"),
    ("helvB18-75dpi.bdf", "6x13.bdf"),
    ("helvB24-75dpi.bdf", "6x13.bdf"),
    ("helvB24-100dpi.bdf", "6x13.bdf"),
];

/// Asset classes: directory, pixel height per skin, and whether the color
/// skins keep color (else an alpha mask tinted at draw time).
/// The last flag inverts luminance on the gray skins (artwork drawn for a
/// dark background, shown on the light gray screens).
///
/// A file named `<name>.<skin>.svg` (`small-gray`, `large-gray`, `color`,
/// `touch`, or `small-color`) replaces `<name>.svg` on that skin.  It is drawn for that
/// skin's pixels: it is rendered at its own size, and never inverted.
///
/// `GLYPH_HEIGHTS` of `opendeskphone-svg` copies the first row's first
/// four, and a test of `icons` checks that the two agree.  An app's glyph
/// on the small color skin is scaled down from the color skin's.
const CLASSES: [(&str, [u32; 5], bool, bool); 3] = [
    ("icons/status", [13, 15, 22, 44, 18], false, false),
    ("icons/app", [24, 28, 48, 96, 36], true, false),
    ("art", [44, 60, 104, 150, 64], true, true),
];

const FMT_MASK4: u8 = 0;
const FMT_GRAY2: u8 = 1;
const FMT_RGBA_RLE: u8 = 2;

/// The first bytes of the touch skin's icon data, before the first icon
/// (no record points at them).  A program has these bytes exactly when it
/// has the touch skin; the Nix build looks for them in the firmware binary
/// (`touchSkinMark` in nix/workspace.nix, which must say the same), so
/// that the binary of the D40 thru D70 cannot come to carry the skin
/// unnoticed.
const TOUCH_MARK: &[u8] = b"opendeskphone-ui touch skin icons";

fn charset() -> Vec<char> {
    let mut v: Vec<char> = (32u32..127)
        .chain(160..256)
        .filter_map(char::from_u32)
        .collect();
    v.extend([
        '\u{2013}', '\u{2014}', '\u{2018}', '\u{2019}', '\u{201c}', '\u{201d}', '\u{2022}',
        '\u{2026}',
    ]);
    v.sort();
    v
}

struct Nibbles(Vec<u8>, bool);
impl Nibbles {
    fn new() -> Self {
        Nibbles(Vec::new(), false)
    }
    fn push(&mut self, n: u8) {
        if self.1 {
            *self.0.last_mut().unwrap() |= n & 15;
        } else {
            self.0.push((n & 15) << 4);
        }
        self.1 = !self.1;
    }
    /// Byte-aligns and returns the bytes.
    fn finish(self) -> Vec<u8> {
        self.0
    }
}

fn gen_font(
    out: &mut String,
    blobs: &Path,
    assets: &Path,
    name: &str,
    file: &str,
    px: f32,
    digits: bool,
) {
    let data = fs::read(assets.join("fonts").join(file)).expect("font file");
    let font = fontdue::Font::from_bytes(
        data,
        fontdue::FontSettings {
            scale: px,
            ..Default::default()
        },
    )
    .expect("font parse");
    let lm = font.horizontal_line_metrics(px).expect("line metrics");
    let ascent = lm.ascent.round() as i32;
    let descent = (-lm.descent).round() as i32;
    let mut blob: Vec<u8> = Vec::new();
    let mut recs = String::new();
    for ch in charset() {
        if digits && !(ch.is_ascii_digit() || matches!(ch, ':' | ' ' | '-')) {
            continue;
        }
        if font.lookup_glyph_index(ch) == 0 && ch != ' ' {
            continue;
        }
        let (m, cov) = font.rasterize(ch, px);
        let off = blob.len();
        let mut nib = Nibbles::new();
        for &c in &cov {
            nib.push(((c as u32 * 15 + 127) / 255) as u8);
        }
        blob.extend(nib.finish());
        let top = m.ymin + m.height as i32; // above baseline
        let adv = m.advance_width.round() as i32;
        writeln!(
            recs,
            "    GlyphRec {{ ch: {}, adv: {}, xoff: {}, top: {}, w: {}, h: {}, off: {} }},",
            ch as u32, adv, m.xmin, top, m.width, m.height, off
        )
        .unwrap();
    }
    let blob_path = blobs.join(format!("{name}.bin"));
    fs::write(&blob_path, &blob).unwrap();
    writeln!(
        out,
        "pub static {name}: FontData = FontData {{ px: {}, ascent: {ascent}, descent: {descent}, bits: 4, fallback: None, glyphs: &[\n{recs}], data: include_bytes!({:?}) }};",
        px as u32,
        blob_path
    )
    .unwrap();
}

/// Converts a BDF bitmap font into a one-bit glyph table: each glyph's
/// rows as in the file, most significant bit first, each row padded to a
/// byte.  (BDF is a line-oriented text format; the few keywords read here
/// are all a font needs.)
fn gen_bitmap_font(
    out: &mut String,
    blobs: &Path,
    assets: &Path,
    name: &str,
    file: &str,
    digits: bool,
    fallback: Option<&str>,
) {
    let path = assets.join("fonts/bitmap").join(file);
    let text = fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    let num = |w: Option<&str>| -> i32 {
        w.and_then(|w| w.parse().ok())
            .unwrap_or_else(|| panic!("{}: bad number", path.display()))
    };
    let (mut px, mut ascent, mut descent) = (0, 0, 0);
    let mut blob: Vec<u8> = Vec::new();
    // (code point, record line)
    let mut recs: Vec<(u32, String)> = Vec::new();
    let (mut ch, mut adv, mut bbx) = (-1, 0, [0i32; 4]);
    let mut lines = text.lines();
    while let Some(line) = lines.next() {
        let mut words = line.split_ascii_whitespace();
        match words.next() {
            Some("PIXEL_SIZE") => px = num(words.next()),
            Some("FONT_ASCENT") => ascent = num(words.next()),
            Some("FONT_DESCENT") => descent = num(words.next()),
            Some("ENCODING") => ch = num(words.next()),
            Some("DWIDTH") => adv = num(words.next()),
            Some("BBX") => {
                bbx = [
                    num(words.next()),
                    num(words.next()),
                    num(words.next()),
                    num(words.next()),
                ]
            }
            Some("BITMAP") => {
                let [w, h, xoff, yoff] = bbx;
                let row_bytes = (w as usize).div_ceil(8);
                let off = blob.len();
                for _ in 0..h {
                    let row = lines
                        .next()
                        .unwrap_or_else(|| panic!("{}: short bitmap", path.display()))
                        .trim();
                    for i in 0..row_bytes {
                        let byte = row
                            .get(i * 2..i * 2 + 2)
                            .and_then(|b| u8::from_str_radix(b, 16).ok());
                        blob.push(byte.unwrap_or_else(|| {
                            panic!("{}: bad bitmap row {row:?}", path.display())
                        }));
                    }
                }
                // (The glyph tables hold code points of the Basic
                // Multilingual Plane, which is all these fonts have.)
                let keep = match u16::try_from(ch)
                    .ok()
                    .and_then(|c| char::from_u32(c as u32))
                {
                    // (Code point 0 is some fonts' own "missing" box.)
                    Some(c) if digits => c.is_ascii_digit() || matches!(c, ':' | ' ' | '-'),
                    Some(c) => c >= ' ',
                    None => false,
                };
                if keep {
                    recs.push((
                        ch as u32,
                        format!("    GlyphRec {{ ch: {ch}, adv: {adv}, xoff: {xoff}, top: {}, w: {w}, h: {h}, off: {off} }},\n", yoff + h),
                    ));
                } else {
                    blob.truncate(off);
                }
            }
            _ => {}
        }
    }
    assert!(
        px > 0 && !recs.is_empty(),
        "{}: not a BDF font",
        path.display()
    );
    recs.sort();
    let recs: String = recs.into_iter().map(|(_, r)| r).collect();
    let blob_path = blobs.join(format!("{name}.bin"));
    fs::write(&blob_path, &blob).unwrap();
    let fallback = fallback.map_or("None".to_string(), |f| format!("Some(&{f})"));
    writeln!(
        out,
        "pub static {name}: FontData = FontData {{ px: {px}, ascent: {ascent}, descent: {descent}, bits: 1, fallback: {fallback}, glyphs: &[\n{recs}], data: include_bytes!({blob_path:?}) }};",
    )
    .unwrap();
}

fn render_svg(
    path: &Path,
    height: Option<u32>,
    resolvers: &usvg::Resolvers,
) -> (u32, u32, Vec<u8>) {
    let data = fs::read(path).unwrap();
    let tree = usvg::Tree::from_data(&data, &usvg::Options::default(), resolvers)
        .unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    opendeskphone_svg::render(&tree, height)
}

/// `on_white` (gray artwork): partly covered pixels are blended with the
/// white background the artwork is shown on before the four levels are
/// chosen, so edges are anti-aliased through the two middle grays; only
/// untouched pixels stay transparent.  Without it (app icons, which also
/// sit on selected, black rows) a pixel is either opaque or transparent.
fn encode(rgba: &[u8], fmt: u8, invert: bool, on_white: bool) -> Vec<u8> {
    match fmt {
        FMT_MASK4 => opendeskphone_svg::mask4(rgba),
        FMT_GRAY2 => {
            let mut n = Nibbles::new();
            for p in rgba.as_chunks::<4>().0 {
                let a = p[3] as u32;
                if (on_white && a == 0) || (!on_white && a < 128) {
                    n.push(15);
                } else {
                    let lum = (p[0] as u32 * 77 + p[1] as u32 * 150 + p[2] as u32 * 29) >> 8;
                    let lum = if invert { 255 - lum } else { lum };
                    let lum = if on_white {
                        (lum * a + 255 * (255 - a) + 127) / 255
                    } else {
                        lum
                    };
                    n.push(((lum * 3 + 127) / 255) as u8);
                }
            }
            n.finish()
        }
        _ => {
            let mut out = Vec::new();
            let mut it = rgba.as_chunks::<4>().0.iter().peekable();
            while let Some(p) = it.next() {
                let mut run = 1u8;
                while run < 255
                    && it
                        .peek()
                        .is_some_and(|q| *q == p || (p[3] == 0 && q[3] == 0))
                {
                    it.next();
                    run += 1;
                }
                out.push(run);
                out.extend_from_slice(if p[3] == 0 { &[0, 0, 0, 0] } else { p });
            }
            out
        }
    }
}

/// Reads a black and white PNG file: (width, height, pixels row by row),
/// black opaque pixels true, white or transparent ones false.  A pixel of
/// any other color is a mistake in the file.
fn read_mono_png(path: &Path) -> (u32, u32, Vec<bool>) {
    let file = fs::File::open(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    let mut decoder = png::Decoder::new(std::io::BufReader::new(file));
    decoder.set_transformations(png::Transformations::normalize_to_color8());
    let mut reader = decoder
        .read_info()
        .unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    let mut buf = vec![0; reader.output_buffer_size().expect("a small picture")];
    let info = reader
        .next_frame(&mut buf)
        .unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    let n = info.color_type.samples();
    let mut bits = Vec::new();
    for p in buf[..info.buffer_size()].chunks_exact(n) {
        let (color, alpha) = match n {
            1 => (&p[..1], 255),
            2 => (&p[..1], p[1]),
            3 => (&p[..3], 255),
            _ => (&p[..3], p[3]),
        };
        let set = match (
            alpha,
            color.iter().all(|&v| v == 0),
            color.iter().all(|&v| v == 255),
        ) {
            (0, _, _) | (255, _, true) => false,
            (255, true, _) => true,
            _ => panic!("{}: a pixel neither black nor white", path.display()),
        };
        bits.push(set);
    }
    (info.width, info.height, bits)
}

/// The picture `(width, height, bits)` of [`read_mono_png`] in black,
/// centered on a clear RGBA image `w` x `h`.
fn centered((pw, ph, bits): &(u32, u32, Vec<bool>), w: u32, h: u32) -> Vec<u8> {
    let (x0, y0) = ((w - pw) / 2, (h - ph) / 2);
    let mut rgba = vec![0; (w * h * 4) as usize];
    for (i, _) in bits.iter().enumerate().filter(|(_, set)| **set) {
        let (x, y) = (x0 + i as u32 % pw, y0 + i as u32 / pw);
        rgba[((y * w + x) * 4 + 3) as usize] = 255;
    }
    rgba
}

/// Writes the mono skin's icon table ([`MONO_DIRS`]), sorted by name and
/// then height.  `gray_names` are the small gray skin's icons, each of
/// which the mono skin must have.
fn gen_mono_icons(out: &mut String, out_dir: &Path, assets: &Path, gray_names: &[String]) {
    let mut icons: Vec<(String, u32, u32, Vec<u8>)> = Vec::new();
    for (dir, prefix) in MONO_DIRS {
        let d = assets.join("icons/mono").join(dir);
        let rd = fs::read_dir(&d).unwrap_or_else(|e| panic!("{}: {e}", d.display()));
        for p in rd.flatten().map(|f| f.path()) {
            if p.extension().is_some_and(|e| e == "png") {
                let stem = p.file_stem().unwrap().to_string_lossy();
                let (w, h, bits) = read_mono_png(&p);
                let mut mask = Nibbles::new();
                for b in bits {
                    mask.push(if b { 15 } else { 0 });
                }
                icons.push((format!("{prefix}{stem}"), h, w, mask.finish()));
            }
        }
    }
    icons.sort();
    let missing: Vec<&str> = gray_names
        .iter()
        .filter(|n| !icons.iter().any(|i| i.0 == **n))
        .map(|n| n.as_str())
        .collect();
    assert!(
        missing.is_empty(),
        "assets/icons/mono has no picture for {missing:?}"
    );
    let mut blob = Vec::new();
    let mut recs = String::new();
    for (name, h, w, mask) in icons {
        writeln!(
            recs,
            "    IconRec {{ name: {name:?}, w: {w}, h: {h}, fmt: {FMT_MASK4}, off: {}, len: {} }},",
            blob.len(),
            mask.len()
        )
        .unwrap();
        blob.extend(mask);
    }
    let blob_path = out_dir.join("icons_MONO.bin");
    fs::write(&blob_path, &blob).unwrap();
    writeln!(
        out,
        "pub static ICONS_MONO: &[IconRec] = &[\n{recs}];\npub static ICON_DATA_MONO: &[u8] = include_bytes!({blob_path:?});"
    )
    .unwrap();
}

/// True for a skin this build has: every skin but the touch skin, which
/// is the feature `touch`.
fn built(skin: &str) -> bool {
    skin != "TOUCH" || env::var_os("CARGO_FEATURE_TOUCH").is_some()
}

fn main() {
    let manifest = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    let assets = manifest.join("../../assets");
    let out_dir = PathBuf::from(env::var("OUT_DIR").unwrap());
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed={}", assets.display());

    let mut out = String::from(
        "// Generated by build.rs; do not edit.\nuse crate::font::{FontData, GlyphRec};\nuse crate::icons::IconRec;\n",
    );

    // The bitmap fonts' fallbacks, once each.
    let mut fallbacks: Vec<(&str, String)> = Vec::new();
    for (_, file) in BITMAP_FALLBACKS {
        if !fallbacks.iter().any(|f| f.0 == file) {
            let name = format!("FONT_FALLBACK_{}", fallbacks.len());
            gen_bitmap_font(&mut out, &out_dir, &assets, &name, file, false, None);
            fallbacks.push((file, name));
        }
    }

    // Fonts (deduplicated by file and size; the outline fonts' tables are
    // named after their skin).
    let mut done: Vec<(&str, u32, bool, String)> = Vec::new();
    for (si, skin) in SKINS.iter().enumerate().filter(|(_, skin)| built(skin)) {
        let mut names: Vec<String> = Vec::new();
        for (file, px, digits) in FONTS[si] {
            let key = (file, px as u32, digits);
            let name = match done.iter().find(|d| (d.0, d.1, d.2) == key) {
                Some(d) => d.3.clone(),
                None => {
                    let name = format!("FONT_{skin}_{}", done.len());
                    if file.ends_with(".bdf") {
                        let fallback = BITMAP_FALLBACKS.iter().find(|f| f.0 == file).map(|f| f.1);
                        let fallback = fallback
                            .and_then(|f| fallbacks.iter().find(|n| n.0 == f))
                            .map(|n| n.1.as_str());
                        gen_bitmap_font(&mut out, &out_dir, &assets, &name, file, digits, fallback);
                    } else {
                        gen_font(&mut out, &out_dir, &assets, &name, file, px, digits);
                    }
                    done.push((file, px as u32, digits, name.clone()));
                    name
                }
            };
            names.push(format!("&{name}"));
        }
        writeln!(
            out,
            "pub static FONTS_{skin}: [&FontData; 10] = [{}];",
            names.join(", ")
        )
        .unwrap();
    }

    // Icons and art.
    let mut db = usvg::fontdb::Database::new();
    for f in fs::read_dir(assets.join("fonts")).unwrap().flatten() {
        if f.path().extension().is_some_and(|e| e == "ttf") {
            db.load_font_data(fs::read(f.path()).unwrap());
        }
    }
    let fonts = usvg::FontdbResolver::new(move || db);
    let resolvers = usvg::Resolvers {
        font: &fonts,
        ..Default::default()
    };
    let mut gray_names: Vec<String> = Vec::new();
    for (si, skin) in SKINS
        .iter()
        .take(SKIN_FILE_TAGS.len())
        .enumerate()
        .filter(|(_, skin)| built(skin))
    {
        // (The icons' offsets are counted from the start of the blob,
        // mark and all.)
        let mut blob: Vec<u8> = if *skin == "TOUCH" {
            TOUCH_MARK.to_vec()
        } else {
            Vec::new()
        };
        let mut recs = String::new();
        // (name, file, pixel height or `None` for the file's own, format,
        // invert, blend with white).
        let mut entries: Vec<(String, PathBuf, Option<u32>, u8, bool, bool)> = Vec::new();
        for (dir, heights, colored, invert) in CLASSES {
            let d = assets.join(dir);
            let Ok(rd) = fs::read_dir(&d) else { continue };
            let files: Vec<PathBuf> = rd
                .flatten()
                .map(|f| f.path())
                .filter(|p| p.extension().is_some_and(|e| e == "svg"))
                .collect();
            for p in &files {
                let stem = p.file_stem().unwrap().to_string_lossy().into_owned();
                // A file for one skin: used on that skin only, where it
                // replaces the file for every skin.
                let (stem, own) = match stem.split_once('.') {
                    Some((base, tag)) if tag == SKIN_FILE_TAGS[si] => (base.to_string(), true),
                    Some(_) => continue,
                    None if files.iter().any(|q| {
                        q.file_name()
                            .is_some_and(|n| *n == *format!("{stem}.{}.svg", SKIN_FILE_TAGS[si]))
                    }) =>
                    {
                        continue;
                    }
                    None => (stem, false),
                };
                // App icons get their own namespace: `app-contacts` beside
                // the monochrome `contacts`.
                let name = if dir == "icons/app" {
                    format!("app-{stem}")
                } else {
                    stem
                };
                let fmt = match (colored, si) {
                    (false, _) => FMT_MASK4,
                    (true, 2..=4) => FMT_RGBA_RLE,
                    (true, _) => FMT_GRAY2,
                };
                let height = if own { None } else { Some(heights[si]) };
                entries.push((name, p.clone(), height, fmt, invert && !own, dir == "art"));
            }
        }
        entries.sort();
        if *skin == "SMALL_GRAY" {
            gray_names = entries.iter().map(|e| e.0.clone()).collect();
        }
        for (name, path, h, fmt, invert, on_white) in entries {
            let (w, h, rgba) = render_svg(&path, h, &resolvers);
            let rgba = match GRAY_PICTURES.iter().find(|p| p.0 == *skin && p.1 == name) {
                Some((_, _, picture)) => {
                    let path = assets.join(format!("icons/mono/{picture}.png"));
                    centered(&read_mono_png(&path), w, h)
                }
                None => rgba,
            };
            let enc = encode(&rgba, fmt, invert, on_white);
            writeln!(
                recs,
                "    IconRec {{ name: {name:?}, w: {w}, h: {h}, fmt: {fmt}, off: {}, len: {} }},",
                blob.len(),
                enc.len()
            )
            .unwrap();
            blob.extend(enc);
        }
        let blob_path = out_dir.join(format!("icons_{skin}.bin"));
        fs::write(&blob_path, &blob).unwrap();
        writeln!(
            out,
            "pub static ICONS_{skin}: &[IconRec] = &[\n{recs}];\npub static ICON_DATA_{skin}: &[u8] = include_bytes!({blob_path:?});"
        )
        .unwrap();
    }
    gen_mono_icons(&mut out, &out_dir, &assets, &gray_names);
    fs::write(out_dir.join("assets_gen.rs"), out).unwrap();
}
