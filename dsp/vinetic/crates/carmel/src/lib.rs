//! Assembler and disassembler for the Infineon Carmel DSP core, as used in
//! the VINETIC-2ATA.
//!
//! - [`encode`] and [`Decoder`] convert one instruction between text and
//!   bits.  [`encode`] takes any [`Resolve`], e.g., a closure from a name to
//!   its value.
//! - [`assemble`] gives the two download images, [`layout`] the segments
//!   without the trailer and the checksums, and [`disassemble`] text.
//!   [`source::lines`] gives the source lines with the address of each, and
//!   takes the choice of pinned sizes.
//! - [`cliw`] converts CLIW definitions ([`cliw::decode_definition`] and
//!   [`cliw::encode_definition`]).
//!
//! ```
//! use carmel::{Decoder, NoSymbols, Symbols};
//!
//! let insn = carmel::encode("move a0l,4660", 0x1000, &NoSymbols).unwrap();
//! assert_eq!((insn.size, insn.value), (48, 0xC642_4080_1234));
//!
//! let mut symbols = Symbols::default();
//! let (text, comment) = Decoder::new().decode(insn.value, insn.size, 0x1000, &mut symbols, false);
//! assert_eq!(text, "move a0l,0x1234");
//! assert_eq!(comment.as_deref(), Some("a0l = 0x1234"));
//! ```
//!
//! `src/grammar/data.rs` holds the instruction grammar, and its module
//! documentation describes the records.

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
