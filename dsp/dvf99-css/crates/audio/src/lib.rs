//! The CSS firmware's audio logic, apart from the hardware: the rate modes,
//! the DCLASS configuration, the engine that moves samples between the
//! audio blocks and the rings of the shared region ([`dvf99_css_shm`]), and
//! the echo cancellers' bridge to the main loop.

#![no_std]

pub mod dclass;
mod ec;
mod engine;
mod highpass;
mod mode;
mod region;

pub use ec::{EchoCanceller, Queues, Worker};
pub use engine::{Engine, Hardware, fault};
pub use mode::{MAX_WORDS, MODES, Mode, mode};
pub use region::Region;

#[cfg(test)]
mod tests;
