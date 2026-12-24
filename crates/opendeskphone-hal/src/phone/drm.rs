//! Displays through DRM/KMS dumb buffers (no libdrm).
//!
//! Color models: the PL111 scans out of the dumb buffer directly, in
//! RGB565 on the VVX 400 series and in XRGB8888 elsewhere.  Gray
//! models: the `digium-gray-lcd` driver pushes damage to the SPI panel on
//! `DIRTYFB`.  The D70 has two connector/CRTC pairs: 320x160 and 113x357.
//!
//! The D80's panel is mounted upside down: the first line of its
//! framebuffer is at the bottom of the screen as the phone is viewed, and
//! the kernel does not turn the picture.  So the frame the caller draws in
//! is a buffer of our own, the right way up, and a flush copies the damaged
//! parts into the framebuffer turned by 180 degrees.  The VVX 250's 240x320
//! panel shows a 320x240 picture the same way, turned by 270 degrees
//! ([`Turn::LeftUp`]).  The T5x's panels are turned as the connector's `panel
//! orientation` says, which the kernel takes from the devicetree.

use super::sys::*;
use crate::*;
use std::fs::File;
use std::os::fd::{AsRawFd, RawFd};
use std::path::PathBuf;

#[repr(C)]
#[derive(Default)]
pub(crate) struct DrmModeCardRes {
    fb_id_ptr: u64,
    crtc_id_ptr: u64,
    connector_id_ptr: u64,
    encoder_id_ptr: u64,
    count_fbs: u32,
    count_crtcs: u32,
    count_connectors: u32,
    count_encoders: u32,
    min_width: u32,
    max_width: u32,
    min_height: u32,
    max_height: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub(crate) struct DrmModeModeinfo {
    clock: u32,
    hdisplay: u16,
    hsync_start: u16,
    hsync_end: u16,
    htotal: u16,
    hskew: u16,
    vdisplay: u16,
    vsync_start: u16,
    vsync_end: u16,
    vtotal: u16,
    vscan: u16,
    vrefresh: u32,
    flags: u32,
    type_: u32,
    name: [u8; 32],
}

#[repr(C)]
#[derive(Default)]
pub(crate) struct DrmModeGetConnector {
    encoders_ptr: u64,
    modes_ptr: u64,
    props_ptr: u64,
    prop_values_ptr: u64,
    count_modes: u32,
    count_props: u32,
    count_encoders: u32,
    encoder_id: u32,
    connector_id: u32,
    connector_type: u32,
    connector_type_id: u32,
    connection: u32,
    mm_width: u32,
    mm_height: u32,
    subpixel: u32,
    pad: u32,
}

#[repr(C)]
#[derive(Default)]
pub(crate) struct DrmModeGetEncoder {
    encoder_id: u32,
    encoder_type: u32,
    crtc_id: u32,
    possible_crtcs: u32,
    possible_clones: u32,
}

#[repr(C)]
#[derive(Default)]
pub(crate) struct DrmModeCrtc {
    set_connectors_ptr: u64,
    count_connectors: u32,
    crtc_id: u32,
    fb_id: u32,
    x: u32,
    y: u32,
    gamma_size: u32,
    mode_valid: u32,
    mode: DrmModeModeinfo,
}

#[repr(C)]
#[derive(Default)]
pub(crate) struct DrmModeCreateDumb {
    height: u32,
    width: u32,
    bpp: u32,
    flags: u32,
    handle: u32,
    pitch: u32,
    size: u64,
}

#[repr(C)]
#[derive(Default)]
pub(crate) struct DrmModeMapDumb {
    handle: u32,
    pad: u32,
    offset: u64,
}

#[repr(C)]
#[derive(Default)]
pub(crate) struct DrmModeDestroyDumb {
    handle: u32,
}

#[repr(C)]
#[derive(Default)]
pub(crate) struct DrmModeFbCmd2 {
    fb_id: u32,
    width: u32,
    height: u32,
    pixel_format: u32,
    flags: u32,
    handles: [u32; 4],
    pitches: [u32; 4],
    offsets: [u32; 4],
    modifier: [u64; 4],
}

#[repr(C)]
#[derive(Default)]
pub(crate) struct DrmModeFbDirtyCmd {
    fb_id: u32,
    flags: u32,
    color: u32,
    num_clips: u32,
    clips_ptr: u64,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub(crate) struct DrmClipRect {
    x1: u16,
    y1: u16,
    x2: u16,
    y2: u16,
}

#[repr(C)]
#[derive(Default)]
pub(crate) struct DrmModeObjGetProperties {
    props_ptr: u64,
    prop_values_ptr: u64,
    count_props: u32,
    obj_id: u32,
    obj_type: u32,
}

#[repr(C)]
#[derive(Default)]
pub(crate) struct DrmModeGetProperty {
    values_ptr: u64,
    enum_blob_ptr: u64,
    prop_id: u32,
    flags: u32,
    name: [u8; 32],
    count_values: u32,
    count_enum_blobs: u32,
}

pub(crate) const DRM_IOCTL_SET_MASTER: u32 = io(b'd', 0x1e);
pub(crate) const DRM_IOCTL_MODE_GETRESOURCES: u32 = iowr::<DrmModeCardRes>(b'd', 0xa0);
pub(crate) const DRM_IOCTL_MODE_SETCRTC: u32 = iowr::<DrmModeCrtc>(b'd', 0xa2);
pub(crate) const DRM_IOCTL_MODE_GETENCODER: u32 = iowr::<DrmModeGetEncoder>(b'd', 0xa6);
pub(crate) const DRM_IOCTL_MODE_GETCONNECTOR: u32 = iowr::<DrmModeGetConnector>(b'd', 0xa7);
pub(crate) const DRM_IOCTL_MODE_GETPROPERTY: u32 = iowr::<DrmModeGetProperty>(b'd', 0xaa);
pub(crate) const DRM_IOCTL_MODE_RMFB: u32 = iowr::<u32>(b'd', 0xaf);
pub(crate) const DRM_IOCTL_MODE_DIRTYFB: u32 = iowr::<DrmModeFbDirtyCmd>(b'd', 0xb1);
pub(crate) const DRM_IOCTL_MODE_CREATE_DUMB: u32 = iowr::<DrmModeCreateDumb>(b'd', 0xb2);
pub(crate) const DRM_IOCTL_MODE_MAP_DUMB: u32 = iowr::<DrmModeMapDumb>(b'd', 0xb3);
pub(crate) const DRM_IOCTL_MODE_DESTROY_DUMB: u32 = iowr::<DrmModeDestroyDumb>(b'd', 0xb4);
pub(crate) const DRM_IOCTL_MODE_ADDFB2: u32 = iowr::<DrmModeFbCmd2>(b'd', 0xb8);

pub(crate) const DRM_IOCTL_MODE_OBJ_GETPROPERTIES: u32 =
    iowr::<DrmModeObjGetProperties>(b'd', 0xb9);

const DRM_MODE_CONNECTED: u32 = 1;
const DRM_MODE_OBJECT_CONNECTOR: u32 = 0xc0c0_c0c0;
const DRM_MODE_PANEL_ORIENTATION_BOTTOM_UP: u64 = 1;
const DRM_MODE_PANEL_ORIENTATION_LEFT_UP: u64 = 2;
const DRM_MODE_FB_DIRTY_MAX_CLIPS: usize = 256;

const fn fourcc(a: u8, b: u8, c: u8, d: u8) -> u32 {
    a as u32 | (b as u32) << 8 | (c as u32) << 16 | (d as u32) << 24
}
pub(crate) const DRM_FORMAT_XRGB8888: u32 = fourcc(b'X', b'R', b'2', b'4');
pub(crate) const DRM_FORMAT_RGB565: u32 = fourcc(b'R', b'G', b'1', b'6');
pub(crate) const DRM_FORMAT_R8: u32 = fourcc(b'R', b'8', b' ', b' ');

fn drm_format(f: PixelFormat) -> (u32, u32) {
    match f {
        PixelFormat::Xrgb8888 => (DRM_FORMAT_XRGB8888, 32),
        PixelFormat::Rgb565 => (DRM_FORMAT_RGB565, 16),
        PixelFormat::R8 => (DRM_FORMAT_R8, 8),
    }
}

struct DrmScreen {
    screen: Screen,
    info: FrameInfo,
    crtc_id: u32,
    connector_id: u32,
    fb_id: u32,
    handle: u32,
    map: *mut u8,
    map_len: usize,
    mode: DrmModeModeinfo,
    dirty_ok: bool,
    /// The CRTC shows this screen's framebuffer (`set_power`).
    on: bool,
    /// How the panel is turned from the picture, and the frame the caller
    /// draws in on a turned panel: the picture the right way up,
    /// `info.len()` bytes.  The framebuffer gets it turned, on a flush.
    upright: Option<(Turn, Vec<u8>)>,
    /// Bytes per row of the framebuffer (`info.stride` is the caller's
    /// frame's).
    fb_stride: usize,
}

/// How a panel's framebuffer is turned from the picture as the phone is
/// viewed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Turn {
    /// By 180 degrees, in a framebuffer of the picture's size: the pixel at
    /// (x, y) is at (width - 1 - x, height - 1 - y).
    Half,
    /// By 270 degrees, in a framebuffer as tall as the picture is wide, its
    /// left side up (DRM's `LEFT_UP`, a device tree's `rotation = <270>`):
    /// the pixel at (x, y) is at (y, width - 1 - x).
    LeftUp,
}

impl Turn {
    /// The turn of one of a model's panels.
    pub(crate) fn of(model: Model, screen: Screen) -> Option<Turn> {
        match screen {
            Screen::Main if model.family() == Family::T5x => cards()
                .filter_map(|path| open_rw(&path, 0).ok())
                .find_map(|card| panel_orientation(card.as_raw_fd()))
                .and_then(Turn::from_orientation),
            Screen::Main if model.is_touch() => Some(Turn::Half),
            Screen::Main if model.main_panel_turned() => Some(Turn::LeftUp),
            _ => None,
        }
    }

    /// The turn for a value of DRM's `panel orientation` property.
    fn from_orientation(value: u64) -> Option<Turn> {
        match value {
            DRM_MODE_PANEL_ORIENTATION_BOTTOM_UP => Some(Turn::Half),
            DRM_MODE_PANEL_ORIENTATION_LEFT_UP => Some(Turn::LeftUp),
            _ => None,
        }
    }

    /// The size of the picture on a framebuffer of `size`.
    fn picture(turn: Option<Turn>, size: Size) -> Size {
        match turn {
            Some(Turn::LeftUp) => Size::new(size.height, size.width),
            _ => size,
        }
    }
}

/// The DRM cards that exist.
fn cards() -> impl Iterator<Item = PathBuf> {
    (0..4)
        .map(|n| PathBuf::from(format!("/dev/dri/card{n}")))
        .filter(|path| path.exists())
}

/// The `panel orientation` of the card's first connector that has one.
fn panel_orientation(fd: RawFd) -> Option<u64> {
    let mut res = DrmModeCardRes::default();
    ioctl(fd, DRM_IOCTL_MODE_GETRESOURCES, &mut res).ok()?;
    let mut connectors = vec![0u32; res.count_connectors as usize];
    let mut res = DrmModeCardRes {
        connector_id_ptr: connectors.as_mut_ptr() as usize as u64,
        count_connectors: connectors.len() as u32,
        ..Default::default()
    };
    ioctl(fd, DRM_IOCTL_MODE_GETRESOURCES, &mut res).ok()?;
    connectors
        .into_iter()
        .find_map(|id| connector_property(fd, id, "panel orientation"))
}

fn connector_property(fd: RawFd, connector: u32, name: &str) -> Option<u64> {
    let mut o = DrmModeObjGetProperties {
        obj_id: connector,
        obj_type: DRM_MODE_OBJECT_CONNECTOR,
        ..Default::default()
    };
    ioctl(fd, DRM_IOCTL_MODE_OBJ_GETPROPERTIES, &mut o).ok()?;
    let mut ids = vec![0u32; o.count_props as usize];
    let mut values = vec![0u64; o.count_props as usize];
    o.props_ptr = ids.as_mut_ptr() as usize as u64;
    o.prop_values_ptr = values.as_mut_ptr() as usize as u64;
    ioctl(fd, DRM_IOCTL_MODE_OBJ_GETPROPERTIES, &mut o).ok()?;
    ids.into_iter().zip(values).find_map(|(id, value)| {
        let mut p = DrmModeGetProperty {
            prop_id: id,
            ..Default::default()
        };
        ioctl(fd, DRM_IOCTL_MODE_GETPROPERTY, &mut p).ok()?;
        let len = p.name.iter().position(|b| *b == 0)?;
        (p.name[..len] == *name.as_bytes()).then_some(value)
    })
}

/// Copies the part `r` of an upright picture (`src`, laid out as `info`
/// says) into a framebuffer of the same format whose picture is turned by
/// `turn`, and whose rows are `dst_stride` bytes.
pub(crate) fn copy_turned(
    src: &[u8],
    info: &FrameInfo,
    dst: &mut [u8],
    dst_stride: usize,
    r: Rect,
    turn: Turn,
) {
    let r = r.clip(info.width, info.height);
    let (w, h, bpp) = (
        info.width as usize,
        info.height as usize,
        info.format.bytes_per_pixel(),
    );
    if turn == Turn::LeftUp {
        // A framebuffer row at a time: its memory is not cached, so writes
        // are fast in order only.
        for x in r.x as usize..(r.x + r.width) as usize {
            let to = &mut dst[(w - 1 - x) * dst_stride..];
            for y in r.y as usize..(r.y + r.height) as usize {
                let from = y * info.stride + x * bpp;
                to[y * bpp..(y + 1) * bpp].copy_from_slice(&src[from..from + bpp]);
            }
        }
        return;
    }
    for y in r.y as usize..(r.y + r.height) as usize {
        let from = &src[y * info.stride + r.x as usize * bpp..][..r.width as usize * bpp];
        // The row's last pixel is the turned row's first.
        let first = w - (r.x + r.width) as usize;
        let to = &mut dst[(h - 1 - y) * dst_stride + first * bpp..][..r.width as usize * bpp];
        match bpp {
            4 => reverse_pixels::<4>(from, to, |word| word),
            2 => reverse_pixels::<2>(from, to, |word| word.rotate_left(16)),
            _ => reverse_pixels::<1>(from, to, u32::swap_bytes),
        }
    }
}

/// Copies a row of pixels of `N` bytes from right to left, a word at a
/// time: this runs for each full-screen frame.  `swap` reverses the pixels
/// in a word.
fn reverse_pixels<const N: usize>(from: &[u8], to: &mut [u8], swap: impl Fn(u32) -> u32) {
    let (words, rest) = from.as_chunks::<4>();
    let (start, to) = to.split_at_mut(rest.len());
    for (d, p) in start
        .as_chunks_mut::<N>()
        .0
        .iter_mut()
        .zip(rest.as_chunks::<N>().0.iter().rev())
    {
        *d = *p;
    }
    for (d, p) in to.as_chunks_mut::<4>().0.iter_mut().zip(words.iter().rev()) {
        *d = swap(u32::from_ne_bytes(*p)).to_ne_bytes();
    }
}

/// Where the part `r` of a `width` by `height` upright picture is in the
/// framebuffer turned by `turn`.
pub(crate) fn turned_rect(r: Rect, width: u16, height: u16, turn: Turn) -> Rect {
    let r = r.clip(width, height);
    match turn {
        Turn::Half => Rect {
            x: width - r.x - r.width,
            y: height - r.y - r.height,
            ..r
        },
        Turn::LeftUp => Rect::new(r.y, width - r.x - r.width, r.height, r.width),
    }
}

/// The phone's panels.  Opening them sets up the framebuffers and nothing
/// else: no mode is set, so a panel stays as the kernel left it (off) until
/// [`Display::set_power`], which shows the framebuffer as it is at that
/// moment.  The first picture a panel shows is therefore the caller's first
/// frame, not a cleared buffer.
pub struct DrmDisplay {
    file: File,
    screens: Vec<DrmScreen>,
}

// SAFETY: the mappings are owned by this object and only reached through
// `&self`/`&mut self`.
unsafe impl Send for DrmDisplay {}

fn ctx(what: &str) -> impl FnOnce(std::io::Error) -> HalError + '_ {
    move |e| HalError::io(format!("DRM {what}"), e)
}

impl DrmDisplay {
    /// Opens the first DRM card with a connected connector and sets up one
    /// dumb framebuffer per screen of `model`.
    pub fn open(model: Model) -> Result<DrmDisplay> {
        let mut last = HalError::Unavailable("no /dev/dri/card*".into());
        for path in cards() {
            match Self::open_card(&path, model) {
                Ok(d) => return Ok(d),
                Err(e) => last = e,
            }
        }
        Err(last)
    }

    fn open_card(path: &std::path::Path, model: Model) -> Result<DrmDisplay> {
        let file = open_rw(path, 0).map_err(|e| HalError::io(path.display().to_string(), e))?;
        let fd = file.as_raw_fd();
        // First opener is master already; this only matters after a previous
        // master (e.g., a crashed main role) went away.
        let _ = ioctl_none(fd, DRM_IOCTL_SET_MASTER);

        let mut res = DrmModeCardRes::default();
        ioctl(fd, DRM_IOCTL_MODE_GETRESOURCES, &mut res).map_err(ctx("GETRESOURCES"))?;
        let mut crtcs = vec![0u32; res.count_crtcs as usize];
        let mut conns = vec![0u32; res.count_connectors as usize];
        let mut encs = vec![0u32; res.count_encoders as usize];
        let mut res2 = DrmModeCardRes {
            crtc_id_ptr: crtcs.as_mut_ptr() as usize as u64,
            connector_id_ptr: conns.as_mut_ptr() as usize as u64,
            encoder_id_ptr: encs.as_mut_ptr() as usize as u64,
            count_crtcs: crtcs.len() as u32,
            count_connectors: conns.len() as u32,
            count_encoders: encs.len() as u32,
            ..Default::default()
        };
        ioctl(fd, DRM_IOCTL_MODE_GETRESOURCES, &mut res2).map_err(ctx("GETRESOURCES"))?;

        let mut display = DrmDisplay {
            file,
            screens: Vec::new(),
        };
        let main_turn = Turn::of(model, Screen::Main);
        let mut used_crtcs: Vec<u32> = Vec::new();
        for &conn_id in &conns {
            // First call probes and returns counts; second fetches arrays.
            let mut c = DrmModeGetConnector {
                connector_id: conn_id,
                ..Default::default()
            };
            if ioctl(fd, DRM_IOCTL_MODE_GETCONNECTOR, &mut c).is_err() {
                continue;
            }
            if c.count_modes == 0 || c.connection != DRM_MODE_CONNECTED && c.connection != 3 {
                continue;
            }
            let mut modes = vec![DrmModeModeinfo::default(); c.count_modes as usize];
            let mut cencs = vec![0u32; c.count_encoders as usize];
            let mut c2 = DrmModeGetConnector {
                connector_id: conn_id,
                modes_ptr: modes.as_mut_ptr() as usize as u64,
                count_modes: modes.len() as u32,
                encoders_ptr: cencs.as_mut_ptr() as usize as u64,
                count_encoders: cencs.len() as u32,
                ..Default::default()
            };
            ioctl(fd, DRM_IOCTL_MODE_GETCONNECTOR, &mut c2).map_err(ctx("GETCONNECTOR"))?;
            let mode = modes[0];

            // Pick a CRTC: the current one, else the first free possible one.
            let mut crtc_id = 0;
            let mut candidates = Vec::new();
            if c2.encoder_id != 0 {
                candidates.push(c2.encoder_id);
            }
            candidates.extend(cencs.iter().copied());
            for enc_id in candidates {
                let mut e = DrmModeGetEncoder {
                    encoder_id: enc_id,
                    ..Default::default()
                };
                if ioctl(fd, DRM_IOCTL_MODE_GETENCODER, &mut e).is_err() {
                    continue;
                }
                if e.crtc_id != 0 && !used_crtcs.contains(&e.crtc_id) {
                    crtc_id = e.crtc_id;
                    break;
                }
                if let Some(id) = crtcs
                    .iter()
                    .enumerate()
                    .find(|(i, id)| e.possible_crtcs & (1 << i) != 0 && !used_crtcs.contains(id))
                    .map(|(_, id)| *id)
                {
                    crtc_id = id;
                    break;
                }
            }
            if crtc_id == 0 {
                log::warn!("DRM connector {conn_id}: no usable CRTC");
                continue;
            }

            let size = Size::new(mode.hdisplay, mode.vdisplay);
            let main = Turn::picture(main_turn, size);
            let screen = if Some(size) == model.side_screen() {
                Screen::Side
            } else if main == model.main_screen()
                || !display.screens.iter().any(|s| s.screen == Screen::Main)
            {
                Screen::Main
            } else {
                continue;
            };
            if display.screens.iter().any(|s| s.screen == screen) {
                continue;
            }
            if main != model.main_screen() && screen == Screen::Main {
                log::warn!(
                    "DRM main mode shows {}x{}, expected {}x{} for {model}",
                    main.width,
                    main.height,
                    model.main_screen().width,
                    model.main_screen().height
                );
            }
            used_crtcs.push(crtc_id);
            let turn = match screen {
                Screen::Main => main_turn,
                Screen::Side => Turn::of(model, Screen::Side),
            };
            let s = display.setup_screen(screen, model, turn, conn_id, crtc_id, mode)?;
            display.screens.push(s);
        }
        if display.screens.is_empty() {
            return Err(HalError::Unavailable(format!(
                "{}: no connected display",
                path.display()
            )));
        }
        Ok(display)
    }

    fn setup_screen(
        &mut self,
        screen: Screen,
        model: Model,
        turn: Option<Turn>,
        connector_id: u32,
        crtc_id: u32,
        mode: DrmModeModeinfo,
    ) -> Result<DrmScreen> {
        let fd = self.file.as_raw_fd();
        let mut last_err = None;
        for format in PixelFormat::for_model(model) {
            let (four, bpp) = drm_format(format);
            let mut d = DrmModeCreateDumb {
                width: mode.hdisplay as u32,
                height: mode.vdisplay as u32,
                bpp,
                ..Default::default()
            };
            ioctl(fd, DRM_IOCTL_MODE_CREATE_DUMB, &mut d).map_err(ctx("CREATE_DUMB"))?;
            let mut fb = DrmModeFbCmd2 {
                width: d.width,
                height: d.height,
                pixel_format: four,
                ..Default::default()
            };
            fb.handles[0] = d.handle;
            fb.pitches[0] = d.pitch;
            if let Err(e) = ioctl(fd, DRM_IOCTL_MODE_ADDFB2, &mut fb) {
                let mut dd = DrmModeDestroyDumb { handle: d.handle };
                let _ = ioctl(fd, DRM_IOCTL_MODE_DESTROY_DUMB, &mut dd);
                last_err = Some(HalError::io(format!("DRM ADDFB2 {format:?}"), e));
                continue;
            }
            let mut m = DrmModeMapDumb {
                handle: d.handle,
                ..Default::default()
            };
            ioctl(fd, DRM_IOCTL_MODE_MAP_DUMB, &mut m).map_err(ctx("MAP_DUMB"))?;
            // SAFETY: mapping a dumb buffer we just created, for its full
            // size; musl's off_t is 64-bit so the fake offset fits.
            let map = unsafe {
                libc::mmap(
                    std::ptr::null_mut(),
                    d.size as usize,
                    libc::PROT_READ | libc::PROT_WRITE,
                    libc::MAP_SHARED,
                    fd,
                    m.offset as libc::off_t,
                )
            };
            if map == libc::MAP_FAILED {
                return Err(HalError::last_os("DRM mmap"));
            }
            // A turned panel (see the top of this file).
            let size = Turn::picture(turn, Size::new(mode.hdisplay, mode.vdisplay));
            let stride = match turn {
                Some(_) => size.width as usize * format.bytes_per_pixel(),
                None => d.pitch as usize,
            };
            let s = DrmScreen {
                screen,
                info: FrameInfo {
                    width: size.width,
                    height: size.height,
                    stride,
                    format,
                },
                crtc_id,
                connector_id,
                fb_id: fb.fb_id,
                handle: d.handle,
                map: map as *mut u8,
                map_len: d.size as usize,
                mode,
                dirty_ok: true,
                on: false,
                upright: turn.map(|t| (t, vec![0; stride * size.height as usize])),
                fb_stride: d.pitch as usize,
            };
            // SAFETY: `map` is `map_len` writable bytes.
            unsafe { std::ptr::write_bytes(s.map, 0, s.map_len) };
            return Ok(s);
        }
        Err(last_err.unwrap_or(HalError::Unavailable("no framebuffer format".into())))
    }

    fn set_crtc(&self, s: &DrmScreen, on: bool) -> Result<()> {
        let mut conn = s.connector_id;
        let mut c = DrmModeCrtc {
            crtc_id: s.crtc_id,
            ..Default::default()
        };
        if on {
            c.set_connectors_ptr = &mut conn as *mut u32 as usize as u64;
            c.count_connectors = 1;
            c.fb_id = s.fb_id;
            c.mode_valid = 1;
            c.mode = s.mode;
        }
        ioctl(self.file.as_raw_fd(), DRM_IOCTL_MODE_SETCRTC, &mut c).map_err(ctx("SETCRTC"))?;
        Ok(())
    }

    /// Brings a turned panel's framebuffer up to date with the caller's
    /// frame: the damaged parts, or all of it for no damage.
    fn turn_into_framebuffer(s: &DrmScreen, damage: &[Rect]) {
        let Some((turn, upright)) = &s.upright else {
            return;
        };
        // SAFETY: the mapping is `map_len` writable bytes and lives as long
        // as the screen; nothing else holds a reference into it.
        let fb = unsafe { std::slice::from_raw_parts_mut(s.map, s.map_len) };
        let whole = [Rect::new(0, 0, s.info.width, s.info.height)];
        for r in if damage.is_empty() {
            &whole[..]
        } else {
            damage
        } {
            copy_turned(upright, &s.info, fb, s.fb_stride, *r, *turn);
        }
    }

    fn get(&self, screen: Screen) -> Result<&DrmScreen> {
        self.screens
            .iter()
            .find(|s| s.screen == screen)
            .ok_or(HalError::Unsupported("no such screen on this phone"))
    }
}

impl Display for DrmDisplay {
    fn screens(&self) -> Vec<Screen> {
        self.screens.iter().map(|s| s.screen).collect()
    }

    fn info(&self, screen: Screen) -> Option<FrameInfo> {
        self.get(screen).ok().map(|s| s.info)
    }

    fn frame(&mut self, screen: Screen) -> Result<&mut [u8]> {
        let s = self
            .screens
            .iter_mut()
            .find(|s| s.screen == screen)
            .ok_or(HalError::Unsupported("no such screen on this phone"))?;
        if let Some((_, upright)) = s.upright.as_mut() {
            return Ok(upright);
        }
        // SAFETY: the mapping is at least `info.len()` bytes (pitch x
        // height) and lives as long as `self`; `&mut self` gives exclusive
        // access.
        Ok(unsafe { std::slice::from_raw_parts_mut(s.map, s.info.len().min(s.map_len)) })
    }

    fn flush(&mut self, screen: Screen, damage: &[Rect]) -> Result<()> {
        let fd = self.file.as_raw_fd();
        let s = self
            .screens
            .iter_mut()
            .find(|s| s.screen == screen)
            .ok_or(HalError::Unsupported("no such screen on this phone"))?;
        // A panel that is off shows nothing; turning it on shows the whole
        // buffer (the gray driver pushes it to the panel as it enables it).
        if !s.on {
            return Ok(());
        }
        Self::turn_into_framebuffer(s, damage);
        if !s.dirty_ok {
            return Ok(());
        }
        let turn = s.upright.as_ref().map(|(t, _)| *t);
        let mut clips: Vec<DrmClipRect> = if damage.len() > DRM_MODE_FB_DIRTY_MAX_CLIPS {
            Vec::new()
        } else {
            damage
                .iter()
                .map(|r| match turn {
                    Some(t) => turned_rect(*r, s.info.width, s.info.height, t),
                    None => r.clip(s.info.width, s.info.height),
                })
                .filter(|r| !r.is_empty())
                .map(|r| DrmClipRect {
                    x1: r.x,
                    y1: r.y,
                    x2: r.x + r.width,
                    y2: r.y + r.height,
                })
                .collect()
        };
        if !damage.is_empty() && damage.len() <= DRM_MODE_FB_DIRTY_MAX_CLIPS && clips.is_empty() {
            return Ok(()); // everything clipped away
        }
        let mut cmd = DrmModeFbDirtyCmd {
            fb_id: s.fb_id,
            num_clips: clips.len() as u32,
            clips_ptr: if clips.is_empty() {
                0
            } else {
                clips.as_mut_ptr() as usize as u64
            },
            ..Default::default()
        };
        match ioctl(fd, DRM_IOCTL_MODE_DIRTYFB, &mut cmd) {
            Ok(_) => Ok(()),
            // Scan-out framebuffers (the PL111) have no dirty callback.
            Err(e) if e.raw_os_error() == Some(libc::ENOSYS) => {
                s.dirty_ok = false;
                Ok(())
            }
            Err(e) => Err(HalError::io("DRM DIRTYFB", e)),
        }
    }

    fn capture(&self, screen: Screen) -> Result<Frame> {
        let s = self.get(screen)?;
        if let Some((_, upright)) = &s.upright {
            return Ok(Frame {
                info: s.info,
                pixels: upright.clone(),
            });
        }
        // SAFETY: as in `frame`; shared read of our own mapping.
        let pixels =
            unsafe { std::slice::from_raw_parts(s.map, s.info.len().min(s.map_len)) }.to_vec();
        Ok(Frame {
            info: s.info,
            pixels,
        })
    }

    fn set_power(&mut self, screen: Screen, on: bool) -> Result<()> {
        let s = self.get(screen)?;
        if on {
            // The panel shows the frame as it is now.
            Self::turn_into_framebuffer(s, &[]);
        }
        self.set_crtc(s, on)?;
        if let Some(s) = self.screens.iter_mut().find(|s| s.screen == screen) {
            s.on = on;
        }
        Ok(())
    }
}

impl Drop for DrmDisplay {
    fn drop(&mut self) {
        let fd = self.file.as_raw_fd();
        for s in &self.screens {
            // SAFETY: unmapping our own mapping exactly once.
            unsafe { libc::munmap(s.map as *mut libc::c_void, s.map_len) };
            let mut fb = s.fb_id;
            let _ = ioctl(fd, DRM_IOCTL_MODE_RMFB, &mut fb);
            let mut dd = DrmModeDestroyDumb { handle: s.handle };
            let _ = ioctl(fd, DRM_IOCTL_MODE_DESTROY_DUMB, &mut dd);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A 4 x 3 picture of one byte a pixel, numbered by rows, in rows of
    /// five bytes; the framebuffer has rows of six.
    #[test]
    fn a_picture_is_turned_into_the_framebuffer() {
        let src: Vec<u8> = (0..3)
            .flat_map(|y| [10 * y, 10 * y + 1, 10 * y + 2, 10 * y + 3, 99])
            .collect();
        let info = FrameInfo {
            width: 4,
            height: 3,
            stride: 5,
            format: PixelFormat::R8,
        };
        let mut fb = vec![0u8; 18];
        copy_turned(&src, &info, &mut fb, 6, Rect::new(0, 0, 4, 3), Turn::Half);
        assert_eq!(
            fb,
            [23, 22, 21, 20, 0, 0, 13, 12, 11, 10, 0, 0, 3, 2, 1, 0, 0, 0]
        );
        // A part: the pixels (1, 0) and (2, 0) only, which are the two in
        // the middle of the last row.
        let mut fb = vec![0u8; 18];
        copy_turned(&src, &info, &mut fb, 6, Rect::new(1, 0, 2, 1), Turn::Half);
        assert_eq!(fb, [0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 2, 1, 0, 0, 0]);
        assert_eq!(
            turned_rect(Rect::new(1, 0, 2, 1), 4, 3, Turn::Half),
            Rect::new(1, 2, 2, 1)
        );
        // What is outside the picture is left out.
        let mut fb = vec![0u8; 18];
        copy_turned(&src, &info, &mut fb, 6, Rect::new(3, 2, 10, 10), Turn::Half);
        assert_eq!(fb, [23, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
    }

    #[test]
    fn the_connector_says_how_a_panel_is_turned() {
        assert_eq!(Turn::from_orientation(0), None);
        assert_eq!(Turn::from_orientation(1), Some(Turn::Half));
        assert_eq!(Turn::from_orientation(2), Some(Turn::LeftUp));
    }

    /// Four bytes a pixel stay in their order within the pixel.
    #[test]
    fn a_turned_pixel_keeps_its_bytes_in_order() {
        let src = [1, 2, 3, 4, 5, 6, 7, 8];
        let mut fb = [0u8; 8];
        let info = FrameInfo {
            width: 2,
            height: 1,
            stride: 8,
            format: PixelFormat::Xrgb8888,
        };
        copy_turned(&src, &info, &mut fb, 8, Rect::new(0, 0, 2, 1), Turn::Half);
        assert_eq!(fb, [5, 6, 7, 8, 1, 2, 3, 4]);
    }

    /// A row that is not a whole number of words turns pixel by pixel.
    #[test]
    fn a_row_turns_at_every_width() {
        for format in [PixelFormat::R8, PixelFormat::Rgb565] {
            let bpp = format.bytes_per_pixel();
            for width in 1..=9 {
                let info = FrameInfo {
                    width: width as u16,
                    height: 1,
                    stride: width * bpp,
                    format,
                };
                let src: Vec<u8> = (0..(width * bpp) as u8).collect();
                let mut fb = vec![0; src.len()];
                let all = Rect::new(0, 0, info.width, 1);
                copy_turned(&src, &info, &mut fb, info.stride, all, Turn::Half);
                let want: Vec<u8> = src.chunks(bpp).rev().flatten().copied().collect();
                assert_eq!(fb, want, "{format:?}, {width} pixels");
            }
        }
    }

    /// The 4 x 3 picture into a framebuffer 3 pixels wide and 4 tall, in
    /// rows of four bytes: the picture's first column is the last row.
    #[test]
    fn a_picture_is_turned_left_side_up() {
        let src: Vec<u8> = (0..3)
            .flat_map(|y| [10 * y, 10 * y + 1, 10 * y + 2, 10 * y + 3, 99])
            .collect();
        let info = FrameInfo {
            width: 4,
            height: 3,
            stride: 5,
            format: PixelFormat::R8,
        };
        let mut fb = vec![0u8; 16];
        copy_turned(&src, &info, &mut fb, 4, Rect::new(0, 0, 4, 3), Turn::LeftUp);
        assert_eq!(fb, [3, 13, 23, 0, 2, 12, 22, 0, 1, 11, 21, 0, 0, 10, 20, 0]);
        // The pixels (1, 0) and (2, 0): the top of the middle two rows.
        let mut fb = vec![0u8; 16];
        copy_turned(&src, &info, &mut fb, 4, Rect::new(1, 0, 2, 1), Turn::LeftUp);
        assert_eq!(fb, [0, 0, 0, 0, 2, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0]);
        assert_eq!(
            turned_rect(Rect::new(1, 0, 2, 1), 4, 3, Turn::LeftUp),
            Rect::new(0, 1, 1, 2)
        );
    }
}
