//! LLVM's `__sync_*_8` functions, which it calls for every 64-bit atomic
//! operation on ARMv5: a processor without a 64-bit exclusive load or
//! store.  Each is a loop over the kernel's `__kuser_cmpxchg64` (Linux 3.1
//! and later).  A program for `armv5te-odp-linux-musleabi` links them with
//! `use odp_atomic64 as _;`.
#![no_std]
#![cfg(all(target_arch = "arm", target_os = "linux"))]

use core::arch::asm;
use core::mem::transmute;

/// Stores `*new` in `*ptr` if `*ptr` is `*old`, atomically; true if it did.
unsafe fn cmpxchg64(old: &u64, new: &u64, ptr: *mut u64) -> bool {
    let f: extern "C" fn(*const u64, *const u64, *mut u64) -> u32 =
        unsafe { transmute(0xffff_0f60usize as *const ()) };
    f(old, new, ptr) == 0
}

/// Replaces `*ptr` with `f(*ptr)` atomically, and returns the value it
/// replaced.  The two loads may read halves of two values; the exchange
/// then fails, and the loop loads again.
unsafe fn update(ptr: *mut u64, f: impl Fn(u64) -> u64) -> u64 {
    loop {
        let (lo, hi): (u32, u32);
        unsafe {
            asm!(
                "ldr {lo}, [{ptr}]",
                "ldr {hi}, [{ptr}, #4]",
                ptr = in(reg) ptr,
                lo = out(reg) lo,
                hi = out(reg) hi,
                options(nostack, preserves_flags, readonly),
            );
        }
        let old = (u64::from(hi) << 32) | u64::from(lo);
        if unsafe { cmpxchg64(&old, &f(old), ptr) } {
            return old;
        }
    }
}

macro_rules! update {
    ($($name:ident: |$old:ident, $val:ident| $e:expr;)*) => {$(
        #[unsafe(no_mangle)]
        unsafe extern "C" fn $name(ptr: *mut u64, $val: u64) -> u64 {
            unsafe { update(ptr, |$old| $e) }
        }
    )*};
}

update! {
    __sync_lock_test_and_set_8: |_old, val| val;
    __sync_fetch_and_add_8: |old, val| old.wrapping_add(val);
    __sync_fetch_and_sub_8: |old, val| old.wrapping_sub(val);
    __sync_fetch_and_and_8: |old, val| old & val;
    __sync_fetch_and_or_8: |old, val| old | val;
    __sync_fetch_and_xor_8: |old, val| old ^ val;
    __sync_fetch_and_nand_8: |old, val| !(old & val);
    __sync_fetch_and_umax_8: |old, val| old.max(val);
    __sync_fetch_and_umin_8: |old, val| old.min(val);
    __sync_fetch_and_max_8: |old, val| (old as i64).max(val as i64) as u64;
    __sync_fetch_and_min_8: |old, val| (old as i64).min(val as i64) as u64;
}

// A compare that fails stores the value it read, so that the value it
// returns is one that `*ptr` held, not halves of two.
#[unsafe(no_mangle)]
unsafe extern "C" fn __sync_val_compare_and_swap_8(ptr: *mut u64, old: u64, new: u64) -> u64 {
    unsafe { update(ptr, |cur| if cur == old { new } else { cur }) }
}
