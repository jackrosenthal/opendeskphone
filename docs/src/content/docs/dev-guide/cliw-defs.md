---
title: "CLIW and BBD tables"
---

Two blocks of data that the firmware and the host supply: the download's
CLIW table, and the BBD coefficient file of the analog line module.

## CLIW table

The CLIW table is the run of [CLIW definitions](cliw.md) that the
download writes into the CLIW memory.  The mask ROM's DSP kernels use the
definitions by index.  For example, the ROM's G.726, G.729, G.723.1, and
iLBC routines run their inner loops as a reference line under `repeat`.
The mask ROM holds no copies of the definitions
([Memory](cliw.md#memory)), so the download must supply every index that
the ROM runs.

### Users

Every index from 0x00 to 0x88 has a ROM reference line: 325 lines in 64
ROM routines.  The comments of `firmware/cliw.txt` name the ROM reference
lines of each index.

The VAD shares 0x3C, 0x3D, 0x40 to 0x42, and 0x45 with the G.729
encoder: ROM 0xEB1C and 0x17334 window a 240-sample frame and sum its
lagged products (autocorrelation), and ROM 0xEC54 and 0x173AE run a
Levinson recursion with `divsh` steps.  A change to one of these
definitions changes both.

The CLIW loops of carmel-cc (`compiler/dsp`) use their definitions at
free indices
([carmel-cc](carmel-cc.md#multiply-accumulate-loops)).

### Runnable lines

A ROM reference line *can run* when a walk reaches the line from the
vectors (reset 0xA11A, the periodic interrupt 0xA174, and the trap
0xF3DA), from the download's code and code pointers, and from the code
pointers that reachable ROM code loads as immediates.  The walk follows
calls, branches, loops, delay slots, and calls through the download's
tables, and over-approximates.  With the firmware's image, 316 of the
325 ROM lines can run, at the indices that `[cliw]` of
`firmware/ports.toml` lists.  Every line of those indices can run.

The nine lines to 0x81–0x85, in the LEC routines 0x1DEE0, 0x1E1B2, and
0x1E258, cannot.  The ROM's LEC routines run only under the ROM's LEC
stage (0xC22C, which continues as 0xC252 and calls 0x1E7AE, the caller of
0x1DEE0).  Only the ROM's near-end LEC handlers 0xC18C (PCM) and 0xC1DE
(ALM) load that stage, under `ifexe(ce2)` with `ce2` from bit 15, the
enable bit, of the command's data word.  The EOP table sends
`ECMD_PCM_NEARLEC` and `ECMD_ALM_NEARLEC` to the download, and the ROM's
channel commands (0xB0D0 in `pcm_cmd_ch`, 0xB41C in `alm_cmd_ch`) call
the handlers with the stored word ANDed with 0x7FFF, so with the enable
bit clear.  No other code or data word holds 0xC22C, 0xC252, or the
routines' addresses.  The indices 0x81–0x85 are therefore free, as are
0x89–0xFF.

### Clean table

`firmware/cliw.txt` holds the definitions of the runnable indices,
written from the mask ROM's reference sites (registers, pointer modes,
and loop structure), the CLIW format, and the public codec
specifications (G.729, G.723.1, G.726, and RFC 3951).  A definition must
give the same behavior at each of the index's ROM call sites, not the
same bits.

## BBD coefficient file

A BBD (block based download) file holds the country settings of the
analog line module: the coefficients of the line module's DSP, the SLIC
type, the ring configuration, and the hook timing.  The EDSP firmware
either passes a block's words to the line module unchanged or stores the
words for the line DC control.  For example, the CRAM coefficients pass
through, and the ring frequency becomes the DC control's phase step.

`bbd/` holds 15 files, one per country, with one layout and no AC block
(tag 0x1101).

### CRAM

The COP handler, ROM 0xAAA0 (`rom_cop_dispatch`), writes the words through
the indirect register port: `(ext)0x18` takes the address, 0x1000 + 0x1000
× channel + offset with the channel from bit 0 of CMD1 and the offset from
the high byte of CMD2, and `(io)0x810001` takes the words in turn (ROM
0xAB3A; 0xAB2A reads them back).  The EDSP code never reads the
coefficients: the line module's DSP does, for AC impedance matching,
transmit and receive gains, the trans-hybrid filter, and the frequency
response filters (VINETIC-CPE System Description, "Programmability" and
"Impedance Matching and Hybrid").

At boot, ROM 0xF004 writes the analog register script of the data ROM to
each line through the same indirect registers, including a default set
for registers 8 to 0x6D, which the BBD download then overwrites.

The reference driver ignores the CRAM block's last word, a check word.

### Ring and hook words

The ROM's SOP handlers store the words per line in `DcConfig` of
`firmware/src/alm.rs`, scaling the timing words to ticks of the DC
control, which runs once per sample, 8,000 times per second.

| Word | `DcConfig` field | Stored as |
|---|---|---|
| `RING_F` | `ring_f` | `RING_F` |
| `RING_A` | `w8[0]` | `RING_A` |
| `RING_HL` | `w8[1]` | `RING_HL` |
| `RING_DCO` | `w8[2]` | `RING_DCO` |
| `TRIP_DUP` | `ring_settle` | `TRIP_DUP` × 16 |
| Trip type | `wc[0]` | 0 standard ring trip, 1 fast ring trip |
| `HOOK_DUP` | `act_delay` | `HOOK_DUP` × 8 + 8 |
| `HOOK_SET` | `onhook_delay` | `HOOK_SET` × 256 |
| `OVT_DUP` | `bit0_dup` | `OVT_DUP` × 8 |

The files give 12 ms hook debounce, 64 ms settling, 8 ms
over-temperature debounce, and 10 ms ring trip debounce, the driver's
documented defaults in `drv_vinetic_hostapi.h`.
