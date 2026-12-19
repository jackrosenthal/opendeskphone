---
title: "Download tables"
---

The data words of the DRAM download image: where each table lies, how
the mask ROM and the firmware read the table, and where the values come
from.  The CLIW table and the BBD coefficient file are in
[CLIW and BBD tables](cliw-defs.md).

## Terms

- **Block:** the words of one table.  The bounds come from the addresses
  that ROM or firmware code forms, e.g., a codec's table base plus an
  immediate offset, and, for a table of a public standard, from the
  length of that table.
- **Source class:** where the values come from.
  - **Public:** a public document.  The row names the document, the
    table, and the mapping.
  - **Formula:** computable; the row gives the formula and the rounding.
  - **Layout:** addresses, lengths, and pointers of the firmware's
    memory layout, which `fwbuild` takes from the link map and
    `firmware/layout.toml`.
  - **No reader:** no ROM or firmware code reads the block, so the image
    leaves the block out.
- **Formats:** `s16` is a signed 16-bit word, `u16` unsigned.  A 32-bit
  value takes two words, low word first, as the firmware's `*(long*)`
  accesses read them.
- **Readers:** ROM addresses are instructions or routines of the mask
  ROM; names are firmware functions or the ROM routines of
  `symbols/rom.sym`.

## Image

The DRAM image is a list of records, each `<u32 count><u32 address>` and
then `count` big-endian words; records hold 126 words at most.  A record
shorter than 126 words, or an address gap, ends a segment.  The last word
of the image is a CRC-16/CCITT (polynomial 0x1021, initial value 0, high
byte of each word first) over every word except that trailer, the last
two words of the last record below 0x4000, and the two words before the
trailer (`dram_crc` in `crates/carmel/src/blob.rs`).

| Segment | Words | Content |
|---|---|---|
| 0x0078–0x02D1 | 602 | Code and data pointer tables |
| 0x42C6–0x42D5 | 16 | Packet-time tables |
| 0x4315–0x43BC | 168 | Coder pointer tables, frame lengths |
| 0xB4A2–0xB525 | 132 | Memory layout tables |
| 0xB529 | 1 | CRC trailer |

## Pointer tables (0x0078–0x02D1)

All Layout; `firmware/ports.toml` names each entry.  A code pointer is
two words, low word first, holding a program address; the targets are
ROM entry points or firmware functions.

| Range | Words | Content | Readers |
|---|---|---|---|
| 0x0078–0x0097 | 32 | CMD1 table: 16 code pointers by command type | ROM mailbox |
| 0x0098–0x0199 | 258 | EOP tables of PCM, ALM, SIG, COD, CTL, RES, and TST: code pointers by ECMD | ROM 0xAB7E |
| 0x019A–0x01A1 | 8 | EOP table base by MOD | ROM 0xAB7E |
| 0x01A2–0x01B9 | 24 | 12 code pointers | ROM 0xEF6E |
| 0x01BA–0x01C1 | 8 | EOP entry count by MOD | ROM 0xAB7E |
| 0x01C2–0x0251 | 144 | 72 direct hooks, code pointers | ROM, `callabs` |
| 0x0252–0x0253 | 2 | Code pointer | ROM 0xAE4E |
| 0x0254–0x02C3 | 112 | Data pointer tables: state and memory blocks of each module instance | ROM; ROM 0xA070–0xA0E4 copies each sub-table |
| 0x02C4–0x02D1 | 14 | Memory-check list: two program-memory ranges, then four data ranges | Idle loop (ROM 0xA8DE) |

ROM 0xA05E–0xA104 copies the pointer tables, one block move per
sub-table, from words at 0x7380 and up that the download does not fill.
The moves give the bounds of 0x0254–0x02C3: 0x254 (4 words), 0x258 (4),
0x25C (8), 0x264 (4), 0x268 (8: four pairs, signaling channel records),
0x270 (8, DTMF receiver memory), 0x278 (8, tone detector state), 0x280
(4), 0x284 (4), 0x288 (4), 0x28C (8: four pairs of LEC memory blocks,
the first of each pair on data page 2), 0x294 (4), 0x298 (4), 0x29C (8),
0x2A4 (8), 0x2AC (2), 0x2AE (2), 0x2B0 (16), and 0x2C0 (4).

## Coder tables (0x42C6–0x43BC)

| Range | Words | Format | Readers | Class | Source |
|---|---|---|---|---|---|
| 0x42C6–0x42CD | 8 | u16 samples | `cod_cmd_ch` | Formula | Samples per packet by PTE code 0–7 of `ECMD_COD_CH`: 8 per ms of the code's packet time (5, 10, 20, 30, 5.5, 11, 40, and 60 ms, `COD_CH_PTE_*` of the driver's `drv_vinetic.h`) |
| 0x42CE–0x42D5 | 8 | u16 samples | `cod_cmd_ch` | Formula | Frame length by PTE code for a coder whose frame length is 0 (G.711, G.726): the shortest frame of at least 2.5 ms that divides the packet, which is 2.5 ms, or 2.75 ms for the 5.5 and 11 ms codes |
| 0x4315–0x439C | 136 | Code pointers | Coder tasks, jitter buffer | Layout | Four G.726 unpack routines, then four tables of 16 entries by coder type >> 1 |
| 0x439D–0x43BC | 32 | u16 samples | `cod_cmd_ch`, `jb_get_frame` | Formula | Samples per frame by coder type (`COD_CH_*_ENC` of `drv_vinetic.h`): the frame of the coder's standard at 8 kHz, that is, 10 ms for G.729 and G.729 Annex E, 20 ms for iLBC at 15.2 kbit/s, 30 ms for iLBC at 13.3 kbit/s and both G.723.1 rates, and 0 for the other types |

## Constant block

On data page 0, the running EDSP reads 0x5800–0x7FFF from the chip's
data ROM, which ignores the EDSP's writes ([Carmel instruction semantics](carmel-semantics.md#data-pages),
"Data pages").  The ROM holds the constant tables of the ROM's codecs,
the LEC, the caller ID and DTMF receivers, the ring generator, the line
DC control, and the analog register script, so the image leaves the
range out.  G.723.1 selects data page 1 (`(ext)0x10` = 1) before the use
of its table base, so its tables are page-1 words.

## Memory layout tables (0xB4A2–0xB529)

| Range | Words | Readers | Class | Content |
|---|---|---|---|---|
| 0xB4A2–0xB4A5 | 4 | `cod_cmd_agc` | Layout | `agc_mem_tbl`: state memory of each AGC resource |
| 0xB4A6–0xB4D5 | 48 | `cod_cmd_ch`, words 0–3 of each row | Layout | `cod_res_mem_table`: 12 words per coder resource, of which words 4–11 have no reader.  ROM 0xB440–0xB4D2 loads 0xB4A6, 0xB4AE, and 0xB4B4 as code pointers, not data addresses |
| 0xB4D6–0xB4E5 | 16 | `cod_cmd_ch` | Layout | `cod_ch_mem_table`: task memory of the encoders, then of the decoders |
| 0xB4E6–0xB4F1 | 12 | `fax_dp_start` | Layout | `fax_demod_mem`: three words per DPNR |
| 0xB4F2–0xB4FD | 12 | `fax_dp_start` | Layout | `fax_mod_mem`: three words per DPNR |
| 0xB4FE–0xB507 | 10 | `fax_ms_to_bytes` | Formula | Per fax standard 0–9 (silence, V.21, V.27ter at 2400 and 4800 bit/s, V.29 at 7200 and 9600, V.17 at 7200, 9600, 12000, and 14400): bit rate · 0.32, the bytes of 0.625 ms times 4096 |
| 0xB508–0xB525 | 30 | `cod_init_payload_types` | Public | `rtp_pt_default`: two payload-type bytes per coder entry (see "Generator") |
| 0xB529 | 1 | Download | Formula | CRC trailer (see "Image") |

`fax_ms_to_bytes` multiplies a level of `ECMD_COD_CHFAXDP` (MOBSM, MOBRD,
or DMBSD) by the entry and divides by 4096, and the firmware compares the
result with byte counts, so an entry is the bytes per level times 4096,
and a level counts 1/1600 s, 0.625 ms, at the nominal bit rate.  For
example, V.29 at 9600 bit/s gives 3072: a level of 10 is 7.5 bytes, which
round up to 8.  The standards 10 and 11, the tones CNG and CED, carry no
data and have no entry.

## Generator

`crates/tables` generates the formula and public blocks, and `fwbuild`
writes them into the image
([VINETIC DSP firmware](vinetic.md#firmware)).  The records
carry their addresses, and `fwbuild` computes the trailer over the words
that the image holds.

| Blocks | Words | Source |
|---|---|---|
| PTE samples, PTE frame samples, frame samples, and fax rates | 58 | The formulas above |
| Payload type defaults | 30 | RFC 3551, table 4, for PCMA, PCMU, G729, and G723; the other coders have no default (below) |
| Trailer | 1 | `dram_crc` over the image |

The payload type defaults give the static types of RFC 3551 to the
coders that have one.  The dynamic types are the host's to assign per
call (RFC 3551, section 3), so the other coders start unassigned: they
send type 127 and receive type 13, comfort noise, which the receiver
takes before the table, so that no packet matches the entry.

The layout blocks come from `firmware/ports.toml` and
`firmware/layout.toml`: the code pointers by name, resolved through the
link map and the ROM's names, and the data pointers and memory tables
from the blocks of `layout.toml`, whose addresses give the data layout
that `firmware/src/data.rs` and the ROM modules share.  The memory-check
ranges follow from the image.

## Sources

| Source | Where | License terms as stated |
|---|---|---|
| RFC 3551 | rfc-editor.org | Copyright The Internet Society (2003), subject to BCP 78 |
| VINETIC driver `drv_vinetic.h` | `drivers/vinetic/` | Copyright Infineon 2006; free license to use, copy, modify, distribute, and sublicense |

## Open questions

- **Fax levels:** a level counts 0.625 ms; whether the host's software
  meant ms, which would make the byte counts 0.625 of the intended ones,
  is open.
