//! The canceller's tunable parameters, named and scaled as stock's
//! `DSP_EAC_STRUCT` fields, and stock's values for each path.

use core::mem::size_of;

/// Bins of [`Params::dens_gamma_e_fact`]: stock's 129 for the 256-point
/// FFT, and a pad.
pub const GAMMA_E_FACT_LEN: usize = 130;

/// The tunable fields of stock's `DSP_EAC_STRUCT`.  Q formats are stock's:
/// e.g., `nlms_twoalpha` is Q15 and `dens_gamma_e_high` Q8.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Params {
    /// Nonlinear attenuation rules: words 0, 2, and 4 hold a bin range
    /// (start in bits 15:0, length less one in bits 31:16), and words 1, 3,
    /// and 5 the threshold.  Words 6 to 9 are unused.
    pub dens_nl_att_buf: [u32; 10],
    /// Intermodulation rule: bytes {lo, hi, flo, fhi}, a threshold, and a
    /// floor.
    pub dens_imd_att_buf: [u32; 3],
    /// Per-bin echo overestimation, Q12.
    pub dens_gamma_e_fact: [i16; GAMMA_E_FACT_LEN],
    pub lsp_atten_range: i16,
    pub echo_path_delay: i16,
    pub nlms_path_change_th: i16,
    pub nlms_taps: i16,
    pub nlms_bg_taps: i16,
    pub nlms_erl: i16,
    pub nlms_twoalpha: i16,
    pub nlms_preset_coefs: i16,
    pub spdet_x_clip: i16,
    pub dens_limitns: i16,
    pub dens_nfe_blocksize: i16,
    pub dens_nfe_delta_s: i16,
    pub dens_nfe_delta_f: i16,
    pub dens_tail_alpha: i16,
    pub dens_tail_portion: i16,
    pub spdet_cc: i16,
    pub spdet_echo_fact: i16,
    pub dens_gamma_n: i16,
    pub dens_f_mod_fact: i16,
    pub dens_gamma_e_high: i16,
    pub dens_gamma_e_low: i16,
    pub dens_gamma_e_dt: i16,
    pub dens_nl_atten: i16,
    pub dens_cni_level: i16,
    pub beta_s: i16,
    pub beta_f: i16,
    pub dens_nl_atten_high: i16,
    pub dens_nl_atten_dt: i16,
    pub dens_fast_beta_dt: i16,
    pub dens_tail_alpha_dt: i16,
    pub dens_tail_portion_dt: i16,
    pub spdet_hangover: i16,
    pub dens_nfe_max: i16,
    pub dens_gamma_n_low: i16,
    pub dens_gain_zero_thres: i16,
    pub dens_residual_echo_atten: i16,
    pub dens_gain_zero_cnt_thres: i16,
    pub dens_gamma_e_rescue: i16,
    pub dens_gamma_e_step: i16,
    pub dens_gamma_e_rescue_start: i16,
    pub spdet_echo_fact_low: i16,
    pub spdet_dbl_count_thres: i16,
    pub spdet_max_freq: i16,
    pub spdet_dbl_count_max: i16,
    pub dens_gamma_e_step_start: i16,
    pub nlms_twoalpha_high: i16,
    pub nlms_twoalpha_step: i16,
    pub nlms_erle_step: i16,
    pub nlms_erle_range: i16,
    pub dens_nfe5_initlevel: i16,
}

/// 32-bit words of [`Params`].
pub const PARAMS_WORDS: usize = size_of::<Params>() / 4;

const _: () = assert!(size_of::<Params>() == 412);

/// A path, with stock's tuning for the path.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Profile {
    Handset = 0,
    Headset = 1,
    Speaker = 2,
}

impl Profile {
    pub fn from_index(n: u32) -> Option<Profile> {
        match n {
            0 => Some(Profile::Handset),
            1 => Some(Profile::Headset),
            2 => Some(Profile::Speaker),
            _ => None,
        }
    }

    /// The values stock's CSS runs this path with.
    pub const fn params(self) -> Params {
        let mut p = STARTUP;
        p.echo_path_delay = 10;
        p.nlms_path_change_th = 25856;
        p.dens_limitns = 8192;
        p.dens_tail_alpha = 29440;
        p.dens_gamma_e_dt = 224;
        p.dens_nl_att_buf[1] = 0x8000;
        p.dens_tail_alpha_dt = 28672;
        p.spdet_hangover = 100;
        p.dens_gamma_e_rescue = 1792;
        p.dens_gamma_e_step = 48;
        p.dens_gamma_e_rescue_start = 1792;
        p.spdet_max_freq = 48;
        p.dens_gamma_e_step_start = 32;
        p.nlms_twoalpha_high = 28672;
        match self {
            Profile::Handset | Profile::Headset => {
                if let Profile::Headset = self {
                    p.dens_limitns = 4096;
                }
                p.spdet_echo_fact = 304;
                p.dens_gamma_e_high = 384;
                p.dens_nl_att_buf[0] = 0x30006;
                p.dens_nl_att_buf[2] = 0x80011;
                p.dens_nl_atten_high = 32;
                p.dens_nl_atten_dt = 5;
                p.dens_gamma_e_fact = gamma_e_fact([6144, 4096, 8192, 8192, 6144, 6144]);
            }
            Profile::Speaker => {
                p.spdet_echo_fact = 336;
                p.dens_gamma_e_high = 336;
                p.dens_nl_att_buf[0] = 0x100000;
                p.dens_nl_atten_high = 256;
                p.dens_nl_atten_dt = 16;
                p.spdet_echo_fact_low = 304;
                p.dens_gamma_e_fact = gamma_e_fact([12288, 4096, 4096, 12288, 12288, 20480]);
            }
        }
        p
    }
}

/// Stock's per-bin factors from the values of bins 0, 1-61, 62-63, 64-67,
/// 68-114, and 115-128.
const fn gamma_e_fact(v: [i16; 6]) -> [i16; GAMMA_E_FACT_LEN] {
    let mut f = [4096; GAMMA_E_FACT_LEN];
    let mut k = 0;
    while k < 129 {
        f[k] = match k {
            0 => v[0],
            1..=61 => v[1],
            62..=63 => v[2],
            64..=67 => v[3],
            68..=114 => v[4],
            _ => v[5],
        };
        k += 1;
    }
    f
}

/// Stock's values after the CSS's startup, before a path's tuning.
const STARTUP: Params = Params {
    dens_nl_att_buf: [0; 10],
    dens_imd_att_buf: [0; 3],
    dens_gamma_e_fact: gamma_e_fact([8192, 4096, 4096, 8192, 8192, 20480]),
    lsp_atten_range: 8192,
    echo_path_delay: 0,
    nlms_path_change_th: 20480,
    nlms_taps: 400,
    nlms_bg_taps: 50,
    nlms_erl: 64,
    nlms_twoalpha: 8192,
    nlms_preset_coefs: 5,
    spdet_x_clip: 7951,
    dens_limitns: 6656,
    dens_nfe_blocksize: 150,
    dens_nfe_delta_s: 8192,
    dens_nfe_delta_f: 16384,
    dens_tail_alpha: 26112,
    dens_tail_portion: 984,
    spdet_cc: 512,
    spdet_echo_fact: 352,
    dens_gamma_n: 256,
    dens_f_mod_fact: 0,
    dens_gamma_e_high: 256,
    dens_gamma_e_low: 128,
    dens_gamma_e_dt: 128,
    dens_nl_atten: 1024,
    dens_cni_level: 6656,
    beta_s: 32358,
    beta_f: 28672,
    dens_nl_atten_high: 1024,
    dens_nl_atten_dt: 256,
    dens_fast_beta_dt: 3,
    dens_tail_alpha_dt: 0,
    dens_tail_portion_dt: 0,
    spdet_hangover: 10,
    dens_nfe_max: 32767,
    dens_gamma_n_low: 0,
    dens_gain_zero_thres: 32,
    dens_residual_echo_atten: 32767,
    dens_gain_zero_cnt_thres: 80,
    dens_gamma_e_rescue: 1536,
    dens_gamma_e_step: 64,
    dens_gamma_e_rescue_start: 1536,
    spdet_echo_fact_low: 0,
    spdet_dbl_count_thres: 5,
    spdet_max_freq: 129,
    spdet_dbl_count_max: 50,
    dens_gamma_e_step_start: 64,
    nlms_twoalpha_high: 8192,
    nlms_twoalpha_step: 50,
    nlms_erle_step: 17203,
    nlms_erle_range: 6,
    dens_nfe5_initlevel: 328,
};

/// Why [`crate::Eac::reset`] refused a configuration.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    /// The rate is neither 8 nor 16 kHz.
    Rate = 1,
    /// A mode bit that the canceller does not implement.
    Mode = 2,
    /// `nlms_taps` or `nlms_bg_taps` is out of range.
    Taps = 3,
    /// `echo_path_delay` is out of range.
    Delay = 4,
}

/// The most foreground taps.
pub const MAX_TAPS: usize = 400;
/// The most background taps.
pub const MAX_BG_TAPS: usize = 48;
/// The longest `echo_path_delay`, in samples.
pub const MAX_DELAY: usize = 160;

impl Params {
    // SAFETY: every field is an integer.
    pub(crate) const ZERO: Params = unsafe { core::mem::zeroed() };

    /// Checks the fields that size the buffers.
    pub fn validate(&self) -> Result<(), Error> {
        let taps = (self.nlms_taps as u16 & !7) as usize;
        let bg = (self.nlms_bg_taps as u16 & !7) as usize;
        if self.nlms_taps < 8 || taps > MAX_TAPS || self.nlms_bg_taps < 8 || bg > MAX_BG_TAPS {
            return Err(Error::Taps);
        }
        if self.echo_path_delay < 0 || self.echo_path_delay as usize > MAX_DELAY {
            return Err(Error::Delay);
        }
        Ok(())
    }

    /// The parameters as 32-bit words, for the shared memory.
    pub fn to_words(&self) -> [u32; PARAMS_WORDS] {
        // SAFETY: `Params` is `repr(C)` plain data of that size, without
        // padding.
        unsafe { core::mem::transmute_copy(self) }
    }

    pub fn from_words(words: &[u32; PARAMS_WORDS]) -> Params {
        // SAFETY: as in `to_words`; every bit pattern is a valid `Params`.
        unsafe { core::mem::transmute_copy(words) }
    }
}
