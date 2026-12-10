# firmware

The Rust firmware of the VINETIC-2ATA EDSP, and the tables of the
download.

| Path | Content |
|---|---|
| `src/` | One module per subsystem, plus `mem` (chip access), `data` (firmware data), `cmd` (host commands), and `rom` (ROM routines) |
| `bindings.toml` | Registers of ROM routines and callbacks that differ from the compiler's convention |
| `ports.toml` | The ROM interface: the vector table, the tables at the data addresses that the mask ROM reads, and the CLIW indices that the ROM runs |
| `cliw.txt` | The CLIW definitions that the mask ROM runs |
| `layout.toml` | The data memory: the blocks of the ROM modules and the firmware, and the tables that only the firmware reads |
| `../crates/fwbuild` | `fwbuild` builds the images |

## Prerequisites

The prerequisites of [carmel-cc](../compiler/README.md).

## Build

```
cargo test                      # in firmware/: the handlers on a host
cargo run --release             # in the workspace: the images
cargo run --release -p fwbuild -- --out OUT
```

`OUT` (default `../target/firmware`) gets `pram.bin` and `dram.bin` for
the download, `firmware.s` with the code, and `firmware.map` with the
address of each function and global.  `fwbuild` starts from empty images
and writes only what this directory and `crates/tables` give:

- **Code:** carmel-cc compiles every exported function of the crate
  (`#[unsafe(no_mangle)]`) from 0xCA, behind the vector table.  The code
  must end below 0x8000, where downloaded code stops running.
- **Vectors:** a vector of `ports.toml` jumps to the vector's ROM
  routine, and the others return.  The mask ROM enters the download
  through the vectors and the tables only.
- **ROM tables:** the code pointer tables of `ports.toml`, the EOP table
  bases and entry counts from the places and lengths of those tables, and
  the data pointer tables from the blocks of `layout.toml`.
- **Firmware tables:** the code pointer and memory tables of
  `layout.toml`, and the formula and public tables of `crates/tables`
  ([docs/tables.md](../docs/tables.md), "Generator").
- **Memory check:** the list at 0x2C4 of the ranges that the ROM's idle
  loop sums: the code, the CLIW table, and the data tables.
- **Image format:** the CRCs, and two zero words in front of the PRAM
  CRC, which the driver calls dummy words and the boot loader writes
  behind the last record.

A target of a table is a Rust function, a ROM routine of
`symbols/rom.sym`, or the address of a ROM routine.  The image
leaves out data 0x5800–0x7FFF, which the chip serves from its data ROM.
`bindings.toml` names the registers of a ROM routine or of a Rust
callback where they differ from the compiler's convention
([carmel-cc](../compiler/README.md), "Bindings"); code pointers are
integers, e.g., a stage function returns `u32`.

The CLIW table at program 0xE80000 holds the definitions that the codecs
of the mask ROM run, by index ([docs/cliw-defs.md](../docs/cliw-defs.md)).
`fwbuild` writes the definitions of `cliw.txt`, the definitions that the
compiled loops reference, at the indices that carmel-cc takes from the
free ones, and `nop` between them, so that the image's trailer lands
behind the last definition.  `[cliw]` of `ports.toml` lists the indices
that the ROM runs, and the build fails while `cliw.txt` lacks one of
them.  For example, the report ends with:

    Code: 276 functions of 28828 addresses, and the runtime, at 0x00ca..0x7166; free below 0x8000: 3738 addresses.
    Data: 886 words in 49 tables; the memory check covers 0x0078..0x02d2, 0x42c6..0x42d6, 0x4315..0x43bd, 0xb4a2..0xb526.
    CLIW table, program 0xe80000..0xe80224: 132 definitions from cliw.txt, 5 of the compiler (0x81-0x85), 0 nop.

The report also prints the frame and the deepest stack path of each
exported function (see "Stacks").

## Stacks

A stack overflow corrupts the data below the stack without a sign.  The
kernel has four kinds of stack:

| Stack | Words | Size | Runs |
|---|---|---|---|
| `interrupt` | 0x033E–0x04CB | 398 | The periodic interrupt: command handlers, the tick tasks with the packet path of the jitter buffer, the stages, and the line DC control |
| `idle` | 0x05D8–0x0632 | 91 | The ROM's idle loop; an interrupt puts 86 words here |
| `dec0`–`dec3` | 0x465F–0x46C0, and every 0x230 | 98 | The decoder task of a coder channel, with the play-out of the jitter buffer |
| `enc0`–`enc3` | 0x4789–0x47C6, and every 0x230 | 62 | The encoder task |
| `fax-mod0`–`fax-mod3`, `fax-demod0`–`fax-demod3` | 0x4597–0x465E and 0x46C1–0x4788, and every 0x230 | 200 | The fax tasks; these lie below `dec` and `enc` of the same channel |
| `dec0-bound`–`dec3-bound`, `enc0-bound`–`enc3-bound` | 0x4597–0x46C0 and 0x46C1–0x47C6, and every 0x230 | 298, 262 | A coder task and the fax stack below: the bound of the coder task, as no fax pump uses the block while the coder runs |

`fwbuild` prints, for each exported function, the *frame* (pushes and
`link`) and the deepest *path* (frames and return addresses of the
calls, as far as the source names the targets).  `+` marks a path that
goes on in the ROM or through a code pointer, which the count leaves
out.  The free words of a task stack must stay well above the 86 words
of an interrupt.

A coder task runs on into the fax stack below its own, `fax-demodN`
below `encN` and `fax-modN` below `decN`, and the firmware refuses a fax
data pump on the block of a running coder and a coder on the block of a
running pump.  The bound of a coder task is
thus `encN-bound`, 262 words, or `decN-bound`, 298; below `dec1-bound`
to `dec3-bound` lies the encoder stack of the channel before.  The worst
case of a task is its own words, its deepest frame function, and an
interrupt there.  Measured on the chip, in words:

| Coder | Encoder frame | Encoder worst | Decoder frame | Decoder worst |
|---|---|---|---|---|
| G.711 | 43 | 131 | 40 | 129 |
| G.726 | 34 | 122 | 40 | 129 |
| G.729 | 54 | 142 | 46 | 135 |
| G.723.1 | 48 | 136 | 57 | 146 |
| iLBC | 155 | 243 | 182 | 271 |

## Interrupt budget

The *budget* is the time of a sample interrupt period that the firmware
leaves to the ROM's idle loop.  The idle loop (ROM 0xA8A8) runs 20
products in 25 program words a pass, one word per instruction time, and
a sample period holds about 19,600 instruction times.  Counting the
idle loop's products between interrupts gives the idle time of one
sample.  Measured on the chip, as the mean products of 511 consecutive
samples and the share of the sample period left:

| Load | Products | Share |
|---|---|---|
| Every module disabled | 12,944 | 83% |
| Four coder channels encode and decode G.726 at 32 kbit/s in packets of 20 ms, with AGC, the event units, and the three tone detectors | 7,231 | 46% |
| That, and the near-end echo cancellers of two PCM channels | 5,047 | 32% |
| That, with the window echo cancellers at the longest window, 32 ms, with the window search on | 4,130 | 26% |
| That, with iLBC in place of G.726 | 3,625 | 23% |

Single samples range from no idle time to about 64% of the period under
every load.  `sys_error_flags` bit 11 marks a coder task that overran.
