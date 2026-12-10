//! Jitter buffer: the size estimators.

use crate::data::{DecCtrl, RTP_TIMESTAMP};
use crate::jb::JbState;
use crate::mem::U32;

/// Let the size follow the estimate: up at once and down by a fraction
/// of the difference, within the limits of `ECMD_COD_CHJB`.
unsafe fn follow(ctx: *mut DecCtrl, estimate: u32) {
    unsafe {
        let jb = (*ctx).jb.get();
        let mut size = (*jb).buf_size.0;
        if estimate > size {
            size = estimate;
        } else {
            size = size.wrapping_sub(size.wrapping_sub(estimate) >> (*ctx).jb_decay_shift);
        }
        let max = ((*ctx).jb_max_size as u32) << 16;
        if size > max {
            size = max;
        }
        let min = ((*ctx).jb_min_size as u32) << 16;
        if size < min {
            size = min;
        }
        (*jb).buf_size = U32(size);
    }
}

/// The estimator without PJE.  `delta` is the change of the
/// transit time, and `late` is nonzero for a packet that came too late.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn jb_estimate_size_simple(ctx: *mut DecCtrl, delta: i32, late: u16) {
    unsafe {
        let jb = (*ctx).jb.get();
        let scaled = delta.unsigned_abs().wrapping_mul((*ctx).jb_scaling as u32) as i32 >> 4;
        let mut sample = scaled as u32;
        if late != 0 {
            sample = sample.wrapping_mul((*ctx).jb_late_factor as u32);
        }
        let sample = (sample as u16 as u32) << 16;
        let mut jitter = (*jb).jitter.0;
        let step = sample.wrapping_sub(jitter) as i32 >> (*ctx).jb_late_scaling;
        jitter = jitter.wrapping_add(step as u32);
        (*jb).jitter = U32(jitter);
        follow(ctx, jitter);
    }
}

/// The estimator with PJE, bit 6 of the configuration.  A
/// late packet changes no word.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn jb_estimate_size_pje(ctx: *mut DecCtrl, delta: i32, late: u16) {
    unsafe {
        if late != 0 {
            return;
        }
        let jb = (*ctx).jb.get();
        let shift = (*ctx).jb_late_scaling;
        let sum = ((*jb).pje_sum.0 as i32)
            .wrapping_add(delta)
            .clamp(-0x8000, 0x7fff);
        let now = sum << 16;
        let mut max = (*jb).pje_max.0 as i32;
        max = if max > now {
            max.wrapping_sub(max.wrapping_sub(now) >> shift)
        } else {
            now
        };
        let mut min = (*jb).pje_min.0 as i32;
        min = if min < now {
            min.wrapping_add(now.wrapping_sub(min) >> shift)
        } else {
            now
        };
        let range = max.wrapping_sub(min) as u32;
        (*jb).pje_sum = U32(sum.wrapping_sub(min >> 16) as u32);
        (*jb).pje_max = U32(range);
        (*jb).pje_min = U32(0);
        follow(ctx, range.wrapping_mul((*ctx).jb_scaling as u32) >> 4);
    }
}

/// Arrival time less timestamp of the packet's end.
unsafe fn transit(jb: *mut JbState) -> u32 {
    unsafe {
        (*RTP_TIMESTAMP)
            .0
            .wrapping_sub((*jb).ts.0)
            .wrapping_sub((*jb).frame_samples as u32)
    }
}

unsafe fn set_limits(ctx: *mut DecCtrl, size: u16) {
    unsafe {
        let jb = (*ctx).jb.get();
        (*jb).high_limit = size.wrapping_add((*ctx).jb_high_margin);
        (*jb).low_limit = ((size as u32 * (*ctx).jb_low_factor as u32) >> 15) as u16;
    }
}

/// The size and its limits after a packet.  A fixed buffer
/// takes them from the configuration; an adaptive one starts at the
/// initial size and then runs an estimator for each packet with frames.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn jb_update_size(ctx: *mut DecCtrl, late: u16) {
    unsafe {
        let jb = (*ctx).jb.get();
        let initial = (*ctx).jb_initial_size;
        if (*ctx).jb_adaptive == 0 {
            (*jb).buf_size = U32((initial as u32) << 16);
            (*jb).high_limit = (*ctx).jb_max_size;
            (*jb).low_limit = (*ctx).jb_min_size;
        } else if (*jb).adaptive == 0 {
            (*jb).buf_size = U32((initial as u32) << 16);
            set_limits(ctx, initial);
            (*jb).transit = U32(transit(jb));
            (*jb).jitter = (*jb).buf_size;
            (*jb).pje_sum = U32(0);
            (*jb).pje_max = U32(0);
            (*jb).pje_min = U32(0);
        } else if (*jb).frame_kind == 1 {
            let now = transit(jb);
            let delta = now.wrapping_sub((*jb).transit.0) as i32;
            (*jb).transit = U32(now);
            if (*ctx).jb_cfg & 0x40 != 0 {
                jb_estimate_size_pje(ctx, delta, late);
            } else {
                jb_estimate_size_simple(ctx, delta, late);
            }
            set_limits(ctx, ((*jb).buf_size.0 >> 16) as u16);
        }
        (*jb).adaptive = (*ctx).jb_adaptive;
        let size = (*jb).buf_size.0;
        let stats = &mut (*jb).stats;
        if size > (stats.max_buf_size as u32) << 16 {
            stats.max_buf_size = (size >> 16) as u16;
        }
        if size < (stats.min_buf_size as u32) << 16 {
            stats.min_buf_size = (size >> 16) as u16;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::jb::fixture::*;
    use crate::mem::host;

    #[test]
    fn simple_estimator() {
        let _mem = host::fresh();
        let (ctx, _) = setup();
        host::poke(CTX + 0xa, &[0x10]);
        host::poke(CTX + 0xc, &[0]);
        set_long(JB + 0x36, 0x20_0000);
        set_long(JB + 0x34, 0x20_0000);
        // The size follows a larger estimate at once.
        unsafe { jb_estimate_size_simple(ctx, -80, 0) };
        assert_eq!((long(JB + 0x36), long(JB + 0x34)), (0x23_0000, 0x23_0000));
        // A late packet counts twice.
        unsafe { jb_estimate_size_simple(ctx, 80, 1) };
        assert_eq!((long(JB + 0x36), long(JB + 0x34)), (0x2a_d000, 0x2a_d000));
        // The size decays by 1/128 of the difference.
        set_long(JB + 0x36, 0x20_0000);
        set_long(JB + 0x34, 0x40_0000);
        unsafe { jb_estimate_size_simple(ctx, 0, 0) };
        assert_eq!((long(JB + 0x36), long(JB + 0x34)), (0x1e_0000, 0x3f_bc00));
    }

    #[test]
    fn estimate_stays_within_the_configured_sizes() {
        let _mem = host::fresh();
        let (ctx, _) = setup();
        host::poke(CTX + 0xa, &[0x10]);
        host::poke(CTX + 0xc, &[0x30, 0x40]);
        set_long(JB + 0x36, 0x60_0000);
        set_long(JB + 0x34, 0x20_0000);
        unsafe { jb_estimate_size_simple(ctx, 0x60, 0) };
        assert_eq!(long(JB + 0x34), 0x40_0000);
        set_long(JB + 0x36, 0);
        set_long(JB + 0x34, 0x30_0100);
        unsafe { jb_estimate_size_simple(ctx, 0, 0) };
        assert_eq!(long(JB + 0x34), 0x30_0000);
    }

    #[test]
    fn pje_estimator() {
        let _mem = host::fresh();
        let (ctx, _) = setup();
        host::poke(CTX + 0xa, &[0x10]);
        host::poke(CTX + 0xc, &[0]);
        set_long(JB + 0x34, 0x20_0000);
        unsafe { jb_estimate_size_pje(ctx, 100, 1) };
        assert_eq!((long(JB + 0x5a), long(JB + 0x34)), (0, 0x20_0000));
        unsafe { jb_estimate_size_pje(ctx, 100, 0) };
        assert_eq!(
            (long(JB + 0x5a), long(JB + 0x5c), long(JB + 0x5e)),
            (94, 0x5d_c000, 0)
        );
        assert_eq!(long(JB + 0x34), 0x5d_c000);
        // The sum stops at -0x8000, the maximum decays toward the
        // negative value, and the minimum takes the value.
        set_long(JB + 0x5a, 0xffff_8010);
        unsafe { jb_estimate_size_pje(ctx, -0x100, 0) };
        assert_eq!(long(JB + 0x5a), 0);
        assert_eq!(long(JB + 0x5c), 0x8857_e400);
    }

    #[test]
    fn fixed_and_first_adaptive_sizes() {
        let _mem = host::fresh();
        let (ctx, _) = setup();
        host::poke(CTX + 0xb, &[0x50]);
        host::poke(JB + 0x48, &[0, 0xffff]);
        unsafe { jb_update_size(ctx, 0) };
        assert_eq!(host::peeks(JB + 0x32, 4), [0x28, 0x500, 0, 0x50]);
        assert_eq!(host::peeks(JB + 0x48, 2), [0x50, 0x50]);
        // The first adaptive packet starts the estimators.
        host::poke(CTX + 9, &[1]);
        set_long(0xee5, 10_000);
        set_long(JB + 0x25, 9_000);
        host::poke(JB + 0x29, &[160]);
        set_long(JB + 0x5c, 5);
        unsafe { jb_update_size(ctx, 0) };
        assert_eq!(host::peeks(JB + 0x32, 4), [0x10, 0x190, 0, 0x50]);
        assert_eq!((long(JB + 0x36), long(JB + 0x38)), (0x50_0000, 840));
        assert_eq!((long(JB + 0x5c), host::peek(JB + 0x3e)), (0, 1));
    }

    #[test]
    fn adaptive_size_follows_packets_with_frames() {
        let _mem = host::fresh();
        let (ctx, _) = setup();
        host::poke(CTX + 8, &[0x1001, 1, 0x10, 0x50]);
        host::poke(JB + 0x3e, &[1]);
        host::poke(JB + 0x48, &[0x50, 0x50]);
        set_long(0xee5, 10_000);
        set_long(JB + 0x25, 9_000);
        host::poke(JB + 0x29, &[160]);
        set_long(JB + 0x34, 0x50_0000);
        set_long(JB + 0x36, 0x50_0000);
        set_long(JB + 0x38, 600);
        // A packet without a frame changes no size.
        unsafe { jb_update_size(ctx, 0) };
        assert_eq!((long(JB + 0x34), long(JB + 0x38)), (0x50_0000, 600));
        // 240 samples of delay: the estimate goes to 0x50 + (240 - 0x50) / 16.
        host::poke(JB + 0x21, &[1]);
        unsafe { jb_update_size(ctx, 0) };
        assert_eq!((long(JB + 0x34), long(JB + 0x38)), (0x5a_0000, 840));
        assert_eq!(host::peeks(JB + 0x32, 2), [0x12, 0x19a]);
        assert_eq!(host::peeks(JB + 0x48, 2), [0x5a, 0x50]);
        // With PJE the other estimator runs.
        host::poke(CTX + 8, &[0x1041]);
        set_long(JB + 0x25, 8_990);
        unsafe { jb_update_size(ctx, 0) };
        assert_eq!(long(JB + 0x5a), 10);
    }
}
