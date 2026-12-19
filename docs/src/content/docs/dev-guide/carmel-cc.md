---
title: "carmel-cc"
---

carmel-cc (`dsp/vinetic/compiler`) compiles LLVM IR to assembly for the Infineon Carmel core in the VINETIC-2ATA, in the syntax that [carmel](carmel.md) assembles.  The IR comes from `rustc` or `clang` for the `msp430` target, whose data layout has the 16-bit pointers that Carmel needs.  Paths on this page are in `dsp/vinetic`.

| Path | Contents |
| --- | --- |
| `compiler/src/` | The compiler |
| `compiler/rt/rt.c` | The runtime: division, 64-bit multiply and shifts, bit counting, and `memcpy` and its kin.  Built into the compiler and linked into every program |
| `compiler/dsp/` | Multiply-accumulate loops for the firmware and tests; see [Multiply-accumulate loops](#multiply-accumulate-loops) |
| `compiler/tests/` | Tests of the command line |

With the [prerequisites](vinetic.md#prerequisites), build the compiler in `dsp/vinetic`:

```sh
cargo build --release -p carmel-cc
```

The binary is `target/release/carmel-cc` in the repository's workspace.

## Use

`fwbuild` runs these steps for the [firmware](vinetic.md#firmware).  Compile Rust to bitcode, with `core` built from source.  `RUSTC_BOOTSTRAP=1` lets the stable compiler take `-Z build-std`; a nightly compiler may carry a newer LLVM than the system's.

```
cd CRATE
RUSTC_BOOTSTRAP=1 \
RUSTFLAGS="--emit=llvm-bc -Cllvm-args=-force-attribute=null_pointer_is_valid" \
    cargo build --release --lib -Z build-std=core --target msp430-none-elf
```

The crate needs `panic = "abort"`, `opt-level = "s"` or `"z"`, and `codegen-units = 1` in its profile; see `firmware/Cargo.toml`.  The bitcode of the crate, of each dependency, and of `core` lands in `target/msp430-none-elf/release/deps/*.bc`.  For C, use `clang --target=msp430 -Os -ffreestanding -fno-delete-null-pointer-checks -emit-llvm -c`.  [Data address 0](#data-address-0) explains the flag about null pointers.

Compile the bitcode files together:

```
carmel-cc deps/*.bc --root main --define rom_sdiv32=0xac9a \
    --code-base 0xca --data-base 0x3000 -o out.s --map out.map
```

- **`--root`:** a function to compile, with all that the function reaches.  Without the option, the roots are the externally visible functions whose names are not Rust-mangled, e.g., `#[no_mangle]` functions.
- **`--define NAME=ADDRESS`:** the address of a function or global, e.g., a ROM routine or a firmware variable.  Calls of the function go to the address, and a body of the function in the input is not compiled.  A root is compiled whatever the option says, and calls go to that code.
- **`--place NAME=ADDRESS`:** the program address of one compiled function.  The other functions, the runtime, and `__trap` follow one another from `--code-base`.
- **`--bindings FILE`:** registers of functions that do not follow the calling convention; see [Bindings](#bindings).
- **`--map`:** a file of `address name` lines for functions and globals.  A function's line has a third field, the function's size in program addresses.

The output has a `.pram` section with the code and a `.dram` section with the globals, which `carmel::layout` of `crates/carmel` assembles.

A function's label is the function's name, with `_` for characters that the assembler does not take, and with `_` appended when the assembler reads the name as something else, e.g., `r0`.  The labels inside a function start with the function's label.  A function's code and size do not depend on any address: calls and jumps to other functions are 48 bits wide, so a function that fits a hole in one build fits the hole in the next.  The compiler stops when two functions overlap.

## Memory model

A data word holds two bytes of the source language, low byte in bits 7..0.  An `i16` or a pointer in memory is one word, an `i32` two words with the low word first, and a struct field at byte offset 2k is at word offset k, as in the firmware's structures.

- **Pointers:** a pointer is a word address.  Bit 15 set means the upper byte of the word, so only words below 0x8000 have byte addresses.  A function pointer is a program address below 0x10000.
- **High addresses:** a pointer that may reach a word at 0x8000 or above takes part in word access, word offsets, and word compares only.  The compiler refuses a cast to an integer, an ordered compare by byte address, an offset that may be odd, a mask of the address, and a byte access whose half of the word is unknown, unless every word that the pointer reaches lies below 0x8000, as for copies (see "Copies").  A pointer that data memory held, a pointer from a caller with an alignment of 2, and a byte offset that the IR shows to be even, e.g., an index that a loop steps by 8, keep to words.  `--low-data` says that all data lies below 0x8000 and lifts the refusals.
- **Integers from pointers:** a pointer cast to an integer is the byte address, twice the word address plus one for the upper byte, so pointer arithmetic on integers works as LLVM expects.  `mem::at(addr)` of the firmware makes the pointer for a word address of the chip.  A function cast to an integer is the program address; see [Code pointers](#code-pointers).
- **Pointers in data memory:** a word of data memory that holds a pointer holds the word address, as the firmware's structures do.  LLVM takes memory to hold a pointer's integer value instead, the byte address: when code stores a word as an integer and reads the word back as a pointer, LLVM replaces the read with a conversion of the stored integer, and the word address would pass for a byte address.  Code therefore keeps such words as integers and converts them with two declared functions, which the optimizer does not see through:

  ```rust
  unsafe extern "C" {
      #[unsafe(ffi_const)]
      fn __carmel_ptr(addr: u16) -> *mut u8;
      #[unsafe(ffi_const)]
      fn __carmel_addr(p: *const u8) -> u16;
  }
  ```

  `ffi_const` needs `#![feature(ffi_const)]`, which `RUSTC_BOOTSTRAP=1` allows.  Both compile to nothing: a word that only `__carmel_ptr` reads loads straight into a pointer register, and a word that only `__carmel_addr` writes stores from one.  For example, the firmware's `Ptr<T>` is a `u16` whose `get` is `__carmel_ptr(self.0)`, so that a read of the field right after a store of a data address gives the pointer for that address.  The firmware's `mem::at`, a rotate by one around the cast, compiles to the same copies.  The compiler stops at a cast of any other integer to a pointer, unless the integer is a byte address by construction: a pointer cast to an integer, a number from a stack slot, an index doubled, or arithmetic on these.
- **Word access:** a load or store of 2, 4, 8, or 16 bytes that the IR aligns to 2 moves whole words and does not look at bit 15, so such access reaches all 64K words.
- **Byte access:** an `i8` load reads a word and takes one half; an `i8` store reads, merges, and writes the word.  The compiler knows the half when the pointer comes from a global, a stack slot, an aligned argument, or constant offsets from one of these.  Otherwise the access calls the runtime's `__carmel_ldb` or `__carmel_stb`, which reach words below 0x8000 only.
- **Unaligned access:** a load or store of more than one byte without an alignment of 2 is done byte by byte.
- **Copies:** `memcpy` and `memset` of whole words between word addresses compile to a repeated move, with a constant count or with a count that the IR shows to be whole words, e.g., `copy_nonoverlapping` and `fill` on `u16`, and a count under an even mask.  The call's alignment of 2 makes a word address.  A `memmove` of up to four words, and a load of 48 or 64 bits that one store writes back, go through accumulators; a longer `memmove` to lower addresses of the same object is a copy.  Others call the runtime, which works byte by byte with byte addresses and so reaches data words below 0x8000 only: the compiler refuses such a call unless the addresses are the stack, globals, or constant addresses below 0x8000, also through the callers of a function that only the program calls.
- **Globals:** an initializer's bytes are packed two to a word.

The rule is always correct: every byte of the source language has one place, so LLVM may read any object byte by byte or word by word.  The cost is on bytes: prefer `u16` to `u8` and `bool` in structures that the code updates often.

## Code pointers

A code pointer is an integer that holds a program address.  The firmware keeps code pointers in 32 bits: a stage function returns the next stage in `a0`, and ROM routines take callbacks in `a0` and `a1`.  As an integer, a code pointer follows the calling convention of integers, so a stage function returns `u32`.

| Rust | Result |
|---|---|
| `f as usize` | The program address of function `f`, 16 bits.  `f as usize as u32` is a code pointer for a function below 0x10000 |
| `__carmel_code(f as *const ()) -> u32` | The program address in full, e.g., of a ROM routine above 0xFFFF that `--define` names.  Also takes a function pointer that is not a constant |
| `transmute::<usize, extern "C" fn(..)>(n)(..)` | A call of program address `n` |
| A declared function whose name starts with `__carmel_call` | A call of the 32-bit program address in the first argument, with the other arguments in the convention's places, or in the places that a binding of the name gives |
| `static T: [Entry; N]` with `struct Entry { f: extern "C" fn(), high: u16 }` | Two-word code pointers in `.dram`, as in the firmware's tables |

```rust
unsafe extern "C" {
    fn __carmel_code(f: *const ()) -> u32;
    #[link_name = "__carmel_call_handler"]
    fn call_handler(target: u32, cmd: *mut u16) -> u16;
}
```

A constant address makes a direct call.  Another address goes through an accumulator of `a0` to `a3` and the 24-bit `callabs`.

The cast `p as usize` gives the program address when the IR shows `p` to be a function: a function's name, a choice among functions, or a pointer that the same function calls.  For another function pointer, e.g., one loaded from memory, the cast gives the doubled address of a data pointer; use `__carmel_code`.

## Bindings

A bindings file names the registers of functions that do not follow the calling convention: ROM routines, firmware routines, and Rust functions that such routines call.

```toml
[[function]]
name = "cmd_per_channel"
address = 0xa31a
args = ["r0", "r4", "r1", "r5", "rn0", "a2l", "a0", "a1"]
clobbers = ["rn3"]

[[function]]
name = "asm_mix"
args = ["r4", "rn0", "a2", "a1l"]
ret = ["rn4", "rn5", "rn7", "eq"]
```

| Key | Content |
|---|---|
| `name` | The function's name in the IR |
| `address` | The program address, as `--define` gives |
| `args` | The register of each argument scalar, in order.  Without the key, the arguments follow the convention |
| `ret` | The register of the result, or a list for a struct's words.  Without the key, the result follows the convention |
| `clobbers` | Registers that the function changes and the convention preserves |
| `preserves` | Registers that the function keeps and the convention lets a function change |
| `page` | A data page that a call selects for the callee: the caller selects the page, waits three program words, calls, and selects page 0 again |
| `modes` | `"any"` for a defined function that takes calls in any `ecfg` and `pacfg`: the function saves both, writes 0 to both on entry, and restores both on return |
| `ecfg_on_return` | With `modes`, the `ecfg` that the function returns with in place of the caller's |
| `ccfg1_full` | `true` for a declared function that may return with `ccfg1` in full mode; see "Full mode" in [Generated code](#generated-code) |

- **Registers:** `a0`–`a5` take up to 32 bits; `a0l`–`a5h`, `r0`–`r7`, and `rn0`–`rn7` take up to 16 bits.  An integer in `rN` or `rnN` is the plain number, and a pointer the word address.  A value of up to 16 bits in a whole accumulator is zero-extended by a caller, and read from the low word by the function.
- **Declared function:** a call moves the arguments into the registers, the index registers last, and reads the results from the registers.  The caller keeps no value in a register that the call changes, and saves a `clobbers` register that the caller must preserve.
- **Defined function:** the function reads the arguments from the registers on entry and leaves the results in the registers.  The function restores the convention's preserved registers and the `preserves` registers when the function changes them, except the `clobbers` and `ret` registers.
- **Struct results:** `rustc` returns a struct of more than two scalars through a pointer in the first argument.  With `ret`, the words of that struct are the listed registers in order, a whole accumulator for two words, and `args` lists the other arguments.
- **Flags:** `eq`, `neq`, `lt`, `ge`, `le`, `gt`, `ltu`, `geu`, `leu`, or `gtu` in `ret` gives 1 when the condition holds on return and 0 otherwise.  One condition per function, and for declared functions only.
- **Latency:** a call and a return are transfers, which give a pointer or index register's load the distance that [`docs/semantics.md`](https://github.com/jackrosenthal/opendeskphone/blob/main/dsp/vinetic/docs/semantics.md) asks for.
- **Errors:** the compiler stops on an unknown register, a register named twice, a count of registers that differs from the function's scalars, a value wider than its register, and a name that the input lacks.

A call to a bound function is never a jump.  An argument in `r7` needs a caller without a frame (see "Frame" in [Calling convention](#calling-convention)); `clobbers` and `ret` cannot name `r7`.

## Peripheral registers

Two declared functions compile to moves from and to the peripheral register `(ext)reg`, for a constant `reg` below 512:

```rust
unsafe extern "C" {
    fn __carmel_ext_read(reg: u16) -> u16;
    fn __carmel_ext_write(reg: u16, value: u16);
}
```

The accesses keep their order.  The compiler refuses a write to `(ext)0x10`, the data page; see [Data pages](#data-pages).

## Interrupt mask

Bit 4 of `pstatus` masks interrupts.  Four declared functions change the mask:

```rust
unsafe extern "C" {
    fn __carmel_irq_save() -> u16;
    fn __carmel_irq_restore(saved: u16);
    fn __carmel_irq_disable();
    fn __carmel_irq_enable();
}
```

| Function | Code | Effect |
|---|---|---|
| `__carmel_irq_save` | `move aNl,pstatus` and `disi` | Returns `pstatus` and masks interrupts |
| `__carmel_irq_restore` | `testbit aNl,4`, a branch, and `eni` | Enables interrupts when bit 4 of `saved` is 0 |
| `__carmel_irq_disable` | `disi` | Masks interrupts |
| `__carmel_irq_enable` | `eni` | Enables interrupts; a pending interrupt is taken at once |

- **Nesting:** a save inside a masked section returns bit 4 set, so the matching restore leaves the mask.  The saved word is an ordinary value: the word lives in a register or a frame word, also across calls.
- **Order:** the instructions stay where the source has them among the loads, stores, and calls of the function.  The function's prologue runs before the first of them, and the epilogue after the last.
- **No move to `pstatus`:** a write to `pstatus` arrives three program words late and writes the loop bits; `eni` and `disi` work at once ([`docs/semantics.md`](https://github.com/jackrosenthal/opendeskphone/blob/main/dsp/vinetic/docs/semantics.md), "Interrupts").
- **Interrupted code:** compiled code keeps no live data below `sp`, and an interrupt between any two instructions of compiled code leaves the results right, provided that the handler restores what the handler changes.

For example, with `mem::irq_save` and `mem::irq_restore` of the firmware:

```rust
let saved = mem::irq_save();
shared_counter += 1;
mem::irq_restore(saved);
```

## Data pages

`(ext)0x10` selects the *data page*, a second set of words at the data addresses of the firmware's frame store, 0x7380 to 0x7FFF, and some way below; the firmware's other data, below 0x7000, are the same words in every page.  The firmware keeps the jitter buffer's frames in page 2.  A write to the register selects the page three instructions later, for every access to such an address, whatever the pointer register ([`docs/semantics.md`](https://github.com/jackrosenthal/opendeskphone/blob/main/dsp/vinetic/docs/semantics.md), "Data pages").  Two declared functions copy words between a page and page 0:

```rust
unsafe extern "C" {
    fn __carmel_page_read(page: u16, dst: *mut u16, src: *const u16, words: u16);
    fn __carmel_page_write(page: u16, dst: *mut u16, src: *const u16, words: u16);
}
```

`__carmel_page_read` reads `src` in the page and writes `dst` in page 0; `__carmel_page_write` is the other way round.  The code selects the page, waits three program words, copies with a repeated move, selects page 0, and waits again, so that no other access of the function sees the page.  The side in page 0 must be below 0x7000.  For example, a read of the 40 words at 0x73A8 in page 2, slot 1 of the firmware's frame store:

```rust
__carmel_page_read(2, frame.as_mut_ptr(), mem::at(0x73a8), 40);
```

The compiler stops at `__carmel_ext_write(0x10, …)`: a load or store behind such a write would need the distance, and the code between the two writes would see the page.

## Multiply-accumulate loops

A *loop* is a declared function whose call `carmel-cc` replaces with a fixed sequence over fixed registers: the CLIW references of the line echo canceller and pairs of memory products, one tap per program word or faster ([`docs/cliw.md`](https://github.com/jackrosenthal/opendeskphone/blob/main/dsp/vinetic/docs/cliw.md)).  `compiler/dsp/` (crate `carmel-dsp`, library `dsp`) declares the loops for the chip and models them for the host:

```rust
let mut acc = 0i64;
unsafe { dsp::dot2_ring(&mut acc, 64, x, Ring { first, last: 0x400 }, taps) };
```

| Function | Result |
|---|---|
| `lms81` | Updates `n` taps by the samples times a step and sums the samples times the updated taps |
| `lms81_2_round` | `lms81` over two windows of one ring into one sum, whose high word, rounded and limited, is the result, with the samples behind both windows |
| `lms_shift` | Updates `n` taps by the samples times a step, rounded and saturated, and shifts the samples up by one word |
| `dot2`, `dot2_ring` | Adds `2n` products of samples and taps |
| `dot2_round`, `dot2_ring_round` | The high word of `2n` products of samples and taps, rounded and limited to 32 bits |
| `dot2_ring2_round` | `dot2_ring_round` over two windows of one ring, with the taps of the second behind the first's |
| `poly2` | Two filters over the same samples, with interleaved coefficients |
| `poly2_round` | `poly2` from 0, both sums rounded and limited, in registers |
| `far_copy`, `far_clear` | Copies or clears pairs of words up or down and adds the squares of scaled samples |
| `peak85` | Adapts the search filter's taps and finds the adjacent pair with the most energy |
| `exp32` | The left shifts that normalize a 32-bit value (`exp`) |
| `exp_sum3` | `exp` of the sum of three 32-bit values in 40 bits, negative for a sum that needs the guard byte (two `add` and `exp`) |
| `macr_sat` | The high word of a sum and a doubled product, rounded and saturated (`macr` with `ecfg` 5) |
| `shift_sat` | A 32-bit value shifted by the low seven bits of the count, limited to 40, a left shift saturated (`shifta` with `ecfg` 4) |
| `abs_sat` | The magnitude of a word, saturated (`abs` with `ecfg` 4) |

The last five compile to one instruction each over allocated registers, `exp_sum3` to three, as the saturating sums below do, in the mode that the instruction needs (see "Modes" in [Generated code](#generated-code)).

- **Arithmetic:** products are doubled, as with `ecfg` bit 0, and an accumulator is 40 bits wide and wraps.  An accumulator is an `i64` in memory that holds the 40-bit value sign-extended; the `_round` forms start from the rounding constant and keep their sums in registers.
- **More results:** a sequence returns 32 bits at most, as a function does.  `lms81_2_round` gives more through a second declared function, `__carmel_lms81_2_ends`, whose call must follow in the same block: carmel-cc takes that call's result from the sequence's registers and emits no call (`more` of `kernel::Kernel`).
- **Rings:** a `Ring` names the first word and the offset of the last word of a ring of samples, which `r5` walks in `spec` mode.  An instruction that steps the ring pointer twice reads the word behind the ring's last word for the second sample, so `dot2_ring`, `far_copy`, and `far_clear` need a copy of the ring's first word behind the ring ([`docs/semantics.md`](https://github.com/jackrosenthal/opendeskphone/blob/main/dsp/vinetic/docs/semantics.md), "Modulo addressing").
- **Banks:** taps or coefficients and samples must lie in different memory banks ([`docs/semantics.md`](https://github.com/jackrosenthal/opendeskphone/blob/main/dsp/vinetic/docs/semantics.md), "Pairs").
- **Registers:** the sequence sets and clears `ecfg` and `pacfg`, and changes `rl2`, `rm2`, `rl4`, `rm4`, `ff1`, `minmax`, and `est`, which compiled code does not use.  The accumulators and pointers that the sequence changes count as changed by the call.
- **Saturating sums:** `saturating_add` and `saturating_sub` of `i16` and `i32` compile to `add` and `sub` with `ecfg` 4, which saturate to the destination's width ([`docs/semantics.md`](https://github.com/jackrosenthal/opendeskphone/blob/main/dsp/vinetic/docs/semantics.md), "Modes").
- **CLIW definitions:** `lms81`, `far_copy`, `far_clear`, and `peak85` reference five CLIW definitions (`Def` of `compiler/src/kernel.rs`), whose text carmel-cc takes by name (`lms`, `far_load`, `far_store`, `far_clear`, `peak`) from the table that `--cliw` names, `firmware/cliw.txt`; a loop whose definition the table lacks is an error.  carmel-cc gives them the first indices of `--cliw-free` (default 0x81–0x85 and 0x89–0xFF, which no reference line of the mask ROM runs; `fwbuild` passes the indices that `firmware/cliw.txt` leaves free too) and writes the definitions that the code references behind the code, as `.cliw` words at 0xE80000 plus four times the index.  `fwbuild` puts them in the image's table.  A reference line takes the access hints of its definition's reads and writes ([`docs/cliw.md`](https://github.com/jackrosenthal/opendeskphone/blob/main/dsp/vinetic/docs/cliw.md), "What the reference line adds").
- **Limits:** `lms81` tells whether an update left 32 bits: the stored tap saturates, and the sum takes the update's high word as it is ([`docs/cliw.md`](https://github.com/jackrosenthal/opendeskphone/blob/main/dsp/vinetic/docs/cliw.md), "Chip behavior").

## Data address 0

Data address 0 is a word like any other, and the firmware reads through a pointer before the test for 0 in places.  LLVM takes a pointer that code reads through for a pointer other than 0 and drops the later test, unless the function has the attribute `null_pointer_is_valid`.  `rustc` optimizes before `carmel-cc` sees the bitcode, so the attribute comes from the flags of the build:

| Compiler | Flag |
|---|---|
| `rustc` | `-Cllvm-args=-force-attribute=null_pointer_is_valid` in `RUSTFLAGS`, which also covers `core` under `-Z build-std` |
| `clang` | `-fno-delete-null-pointer-checks` |

- **Check:** `carmel-cc` stops at a function without the attribute.
- **Raw pointers:** with the attribute, `*p` followed by `p.is_null()` compiles to the read and the test.
- **References:** `&T`, `&mut T`, `Box`, and `NonNull` are never 0 for `rustc` itself: `Option<&T>` stores `None` as 0, and the IR marks such pointers `nonnull`.  Reach data address 0 through raw pointers only.  `carmel-cc` warns about a root whose parameter or result has the mark, since code outside the module may pass any address.

## Calling convention

The convention is the one that the mask ROM's compiled routines use.

| Value | Place |
|---|---|
| Integer of up to 16 bits | `a0l`, `a0h`, `a1l`, `a1h`, `a2l`, `a2h`, in this order |
| Integer of 17 to 32 bits | `a0`, `a1`, `a2`; sign-extended to 40 bits when the integer has 32 bits |
| Pointer | `r0`, `r4`, `r1`, `r5` |
| Other arguments | Stack words, low word at the lowest address; the first is at `sp` + 3 on entry |
| Result | As the first argument of its kind would be; 33 to 64 bits in `a0` (low half) and `a1` |

- **Aggregates:** a struct counts as its scalar fields in sequence, as an argument and as a result.
- **Preserved:** `r2`, `r3`, `r6`, `r7`, `rn2`, `rn3`, `rn6`, `a3`–`a5` with their guard bytes, and `sp`.  A function pushes the ones that the function changes.
- **Scratch:** `a0`–`a2`, `r0`, `r1`, `r4`, `r5`, the other index registers, and the flags.
- **Modes:** `ecfg` and `pacfg` are 0 on entry and on return, apart from a function with the binding `modes` ("Bindings").
- **Frame:** a function with stack slots or stack arguments has `link r7,-n` after the pushes, and `leave r7` before the pops.  Locals are at `r7` and below; outgoing stack arguments are the lowest words of the frame, so `sp` does not move between the two.  Live data is never below `sp`, where an interrupt writes.
- **Differences from the ROM:** IR does not tell a function pointer from a data pointer, so function pointers travel in `r0`, `r4`, `r1`, `r5`, and not in an accumulator; pass a code pointer as an integer where the other side wants an accumulator.  Small integers arrive with their upper bits undefined; a function that code outside the module may call masks them.
- **Other registers:** see [Bindings](#bindings).

## Generated code

- **Values:** a value of up to 16 bits lives in an accumulator half, a pointer in a pointer register, and a value of up to 32 bits in an accumulator; wider values live in frame words.  A graph-coloring allocator assigns registers over the whole function and prefers the registers that copies name; after the coloring, a value moves to the register that more of its copies name where the neighbors leave that register free.  A value that finds no free register takes one whose holders can each move to another free register, e.g., a 32-bit value an accumulator whose halves hold two 16-bit values that fit other accumulators' halves.  A value without a register gets a frame slot, apart from a constant, a frame slot's address, a pointer at a constant distance from a pointer that one instruction sets, a 16-bit value that holds, also through copies, a frame slot that one instruction writes, and a 16-bit load whose uses follow in its block with no store between that a pointer may reach.  Those are set again in front of each use, and the coloring leaves them without a register first; a volatile load runs once.  A function without a frame keeps values in `r7` too, until a value needs a frame slot; the allocation then starts again without `r7`.  A load of a frame slot from a register that still holds the value, in the same block, becomes a copy, and a store to a slot that nothing reads goes.
- **Operands:** a load with one user is read from memory by the user.  An address with constant offsets becomes a `*(rN+k)` operand, and an address with one index a `*(rN+rnN)` operand.  `*p = *p op x` works on the word in place, with `setbit`, `clearbit`, `inc`, and `dec` where they fit.  A step of 1 or -1 takes `inc rmw1` or `dec rmw1`, also on a word at an absolute address and on a 32-bit value: the form that names the word twice left a 32-bit word as it was on the chip.
- **Indexes:** an index that is a multiple, e.g., `p.add(4 * i)`, is scaled in an accumulator and goes to the index register.
- **Products:** a 32-bit product of two 16-bit operands is one `mpyss`, `mpysu`, `mpyus`, or `mpyuu`, and a factor `h << k` of a 16-bit `h` adds a shift; other 32-bit products take four instructions.  A 16-bit operand is an extension from 16 bits or less, e.g., `a as i16 as i32`, a constant, a right shift by 16 or more, a mask of 16 bits, or a clamp whose range LLVM states, e.g., `x.clamp(-0x8000, 0x7fff)`.  The multiply reads an extension from 16 bits, a mask of 16 bits, and a shift right by 16 from the half that holds the 16 bits, apart from a load that the extension or the mask reads from memory, which stays at the extension in case a store follows.  `ecfg` is 0, so a product is an integer, and a fractional product is written as `2 * a * b`.
- **High words:** a shift right by 16 or more of a 32-bit value moves the high half, `moveu` or `move` of `aNh`, and shifts the rest; the high word as a 16-bit value is the half itself, and 16 bits further right the half shifted.  A shift left of a 16-bit value extended to 32 bits shifts the half, as in `shifta a0,a1l,16`, and a shift by a 16-bit count extended to 32 bits takes the count's half.
- **Loops:** in a loop of one block that counts `i` up by 1, each word `base[i]` gets a pointer that steps with the loop, and the access is `*rN++` where the pointer has one use.  `repeat` serves the copies and fills above.
- **Block loops:** a loop of one block without calls, whose count decrements to 0 behind a test of the count for 0, or whose index counts up from 0 to a bound behind a test of the bound for 0, runs under `bkrep`: `while n != 0 { ...; n -= 1 }` loses the decrement, the compare, and the branches, and `for i in 0..n` the compare and the branches.  The scalar operations, e.g., `macr_sat`, and calls of the fixed sequences without a loop may stand in the block.  The count goes to an accumulator half two words before `bkrep`, and the block takes six words at least ([`docs/semantics.md`](https://github.com/jackrosenthal/opendeskphone/blob/main/dsp/vinetic/docs/semantics.md), "Loops"); nops fill a shorter block, a block that ends in a label or a branch, and a block whose first words read what its last words wrote.  A block of fewer than four instructions besides the count keeps its branch, since the padding would cost more: a clear of 58 words took 11 words a pass under `bkrep`.  The ROM's context save at 0xA710 stores the loop registers of every nesting level, so interrupts may arrive in the block.
- **Fields:** `(x >> k) & (2^n - 1)` of a 16-bit value, with `k + n` up to 16, is one `extractz` from the register that holds `x`, e.g., `extractz.48 a1l,a0l,0x408` for `(x >> 8) & 0xf`.  A word that only the field reads comes from memory through a pointer register, as in `extractz.48 a0h,*r4++,0x605`.  `a | (y << p) & (m << p)`, where `a` is 0 in the field, is `insert` of `y` into `a`, after a shift when the field comes from another place of `y`: `(a & 0xf0ff) | (b << 8) & 0xf00` is `and` and `insert.48 a0l,a0h,0x408`.
- **Funnel shifts:** a rotate or a funnel shift by a constant shifts each part once.
- **Compares:** a compare is emitted at the branch or the select that uses the compare.  A compare with zero uses the flags of a move, or of the `abs` of a 16-bit value that the compare tests, and a test of one bit is `testbit`.  A select of the larger or smaller of two 16-bit or 32-bit values is `max`, `min`, `maxu`, or `minu`, so that a clamp is two of them, and so are the saturating sums of unsigned integers: `x.saturating_sub(y)` is `max(x, y) - y`.  A compare that two or three branches or selects test is made again at each, in place of a value of 0 or 1 that each tests, and a test of one bit of a 32-bit value tests the bit in its half.
- **Clamps:** `x.clamp(-0x8000, 0x7fff) as i16` of an `i32` that needs at most 24 bits, e.g., a sum of a few `i16` values or a product of two shifted right, is `shiftl t,x,16` and `lim`, which saturates the 40-bit `t` to 32 bits and keeps the high word.  The compiler counts the bits through extensions, masks, sums, products, logic, shifts by a constant, and selects; another `x` takes `max` and `min`.
- **Modes:** an instruction whose result depends on `ecfg` runs in the mode that the instruction needs: a saturating sum, `abs_sat`, and `shift_sat` need bit 2 set, `macr_sat` bits 0 and 2, and the other products, sums, and shifts left need the bits clear ([`docs/semantics.md`](https://github.com/jackrosenthal/opendeskphone/blob/main/dsp/vinetic/docs/semantics.md), "Modes").  A `move ecfg,k` stands where the next instruction needs another mode, so that a run of saturating sums and the products between them take one switch.  Each block starts in a mode that every branch to the block and the block before it leave, chosen for the fewest switches weighted by loop depth; calls, fixed sequences, and returns run in `ecfg` 0.  Compares, `max`, and `min` run in any mode ([`docs/semantics.md`](https://github.com/jackrosenthal/opendeskphone/blob/main/dsp/vinetic/docs/semantics.md), "Modes").  A sum without signed overflow of values that fill their registers, and a half shifted left by 16 or less into an accumulator, run in any mode: a sum that LLVM marks, and a sum whose operands need fewer bits than the width by the count of "Clamps".  A product of 16-bit operands that a shift left by one doubles, `2 * a * b`, runs without the shift in a mode with bit 0, which the choice of modes takes where the switch costs no more than the shift.
- **Conditional moves:** a branch costs about four program words, taken or not ([`docs/semantics.md`](https://github.com/jackrosenthal/opendeskphone/blob/main/dsp/vinetic/docs/semantics.md), "Delay slots").  Another select, and the value of a compare, take no branch: the compare, `loadce1 static` with the negated condition, and the moves of the second value under `ifexe`: 48 bits wide, or 24 bits wide outside the odd half of a parallel pair, where a 24-bit instruction tests `ce2` in place of `ce1` ([`docs/semantics.md`](https://github.com/jackrosenthal/opendeskphone/blob/main/dsp/vinetic/docs/semantics.md), "Conditional execution").  Moves into a pointer register have no conditional form and take the branch.  `ccfg1`, `ctbl`, and `ce1` are scratch, as the flags are.
- **Full mode:** out of full mode, `loadce1` takes four instruction times to act ([`docs/semantics.md`](https://github.com/jackrosenthal/opendeskphone/blob/main/dsp/vinetic/docs/semantics.md), "Conditional execution").  A function with `ifexe` runs `loadce1 static` where `ccfg1` may be in full mode: on entry, when code outside the compiled code calls the function, its address escapes, or a caller may run in full mode; and behind a call of a function that may return in full mode: one with the binding `ccfg1_full`, a function pointer, or a compiled function without `ifexe` that calls one of these.  The layout keeps `ifexe` four words behind that `loadce1`, or behind a jump, a call, or a return.
- **Conditional blocks:** a block of up to four instructions that a conditional branch skips runs under `ifexe(ce1)` behind `loadce1 static` of the negated condition, in place of the branch, where every instruction has a conditional form: no pointer step, which a skipped instruction still makes, no move into a pointer register, and no call.  A skipped instruction writes no flags and no memory, so stores take part.  The block costs `loadce1` and an instruction time an instruction whether the condition holds or not, against about five instruction times for the branch.  For example, `if a > b { p[0] = b }` compiles to `cmpu`, `loadce1`, and the store with `ifexe(ce1)`.  An if-else whose two sides take six instructions at most loses both branches: one side runs on both paths where the other side overwrites what the side writes or the code behind does not read it, and the other side runs under `ifexe(ce1)`; or a side of stores alone runs under `ifexe(ce1)`, which leaves the flags for a second `loadce1` of the opposite condition and the other side.  Compiled code leaves `ce2` alone, which the ROM keeps across the call of hook 0x1DE at 0xB8FA.
- **Calls:** a call whose results the function returns unchanged is a jump.
- **Delay slots:** up to two instructions in front of a call move into its delay slots, which take no time (`call_slots` of the `ticks` suite).  The callee's first word follows the last slot, so the last slot takes a move of an immediate into a pointer or index register or a `changer`, which the next instruction sees, and the slot before it may also take a write to an accumulator or to memory, which the second word behind sees.  A call to a bound function or with stack arguments keeps `#0`.
- **Branch partners:** a 24-bit `goto` or `gotoc` takes in the odd half of its word an instruction of the code in front that nothing there waits for, other than the compare of the branch, in place of `nop`: the odd half runs whether the branch goes or not ([`docs/semantics.md`](https://github.com/jackrosenthal/opendeskphone/blob/main/dsp/vinetic/docs/semantics.md), "Pairs").  The partner is a form that works in the odd half and writes no memory, and a load of a pointer register comes from memory.
- **Conditional calls:** a call that a branch skips, with nothing but argument moves in front, is `callc` on the opposite condition, one transfer in place of two.  The argument moves go in front of the compare and run on both paths, so they may write only registers that the call changes.
- **Blocks:** a block follows the block that jumps to the block where the order allows, and a loop closes with its conditional branch.  A block that only a conditional branch reaches, and that jumps on to the block behind the branch, moves behind the branch, which then skips the block on the opposite condition: a conditional branch takes about the same time taken or not, so the block runs without its jump.  A load of a pointer register right behind a conditional branch, which the next instructions wait for, goes in front of the branch where the register is dead at the branch's target, since the branch gives the load its distance.
- **Layout:** a program word holds a 48-bit instruction or two 24-bit ones.  A parallel pair, `x || y`, takes one instruction time and a sequential pair two ([`docs/semantics.md`](https://github.com/jackrosenthal/opendeskphone/blob/main/dsp/vinetic/docs/semantics.md), "Pairs"), so two 24-bit instructions that do not depend on one another run as a parallel pair, under the rules of "Chip behavior" below.  Two others share a word as a sequential pair where neither has a parallel partner, which saves the word at no cost in time, and a 24-bit instruction alone takes `|| nop`.  A branch is 24 bits when the target is in reach.  Nops go where [`docs/semantics.md`](https://github.com/jackrosenthal/opendeskphone/blob/main/dsp/vinetic/docs/semantics.md) asks for distance, with the fewest instruction times and then the fewest words: one word between a store and a load that may read the stored word, and two instruction times between a pointer register's load and its use.  A `nop` in the odd half of a sequential pair adds an instruction time without a word.  Between labels, calls, and branches, instructions that do not depend on one another change places to fill nop words and to make parallel pairs; an instruction that names an `ecfg` mode stays between the switches of `ecfg` around it, and the others cross them.  The instruction that sets the flags of a conditional branch or `loadce1` stays the last that writes flags, also across a switch of modes.  Pointers that follow one another take turns among `r0`, `r4`, `r1`, and `r5`, so that the next pointer loads while one waits; two accesses with the same base and index share the pointer.
- **Traps:** `unreachable`, `llvm.trap`, and calls to cold functions that do not return, which is what a Rust panic is, jump to the endless loop `__trap`.

## Chip behavior

[`docs/semantics.md`](https://github.com/jackrosenthal/opendeskphone/blob/main/dsp/vinetic/docs/semantics.md) describes the chip behavior that the compiler avoids, in the entries marked (compiler): branches in the even half of a sequential pair, `callabs`, 48-bit multiplies with `a4` and `a5`, `repeat` beside sequential pairs, the 24-bit `changer` with two registers, immediates of logic operations, the zero flag of 16-bit results, and the distance that a transfer gives.

- **Pairs:** in `x || y`, `y` reads no register that `x` writes, the halves write different accumulators and different memory words, and they take two memory words at most.  The halves share the pointer unit: at most one half loads a pointer or index register from memory or an accumulator, and two `changer` do not both move a pointer between the groups `r0`–`r3` and `r4`–`r7` the same way.  Beside a move between two memory words or a 32-bit access, the other half names no pointer or index register of the same number, and a 32-bit access goes beside an instruction without memory and without a pointer load, a move of an immediate into a pointer or index register, or, for a 32-bit load, a `changer`.  `y` may write a pointer or index register that `x` reads, since `x` reads the registers as the pair finds them.  The odd half writes the second set of flags, which compiled code does not test, so `y` writes flags only where a later instruction of the same stretch writes them again.  The odd half takes the forms that work there: sums, logic, steps, products, `max` and `min`, `lim`, moves between accumulators and memory, moves into pointer and index registers, `setbit`, `clearbit`, and `changer`.  Shifts, moves of an immediate or of a pointer register into an accumulator, and the 24-bit `move aNl,k` do not work there.
- **Padding:** a pointer or index register's load needs two instruction times before its use: one word with two `nop`, a `nop` beside the instruction in front, or two words of `nop || nop`.

## Unsupported

The compiler reports these and stops:

- Floating point and vector types.
- Integers wider than 128 bits; multiplication, division, and variable shifts wider than 64 bits; sign extension from more than 32 bits.
- `alloca` of a variable size, variable argument lists, `byval` arguments, results that do not fit the registers, and non-empty inline assembly.
- Loads and stores of whole aggregates.
- Unwinding (`invoke`, `landingpad`), `indirectbr`, and thread-local storage.
- Arithmetic on a function's address in a constant expression.
- A register that is not a constant for `__carmel_ext_read` and `__carmel_ext_write`, and a write to `(ext)0x10`.
- A cast to a pointer of an integer that may be a word address; see [Memory model](#memory-model).
- A function without the attribute `null_pointer_is_valid`.

Atomic operations compile as plain ones.

## Tests

```sh
cargo test -p carmel-cc
```
