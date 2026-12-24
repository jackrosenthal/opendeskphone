//! Backlight, contrast, and lamps through sysfs class devices.

use super::sys::*;
use crate::*;
use std::fs::File;
use std::io::Write;
use std::path::{Path, PathBuf};

/// Name the gray-LCD driver gives the D70 side display's backlight.
const SIDE_BACKLIGHT: &str = "digium-dss";

fn class_entries(class: &str) -> Vec<PathBuf> {
    dir_entries(&Path::new("/sys/class").join(class))
}

fn dir_entries(dir: &Path) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = std::fs::read_dir(dir)
        .map(|d| d.filter_map(|e| e.ok()).map(|e| e.path()).collect())
        .unwrap_or_default();
    v.sort();
    v
}

fn file_name(p: &Path) -> &str {
    p.file_name().and_then(|n| n.to_str()).unwrap_or("")
}

/// Backlight class and LCD class (contrast) devices.
pub struct SysBacklight {
    model: Model,
    main_bl: Option<PathBuf>,
    side_bl: Option<PathBuf>,
    main_lcd: Option<PathBuf>,
    side_lcd: Option<PathBuf>,
}

/// The stock level-to-value contrast table: the first raw value, and the
/// raw step over the level step.
///
/// The stock phone application (`lcd_set_contrast` in `/app/bin/phone`)
/// indexes an eleven-entry table with the `contrast` setting and hands the
/// entry to the panel driver as the raw controller value: 240, 242, ... 260
/// on the D40, D45, and D50 (of 0..=511), 324, 328, ... 364 on the D70's
/// main panel, and 120, 122, ... 140 on the D70's side display (of
/// 0..=255).  The usable window is that narrow: far below it the glass
/// shows nothing at all, far above it everything is dark.
///
/// The Edge B's stock firmware sets the ST7567's electronic volume (of 0..=63)
/// at boot from 42 to 53, 50 by default; its levels here are 45 to 55, with
/// 50 at level 5.  The VVX 101's, 150's, and 201's stock kernel sets the
/// same chip's electronic volume to 25 and never changes the value; its
/// levels here are 20 to 30, with 25 at level 5.
///
/// The VVX 300 series' stock application (`drvLcdContrastSet` in `polyapp`) sets
/// the UC1698's VBIAS potentiometer (of 0..=255) to 0x34 plus half the level
/// (0..=32): 52 to 68.
///
/// The T53's driver takes stock's levels, 1 to 10 with 6 by default, and adds
/// a level 0 below.
const fn contrast_table(model: Model, screen: Screen) -> (u32, u32, u32) {
    match (model, screen) {
        (Model::B10 | Model::B20 | Model::B30, _) => (45, 1, 1),
        (m, _) if m.vvx_entry() => (20, 1, 1),
        (Model::D70, Screen::Side) => (120, 2, 1),
        (Model::D70, Screen::Main) => (324, 4, 1),
        (m, _) if m.vvx300_series() => (0x34, 1, 2),
        (m, _) if m.t53_gray() => (0, 1, 1),
        _ => (240, 2, 1),
    }
}

/// The raw controller value for a contrast level, up to
/// [`contrast_max`].
pub const fn contrast_raw(model: Model, screen: Screen, level: u8) -> u32 {
    let (first, step, per) = contrast_table(model, screen);
    let max = contrast_max(model);
    let level = if level > max { max } else { level };
    first + step * level as u32 / per
}

/// The contrast level nearest to a raw controller value.
pub const fn contrast_level(model: Model, screen: Screen, raw: u32) -> u8 {
    let (first, step, per) = contrast_table(model, screen);
    let level = (raw.saturating_sub(first) * per + step / 2) / step;
    let max = contrast_max(model) as u32;
    if level > max { max as u8 } else { level as u8 }
}

impl SysBacklight {
    pub fn open(model: Model) -> Result<SysBacklight> {
        let bls = class_entries("backlight");
        let lcds = class_entries("lcd");
        let b = SysBacklight {
            model,
            main_bl: bls.iter().find(|p| file_name(p) != SIDE_BACKLIGHT).cloned(),
            side_bl: bls.iter().find(|p| file_name(p) == SIDE_BACKLIGHT).cloned(),
            main_lcd: lcds
                .iter()
                .find(|p| !file_name(p).ends_with("-dss"))
                .cloned(),
            side_lcd: lcds
                .iter()
                .find(|p| file_name(p).ends_with("-dss"))
                .cloned(),
        };
        if b.main_bl.is_none() {
            return Err(HalError::Unavailable("no backlight class device".into()));
        }
        Ok(b)
    }

    fn bl(&self, screen: Screen) -> Result<&Path> {
        match screen {
            Screen::Main => self.main_bl.as_deref(),
            Screen::Side => self.side_bl.as_deref(),
        }
        .ok_or(HalError::Unsupported("no backlight for that screen"))
    }

    fn lcd(&self, screen: Screen) -> Result<&Path> {
        match screen {
            Screen::Main => self.main_lcd.as_deref(),
            Screen::Side => self.side_lcd.as_deref(),
        }
        .ok_or(HalError::Unsupported("no contrast control for that screen"))
    }
}

fn write_value(path: &Path, v: u32) -> Result<()> {
    std::fs::write(path, v.to_string()).map_err(|e| HalError::io(path.display().to_string(), e))
}

impl Backlight for SysBacklight {
    fn max_brightness(&self, screen: Screen) -> u8 {
        match self.bl(screen) {
            Ok(p) => read_u32(&p.join("max_brightness"))
                .map(|v| v.min(255) as u8)
                .unwrap_or(0),
            Err(_) => 0,
        }
    }

    fn brightness(&self, screen: Screen) -> Result<u8> {
        let p = self.bl(screen)?.join("brightness");
        read_u32(&p)
            .map(|v| v.min(255) as u8)
            .map_err(|e| HalError::io(p.display().to_string(), e))
    }

    fn set_brightness(&mut self, screen: Screen, level: u8) -> Result<()> {
        let dir = self.bl(screen)?;
        let max = self.max_brightness(screen);
        let level = level.min(max);
        // Only the level is written, never `bl_power`: the kernel switches
        // a backlight on and off with its panel (the panel bridge of the
        // color panel and the gray driver both call `backlight_enable` when
        // the CRTC is enabled and `backlight_disable` when it is disabled),
        // so a level set while the panel is off takes effect when the panel
        // comes on, and forcing the power on here would light a panel that
        // shows nothing yet.  Level 0 is dark in both backlight drivers.
        write_value(&dir.join("brightness"), level as u32)
    }

    /// Contrast is the stock setting's level, mapped to the raw controller
    /// value by the stock tables (see [`contrast_raw`]).
    fn max_contrast(&self, screen: Screen) -> u8 {
        if self.lcd(screen).is_ok() {
            contrast_max(self.model)
        } else {
            0
        }
    }

    fn contrast(&self, screen: Screen) -> Result<u8> {
        let p = self.lcd(screen)?.join("contrast");
        let raw = read_u32(&p).map_err(|e| HalError::io(p.display().to_string(), e))?;
        Ok(contrast_level(self.model, screen, raw))
    }

    fn set_contrast(&mut self, screen: Screen, level: u8) -> Result<()> {
        let raw = contrast_raw(self.model, screen, level);
        write_value(&self.lcd(screen)?.join("contrast"), raw)
    }
}

impl SysBacklight {
    /// The model this was opened for.
    pub fn model(&self) -> Model {
        self.model
    }
}

/// One LED of a lamp.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Led {
    Red,
    Green,
    /// An LED without a color in its name.
    Any,
}

/// Parses an LED class name of the port's devicetrees:
/// `[<color>]:<function>[-<n>]`, e.g., `green:line-0`, `red:mail`, or
/// `:line-0` for an LED without a color in its name.
///
/// The D80 has one lamp, a red and a green LED that its devicetree names
/// `status`.  It is taken for the message lamp, the one lamp of the other
/// models that is not a key's: what stock shows on it is not known.  The
/// Edge B's `status` LED, its lightbar, is the message lamp too.
pub(crate) fn parse_led_name(name: &str) -> Option<(Lamp, Led)> {
    let (color, func) = name.split_once(':')?;
    let led = match color {
        "red" => Led::Red,
        "green" => Led::Green,
        "" => Led::Any,
        _ => return None,
    };
    let (func, n) = match func.rsplit_once('-') {
        Some((f, n)) if n.bytes().all(|b| b.is_ascii_digit()) && !n.is_empty() => {
            (f, n.parse::<u8>().ok())
        }
        _ => (func, None),
    };
    let lamp = match (func, n) {
        ("line", Some(n)) => Lamp::Line(n),
        ("blf", Some(n)) => Lamp::Blf(n),
        ("mail" | "status", _) => Lamp::Message,
        ("mute", _) => Lamp::Mute,
        ("headset", _) => Lamp::Headset,
        ("speaker", _) => Lamp::Speaker,
        _ => return None,
    };
    Some((lamp, led))
}

struct SysLamp {
    lamp: Lamp,
    red: Option<File>,
    green: Option<File>,
    /// The lamp's only LED, lit for every color.
    any: Option<File>,
}

/// LED class lamps.
pub struct SysLamps {
    lamps: Vec<SysLamp>,
}

impl SysLamps {
    pub fn open() -> Result<SysLamps> {
        Self::open_in(Path::new("/sys/class/leds"))
    }

    /// The lamps of the LED class devices in `leds`.
    fn open_in(leds: &Path) -> Result<SysLamps> {
        let mut lamps: Vec<SysLamp> = Vec::new();
        for dir in dir_entries(leds) {
            let Some((lamp, led)) = parse_led_name(file_name(&dir)) else {
                continue;
            };
            let Ok(f) = std::fs::OpenOptions::new()
                .write(true)
                .open(dir.join("brightness"))
            else {
                continue;
            };
            let idx = match lamps.iter().position(|l| l.lamp == lamp) {
                Some(i) => i,
                None => {
                    lamps.push(SysLamp {
                        lamp,
                        red: None,
                        green: None,
                        any: None,
                    });
                    lamps.len() - 1
                }
            };
            let slot = match led {
                Led::Red => &mut lamps[idx].red,
                Led::Green => &mut lamps[idx].green,
                Led::Any => &mut lamps[idx].any,
            };
            *slot = Some(f);
        }
        // A lamp of one LED shows every color, such as the Edge B's red
        // lightbar for a green lamp.
        for l in &mut lamps {
            if l.any.is_none() && (l.red.is_none() || l.green.is_none()) {
                l.any = l.red.take().or(l.green.take());
            }
        }
        if lamps.is_empty() {
            return Err(HalError::Unavailable(
                "no phone lamps under /sys/class/leds".into(),
            ));
        }
        lamps.sort_by_key(|l| l.lamp);
        Ok(SysLamps { lamps })
    }
}

fn led_write(f: &mut Option<File>, on: bool) -> Result<()> {
    if let Some(f) = f {
        // The LED core clamps to max_brightness; these lamps are on/off.
        f.write_all(if on { b"255" } else { b"0" })
            .map_err(|e| HalError::io("LED brightness", e))?;
    }
    Ok(())
}

impl Lamps for SysLamps {
    fn lamps(&self) -> Vec<Lamp> {
        self.lamps.iter().map(|l| l.lamp).collect()
    }

    fn set(&mut self, lamp: Lamp, color: LampColor) -> Result<()> {
        let Some(l) = self.lamps.iter_mut().find(|l| l.lamp == lamp) else {
            return Ok(());
        };
        let (red, green) = match color {
            LampColor::Off => (false, false),
            LampColor::Red => (true, false),
            LampColor::Green => (false, true),
            LampColor::Amber => (true, true),
        };
        led_write(&mut l.red, red)?;
        led_write(&mut l.green, green)?;
        led_write(&mut l.any, red || green)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The stock tables, as read from `/app/bin/phone` of 2_9_26.
    #[test]
    fn contrast_levels_follow_the_stock_tables() {
        let small: Vec<u32> = (0..=10)
            .map(|l| contrast_raw(Model::D40, Screen::Main, l))
            .collect();
        assert_eq!(
            small,
            [240, 242, 244, 246, 248, 250, 252, 254, 256, 258, 260]
        );
        for m in [Model::D45, Model::D50] {
            assert_eq!(contrast_raw(m, Screen::Main, 5), 250);
        }
        let large: Vec<u32> = (0..=10)
            .map(|l| contrast_raw(Model::D70, Screen::Main, l))
            .collect();
        assert_eq!(
            large,
            [324, 328, 332, 336, 340, 344, 348, 352, 356, 360, 364]
        );
        let side: Vec<u32> = (0..=10)
            .map(|l| contrast_raw(Model::D70, Screen::Side, l))
            .collect();
        assert_eq!(
            side,
            [120, 122, 124, 126, 128, 130, 132, 134, 136, 138, 140]
        );
        // Above the scale is the top of the scale, never a larger raw value.
        assert_eq!(contrast_raw(Model::D40, Screen::Main, 200), 260);
        // The VVX 300's two levels to a step, from 0x34 at level 0 to 0x44
        // at level 32, with stock's default level, 12, at 0x3a.
        let vvx: Vec<u32> = [0, 1, 2, 12, 31, 32, 33]
            .map(|l| contrast_raw(Model::Vvx300, Screen::Main, l))
            .into();
        assert_eq!(vvx, [0x34, 0x34, 0x35, 0x3a, 0x43, 0x44, 0x44]);
        assert_eq!(contrast_level(Model::Vvx310, Screen::Main, 0x3a), 12);
        assert_eq!(contrast_level(Model::Vvx310, Screen::Main, 0xff), 32);
        // Stock's electronic volume at level 5.
        assert_eq!(contrast_raw(Model::Vvx150, Screen::Main, 5), 25);
    }

    #[test]
    fn contrast_levels_read_back() {
        for (m, s) in [
            (Model::D40, Screen::Main),
            (Model::D70, Screen::Main),
            (Model::D70, Screen::Side),
            (Model::T53W, Screen::Main),
        ] {
            for l in 0..=10 {
                assert_eq!(contrast_level(m, s, contrast_raw(m, s, l)), l);
            }
            assert_eq!(contrast_level(m, s, 0), 0);
            assert_eq!(contrast_level(m, s, 511), 10);
        }
        // The driver's power-on values: the top of the small scale, and the
        // middle of the D70's two.
        assert_eq!(contrast_level(Model::D40, Screen::Main, 260), 10);
        assert_eq!(contrast_level(Model::D70, Screen::Main, 344), 5);
        assert_eq!(contrast_level(Model::D70, Screen::Side, 130), 5);
    }

    #[test]
    fn led_names() {
        let (red, green) = (Led::Red, Led::Green);
        assert_eq!(parse_led_name("green:line-0"), Some((Lamp::Line(0), green)));
        assert_eq!(parse_led_name("red:line-5"), Some((Lamp::Line(5), red)));
        assert_eq!(parse_led_name(":line-3"), Some((Lamp::Line(3), Led::Any)));
        assert_eq!(parse_led_name("red:blf-9"), Some((Lamp::Blf(9), red)));
        assert_eq!(parse_led_name("green:mail"), Some((Lamp::Message, green)));
        assert_eq!(parse_led_name("red:mute"), Some((Lamp::Mute, red)));
        assert_eq!(
            parse_led_name("green:headset"),
            Some((Lamp::Headset, green))
        );
        assert_eq!(parse_led_name("red:speaker"), Some((Lamp::Speaker, red)));
        assert_eq!(parse_led_name("red:status"), Some((Lamp::Message, red)));
        assert_eq!(parse_led_name("green:status"), Some((Lamp::Message, green)));
        assert_eq!(parse_led_name(":backlight-1"), None);
        assert_eq!(parse_led_name("mmc0::"), None);
        assert_eq!(parse_led_name("blue:line-0"), None);
        assert_eq!(parse_led_name("green:line"), None);
    }

    /// The VVX's LEDs: indicators without a color in their names, and a red
    /// and a green LED for each line key, both lit for amber.
    #[test]
    fn vvx_lamps() {
        let leds = tempfile::tempdir().unwrap();
        let names = [
            ":mail",
            ":mute",
            "red:line-10",
            "green:line-10",
            "red:line-11",
            "green:line-11",
        ];
        for name in names {
            std::fs::create_dir(leds.path().join(name)).unwrap();
            std::fs::write(leds.path().join(name).join("brightness"), "").unwrap();
        }
        let shown = |name: &str| {
            std::fs::read_to_string(leds.path().join(name).join("brightness")).unwrap()
        };
        let mut lamps = SysLamps::open_in(leds.path()).unwrap();
        assert_eq!(
            lamps.lamps(),
            [Lamp::Line(10), Lamp::Line(11), Lamp::Message, Lamp::Mute]
        );
        lamps.set(Lamp::Line(10), LampColor::Green).unwrap();
        lamps.set(Lamp::Line(11), LampColor::Amber).unwrap();
        lamps.set(Lamp::Message, LampColor::Red).unwrap();
        assert_eq!(shown("red:line-10"), "0");
        assert_eq!(shown("green:line-10"), "255");
        assert_eq!(shown("red:line-11"), "255");
        assert_eq!(shown("green:line-11"), "255");
        assert_eq!(shown(":mail"), "255");
        assert_eq!(shown(":mute"), "");
    }
}
