# CLIW and BBD tables

Two parts of the data that the firmware and its host need: the CLIW
table of the download, and the BBD coefficient file that the analog line
module needs.  Each block gets its address range and length, its element
format, and the routines that read it.

## CLIW table

A CLIW definition is a 96-bit word of six sub-instructions that a CLIW
reference line runs in one cycle ([cliw.md](cliw.md) has the format and
the decoder).  The table is the run of definitions that the download
writes into the CLIW memory; the mask ROM's DSP kernels use the
definitions by index.  For example, the ROM's G.726, G.729, G.723.1, and
iLBC routines run their inner loops as a reference line under `repeat`.
The chip runs the download's definitions, and the mask ROM holds no
copies that stand in for them, so the download must supply the table.

### Block

| Item | Value |
|---|---|
| Address | Program memory 0xE80000 and up, four program addresses per definition.  The CLIW memory has 256 entries of RAM, and a definition written at any index takes effect |
| Element | 96 bits as two 48-bit program words: base + 4N holds bits 47..0 (MAC2, ALU2, MOV2) and base + 4N + 2 bits 95..48 (MAC1, ALU1, MOV1).  A 48-bit program word is three 16-bit big-endian words w0 w1 w2 of the image: the even address takes w1[7:0]:w0 and the odd address w2:w1[15:8] |
| Readers | The CLIW unit, through reference lines (`cliwexe`): 325 lines in the ROM, and the lines of the compiler's loops |

### Users

Every index from 0x00 to 0x88 has a ROM reference line.  The 325 lines
lie in 64 ROM routines, taken as the code from one call target to the
next, and the call graph from the codec entry points assigns each
routine to a module.  The CLIW loops of carmel-cc (`compiler/dsp`) use
definitions of their own, which the compiler places at free indices
([carmel-cc](../../../docs/src/content/docs/dev-guide/carmel-cc.md#multiply-accumulate-loops)).

| Module | Entry points | Routines | Definitions | ROM lines |
|---|---|---|---|---|
| G.729 encoder | 0x13CBC, 0x13D2E | 24 | 67 | 165 |
| G.729 decoder | from table 0x433D, entry 9 (ROM 0x114BA) | 5 | 12 | 20 |
| G.723.1 encoder | 0x182E0, 0x18890 | 18 | 41 | 77 |
| G.723.1 decoder | entry 14 (ROM 0x11564) | 5 | 9 | 10 |
| iLBC encoder | 0x1CBB4, 0x1CC9E | 5 | 6 | 20 |
| iLBC decoder | entry 13 (ROM 0x115FE) | 4 | 5 | 24 |
| G.726 | 0xD938, 0xDA5C | 2 | 8 | 9 |
| VAD | 0xE7E6 | 2 | 7 | 16 |
| LEC | 0x1DEE0 | 3 | 5 | 9 |
| MFTD | 0x1EDD2 | 2 | 2 | 6 |

A routine reached from both directions of a codec counts in both rows.
The VAD shares 0x3C, 0x3D, 0x40 to 0x42, and 0x45 with the G.729
encoder: ROM 0xEB1C and 0x17334 window a 240-sample frame and sum its
lagged products (autocorrelation), and ROM 0xEC54 and 0x173AE run a
Levinson recursion with `divsh` steps.

### Runnable lines

A ROM reference line *can run* when a walk reaches the line from the
vectors (reset 0xA11A, the periodic interrupt 0xA174, and the trap
0xF3DA), from the download's code and code pointers, and from the code
pointers that reachable ROM code loads as immediates.  The walk follows
calls, branches, loops, delay slots, and calls through the download's
tables, and over-approximates.  With the firmware's image, 316 of the
325 ROM lines can run, at 132 indices: 0x00–0x80 and 0x86–0x88, the
`[cliw]` list of `firmware/ports.toml`.  Every line of those indices can
run.

The nine lines to 0x81–0x85 cannot.  The ROM's LEC routines run only
under the ROM's LEC stage (0xC22C, which continues as 0xC252 and calls
0x1E7AE, the caller of 0x1DEE0).  Only the ROM's near-end LEC handlers
0xC18C (PCM) and 0xC1DE (ALM) load that stage, under `ifexe(ce2)` with
`ce2` from bit 15, the enable bit, of the command's data word.  The EOP
table sends `ECMD_PCM_NEARLEC` and `ECMD_ALM_NEARLEC` to the download,
and the ROM's channel commands (0xB0D0 in `pcm_cmd_ch`, 0xB41C in
`alm_cmd_ch`) call the handlers with the stored word ANDed with 0x7FFF,
so with the enable bit clear.  No other code or data word holds 0xC22C,
0xC252, or the routines' addresses.  The indices 0x81–0x85 are therefore
free, as are 0x89–0xFF, and the compiler's loop definitions take
0x81–0x85.

### Definitions

The ROM reference lines of each index, by ROM routine and module.

| Def | ROM lines | Routines |
|---|---|---|
| 0x00 | 1 | 0xDAEA G.726 |
| 0x01 | 1 | 0xDAEA G.726 |
| 0x02 | 1 | 0xDAEA G.726 |
| 0x03 | 1 | 0xDAEA G.726 |
| 0x04 | 1 | 0xDAEA G.726 |
| 0x05 | 1 | 0xDAEA G.726 |
| 0x06 | 1 | 0xDAEA G.726 |
| 0x07 | 2 | 0xDC3C G.726 ×2 |
| 0x08 | 9 | 0x13628 G.729 enc ×9 |
| 0x09 | 9 | 0x13628 G.729 enc ×9 |
| 0x0A | 2 | 0x13628 G.729 enc ×2 |
| 0x0B | 2 | 0x13628 G.729 enc ×2 |
| 0x0C | 2 | 0x13628 G.729 enc ×2 |
| 0x0D | 1 | 0x13628 G.729 enc |
| 0x0E | 2 | 0x13628 G.729 enc ×2 |
| 0x0F | 2 | 0x13628 G.729 enc ×2 |
| 0x10 | 2 | 0x13628 G.729 enc ×2 |
| 0x11 | 2 | 0x13628 G.729 enc ×2 |
| 0x12 | 2 | 0x13628 G.729 enc ×2 |
| 0x13 | 2 | 0x13628 G.729 enc ×2 |
| 0x14 | 2 | 0x13628 G.729 enc ×2 |
| 0x15 | 1 | 0x13628 G.729 enc |
| 0x16 | 1 | 0x13628 G.729 enc |
| 0x17 | 1 | 0x1468C G.729 enc |
| 0x18 | 1 | 0x146CC G.729 enc |
| 0x19 | 1 | 0x14EA2 G.729 enc |
| 0x1A | 2 | 0x14EA2 G.729 enc ×2 |
| 0x1B | 1 | 0x14F32 G.729 enc/dec |
| 0x1C | 3 | 0x15094 G.729 enc; 0x15B4C G.729 enc ×2 |
| 0x1D | 1 | 0x1519A G.729 enc |
| 0x1E | 1 | 0x1519A G.729 enc |
| 0x1F | 1 | 0x1519A G.729 enc |
| 0x20 | 1 | 0x1519A G.729 enc |
| 0x21 | 2 | 0x1519A G.729 enc ×2 |
| 0x22 | 1 | 0x1519A G.729 enc |
| 0x23 | 1 | 0x1519A G.729 enc |
| 0x24 | 1 | 0x15238 G.729 enc |
| 0x25 | 1 | 0x15238 G.729 enc |
| 0x26 | 4 | 0x152D8 G.729 dec ×2; 0x1530E G.729 enc ×2 |
| 0x27 | 4 | 0x152D8 G.729 dec ×2; 0x1530E G.729 enc ×2 |
| 0x28 | 4 | 0x152D8 G.729 dec ×2; 0x1530E G.729 enc ×2 |
| 0x29 | 2 | 0x1536E G.729 enc ×2 |
| 0x2A | 9 | 0x15750 G.729 enc ×9 |
| 0x2B | 2 | 0x15750 G.729 enc ×2 |
| 0x2C | 4 | 0x15750 G.729 enc ×4 |
| 0x2D | 4 | 0x15750 G.729 enc ×4 |
| 0x2E | 8 | 0x15750 G.729 enc ×8 |
| 0x2F | 4 | 0x15750 G.729 enc ×4 |
| 0x30 | 4 | 0x15750 G.729 enc ×4 |
| 0x31 | 4 | 0x15B4C G.729 enc ×4 |
| 0x32 | 1 | 0x15EA6 G.729 dec |
| 0x33 | 1 | 0x15EBE G.729 dec |
| 0x34 | 1 | 0x1672E G.729 enc |
| 0x35 | 1 | 0x16CC6 G.729 enc |
| 0x36 | 1 | 0x16CF2 G.729 enc |
| 0x37 | 1 | 0x16CF2 G.729 enc |
| 0x38 | 1 | 0x16CF2 G.729 enc |
| 0x39 | 12 | 0x16D9E G.729 enc ×12 |
| 0x3A | 2 | 0x16D9E G.729 enc ×2 |
| 0x3B | 2 | 0x16D9E G.729 enc ×2 |
| 0x3C | 7 | 0xEB1C VAD ×4; 0x17334 G.729 enc ×3 |
| 0x3D | 6 | 0xEB1C VAD ×3; 0x17334 G.729 enc ×3 |
| 0x3E | 2 | 0x17390 G.729 enc ×2 |
| 0x3F | 1 | 0x17390 G.729 enc |
| 0x40 | 6 | 0xEC54 VAD ×3; 0x173AE G.729 enc/dec ×3 |
| 0x41 | 2 | 0xEC54 VAD; 0x173AE G.729 enc/dec |
| 0x42 | 3 | 0xEC54 VAD; 0x173AE G.729 enc/dec ×2 |
| 0x43 | 1 | 0x173AE G.729 enc/dec |
| 0x44 | 1 | 0x173AE G.729 enc/dec |
| 0x45 | 6 | 0xEC54 VAD ×3; 0x173AE G.729 enc/dec ×3 |
| 0x46 | 2 | 0x174EC G.729 enc ×2 |
| 0x47 | 3 | 0x17CB8 G.729 enc ×3 |
| 0x48 | 1 | 0x17CB8 G.729 enc |
| 0x49 | 4 | 0x17CE0 G.729 enc ×2; 0x17D24 G.729 enc ×2 |
| 0x4A | 4 | 0x17CE0 G.729 enc ×2; 0x17D24 G.729 enc ×2 |
| 0x4B | 2 | 0x17CE0 G.729 enc; 0x17D24 G.729 enc |
| 0x4C | 1 | 0x17D80 G.729 enc |
| 0x4D | 1 | 0x17E4A G.723.1 enc/dec |
| 0x4E | 1 | 0x17E4A G.723.1 enc/dec |
| 0x4F | 1 | 0x17F68 G.723.1 enc |
| 0x50 | 4 | 0x18014 G.723.1 enc ×4 |
| 0x51 | 1 | 0x18014 G.723.1 enc |
| 0x52 | 1 | 0x18014 G.723.1 enc |
| 0x53 | 1 | 0x18014 G.723.1 enc |
| 0x54 | 1 | 0x18014 G.723.1 enc |
| 0x55 | 1 | 0x18014 G.723.1 enc |
| 0x56 | 1 | 0x18014 G.723.1 enc |
| 0x57 | 2 | 0x18856 G.723.1 enc; 0x19F2A G.723.1 enc |
| 0x58 | 4 | 0x18890 G.723.1 enc; 0x19364 G.723.1 dec; 0x19F2A G.723.1 enc; 0x1A4D6 G.723.1 dec |
| 0x59 | 1 | 0x18890 G.723.1 enc |
| 0x5A | 1 | 0x18D00 G.723.1 enc |
| 0x5B | 1 | 0x19364 G.723.1 dec |
| 0x5C | 1 | 0x19364 G.723.1 dec |
| 0x5D | 1 | 0x19430 G.723.1 dec |
| 0x5E | 1 | 0x19598 G.723.1 enc |
| 0x5F | 8 | 0x1972A G.723.1 enc ×8 |
| 0x60 | 1 | 0x19992 G.723.1 enc |
| 0x61 | 1 | 0x19992 G.723.1 enc |
| 0x62 | 2 | 0x19992 G.723.1 enc ×2 |
| 0x63 | 1 | 0x19B80 G.723.1 enc |
| 0x64 | 4 | 0x19B80 G.723.1 enc ×4 |
| 0x65 | 2 | 0x19B80 G.723.1 enc ×2 |
| 0x66 | 1 | 0x19B80 G.723.1 enc |
| 0x67 | 1 | 0x19B80 G.723.1 enc |
| 0x68 | 1 | 0x19B80 G.723.1 enc |
| 0x69 | 1 | 0x19B80 G.723.1 enc |
| 0x6A | 1 | 0x19B80 G.723.1 enc |
| 0x6B | 1 | 0x19B80 G.723.1 enc |
| 0x6C | 1 | 0x19B80 G.723.1 enc |
| 0x6D | 9 | 0x19DDC G.723.1 enc ×3; 0x19E48 G.723.1 enc ×3; 0x19ED0 G.723.1 enc ×3 |
| 0x6E | 6 | 0x19DDC G.723.1 enc ×2; 0x19E48 G.723.1 enc ×2; 0x19ED0 G.723.1 enc ×2 |
| 0x6F | 1 | 0x19F2A G.723.1 enc |
| 0x70 | 1 | 0x19FF8 G.723.1 enc |
| 0x71 | 3 | 0x1A1E4 G.723.1 enc ×3 |
| 0x72 | 3 | 0x1A1E4 G.723.1 enc ×3 |
| 0x73 | 3 | 0x1A1E4 G.723.1 enc ×3 |
| 0x74 | 1 | 0x1A1E4 G.723.1 enc |
| 0x75 | 1 | 0x1A304 G.723.1 enc/dec |
| 0x76 | 1 | 0x1A304 G.723.1 enc/dec |
| 0x77 | 1 | 0x1A304 G.723.1 enc/dec |
| 0x78 | 1 | 0x1A9C0 G.723.1 enc |
| 0x79 | 1 | 0x1ACEA iLBC enc |
| 0x7A | 1 | 0x1ADEE iLBC enc/dec |
| 0x7B | 7 | 0x1AE16 iLBC enc/dec ×7 |
| 0x7C | 6 | 0x1AE16 iLBC enc/dec ×6 |
| 0x7D | 6 | 0x1B1CC iLBC dec ×3; 0x1B234 iLBC dec ×3 |
| 0x7E | 4 | 0x1B1CC iLBC dec ×2; 0x1B234 iLBC dec ×2 |
| 0x7F | 4 | 0x1B298 iLBC enc ×4 |
| 0x80 | 1 | 0x1C68A iLBC enc |
| 0x81 | 2 | 0x1DEE0 LEC ×2 |
| 0x82 | 2 | 0x1E1B2 LEC ×2 |
| 0x83 | 2 | 0x1E1B2 LEC ×2 |
| 0x84 | 2 | 0x1E1B2 LEC ×2 |
| 0x85 | 1 | 0x1E258 LEC |
| 0x86 | 3 | 0x1ED40 MFTD; 0x1ED76 MFTD ×2 |
| 0x87 | 3 | 0x1ED40 MFTD; 0x1ED76 MFTD ×2 |
| 0x88 | 1 | 0xEC54 VAD |

### Clean table

`firmware/cliw.txt` holds the definitions of the runnable indices,
written from the mask ROM's reference sites (registers, pointer modes,
and loop structure), the CLIW format, and the public codec
specifications (G.729, G.723.1, G.726, and RFC 3951).  A definition must
give the same behavior at each of the index's ROM call sites, not the
same bits.  The five definitions that carmel-cc's loops reference are
in `cliw.txt` by name, from each reference line's interface and what one
execution computes, as the host models of `compiler/dsp` state it;
carmel-cc gives them free indices.  A loop whose definition `cliw.txt`
lacks does not compile.  `fwbuild` builds the table from `cliw.txt` and
the compiler's definitions
([VINETIC DSP firmware](../../../docs/src/content/docs/dev-guide/vinetic.md#firmware)).

## BBD coefficient file

A BBD (block based download) file holds the country settings of the
analog line module: the coefficients of the line module's DSP, the SLIC
type, the ring configuration, and the hook timing.  The host sends each
part as a command; the EDSP firmware either copies the words to the line
module unchanged or stores them for the line DC control.  For example, the
ring frequency of the file becomes word 7 of the line's DC configuration,
which the ring generator adds to its phase on every sample.

`bbd/` holds 15 files of 294 bytes, one per country, with one layout.
`Bbd::parse` of `opendeskphone-vinetic` parses them.  The offsets below are
bytes of the file.

### Layout

Every block is an 8-byte header (tag, version, payload length; big-endian
16, 16, and 32 bits) and the payload.  Words of a payload are 16 bits,
big-endian.

| Bytes | Block | Payload | Readers |
|---|---|---|---|
| 0x000–0x013 | Master (tag 0x000A, version 1) | 12 bytes: the magic `!bbd`, the family `2410` (VINETIC), and 4 bytes that no reader uses | Host only |
| 0x014–0x0F1 | CRAM (tag 0x1001, version 1) | 107 words: the start offset in the line module's coefficient RAM, 105 coefficients, and a check word | COP command (CMD1 type 2); see "CRAM" |
| 0x0F2–0x0FB | SLIC (tag 0x1002, version 1) | 1 word: the SLIC type, 0x0101 for SLIC-DC or 0x0201 for SLIC-E | `SLIC_SEL` of the DC control's basic configuration (SOP ECMD 1) |
| 0x0FC–0x10F | Ring configuration (tag 0x1003, version 4) | 6 words: `RING_F`, `RING_A`, `RING_HL`, the ring trip type, `TRIP_DUP`, and `RING_DCO` | SOP ECMD 2; see "Ring and hook words" |
| 0x110–0x11D | DC thresholds (tag 0x1004, version 2) | 3 words: `HOOK_DUP`, `HOOK_SET`, and `OVT_DUP` | SOP ECMD 1; see "Ring and hook words" |
| 0x11E–0x125 | End (tag 0x0000) | none | Host only |

The files have no AC block (tag 0x1101).  Across the 15 files, the SLIC
and DC threshold blocks are the same, the ring block takes 5 forms, and
the CRAM block 12.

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

The last payload word is a check word.  No reader checks the word: the
driver ignores the word, and the firmware never receives the word.

### Ring and hook words

The ROM's SOP handlers store the words per line in `dc_chan_config`
(0xB54C + 0x40 × line; `DcConfig` of `firmware/src/alm.rs`).  The DC
control runs once per sample, 8,000 times per second.

| Word | Stored as | Readers | Value |
|---|---|---|---|
| `RING_F` | word 7, the phase step of a 16-bit phase per sample | ROM 0xF41C, the ring generator (pointer 0x22C) | round(f × 65536 / 8000) for the ring frequency f in Hz |
| `RING_A` | word 8, the ring amplitude | DC control step functions (ROM 0x10600 on) | The ring amplitude |
| `RING_HL` | word 9, the ring trip threshold | ROM 0xF41C | The ring trip threshold |
| Trip type | bit 11 of the command's fourth data word, then word 0xC | ROM 0xF41C | 0 standard ring trip, 1 fast ring trip |
| `TRIP_DUP` | bits 15..12 of the command's fourth data word, then word 0xB as `TRIP_DUP` × 16 samples | `alm_dc_state3_step` (`ring_settle`) and the ROM step functions | Debounce time in units of 2 ms |
| `RING_DCO` | word 0xA, the DC offset added to the ring signal | ROM 0xF41C | 0 for no offset |
| `HOOK_DUP` | word 0 as `HOOK_DUP` × 8 + 8 samples | `alm_dc_poll_channels` and the ROM step functions | Hook debounce time in ms, less 1 |
| `HOOK_SET` | word 2 as `HOOK_SET` × 256 samples | `alm_dc_poll_channels` and the ROM step functions | On-hook settling time in units of 32 ms |
| `OVT_DUP` | word 3 as `OVT_DUP` × 8 samples | `alm_dc_poll_channels` and the ROM step functions | Over-temperature debounce time in ms |

The files give 12 ms hook debounce, 64 ms settling, 8 ms
over-temperature debounce, and 10 ms ring trip debounce, the driver's
documented defaults in `drv_vinetic_hostapi.h`.
