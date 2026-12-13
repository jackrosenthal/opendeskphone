//! Every 64-bit atomic operation, from several threads at once, on values
//! whose halves change together, so that a value assembled from halves of
//! two values shows.  For ARMv5 only, e.g., under `qemu-arm -cpu arm926`
//! (docs/src/content/docs/dev-guide/building.md).
#![cfg(target_arch = "arm")]

use odp_atomic64 as _;
use std::sync::atomic::{AtomicI64, AtomicU64, Ordering::SeqCst};

const THREADS: u64 = 4;
const ROUNDS: u64 = 20_000;
const STEP: u64 = 0x1_0000_0001;

fn on_threads(f: impl Fn(u64) + Sync) {
    std::thread::scope(|s| {
        for t in 0..THREADS {
            let f = &f;
            s.spawn(move || f(t));
        }
    });
}

#[test]
fn add_and_sub() {
    let a = AtomicU64::new(0xffff_fff0);
    on_threads(|t| {
        for _ in 0..ROUNDS {
            if t % 2 == 0 {
                a.fetch_add(3 * STEP, SeqCst);
            } else {
                a.fetch_sub(STEP, SeqCst);
            }
        }
    });
    assert_eq!(a.load(SeqCst), 0xffff_fff0 + THREADS * ROUNDS * STEP);
}

#[test]
fn and_or_xor() {
    let others = 0xf0f0_f0f0_f0f0_f0f0;
    let a = AtomicU64::new(others);
    on_threads(|t| {
        let mine = STEP << t;
        for _ in 0..ROUNDS {
            assert_eq!(a.fetch_or(mine, SeqCst) & mine, 0);
            assert_eq!(a.fetch_xor(mine, SeqCst) & mine, mine);
            assert_eq!(a.fetch_xor(mine, SeqCst) & mine, 0);
            assert_eq!(a.fetch_and(!mine, SeqCst) & mine, mine);
        }
    });
    assert_eq!(a.load(SeqCst), others);
}

#[test]
fn nand() {
    let start = 0x0123_4567_89ab_cdef;
    let a = AtomicU64::new(start);
    on_threads(|_| {
        for _ in 0..ROUNDS {
            let old = a.fetch_nand(u64::MAX, SeqCst);
            assert!(old == start || old == !start, "{old:#x}");
        }
    });
    assert_eq!(a.load(SeqCst), start);
}

#[test]
fn unsigned_max_and_min() {
    let max = AtomicU64::new(0);
    let min = AtomicU64::new(u64::MAX);
    on_threads(|t| {
        for i in 0..ROUNDS {
            let k = i * THREADS + t;
            assert_eq!(max.fetch_max(k * STEP, SeqCst) % STEP, 0);
            assert_eq!(
                (u64::MAX - min.fetch_min(u64::MAX - k * STEP, SeqCst)) % STEP,
                0
            );
        }
    });
    let last = THREADS * ROUNDS - 1;
    assert_eq!(max.load(SeqCst), last * STEP);
    assert_eq!(min.load(SeqCst), u64::MAX - last * STEP);
}

#[test]
fn signed_max_and_min() {
    let half = (THREADS * ROUNDS / 2 * STEP) as i64;
    let max = AtomicI64::new(i64::MIN);
    let min = AtomicI64::new(i64::MAX);
    on_threads(|t| {
        for i in 0..ROUNDS {
            let v = ((i * THREADS + t) * STEP) as i64 - half;
            max.fetch_max(v, SeqCst);
            min.fetch_min(-v, SeqCst);
        }
    });
    let last = ((THREADS * ROUNDS - 1) * STEP) as i64 - half;
    assert_eq!(max.load(SeqCst), last);
    assert_eq!(min.load(SeqCst), -last);
}

#[test]
fn swap() {
    let a = AtomicU64::new(0);
    let seen = std::sync::Mutex::new(Vec::new());
    on_threads(|t| {
        let old: Vec<u64> = (0..ROUNDS)
            .map(|i| a.swap((1 + i * THREADS + t) * STEP, SeqCst))
            .collect();
        seen.lock().unwrap().extend(old);
    });
    let mut seen = seen.into_inner().unwrap();
    seen.push(a.load(SeqCst));
    seen.sort_unstable();
    let all: Vec<u64> = (0..=THREADS * ROUNDS).map(|k| k * STEP).collect();
    assert_eq!(seen, all);
}

#[test]
fn compare_exchange() {
    let a = AtomicU64::new(0);
    on_threads(|_| {
        let mut cur = a.load(SeqCst);
        for _ in 0..ROUNDS {
            while let Err(v) = a.compare_exchange(cur, cur + STEP, SeqCst, SeqCst) {
                assert_eq!(v % STEP, 0, "{v:#x}");
                cur = v;
            }
            cur += STEP;
        }
    });
    assert_eq!(a.load(SeqCst), THREADS * ROUNDS * STEP);
}

#[test]
fn load_and_store() {
    let a = AtomicU64::new(0);
    on_threads(|t| {
        for i in 0..ROUNDS {
            if t == 0 {
                a.store(i * STEP, SeqCst);
            } else {
                let v = a.load(SeqCst);
                assert_eq!(v % STEP, 0, "{v:#x}");
            }
        }
    });
    assert_eq!(a.load(SeqCst), (ROUNDS - 1) * STEP);
}
