//! Displays and backlight.

use crate::{Family, Model, Result, Size};

/// Which panel.  Only the D70 has [`Screen::Side`] (113x357 rapid-dial LCD).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Screen {
    Main,
    Side,
}

/// Pixel layout of a framebuffer.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PixelFormat {
    /// 32 bits per pixel, little-endian `B, G, R, x` in memory (DRM
    /// `XR24`).  Color models.
    Xrgb8888,
    /// 16 bits per pixel, a little-endian `u16` of 5 bits red (the top), 6
    /// green, and 5 blue (DRM `RG16`).  The VVX color models
    /// and the T5x models whose panel has a 16-bit bus.
    Rgb565,
    /// 8 bits per pixel gray, 0 = black, 255 = white (DRM `R8  `).  The
    /// drivers use the top bits: two on the D40, D45, D50, and D70 (four
    /// levels), and five on the VVX 300 series (32 levels).
    R8,
}

impl PixelFormat {
    /// The formats a model's panels take, the preferred first.
    pub fn for_model(model: Model) -> [PixelFormat; 2] {
        match (model.family(), model.is_color()) {
            (Family::T5x, true) if !model.touchscreen() => {
                [PixelFormat::Rgb565, PixelFormat::Xrgb8888]
            }
            (Family::Vvx, true) => [PixelFormat::Rgb565, PixelFormat::Xrgb8888],
            (_, true) => [PixelFormat::Xrgb8888, PixelFormat::R8],
            (_, false) => [PixelFormat::R8, PixelFormat::Xrgb8888],
        }
    }

    pub const fn bytes_per_pixel(self) -> usize {
        match self {
            PixelFormat::Xrgb8888 => 4,
            PixelFormat::Rgb565 => 2,
            PixelFormat::R8 => 1,
        }
    }

    /// Writes a `0x00RRGGBB` color into `px`, one pixel of this format.
    /// Gray takes the color's luma.
    #[inline]
    pub fn encode(self, rgb: u32, px: &mut [u8]) {
        let (r, g, b) = ((rgb >> 16) & 255, (rgb >> 8) & 255, rgb & 255);
        match self {
            PixelFormat::Xrgb8888 => px[..4].copy_from_slice(&(rgb & 0xff_ffff).to_le_bytes()),
            PixelFormat::Rgb565 => {
                let v = ((r >> 3) << 11 | (g >> 2) << 5 | b >> 3) as u16;
                px[..2].copy_from_slice(&v.to_le_bytes());
            }
            PixelFormat::R8 => px[0] = ((r * 77 + g * 150 + b * 29) >> 8) as u8,
        }
    }

    /// The `0x00RRGGBB` color of `px`, one pixel of this format.
    #[inline]
    pub fn decode(self, px: &[u8]) -> u32 {
        match self {
            PixelFormat::Xrgb8888 => u32::from_le_bytes([px[0], px[1], px[2], 0]),
            PixelFormat::Rgb565 => {
                let v = u32::from(u16::from_le_bytes([px[0], px[1]]));
                let (r, g, b) = (v >> 11, (v >> 5) & 63, v & 31);
                // The top bits repeat into the low ones, so that full
                // scale is 255.
                (r << 3 | r >> 2) << 16 | (g << 2 | g >> 4) << 8 | (b << 3 | b >> 2)
            }
            PixelFormat::R8 => u32::from(px[0]) * 0x01_0101,
        }
    }
}

/// Geometry of one screen's framebuffer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FrameInfo {
    pub width: u16,
    pub height: u16,
    /// Bytes per row (may exceed `width * bytes_per_pixel`).
    pub stride: usize,
    pub format: PixelFormat,
}

impl FrameInfo {
    /// The natural layout for a model's screen.
    pub fn for_model(model: Model, screen: Screen) -> Option<FrameInfo> {
        let size = match screen {
            Screen::Main => model.main_screen(),
            Screen::Side => model.side_screen()?,
        };
        // The D80's panel takes 24 bits a pixel (over LVDS), and the stock
        // kernel gives it a framebuffer of 32 (`bpp=32` on its command
        // line).  Its scan-out is upside down to the user: stock rotates it
        // by 180 degrees, and so it was seen on the hardware, where the
        // touchscreen's coordinates are of the scan-out too.
        let format = PixelFormat::for_model(model)[0];
        Some(FrameInfo {
            width: size.width,
            height: size.height,
            stride: size.width as usize * format.bytes_per_pixel(),
            format,
        })
    }
    pub const fn size(&self) -> Size {
        Size::new(self.width, self.height)
    }
    /// Total bytes of the framebuffer.
    pub const fn len(&self) -> usize {
        self.stride * self.height as usize
    }
    pub const fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// A rectangle in pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, Hash)]
pub struct Rect {
    pub x: u16,
    pub y: u16,
    pub width: u16,
    pub height: u16,
}

impl Rect {
    pub const fn new(x: u16, y: u16, width: u16, height: u16) -> Self {
        Rect {
            x,
            y,
            width,
            height,
        }
    }
    /// Clips to a `width` x `height` screen.
    pub fn clip(self, width: u16, height: u16) -> Rect {
        let x = self.x.min(width);
        let y = self.y.min(height);
        Rect {
            x,
            y,
            width: self.width.min(width - x),
            height: self.height.min(height - y),
        }
    }
    pub const fn is_empty(&self) -> bool {
        self.width == 0 || self.height == 0
    }
}

/// A copy of a framebuffer (screen mirror, screenshots, tests).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Frame {
    pub info: FrameInfo,
    pub pixels: Vec<u8>,
}

impl Frame {
    /// The color of the pixel at (`x`, `y`) as `0x00RRGGBB`.
    pub fn rgb(&self, x: u16, y: u16) -> u32 {
        let bpp = self.info.format.bytes_per_pixel();
        let at = y as usize * self.info.stride + x as usize * bpp;
        self.info.format.decode(&self.pixels[at..at + bpp])
    }
}

/// The panels.  Drawing is: get [`Display::frame`], write pixels, then
/// [`Display::flush`] with the damaged rectangles.  Nothing is guaranteed
/// visible before the flush (the SPI panels are pushed on flush; the color
/// panel scans out of the buffer directly).
///
/// A panel starts off, and opening the display leaves it off: nothing is
/// shown until [`Display::set_power`] turns it on, which shows the frame as
/// it is at that moment.  So the first picture is drawn before the panel is
/// turned on, and the panel never shows an empty or stale buffer.
pub trait Display: Send {
    /// The screens this model has.
    fn screens(&self) -> Vec<Screen>;
    /// Geometry, or `None` if this model lacks that screen.
    fn info(&self, screen: Screen) -> Option<FrameInfo>;
    /// The pixel memory to draw into, [`FrameInfo::len`] bytes.
    fn frame(&mut self, screen: Screen) -> Result<&mut [u8]>;
    /// Makes the damaged areas visible.  An empty slice means the whole
    /// screen.
    fn flush(&mut self, screen: Screen, damage: &[Rect]) -> Result<()>;
    /// Copies out what was last flushed (or the current buffer).
    fn capture(&self, screen: Screen) -> Result<Frame>;
    /// Turns the panel itself on or off.  Turning it on shows the whole
    /// frame as it is now (no flush is needed for it).  On the phone the
    /// kernel switches the panel's backlight with it, at the level last set
    /// through [`Backlight::set_brightness`].
    fn set_power(&mut self, screen: Screen, on: bool) -> Result<()>;
}

/// Highest level of the stock `brightness` and `backlight_dim_level`
/// settings.
pub const BRIGHTNESS_SETTING_MAX: u8 = 10;

/// The stock table from a `brightness` setting (0..=10) to the raw
/// backlight level of a screen.
///
/// The stock phone application (`lcd_main_set_brightness` in
/// `/app/bin/phone`) clamps the setting to 10, indexes an eleven-entry
/// table, and hands the entry to the driver as the raw level; it uses the
/// same table with `backlight_dim_level` when the backlight dims.  The
/// D70's side display has a table of its own, which is not monotonic at
/// the top (17, then 16); it is kept as stock has it.
const fn backlight_table(model: Model, screen: Screen) -> [u8; 11] {
    match (model, screen) {
        (Model::D40 | Model::D45 | Model::D50, _) => [0, 1, 3, 5, 6, 8, 9, 11, 12, 14, 15],
        (Model::D70, Screen::Main) => [0, 1, 4, 6, 9, 11, 13, 15, 17, 19, 21],
        (Model::D70, Screen::Side) => [0, 1, 3, 4, 6, 7, 9, 12, 14, 17, 16],
        (Model::D60 | Model::D62 | Model::D65, _) => [0, 2, 6, 10, 14, 17, 20, 23, 26, 29, 32],
        // Not stock's, which is not yet known (the D80's phone application
        // is an Android one): even steps of its backlight's range, 0..=248.
        (Model::D80, _) => [0, 25, 50, 74, 99, 124, 149, 174, 198, 223, 248],
        // Not stock's, whose top four levels are alike: even steps from
        // stock's lowest level, 210, since the backlight stays dark below
        // about 200.
        (Model::B10 | Model::B20 | Model::B30, _) => {
            [0, 210, 215, 220, 225, 230, 235, 240, 245, 250, 255]
        }
        // Not stock's, which is not yet known: even steps of the
        // backlight's range, 0..=32.
        (
            Model::Vvx101
            | Model::Vvx150
            | Model::Vvx201
            | Model::Vvx300
            | Model::Vvx301
            | Model::Vvx310
            | Model::Vvx311
            | Model::Vvx400
            | Model::Vvx401
            | Model::Vvx410
            | Model::Vvx411
            | Model::Vvx250
            | Model::Vvx350
            | Model::Vvx450
            | Model::Vvx500
            | Model::Vvx600,
            _,
        ) => [0, 3, 6, 10, 13, 16, 19, 22, 26, 29, 32],
        // The drivers' ten levels are stock's.
        (
            Model::T53
            | Model::T53C
            | Model::T53W
            | Model::T54
            | Model::T54W
            | Model::T57
            | Model::T57W,
            _,
        ) => [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10],
        // No backlight.
        (Model::Ht502 | Model::Ht503 | Model::Gxw4004 | Model::Gxw4008, _) => [0; 11],
    }
}

/// The raw backlight level stock uses for a `brightness` (or
/// `backlight_dim_level`) setting of 0..=10; larger settings count as 10.
pub const fn backlight_level(model: Model, screen: Screen, setting: u8) -> u8 {
    let setting = if setting > BRIGHTNESS_SETTING_MAX {
        BRIGHTNESS_SETTING_MAX
    } else {
        setting
    };
    backlight_table(model, screen)[setting as usize]
}

/// The setting whose stock level is nearest to a raw backlight level (the
/// lowest such setting when two are equally near).
pub const fn backlight_setting(model: Model, screen: Screen, raw: u8) -> u8 {
    let table = backlight_table(model, screen);
    let mut best = 0;
    let mut i = 1;
    while i < table.len() {
        if table[i].abs_diff(raw) < table[best].abs_diff(raw) {
            best = i;
        }
        i += 1;
    }
    best as u8
}

/// Highest level of the stock `contrast` setting: 32 on the VVX 300
/// series, and 10 on the other models.  ([`Backlight::max_contrast`] is 0 for
/// a panel without a contrast control.)
pub const fn contrast_max(model: Model) -> u8 {
    if model.vvx300_series() { 32 } else { 10 }
}

/// Backlight brightness and (gray panels) contrast.
pub trait Backlight: Send {
    /// Highest brightness level ([`Model::backlight_max`]); 0 is off.
    fn max_brightness(&self, screen: Screen) -> u8;
    fn brightness(&self, screen: Screen) -> Result<u8>;
    /// Sets the level.  It lights the backlight only while the panel is on
    /// ([`Display::set_power`]); set while the panel is off, it is the
    /// level the backlight comes on with.
    fn set_brightness(&mut self, screen: Screen, level: u8) -> Result<()>;
    /// Highest contrast level: [`contrast_max`], or 0 when the panel has
    /// no contrast control.
    fn max_contrast(&self, screen: Screen) -> u8;
    fn contrast(&self, screen: Screen) -> Result<u8>;
    fn set_contrast(&mut self, screen: Screen, level: u8) -> Result<()>;
}

#[cfg(test)]
mod format_tests {
    use super::*;

    #[test]
    fn colors_round_trip() {
        let mut px = [0u8; 4];
        for format in [PixelFormat::Xrgb8888, PixelFormat::Rgb565] {
            for rgb in [0x000000, 0xffffff, 0xff0000, 0x00ff00, 0x0000ff, 0x84c310] {
                format.encode(rgb, &mut px);
                assert_eq!(format.decode(&px), rgb, "{format:?} {rgb:06x}");
            }
        }
        // RGB565 keeps the top 5, 6, and 5 bits of red, green, and blue.
        PixelFormat::Rgb565.encode(0x123456, &mut px);
        assert_eq!(px[..2], [0xaa, 0x11]);
        assert_eq!(PixelFormat::Rgb565.decode(&px), 0x103452);
        PixelFormat::R8.encode(0xffffff, &mut px);
        assert_eq!(px[0], 255);
        assert_eq!(PixelFormat::R8.decode(&[0x40]), 0x404040);
    }

    #[test]
    fn the_vvx_400_prefers_rgb565() {
        let main = |m| FrameInfo::for_model(m, Screen::Main).unwrap();
        for m in [Model::Vvx400, Model::Vvx410] {
            assert_eq!(main(m).format, PixelFormat::Rgb565);
            assert_eq!(main(m).stride, 640);
        }
        assert_eq!(main(Model::Vvx300).format, PixelFormat::R8);
        assert_eq!(main(Model::D60).format, PixelFormat::Xrgb8888);
        assert_eq!(
            PixelFormat::for_model(Model::Vvx400)[1],
            PixelFormat::Xrgb8888
        );
    }
}

#[cfg(test)]
mod backlight_tests {
    use super::*;

    /// The tables as read from `/app/bin/phone` of stock 2_9_26 (D40, D45,
    /// D50, D70) and 2_9_28 (D60, D62, D65).
    #[test]
    fn levels_follow_the_stock_tables() {
        let levels = |m, s| {
            (0..=10)
                .map(|b| backlight_level(m, s, b))
                .collect::<Vec<u8>>()
        };
        for m in [Model::D40, Model::D45, Model::D50] {
            assert_eq!(
                levels(m, Screen::Main),
                [0, 1, 3, 5, 6, 8, 9, 11, 12, 14, 15]
            );
        }
        assert_eq!(
            levels(Model::D70, Screen::Main),
            [0, 1, 4, 6, 9, 11, 13, 15, 17, 19, 21]
        );
        assert_eq!(
            levels(Model::D70, Screen::Side),
            [0, 1, 3, 4, 6, 7, 9, 12, 14, 17, 16]
        );
        for m in [Model::D60, Model::D62, Model::D65] {
            assert_eq!(
                levels(m, Screen::Main),
                [0, 2, 6, 10, 14, 17, 20, 23, 26, 29, 32]
            );
        }
        // Above the scale is the top of the scale.
        assert_eq!(backlight_level(Model::D40, Screen::Main, 200), 15);
    }

    #[test]
    fn no_level_exceeds_the_driver_range() {
        for m in Model::ALL {
            for s in [Screen::Main, Screen::Side] {
                for b in 0..=10 {
                    assert!(backlight_level(m, s, b) <= m.backlight_max());
                }
                assert_eq!(backlight_level(m, s, 0), 0);
            }
        }
    }

    #[test]
    fn settings_read_back() {
        for m in [Model::D40, Model::D60, Model::D70] {
            for b in 0..=10 {
                assert_eq!(
                    backlight_setting(m, Screen::Main, backlight_level(m, Screen::Main, b)),
                    b
                );
            }
            assert_eq!(backlight_setting(m, Screen::Main, 255), 10);
        }
        // Between two levels the nearer one wins; a tie goes to the lower.
        assert_eq!(backlight_setting(Model::D40, Screen::Main, 7), 4);
        assert_eq!(backlight_setting(Model::D40, Screen::Main, 31), 10);
        assert_eq!(backlight_setting(Model::D60, Screen::Main, 16), 5);
        // The side display's table falls at the top: 17 is setting 9.
        assert_eq!(backlight_setting(Model::D70, Screen::Side, 17), 9);
        assert_eq!(backlight_setting(Model::D70, Screen::Side, 16), 10);
    }
}
