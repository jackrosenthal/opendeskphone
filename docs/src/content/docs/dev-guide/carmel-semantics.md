---
title: "Carmel instruction semantics"
---

What the instructions do on the VINETIC-2ATA (PEB 3342 V2.2), observed by
running test programs on the chip.  (compiler) marks behavior that
carmel-cc relies on or avoids, and **Open** marks behavior that is not
known.

A *program word* is 48 bits at an even address: a 48-bit instruction, a
parallel pair `x || y`, or a sequential pair of two 24-bit instructions.

## Accumulators

An accumulator `aN` is 40 bits: low word `aNl`, high word `aNh`, and guard
byte `gbN`.

- **Part writes:** a write to `aNl`, `aNh`, or `gbN` leaves the other two
  parts alone.  `move a0h,0x8001` on 0x5a12345678 gives 0x5a80015678.
- **Whole writes:** `move aN,x` sign-extends a 16-bit or 32-bit `x` to 40
  bits; `moveu` zero-extends.  `move a0,a1` copies 40 bits.
- **Memory:** a 32-bit access `*(long*)p` has the low word at `p` and the
  high word at `p+1`.  A 32-bit store writes bits 31..0.  A 32-bit move
  from memory to memory through pointers copies both words, and `++`
  adds 2: `move *(long*)r1++,*(long*)(r5+rn5)`.

## Operand width

Arithmetic is 40 bits wide.  The destination decides how 16-bit operands
line up.

- **40-bit destination:** a 16-bit operand is sign-extended.
  `add a0,a1l,a2l` with 0x7fff and 1 gives 0x0000008000.
- **16-bit destination:** a 16-bit operand lines up with bit 16, and the
  destination takes bits 31..16 of the result.  For 16-bit operands only,
  that is 16-bit arithmetic.  An accumulator operand contributes all 40
  bits: `add a0l,a1,a2` stores the high word of `a1 + a2`, with the carry
  from the low words, and `move *p,a1` stores `a1h`.  A product behaves
  like an accumulator: `mpyss a0l,x,y` stores bits 31..16.
- **Compare:** `cmp` and `cmpu` have no destination and line a 16-bit
  operand up with bit 16 when the other operand is an accumulator.
  `cmp a0,5` gives `eq` for `a0` = 0x50000.
- **Immediates:** `add` and `sub` sign-extend a 16-bit immediate into an
  accumulator; `and`, `or`, and `xor` zero-extend.  `or a0,a1,0x8000` with
  `a1` = 0 gives 0x0000008000, and `add` gives 0xffffff8000 (compiler).
- **Halves:** `aNl` and `aNh` behave alike as operands and destinations of
  24-bit and 48-bit instructions (compiler).
- **In place:** `op *(rN+k),*(rN+k),aMl`, `inc` and `dec` of a word,
  `setbit`, and `clearbit` change the memory word (compiler).
- **`clracc`:** `clr` sets an accumulator to 0, and `clrr` to 0x8000, the
  rounding constant.
- **Guard byte as a source:** `move aN,gbM` gives the byte in the low half
  of `aNh` and ones above: 0xFF00, 0xFF7F, and 0xFF80 in `aNh` for the guard
  bytes 0x00, 0x7F, and 0x80, with the guard byte of `aN` negative.  A
  shift right by 32 gives the guard byte sign-extended.
- **Open:** `move rN,aM` with a whole accumulator gave 0.

## Flags

`est` holds two flag sets and the conditional-execution flags:

| Bit | 0 | 1 | 2 | 3 | 4 | 5 | 6–11 | 12 | 13 |
|---|---|---|---|---|---|---|---|---|---|
| Flag | `c1` | `v1` | `l1` | `z1` | `m1` | `e1` | `c2` … `e2` | `ce1` | `ce2` |

A 48-bit instruction, either half of a sequential pair, and the even half
of a parallel pair update set 1.  The odd half of a parallel pair updates
set 2.

For a 40-bit result `r`, with 16-bit operations seen as lined up with bit
16:

- **`z`:** `r` is 0.  `add`, `sub`, and left shifts into a half look at all
  of `r`: 0x8000 + 0x8000 stores 0 and leaves `z` clear.  Moves and logic
  operations into a half set `z` from the 16 bits (compiler).
- **`m`:** bit 39 of `r`.  After `0x7fff + 1` into `a0l`, `m` is 0.
- **`c`:** carry out of bit 39.  After a subtraction, `c` is 1 when the
  subtraction does not borrow: `sub` of 5 and 3 sets `c`, of 3 and 5
  clears `c`.  `subb` subtracts one more when `c` is 0.
- **`v`:** signed overflow of 40 bits.
- **`e`:** `r` does not fit in 32 bits, i.e., bits 39..31 differ.
- **`l`:** sticky.  Set with `v` for a 40-bit destination, with `e` for a
  16-bit or 32-bit destination, by `lim` when the instruction limits, and
  by a move of an overflowed accumulator to an accumulator half.  Only a
  write to `est` clears `l`.

| Instructions | Flags written |
|---|---|
| `add`, `sub`, `addh`, `addl`, `subh`, `subl`, `addc`, `subb`, `inc`, `dec`, `neg`, `abs`, `mac*`, `msu*` | `c v z m e`, and `l` |
| `move` and `moveu` into `aN`, `aNl`, or `aNh`; `mpy*` | `z m e`; `c` and `v` cleared |
| `and`, `or`, `xor`, `not` | `z m e` |
| `shifta`, `shiftl` | `z m e`; `c` is the last bit shifted out |
| `cmp` | `z m v` |
| `min`, `max`, `maxm` | `z m v` of first − second, and `l`; see Min and max |
| `minu`, `maxu`, `maxum` | `z`; `c` is 1 for first ≥ second, unsigned |
| `extractz`, `extracts`, `exp` | `z m` |
| `insert` | `z` |
| `cmpu` | `z`; `c` is 1 for first ≥ second, unsigned |
| `testbit` | `z` is 1 when the bit is 0 |
| `setbit`, `clearbit`, `changebit` | `z` is 1 when the result is 0 |
| moves to memory, pointer registers, or `gbN`; `clracc`; `changer`; `push`; `divsh` | no flags |

`pop` into an accumulator half writes flags like a move.  **Open:** the
flags of `rol`, `ror`, `round`, and `testbf*`.

## Conditions

| Condition | True when |
|---|---|
| `eq`, `neq` | `z`, not `z` |
| `lt`, `ge` | `m != v`, `m == v` |
| `le`, `gt` | `z` or `m != v`; neither |
| `ltu`, `geu` | not `c`, `c` |
| `leu`, `gtu` | not `c` or `z`; `c` and not `z` |
| `c`, `v`, `e`, `l`, `ce` and `nc`, … | the flag, and the opposite |

The digit selects the flag set: `lt1u` tests set 1.  `trace cond` shifts
`btr1` left and puts the condition in bit 0.

## Pairs

- **Time:** a sequential pair takes two instruction times, and a
  parallel pair or a 48-bit instruction one.  10,000 passes of a loop of
  100 words took 101 periodic interrupts with sequential pairs, e.g.,
  `inc.24 a0,a0; inc.24 a1,a1`, two loads, two stores, or two `nop`, and
  52 with parallel pairs (`inc.24 a0,a0 || inc.24 a1,a1`, two loads) or
  48-bit instructions.
- **Parallel pair:** both halves read accumulators, flags, and memory as
  the pair found them.  `move a0,a1 || move a1,a0` swaps, and
  `cmp a0,a0 || gotocr eq1,…` tests the flags from before the `cmp`.
  The pointer unit runs the halves in order:
  `move a0l,*r0++ || move a1l,*r0++` reads two consecutive words.  A
  `changer` in the even half is not visible to the odd half:
  `changer r0,r1 || changer r1,r0` swaps.
- **Same destination:** with both halves writing one accumulator, the odd
  half wins; writing `a0l` and `a0h` in one pair corrupted `a0l`.
- **Sequential pair:** the odd half sees what the even half wrote, updates
  flag set 1, and tests `ce1`.
- **Bit trace registers:** `btr` names `btr1` in the even half of a
  parallel pair and `btr2` in the odd half: `nop || move btr,a0l` writes
  the register that a CLIW slot reads as `btr2`, as `move.48 btr2,a0l`
  does.
- **Relative branches:** both halves of a parallel pair count the
  displacement from the even address.
- **Branch partner:** the odd half beside `goto`, `gotoc`, or `call` in the
  even half runs, taken or not, with `#0` and `#1`: a pointer load from
  memory, `changer`, `changerg`, a move to an index register, and
  accumulator operations.  The even half beside `gotocr` in the odd
  half runs (compiler).  Beside `return` in the even half, accumulator
  operations, `changer`, and a move of an immediate into an index
  register run before the return; a load of a pointer register from
  memory took another value, 0x629A for 0x6AAA.
- **Memory banks:** a parallel pair that reads two memory words in each
  half, e.g., `macss a0,*r1++,*r4++ || macss a1,*r2++,*r5++`, gets the
  right words only with the first operands and the second operands in
  different banks.  With the first operands at
  0x44xx, second operands at 0xA000 to 0xFFFF give the right products;
  at 0x0000 to 0x3FFF both halves multiply the two second-operand words.
  (The test words at 0x5000 to 0x9FFF never landed: page 0 keeps no
  write there; see "Data pages".)  With the first operands at 0xC100,
  second operands at 0x0000 to 0x3FFF are right and at 0xA000 to 0xFFFF
  both halves multiply the two second-operand words.
  So 0x0000 to 0x3FFF (with 0x44xx) and 0xA000 to 0xFFFF are two banks.
  The LEC's filters read the right words in the firmware's layout: the
  delay line at 0x5906 and the search ring at 0x5D60, both in page 2,
  against the taps at 0xAB56 and 0xAC5E.  A
  sequential pair of the same products, and pairs of moves from memory to
  memory, are right in one bank.  ROM routines with such pairs
  include `g729_encode`, `g723_encode`, `atd_process_sample`, the idle
  loop, `ilbc_encode`, `cng_run`, `vad_run`, and `g726_encode_sample`;
  the firmware has them in `lec_wlec_sample_kernel`,
  `lec_wlec_search_error_and_levels`, and `lec_nlec_fir_adapt`.
- **Long load beside a memory read:** in one bank, `move a1,*(long*)r2` in
  the odd half, with a memory read in the even half, takes the word at
  `r2+1` for both halves: 0x02000200 for M0 = 0x100 and M1 = 0x200, where
  the load alone or in a sequential pair gives 0x02000100.
- **Immediate in the odd half:** the 24-bit `move aNl,k` or `move aNh,k`
  in the odd half of a parallel pair leaves the accumulator, beside a
  branch or beside `nop`, and beside `call` the program derailed.
  The firmware has such moves in the even half only.
- **Other forms in the odd half:** beside `nop`, 44 of 54 24-bit forms
  that compiled code uses gave the values of the sequential pair with
  the same halves: sums, logic, steps, products, `max` and `min`, `lim`,
  moves between accumulators and 16-bit or 32-bit memory, moves into
  pointer and index registers, `setbit`, `clearbit`, and `changer`.
  Shifts (`shiftl`, `shifta`, by an immediate or by a register) left the
  accumulator as it was or changed the guard byte, `moveu a0,9` gave 0,
  and `move a0l,r0` gave another value.  The
  firmware has no shift in an odd half.
- **Pointer written beside its use:** a load or store in the even half
  took its address from the pointer and index registers as the pair
  found them, when the odd half wrote them with an immediate, `changer`,
  or an accumulator, except
  beside a move between two memory words (below).
- **Two pointer loads:** `move r4,*r0 || move r5,*r1`, `move r4,a1l ||
  move rn4,a1h`, and `move r4,*(r1+rn1) || move rn4,a1l` left all four
  registers as they were.  A load from memory
  or an accumulator beside a `changer` or a move of an immediate works,
  in either half, and so do two immediates and a `changer` beside an
  immediate: `move rn1,0xe || move rn4,8` of the firmware, `changer
  r4,r1 || move rn4,2`, `move r4,a1l || move rn5,3`, and `move r4,*r0 ||
  changer r5,r1`.
- **Two `changer`:** where each moves a pointer from one of the groups
  `r0`–`r3` and `r4`–`r7` into the other, the same way, the odd half
  writes the even half's value: `changer r1,r4 || changer r0,r5` left
  `r0` equal to `r1`, and so did the forms with `+rn4` and `+rn5`, and
  `changer r4,r1 || changer r5,r0` left `r5` equal to `r4`.  The other
  combinations worked: within a group (`changer r1,r2 || changer
  r0,r3`), one move across (`changer r4,r6 || changer r5,r3`), moves
  across both ways (`changer r1,r4 || changer r5,r0`), the firmware's
  swap `changer r0,r1 || changer r1,r0`, and steps `changer r4,r4+3 ||
  changer r5,r5+2` and `changer r4,r4+rn4 || changer r1,r1+rn1`.
- **Pointer loads beside memory:** a load of a pointer register from
  memory or an accumulator beside one memory access works in either half,
  e.g., `move r4,*r0 || move a0l,*r1`, `move a0l,*r1 || move r4,a1l`,
  and `move r4,*r0 || move *r1,a1h`, and so do `changer` and immediates
  beside loads, stores, and moves between two memory words.
- **Move between two memory words:** `move *r0,*r1` beside an
  instruction that names a pointer or index register of the same number
  lost both halves: beside `changer r4,r1` or `changer r4,r0`, in either
  half, the copy wrote 0 and `r4` kept its value; `move *r0++,*r1++ ||
  changer r1,r5` left `r1` 0xFFFF; beside `move r0,7` and beside `move
  rn1,4` the copy wrote 0.  `changer r0,r5` and `move r1,a1l` beside
  the copy worked, and so did `changer r4,r5`, `move rn4,2`, `move r4,7`,
  and `move r4,a1l`, which name other numbers.  Compiled code's
  `move *r6,*r5 || changer r0,r5` failed the same way.  One memory
  access beside an instruction that reads or writes its pointer works,
  e.g., `move a0l,*r1 || changer r4,r1`, `move a0l,*r1 || move r1,7`, and
  `changer r4,r1 || move a0l,*r1++`.  A move between two
  memory words beside a read of a third word works in one bank.
- **32-bit access beside a pointer:** `move *(long*)r0,a1 || changer
  r4,r1` wrote only the high word and left `r4`, as
  the long load beside a memory read above takes one address for both.
  A 32-bit load or store beside a move of an immediate into an index
  register works, and so does a 32-bit load beside `changer r4,r5`.

## Latency

The pipeline does not stall.  A read too soon after a write gets the old
value.  The table gives the number of program words needed between the
write and the read.

| Write | Read | Words between |
|---|---|---|
| accumulator | accumulator, memory store, condition | 0 |
| flags by an instruction | condition, `ifexe`, `loadce` | 0 |
| flags or `est` | `move` from `est` | 2 |
| `rN` or `rnN` from an immediate, `changer`, or a pointer update | address or value | 0 |
| `rN` or `rnN` from an accumulator, from memory, or by `load rN,aM,lin` | address or value | 2; a sequential pair counts as 2 |
| `rN` by `load rN,k,lin` | address or value | 0 |
| memory | memory, same address | 1; also for 32-bit words |
| `ccfg`, `ctbl` by `loadce` | `ifexe` | 0 |
| `ce` flag, in full mode | `ifexe` | 5 |
| `ccfg1` out of full mode, by `loadce1` or `move` | `ifexe(ce1)` | 4 instruction times, or a jump, call, or return |
| `ecfg` or `pacfg` by `move`, `pacfg` by `load rN,x,mode` | product, pointer update, read of `pacfg` | 0 |

A register count for `repeat` and `bkrep` needs more distance; see Loops.

The rows hold for writes in a 48-bit instruction, a parallel pair, and the
odd half of a sequential pair (compiler):

- **Even half of a sequential pair:** a write there is one word ahead.  A
  store is visible to a load in the next word, and an accumulator to
  `move rN,aM` in the next word.  The odd half of the same pair reads the
  old accumulator in `move rN,aM`.
- **Transfers:** a `goto`, a `gotoc` whether taken or not, a call, and a
  return give a pointer register's load the distance.  After
  `move r0,a2l; goto.24 next`, the word at `next` uses the new `r0`, and
  also after `move r0,a2l || nop` and a 48-bit `goto next`.
- **`callabs aN`, 24 bits:** takes the accumulator's value from before the
  preceding program word, as `move rN,aM` does.  One word between suffices.
- **`leave`:** the frame register has a two-word latency, but `leave` and
  `return` in one word is safe.  `link` has no latency.
- **Pointer loads:** the two words of the table are two instructions.  One
  sequential pair between the load and the use suffices, and one 48-bit
  instruction or parallel pair does not, for a 24-bit or 48-bit load in
  any position and a 24-bit or 48-bit use.  A load in the delay
  slot of a `gotoc …,#1` that is not taken was usable in the next word.

## Addressing

All pointer updates happen after the access.

| Operand | Address | Then |
|---|---|---|
| `*rN` | `rN` | |
| `*rN++`, `*rN--` | `rN` | `rN` ± 1, or ± 2 for `(long*)` |
| `*(rN+=rnN)`, `*(rN+=k)` | `rN` | `rN` + `rnN` or `k`, also for `(long*)` |
| `*(rN+rnN)`, `*(rN+k)` | the sum | |

`changer rX,expr` assigns: `changer r0,r1+rn1` sets `r0` and leaves `r1`
alone.  The 24-bit `changer rX,rY+k` with two registers is an exception; see
Encodings to avoid.  `changerg` adds 1, −1, or the index register to each listed
pointer.

## Modulo addressing

`pacfg` holds a two-bit mode for each pointer register, for `rN` in bits
2N+1 and 2N:

| Mode | `lin` | `bitr` | `reg` | `spec` |
|---|---|---|---|---|
| Code | 0 | 1 | 2 | 3 |

`load rN,x,mode` loads `rN` from an immediate, a memory word, or an
accumulator half and writes the mode of `rN`; the other modes stay.  A
`move` to `rN` keeps the mode, and a `move` to `pacfg` writes all eight.

In `spec` mode `rN` moves in a *ring*, a block of memory whose end wraps to
the start.  `rlK` holds the first address and `rmK` the length minus one,
with one pair of registers for two pointers: `r0` and `r1` use `rm0` and
`rl0`, `r2` and `r3` use `rm2` and `rl2`, and so on.  `rm` is 12 bits wide,
so a ring has up to 4096 words; `rl` is 16 bits wide.  With a ring of eight
words at `M8`:

- **Updates wrap:** `*rN++` goes from `M15` to `M8`, and `*rN--` from `M8`
  to `M15`.  `*(rN+=rnN)` with an index of 3 goes from `M14` to `M9`, and
  with −3 back.  A `(long*)` access steps by 2 and wraps.  `changer rN,rN+k`
  and `changerg` wrap too: `changer r4,r4+10` goes from `M9` to `M11`.  An
  update corrects by one ring length.
- **Accesses without an update do not wrap:** `*(rN+rnN)` and `*(rN+k)` at
  `M14` with 3 and 5 read `M17` and `M19`.
- **`repeat`:** `repeat 5` with `move *r4++,*r1++` from `M14` stores at
  `M14`, `M15`, `M8`, `M9`, and `M10`, as the firmware's ring copies do.
- **`rl` and `rm` from an accumulator:** a move of an accumulator half
  into `rl4` took the value that the half had before the preceding
  program word, as a pointer register's load does (see Latency): with
  the move in the word after the half's load, the LEC's far window moved
  other samples, and with a word between, the right ones.
- **Two updates in one instruction:** when one instruction steps a ring
  pointer twice, as `macss a0,*r5++,*r1++ || macss a1,*r5++,*r1++` or a CLIW
  reference with `r5++` in two pointer fields does, the second access is at the
  word behind the first without the wrap, and the pointer moves by two
  with one correction.  From the ring's last word, the second access reads
  the word behind the ring, and the next instruction starts at the ring's
  second word.  The firmware
  keeps a copy of a ring's first word behind the ring for this.
- **Outside the ring:** a pointer above the ring is corrected on every
  update: `M30` goes to `M23` with `++` and back to `M30` with `--`.
- **Leaving:** `load rN,x,lin` and `move pacfg,0` make the pointer linear.

The firmware loads a ring pointer with `spec`, uses the pointer, stores the
pointer, and ends with `load rN,0,lin`; `pacfg` is 0 elsewhere, and the
interrupt handler saves `pacfg` and writes 0.  **Open:** the modes `reg`
and `bitr`, which the firmware does not use (in `reg` mode the wrap
depended on the address of the data), and a `(long*)` access at the last
word of a ring.

## Stack

`sp` points at the free word below the stack, which grows down.

- **`push x`:** stores at `sp`, then `sp` − 1.  A guard byte is pushed
  sign-extended.  `push rnN` and `pop rnN` work.
- **`push aN`:** pushes `aNh`, then `aNl`; the guard byte is not saved.
  `pop aN` loads 32 bits and sign-extends into the guard byte.
- **`push32 rA,rB`:** pushes `rA`, then `rB`.  `pop32 rA,rB` pops `rB`
  first.  The firmware pairs `r0`–`r3` with `r4`–`r7`; other pairs gave
  wrong registers.
- **Call:** pushes the return address, high word first.  The return
  address is the word after the delay slots.
- **`link rN,k`:** stores `rN` at `sp`, sets `rN` to `sp` − 1, and adds `k`
  to `sp`.  `k` counts the saved word, so `k` is −1 or less.
- **`leave rN`:** sets `sp` to `rN` + 1 and loads `rN` from there.
- **Access:** only `changer`, `link`, and `leave` read or write `sp`.  A
  `move` with the `sp` operand read another value.

## Delay slots

`#n` on a branch, call, or return makes the `n` program words after the
instruction run before the transfer.  A conditional branch
that is not taken runs them as ordinary code, except in the even half of a
sequential pair.

- **Odd half or 48-bit:** the slots are the next `n` words.  The even half
  of a parallel pair with the branch in the odd half runs.
- **Even half of a parallel pair:** the odd half runs, then `n` words.
- **Even half of a sequential pair:** the odd half is the first slot.  With
  `#0` the odd half is skipped when the branch is taken; with `#n`, the
  odd half and `n` − 1 words run.
- **Even half, not taken:** the odd half runs, and the following words can
  give wrong accumulator values (compiler).  After
  `gotoc.24 neq1,t,#0; inc a1,a1` with `move a2,0x1111` or `move a2h,0x4321`
  as the next word, `a0h` was 0; with other 48-bit moves, `a0h` took other
  values.  With `inc a2,a2; inc a1,a1` as the next word, the two increments
  of `a1` gave 3.  A `nop` word, `add a2,a2,0x7777`, and `move a2,-2` after
  the pair left the accumulators right.  Put a conditional branch in the
  odd half or beside a `nop`.
- **Limits:** the firmware uses up to `#2` on conditional branches and
  calls.  `gotoc …,#3` ran the target twice.
- **Time:** a transfer costs about four program words, and the slot words
  are free.  50 branches a pass of a loop, 10,000 passes, against
  a loop of 102 words of `nop || nop` in 52 periodic interrupts:
  `goto.48` taken took 100 interrupts with `#0`, `#1`, or `#2` and a `nop`
  word in each slot, about 3.9 words a branch; `gotoc` took 125, about
  4.8, taken or not, 24 or 48 bits wide, and with two slot words; a
  `call.48` of `return,#0 || nop` took 247, about 9.6 words for the pair.

## Loops

- **`repeat n`:** runs the next instruction `n` times; `repeat 0` skips
  the instruction.  The next instruction is a 48-bit instruction, a
  parallel pair, or one 24-bit half: after `repeat` in the even half of a
  sequential pair, the odd half repeats.  When the target is the even half
  of a sequential pair, that half repeats and the odd half does not run.
- **`repeat n` and the next sequential pair:** after `repeat n` in the even
  half with an even `n`, the odd half of the next sequential pair does not
  run.  After `repeat n` in a word of its own that repeats the even half of
  a sequential pair, an odd `n` does the same.  A parallel pair or a 48-bit
  instruction as the next word runs in full (compiler).
- **`repeat reg`:** the three words after the instruction run once, and the
  fourth word repeats `reg` times.
- **`bkrep n,end,#d`:** the `d` words after the instruction run once.  The
  block from there to `end` runs `n` times.  `lc` holds the passes left
  after the current one.  `n` = 0 runs the block once and leaves the loop
  active.
- **Distance:** the last word of the block must be the fourth word after
  `bkrep` or later.  With a register count, the fourth word was too early
  and the sixth worked.  A shorter loop runs once and stays active.
- **Leaving:** `breakc` ends the loop and branches.  `continue` starts the
  next pass, or leaves after the last.  A `goto` out of the block leaves the
  loop active.
- **`pstatus`:** bits 2..0 hold the nesting level and bit 3 is set inside a
  loop; four levels nest.

## Conditional execution

`ifexe` runs an instruction when a conditional-execution flag is 1.  A
24-bit instruction tests `ce2` in the odd half of a parallel pair and `ce1`
elsewhere; a 48-bit instruction names the flag.

`loadceN mode,A,B,C,table` writes `ccfgN` (mode in bits 13..12, flag
selectors in bits 11..0) and a byte of `ctbl`.  Bit `A<<2 | B<<1 | C` of
`table` is the flag's value for the three selected status flags.

| Mode | Flag value | A skipped instruction |
|---|---|---|
| `static` (3) | computed once, by `loadce` | still updates pointers |
| `dynamic` (1) | follows the status flags; `est` shows the current value | still updates pointers |
| `full` (2) | computed once, by `loadce` | does not update pointers |

A skipped instruction writes no flags.  In a parallel pair, a dynamic flag
follows the status flags from before the pair.  In full mode the flag is
sampled early; see Latency.  The firmware runs in static mode outside
`loadce` sequences (`ccfg1` = `ccfg2` = 0x3880).

- **Leaving full mode:** with `ccfg1` in full mode, an instruction under
  `ifexe(ce1)` within three instruction times behind `loadce1 static` may
  take a wrong flag.  Behind a compare of equal words and `loadce1
  static,z1,v1,v1,0xf0`, `inc a0,a0 ifexe(ce)` was skipped after 0 to 3
  words of `nop || nop`, and ran after 4 words, after 3 sequential pairs
  of `nop`, and behind a `goto`, a `gotoc` taken or not, a `call`, or a
  `return` between the two.  The same held with full mode from `loadce1
  full` with the opposite flag, also with an `ifexe` behind that
  `loadce1` and with a `return` between that `loadce1` and `loadce1
  static`, from `pop ccfg1`, and from `move ccfg1` before a call.  In
  these cases, an instruction in the window ran only where the flag of
  full mode and the new flag were both 1.  A `move ccfg1` to static mode
  in place of `loadce1` takes as long.  `ccfg2` in full mode leaves `ce1`
  alone, and from static or dynamic mode `ifexe` follows `loadce1` at
  once.
- **ROM:** ROM 0xE2DE returns with `ccfg1` = 0x2600, full mode.  By
  their code, these ROM routines may return with `ccfg1` in full mode:
  0xE228, 0xE2DE, 0x1199E, 0x119C0, 0x13C64, 0x13C76, 0x148CA, 0x150EA,
  0x15214, 0x15338, 0x15C9A, 0x16C82, 0x16CC6, 0x16D9E, 0x170D6,
  0x174EC, 0x17E14, 0x17E4A, 0x18014, and 0x18890; the rest return with
  the mode that they were called in, or out of full mode.  0x119C0 calls
  hooks 0x1FC and 0x1FE in full mode.  The event play-out unit, entered
  with `ccfg1` in full mode, runs its first `loadce1` on the wrong flag
  and refuses every RFC 4733 packet by its length check.  Compiled code
  therefore runs `loadce1 static` where `ccfg1` may be in full mode
  ([carmel-cc](carmel-cc.md#generated-code), "Full mode").

## Interrupts

An interrupt pushes a return address and continues at a *vector*, a block
of eight program addresses in the table at address 0.  `trap n` does the
same from the program.  The
firmware's periodic interrupt is input 8 of the interrupt controller,
vector 0x18 at address 0xC0, which `trap 0x18` reaches too.  Vector 1 at
address 8 is the breakpoint of `trap 1` and of the core's emulation unit;
the images branch there to the boot ROM's debug monitor, which keeps the
code until a JTAG debugger lets the code go on.

- **Source:** the periodic interrupt arrived once the firmware ran the idle
  loop, about every 10,000 program words of straight code.  A stub at the
  boot-time hook saw no interrupt in 13 million words after `eni`.
- **Mask:** `pstatus` bit 4 masks interrupts.  `disi` sets the bit, and
  `eni` clears the bit.
- **Entry:** the chip pushes the return address as a call does, two words
  with the high word first, and saves no other register.  The periodic
  interrupt sets `pstatus` bit 4; `trap` leaves the bit.  The loop bits of
  `pstatus` stay: a `trap` in a block loop entered with `pstatus` = 9.
- **Handler:** `est`, `ecfg`, the accumulators, and the pointer and index
  registers arrive as the interrupted code had them, and the values that a
  handler leaves in them reach the interrupted code.  A handler saves and
  restores every register that the handler writes, `est` included; a
  restore by `move est,*mem` two words before `returni` sufficed.  ROM
  0xA710 also saves `pacfg`, `pstatus`, and `lc`, `lsa`, and `lea` of all
  four loop levels.
- **`ccfg1`:** ROM 0xA710 saves `est`, `ccfg1`, and `ccfg2`, and the
  restore before `returni` pops `ccfg1`, then `est` two instruction
  times later, seven instruction times before the code at the return
  address.  A handler that saved both, switched `ccfg1` to full mode with
  the opposite flag, and restored both in that order and distance, or
  with `pop ccfg1`, `pop est`, and `returni` in three words, left the
  right flag to an `ifexe(ce1)` right behind a `trap` 0 to 3 words behind
  `loadce1 static`, with `ccfg1` in full or static mode before that
  `loadce1`.  A handler that popped `est` and then `ccfg1` right before
  `returni` left the flag of its own full mode.  The
  firmware's vectors lead to the ROM's handlers, so an interrupt leaves
  `ccfg1` and `ce1` to compiled code as the code had them.
- **Return:** `returni` pops the return address and clears `pstatus` bit 4,
  also after a `trap` from code that had the bit set.  `return` in the
  handler of a `trap` returns the same way and leaves the bit.
- **Return address:** the instruction that runs next: the next program
  word, or the odd half of a sequential pair, which gives an odd address.
  After `trap` in the even half of a sequential pair, the odd half does not
  run.
- **`eni`:** a pending interrupt is taken directly after `eni`, before the
  next program word, and before the odd half of the same sequential pair,
  also when the next instruction is `disi`.
- **`disi`:** no interrupt is taken after `disi`.  With interrupts arriving
  at every word before a `disi`, 134 in two runs, no interrupt returned
  to the words after the `disi`.

- **`pstatus` as an operand:** `move aNl,pstatus` reads the mask as the
  last `eni` or `disi` left the mask, in the next word and in the odd half
  of the same sequential pair.  In a parallel pair with `disi` or `eni`,
  the move reads the value from before the pair.  After an interrupt
  returned, a read gave bit 4 clear in every pass of the loops below.
- **Writes to `pstatus`:** a move or a `pop` into `pstatus` arrives three
  program words late.  A read in the three words behind the write gives
  the old value, and after a write that clears bit 4 a pending interrupt
  returned to the fourth word behind the write.  A `disi` one, three, or
  four words behind a write that clears bit 4 left the bit set.  `eni` and
  `disi` have no such delay.
- **Save and restore:** `move aNl,pstatus` and `disi`, then later
  `testbit aNl,4`, a branch, and `eni`, mask a section and put the mask
  back.  With interrupts arriving at every word of such a loop, about 350
  per test, no interrupt returned to a word between the `disi` and the
  `eni`, also with a second pair inside the section, whose `testbit`
  finds bit 4 set and skips the `eni`.  An interrupt between the move and
  the `disi` in one sequential pair returns to the `disi`.

An interrupt waits for the end of these sequences:

- **Delay slots:** a `goto`, `gotoc`, `call`, or `return` with its delay
  slots, taken or not.  The interrupt returns to the target, or to the
  word after the slots of a branch that is not taken.
- **`repeat`:** `repeat n` with all `n` runs of the repeated instruction,
  so a long `repeat` delays the interrupt.
- **`bkrep`:** `bkrep` with the delay words.

An interrupt is taken between the halves of a sequential pair, between the
words of a `bkrep` block, and between
an instruction that sets flags and an `ifexe` instruction in dynamic mode.
A parallel pair is one instruction.

In loops that ran with interrupts enabled, 383 interrupts over branches,
calls, and pairs, 362 over `repeat` and `bkrep`, and 234 over `ifexe` left
every sum right, with a handler that restores `est`, `r0`, and `a0`, and
none returned into a sequence of the list above.

**Open:** nested interrupts, the interrupt controller's registers
(`(ext)1` to `(ext)7`), what `returni` tells the controller, and what
starts the periodic interrupt.

## Data pages

`(ext)0x10` selects the *data page*: a second set of data words at the
addresses of the firmware's frame store.  The firmware writes 2 for
the jitter buffer's frames, 1 in two other places, and 0 elsewhere.

- **Scope:** with page 2 selected, every access to a paged address reads
  and writes the page's word: through each of `r0` to `r7`, with an
  offset, an index, or a post-increment, at an absolute address, in a
  24-bit or a 48-bit instruction, on either side of a move from memory to
  memory, and in a repeated move.  The words of page 0 at the same
  addresses keep their values.
- **Addresses:** page 2 has words of its own from 0x5800 on.  Words
  written on page 2 at 0x5800, 0x5900, 0x5E62, 0x6000, 0x7060, 0x7100,
  and 0x7F00 read back, while page 0 at 0x5800, 0x5900, 0x6000, 0x7060,
  0x7100, and 0x7F00 kept the download image's words: on page 0, 0x5800
  to 0x7FFF, which holds the constant tables, ignores the EDSP's writes.
  The range is a data ROM: after a download that wrote other words there,
  which a read through the boot loader returns, the running EDSP reads the
  ROM's words of every table ([Download tables](vinetic-tables.md#constant-block), "Constant block").
  0x5000, 0x57F0, and 0x57FE kept no word written on either page.
  Sums of 64 words were equal between the pages at 0x3000, 0x5000,
  0x6000, 0x6800, 0x7000, 0x8000, 0xA000, 0xC000, and 0xF000 and differed
  at 0x7200 to 0x73BF, and a word at 0x4440 written with page 2 read back
  with page 0.
- **Download:** the words that a download writes at 0x5800 on land in
  page 2: after a download and LEC 0's first run, page 2 at
  0x5D00 to 0x5DFF, which the first run leaves, held the download
  image's words there.  A download thus writes over the
  LEC's first memory blocks.  The firmware keeps the LEC's first memory
  blocks (0x5900, 0x5E62, 0x63C4, 0x6926) and the jitter buffer's frame
  store (0x7380 to 0x7FFF) in page 2.
- **Delay:** a write to `(ext)0x10` selects the page three instructions
  later, in both directions.  The three instructions behind the write, as
  48-bit instructions, as halves of sequential pairs, or as words of
  `nop || nop`, still see the page from before.

## Shifts

`shifta` and `shiftl` shift a 40-bit value left for a positive count and
right for a negative one.  `shifta` sign-extends a 16-bit operand
and shifts right arithmetically; `shiftl` zero-extends and shifts right
logically.  A count from a register is the low seven bits, signed, limited
to ±40: 0x7fff shifts right by 1, and 0x40 shifts right by 40.  `v` and `l`
do not change.

With `ecfg` bit 2, `shifta` of an accumulator to the left saturates the
40-bit result to 32 bits, after the bits that pass bit 39 are lost: 1
shifted by 31 gives 0x7FFFFFFF, by 39 0x80000000, and by 40 0.

## Multiplies

`mpyXY` multiplies two 16-bit operands; `X` and `Y` are `s` or `u` for a
signed or unsigned first and second operand.  `ecfg` bit 0 shifts
the product left by one.  `mac*` adds the product to the accumulator,
`msu*` subtracts, and `maa` adds the product to the accumulator shifted
right by 16.  `mpyr` adds 0x8000 and clears the low word.

The 48-bit `mpy*` and `mac*` read a half of `a4` or `a5` as the same half
of `a0` or `a1`: `mpyuu.48 a0,a4l,a5l` gives `a0l` times `a1l`.  Halves of
`a0` to `a3` work, and 48-bit `add` reads `a4` and `a5` right (compiler).

- **`op3`:** as the first operand of a 24-bit multiply, `op3` reads the
  second operand: `mpyss a1,op3,a3h` with `a3h` = 5 gives 25, and the
  event play-out's oscillator squares a value this way.  As the
  source of a move, `op3` read 5 after a product with `a3h` = 5, and 0
  after other instructions and after a move into `op3`; that use is open.

## Bit fields

A *field* is `width` bits of a value, starting at bit `position`.  The
control word of `extractz`, `extracts`, and `insert` names the field:
`width` in bits 12..8 and `position` in bits 4..0, each 0 to 31.
`0x808` is the high byte of a word, and `0x51b` is bits 31..27.

- **Control from an accumulator:** `width` is the low five bits of the low
  word and `position` the low five bits of the high word.  With `a1h` = 4
  and `a1l` = 1, `extracts a0l,*p,a1` reads bit 4.
- **Source:** 40 bits.  A 16-bit source (a half or a memory word) is
  sign-extended, so a field of `a2` can reach into the guard byte, and a
  field that passes bit 15 of a 16-bit source reads sign bits.
  `extractz a0l,a2l,0x80c` with `a2l` = 0xc3b1 gives 0x00fc.
- **`extractz dst,src,ctl`:** `dst` takes the field, zero-extended to the
  size of `dst`: 16 bits for a half or a memory word, 40 bits for an
  accumulator.  The other parts of an accumulator keep their values.
  `m` is 0.  A width of 0 gives 0.
- **`extracts`:** the same with the field sign-extended from the field's
  top bit, and `m` is that bit.  One bit gives 0 or 0xffff.  A width of 0
  gave 0 for position 0 and −1 for position 8.
- **`insert dst,src,ctl`:** bits `position` to `position + width − 1` of
  `dst` take the low `width` bits of `src`, and all other bits of `dst`
  stay.  A half or a memory word is 16 bits wide: field bits past bit 15
  are dropped and do not reach the other half.  An accumulator is 40 bits
  wide; the guard byte and the high word stay.  `insert a0l,a2h,0x206`
  with `a0l` = 0x3333 and `a2h` = 0x8765 gives 0x3373.
- **Flags:** `z` is 1 when the value written is 0: 16 bits for a half or a
  memory word, and all 40 bits for an accumulator, where `insert` counts
  the kept bits too.  `extract*` write `m`; `insert` leaves `m`.  `c`, `v`,
  `l`, and `e` stay.
- **Pairs:** `ifexe` skips the write.  The firmware places these
  instructions alone or in the even half.
- **Control bit 5:** `insert` with bit 5 of the control word set (position
  32 and up) writes zeros into the field at `position` − 32.  `extract*`
  ignores the bit.  The firmware does not use such control words.

## Exponent

`exp dst,src` counts the left shifts that normalize `src` to 32 bits:
the number of bits below bit 39 that equal bit 39, minus 8.

- **Accumulator source:** 30 for 1, 0 for 0x40000000, −1 for 0x80000000,
  −8 for 0x7fffffffff, and 31 for −1.  A value that needs the guard byte
  gives a negative count, which `shifta` takes as a right shift.
- **16-bit source:** lined up with bit 16: 14 for 1, 0 for 0x4000 and
  0x8000, and 15 for 0xffff.
- **Zero:** `exp` of 0 gives 0.
- **Destination:** a half takes the count as a 16-bit number and the rest
  of the accumulator stays, also when the half belongs to the source
  (`exp a2l,a2`).  An accumulator takes the count in 40 bits.
- **Flags:** `z` and `m` of the count.  `c`, `v`, `l`, and `e` stay.

## Division step

`divsh btr,aN,x` does one step of a restoring division of `aN` by the
16-bit `x`.  With `d` = `x` sign-extended and shifted left by 15,
and `t` = `aN` − `d` in 40 bits:

- `aN` ≥ `d`: `aN` becomes 2 × `t` + `q`.
- `aN` < `d`: `aN` becomes 2 × `aN` + `q`.

The compare is signed and right when the difference overflows.  The
quotient bit `q` is 1 when bit 39 of `t` is 0, so `q` is 1 exactly for
`aN` ≥ `d` unless the difference overflows.  The result wraps.  This rule
gave the chip's value after 1, 2, 15, and 16 steps for 22 operand pairs of
both signs, 88 tests.  The instruction writes no flags and left `btr1`
alone.

- **Non-negative operands:** `repeat 15` and `divsh btr,a2,a1l` with a
  dividend 0 ≤ `a2h` < `a1l` and `a2l` = 0 leave the quotient
  `a2h` × 0x8000 / `a1l` in `a2l`: 0x2000 by 0x4000 gives 0x4000, and
  0x4000 by 0x4000 gives 0x7fff.
- **Negative dividend:** below a positive `d` every step doubles, so the
  steps give no quotient: 0xffe0000000 by 0x4000 is 0xffc0000000 after one
  step.  After the tenth doubling the value is 0x8000000000, where the
  difference overflows: the next step gives 1, and 15 steps give 0x10.
- **Negative divisor:** a non-negative `aN` is above `d` in every step, and
  the step adds |`d`|: 0x20000000 by 0xc000 gives 0x80000001.
- **Signed division:** divide the magnitudes and negate the quotient, as
  ROM 0xAC9A does.  That routine and the firmware pass non-negative
  operands, and `carmel-cc` emits no `divsh`.

## Min and max

`min dst,x,y` and `max dst,x,y` store the smaller or larger of `x` and `y`,
and `min dst,y` means `min dst,y,dst`.

- **Compare:** signed, 16 bits for halves and memory words and 40 bits for
  accumulators.  The 40-bit compare is right when the difference
  overflows.  `minu` and `maxu` compare unsigned, an accumulator as a
  40-bit number.
- **Destination:** a half or a memory word takes 16 bits and the rest of
  an accumulator stays; halves of different accumulators mix freely.
- **Flags:** `min` and `max` write `z`, `m`, and `v` as `cmp x,y` does, so
  `min a0l,a2l` gives the flags of `a2l` − `a0l`; `l` is set with `v`.
  `minu` and `maxu` write `z` and `c` as `cmpu x,y` does.  The other flags
  stay.
- **`maxm dst,y,rN` and `maxum dst,*p`:** as `max` and `maxu`, and
  when `y` is greater than `dst`, `minmax` takes `rN`, or the address of
  the memory operand.  A tie leaves `minmax`.  A pointer update of the
  same word comes after: `maxm a4,a1,r4 || move *r4++,a0h` records the old
  `r4`, and `repeat n` with `maxum a2l,*r0++` leaves the address of the
  first largest word.
- **`minmax`:** `move minmax,a2l` took the value that `a2l` had before the
  preceding program word, as a pointer register does; see Latency.

## Modes

`ecfg` is 0 when the firmware starts; functions set bits and restore them.

| Bit | Effect |
|---|---|
| 0 | products are shifted left by one |
| 1 | `round` rounds a tie to even instead of up |
| 2 | results of `add` and `sub` saturate to 16 bits for a 16-bit destination and to 32 bits for an accumulator; `l` is set.  A 40-bit overflow still wraps; `abs` of a half saturates as well, 0x8000 to 0x7FFF, and so does a left `shifta`; see Shifts |
| 3 | a store of an accumulator to 16-bit or 32-bit memory saturates the 40-bit value to 32 bits first; `l` is set.  `add rmw1,*p,a1h` saturates the 16-bit sum: 0x7FFF + 1 gave 0x7FFF |
| 4 | writable; effect open |
| 5 | reads as 0 |

Without bits 2 and 3, results wrap.  `lim` saturates a 40-bit value to 32
bits in every mode.  Compares, `max`, `min`, `maxu`, and `minu` gave
the same flags and results with bit 2 set as without, at the ends of the
signed and unsigned ranges, of halves, of accumulators, and with an
immediate.

## Encodings to avoid

The assembler accepts these, and the chip does something else:

- **`move rX,rY` and `move rX,rnY`, 24-bit:** `rX` keeps its value.  The
  48-bit form and `changer` work.
- **`move` from `sp`:** see Stack.
- **`push32` and `pop32`** with pairs other than `r0`–`r3` and `r4`–`r7`.
- **`add rN,…`:** an ALU result into a pointer register did not arrive.
- **Program memory from 0x8000:** code downloaded there did not run.
- **`changer rX,rY+k`, 24-bit, with two registers** and `k` other than 1,
  −1, or an index register: the encoding has one register field, and the
  24-bit grammar puts the bits of both register numbers there.
  `changer.24 r0,r1+3` and `changer.24 r1,r0+15` encode as
  `changer r1,r1+k`, which adds `k` to `r1`.  The 48-bit form assigns `rX`,
  and the 24-bit `changer rX,rX+k` works.  Without a size suffix, the
  assembler of `crates/carmel` takes the 48-bit form for two registers.
- **`callabs aN`, 48-bit:** calls the address in `a0` for every `aN`, and
  takes the value that `a0` had before the two preceding program words.
  The 24-bit form calls through `a0` to `a3`.
- **`mpy*` and `mac*`, 48-bit, with a half of `a4` or `a5`:** see
  Multiplies.  The 24-bit form encodes halves of `a0` to `a3` only.
- **`op *addr,*addr,aMl`:** with an absolute address on both sides, `or`
  and `add` left the word as the word was.  `setbit *addr,n` works.
- **A conditional branch in the even half of a sequential pair:** see
  Delay slots.
- **`move aNl,k` in the odd half of a parallel pair:** see Pairs.
- **`repeat` beside a sequential pair:** see Loops.

The assembler of `crates/carmel` rejects the forms of this list that show
in the text of an instruction and its place in a program word, and names
the rule in the error.  A comment that starts with `unsafe` or
`unsafe(rule,...)` allows them on one line, `carmel asm
--allow-unsafe-encodings` and `layout_unchecked` allow them everywhere, and
`carmel dis` writes the comment on each line of an image that has such a
form.  The latency rules are not
checked.

## Compiled code

Behavior that compiled code relies on, besides the entries marked
(compiler) above:

- **`rnN` from an immediate:** usable at once, also with `(long*)`.
- **`callabs *(long*)mem`:** works.
- **`repeat rN` over a parallel pair:** with `repeat rN || nop`, three nop
  words, and `move *rA++,*rB++ || nop` or `move *rA++,aMl || nop` as the
  fourth word, counts of 0 to 10 moved that many words; a count of 0
  moved no word.  The register came from an accumulator, one sequential
  pair or two words earlier.
- **`repeat rN` after a call:** the ROM's `repeat r4` at 0xA2B4 took a
  count that `move r4,aMl` loaded in the words before the call.
- **Nop pairs as padding:** a sequential pair of two `nop`, and a 24-bit
  instruction with `nop` as its odd half, gave a pointer or index
  register's load the distance in all compiled code.
- **Registers across a call:** a callee read `r4`, `rn0`, `a2`, and `a1l`
  that the caller loaded in the words before the call, and the caller
  read `rn4`, `rn5`, `rn7`, and the flags that the callee wrote in the
  words before `return`.
- **`(ext)` reads:** `move.48 aNl,(ext)0x7e` in compiled code read the
  value that the same instruction in a called routine read.

## Open

- `rol`, `ror`, `divsl`, `minm`, `maxbtr`, `minbtr`, `add2`, `sub2`, `lim8`,
  `swap`, `bankxchg`, `movd2p`, `movp2d`, and CLIW references.
- The `btr` operand of `divsh`.
- The pointer modes `reg` and `bitr`.
- `goabs` from an accumulator, and the return address of a call in the
  even half of a sequential pair.
- Interrupts: nested interrupts, the interrupt controller's registers, and
  what starts the periodic interrupt.
