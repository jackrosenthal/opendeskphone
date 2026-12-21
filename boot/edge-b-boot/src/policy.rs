//! What the loader boots, decided from the environment
//! ([`odp_boot_slots::policy`]), with the Edge B's kernel partitions.

pub use odp_boot_slots::policy::*;

use crate::env::Env;
use crate::layout::{KERNEL_A, KERNEL_B, Partition};

/// The Edge B's partition for a slot's kernel.
pub trait SlotPartition {
    fn partition(self) -> Partition;
}

impl SlotPartition for Slot {
    fn partition(self) -> Partition {
        match self {
            Slot::A => KERNEL_A,
            Slot::B => KERNEL_B,
        }
    }
}

/// A request to run a standalone program once: the partition that holds
/// the program, and `env` without the request, which the loader saves
/// before the jump.
pub fn standalone(env: &Env) -> Option<(Partition, Env)> {
    odp_boot_slots::policy::standalone(env).map(|(slot, e)| (slot.partition(), e))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env(pairs: &[(&str, &str)]) -> Env {
        let mut e = Env::new();
        for (k, v) in pairs {
            e.set(k, v.as_bytes()).unwrap();
        }
        e
    }

    #[test]
    fn standalone_request() {
        let e = env(&[("odp_slot", "a"), ("odp_standalone", "kernel_b")]);
        assert_eq!(standalone(&e), Some((KERNEL_B, env(&[("odp_slot", "a")]))));
        assert_eq!(standalone(&env(&[("odp_standalone", "recovery")])), None);
        assert_eq!(standalone(&env(&[("odp_slot", "a")])), None);
    }
}
