//! Runs the canceller on WAV files, and writes the inputs of the test
//! scenarios, for comparison with stock's canceller under emulation.
//!
//! ```text
//! eac-run inputs NAME DIR
//! eac-run run RATE PROFILE MODE FAR MIC DIR
//! ```
//!
//! `inputs` writes `far.wav`, `mic.wav`, and `params.json` (the profile's
//! parameters by stock's field names, with `mode`) for the scenario NAME of
//! `tests/common/signals.rs`.  `run` writes `out.wav`, `error.wav` (the
//! adaptive filter's error), and `frames.csv` (status, `gain_lsp`, and
//! `mic_snr` a block).  PROFILE is `handset`, `headset`, or `speaker`, and
//! MODE stock's mode bits, e.g., `0x8f`.

#[path = "../tests/common/signals.rs"]
#[allow(dead_code)]
mod signals;

use dvf99_css_eac::{Eac, Params, Profile};
use std::fmt::Write as _;
use std::io::Write as _;
use std::path::Path;
use std::process::ExitCode;

fn write_wav(path: &Path, rate: u32, samples: &[i16]) {
    let spec = hound::WavSpec {
        channels: 1,
        sample_rate: rate,
        bits_per_sample: 16,
        sample_format: hound::SampleFormat::Int,
    };
    let mut w = hound::WavWriter::create(path, spec).unwrap();
    for &s in samples {
        w.write_sample(s).unwrap();
    }
    w.finalize().unwrap();
}

fn read_wav(path: &str) -> Vec<i16> {
    hound::WavReader::open(path)
        .unwrap()
        .into_samples::<i16>()
        .map(Result::unwrap)
        .collect()
}

/// The parameters as stock's `DSP_EAC_STRUCT` fields.
fn stock_json(p: &Params, mode: u16) -> String {
    let scalars = [
        ("mode", i32::from(mode)),
        ("lsp_atten_range", p.lsp_atten_range.into()),
        ("echo_path_delay", p.echo_path_delay.into()),
        ("NLMS_path_change_th", p.nlms_path_change_th.into()),
        ("NLMS_taps", p.nlms_taps.into()),
        ("NLMS_bg_taps", p.nlms_bg_taps.into()),
        ("NLMS_erl", p.nlms_erl.into()),
        ("NLMS_twoalpha", p.nlms_twoalpha.into()),
        ("NLMS_preset_coefs", p.nlms_preset_coefs.into()),
        ("SPDET_x_clip", p.spdet_x_clip.into()),
        ("DENS_limitns", p.dens_limitns.into()),
        ("DENS_NFE_blocksize", p.dens_nfe_blocksize.into()),
        ("DENS_NFE_deltaS", p.dens_nfe_delta_s.into()),
        ("DENS_NFE_deltaF", p.dens_nfe_delta_f.into()),
        ("DENS_tail_alpha", p.dens_tail_alpha.into()),
        ("DENS_tail_portion", p.dens_tail_portion.into()),
        ("SpDetCC", p.spdet_cc.into()),
        ("SpDet_echo_fact", p.spdet_echo_fact.into()),
        ("DENS_gamma_n", p.dens_gamma_n.into()),
        ("DENS_f_mod_fact", p.dens_f_mod_fact.into()),
        ("DENS_gamma_e_high", p.dens_gamma_e_high.into()),
        ("DENS_gamma_e_low", p.dens_gamma_e_low.into()),
        ("DENS_gamma_e_dt", p.dens_gamma_e_dt.into()),
        ("DENS_NL_atten", p.dens_nl_atten.into()),
        ("DENS_CNI_level", p.dens_cni_level.into()),
        ("BetaS", p.beta_s.into()),
        ("BetaF", p.beta_f.into()),
        ("DENS_NL_atten_high", p.dens_nl_atten_high.into()),
        ("DENS_NL_atten_dt", p.dens_nl_atten_dt.into()),
        ("DENS_fast_beta_dt", p.dens_fast_beta_dt.into()),
        ("DENS_tail_alpha_dt", p.dens_tail_alpha_dt.into()),
        ("DENS_tail_portion_dt", p.dens_tail_portion_dt.into()),
        ("SPDET_hangover", p.spdet_hangover.into()),
        ("DENS_NFE_max", p.dens_nfe_max.into()),
        ("DENS_gamma_n_low", p.dens_gamma_n_low.into()),
        ("DENS_gain_zero_thres", p.dens_gain_zero_thres.into()),
        (
            "DENS_residual_echo_atten",
            p.dens_residual_echo_atten.into(),
        ),
        (
            "DENS_gain_zero_cnt_thres",
            p.dens_gain_zero_cnt_thres.into(),
        ),
        ("DENS_gamma_e_rescue", p.dens_gamma_e_rescue.into()),
        ("DENS_gamma_e_step", p.dens_gamma_e_step.into()),
        (
            "DENS_gamma_e_rescue_start",
            p.dens_gamma_e_rescue_start.into(),
        ),
        ("SpDet_echo_fact_low", p.spdet_echo_fact_low.into()),
        ("SpDet_dbl_count_thres", p.spdet_dbl_count_thres.into()),
        ("SpDet_max_freq", p.spdet_max_freq.into()),
        ("SpDet_dbl_count_max", p.spdet_dbl_count_max.into()),
        ("DENS_gamma_e_step_start", p.dens_gamma_e_step_start.into()),
        ("NLMS_twoalpha_high", p.nlms_twoalpha_high.into()),
        ("NLMS_twoalpha_step", p.nlms_twoalpha_step.into()),
        ("NLMS_erle_step", p.nlms_erle_step.into()),
        ("NLMS_erle_range", p.nlms_erle_range.into()),
        ("DENS_nfe5_initlevel", p.dens_nfe5_initlevel.into()),
    ];
    let mut s = String::from("{\n");
    for (name, v) in scalars {
        writeln!(s, "  \"{name}\": {v},").unwrap();
    }
    let list =
        |v: &mut dyn Iterator<Item = i64>| v.map(|x| x.to_string()).collect::<Vec<_>>().join(", ");
    let fact = list(&mut p.dens_gamma_e_fact.iter().map(|&x| x.into()));
    let nl = list(&mut p.dens_nl_att_buf.iter().map(|&x| x.into()));
    let imd = list(&mut p.dens_imd_att_buf.iter().map(|&x| x.into()));
    writeln!(s, "  \"DENS_gamma_e_fact\": [{fact}],").unwrap();
    writeln!(s, "  \"DENS_NL_att_buf\": [{nl}],").unwrap();
    writeln!(s, "  \"DENS_IMD_att_buf\": [{imd}]").unwrap();
    s.push_str("}\n");
    s
}

fn profile(name: &str) -> Option<Profile> {
    match name {
        "handset" => Some(Profile::Handset),
        "headset" => Some(Profile::Headset),
        "speaker" => Some(Profile::Speaker),
        _ => None,
    }
}

fn parse_mode(s: &str) -> Option<u16> {
    match s.strip_prefix("0x") {
        Some(hex) => u16::from_str_radix(hex, 16).ok(),
        None => s.parse().ok(),
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    match args[..] {
        ["inputs", name, dir] => {
            let Some(sc) = signals::STOCK.iter().find(|s| s.name == name) else {
                eprintln!("no scenario {name}");
                return ExitCode::FAILURE;
            };
            let dir = Path::new(dir);
            std::fs::create_dir_all(dir).unwrap();
            let sig = sc.signals();
            write_wav(&dir.join("far.wav"), sc.rate, &sig.far);
            write_wav(&dir.join("mic.wav"), sc.rate, &sig.mic);
            let json = stock_json(&sc.profile.params(), sc.mode);
            std::fs::write(dir.join("params.json"), json).unwrap();
            ExitCode::SUCCESS
        }
        ["run", rate, prof, mode, far, mic, dir] => {
            let (Ok(rate), Some(prof), Some(mode)) =
                (rate.parse(), profile(prof), parse_mode(mode))
            else {
                eprintln!("bad rate, profile, or mode");
                return ExitCode::FAILURE;
            };
            let (far, mic) = (read_wav(far), read_wav(mic));
            let mut eac = Box::new(Eac::new());
            if let Err(e) = eac.reset(rate, mode, &prof.params()) {
                eprintln!("reset: {e:?}");
                return ExitCode::FAILURE;
            }
            let b = eac.block();
            let (mut out, mut err) = (Vec::new(), Vec::new());
            let dir = Path::new(dir);
            std::fs::create_dir_all(dir).unwrap();
            let mut csv = std::fs::File::create(dir.join("frames.csv")).unwrap();
            writeln!(csv, "frame,status,gain_lsp,mic_snr").unwrap();
            let mut block = vec![0; b];
            for (i, (m, f)) in mic.chunks_exact(b).zip(far.chunks_exact(b)).enumerate() {
                let r = eac.process(m, f, &mut block);
                out.extend_from_slice(&block);
                err.extend_from_slice(eac.nlms_error());
                writeln!(csv, "{i},{},{},{}", r.status, r.gain_lsp, r.mic_snr).unwrap();
            }
            write_wav(&dir.join("out.wav"), rate, &out);
            write_wav(&dir.join("error.wav"), rate, &err);
            ExitCode::SUCCESS
        }
        _ => {
            eprintln!("usage: eac-run inputs NAME DIR | eac-run run RATE PROFILE MODE FAR MIC DIR");
            ExitCode::FAILURE
        }
    }
}
