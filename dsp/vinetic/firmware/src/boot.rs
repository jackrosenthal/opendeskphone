//! The firmware's start: the hooks that the ROM's reset code calls before
//! and after the ROM's own initialization.

use crate::agc::{agc_clear_cfg, agc_init_coef_records};
use crate::cod::{cod_init_channel_defaults, cod_init_globals, cod_init_saved_cmd};
use crate::data::{
    CHANNELS, COD_CH_MEM_TABLE, COD_DEC_CTRL, COD_DEC_RESTART_MASK, COD_TRACE_RECORD,
    FW_INIT_MAGIC, JB_TRACE_RESYNC_MASK, MFTD_INST, SIG_CH_PTRS, SYS_ERROR_FLAGS,
};
use crate::fax_dp::fax_dp_cfg_init;
use crate::glue::vad_coef_init;
use crate::jb::{jb_reset_stats, zero_words};
use crate::lec::lec_init_all;
use crate::mem::{at, ext_93, ext_c0, set_ext_7e};
use crate::mftd::{mftd_clear_cmd_store, mftd_init_all};
use crate::rom::{
    cidrx_clear_cfg, cidrx_init_all, lec_init_tick_and_mem, rom_init_e6da, rom_init_e238,
    rom_sig_init_channels, rom_sig_init_clear_ch_shadow, sys_detect_lines,
};
use crate::rtp::cod_init_payload_types;

/// Hook 0x1C2, before the ROM's initialization: no
/// jitter buffer resync and no decoder restart pending, and the chip
/// register `(ext)0x7e` from `(ext)0xc0` and the channel count.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sys_boot_hook_early() {
    unsafe {
        *JB_TRACE_RESYNC_MASK = 0;
        *COD_DEC_RESTART_MASK = 0;
        // Bits 9..8 give the coder resources as a power of two:
        // 2 resources with bit 1 of (ext)0x93 set, else 4.
        let scale = if ext_93() & 2 != 0 { 1 } else { 2 };
        set_ext_7e((ext_c0() & 0xf000) + 7 + (scale << 8));
    }
}

/// Hook 0x1C4, after the ROM's initialization: the start
/// routines of every module, then the state that those leave as the
/// memory was.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sys_boot_hook_init_modules() {
    unsafe {
        cod_init_channel_defaults();
        cod_init_payload_types();
        rom_sig_init_channels();
        agc_init_coef_records();
        lec_init_all();
        lec_init_tick_and_mem();
        mftd_init_all();
        cod_init_globals();
        cod_init_saved_cmd();
        agc_clear_cfg();
        vad_coef_init();
        rom_sig_init_clear_ch_shadow();
        cidrx_init_all();
        cidrx_clear_cfg();
        mftd_clear_cmd_store();
        fax_dp_cfg_init();
        rom_init_e238();
        rom_init_e6da();
        sys_detect_lines();
        init_leftovers();
        *FW_INIT_MAGIC = 0xa5a5;
        *SYS_ERROR_FLAGS &= !0xc;
    }
}

/// State that the start routines leave as the memory was.
unsafe fn init_leftovers() {
    unsafe {
        // The selection of the user-defined tone commands: tone 0.
        (*MFTD_INST)[0].udg_select = 0;
        for ch in 0..CHANNELS {
            (*(*SIG_CH_PTRS)[ch].epou.get()).pt = 0;
            jb_reset_stats(at((*COD_CH_MEM_TABLE)[1][ch].mem));
            let dec = &mut (*COD_DEC_CTRL)[ch];
            dec.csrc_count = 0;
            zero_words((&raw mut dec.csrc).cast(), 4);
        }
        // The count of the decoder trace.
        zero_words(COD_TRACE_RECORD.cast::<u16>().add(60), 2);
        // The results of a GR-909 line test in the DC configuration of
        // each line (0xB54C + 0x40 per line), which the reads of DC
        // control commands 5 and 6 (words 0x29 to 0x2E) and 7 to 9 (0x35
        // to 0x3A) answer with.
        for line in 0..2u16 {
            let config = 0xb54c + 0x40 * line;
            zero_words(at(config + 0x29), 6);
            zero_words(at(config + 0x35), 6);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mem::host;
    use crate::rom::host::{Call, take};

    #[test]
    fn early_hook_sets_the_channel_count() {
        let _mem = host::fresh();
        host::poke(0xfff9, &[0xffff]);
        host::poke(0x42e3, &[0xffff]);
        for (ext_93, ext_7e) in [(0, 0x3207), (2, 0x3107)] {
            unsafe {
                host::EXT_93 = ext_93;
                host::EXT_C0 = 0x3abc;
                sys_boot_hook_early();
                assert_eq!((&raw const host::EXT_7E).read(), ext_7e);
            }
        }
        assert_eq!((host::peek(0xfff9), host::peek(0x42e3)), (0, 0));
    }

    #[test]
    fn init_hook_runs_the_routines_in_order() {
        let _mem = host::fresh();
        take();
        host::poke(0x6b0, &[0xffff]);
        unsafe { sys_boot_hook_init_modules() };
        let names: Vec<&str> = take()
            .into_iter()
            .map(|c| match c {
                Call::Routine(name) => name,
                other => panic!("{other:?}"),
            })
            .collect();
        let mut expected = vec!["rom_sig_init_channels"];
        expected.extend(["agc_coef_init"; 4]);
        expected.extend([
            "lec_init_tick_and_mem",
            "rom_sig_init_clear_ch_shadow",
            "cidrx_init_all",
            "cidrx_clear_cfg",
            "rom_init_e238",
            "rom_init_e6da",
            "sys_detect_lines",
        ]);
        assert_eq!(names, expected);
        assert_eq!((host::peek(0x73), host::peek(0x6b0)), (0xa5a5, 0xfff3));
    }

    #[test]
    fn init_hook_sets_the_leftover_state() {
        let _mem = host::fresh();
        // Channel 2: the event play-out unit at 0x3000, and the decoder's
        // state at 0x5000 in the memory table.
        host::poke(0x268 + 2 * 2 + 1, &[0x3000]);
        host::poke(0x3000 + 0x35, &[0x5a]);
        host::poke(0xb4d6 + 8 + 2 * 2, &[0x5000]);
        host::poke(0x9e9 + 5, &[0x5a5a]);
        host::poke(0xb54c + 0x40 + 0x29, &[0x5a5a; 0x12]);
        unsafe { sys_boot_hook_init_modules() };
        take();
        assert_eq!((host::peek(0x9e9 + 5), host::peek(0x3035)), (0, 0));
        let jb = unsafe { &*at::<crate::jb::JbState>(0x5000) };
        assert_eq!((jb.po_delay, jb.stats.min_po_delay), (0, 0xffff));
        let results = host::peeks(0xb54c + 0x40 + 0x29, 0x12);
        assert_eq!(results[..6], [0; 6]);
        assert_eq!(results[6..12], [0x5a5a; 6]);
        assert_eq!(results[12..], [0; 6]);
    }
}
