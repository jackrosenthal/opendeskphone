---
title: "carmel-cc"
---

carmel-cc (`dsp/vinetic/compiler`) compiles LLVM IR to assembly for the Infineon Carmel core in the VINETIC-2ATA, in the syntax that [carmel](carmel.md) assembles.  The IR comes from `rustc` or `clang` for the `msp430` target, whose data layout has the 16-bit pointers that Carmel needs.  Paths on this page are in `dsp/vinetic`.

## Use

`fwbuild` builds the firmware's bitcode and compiles the bitcode with carmel-cc.  The build uses the stable `rustc` with `RUSTC_BOOTSTRAP=1` for `-Z build-std`, since a nightly may carry a newer LLVM than the system's.  A crate needs `panic = "abort"`, `opt-level = "s"` or `"z"`, and `codegen-units = 1` in its profile, as in `firmware/Cargo.toml`.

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
| `ccfg1_full` | `true` for a declared function that may return with `ccfg1` in full mode, e.g., the ROM routines of [Conditional execution](carmel-semantics.md#conditional-execution).  Behind such a call, a function with `ifexe` runs `loadce1 static` first |

- **Registers:** `a0`–`a5` take up to 32 bits; `a0l`–`a5h`, `r0`–`r7`, and `rn0`–`rn7` take up to 16 bits.  An integer in `rN` or `rnN` is the plain number, and a pointer the word address.  A value of up to 16 bits in a whole accumulator is zero-extended by a caller, and read from the low word by the function.
- **Declared function:** a call moves the arguments into the registers, the index registers last, and reads the results from the registers.  The caller keeps no value in a register that the call changes, and saves a `clobbers` register that the caller must preserve.
- **Defined function:** the function reads the arguments from the registers on entry and leaves the results in the registers.  The function restores the convention's preserved registers and the `preserves` registers when the function changes them, except the `clobbers` and `ret` registers.
- **Struct results:** `rustc` returns a struct of more than two scalars through a pointer in the first argument.  With `ret`, the words of that struct are the listed registers in order, a whole accumulator for two words, and `args` lists the other arguments.
- **Flags:** `eq`, `neq`, `lt`, `ge`, `le`, `gt`, `ltu`, `geu`, `leu`, or `gtu` in `ret` gives 1 when the condition holds on return and 0 otherwise.  One condition per function, and for declared functions only.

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

| Function | Effect |
|---|---|
| `__carmel_irq_save` | Returns `pstatus` and masks interrupts |
| `__carmel_irq_restore` | Enables interrupts when bit 4 of `saved` is 0 |
| `__carmel_irq_disable` | Masks interrupts |
| `__carmel_irq_enable` | Enables interrupts; a pending interrupt is taken at once |

- **Nesting:** a save inside a masked section returns bit 4 set, so the matching restore leaves the mask.  The saved word is an ordinary value: the word lives in a register or a frame word, also across calls.
- **Order:** the instructions stay where the source has them among the loads, stores, and calls of the function.  The function's prologue runs before the first of them, and the epilogue after the last.
- **No move to `pstatus`:** a write to `pstatus` arrives three program words late and writes the loop bits; `eni` and `disi` work at once ([Carmel instruction semantics](carmel-semantics.md#interrupts), "Interrupts").
- **Interrupted code:** compiled code keeps no live data below `sp`, and an interrupt between any two instructions of compiled code leaves the results right, provided that the handler restores what the handler changes.

## Data pages

`(ext)0x10` selects the *data page*, a second set of words at the data addresses of the firmware's frame store, 0x7380 to 0x7FFF, and some way below; the firmware's other data, below 0x7000, are the same words in every page.  The firmware keeps the jitter buffer's frames in page 2.  A write to the register selects the page three instructions later, for every access to such an address, whatever the pointer register ([Carmel instruction semantics](carmel-semantics.md#data-pages), "Data pages").  Two declared functions copy words between a page and page 0:

```rust
unsafe extern "C" {
    fn __carmel_page_read(page: u16, dst: *mut u16, src: *const u16, words: u16);
    fn __carmel_page_write(page: u16, dst: *mut u16, src: *const u16, words: u16);
}
```

`__carmel_page_read` reads `src` in the page and writes `dst` in page 0; `__carmel_page_write` is the other way round.  No other access of the function sees the page.  The side in page 0 must be below 0x7000.  For example, a read of the 40 words at 0x73A8 in page 2, slot 1 of the firmware's frame store:

```rust
__carmel_page_read(2, frame.as_mut_ptr(), mem::at(0x73a8), 40);
```

The compiler stops at `__carmel_ext_write(0x10, …)`: a load or store behind such a write would need the distance, and the code between the two writes would see the page.

## Multiply-accumulate loops

A *loop* is a declared function whose call `carmel-cc` replaces with a fixed sequence over fixed registers: the CLIW references of the line echo canceller and pairs of memory products, one tap per program word or faster ([CLIW definitions](cliw.md)).  `compiler/dsp/` (crate `carmel-dsp`, library `dsp`) declares the loops for the chip and models them for the host.  The loops that reference CLIW definitions take the definitions by name from `firmware/cliw.txt`.

An instruction that steps a ring pointer twice reads the word behind the ring's last word for the second sample, so `dot2_ring`, `far_copy`, and `far_clear` need a copy of the ring's first word behind the ring ([Carmel instruction semantics](carmel-semantics.md#modulo-addressing), "Modulo addressing").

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
- **`ce2`:** compiled code leaves `ce2` alone, which the ROM keeps across the call of hook 0x1DE at 0xB8FA.
- **Other registers:** see [Bindings](#bindings).

## Generated code

The compiler turns these source patterns into single instructions or cheap sequences:

- **Products:** a 32-bit product of two 16-bit operands is one `mpy*`, where each operand is an extension from 16 bits or less, e.g., `a as i16 as i32`, a constant, a right shift by 16 or more, a mask of 16 bits, or a clamp whose range LLVM states; other 32-bit products take four instructions.  A product is an integer, so write a fractional product as `2 * a * b`.
- **Block loops:** a loop of one block without calls runs under `bkrep` when the loop counts down to 0 or up from 0 to a bound behind a test for 0, e.g., `while n != 0 { ...; n -= 1 }` and `for i in 0..n`.  A block of fewer than four instructions besides the count keeps the branch, since `bkrep` pads a block to six words.
- **Fields:** `(x >> k) & (2^n - 1)` of a 16-bit value, with `k + n` up to 16, is one `extractz`, and `a | (y << p) & (m << p)`, where `a` is 0 in the field, is one `insert`.
- **Clamps:** `x.clamp(-0x8000, 0x7fff) as i16` of an `i32` that needs at most 24 bits, e.g., a sum of a few `i16` values, is a shift and `lim`; another clamp is `max` and `min`.
- **Saturating sums:** `saturating_add` and `saturating_sub` of `i16` and `i32` are one `add` or `sub` in a saturating mode, and `x.saturating_sub(y)` of unsigned integers is `max(x, y) - y`.
- **Short conditional blocks:** a block of up to four instructions that a branch skips runs under `ifexe` in place of the branch, unless the block steps a pointer, moves into a pointer register, or calls.

`unreachable`, `llvm.trap`, and a Rust panic jump to `__trap`, an endless loop.  Atomic operations compile as plain ones.
