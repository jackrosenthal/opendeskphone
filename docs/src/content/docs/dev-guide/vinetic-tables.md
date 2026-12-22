---
title: "Download tables"
---

The data words of the DRAM download image come from `firmware/ports.toml`, `firmware/layout.toml`, and `crates/tables`, which name each table and its source.  This page holds what the chip and the ROM's code show about the tables.  The CLIW table and the BBD coefficient file are in [CLIW and BBD tables](cliw-defs.md).

## Pointer tables

ROM 0xA05E–0xA104 copies the data pointer tables at 0x0254–0x02C3, one block move per sub-table, from words at 0x7380 and up that the download does not fill.  The moves give the bounds of the sub-tables: 0x254 (4 words), 0x258 (4), 0x25C (8), 0x264 (4), 0x268 (8: four pairs, signaling channel records), 0x270 (8, DTMF receiver memory), 0x278 (8, tone detector state), 0x280 (4), 0x284 (4), 0x288 (4), 0x28C (8: four pairs of LEC memory blocks, the first of each pair on data page 2), 0x294 (4), 0x298 (4), 0x29C (8), 0x2A4 (8), 0x2AC (2), 0x2AE (2), 0x2B0 (16), and 0x2C0 (4).

ROM 0xEF6E reads the DC control table at 0x01A2–0x01B9.

## Constant block

On data page 0, the running EDSP reads 0x5800–0x7FFF from the chip's data ROM, which ignores the EDSP's writes ([Carmel instruction semantics](carmel-semantics.md#data-pages), "Data pages").  The ROM holds the constant tables of the ROM's codecs, the LEC, the caller ID and DTMF receivers, the ring generator, the line DC control, and the analog register script, so the image leaves the range out.  G.723.1 selects data page 1 (`(ext)0x10` = 1) before the use of the codec's table base, so the G.723.1 tables are page-1 words.

## Memory layout tables

ROM 0xB440–0xB4D2 loads 0xB4A6, 0xB4AE, and 0xB4B4 of `cod_res_mem_table` as code pointers, not data addresses.

`fax_ms_to_bytes` multiplies a level of `ECMD_COD_CHFAXDP` (MOBSM, MOBRD, or DMBSD) by the entry of the fax rate table and divides by 4096, and the firmware compares the result with byte counts, so an entry is the bytes per level times 4096, and a level counts 1/1600 s, 0.625 ms, at the nominal bit rate.  For example, V.29 at 9600 bit/s gives 3072: a level of 10 is 7.5 bytes, which round up to 8.  Whether the host's software meant a level to count 1 ms, which would make the byte counts 0.625 of the intended ones, is open.

## Sources

| Source | Where | License terms as stated |
|---|---|---|
| RFC 3551 | rfc-editor.org | Copyright The Internet Society (2003), subject to BCP 78 |
