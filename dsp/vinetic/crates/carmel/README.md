# carmel

Assembler and disassembler for the Infineon Carmel DSP core in the
VINETIC-2ATA, as a library and a command.

## Prerequisites

- rustup; `rust-toolchain.toml` pins the Rust version.

## Build

```
cargo build --release -p carmel
cargo test -p carmel
```

## Usage

```
carmel dis PRAM DRAM [-s SYMBOLS] [--pin-sizes] [-o SOURCE]
carmel asm [--allow-unsafe-encodings] SOURCE PRAM DRAM
carmel cliw [TABLE] [--forms]
```

- **`dis`:** turns the download images into assembly source.
- **`asm`:** turns the source back into byte-identical images.
- **`cliw`:** encodes a table of CLIW definitions and prints each with its
  bits; `--forms` prints the syntax of the MAC and ALU sub-instructions.
- **`SYMBOLS`:** a file of `address name` lines for program addresses and
  `data address name` lines for data addresses, the address in hexadecimal.
  `dis` uses a data name for a direct memory operand, e.g., `*sys_flags0`.

`.word` also takes labels and expressions, e.g., `.word table + 4, table >> 8`.

## Unsafe encodings

An unsafe encoding is an instruction form that the chip executes differently
from what the text says.  [docs/semantics.md](../../docs/semantics.md) lists
the forms under "Encodings to avoid".  `asm`, `assemble`, and `layout` report
each one as an error with the line and the rule's name, e.g., the 24-bit
`move r1,r0`, which leaves `r1` unchanged, as `pointer-move`.

- **One line:** a comment that starts with `unsafe` allows every rule on the
  line, and `unsafe(pointer-move,move-sp)` allows the named rules:
  `move r1,r0 || nop // unsafe(pointer-move): deliberate`.
- **All of the source:** `asm --allow-unsafe-encodings`, or
  `assemble_unchecked` and `layout_unchecked` in the library.
- **`dis`:** writes the comment on each line that breaks a rule, so the
  disassembly of an image assembles unchanged.
- **`.insn`:** a line that gives an instruction as a number is checked for
  its address only.

## Code pointers

A code pointer is a number that holds the program address of downloaded
code.  `dis` writes every code pointer as a label, so that the source still
assembles to working code after an edit moves the code.  Addresses of the
mask ROM stay numbers or names of the symbol file.

- **Branches:** every branch target is a label.  A relative displacement
  wraps at the 24 bits of a program address, so that a vector at address 8
  reaches the boot ROM's 0xFFFADA as `goto L_fffada,#0`.
- **Loads:** code loads a pointer in two instructions: the low
  word with `moveu aN,ADDRESS`, `move aNl,ADDRESS`, or `move aN,ADDRESS`,
  and the high word with `addh aN,0` or `move.48 aNh,0` within the next six
  instructions (`move.48 aNh,0` also right before `move aNl,ADDRESS`).
  `dis` takes the first number for a pointer when both instructions are
  present and the number is the address of an instruction behind the vector
  table.  Either instruction for the high word is of no use after the load
  of a plain number, so a number does not match by accident; the ROM loads
  its pointers the same way with a high word of 1.  For example, `moveu
  a0,0xaec` and `addh a0,0` become `moveu a0,F_0aec` and `addh a0,0`.
- **Tables:** the data ranges 0x78–0x199, 0x1A2–0x1B9, 0x1C2–0x251, and
  0x4315–0x439C hold two-word pointers, which `dis`
  writes as `.ptr LABEL`.
- **Exceptions:** the symbol file settles what the pattern gets wrong.
  `pointer ADDRESS` makes the first number operand of the instruction at
  `ADDRESS` a pointer, `value ADDRESS` keeps the number, and `pointers
  FIRST LAST` adds a data range of two-word pointers.

`dis --pin-sizes` also writes the size on each instruction that names a
label, e.g., `goto.24 L_0170,#0`.  The assembler otherwise picks the
shortest form that reaches the label, and a changed size would move the
code behind the instruction.  With pinned sizes, the assembler reports a
label that the form no longer reaches.

A label of the form `L_1234` or `F_1234` without a definition has the
value 0x1234, so source that drops a labeled instruction still assembles,
with a stale address.

## Library

```rust
use carmel::{Decoder, NoSymbols, Symbols};

let insn = carmel::encode("move a0l,4660", 0x1000, &NoSymbols).unwrap();
assert_eq!((insn.size, insn.value), (48, 0xC642_4080_1234));

let mut symbols = Symbols::default();
let (text, comment) = Decoder::new().decode(insn.value, insn.size, 0x1000, &mut symbols, false);
assert_eq!(text, "move a0l,0x1234");
assert_eq!(comment.as_deref(), Some("a0l = 0x1234"));
```

- **Images:** `assemble` gives the two download images; `layout` gives the
  segments without the trailer and the checksums; `disassemble` gives
  text; `source::lines` gives the source lines with the address of each,
  and takes the choice of pinned sizes.
- **Symbols:** `encode` takes any `Resolve`, e.g., a closure from a name to
  its value.
- **CLIW:** `cliw::decode_definition` and `cliw::encode_definition`.

## Instruction table

`src/grammar/data.rs` holds the instruction grammar: the instruction forms,
the operand rules, the keyword sets, the expression ranges, and the
algebraic syntax of each mnemonic line.  The module documentation describes
the records.
