//! The spectra that the framing and the post-filter share for a block.

/// The largest FFT.
pub const MAX_M: usize = 256;
/// The most bins.
pub const MAX_M2: usize = MAX_M / 2 + 1;

/// A block's frame sizes, as stock's `EAC_reset` derives them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Geometry {
    /// New samples a block (stock's `B`): 80 or 160.
    pub b: usize,
    /// The FFT size (`M`): 128 or 256.
    pub m: usize,
    /// The overlap (`D`): 48 or 96.
    pub d: usize,
    /// The bins (`M2`): 65 or 129.
    pub m2: usize,
}

impl Geometry {
    pub const ZERO: Geometry = Geometry {
        b: 0,
        m: 0,
        d: 0,
        m2: 0,
    };

    pub const fn new(b: usize) -> Geometry {
        let m = 2 * b - 32 * (b / 80);
        Geometry {
            b,
            m,
            d: m - b,
            m2: m / 2 + 1,
        }
    }
}

/// Spectra are packed real: word 0 is DC, word 1 Nyquist, and words 2k and
/// 2k + 1 the real and imaginary parts of bin k.  Magnitudes are by bin.
pub struct Spectra {
    /// The microphone's spectrum, stock's `zbuf`.
    pub z: [i32; MAX_M],
    /// The adaptive filter's error spectrum, stock's `rbuf`; the
    /// post-filter's output.
    pub r: [i32; MAX_M],
    /// The echo estimate's spectrum, Z - R, in stock's `fft_buffer`.
    pub y: [i32; MAX_M],
    /// |Z|, stock's `zbufM2`.
    pub zm: [i32; MAX_M2],
    /// |R|, stock's `rbufM2`.
    pub rm: [i32; MAX_M2],
    /// |Y|, stock's `ebufM2`.
    pub ym: [i32; MAX_M2],
}

impl Spectra {
    pub const fn new() -> Spectra {
        Spectra {
            z: [0; MAX_M],
            r: [0; MAX_M],
            y: [0; MAX_M],
            zm: [0; MAX_M2],
            rm: [0; MAX_M2],
            ym: [0; MAX_M2],
        }
    }
}
