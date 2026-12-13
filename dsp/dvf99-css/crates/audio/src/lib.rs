//! The CSS firmware's audio logic, apart from the hardware: the rate modes,
//! the DCLASS configuration, and the engine that moves samples between the
//! audio blocks and the rings of the shared region ([`dvf99_css_shm`]).

#![no_std]

pub mod dclass;
mod engine;
mod mode;
mod region;

pub use engine::{Engine, Hardware, fault};
pub use mode::{MAX_WORDS, MODES, Mode, mode};
pub use region::Region;

#[cfg(test)]
mod tests;
