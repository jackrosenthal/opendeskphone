extern crate std;

use std::boxed::Box;
use std::vec::Vec;

use super::*;

/// A deterministic xorshift.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn range(&mut self, lim: i32) -> i32 {
        (self.next() % (2 * lim as u64 + 1)) as i32 - lim
    }
}

/// The forward FFTs give the unnormalized DFT, packed as [DC, -Nyquist,
/// Re 1, Im 1, ...], within the fixed-point error.
#[test]
fn forward_is_dft() {
    let mut rng = Rng(1);
    for m in [128, 256] {
        for _ in 0..20 {
            let mut x = [0; MAX_M];
            for v in &mut x[..m] {
                *v = rng.range(1 << 21);
            }
            let mut y = [0; MAX_M];
            if m == 128 {
                fft::forward_128(first(&mut x), first(&mut y));
            } else {
                fft::forward_256(&x, &mut y);
            }
            let dft = |k: usize| {
                let (mut re, mut im) = (0.0, 0.0);
                for (n, &v) in x[..m].iter().enumerate() {
                    let a = -2.0 * core::f64::consts::PI * (k * n % m) as f64 / m as f64;
                    re += f64::from(v) * a.cos();
                    im += f64::from(v) * a.sin();
                }
                (re, im)
            };
            let mut want = Vec::new();
            want.push(dft(0).0);
            want.push(-dft(m / 2).0);
            for k in 1..m / 2 {
                let (re, im) = dft(k);
                want.extend([re, im]);
            }
            let rms = (want.iter().map(|v| v * v).sum::<f64>() / m as f64).sqrt();
            for (k, (&got, &want)) in y[..m].iter().zip(&want).enumerate() {
                let err = f64::from(got) - want;
                assert!(
                    err.abs() < rms / 4096.0,
                    "M {m} word {k}: {got} for {want:.0}"
                );
            }
        }
    }
}

/// With unit gains, analysis then synthesis gives the error block back,
/// D samples late.
#[test]
fn unit_gains_reconstruct() {
    let mut rng = Rng(2);
    for b in [80, 160] {
        let g = Geometry::new(b);
        let mut frame = Frame::new();
        let mut sp = Box::new(Spectra::new());
        let err: Vec<i16> = (0..20 * b).map(|_| rng.range(30000) as i16).collect();
        let mut out = Vec::new();
        for block in err.chunks_exact(b) {
            let mic: Vec<i16> = (0..b).map(|_| rng.range(32767) as i16).collect();
            frame.input(&mic, g);
            frame.analyze(block, &mut sp, g);
            let mut o = [0; 160];
            frame.synthesize(&mut sp, &mut o[..b], g);
            out.extend_from_slice(&o[..b]);
        }
        for (n, (&o, &e)) in out[g.d..].iter().zip(&err).enumerate() {
            assert!(
                (i32::from(o) - i32::from(e)).abs() <= 4,
                "B {b} sample {n}: {o} for {e}"
            );
        }
    }
}
