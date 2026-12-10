//! Jitter buffer: the play-out adjustment.

use crate::data::{DBG_FLAGS, DecCtrl, JB_TRACE_ACTION, JB_TRACE_CODE, JB_TRACE_DECISION};

/// Set `JbState::adjust` so that the delay estimates move
/// into the band from the low limit to the size, and leave the branch
/// taken in `JB_TRACE_CODE`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn jb_calc_size_adjust(ctx: *mut DecCtrl) {
    unsafe {
        let jb = (*ctx).jb.get();
        let read = (*jb).read.get();
        let low = ((*jb).low_limit as u32) << 16;
        let high = ((*jb).high_limit as u32) << 16;
        let max = (*jb).delay_max.0;
        let min = (*jb).delay_min.0;
        let size = (*jb).buf_size.0;
        let fill = ((*jb).fill as u32) << 16;
        (*jb).adjust = 0;
        let kind = (*read).kind as i16 >> 8;
        if *DBG_FLAGS & 0x200 != 0 {
            *JB_TRACE_DECISION = kind as u16;
            // Without a node, this reads data address 0, which is memory.
            *JB_TRACE_ACTION = (*(*read).node.get()).slot_len & 0xff;
        }
        *JB_TRACE_CODE = 1;
        if (*jb).empty != 0 {
            return;
        }
        // The head is free, or holds no frame after a packet's last one.
        let idle = kind == -1 || (kind == 0 && (*jb).last_kind == 0);
        // What the band lacks at both ends together, positive when the
        // delay is to grow.
        let both = size.wrapping_add(low).wrapping_sub(max).wrapping_sub(min);
        if max < size {
            if min >= low {
                *JB_TRACE_CODE = 4;
                if kind == 0 && (*jb).last_kind == 0 {
                    *JB_TRACE_CODE = 5;
                    (*jb).adjust = (both as i32 >> 17) as u16;
                }
            } else {
                *JB_TRACE_CODE = 6;
                if idle {
                    *JB_TRACE_CODE = 7;
                    let mut step = both as i32 >> 1;
                    let room = size.wrapping_sub(max) as i32;
                    if step > room {
                        *JB_TRACE_CODE = 8;
                        step = room;
                    }
                    (*jb).adjust = (step >> 16) as u16;
                }
            }
        } else if min >= low {
            *JB_TRACE_CODE = 0xa;
            if idle {
                *JB_TRACE_CODE = 0xb;
                let mut step = min.wrapping_sub(low) as i32;
                let half = (both.wrapping_neg() >> 1) as i32;
                if step > half {
                    *JB_TRACE_CODE = 0xc;
                    step = half;
                }
                (*jb).adjust = ((step >> 16) as u16).wrapping_neg();
            } else {
                *JB_TRACE_CODE = 0xd;
                if max <= high || fill <= high || (*ctx).jb_cfg & 0x20 != 0 {
                    return;
                }
                *JB_TRACE_CODE = 0xe;
                let len = (*(*read).node.get()).slot_len & 0xff;
                if min.wrapping_sub(low) >= (len as u32) << 16 {
                    *JB_TRACE_CODE = 0xf;
                    (*jb).adjust = len.wrapping_neg();
                }
            }
        } else {
            *JB_TRACE_CODE = 0x10;
            if idle {
                let step = (low.wrapping_sub(min) as i32).min(high.wrapping_sub(max) as i32);
                if step < 0 {
                    *JB_TRACE_CODE = 0x13;
                } else {
                    *JB_TRACE_CODE = 0x14;
                    (*jb).adjust = (step >> 16) as u16;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::jb::fixture::*;
    use crate::mem::host;

    const LAST_KIND: u16 = JB + 0x1b;
    const FILL: u16 = JB + 0x2d;
    const HIGH: u16 = JB + 0x33;
    const ADJUST: u16 = JB + 0x3a;
    const EMPTY: u16 = JB + 0x3d;

    /// Limits 0x28 and 0x500, a size of 0x50, and a free head.
    fn start() -> *mut DecCtrl {
        let (ctx, _) = setup();
        host::poke(JB + 0x32, &[0x28, 0x500]);
        set_long(JB + 0x34, 0x50_0000);
        host::poke(DESCS, &[0xff00, 0, 0, 0, NODES]);
        host::poke(NODES, &[0x0350]);
        ctx
    }

    /// The trace code and the adjustment for the delay estimates.
    fn run(ctx: *mut DecCtrl, max: u32, min: u32) -> (u16, u16) {
        set_long(JB + 0x2e, max);
        set_long(JB + 0x30, min);
        host::poke(ADJUST, &[0x5555]);
        unsafe { jb_calc_size_adjust(ctx) };
        (host::peek(0xfffc), host::peek(ADJUST))
    }

    #[test]
    fn empty_buffer_and_trace_cells() {
        let _mem = host::fresh();
        let ctx = start();
        host::poke(EMPTY, &[1]);
        host::poke(0xfffa, &[0x1111, 0x2222]);
        assert_eq!(run(ctx, 0x30_0000, 0x30_0000), (1, 0));
        assert_eq!(host::peeks(0xfffa, 2), [0x1111, 0x2222]);
        // The decision cell takes the head's kind with the sign, and the
        // action cell the length of the head's first frame.
        host::poke(0x6b, &[0x200]);
        assert_eq!(run(ctx, 0x30_0000, 0x30_0000), (1, 0));
        assert_eq!(host::peeks(0xfffa, 2), [0xffff, 0x50]);
    }

    #[test]
    fn delay_inside_the_band() {
        let _mem = host::fresh();
        let ctx = start();
        // Only a head without a frame after a packet's end adjusts.
        assert_eq!(run(ctx, 0x30_0000, 0x30_0000), (4, 0));
        host::poke(DESCS, &[0x0100]);
        assert_eq!(run(ctx, 0x30_0000, 0x30_0000), (4, 0));
        host::poke(DESCS, &[0x0003]);
        host::poke(LAST_KIND, &[1]);
        assert_eq!(run(ctx, 0x30_0000, 0x30_0000), (4, 0));
        host::poke(LAST_KIND, &[0]);
        // (0x50 + 0x28 - 0x30 - 0x30) / 2 = 0xc.
        assert_eq!(run(ctx, 0x30_0000, 0x30_0000), (5, 0xc));
        // (0x50 + 0x28 - 0x30 - 0x60) / 2 = -0xc.
        assert_eq!(run(ctx, 0x30_0000, 0x60_0000), (5, 0xfff4));
        // The minimum after a reset is above the low limit as an
        // unsigned value: (0x78_0000 - 0x30_0000 + 1) >> 17 = 0x24.
        assert_eq!(run(ctx, 0x30_0000, 0xffff_ffff), (5, 0x24));
    }

    #[test]
    fn delay_below_the_band() {
        let _mem = host::fresh();
        let ctx = start();
        // (0x50 + 0x28 - 0x40 - 0x20) / 2 = 0xc, and the size is 0x10
        // above the maximum.
        assert_eq!(run(ctx, 0x40_0000, 0x20_0000), (7, 0xc));
        // (0x50 + 0x28 - 0x4c - 0x10) / 2 = 0xe, but the size is only 4
        // above the maximum.
        assert_eq!(run(ctx, 0x4c_0000, 0x10_0000), (8, 4));
        host::poke(DESCS, &[0]);
        assert_eq!(run(ctx, 0x40_0000, 0x20_0000), (7, 0xc));
        host::poke(LAST_KIND, &[2]);
        assert_eq!(run(ctx, 0x40_0000, 0x20_0000), (6, 0));
        host::poke(DESCS, &[0x0100]);
        host::poke(LAST_KIND, &[0]);
        assert_eq!(run(ctx, 0x40_0000, 0x20_0000), (6, 0));
    }

    #[test]
    fn delay_above_the_band_with_an_idle_head() {
        let _mem = host::fresh();
        let ctx = start();
        // The minimum is 8 above the low limit, and half of
        // 0x60 + 0x30 - 0x50 - 0x28 is 0xc.
        assert_eq!(run(ctx, 0x60_0000, 0x30_0000), (0xb, 0xfff8));
        // The minimum is 0x18 above the low limit, and half of
        // 0x54 + 0x40 - 0x50 - 0x28 is 0xe.
        assert_eq!(run(ctx, 0x54_0000, 0x40_0000), (0xc, 0xfff2));
    }

    #[test]
    fn delay_above_the_band_with_a_frame_at_the_head() {
        let _mem = host::fresh();
        let ctx = start();
        host::poke(DESCS, &[0x0100]);
        host::poke(FILL, &[0x60]);
        // Maximum and fill must both exceed the high limit.
        assert_eq!(run(ctx, 0x60_0000, 0x80_0000), (0xd, 0));
        host::poke(HIGH, &[0x50]);
        host::poke(FILL, &[0x50]);
        assert_eq!(run(ctx, 0x60_0000, 0x80_0000), (0xd, 0));
        host::poke(FILL, &[0x60]);
        host::poke(CTX + 8, &[0x20]);
        assert_eq!(run(ctx, 0x60_0000, 0x80_0000), (0xd, 0));
        host::poke(CTX + 8, &[0]);
        // The frame of 0x50 is dropped only when the minimum stays at
        // or above the low limit: 0x30 - 0x28 < 0x50 <= 0x80 - 0x28.
        assert_eq!(run(ctx, 0x60_0000, 0x30_0000), (0xe, 0));
        assert_eq!(run(ctx, 0x60_0000, 0x80_0000), (0xf, 0xffb0));
    }

    #[test]
    fn band_wider_than_the_limits() {
        let _mem = host::fresh();
        let ctx = start();
        // min(0x28 - 0x20, 0x500 - 0x60) = 8.
        assert_eq!(run(ctx, 0x60_0000, 0x20_0000), (0x14, 8));
        // min(0x28 - 0x20, 0x50 - 0x60) is negative.
        host::poke(HIGH, &[0x50]);
        assert_eq!(run(ctx, 0x60_0000, 0x20_0000), (0x13, 0));
        host::poke(DESCS, &[0x0100]);
        assert_eq!(run(ctx, 0x60_0000, 0x20_0000), (0x10, 0));
    }
}
