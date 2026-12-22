//! The canceller's behavior on synthetic echo, beyond matching stock.

mod common;

use common::signals::Scenario;
use dvf99_css_eac::{Eac, Profile, mode};

struct Run {
    far: Vec<i16>,
    mic: Vec<i16>,
    near: Vec<i16>,
    /// The output, advanced by the post-filter's lag to line up with the
    /// mic.
    out: Vec<i16>,
    b: usize,
}

fn run(sc: &Scenario) -> Run {
    let sig = sc.signals();
    let mut eac = Box::new(Eac::new());
    eac.reset(sc.rate, sc.mode, &sc.profile.params()).unwrap();
    let b = sc.block();
    let lag = match sc.mode & (mode::ECHO_SUPPRESSION | mode::NOISE_SUPPRESSION) {
        0 => 0,
        _ => sc.rate as usize / 1000 * 6,
    };
    let mut out = vec![0; sc.blocks * b];
    for (i, o) in out.chunks_mut(b).enumerate() {
        let s = i * b..(i + 1) * b;
        eac.process(&sig.mic[s.clone()], &sig.far[s], o);
    }
    out.drain(..lag);
    out.resize(sc.blocks * b, 0);
    Run {
        far: sig.far,
        mic: sig.mic,
        near: sig.near,
        out,
        b,
    }
}

fn power(x: &[i16]) -> f64 {
    x.iter().map(|&s| f64::from(s) * f64::from(s)).sum::<f64>() / x.len() as f64
}

fn db(ratio: f64) -> f64 {
    10.0 * ratio.log10()
}

impl Run {
    fn blocks(
        &self,
        x: &[i16],
        range: std::ops::Range<usize>,
        pick: impl Fn(usize) -> bool,
    ) -> Vec<i16> {
        range
            .filter(|&i| pick(i))
            .flat_map(|i| x[i * self.b..(i + 1) * self.b].to_vec())
            .collect()
    }

    fn active(x: &[i16], b: usize, i: usize) -> bool {
        power(&x[i * b..(i + 1) * b]) > 1e4
    }

    fn far_active(&self, i: usize) -> bool {
        Self::active(&self.far, self.b, i)
    }

    fn near_active(&self, i: usize) -> bool {
        Self::active(&self.near, self.b, i)
    }

    /// Mic over output power on the blocks of far end alone in `range`.
    fn erle(&self, range: std::ops::Range<usize>) -> f64 {
        let pick = |i| self.far_active(i) && !self.near_active(i);
        let mic = self.blocks(&self.mic, range.clone(), pick);
        let out = self.blocks(&self.out, range, pick);
        db(power(&mic) / power(&out))
    }
}

fn scenario(profile: Profile, mode: u16) -> Scenario {
    Scenario {
        name: "behavior",
        rate: 16000,
        profile,
        mode,
        blocks: 600,
        far_rms: 3000,
        clip: None,
        change: Some(300),
        near: Some((450, 550)),
        noise_rms: 100,
        seed: 7,
    }
}

/// The linear filter alone, and with the post-filter.
#[test]
fn cancels_echo() {
    let r = run(&scenario(Profile::Handset, mode::NLMS));
    let erle = r.erle(50..300);
    assert!(erle > 15.0, "NLMS alone: {erle:.1} dB");
    let r = run(&scenario(Profile::Handset, mode::ON));
    let erle = r.erle(50..300);
    assert!(erle > 30.0, "On: {erle:.1} dB");
}

#[test]
fn reconverges_after_path_change() {
    let r = run(&scenario(Profile::Handset, mode::NLMS));
    let erle = r.erle(320..450);
    assert!(erle > 14.0, "{erle:.1} dB");
}

#[test]
fn keeps_near_end_in_double_talk() {
    let r = run(&scenario(Profile::Handset, mode::ON));
    let pick = |i| r.near_active(i);
    let near = r.blocks(&r.near, 450..550, pick);
    let out = r.blocks(&r.out, 450..550, pick);
    let dot: f64 = near
        .iter()
        .zip(&out)
        .map(|(&a, &b)| f64::from(a) * f64::from(b))
        .sum();
    let rho = dot / (power(&near) * power(&out)).sqrt() / near.len() as f64;
    let gain = db(power(&out) / power(&near));
    assert!(
        rho > 0.6 && gain > -6.0,
        "correlation {rho:.2}, gain {gain:.1} dB"
    );
}

/// Suppressed echo leaves the same noise floor as silence does.
#[test]
fn fills_with_comfort_noise() {
    let r = run(&scenario(Profile::Speaker, mode::NONLINEAR));
    let quiet = |i: usize| !r.far_active(i) && !r.near_active(i) && !r.far_active(i - 1);
    let echo = |i| r.far_active(i) && !r.near_active(i);
    let floor = db(power(&r.blocks(&r.out, 100..300, quiet)));
    let filled = db(power(&r.blocks(&r.out, 100..300, echo)));
    assert!(
        (filled - floor).abs() < 3.0,
        "floor {floor:.1} dB, echo {filled:.1} dB"
    );
    let low = (100..300)
        .map(|i| db(power(&r.out[i * r.b..(i + 1) * r.b])))
        .fold(f64::MAX, f64::min);
    assert!(
        low > floor - 6.0,
        "floor {floor:.1} dB, quietest block {low:.1} dB"
    );
}
