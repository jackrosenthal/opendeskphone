---
title: "CLIW definitions"
---

A CLIW definition is the 96-bit entry of the CLIW memory that a CLIW
reference line selects.  The entry holds six sub-instructions that run in
one cycle: `MAC1 || ALU1 || MAC2 || ALU2 || MOV1 || MOV2`.  For example,
`a0 = a0 + *ma1 * *ma2 || max(a3l, *ma1)` uses MAC1 and ALU1 and leaves the
other four slots as `nop`.

The `carmel::cliw` module (`crates/carmel/src/cliw.rs`) decodes and encodes
definitions.

## Memory

Entry N occupies program addresses base + 4N to base + 4N + 3, i.e., two
48-bit program words.  The base is 0xE80000 on the VINETIC-2ATA.

| Address | Bits of the definition | Slots |
|---|---|---|
| base + 4N | 47..0 | MAC2, ALU2, MOV2 |
| base + 4N + 2 | 95..48 | MAC1, ALU1, MOV1 |

Each 48-bit word is stored like a 48-bit instruction: the even address
holds bits 23..0 and the odd address holds bits 47..24.  The assembler
listing prints the four 24-bit words from bit 95 down.

The index in a reference line is N.

The CLIW memory is RAM, and the CLIW unit runs the definitions that the
download writes there, not copies in the mask ROM.  A read through the
boot loader at base + 4N returns the words that the download wrote,
before and after the firmware ran, and the mask ROM's codecs give other
output when the download's definitions change.  Every entry takes a
written definition: references to 0x89, 0xC4, and 0xFF run the
definitions written there, and the entries 0x80 lower keep definitions of
their own.  A download also writes the image's trailer, one program word, behind the
last record.

## Bit layout

| Bits | Field |
|---|---|
| 95..91 | MAC1 opcode |
| 90..87 | MAC1 multiplier input s1 (4-bit operand) |
| 86..83 | MAC1 multiplier input s2 (4-bit operand) |
| 82..78 | MAC1 addend (5-bit operand) |
| 77..73 | MAC1 destination (5-bit operand) |
| 72..67 | ALU1 opcode |
| 66..62 | ALU1 source a (5-bit operand) |
| 61..57 | ALU1 source b (5-bit operand) |
| 56..52 | ALU1 destination (5-bit operand) |
| 51..49 | MOV1 code |
| 48, 47 | 0 |
| 46..24 | MAC2, same fields as MAC1 |
| 23..3 | ALU2, same fields as ALU1 |
| 2..0 | MOV2 code |

### Operands

| 5-bit code | Operand |
|---|---|
| 0x00–0x05 | `a0l`–`a5l` |
| 0x06, 0x07 | `ff1`, `ff2` |
| 0x08–0x0D | `a0h`–`a5h` |
| 0x10–0x15 | `a0`–`a5` |
| 0x17 | `ff12` |
| 0x18–0x1B | `*ma1`–`*ma4` |
| 0x1C, 0x1D | destination only: `*ma1`, `*ma2`, and the unit's accumulator |
| 0x1E | `btr1` in unit 1, `btr2` in unit 2 |
| 0x1F | no operand |

| 4-bit code | Operand |
|---|---|
| 0x0–0x3 | `a0l`–`a3l` |
| 0x4–0x7 | `a0h`–`a3h` |
| 0x8–0xB | `*ma1`–`*ma4` |
| 0xC, 0xD | `ff1`, `ff2` |
| 0xF | no operand; as s1 of a product, `x1` (MAC1) or `x2` (MAC2) |

Destination codes 0x1C and 0x1D are the double assignment `*ma1 = a0 = ...`:
the result goes to memory and to `a0` (MAC1, ALU1) or `a1` (MAC2, ALU2).

### MAC opcodes

`P` is `s1 * s2`, `A` the addend, and `D` the destination.

| Opcode | Operation |
|---|---|
| 0x00, 0x01 | `D = round(A + P)`, `D = round(A - P)` |
| 0x07, 0x02, 0x03 | `D = (A >> 16) + P`; 0x02 `s2` unsigned; 0x03 `s1` unsigned |
| 0x04 | `D = A`, or `D = s2` for `ff1`, `ff2`, and 16-bit memory |
| 0x05, 0x08 | `D = A + s2`, `D = A - s2` |
| 0x06 | `D = round(A)` |
| 0x0F | `nop`; with a destination, `D = 0` |
| 0x10–0x13 | `D = P`; bit 0 `s2` unsigned, bit 1 `s1` unsigned |
| 0x15 | `D = round(P)` |
| 0x18–0x1B | `D = A + P`, unsigned bits as above; without s1, `D = inc(A or s2)` |
| 0x1C–0x1F | `D = A - P`, unsigned bits as above; without s1, `D = dec(A or s2)` |

### ALU opcodes

| Opcode | Operation | Opcode | Operation |
|---|---|---|---|
| 0x00 | `D = a - b` | 0x20 | `D = a + b` |
| 0x01 | `D = b - a` | 0x21 | `D = a + b + carry` |
| 0x02 | `D = a - b - borrow` | 0x22 | `D = a + abs(b)` |
| 0x03 | `D = b - a - borrow` | 0x23 | `D = abs(a) + b` |
| 0x04 | `cmp(a, b)` | 0x24 | `D = a` |
| 0x05 | `cmpu(a, b)` | 0x25 | `D = not(a)` |
| 0x07 | `b /= a` | 0x26 | `D = round(a)` |
| 0x08 | `D = a - (unsigned)b` | 0x27 | `D = lim(a)` |
| 0x09 | `D = dec(a)` | 0x28 | `D = add2(a, b)` |
| 0x0B | `D = a - (b << 16)` | 0x29 | `D = a + (unsigned)b` |
| 0x0C | `D = (a - b) >> 1` | 0x2A | `D = a + (b << 16)` |
| 0x0D | `D = sub2(a, b)` | 0x2C | `D = (a + b) >> 1` |
| 0x0E | `D = neg(a)` | 0x2D | `D = inc(a)` |
| 0x0F | `D = min2(a, b)` | 0x2E | `D = round(a + b)` |
| 0x10, 0x11 | `D = minbtr(a, b)`, unsigned | 0x2F | `D = abs(a)` |
| 0x12 | `D = round(a - b)` | 0x31 | `D = a & b` |
| 0x13 | `D = round(b - a)` | 0x32, 0x33 | `testbf0(a, b)`, `testbf1(a, b)` |
| 0x14, 0x15 | `D = min(a, b)`, unsigned | 0x34 | `D = a \| b` |
| 0x16, 0x17 | `D = minm(a, b)`, unsigned | 0x36 | `D = a ^ b` |
| 0x18, 0x19 | `D = maxbtr(a, b)`, unsigned | 0x38 | `D = (unsigned)a << b` |
| 0x1A, 0x1B | `D = maxm(a, b)`, unsigned | 0x39 | `D = a << b` |
| 0x1C, 0x1D | `D = max(a, b)`, unsigned | 0x3A, 0x3B | `D = extracts(a, b)`, `D = extractz(a, b)` |
| 0x1E | `D = max2(a, b)` | 0x3C | `insert(D, a, b)` |
| 0x1F | `nop`; with a destination, `D = 0` | 0x3D | `D = exp(a)` |
| | | 0x3E, 0x3F | `D = rol(a)`, `D = ror(a)` |

The assembler uses the reversed opcodes 0x01, 0x03, 0x13, and 0x23 only to
keep `ff12` or a `(long*)` memory operand out of the b field.  With `ff1`
in the b field, the extract and insert operations are written
`extracts(a, ff2, ff1)` and `insert(D, a, ff2, ff1)`.  The assembler
accepts shifts, rotates, `exp`, extract, insert, `min2`, and `max2` in ALU1
only.

The parser also has `btr = a / b` (opcode 0x06), which the demo assembler
rejects.  Opcodes missing from the tables have no syntax in the assembler.

### MOV codes

| Code | MOV1 | MOV2 |
|---|---|---|
| 0 | `nop` | `nop` |
| 2, 3 | `ce1 = 0`, `ce1 = 1` | `ce2 = 0`, `ce2 = 1` |
| 4–7 | `ff1 = *ma1`–`*ma4` | `ff2 = *ma1`–`*ma4` |

`ff12 = *(long*)ma1` assembles to `ff1 = *ma1 || ff2 = *ma2`.

## Text form

`carmel::cliw` writes the algebraic syntax, in which `*maN` is pointer
slot N of the reference line, as the chip reads the slots ("Chip
behavior").

A definition does not record the size of a memory operand.  A reference
line passes a 32-bit operand as `(long*)`, which takes two pointer slots,
so `decode_definition(value, long)` takes the long operands from the
reference lines and writes them as `*(long*)maN`.  Two encodings exist
only for a long operand, and the decoder adds the cast for them: a memory
operand in the addend field of a MAC move, `inc`, or `dec`, and a memory
operand in the a field of a reversed ALU opcode.

`header(text)` gives the operand types for the `cliw name(...)` line.  A
long operand takes two numbers, e.g., `(long, int, int)` declares
`*(long*)ma1`, `*ma3`, and `*ma4`.

`encode_definition(text)` encodes the operands in the order written.  The decoder returns text only when the encoder maps the text back
to the same bits.

A *table file* holds definitions by index, one `INDEX: DEFINITION` per
line, or by name, `NAME: DEFINITION`, for a definition whose index a
program allocates, with `#` comments, as `firmware/cliw.txt` does.
`carmel cliw FILE` encodes one and prints each key, the 96 bits, and the
decoded text; `carmel cliw --forms` prints the slot forms that the
encoder takes.  For example, the line

    0x89: a3 = a3 - a2h * *ma1 || a5l = min(a5l, *ma2)

gives

    0x89 0xe344e6a172503fffff7ffff8 a3 = a3 - a2h * *ma1 || a5l = min(a5l, *ma2)

## What the reference line adds

These fields of the reference line complete a definition:

- **Access hints:** for `*ma1` and `*ma2`, 1 when the definition reads the
  operand or leaves the operand unused, 2 when the definition writes the
  operand, and 3 for both.  A long `*ma1` gives `*ma2` the same hint.
  `cliw.access` computes the pair.  No definition in the firmware writes
  `*ma3` or `*ma4`.
- **Flags:** `ifexe(ce1)` or `ifexe(ce2)` before a MAC or ALU
  sub-instruction makes the slot conditional.  The reference line records
  the conditional slots as flags (MAC1 2, ALU1 1, MAC2 8, ALU2 4), and
  the definition bits stay unchanged.  On the chip, flag 1 is bit 0 of the odd half and flags 2,
  4, and 8 are bits 22, 21, and 20 of the even half.  With `ccfg1` and
  `ccfg2` as the firmware sets them, ALU1 and MAC1 run only with `ce1`
  set, ALU2 and MAC2 only with `ce2` set, and a slot that does not run
  leaves its register or memory word.  The listing writes
  the condition in front of the slot, e.g., `ifexe(ce1) *ma2 = lim(a2)`.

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
- **Repeat:** `repeat 2` in front of a reference runs the reference twice.
- **Memory banks:** a reference reads its memory operands in one cycle,
  and, as for parallel pairs (semantics.md, "Pairs"), operands in one
  bank come out wrong.  Runs with all operands at 0x44xx show bank
  conflicts, not the definition; the runs below put some operands at
  0xC000 on.
- **Long operand of 0x82:** the firmware's reference `((long*)r3++,
  r5++, r5++)` gives `a5` the two words at `r3`, low word first, as the
  decoded text says, when `r3` or `r5` lies at 0xC000 on.  With all
  operands at 0x44xx, `a5` took the two words at `r5`, the first one
  high.  `r3` moves by two, also with
  `r3--` as in the LEC's far-window move.
- **Operand routing:** the definitions `a4 = *maN || a2 = *maN || a5 =
  *maN || a3 = *maN` read the same word in all four units.  With
  register `rk` at the word 0x1100 × (k + 1), the four fields naming the
  first four registers, and the odd registers' words at 0xC000 on, the
  units read:

  | Selector | `*ma1` | `*ma2` | `*ma3` | `*ma4` |
  |---|---|---|---|---|
  | 12 | `r0` | `r5` | `r6` | `r3` |
  | 13 | `r0` | `r1` | `r6` | `r7` |
  | 14 | `r4` | `r5` | `r2` | `r3` |

  With all words at 0x44xx, several of these read 0 or the
  word of another register, a bank conflict.  The rule, from 36 more
  runs with the registers of the fields rotated (words of fields 1 and
  3 at 0xC000 on): pointer field k of the line feeds
  `*ma(k+1)`, and names register `b`, the field's two register bits, in
  `r0`–`r3`, or `b` + 4 when the selector puts the field in `r4`–`r7`
  (selector 12: fields 1 and 2; 13: fields 2 and 3; 14: fields 0 and 1).
  A long marker in field j makes field j + 1 the 32-bit operand
  `*(long*)ma(j+1)`, which takes the slots j + 1 and j + 2.  All 48
  combinations of selector, field, and register read as the rule says.
- **Pointer modes:** in every field, `rN+=rnN` reads at `rN` and then
  adds `rnN`; `rN+rfN` reads at `rN` plus `rf0` (for `r0`–`r3`) or `rf4`
  (for `r4`–`r7`), and `rN+rnN` at `rN` plus `rnN`, both leaving `rN`.
- **Flags:** MAC1 and ALU1 write flag set 1, MAC2 and ALU2 set 2, with
  the flags of the standalone operation: a compare of equal words in
  ALU1 gives `z1`.  `lim` sets `l` and `e` when it limits and leaves
  them otherwise, also as 0x81's `*ma2 = lim(a2)`.  In 0x81, MAC1's
  result was 0 but set 1 showed only ALU1's flags: with both slots of a unit
  writing, the ALU slot's flags stood (one case).
- **Dynamic conditions:** with `ce1` and `ce2` dynamic, a conditional
  slot follows the flags from before the reference, and the reference's
  compares set the flags for the next word.  Behind a compare pair, two
  references to 0x07 moved each code as the compare before the reference
  said.
- **`ce` moves:** MOV1 codes 2 and 3 clear and set `ce1`, and a
  conditional move after the reference follows the new value.
- **ALU forms without a standalone instruction:** `(a + b) >> 1` of two
  halves into memory adds in more than 16 bits and shifts
  arithmetically: 0x7FFF + 3 gives 0x4001, and −3 + 0 gives −2.  `round(a + b)` of two
  accumulators into memory rounds a tie up under `ecfg` 0 and stores bits 31..16 of the 40-bit sum without
  saturation, with `l1` and `e1` when the sum leaves 32 bits.
- **Access hints:** a write hint on `*ma2`, which 0x50 does not write,
  left 0xFFFF in the word; with a read hint the word
  stayed.  A reference line needs the hints of `cliw.access`.
- **`ff1`:** `move ff1,*r6++` loads `ff1`, and a reference in the next
  word reads the new value; `move ff1,a5l`, 24-bit or 48-bit, leaves
  `ff1` unchanged.
- **Compiled loops:** the loops of `compiler/dsp` run the compiler's
  definitions under `repeat` and `bkrep`, with `r5` in a ring, and give
  the host model's results.
  With `r5` in both sample slots of the far window's load, the second
  slot reads the word behind the first without the ring's wrap
  (semantics.md, "Modulo addressing").
