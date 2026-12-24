//! Prints what the phone HAL backend finds on this machine.  Read-only
//! except with `--draw`, `--lamps`, `--tone`, and `--echo`; `--help` lists
//! the options.

use clap::Parser;
use opendeskphone_hal::*;
use std::path::PathBuf;
use std::time::Duration;

/// Print what the phone HAL backend finds on this machine
#[derive(Parser)]
struct Args {
    /// The model [default: the one on the kernel command line, else in the devicetree, else d60]
    #[arg(value_parser = |name: &str| name.parse::<Model>().map_err(|_| "not a model"))]
    model: Option<Model>,
    /// Draw a test pattern on every display
    #[arg(long)]
    draw: bool,
    /// Cycle the lamps
    #[arg(long)]
    lamps: bool,
    /// Play one second of 1 kHz on the handset
    #[arg(long)]
    tone: bool,
    /// Play tone bursts on a path and record its microphone: prints the
    /// levels and the delay from a write to its echo
    #[arg(long, value_name = "speaker|handset|headset", value_parser = pcm_device)]
    echo: Option<PcmDevice>,
    /// The peak of the bursts of `--echo`, 0 for silence
    #[arg(long, default_value_t = 6000)]
    level: i16,
    /// Write the recording of `--echo` to a file, as 16-bit mono samples
    #[arg(long, value_name = "FILE", requires = "echo")]
    save: Option<PathBuf>,
    /// Print key and hook events for this long
    #[arg(long, value_name = "SECONDS")]
    keys: Option<u64>,
}

fn pcm_device(name: &str) -> std::result::Result<PcmDevice, &'static str> {
    match name {
        "speaker" => Ok(PcmDevice::Speaker),
        "handset" => Ok(PcmDevice::Handset),
        "headset" => Ok(PcmDevice::Headset),
        _ => Err("not a path"),
    }
}

/// The gains the audio engine opens a path with.  The hardware layer
/// applies the others' itself.
fn board_gains_for(hal: &mut Hal, device: PcmDevice) -> Result<()> {
    if matches!(hal.model.family(), Family::Old | Family::New | Family::Vvx) {
        apply_board_gains(hal.audio.mixer()?.as_mut(), hal.model, device, 0)?;
    }
    Ok(())
}

/// Reads and writes 10 ms at a time, as the audio engine does, so that the
/// delay found is the engine's.
fn echo(hal: &mut Hal, device: PcmDevice, level: i16, save: Option<PathBuf>) -> Result<()> {
    const TICKS: usize = 400;
    // A burst starts every 100 ticks and lasts 30.
    const CYCLE: usize = 100;
    const BURST: usize = 30;
    board_gains_for(hal, device)?;
    let rate = hal.audio.rate() as usize;
    let block = rate / 100;
    let mut pcm = hal.audio.open(device, PcmConfig::voice(hal.model))?;
    println!("  pcm config: {:?}", pcm.config());
    let mut recording = vec![0i16; TICKS * block];
    let mut xruns = 0;
    for (tick, mic) in recording.chunks_exact_mut(block).enumerate() {
        let tone: Vec<i16> = (0..block)
            .map(|n| match tick % CYCLE < BURST {
                true => {
                    (f64::from(level)
                        * (n as f64 * std::f64::consts::TAU * 1000.0 / rate as f64).sin())
                        as i16
                }
                false => 0,
            })
            .collect();
        for result in [pcm.read(mic), pcm.write(&tone)] {
            match result {
                Err(HalError::Xrun) => {
                    xruns += 1;
                    pcm.recover()?;
                }
                other => other?,
            }
        }
    }
    println!("  xruns: {xruns}");
    if let Some(path) = save {
        let bytes: Vec<u8> = recording.iter().flat_map(|s| s.to_le_bytes()).collect();
        std::fs::write(&path, bytes).map_err(|e| HalError::io(path.display().to_string(), e))?;
    }
    // Skips the first cycle, in which the capture settles.
    for (n, cycle) in recording.chunks_exact(CYCLE * block).enumerate().skip(1) {
        let peak = |x: &[i16]| x.iter().map(|s| s.unsigned_abs()).max().unwrap_or(0);
        let rms = |x: &[i16]| {
            (x.iter().map(|s| f64::from(*s).powi(2)).sum::<f64>() / x.len() as f64).sqrt()
        };
        let (quiet, loud) = (&cycle[60 * block..], &cycle[10 * block..BURST * block]);
        let threshold = peak(quiet).saturating_mul(3).max(peak(loud) / 4);
        let onset = cycle[..BURST * block]
            .iter()
            .position(|s| s.unsigned_abs() > threshold);
        println!(
            "  burst {n}: quiet peak {} RMS {:.0}, burst peak {} RMS {:.0}, delay {}",
            peak(quiet),
            rms(quiet),
            peak(loud),
            rms(loud),
            match onset {
                Some(samples) => format!(
                    "{samples} samples, {:.1} ms",
                    samples as f64 * 1000.0 / rate as f64
                ),
                None => "not found".into(),
            }
        );
    }
    Ok(())
}

fn main() {
    let args = Args::parse();
    let model = args
        .model
        .or_else(|| {
            std::fs::read_to_string("/proc/cmdline")
                .ok()
                .and_then(|c| Model::from_cmdline(&c))
        })
        .or_else(|| {
            let compatible = std::fs::read("/proc/device-tree/compatible").ok()?;
            compatible
                .split(|b| *b == 0)
                .filter_map(|s| std::str::from_utf8(s).ok())
                .find_map(Model::from_compatible)
        })
        .unwrap_or(Model::D60);
    println!("model: {model}");
    let mut hal = Hal::phone(model);
    for (name, err) in &hal.missing {
        println!("missing {name}: {err}");
    }

    for s in hal.display.screens() {
        let info = hal.display.info(s).unwrap();
        println!(
            "display {s:?}: {}x{} stride {} {:?}",
            info.width, info.height, info.stride, info.format
        );
        if args.draw {
            let bpp = info.format.bytes_per_pixel();
            let fb = hal.display.frame(s).unwrap();
            for y in 0..info.height as usize {
                for x in 0..info.width as usize {
                    let v = (((x / 8) + (y / 8)) % 4 * 85) as u8;
                    let o = y * info.stride + x * bpp;
                    fb[o..o + bpp].fill(v);
                }
            }
            println!("  power on: {:?}", hal.display.set_power(s, true));
            println!("  flush: {:?}", hal.display.flush(s, &[]));
        }
    }
    for s in [Screen::Main, Screen::Side] {
        let max = hal.backlight.max_brightness(s);
        if max > 0 {
            println!(
                "backlight {s:?}: {:?}/{max}, contrast {:?}/{}",
                hal.backlight.brightness(s),
                hal.backlight.contrast(s),
                hal.backlight.max_contrast(s)
            );
        }
    }

    println!("lamps: {:?}", hal.lamps.lamps());
    if args.lamps {
        for lamp in hal.lamps.lamps() {
            for c in [
                LampColor::Red,
                LampColor::Green,
                LampColor::Amber,
                LampColor::Off,
            ] {
                let r = hal.lamps.set(lamp, c);
                if r.is_err() {
                    println!("  {lamp:?} {c:?}: {r:?}");
                }
                std::thread::sleep(Duration::from_millis(150));
            }
        }
    }

    println!("off hook: {:?}", hal.input.off_hook());
    if let Some(secs) = args.keys {
        let end = std::time::Instant::now() + Duration::from_secs(secs);
        println!("press keys for {secs} s");
        while std::time::Instant::now() < end {
            if let Ok(Some(e)) = hal.input.next_event(Some(Duration::from_millis(200))) {
                println!("  {e:?}");
            }
        }
    }

    match hal.mtd.partitions() {
        Ok(parts) => {
            for p in parts {
                println!(
                    "mtd{} {:>8} {:#010x} erase {:#x}",
                    p.index, p.name, p.size, p.erase_size
                );
            }
        }
        Err(e) => println!("mtd: {e}"),
    }

    println!("audio rate: {}", hal.audio.rate());
    match hal.audio.mixer() {
        Ok(mut m) => match m.controls() {
            Ok(ctls) => {
                for c in ctls {
                    let v = m.get(&c.name);
                    println!(
                        "  control {:?} {:?} {}..{} x{} = {:?} {:?}",
                        c.name, c.kind, c.min, c.max, c.count, v, c.items
                    );
                }
            }
            Err(e) => println!("mixer controls: {e}"),
        },
        Err(e) => println!("mixer: {e}"),
    }
    if args.tone {
        let rate = hal.audio.rate();
        let r = (|| -> Result<()> {
            board_gains_for(&mut hal, PcmDevice::Handset)?;
            let mut cfg = PcmConfig::voice(model);
            cfg.capture = false;
            let mut pcm = hal.audio.open(PcmDevice::Handset, cfg)?;
            println!("  pcm config: {:?}", pcm.config());
            // 1 kHz square-ish wave from a small integer table.
            let period = (rate / 1000) as usize;
            let buf: Vec<i16> = (0..pcm.config().period_frames as usize)
                .map(|i| {
                    if (i % period) < period / 2 {
                        6000
                    } else {
                        -6000
                    }
                })
                .collect();
            for _ in 0..(rate / pcm.config().period_frames) {
                pcm.write(&buf)?;
            }
            Ok(())
        })();
        println!("tone: {r:?}");
    }
    if let Some(device) = args.echo {
        println!("echo on {device:?}:");
        let r = echo(&mut hal, device, args.level, args.save);
        println!("  {r:?}");
    }

    let mut b = [0u8; 8];
    println!("rng: {:?} {:02x?}", hal.rng.fill(&mut b).is_ok(), b);
}
