//! The ARMv5TE DSP operations that stock's code uses, with their exact
//! results.

/// `SMLAWB`: `acc + ((a * b) >> 16)`, with the 48-bit product and a
/// wrapping add.
#[cfg(not(target_arch = "arm"))]
#[inline(always)]
pub fn smlawb(acc: i32, a: i32, b: i16) -> i32 {
    acc.wrapping_add(((i64::from(a) * i64::from(b)) >> 16) as i32)
}

// On the ARM, LLVM makes an `SMULL`, or a `UMULL` and an `MLA`, of the
// 64-bit product.
#[cfg(target_arch = "arm")]
#[inline(always)]
pub fn smlawb(acc: i32, a: i32, b: i16) -> i32 {
    let r;
    // SAFETY: one multiply on registers.
    unsafe {
        core::arch::asm!(
            "smlawb {r}, {a}, {b}, {acc}",
            r = lateout(reg) r,
            a = in(reg) a,
            b = in(reg) i32::from(b),
            acc = in(reg) acc,
            options(pure, nomem, nostack, preserves_flags),
        );
    }
    r
}

/// `SMULWB`: `(a * b) >> 16`, the 48-bit product's top 32 bits.
#[cfg(not(target_arch = "arm"))]
#[inline(always)]
pub fn smulwb(a: i32, b: i16) -> i32 {
    ((i64::from(a) * i64::from(b)) >> 16) as i32
}

#[cfg(target_arch = "arm")]
#[inline(always)]
pub fn smulwb(a: i32, b: i16) -> i32 {
    let r;
    // SAFETY: one multiply on registers.
    unsafe {
        core::arch::asm!(
            "smulwb {r}, {a}, {b}",
            r = lateout(reg) r,
            a = in(reg) a,
            b = in(reg) i32::from(b),
            options(pure, nomem, nostack, preserves_flags),
        );
    }
    r
}

/// `SMULBB`: the 16 x 16 product.
#[inline(always)]
pub fn smulbb(a: i16, b: i16) -> i32 {
    i32::from(a) * i32::from(b)
}

/// `SMULL`: the 64-bit product.
#[inline(always)]
pub fn smull(a: i32, b: i32) -> i64 {
    i64::from(a) * i64::from(b)
}

/// Clips to [-32768, 32767].
#[inline(always)]
pub fn sat16(a: i32) -> i16 {
    a.clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16
}

/// The sum of squares, as `SMLALBB` and `SMLALTT` give.
pub fn energy(x: &[i16]) -> i64 {
    // Two squares fit a u32.
    let (pairs, odd) = x.as_chunks::<2>();
    let odd = odd.iter().fold(0, |a, &v| a + i64::from(smulbb(v, v)));
    pairs.iter().fold(odd, |a, &[u, v]| {
        a + i64::from(smulbb(u, u) as u32 + smulbb(v, v) as u32)
    })
}
