//! Model identity and the per-model facts every subsystem needs.

use crate::prelude::*;
use crate::vvx_voice::VvxVoice;
use core::fmt;
use core::str::FromStr;
use serde::{Deserialize, Serialize};

/// The supported phones and analog telephone adapters.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub enum Model {
    D40,
    D45,
    D50,
    D60,
    D62,
    D65,
    D70,
    D80,
    Ht502,
    Ht503,
    Gxw4004,
    Gxw4008,
    B10,
    B20,
    B30,
    Vvx101,
    Vvx150,
    Vvx201,
    Vvx250,
    Vvx300,
    Vvx301,
    Vvx310,
    Vvx311,
    Vvx350,
    Vvx400,
    Vvx401,
    Vvx410,
    Vvx411,
    Vvx450,
    Vvx500,
    Vvx600,
    T53,
    T53C,
    T53W,
    T54,
    T54W,
    T57,
    T57W,
}

/// Hardware family.  Old: grayscale, 16 kHz audio.  New: color, 32 kHz audio.
/// Touch: the D80, which has a touchscreen and no keys, and is not built on
/// the processors of the other two: color, 16 kHz audio.  Ata: the
/// Grandstream adapters on the ADM5120, without a screen or keys: 8 kHz
/// audio on the VINETIC.  Edge B: the Poly Edge B series on the DSP Group
/// DVF9918, with a 132x64 monochrome screen.  VVX: the Polycom VVX 101,
/// 150, 201, 250, 300 series, 350, 400 series, 450, 500, and 600 on the
/// Broadcom BCM11186, whose loader is ODP's `vvx-boot0` and whose identity
/// is the hardware descriptor (`hwDesc`).  T5x: the Yealink T5 series on the
/// Rockchip RK3308, under stock's boot loader.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Family {
    Old,
    New,
    Touch,
    Ata,
    EdgeB,
    Vvx,
    T5x,
}

/// UI skin class (plan section 10).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Skin {
    /// D40, D45, D50: 240x120, four gray levels.  The VVX 300 series
    /// ([`Model::vvx300_series`]): the same skin at 208x104 in 32 gray
    /// levels ([`Model::main_screen`]).
    SmallGray,
    /// D70: 320x160 plus the 113x357 side display.  The T53 and T53W:
    /// 360x160, without the side display.
    LargeGray,
    /// D60, D62, D65: 480x272 color.  The VVX 450: the same, in RGB565,
    /// with line keys at both sides of the screen.  The VVX 600: the same
    /// size, touched ([`Model::touchscreen`]).  The T54 and T54W: as the VVX
    /// 450.  The T53C: 480x320, with line keys at both sides.  The T57 and
    /// T57W: 800x480, touched.
    Color,
    /// D80: 800x1280 color, upright, with a touchscreen: everything on it
    /// is operated by touching it.
    Touch,
    /// B10, B20, B30, and the VVX 101, 150, and 201: 132x64, one bit a
    /// pixel.
    Mono,
    /// The VVX 400 series (VVX 400, 401, 410, and 411), the VVX 250, and
    /// the VVX 350: 320x240 color, RGB565.  The VVX 500: the same size,
    /// touched ([`Model::touchscreen`]).
    SmallColor,
}

/// A size in pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Size {
    pub width: u16,
    pub height: u16,
}

impl Size {
    pub const fn new(width: u16, height: u16) -> Self {
        Self { width, height }
    }
}

/// System-on-chip variant.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Soc {
    Bcm11170,
    Bcm11109,
    Bcm11189,
    Bcm11188,
    /// NXP i.MX 6DualLite, two Cortex-A9 cores: the D80's, by the marking
    /// on its processor (`MCIMX6U5DVM10AC`) and the JTAG ID of its SJC.
    Imx6DualLite,
    Adm5120,
    /// DSP Group DVF9918, an ARM926EJ-S.
    Dvf9918,
    /// Broadcom BCM11186, an ARM1176JZF-S: the VVX series'.
    Bcm11186,
    /// Rockchip RK3308, four Cortex-A35 cores that run in AArch32: the
    /// Yealink T5 series'.
    Rk3308,
}

/// Error from parsing a model name.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UnknownModel(pub String);

impl fmt::Display for UnknownModel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "unknown phone model {:?}", self.0)
    }
}
impl core::error::Error for UnknownModel {}

impl Model {
    /// Every model: the phones, then the adapters.
    pub const ALL: [Model; 38] = [
        Model::D40,
        Model::D45,
        Model::D50,
        Model::D60,
        Model::D62,
        Model::D65,
        Model::D70,
        Model::D80,
        Model::B10,
        Model::B20,
        Model::B30,
        Model::Vvx101,
        Model::Vvx150,
        Model::Vvx201,
        Model::Vvx250,
        Model::Vvx300,
        Model::Vvx301,
        Model::Vvx310,
        Model::Vvx311,
        Model::Vvx350,
        Model::Vvx400,
        Model::Vvx401,
        Model::Vvx410,
        Model::Vvx411,
        Model::Vvx450,
        Model::Vvx500,
        Model::Vvx600,
        Model::T53,
        Model::T53C,
        Model::T53W,
        Model::T54,
        Model::T54W,
        Model::T57,
        Model::T57W,
        Model::Ht502,
        Model::Ht503,
        Model::Gxw4004,
        Model::Gxw4008,
    ];

    /// The phones: the Digium models in numeric order, the Poly ones, then
    /// the Yealink ones.
    pub const PHONES: [Model; 34] = [
        Model::D40,
        Model::D45,
        Model::D50,
        Model::D60,
        Model::D62,
        Model::D65,
        Model::D70,
        Model::D80,
        Model::B10,
        Model::B20,
        Model::B30,
        Model::Vvx101,
        Model::Vvx150,
        Model::Vvx201,
        Model::Vvx250,
        Model::Vvx300,
        Model::Vvx301,
        Model::Vvx310,
        Model::Vvx311,
        Model::Vvx350,
        Model::Vvx400,
        Model::Vvx401,
        Model::Vvx410,
        Model::Vvx411,
        Model::Vvx450,
        Model::Vvx500,
        Model::Vvx600,
        Model::T53,
        Model::T53C,
        Model::T53W,
        Model::T54,
        Model::T54W,
        Model::T57,
        Model::T57W,
    ];

    /// The name as it appears in `digium_board=`, the EFF label, and the
    /// `User-Agent` (`D60`, `HT502`).
    pub const fn name(self) -> &'static str {
        match self {
            Model::D40 => "D40",
            Model::D45 => "D45",
            Model::D50 => "D50",
            Model::D60 => "D60",
            Model::D62 => "D62",
            Model::D65 => "D65",
            Model::D70 => "D70",
            Model::D80 => "D80",
            Model::B10 => "B10",
            Model::B20 => "B20",
            Model::B30 => "B30",
            Model::Vvx101 => "VVX101",
            Model::Vvx150 => "VVX150",
            Model::Vvx201 => "VVX201",
            Model::Vvx250 => "VVX250",
            Model::Vvx300 => "VVX300",
            Model::Vvx301 => "VVX301",
            Model::Vvx310 => "VVX310",
            Model::Vvx311 => "VVX311",
            Model::Vvx350 => "VVX350",
            Model::Vvx400 => "VVX400",
            Model::Vvx401 => "VVX401",
            Model::Vvx410 => "VVX410",
            Model::Vvx411 => "VVX411",
            Model::Vvx450 => "VVX450",
            Model::Vvx500 => "VVX500",
            Model::Vvx600 => "VVX600",
            Model::T53 => "T53",
            Model::T53C => "T53C",
            Model::T53W => "T53W",
            Model::T54 => "T54",
            Model::T54W => "T54W",
            Model::T57 => "T57",
            Model::T57W => "T57W",
            Model::Ht502 => "HT502",
            Model::Ht503 => "HT503",
            Model::Gxw4004 => "GXW4004",
            Model::Gxw4008 => "GXW4008",
        }
    }

    /// Finds `digium_board=<model>` on a kernel command line.
    pub fn from_cmdline(cmdline: &str) -> Option<Model> {
        cmdline
            .split_ascii_whitespace()
            .find_map(|w| w.strip_prefix("digium_board="))
            .and_then(|v| v.parse().ok())
    }

    /// Matches a devicetree `compatible` string such as `digium,d60`,
    /// `poly,edge-b10`, `poly,vvx400`, or `yealink,t54w`.
    pub fn from_compatible(compatible: &str) -> Option<Model> {
        let c = compatible.trim_end_matches('\0');
        let tail = c
            .strip_prefix("digium,")
            .or_else(|| c.strip_prefix("poly,edge-"))
            .or_else(|| c.strip_prefix("poly,").filter(|t| t.starts_with("vvx")))
            .or_else(|| c.strip_prefix("yealink,"))?;
        tail.parse().ok()
    }

    /// The model an Edge B's manufacturing data names, by its model field: a
    /// name such as `MJ1P`, ended by the first byte that is no ASCII letter
    /// or digit.  MJ1G is a gigabit board with the B30's name.
    pub fn from_edge_b_mfd(field: &[u8]) -> Option<Model> {
        let end = field
            .iter()
            .position(|b| !b.is_ascii_alphanumeric())
            .unwrap_or(field.len());
        match &field[..end] {
            b"MJ1" => Some(Model::B10),
            b"MJ1P" => Some(Model::B20),
            b"MJ1G" | b"MJ2G" => Some(Model::B30),
            _ => None,
        }
    }

    pub const fn family(self) -> Family {
        match self {
            Model::D40 | Model::D45 | Model::D50 | Model::D70 => Family::Old,
            Model::D60 | Model::D62 | Model::D65 => Family::New,
            Model::D80 => Family::Touch,
            Model::Ht502 | Model::Ht503 | Model::Gxw4004 | Model::Gxw4008 => Family::Ata,
            Model::B10 | Model::B20 | Model::B30 => Family::EdgeB,
            Model::Vvx101
            | Model::Vvx150
            | Model::Vvx201
            | Model::Vvx250
            | Model::Vvx300
            | Model::Vvx301
            | Model::Vvx310
            | Model::Vvx311
            | Model::Vvx350
            | Model::Vvx400
            | Model::Vvx401
            | Model::Vvx410
            | Model::Vvx411
            | Model::Vvx450
            | Model::Vvx500
            | Model::Vvx600 => Family::Vvx,
            Model::T53
            | Model::T53C
            | Model::T53W
            | Model::T54
            | Model::T54W
            | Model::T57
            | Model::T57W => Family::T5x,
        }
    }

    /// The T53 and T53W: a 360x160 UC1638C gray panel.  The T53C's is a color
    /// panel.
    pub const fn t53_gray(self) -> bool {
        matches!(self, Model::T53 | Model::T53W)
    }

    /// The T57 and T57W: an 800x480 touchscreen, and no arrow, OK, X, line,
    /// or softkeys.
    pub const fn t57_series(self) -> bool {
        matches!(self, Model::T57 | Model::T57W)
    }

    /// The VVX 300 series: the VVX 300, 301, 310, and 311, with a 208x104
    /// UC1698 gray panel and six line keys.
    pub const fn vvx300_series(self) -> bool {
        matches!(
            self,
            Model::Vvx300 | Model::Vvx301 | Model::Vvx310 | Model::Vvx311
        )
    }

    /// The VVX 101, 150, and 201: a 132x64 ST7567, two line keys, and
    /// 128 MiB of NAND.
    pub const fn vvx_entry(self) -> bool {
        matches!(self, Model::Vvx101 | Model::Vvx150 | Model::Vvx201)
    }

    /// The VVX 250, 350, and 450: the VVX 401's board with a Back key, a
    /// USB host port, and gigabit Ethernet.
    pub const fn vvx_x50(self) -> bool {
        matches!(self, Model::Vvx250 | Model::Vvx350 | Model::Vvx450)
    }

    /// The main panel is mounted a quarter turn from the picture: the VVX
    /// 250's 240x320 panel shows the [`Model::main_screen`] of 320x240 with
    /// its left side up.
    pub const fn main_panel_turned(self) -> bool {
        matches!(self, Model::Vvx250)
    }

    /// The phones' skins; `None` for the adapters, which have no screen.
    pub const fn skin(self) -> Option<Skin> {
        match self {
            Model::D40 | Model::D45 | Model::D50 => Some(Skin::SmallGray),
            Model::Vvx300 | Model::Vvx301 | Model::Vvx310 | Model::Vvx311 => Some(Skin::SmallGray),
            Model::D70 | Model::T53 | Model::T53W => Some(Skin::LargeGray),
            Model::D60 | Model::D62 | Model::D65 => Some(Skin::Color),
            Model::D80 => Some(Skin::Touch),
            Model::B10 | Model::B20 | Model::B30 => Some(Skin::Mono),
            Model::Vvx101 | Model::Vvx150 | Model::Vvx201 => Some(Skin::Mono),
            Model::Vvx400 | Model::Vvx401 | Model::Vvx410 | Model::Vvx411 => Some(Skin::SmallColor),
            Model::Vvx250 | Model::Vvx350 | Model::Vvx500 => Some(Skin::SmallColor),
            Model::Vvx450 | Model::Vvx600 => Some(Skin::Color),
            Model::T53C | Model::T54 | Model::T54W | Model::T57 | Model::T57W => Some(Skin::Color),
            Model::Ht502 | Model::Ht503 | Model::Gxw4004 | Model::Gxw4008 => None,
        }
    }

    pub const fn is_phone(self) -> bool {
        self.skin().is_some()
    }

    /// A screen to show menus on.
    pub const fn has_screen(self) -> bool {
        self.skin().is_some()
    }

    pub const fn soc(self) -> Soc {
        match self {
            Model::D40 | Model::D50 => Soc::Bcm11170,
            Model::D45 | Model::D70 => Soc::Bcm11109,
            Model::D60 => Soc::Bcm11189,
            Model::D62 | Model::D65 => Soc::Bcm11188,
            Model::D80 => Soc::Imx6DualLite,
            Model::B10 | Model::B20 | Model::B30 => Soc::Dvf9918,
            Model::Vvx101
            | Model::Vvx150
            | Model::Vvx201
            | Model::Vvx250
            | Model::Vvx300
            | Model::Vvx301
            | Model::Vvx310
            | Model::Vvx311
            | Model::Vvx350
            | Model::Vvx400
            | Model::Vvx401
            | Model::Vvx410
            | Model::Vvx411
            | Model::Vvx450
            | Model::Vvx500
            | Model::Vvx600 => Soc::Bcm11186,
            Model::T53
            | Model::T53C
            | Model::T53W
            | Model::T54
            | Model::T54W
            | Model::T57
            | Model::T57W => Soc::Rk3308,
            Model::Ht502 | Model::Ht503 | Model::Gxw4004 | Model::Gxw4008 => Soc::Adm5120,
        }
    }

    /// True for a color panel (XRGB8888, or RGB565 on the VVX); false for
    /// gray (R8) and one bit a pixel.
    pub const fn is_color(self) -> bool {
        matches!(
            self.skin(),
            Some(Skin::Color | Skin::Touch | Skin::SmallColor)
        )
    }

    /// True for the model whose screen is a touchscreen, and which has no
    /// keys: the D80.
    pub const fn is_touch(self) -> bool {
        matches!(self.skin(), Some(Skin::Touch))
    }

    /// The screen is a touchscreen, which the UI is used through: the D80,
    /// the VVX 500 and 600, whose only keys are the dial pad, the volume
    /// keys, Home, and the audio keys, and the T57 and T57W, which have
    /// Hold, Transfer, Redial, and Messages keys instead of Home.
    pub const fn touchscreen(self) -> bool {
        self.is_touch() || self.t57_series() || matches!(self, Model::Vvx500 | Model::Vvx600)
    }

    /// Main display size; 0 by 0 without a screen.
    pub const fn main_screen(self) -> Size {
        if self.vvx300_series() {
            return Size::new(208, 104);
        }
        if self.t53_gray() {
            return Size::new(360, 160);
        }
        if matches!(self, Model::T53C) {
            return Size::new(480, 320);
        }
        if self.t57_series() {
            return Size::new(800, 480);
        }
        match self.skin() {
            Some(Skin::SmallGray) => Size::new(240, 120),
            Some(Skin::LargeGray) => Size::new(320, 160),
            Some(Skin::Color) => Size::new(480, 272),
            Some(Skin::Touch) => Size::new(800, 1280),
            Some(Skin::Mono) => Size::new(132, 64),
            Some(Skin::SmallColor) => Size::new(320, 240),
            None => Size::new(0, 0),
        }
    }

    /// The D70's rapid-dial side display.
    pub const fn side_screen(self) -> Option<Size> {
        match self {
            Model::D70 => Some(Size::new(113, 357)),
            _ => None,
        }
    }

    /// Height of the softkey bar at the bottom of the main screen.  On a
    /// touchscreen: of one row of softkey buttons, stock's on the VVX 500
    /// and 600.
    pub const fn softkey_bar_height(self) -> u16 {
        match self {
            _ if self.vvx300_series() => return 16,
            Model::Vvx500 => return 40,
            Model::Vvx600 => return 36,
            _ if self.t57_series() => return 64,
            _ => {}
        }
        match self.skin() {
            Some(Skin::SmallGray) => 18,
            Some(Skin::LargeGray) => 20,
            Some(Skin::Color) => 29,
            Some(Skin::Touch) => 120,
            Some(Skin::Mono) => 8,
            Some(Skin::SmallColor) => 24,
            None => 0,
        }
    }

    /// The area apps lay out in (main screen minus the softkey bar).
    pub const fn app_content_area(self) -> Size {
        let s = self.main_screen();
        Size::new(s.width, s.height - self.softkey_bar_height())
    }

    /// Number of line keys beside the screen.  The D80, the VVX 500 and
    /// 600, the T57 and T57W, and the adapters have none.  The VVX 400 series
    /// and the VVX 450 have six on each side of the screen, the T54 and T54W
    /// five, and the T53, T53C, and T53W four.  The VVX 250 and 350 have
    /// theirs left of the screen.
    pub const fn line_keys(self) -> u8 {
        match self {
            Model::D40 | Model::D45 | Model::D60 | Model::D62 | Model::B10 | Model::B20 => 2,
            Model::Vvx101 | Model::Vvx150 | Model::Vvx201 => 2,
            Model::D50 | Model::B30 => 4,
            Model::D65 | Model::D70 => 6,
            Model::Vvx300 | Model::Vvx301 | Model::Vvx310 | Model::Vvx311 => 6,
            Model::Vvx400 | Model::Vvx401 | Model::Vvx410 | Model::Vvx411 => 12,
            Model::Vvx250 => 4,
            Model::Vvx350 => 6,
            Model::Vvx450 => 12,
            Model::T53 | Model::T53C | Model::T53W => 8,
            Model::T54 | Model::T54W => 10,
            Model::D80 | Model::Vvx500 | Model::Vvx600 | Model::T57 | Model::T57W => 0,
            Model::Ht502 | Model::Ht503 | Model::Gxw4004 | Model::Gxw4008 => 0,
        }
    }

    /// Number of lines the screen shows: one beside each line key, and on
    /// the D80, the VVX 500 and 600, and the T57 and T57W, which have no line
    /// keys, the lines drawn on the screen (touching one does what the line
    /// key of a model that has it does: [`crate::Key::Line`]).  The call
    /// core's key table ([`crate::Keys::line_keys`]) has this many positions.
    /// On an adapter: its FXS ports.
    ///
    /// The D80's number is a choice, not a fact of the hardware, and is to
    /// be settled with the hardware.  The Edge B's line keys page through
    /// eight lines ([`Model::line_pages`]).  The VVX 500 and 600 have
    /// stock's first page of lines, four, and the T57 and T57W have ten.
    pub const fn lines(self) -> u8 {
        match self {
            Model::D80 => 6,
            Model::Vvx500 | Model::Vvx600 => 4,
            Model::T57 | Model::T57W => 10,
            Model::B10 | Model::B20 | Model::B30 => 8,
            Model::Ht502 => 2,
            Model::Ht503 => 1,
            Model::Gxw4004 => 4,
            Model::Gxw4008 => 8,
            _ => self.line_keys(),
        }
    }

    /// Pages of lines the line keys show, turned by the Left and Right keys:
    /// on the Edge B, each page is as many lines as it has line keys.  1 on
    /// the other models.
    pub const fn line_pages(self) -> u8 {
        match self.family() {
            Family::EdgeB => self.lines() / self.line_keys(),
            _ => 1,
        }
    }

    /// Number of lines the screen shows at a time ([`Model::line_pages`]).
    pub const fn lines_per_page(self) -> u8 {
        self.lines() / self.line_pages()
    }

    /// Number of SIP accounts the factory layer allows.
    pub const fn max_accounts(self) -> u8 {
        self.lines()
    }

    /// Dedicated BLF/rapid-dial keys (D50 and D70 have ten).
    pub const fn blf_keys(self) -> u8 {
        match self {
            Model::D50 | Model::D70 => 10,
            _ => 0,
        }
    }

    /// The Menu key ([`crate::Key::Menu`]) is a Home key, which goes to the
    /// idle screen: the Edge B series' and the VVX series'.
    pub const fn menu_key_is_home(self) -> bool {
        matches!(self.family(), Family::EdgeB | Family::Vvx)
    }

    /// The softkeys' More is a key of its own, the Edge B series' •••
    /// ([`crate::Key::BlfPageRight`]): the key turns the softkeys four at a
    /// time, and no softkey is More.
    pub const fn has_more_key(self) -> bool {
        matches!(self.family(), Family::EdgeB)
    }

    /// Pages of rapid-dial positions (D70: ten pages on the side LCD; D65
    /// pages its line keys).
    pub const fn blf_pages(self) -> u8 {
        match self {
            Model::D70 => 10,
            Model::D65 => 20,
            Model::D50 => 1,
            _ => 0,
        }
    }

    /// Line lamps present in the model's lamp table (each is red + green).
    pub const fn line_lamps(self) -> u8 {
        match self {
            Model::D40 | Model::D45 | Model::B10 | Model::B20 => 2,
            Model::Vvx101 | Model::Vvx150 | Model::Vvx201 => 2,
            Model::D50 | Model::B30 => 4,
            Model::D70 => 6,
            Model::Vvx300 | Model::Vvx301 | Model::Vvx310 | Model::Vvx311 => 6,
            Model::Vvx400 | Model::Vvx401 | Model::Vvx410 | Model::Vvx411 => 12,
            Model::Vvx250 => 4,
            Model::Vvx350 => 6,
            Model::Vvx450 => 12,
            Model::T53 | Model::T53C | Model::T53W => 8,
            Model::T54 | Model::T54W => 10,
            // The D6x table lists six; a D60 has fewer fitted.
            Model::D60 | Model::D62 | Model::D65 => 6,
            // The D80 has no line keys, so no line lamps.  Its lamps are a
            // red and a green LED (by the stock kernel's board file),
            // whose functions are not yet known.
            Model::D80 => 0,
            // Drawn on the screen.
            Model::Vvx500 | Model::Vvx600 | Model::T57 | Model::T57W => 0,
            Model::Ht502 | Model::Ht503 | Model::Gxw4004 | Model::Gxw4008 => 0,
        }
    }

    /// BLF key lamps.
    pub const fn blf_lamps(self) -> u8 {
        self.blf_keys()
    }

    /// Hold and Transfer keys: on every model with keys but the VVX 101,
    /// 201, 500, and 600, and the T53, T53C, and T53W, which hold and
    /// transfer on softkeys.
    pub const fn has_hold_keys(self) -> bool {
        matches!(
            self.skin(),
            Some(Skin::SmallGray | Skin::LargeGray | Skin::Color | Skin::Mono | Skin::SmallColor)
        ) && !matches!(
            self,
            Model::Vvx101
                | Model::Vvx201
                | Model::Vvx500
                | Model::Vvx600
                | Model::T53
                | Model::T53C
                | Model::T53W
        )
    }

    pub const fn has_conference_key(self) -> bool {
        matches!(self, Model::D50 | Model::D70)
    }

    /// The X key ([`crate::Key::Cancel`]), or a Back key in its place: the
    /// Edge B's, and the VVX 150's, 250's, 350's, and 450's.  The rest of
    /// the VVX series has none, nor does any VVX have a Redial, Conference,
    /// or Info key: Back on a softkey is the way out wherever the X key
    /// would be.  The T57 and T57W have none, and are touched instead.
    pub const fn has_cancel_key(self) -> bool {
        matches!(self, Model::Vvx150)
            || self.vvx_x50()
            || !(self.t57_series()
                || matches!(self.family(), Family::Vvx | Family::Touch | Family::Ata))
    }

    pub const fn gigabit(self) -> bool {
        // The D80: its switch is a gigabit one (an RTL8363NB), and it
        // links at 1000/Full on its LAN port, under stock 1_12_13 and
        // under a mainline kernel.
        matches!(self.family(), Family::T5x)
            || matches!(
                self,
                Model::D45
                    | Model::D70
                    | Model::D62
                    | Model::D65
                    | Model::D80
                    | Model::B30
                    | Model::Vvx310
                    | Model::Vvx311
                    | Model::Vvx410
                    | Model::Vvx411
                    | Model::Vvx250
                    | Model::Vvx350
                    | Model::Vvx450
                    | Model::Vvx500
                    | Model::Vvx600
            )
    }

    /// Built-in Bluetooth.
    pub const fn bluetooth(self) -> bool {
        // The D80: an AP6212 Wi-Fi and Bluetooth module is on its board
        // (HCI on UART4), and on the hardware a scan with it finds
        // devices.  The VVX 600: a TI controller on UART B.
        matches!(
            self,
            Model::D65 | Model::D80 | Model::Vvx600 | Model::T53W | Model::T54W | Model::T57W
        )
    }

    /// Takes a USB Bluetooth dongle, Yealink's BT40 to BT42.
    pub const fn bluetooth_dongle(self) -> bool {
        matches!(self.family(), Family::T5x) && !self.bluetooth()
    }

    /// Can have Bluetooth: built in, or through a dongle.
    pub const fn any_bluetooth(self) -> bool {
        self.bluetooth() || self.bluetooth_dongle()
    }

    /// Wi-Fi through the kernel's driver: the D80's, T53W's, T54W's, and
    /// T57W's, built in, on the VVX 250, 350, 401, 411, 450, 500, and 600,
    /// an RTL8821AU adapter on a USB port, and on the rest of the T5x
    /// series, Yealink's WF40 or WF50 dongle.
    pub const fn wifi(self) -> bool {
        // The D80: an AP6212.  The D65's BCM43341 is out of reach: the
        // BCM11188 has no working SDIO controller.
        self.vvx_x50()
            || matches!(self.family(), Family::T5x)
            || matches!(
                self,
                Model::D80 | Model::Vvx401 | Model::Vvx411 | Model::Vvx500 | Model::Vvx600
            )
    }

    /// An EHS headset adapter on a serial port (`/dev/ttyAMA0` on the VVX
    /// series).  The Edge B's electronic hook switch is a separate input,
    /// which only asks to answer or hang up.
    pub const fn serial_ehs(self) -> bool {
        matches!(
            self.family(),
            Family::Old | Family::New | Family::Touch | Family::Vvx
        )
    }

    /// Takes a serial Wi-Fi adapter (an ESP32-C3) on the EHS header.
    pub const fn wifi_adapter(self) -> bool {
        matches!(self.family(), Family::Old | Family::New)
    }

    /// Can have Wi-Fi: built in, or through an adapter.
    pub const fn any_wifi(self) -> bool {
        self.wifi() || self.wifi_adapter()
    }

    /// EXP100/EXP150 expansion modules (new family).
    pub const fn expansion_modules(self) -> bool {
        matches!(self.family(), Family::New)
    }

    /// Native sample rate of the audio front end, in Hz.
    pub const fn audio_rate(self) -> u32 {
        match self.family() {
            Family::Old => 16_000,
            Family::New => 32_000,
            // The D80's voice processor, a ZL38040, exchanges a call's
            // audio with the SoC at 16 kHz on every path: the stock
            // 1_12_13 kernel's codec tables set that rate, whatever rate
            // is asked for.  So it was heard on the hardware: a tone at
            // 16 kHz played on the speaker and was recorded by its
            // microphone.
            Family::Touch => 16_000,
            Family::Ata => 8_000,
            // The DVF9918's voice DAIs run at 16 kHz.
            Family::EdgeB => 16_000,
            Family::T5x => 16_000,
            Family::Vvx => match self.vvx_voice() {
                Some(v) => v.rate,
                None => 16_000,
            },
        }
    }

    /// How the stock application drives a VVX's voice DSP and codec.
    pub const fn vvx_voice(self) -> Option<&'static VvxVoice> {
        use crate::vvx_voice::*;
        Some(match self {
            Model::Vvx101 => &VVX101,
            Model::Vvx150 => &VVX150,
            Model::Vvx201 => &VVX201,
            Model::Vvx250 => &VVX250,
            Model::Vvx300 => &VVX300,
            Model::Vvx301 | Model::Vvx311 => &VVX301,
            Model::Vvx310 => &VVX310,
            Model::Vvx350 => &VVX350,
            Model::Vvx400 => &VVX400,
            Model::Vvx401 | Model::Vvx411 => &VVX401,
            Model::Vvx410 => &VVX410,
            Model::Vvx450 => &VVX450,
            Model::Vvx500 => &VVX500,
            Model::Vvx600 => &VVX600,
            _ => return None,
        })
    }

    /// Highest backlight level.
    pub const fn backlight_max(self) -> u8 {
        match self.family() {
            Family::Old => 31,
            Family::New => 32,
            // The D80's PWM backlight: `max_brightness` is 248 in the
            // stock kernel's platform data.
            Family::Touch => 248,
            Family::Ata => 0,
            // The DVF9A's PWM output.
            Family::EdgeB => 255,
            // Stock's levels, the same on every model.
            Family::Vvx => 32,
            Family::T5x => 10,
        }
    }

    /// Installed RAM in MiB.
    pub const fn ram_mib(self) -> u16 {
        match self {
            Model::D40 | Model::D45 | Model::D50 | Model::D60 => 128,
            Model::D62 | Model::D65 | Model::D70 => 256,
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
            | Model::Vvx411 => 256,
            Model::Vvx250 | Model::Vvx350 | Model::Vvx450 | Model::Vvx500 | Model::Vvx600 => 256,
            // The D80: two 4 Gbit DDR3 packages on its board, and stock
            // U-Boot reports `DRAM: 1 GB`.
            Model::D80 => 1024,
            Model::B10 | Model::B20 | Model::B30 => 64,
            Model::T53
            | Model::T53C
            | Model::T53W
            | Model::T54
            | Model::T54W
            | Model::T57
            | Model::T57W => 64,
            Model::Ht502 | Model::Ht503 | Model::Gxw4004 | Model::Gxw4008 => 16,
        }
    }

    /// `Digium <model> <version>`: the shape DPMA and Asterisk's
    /// `digium_presence` supplement depend on.
    pub fn user_agent(self, version: &crate::FirmwareVersion) -> String {
        format!("Digium {} {}", self.name(), version.underscored())
    }
}

/// The device's hostname, e.g., `d60-000FD3010203`.
pub fn hostname(model: &str, mac: [u8; 6]) -> String {
    let [a, b, c, d, e, f] = mac;
    let mut name = format!("{model}-{a:02X}{b:02X}{c:02X}{d:02X}{e:02X}{f:02X}");
    name[..model.len()].make_ascii_lowercase();
    name
}

impl fmt::Display for Model {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

impl FromStr for Model {
    type Err = UnknownModel;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let t = s.trim();
        Model::ALL
            .into_iter()
            .find(|m| m.name().eq_ignore_ascii_case(t))
            .ok_or_else(|| UnknownModel(s.to_string()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cmdline() {
        let c = "console=ttyAMA0,115200n8 vmalloc=256m  digium_board=D60 digium_boot_rev=3 root=/dev/mtdblock7";
        assert_eq!(Model::from_cmdline(c), Some(Model::D60));
        assert_eq!(Model::from_cmdline("root=/dev/sda"), None);
        assert_eq!(Model::from_compatible("digium,d70\0"), Some(Model::D70));
        assert_eq!(Model::from_compatible("poly,edge-b30"), Some(Model::B30));
        assert_eq!(Model::from_compatible("poly,b30"), None);
        assert_eq!(Model::from_compatible("poly,vvx410"), Some(Model::Vvx410));
        assert_eq!(Model::from_compatible("poly,vvx-phone-audio"), None);
        assert_eq!(Model::from_compatible("yealink,t54w"), Some(Model::T54W));
    }

    #[test]
    fn edge_b_mfd() {
        assert_eq!(Model::from_edge_b_mfd(b"MJ1"), Some(Model::B10));
        assert_eq!(Model::from_edge_b_mfd(b"MJ1P\0\xff\xff"), Some(Model::B20));
        assert_eq!(Model::from_edge_b_mfd(b"MJ1G\0"), Some(Model::B30));
        assert_eq!(Model::from_edge_b_mfd(b"MJ2G"), Some(Model::B30));
        assert_eq!(Model::from_edge_b_mfd(b"MJ2"), None);
        assert_eq!(Model::from_edge_b_mfd(b"\xff\xff\xff\xff"), None);
    }

    #[test]
    fn facts() {
        assert_eq!(Model::D40.app_content_area(), Size::new(240, 102));
        assert_eq!(Model::D70.app_content_area(), Size::new(320, 140));
        assert_eq!(Model::D60.app_content_area(), Size::new(480, 243));
        assert_eq!(Model::D50.max_accounts(), 4);
        assert_eq!(Model::D65.audio_rate(), 32_000);
        assert!(Model::D45.gigabit() && !Model::D40.gigabit());
        let d80 = Model::D80;
        assert_eq!(
            (
                d80.soc(),
                d80.ram_mib(),
                d80.audio_rate(),
                d80.backlight_max()
            ),
            (Soc::Imx6DualLite, 1024, 16_000, 248)
        );
        assert!(d80.gigabit() && d80.bluetooth());
        assert_eq!(Model::Vvx300.app_content_area(), Size::new(208, 88));
        assert_eq!(Model::Vvx400.app_content_area(), Size::new(320, 216));
        assert_eq!(Model::Vvx400.lines_per_page(), 12);
        assert_eq!(Model::T53W.app_content_area(), Size::new(360, 140));
        assert_eq!(Model::T57W.app_content_area(), Size::new(800, 416));
        for m in Model::ALL {
            assert_eq!(m.name().parse::<Model>().unwrap(), m);
        }
    }
}
