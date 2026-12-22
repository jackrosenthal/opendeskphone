---
title: "CLIW definitions"
---

A CLIW definition is the 96-bit entry of the CLIW memory that a CLIW
reference line (`cliwexe`) selects by index.  The entry holds six
sub-instructions that run in one cycle: `MAC1 || ALU1 || MAC2 || ALU2 ||
MOV1 || MOV2`.  For example, `a3 = a3 + *ma1 * *ma2 || a5l = max(a5l,
*ma1)` uses MAC1 and ALU1 and leaves the other four slots as `nop`.

`carmel::cliw` (`dsp/vinetic/crates/carmel/src/cliw.rs`) holds the bit
layout, the operand codes, and the syntax of each opcode; `carmel cliw
--forms` prints the syntax.  `CliwRef` in
`dsp/vinetic/crates/carmel/src/grammar/mod.rs` holds the reference line's
fields.

## Memory

The CLIW memory is RAM, and the CLIW unit runs the definitions that the
download writes there, not copies in the mask ROM.  A read through the
boot loader at an entry's address returns the words that the download
wrote, before and after the firmware ran, and the mask ROM's codecs give other
output when the download's definitions change.  Every entry takes a
written definition: references to 0x89, 0xC4, and 0xFF run the
definitions written there, and the entries 0x80 lower keep their
definitions.  A download also writes the image's trailer, one program
word, behind the last record.

The assembler listing prints the four 24-bit words of a definition from
bit 95 down.

## Opcodes

Opcodes that `carmel::cliw` lacks have no syntax in the assembler.  The
parser also has `btr = a / b` (ALU opcode 0x06), which the demo assembler
rejects.  The assembler accepts shifts, rotates, `exp`, extract, insert,
`min2`, and `max2` in ALU1 only.

## Text form

A definition does not record the size of a memory operand.  A reference
line passes a 32-bit operand as `(long*)`, which takes two pointer slots,
so decoding a definition takes the long operands from the reference lines
that run the definition.

`firmware/cliw.txt` holds one `KEY: DEFINITION` per line; `parse_table`
gives the rules.

## What the reference line adds

With `ccfg1` and `ccfg2` as the firmware sets them, a conditional MAC1 or
ALU1 slot runs only with `ce1` set, a conditional MAC2 or ALU2 slot only
with `ce2` set, and a slot that does not run leaves its register or
memory word.

The access hints (`cliw::access`) cover `*ma1` and `*ma2`.  No definition
in the firmware writes `*ma3` or `*ma4`.

## Chip behavior

Chip runs of reference lines to the compiler's loop definitions, to
one-slot definitions, and to 0x07, 0x1A, and 0x50, with known registers
and memory, showed what the decoded text says, with these details:

- **Pairs:** every slot reads registers, `ff1`, and memory as they were
  before the reference.  In 0x81, `*ma2 = lim(a2)` stores the high word of
  the old `a2`, `a1l = ff1` takes the old `ff1`, and `a0 = a0 + a1l * a2h`
  uses the old `a1l`.
- **Next instruction:** the results, `ff1` included, reach the next
  instruction with no delay: a second reference in the next word reads
  the `ff1` and the `a2` that the first one wrote.
- **Products:** `ecfg` bit 0 doubles them, as for `mpy*`.
- **Addend from memory:** in `round(*ma1 + P)`, the memory word lines up
  with bit 0 under `ecfg` 0 and with bit 16 under `ecfg` 1, where a
  product is a fraction too.  `round` adds 0x8000 and clears the low word.
- **Pointers:** each slot of the reference line steps by one word, a
  `(long*)` slot by two, down for `--`; a slot without an update stays.
- **Pointer modes:** `rN+=rnN` reads at `rN` and then adds `rnN`;
  `rN+rfN` reads at `rN` plus `rf0` (for `r0`–`r3`) or `rf4` (for
  `r4`–`r7`), and `rN+rnN` at `rN` plus `rnN`, both leaving `rN`.
- **Repeat:** `repeat 2` in front of a reference runs the reference twice.
- **Memory banks:** a reference reads its memory operands in one cycle,
  and, as for [parallel pairs](carmel-semantics.md#pairs), operands in one
  bank come out wrong.  Runs with all operands at 0x44xx show bank
  conflicts, not the definition; the runs below put some operands at
  0xC000 on.
- **Long operand of 0x82:** the firmware's reference `((long*)r3++,
  r5++, r5++)` gives `a5` the two words at `r3`, low word first, as the
  decoded text says, when `r3` or `r5` lies at 0xC000 on.  With all
  operands at 0x44xx, `a5` took the two words at `r5`, the first one
  high.  `r3` moves by two, also with `r3--` as in the LEC's far-window
  move.
- **Operand routing:** the routing in `CliwRef::text`, from selector,
  pointer field, and register to `*maN`, with a long marker making the
  next field a 32-bit operand, held for all 48 combinations of selector,
  field, and register, with some operands at 0xC000 on.  With all words
  at 0x44xx, several read 0 or the word of another register, a bank
  conflict.
- **Flags:** MAC1 and ALU1 write flag set 1, MAC2 and ALU2 set 2, with
  the flags of the standalone operation: a compare of equal words in
  ALU1 gives `z1`.  `lim` sets `l` and `e` when it limits and leaves
  them otherwise, also as 0x81's `*ma2 = lim(a2)`.  In 0x81, MAC1's
  result was 0 but set 1 showed only ALU1's flags: with both slots of a
  unit writing, the ALU slot's flags stood (one case).
- **Dynamic conditions:** with `ce1` and `ce2` dynamic, a conditional
  slot follows the flags from before the reference, and the reference's
  compares set the flags for the next word.  Behind a compare pair, two
  references to 0x07 moved each code as the compare before the reference
  said.
- **`ce` moves:** MOV1 codes 2 and 3 clear and set `ce1`, and a
  conditional move after the reference follows the new value.
- **ALU forms without a standalone instruction:** `(a + b) >> 1` of two
  halves into memory adds in more than 16 bits and shifts
  arithmetically: 0x7FFF + 3 gives 0x4001, and −3 + 0 gives −2.
  `round(a + b)` of two accumulators into memory rounds a tie up under
  `ecfg` 0 and stores bits 31..16 of the 40-bit sum without saturation,
  with `l1` and `e1` when the sum leaves 32 bits.
- **Access hints:** a write hint on `*ma2`, which 0x50 does not write,
  left 0xFFFF in the word; with a read hint the word stayed.  A reference
  line needs the hints of `cliw::access`.
- **`ff1`:** `move ff1,*r6++` loads `ff1`, and a reference in the next
  word reads the new value; `move ff1,a5l`, 24-bit or 48-bit, leaves
  `ff1` unchanged.
- **Compiled loops:** the loops of `compiler/dsp` run the compiler's
  definitions under `repeat` and `bkrep`, with `r5` in a ring, and give
  the host model's results.  With `r5` in both sample slots of the far
  window's load, the second slot reads the word behind the first without
  the ring's wrap ([Modulo addressing](carmel-semantics.md#modulo-addressing)).
