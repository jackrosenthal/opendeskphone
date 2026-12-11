//! Regenerates `clips/*.ul`, the spoken prompts, with Piper and SoX.
//! Run from the repository root, so the tools come from the flake's locked
//! nixpkgs:
//!
//!     nix shell --inputs-from . nixpkgs#piper-tts nixpkgs#sox -c \
//!         cargo run -p opendeskphone-prompts --example generate
//!
//! The voice is Piper's en_US-kristin-medium (MIT; trained on public-domain
//! LibriVox recordings), fetched once into the Nix store and checked against
//! its SHA-256.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::{Context, Result, ensure};

const VOICE_REVISION: &str = "b9110752e0ab85cfcf6fc4606b9a08df4c5c1c25";
const VOICE: &str = "en_US-kristin-medium";
const VOICE_PATH: &str = "en/en_US/kristin/medium";
const VOICE_FILES: &[(&str, &str)] = &[
    (
        ".onnx",
        "sha256-WEmVf5Kcv3IMJY+EWGktYQP/8vDj07GcgllHS7BqGNQ=",
    ),
    (
        ".onnx.json",
        "sha256-VoFCbUrq0iGV3nBTHu7t20ZJPPr/xXZLLqPbc0KLZRw=",
    ),
];

/// Clip name and the text spoken.  The trailing period gives each word the
/// falling, finished intonation of a word read on its own.
const CLIPS: &[(&str, &str)] = &[
    ("zero", "zero."),
    ("one", "one."),
    ("two", "two."),
    ("three", "three."),
    ("four", "four."),
    ("five", "five."),
    ("six", "six."),
    ("seven", "seven."),
    ("eight", "eight."),
    ("nine", "nine."),
    ("dot", "dot."),
    ("ip_address", "IP address."),
];

/// Zero generator noise makes Piper's output deterministic.
const PIPER_ARGS: &[&str] = &["--noise-scale", "0", "--noise-w-scale", "0"];

/// Telephone band, peak level, silence trimmed at both ends, and short fades
/// so a clip never starts or ends on a step.  Each end is trimmed and faded
/// in from the front, the tail while the audio is reversed.
#[rustfmt::skip]
const SOX_EFFECTS: &[&str] = &[
    "sinc", "300-3400",
    "rate", "8000",
    "norm", "-3",
    "silence", "1", "0.005", "-45d",
    "reverse",
    "silence", "1", "0.005", "-45d",
    "fade", "0.01",
    "reverse",
    "fade", "0.005",
];

/// Links the voice's files into `dir` under the names Piper expects, and
/// returns the model's path.
fn voice(dir: &Path) -> Result<PathBuf> {
    for (suffix, hash) in VOICE_FILES {
        let name = format!("{VOICE}{suffix}");
        let url = format!(
            "https://huggingface.co/rhasspy/piper-voices/resolve/{VOICE_REVISION}/{VOICE_PATH}/{name}"
        );
        let mut cmd = Command::new("nix");
        cmd.args([
            "store",
            "prefetch-file",
            "--json",
            "--expected-hash",
            hash,
            &url,
        ]);
        let out = cmd.output().with_context(|| format!("{cmd:?}"))?;
        ensure!(
            out.status.success(),
            "{cmd:?}: {}\n{}",
            out.status,
            String::from_utf8_lossy(&out.stderr)
        );
        let fetched: Prefetched = serde_json::from_slice(&out.stdout)?;
        std::os::unix::fs::symlink(fetched.store_path, dir.join(name))?;
    }
    Ok(dir.join(format!("{VOICE}.onnx")))
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct Prefetched {
    store_path: PathBuf,
}

fn run(cmd: &mut Command, stdin: Option<&str>) -> Result<()> {
    let mut child = cmd
        .stdin(if stdin.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .spawn()
        .with_context(|| format!("{cmd:?}"))?;
    if let Some(text) = stdin {
        child.stdin.take().unwrap().write_all(text.as_bytes())?;
    }
    let status = child.wait()?;
    ensure!(status.success(), "{cmd:?}: {status}");
    Ok(())
}

fn main() -> Result<()> {
    let out = Path::new(env!("CARGO_MANIFEST_DIR")).join("clips");
    std::fs::create_dir_all(&out)?;
    let tmp = tempfile::tempdir()?;
    let model = voice(tmp.path())?;
    let mut total = 0;
    for (name, text) in CLIPS {
        let wav = tmp.path().join(format!("{name}.wav"));
        run(
            Command::new("piper")
                .arg("-m")
                .arg(&model)
                .arg("-f")
                .arg(&wav)
                .args(PIPER_ARGS)
                .stderr(Stdio::null()),
            Some(text),
        )?;
        let ul = out.join(format!("{name}.ul"));
        // -D: SoX's default dither is random.
        run(
            Command::new("sox")
                .arg("-D")
                .arg(&wav)
                .args(["-t", "ul", "-c", "1"])
                .arg(&ul)
                .args(SOX_EFFECTS),
            None,
        )?;
        let size = std::fs::metadata(&ul)?.len();
        total += size;
        println!("{name:12} {size:6} bytes  {:.3} s", size as f64 / 8000.0);
    }
    println!(
        "{:12} {total:6} bytes  {:.1} KiB",
        "total",
        total as f64 / 1024.0
    );
    Ok(())
}
