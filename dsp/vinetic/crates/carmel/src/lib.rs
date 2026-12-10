//! Assembler and disassembler for the Infineon Carmel DSP core, as used in
//! the VINETIC-2ATA.
//!
//! - [`encode`] and [`Decoder`] convert one instruction between text and bits.
//! - [`assemble`], [`layout`], and [`disassemble`] work on whole images.
//! - [`cliw`] converts CLIW definitions.

pub mod blob;
pub mod check;
pub mod cliw;
pub mod expr;
pub mod grammar;
pub mod isa;
pub mod source;
mod symbols;

pub use check::{Finding, Rule};
pub use grammar::{NoSymbols, Resolve};
pub use isa::{Decoder, Encoded, Word, encode};
pub use source::{
    AsmError, Layout, Segment, assemble, assemble_unchecked, disassemble, layout, layout_unchecked,
};
pub use symbols::Symbols;
