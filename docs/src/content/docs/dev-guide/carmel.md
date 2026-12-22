---
title: "carmel"
---

carmel (`dsp/vinetic/crates/carmel`) is the assembler and disassembler for the Infineon Carmel DSP core in the VINETIC-2ATA, as a library and a command.

## Unsafe encodings

An unsafe encoding is an instruction form that the chip executes differently from what the text says, e.g., the 24-bit `move r1,r0`, which leaves `r1` unchanged.  [Encodings to avoid](carmel-semantics.md#encodings-to-avoid) lists the forms.  The assembler refuses them unless a comment allows the line, e.g., `move r1,r0 || nop // unsafe(pointer-move): deliberate`, and `dis` writes that comment on each line that breaks a rule, so that the disassembly of a stock image assembles unchanged.

## Code pointers

A code pointer is a number that holds the program address of downloaded code.  `dis` writes every code pointer as a label, so that the source still assembles to working code after an edit moves the code.  `dis` finds pointers by a pattern of two instructions, which can be wrong; the symbol file's `pointer`, `value`, and `pointers` lines settle the exceptions.

`dis --pin-sizes` keeps each instruction that names a label at the size of the image.  Without the option, the assembler picks the shortest form that reaches the label, and a changed size moves the code behind the instruction.  With pinned sizes, the assembler reports a label that the form no longer reaches.

A label of the form `L_1234` or `F_1234` without a definition has the value 0x1234, so source that drops a labeled instruction still assembles, with a stale address and no error.
