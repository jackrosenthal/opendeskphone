//! Fax data pump (T.38): the modulator and the demodulator of a coder
//! channel, around the ROM's modulators (0x12D76, 0x12C7A) and
//! demodulators (0x11A82, 0x119C0).
//!
//! A pump runs on a disabled coder channel.  `fax_dp_start` fills the
//! channel's `Inst` and puts the first tick state into the coder's tick
//! block: the modulator into the decoder's, the demodulator into the
//! encoder's.  The tick states run once per sample in the periodic
//! interrupt and hand blocks of samples to a task, which runs the ROM's
//! modulator or demodulator; the ROM calls back through the hooks at data
//! 0x1F8 to 0x200 for each byte and status.
//!
//! - **Modulator:** fax data packets (CMD1 0x1000) fill a ring of 368
//!   bytes; bit 15 of the packet's first word marks the last packet.
//!   Bit 0 of the channel's status word asks for data.  The modulator's
//!   end sends a status packet (CMD1 0x1100) with the word 0x8000.
//! - **Demodulator:** the bytes go out in data packets, the first word
//!   0x8000 in the last one; each status of the ROM goes out in a status
//!   packet, the standard (1 to 9) once the training succeeds.
//! - **Errors:** bit 5 of the status word: an underrun, a full packet or
//!   status queue, or a ring that the samples overrun.

use crate::cmd::{Cmd, command_error};
use crate::data::{
    CHANNELS, COD_CH_STATUS, COD_DEC_TICK_TCB, COD_ENC_TICK_TCB, FAX_ARG_BLOCKS, FAX_DEMOD_MEM,
    FAX_DP_CFG, FAX_MOD_MEM, FAX_RATE_TBL, SIG_ARRAY, SIG_ARRAY_COD_OUT, SYS_ERROR_FLAGS,
    SYS_FLAGS0, TICK_COUNTER,
};
use crate::mem::{Ptr, U32, at, irq_restore, irq_save};
use crate::rom::{
    code_ptr, os_task_create, os_task_delete, os_task_resume, os_task_set_entry, os_task_state,
    os_task_suspend, pkt_in_flush_channel, pkt_in_peek_channel, pkt_outbox_put, tick_idle,
};

const MD: u16 = 0x4000;
/// Packet kinds of CMD1: fax data and fax status.
const FRD: u16 = 0x1000;
const FRS: u16 = 0x1100;
/// CMD2: the last word of a packet holds one byte.
const ODD: u16 = 0x2000;
/// The first data word of a data packet or of the modulator's status
/// packet: the end.
const END: u16 = 0x8000;
/// Bits of the channel's word of `COD_CH_STATUS`.
const DATA_REQUEST: u16 = 0x0001;
const ERROR: u16 = 0x0020;
/// Bit 11 of `SYS_ERROR_FLAGS`: a task that a tick wakes still runs.
const TASK_OVERRUN: u16 = 0x0800;
/// Bit 14 of `SYS_FLAGS0`: start every channel's demodulator at once.
const START_NOW: u16 = 0x4000;
/// The task state of a task that waits for `os_task_resume`.
const TASK_WAITING: u16 = 2;
/// Bytes of the modulator's ring.
const RING_BYTES: u16 = 0x170;
/// Samples of the modulator's output ring, and of one block of the ROM's
/// modulator.
const MOD_SAMPLES: u16 = 0x3d;
const MOD_BLOCK: usize = 0x28;
/// Samples of the demodulator's input ring, and of one block.
const DEMOD_SAMPLES: u16 = 0x29;
const DEMOD_BLOCK: usize = 0x14;
/// Bytes of a demodulator data packet, and entries of the status queue.
const PACKET_BYTES: u16 = 0xae;
const STATUS_ENTRIES: u16 = 0xb;
/// Priority and period of a pump's task: priority 7 and period 2, each
/// with 1 in the high word (`os_task_create`).
const TASK_PRIORITY: u32 = 0x1_0007;
const TASK_PERIOD: u32 = 0x1_0002;

/// The instance of a running modulator: the channel's block of
/// `FAX_ARG_BLOCKS`, which the decoder's tick block points at.
#[repr(C)]
pub struct ModInst {
    pub state: Ptr<ModState>,
    /// The output gain, from `fax_gain_decode`.
    pub gain: u16,
    pub channel: u16,
    pub dpnr: u16,
    pub task: u16,
    /// `ECMD_COD_CHFAXDP` words 2 and 3, MOBSM and MOBRD: the data before
    /// the modulation starts, and below which the modulator asks for more,
    /// as levels of `fax_ms_to_bytes`.
    pub start_level: u16,
    pub request_level: u16,
    /// The standard, bits 4..0 of `ECMD_COD_CHFAXMOD` word 0.
    pub standard: u16,
}

/// The state of a modulator, at the resource's base plus 0x7A.
#[repr(C)]
pub struct ModState {
    pub params: Ptr<ModParams>,
    /// An underrun stopped the output.
    pub error: u16,
    /// The modulator asks for data.
    pub request: u16,
    /// A standard with data: the modulation waits for `start_bytes`.
    pub wait_data: u16,
    /// Bytes in the ring.
    pub fill: u16,
    /// Samples in the output ring.
    pub samples: u16,
    /// Ticks since the last block, up to 0x28.
    pub ticks: u16,
    pub start_bytes: u16,
    pub request_bytes: u16,
    /// Bit 0: the host sent the last packet.
    pub end: u16,
    /// 0 while the ROM modulates, 1 after its end, 2 while the output
    /// ring empties, 3 to send the end status, 4 when done.
    pub phase: u16,
    /// Address of the ring, two bytes a word, the first in the high byte.
    pub ring: u16,
    pub read: u16,
    pub write: u16,
    /// Address of the ROM modulator's block of samples.
    pub work: u16,
    /// Addresses of the output ring and of its read and write places.
    pub out: u16,
    pub out_read: u16,
    pub out_write: u16,
    /// The end status packet: CMD1, CMD2, and the word 0x8000.
    pub end_packet: [u16; 3],
    /// Ticks after a packet before the modulator asks again.
    pub poll: u16,
}

/// The ROM modulator's parameters, behind `ModState`.
#[repr(C)]
pub struct ModParams {
    /// Address of the ROM modulator's state.
    pub rom: u16,
    /// Address of the ROM modulator's work words, behind this block.
    pub work: u16,
    pub inst: Ptr<ModInst>,
    /// Bits 13..8 of `ECMD_COD_CHFAXMOD` word 0, the level in -dBm.
    pub dbm: u16,
    pub standard: u16,
    /// Bits 6..5 of word 0 (training and TEP), or for silence and the
    /// tones (standard 0 or 10 and up) word 1, the signal length.
    pub extra: u16,
}

/// The instance of a running demodulator: the channel's block of
/// `FAX_ARG_BLOCKS`, which the encoder's tick block points at.
#[repr(C)]
pub struct DemodInst {
    pub state: Ptr<DemodState>,
    /// The input gain, from `fax_gain_decode`.
    pub gain: u16,
    /// The input, a signal of `SIG_ARRAY`.
    pub input: u16,
    pub channel: u16,
    pub dpnr: u16,
    pub task: u16,
    /// `ECMD_COD_CHFAXDP` word 4, DMBSD: the data before a data packet goes
    /// out, as a level of `fax_ms_to_bytes`.
    pub send_level: u16,
    _7: u16,
}

/// The state of a demodulator, at the resource's base plus 0x7A.
#[repr(C)]
pub struct DemodState {
    pub params: Ptr<DemodParams>,
    /// A full packet, status queue, or input ring stopped the
    /// demodulator.
    pub error: u16,
    /// Samples in the input ring.
    pub samples: u16,
    /// Ticks since the last block, counted in the channel's slot.
    pub ticks: u16,
    /// Bytes in the data packet.
    pub fill: u16,
    /// 1: the ROM asks to send the packet now; 2: the last packet went
    /// out.
    pub flush: u16,
    /// Entries of the status queue.
    pub statuses: u16,
    /// Bytes before a data packet goes out.
    pub send_bytes: u16,
    /// Addresses of the input ring and of its read and write places.
    pub input: u16,
    pub input_read: u16,
    pub input_write: u16,
    /// Address of the block of samples for the ROM demodulator.
    pub block: u16,
    /// Address of the data packet: CMD1, CMD2, the flag word, the bytes.
    pub packet: Ptr<u16>,
    /// The status packet: CMD1, CMD2, the status.
    pub status_packet: [u16; 3],
    /// The status queue behind the packet's word: the newest first.
    pub queue: [u16; STATUS_ENTRIES as usize],
}

/// The ROM demodulator's parameters, behind `DemodState`.
#[repr(C)]
pub struct DemodParams {
    pub rom: u16,
    pub work: u16,
    /// The resource's base.
    pub base: u16,
    pub inst: Ptr<DemodInst>,
    /// `ECMD_COD_CHFAXDEMOD`: the standards, and bits 15..14
    /// (equalizer and training).
    pub standard1: u16,
    pub standard2: u16,
    pub eq_trn: u16,
}

const _: () = assert!(
    size_of::<ModInst>() == 2 * 8
        && size_of::<DemodInst>() == 2 * 8
        && size_of::<ModState>() == 2 * 0x16
        && size_of::<DemodState>() == 2 * 0x1b
);

/// The state of a resource's pump, the base plus 0x7A; the parameters
/// follow at 0x16 (modulator) or 0x1C (demodulator).
const STATE_OFFSET: u16 = 0x7a;
const MOD_PARAMS: u16 = 0x16;
const DEMOD_PARAMS: u16 = 0x1c;

/// The packet at the head of the inbox, which `pkt_in_peek_channel` looks at.
const PKT_IN: u16 = 0x0f2e;

#[cfg(target_arch = "msp430")]
unsafe extern "C" {
    /// (M) The ROM's modulator and demodulator: the start, and a block.
    fn fax_mod_init(params: *mut ModParams, zero: *mut u16);
    fn fax_mod_run(params: *mut ModParams, work: *mut u16);
    fn fax_demod_init(params: *mut DemodParams, zero: *mut u16);
    fn fax_demod_run(params: *mut DemodParams, block: *mut u16);
}

#[cfg(not(target_arch = "msp430"))]
use host::*;

/// The ROM's modulator and demodulator on a host, which the tests do not
/// run.
#[cfg(not(target_arch = "msp430"))]
mod host {
    use super::{DemodParams, ModParams};

    pub unsafe fn fax_mod_init(_params: *mut ModParams, _zero: *mut u16) {}
    pub unsafe fn fax_mod_run(_params: *mut ModParams, _work: *mut u16) {}
    pub unsafe fn fax_demod_init(_params: *mut DemodParams, _zero: *mut u16) {}
    pub unsafe fn fax_demod_run(_params: *mut DemodParams, _block: *mut u16) {}
}

/// The channel's word of `COD_CH_STATUS`.
unsafe fn status(channel: u16) -> *mut u16 {
    unsafe { COD_CH_STATUS.add(channel as usize) }
}

/// 1 in the tick of the channel's slot, when the tick
/// counter's low two bits equal the channel, else 0.
#[unsafe(no_mangle)]
pub extern "C" fn fax_slot_is_mine(channel: u16) -> u16 {
    unsafe { (*TICK_COUNTER & 3 == channel) as u16 }
}

/// The bytes of a level of the host at the standard's bit
/// rate, rounded up: the level times the rate table's entry over 4096,
/// both signed.  A level counts 0.625 ms
/// (docs/src/content/docs/dev-guide/vinetic-tables.md, "Memory layout
/// tables").  The standards without data, silence and the tones CNG (10)
/// and CED (11), take no bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn fax_ms_to_bytes(standard: u16, level: u16) -> u16 {
    unsafe {
        let Some(&rate) = (*FAX_RATE_TBL).get(standard as usize) else {
            return 0;
        };
        let product = level as i16 as i32 * rate as i16 as i32;
        ((product + 0xfff) >> 12) as u16
    }
}

/// The linear gain of a code of `ECMD_COD_CHFAXDP` word 1:
/// bits 4..0 with bit 5 set, shifted left by 9 less bits 7..5.
#[unsafe(no_mangle)]
pub extern "C" fn fax_gain_decode(code: u16) -> u16 {
    (0x20 | code & 0x1f) << (9u16.wrapping_sub(code >> 5) & 7)
}

/// The bytes of a fax data packet into the ring, and bit 15
/// of the packet's first word into `end`.  Bytes beyond the ring's free
/// room stop the modulator with the error, as an underrun does.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn fax_mod_take_packet(s: *mut ModState, packet: *const u16) {
    unsafe {
        let cmd2 = *packet.add(1);
        let words = (cmd2 & 0xff) as i32;
        let bytes = (words - 1) * 2 - (cmd2 & ODD != 0) as i32;
        if bytes > 0 {
            let room = RING_BYTES as i32 - (*s).fill as i16 as i32;
            let take = bytes.min(room.max(0));
            if take < bytes {
                (*s).error = 1;
                *status((*(*(*s).params.get()).inst.get()).channel) |= ERROR;
            }
            (*s).fill += take as u16;
            let src = packet.add(3);
            let ring = at::<u16>((*s).ring);
            for i in 0..take as usize {
                let word = *src.add(i / 2);
                let byte = if i & 1 == 0 { word >> 8 } else { word & 0xff };
                let w = (*s).write;
                let slot = ring.add((w / 2) as usize);
                *slot = if w & 1 == 0 {
                    byte << 8 | *slot & 0xff
                } else {
                    *slot & 0xff00 | byte
                };
                (*s).write = if w + 1 == RING_BYTES { 0 } else { w + 1 };
            }
        }
        if *packet.add(2) & END != 0 {
            (*s).end |= 1;
        }
    }
}

/// Hook 0x1F8, from the ROM modulator at its end: the end
/// status packet, and phase 1.  `bindings.toml` has the registers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn fax_mod_cb_end(inst: *mut ModInst) {
    unsafe {
        let saved = irq_save();
        let s = (*inst).state.get();
        (*s).end_packet = [FRS | (*inst).channel, 1, END];
        (*s).phase = 1;
        irq_restore(saved);
    }
}

/// Hook 0x1FA, from the ROM modulator for each byte: the
/// next byte of the ring.  Below `request_bytes`, and with no packet and
/// no end in sight, the modulator asks for data.  An empty ring gives
/// 0x1FF after the last packet, one more bit of 1, which the turn-off's
/// ones follow, so that no 0 bit goes out behind the host's data; else 0 and the error.  `bindings.toml`
/// has the registers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn fax_mod_cb_get_byte(inst: *mut ModInst) -> u16 {
    unsafe {
        let saved = irq_save();
        let s = (*inst).state.get();
        let channel = (*inst).channel;
        let byte;
        if ((*s).fill as i16) > 0 {
            let r = (*s).read;
            let word = *at::<u16>((*s).ring).add((r / 2) as usize);
            byte = if r & 1 == 0 { word >> 8 } else { word & 0xff };
            (*s).read = if r + 1 >= RING_BYTES { 0 } else { r + 1 };
            (*s).fill -= 1;
            if ((*s).fill as i16) < ((*s).request_bytes as i16) && (*s).poll == 0 && (*s).end == 0 {
                (*s).request = 1;
                *status(channel) |= DATA_REQUEST;
            }
        } else if (*s).end != 0 {
            byte = 0x1ff;
        } else {
            (*s).error = 1;
            *status(channel) |= ERROR;
            byte = 0;
        }
        irq_restore(saved);
        byte
    }
}

/// Hook 0x1FC, from the ROM demodulator with a status: the
/// status, bits 4..0, goes to the front of the queue.  A standard, 1 to
/// 9, sets the bytes of a data packet from `send_level`.  A full queue stops
/// the demodulator.  `bindings.toml` has the registers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn fax_demod_cb_status(inst: *mut DemodInst, status_word: u16) {
    unsafe {
        let saved = irq_save();
        let s = (*inst).state.get();
        let n = (*s).statuses;
        if n as i16 >= STATUS_ENTRIES as i16 {
            (*s).error = 1;
            *status((*inst).channel) |= ERROR;
        } else {
            (*s).status_packet[0] = FRS | (*inst).channel;
            (*s).status_packet[1] = 1;
            let queue = (&raw mut (*s).queue).cast::<u16>();
            let mut i = n as i16;
            while i > 0 {
                word_move(queue.add(i as usize), queue.add(i as usize - 1));
                i -= 1;
            }
            *queue = status_word & 0x1f;
            (*s).statuses = n + 1;
            let code = status_word as i16;
            if code > 0 && code < 10 {
                (*s).send_bytes = fax_ms_to_bytes(code as u16, (*inst).send_level);
            }
        }
        irq_restore(saved);
    }
}

/// Hook 0x1FE, from the ROM demodulator: send the data
/// packet now, as the last one.  `bindings.toml` has the registers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn fax_demod_cb_flush(inst: *mut DemodInst) {
    unsafe {
        let saved = irq_save();
        (*(*inst).state.get()).flush = 1;
        irq_restore(saved);
    }
}

/// Hook 0x200, from the ROM demodulator for each byte: the
/// byte into the data packet, the first of a word in the high byte; the
/// low byte of a new word becomes 0, so that an odd count carries no
/// stale pad byte.  A full packet
/// stops the demodulator.  `bindings.toml` has the registers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn fax_demod_cb_put_byte(inst: *mut DemodInst, byte: u16) {
    unsafe {
        let saved = irq_save();
        let s = (*inst).state.get();
        let fill = (*s).fill;
        if fill as i16 >= PACKET_BYTES as i16 {
            (*s).error = 1;
            *status((*inst).channel) |= ERROR;
        } else {
            let slot = (*s).packet.get().add(3 + (fill / 2) as usize);
            let byte = byte & 0xff;
            *slot = if fill & 1 != 0 {
                *slot & 0xff00 | byte
            } else {
                byte << 8
            };
            (*s).fill = fill + 1;
        }
        irq_restore(saved);
    }
}

/// The modulator's task, first run: the ROM modulator's
/// start, then `fax_mod_task_run` from the next wake on.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn fax_mod_task_init(inst: *mut ModInst) {
    unsafe {
        fax_mod_init((*(*inst).state.get()).params.get(), core::ptr::null_mut());
        os_task_set_entry((*inst).task, code_ptr!(fax_mod_task_run));
        os_task_suspend((*inst).task);
    }
}

/// The modulator's task: a block of samples from the ROM
/// modulator into the work block.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn fax_mod_task_run(inst: *mut ModInst) {
    unsafe {
        let s = (*inst).state.get();
        fax_mod_run((*s).params.get(), at((*s).work));
        os_task_suspend((*inst).task);
    }
}

/// The demodulator's task, first run.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn fax_demod_task_init(inst: *mut DemodInst) {
    unsafe {
        fax_demod_init((*(*inst).state.get()).params.get(), core::ptr::null_mut());
        os_task_set_entry((*inst).task, code_ptr!(fax_demod_task_run));
        os_task_suspend((*inst).task);
    }
}

/// The demodulator's task: a block of samples into the ROM
/// demodulator.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn fax_demod_task_run(inst: *mut DemodInst) {
    unsafe {
        let s = (*inst).state.get();
        fax_demod_run((*s).params.get(), at((*s).block));
        os_task_suspend((*inst).task);
    }
}

/// The modulator's first tick state: the task, the cleared
/// state and output ring, and for a standard with data (1 to 9) the data
/// request and the byte levels.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn fax_mod_tick_start(inst: *mut ModInst) -> u32 {
    unsafe {
        let s = (*inst).state.get();
        let stack = *mem_entry(FAX_MOD_MEM, (*inst).dpnr).add(2);
        let entry = code_ptr!(fax_mod_task_init);
        let task = os_task_create(inst.cast(), stack, TASK_PRIORITY, TASK_PERIOD, entry);
        os_task_resume(task);
        let words = s.cast::<u16>();
        core::ptr::write_bytes(words.add(1), 0, 10);
        (*s).read = 0;
        (*s).write = 0;
        (*s).poll = 0;
        (*inst).task = task;
        (*s).out_read = (*s).out;
        (*s).out_write = (*s).out;
        let channel = (*inst).channel;
        *status(channel) &= !(DATA_REQUEST | ERROR);
        core::ptr::write_bytes(at::<u16>((*s).out), 0, MOD_SAMPLES as usize);
        let standard = (*inst).standard;
        if standard != 0 && standard <= 9 {
            (*s).wait_data = 1;
            (*s).request = 1;
            *status(channel) |= DATA_REQUEST;
            (*s).start_bytes = fax_ms_to_bytes(standard, (*inst).start_level);
            (*s).request_bytes = fax_ms_to_bytes(standard, (*inst).request_level);
        }
        code_ptr!(fax_mod_tick_fill)
    }
}

/// The modulator's tick state while the ring fills: takes
/// a packet, asks for data below `start_bytes`, and after 0x28 ticks with
/// enough data, or the last packet, starts the output with 0x3C silent
/// samples.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn fax_mod_tick_fill(inst: *mut ModInst) -> u32 {
    unsafe {
        let fill = code_ptr!(fax_mod_tick_fill);
        let s = (*inst).state.get();
        let channel = (*inst).channel;
        if ((*s).ticks as i16) < MOD_BLOCK as i16 {
            (*s).ticks += 1;
        }
        if (*s).wait_data != 0 {
            if pkt_in_peek_channel(FRD | channel) as i16 >= 0 {
                (*s).request = 0;
                (*s).poll = 5;
                *status(channel) &= !DATA_REQUEST;
                fax_mod_take_packet(s, at(PKT_IN));
            }
            if (*s).poll as i16 > 0 {
                (*s).poll -= 1;
            }
            let short = ((*s).fill as i16) < (*s).start_bytes as i16 && (*s).end == 0;
            if (*s).poll == 0 && short {
                (*s).request = 1;
                *status(channel) |= DATA_REQUEST;
            }
            if short {
                return fill;
            }
        }
        if ((*s).ticks as i16) < MOD_BLOCK as i16 {
            return fill;
        }
        if !task_waits((*inst).task) {
            return fill;
        }
        (*s).samples = MOD_SAMPLES - 1;
        (*s).out_write = (*s).out + MOD_SAMPLES - 1;
        next_block(inst, s)
    }
}

/// The modulator's tick state while the output runs: takes
/// a packet, puts one sample to the channel's output, and below 0x15
/// samples hands the next block to the task.  An empty output ring ends
/// the modulator after the ROM's end, else stops the modulator with the
/// error; at the end the end status packet goes out.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn fax_mod_tick_run(inst: *mut ModInst) -> u32 {
    unsafe {
        let run = code_ptr!(fax_mod_tick_run);
        let s = (*inst).state.get();
        let channel = (*inst).channel;
        if (*s).error != 0 || (*s).phase == 4 {
            return run;
        }
        if (*s).phase == 3 {
            let packet = (&raw mut (*s).end_packet).cast::<u16>();
            if pkt_outbox_put(packet, 0) == 0 {
                (*s).phase = 4;
                pkt_in_flush_channel(*packet);
            }
            return run;
        }
        if pkt_in_peek_channel(FRD | channel) as i16 >= 0 {
            (*s).poll = 6;
            (*s).request = 0;
            *status(channel) &= !DATA_REQUEST;
            fax_mod_take_packet(s, at(PKT_IN));
        }
        if (*s).poll as i16 >= 1 {
            (*s).poll -= 1;
        }
        if (*s).samples as i16 > 0 {
            let r = (*s).out_read;
            (*s).out_read = r + 1;
            *SIG_ARRAY_COD_OUT.cast::<u16>().add(channel as usize) =
                scale(*at::<u16>(r), (*inst).gain);
            (*s).samples -= 1;
            if (*s).out_read >= (*s).out + MOD_SAMPLES {
                (*s).out_read = (*s).out;
            }
        } else if (*s).phase <= 1 {
            (*s).error = 1;
            *status(channel) |= ERROR;
            return run;
        } else {
            (*s).phase = 3;
        }
        if (*s).phase > 1 {
            return run;
        }
        if ((*s).ticks as i16) < MOD_BLOCK as i16 {
            (*s).ticks += 1;
        }
        if (*s).samples as i16 > 0x14 || ((*s).ticks as i16) < 0x24 {
            return run;
        }
        if !task_waits((*inst).task) {
            return run;
        }
        let work = at::<u16>((*s).work);
        let mut w = (*s).out_write;
        for i in 0..MOD_BLOCK {
            *at::<u16>(w) = *work.add(i);
            w = ring_next(w, (*s).out, MOD_SAMPLES);
        }
        (*s).out_write = w;
        (*s).samples += MOD_BLOCK as u16;
        next_block(inst, s)
    }
}

/// A sample times a gain, shifted left by 5, bits 31..16.
fn scale(sample: u16, gain: u16) -> u16 {
    ((sample as i16 as i32 * gain as i16 as i32).wrapping_shl(5) >> 16) as u16
}

/// The next place in a ring of `len` words at `base`, as an update of a
/// ring pointer gives (docs/src/content/docs/dev-guide/carmel-semantics.md,
/// "Modulo addressing").
fn ring_next(at: u16, base: u16, len: u16) -> u16 {
    let next = at.wrapping_add(1);
    if next.wrapping_sub(base) >= len && next > base {
        next - len
    } else {
        next
    }
}

/// Whether the pump's task waits for the next block; else the task still
/// runs, which `SYS_ERROR_FLAGS` records.
unsafe fn task_waits(task: u16) -> bool {
    unsafe {
        if os_task_state(task) == TASK_WAITING {
            return true;
        }
        *SYS_ERROR_FLAGS |= TASK_OVERRUN;
        false
    }
}

/// The modulator's next block: from the task while the ROM modulates,
/// else phase 2.
unsafe fn next_block(inst: *mut ModInst, s: *mut ModState) -> u32 {
    unsafe {
        (*s).ticks = 0;
        if (*s).phase != 0 {
            (*s).phase = 2;
        } else {
            os_task_resume((*inst).task);
        }
        code_ptr!(fax_mod_tick_run)
    }
}

/// Stops the modulator, whose output becomes silence in
/// place of the last sample, and returns the idle tick.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn fax_mod_stop(inst: *mut ModInst) -> u32 {
    unsafe {
        let s = (*inst).state.get();
        (*s).error = 0;
        (*s).request = 0;
        *status((*inst).channel) &= !(DATA_REQUEST | ERROR);
        *SIG_ARRAY_COD_OUT
            .cast::<u16>()
            .add((*inst).channel as usize) = 0;
        os_task_delete((*inst).task);
        tick_idle()
    }
}

/// The demodulator's first tick state: in the channel's
/// slot, or at once with bit 14 of `SYS_FLAGS0`, the cleared state and
/// the task.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn fax_demod_tick_start(inst: *mut DemodInst) -> u32 {
    unsafe {
        if *SYS_FLAGS0 & START_NOW == 0 && fax_slot_is_mine((*inst).channel) == 0 {
            return code_ptr!(fax_demod_tick_start);
        }
        let s = (*inst).state.get();
        *status((*inst).channel) &= !ERROR;
        core::ptr::write_bytes(s.cast::<u16>().add(1), 0, 6);
        (*s).send_bytes = 0x7fff;
        (*s).input_read = (*s).input;
        (*s).input_write = (*s).input;
        let stack = *mem_entry(FAX_DEMOD_MEM, (*inst).dpnr).add(2);
        let entry = code_ptr!(fax_demod_task_init);
        let task = os_task_create(inst.cast(), stack, TASK_PRIORITY, TASK_PERIOD, entry);
        os_task_resume(task);
        (*inst).task = task;
        code_ptr!(fax_demod_tick_run)
    }
}

/// The demodulator's tick state: sends the oldest status,
/// or with no status left the data packet once full or flushed; takes
/// the input sample into the ring; and in the channel's slot hands 0x14
/// samples to the task.  A full input ring stops the demodulator.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn fax_demod_tick_run(inst: *mut DemodInst) -> u32 {
    unsafe {
        let run = code_ptr!(fax_demod_tick_run);
        let s = (*inst).state.get();
        let channel = (*inst).channel;
        if (*s).error != 0 || (*s).flush == 2 {
            return run;
        }
        let n = (*s).statuses;
        if n as i16 > 0 {
            let packet = (&raw mut (*s).status_packet).cast::<u16>();
            *packet.add(2) = *(&raw const (*s).queue).cast::<u16>().add(n as usize - 1);
            if pkt_outbox_put(packet, 0) == 0 {
                (*s).statuses -= 1;
                pkt_in_flush_channel(*packet);
            }
        }
        if (*s).statuses == 0 && ((*s).flush != 0 || (*s).fill >= (*s).send_bytes) {
            let p = (*s).packet.get();
            let fill = (*s).fill;
            *p = FRD | channel;
            *p.add(1) = (((fill + 1) >> 1) + 1) | if fill & 1 != 0 { ODD } else { 0 };
            *p.add(2) = if (*s).flush != 0 { END } else { 0 };
            if pkt_outbox_put(p, 0) == 0 {
                (*s).fill = 0;
                if (*s).flush == 1 {
                    (*s).flush = 2;
                }
                pkt_in_flush_channel(*p);
            }
        }
        if (*s).samples >= 0x28 {
            (*s).error = 1;
            *status(channel) |= ERROR;
            return run;
        }
        let input = *SIG_ARRAY.add((*inst).input as usize);
        let w = (*s).input_write;
        *at::<u16>(w) = scale(input, (*inst).gain);
        let next = w.wrapping_add(1);
        (*s).input_write = if next >= (*s).input + DEMOD_SAMPLES {
            (*s).input
        } else {
            next
        };
        (*s).samples += 1;
        if fax_slot_is_mine(channel) == 0 {
            return run;
        }
        let mut ticks = (*s).ticks;
        if ticks < 0x14 {
            ticks += 4;
            (*s).ticks = ticks;
        }
        if ticks < 0x10 || (*s).samples < DEMOD_BLOCK as u16 {
            return run;
        }
        if !task_waits((*inst).task) {
            return run;
        }
        let block = at::<u16>((*s).block);
        let mut r = (*s).input_read;
        for i in 0..DEMOD_BLOCK {
            *block.add(i) = *at::<u16>(r);
            r = ring_next(r, (*s).input, DEMOD_SAMPLES);
        }
        (*s).input_read = r;
        (*s).samples -= DEMOD_BLOCK as u16;
        (*s).ticks = 0;
        os_task_resume((*inst).task);
        run
    }
}

/// Stops the demodulator and returns the idle tick.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn fax_demod_stop(inst: *mut DemodInst) -> u32 {
    unsafe {
        let s = (*inst).state.get();
        (*s).error = 0;
        *status((*inst).channel) &= !ERROR;
        os_task_delete((*inst).task);
        tick_idle()
    }
}

/// Starts the pump of `channel` from a write of
/// `ECMD_COD_CHFAXDP`, whose data words become the channel's
/// `DpCfg::dp`.  A DPNR of 4 or more is a command error.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn fax_dp_start(channel: u16, cmd: *mut u16) {
    unsafe {
        let c = Cmd(cmd);
        let dpnr = (c.get(0) >> 8) & 0xf;
        if dpnr >= 4 {
            return command_error();
        }
        let ch = channel as usize;
        let cfg = FAX_DP_CFG.cast::<crate::fax::DpCfg>().add(ch);
        core::ptr::copy_nonoverlapping(
            cmd.add(2),
            cfg.cast::<u16>(),
            (*cmd.add(1) & 0xff) as usize,
        );
        let block = FAX_ARG_BLOCKS.cast::<[u16; 8]>().add(ch).cast::<u16>();
        if (*cfg).dp[0] & MD == 0 {
            let mem = mem_entry(FAX_MOD_MEM, dpnr);
            let inst = block.cast::<ModInst>();
            *tick_slot(COD_DEC_TICK_TCB, ch) = U32(code_ptr!(fax_mod_tick_start));
            *tick_obj(COD_DEC_TICK_TCB, ch) = crate::mem::addr(inst);
            let s = at::<ModState>(*mem.add(1) + STATE_OFFSET);
            (*inst).state.set(s);
            (*inst).request_level = (*cfg).dp[3];
            (*inst).start_level = (*cfg).dp[2];
            (*inst).standard = (*cfg).modulator[0] & 0x1f;
            (*inst).channel = channel;
            (*inst).dpnr = dpnr;
            (*inst).gain = fax_gain_decode((*cfg).dp[1] & 0xff);
            let p = s.cast::<u16>().add(MOD_PARAMS as usize).cast::<ModParams>();
            (*s).params.set(p);
            (*p).inst.set(inst);
            (*p).rom = *mem;
            (*p).work = crate::mem::addr(p) + 6;
            (*s).ring = crate::mem::addr(p) + 0x32;
            (*s).out = crate::mem::addr(p) + 0xea;
            (*s).work = *mem + 0x4f;
            let word = (*cfg).modulator[0];
            let standard = word & 0x1f;
            (*p).standard = standard;
            (*p).dbm = (word >> 8) & 0x3f;
            (*p).extra = if (1..=9).contains(&standard) {
                (word >> 5) & 3
            } else {
                (*cfg).modulator[1]
            };
        } else {
            let mem = mem_entry(FAX_DEMOD_MEM, dpnr);
            let inst = block.cast::<DemodInst>();
            *tick_slot(COD_ENC_TICK_TCB, ch) = U32(code_ptr!(fax_demod_tick_start));
            *tick_obj(COD_ENC_TICK_TCB, ch) = crate::mem::addr(inst);
            let s = at::<DemodState>(*mem.add(1) + STATE_OFFSET);
            (*inst).state.set(s);
            (*inst).send_level = (*cfg).dp[4];
            (*inst).channel = channel;
            (*inst).dpnr = dpnr;
            (*inst).gain = fax_gain_decode((*cfg).dp[1] >> 8);
            (*inst).input = (*cfg).dp[0] & 0x3f;
            let p = s
                .cast::<u16>()
                .add(DEMOD_PARAMS as usize)
                .cast::<DemodParams>();
            (*s).params.set(p);
            (*p).inst.set(inst);
            (*p).rom = *mem;
            (*p).work = crate::mem::addr(p) + 7;
            (*p).base = *mem.add(1);
            (*s).block = crate::mem::addr(p) + 0x1ee;
            (*s).packet.set(at(crate::mem::addr(p) + 0x202));
            (*s).input = *mem + 0x255;
            let word = (*cfg).demod;
            (*p).standard1 = word & 0x1f;
            (*p).standard2 = (word >> 5) & 0x1f;
            (*p).eq_trn = (word >> 14) & 3;
        }
    }
}

/// Stops the modulator or the demodulator of `channel` by
/// MD of `control`, and puts the idle tick into the channel's slot.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn fax_dp_stop(control: u16, channel: u16) {
    unsafe {
        let ch = channel as usize;
        let block = FAX_ARG_BLOCKS.cast::<[u16; 8]>().add(ch).cast::<u16>();
        if control & MD != 0 {
            *tick_slot(COD_ENC_TICK_TCB, ch) = U32(fax_demod_stop(block.cast()));
        } else {
            *tick_slot(COD_DEC_TICK_TCB, ch) = U32(fax_mod_stop(block.cast()));
        }
    }
}

/// From the start hook: the default configuration of each
/// channel's pump.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn fax_dp_cfg_init() {
    unsafe {
        for ch in 0..CHANNELS {
            *(&raw mut (*FAX_DP_CFG)[ch]).cast::<[u16; 8]>() =
                [0, 0x6060, 0x28, 10, 10, 0x800, 0, 0];
        }
    }
}

/// One word from `src` to `dst`.  A loop of these stays a loop: as a
/// `memmove` to higher addresses, the shift of the status queue would need
/// the runtime's byte copy, which does not reach the pump's records above
/// 0x7FFF (docs/src/content/docs/dev-guide/carmel-cc.md, "Copies").
unsafe fn word_move(dst: *mut u16, src: *const u16) {
    unsafe { dst.write_volatile(src.read_volatile()) }
}

/// The entry of `FAX_MOD_MEM` or `FAX_DEMOD_MEM` of a DPNR.
unsafe fn mem_entry(table: *mut [[u16; 3]; CHANNELS], dpnr: u16) -> *const u16 {
    unsafe { table.cast::<u16>().add(3 * dpnr as usize) }
}

/// A channel's code pointer and object in a coder tick block.
unsafe fn tick_slot(tcb: *mut crate::cod::TickTcb, ch: usize) -> *mut U32 {
    unsafe { (&raw mut (*tcb).tick_fn).cast::<U32>().add(ch) }
}

unsafe fn tick_obj(tcb: *mut crate::cod::TickTcb, ch: usize) -> *mut u16 {
    unsafe { (&raw mut (*tcb).obj).cast::<u16>().add(ch) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mem::{addr, host as mem};
    use crate::rom::host::{Call, OUTBOX_RESULT, take};

    const STATE: u16 = 0x5000;
    const RING: u16 = 0x5100;
    const PACKET: u16 = 0x5300;
    const INST: u16 = 0xb79e + 8;
    const STATUS1: u16 = 0x6a7 + 1;

    /// A modulator of channel 1 with its state at `STATE` and the ring
    /// at `RING`.
    fn modulator() -> (*mut ModInst, *mut ModState) {
        let inst = at::<ModInst>(INST);
        let s = at::<ModState>(STATE);
        let p = at::<ModParams>(STATE + MOD_PARAMS);
        unsafe {
            (*inst).state.set(s);
            (*inst).channel = 1;
            (*s).params.set(p);
            (*p).inst.set(inst);
            (*s).ring = RING;
        }
        (inst, s)
    }

    fn packet(cmd2: u16, words: &[u16]) -> *const u16 {
        mem::poke(PACKET, &[FRD | 1, cmd2]);
        mem::poke(PACKET + 2, words);
        at(PACKET)
    }

    #[test]
    fn take_packet_fills_the_ring() {
        let _mem = mem::fresh();
        let (_, s) = modulator();
        unsafe {
            (*s).write = 1;
            mem::poke(RING, &[0xaa55]);
            fax_mod_take_packet(s, packet(0x2003, &[0, 0x0102, 0x0304]));
            assert_eq!(mem::peeks(RING, 3), [0xaa01, 0x0203, 0x0000]);
            assert_eq!(((*s).fill, (*s).write, (*s).end), (3, 4, 0));
            // The write place wraps after 368 bytes; the end flag stays.
            (*s).write = RING_BYTES - 1;
            fax_mod_take_packet(s, packet(2, &[END, 0x0506]));
            assert_eq!(((*s).fill, (*s).write, (*s).end), (5, 1, 1));
            assert_eq!(mem::peek(RING), 0x0601);
            // A packet of the flag word alone, and one of no word.
            fax_mod_take_packet(s, packet(1, &[0]));
            fax_mod_take_packet(s, packet(0x2000, &[0]));
            assert_eq!((*s).fill, 5);
        }
    }

    #[test]
    fn take_packet_beyond_the_ring_stops_the_modulator() {
        let _mem = mem::fresh();
        let (_, s) = modulator();
        unsafe {
            (*s).fill = RING_BYTES - 1;
            fax_mod_take_packet(s, packet(2, &[0, 0x0102]));
            assert_eq!(((*s).fill, (*s).write, (*s).error), (RING_BYTES, 1, 1));
            assert_eq!(mem::peek(STATUS1), ERROR);
        }
    }

    #[test]
    fn get_byte_asks_for_data_and_ends() {
        let _mem = mem::fresh();
        let (inst, s) = modulator();
        unsafe {
            mem::poke(RING, &[0x0102]);
            (*s).fill = 2;
            (*s).request_bytes = 2;
            (*s).poll = 1;
            assert_eq!(fax_mod_cb_get_byte(inst), 1);
            assert_eq!(((*s).request, mem::peek(STATUS1)), (0, 0));
            (*s).poll = 0;
            assert_eq!(fax_mod_cb_get_byte(inst), 2);
            assert_eq!(((*s).request, mem::peek(STATUS1)), (1, DATA_REQUEST));
            (*s).end = 1;
            assert_eq!(fax_mod_cb_get_byte(inst), 0x1ff);
            (*s).end = 0;
            assert_eq!(fax_mod_cb_get_byte(inst), 0);
            assert_eq!(((*s).error, mem::peek(STATUS1)), (1, DATA_REQUEST | ERROR));
        }
    }

    /// A demodulator of channel 1 with its state at `STATE` and the data
    /// packet at `PACKET`.
    fn demodulator() -> (*mut DemodInst, *mut DemodState) {
        let inst = at::<DemodInst>(INST);
        let s = at::<DemodState>(STATE);
        unsafe {
            (*inst).state.set(s);
            (*inst).channel = 1;
            (*s).packet.set(at(PACKET));
        }
        (inst, s)
    }

    #[test]
    fn status_queue_and_send_level() {
        let _mem = mem::fresh();
        let (inst, s) = demodulator();
        mem::poke(0xb4fe + 3, &[0x600]);
        unsafe {
            (*inst).send_level = 16;
            fax_demod_cb_status(inst, 0x1f);
            fax_demod_cb_status(inst, 0x23);
            assert_eq!((*s).status_packet, [FRS | 1, 1, 0]);
            assert_eq!(mem::peeks(STATE + 0x10, 3), [3, 0x1f, 0]);
            assert_eq!(((*s).statuses, (*s).send_bytes), (2, 0));
            fax_demod_cb_status(inst, 3);
            assert_eq!((*s).send_bytes, 6);
            (*s).statuses = STATUS_ENTRIES;
            fax_demod_cb_status(inst, 3);
            assert_eq!(((*s).error, mem::peek(STATUS1)), (1, ERROR));
        }
    }

    #[test]
    fn put_byte_packs_the_packet() {
        let _mem = mem::fresh();
        let (inst, s) = demodulator();
        mem::poke(PACKET + 3, &[0x5a5a, 0x5a5a]);
        unsafe {
            for b in [0x101, 0x02, 0x03] {
                fax_demod_cb_put_byte(inst, b);
            }
            assert_eq!(mem::peeks(PACKET + 3, 2), [0x0102, 0x0300]);
            (*s).fill = PACKET_BYTES;
            fax_demod_cb_put_byte(inst, 4);
            assert_eq!(((*s).error, (*s).fill), (1, PACKET_BYTES));
        }
    }

    #[test]
    fn rates_gains_and_rings() {
        let _mem = mem::fresh();
        mem::poke(0xb4fe, &[0, 0x60, 0x300]);
        unsafe {
            assert_eq!(fax_ms_to_bytes(1, 100), 3);
            assert_eq!(fax_ms_to_bytes(2, 16), 3);
            assert_eq!(fax_ms_to_bytes(2, 0x8000), 0xe800);
            // The payload types behind the table are no rates.
            mem::poke(0xb508, &[0x888, 0x80]);
            assert_eq!(fax_ms_to_bytes(10, 100), 0);
            assert_eq!(fax_ms_to_bytes(11, 100), 0);
        }
        // 0x60 is 0 dB: the scale keeps a sample.
        assert_eq!(fax_gain_decode(0x60), 0x800);
        assert_eq!(fax_gain_decode(0x5f), 0x3f << 7);
        assert_eq!(fax_gain_decode(0), 0x20 << 1);
        assert_eq!(scale(0x1234, 0x800), 0x1234);
        assert_eq!(ring_next(0x110, 0x100, 0x11), 0x100);
        assert_eq!(ring_next(0x10f, 0x100, 0x11), 0x110);
        assert_eq!(ring_next(0x120, 0x100, 0x11), 0x110);
        assert_eq!(scale(0x4000, 0x0400), 0x2000);
        assert_eq!(scale(0x8000, 0x7fff), 0x0010);
    }

    #[test]
    fn modulator_ends_with_the_status_packet() {
        let _mem = mem::fresh();
        let (inst, s) = modulator();
        unsafe {
            fax_mod_cb_end(inst);
            assert_eq!(((*s).end_packet, (*s).phase), ([FRS | 1, 1, END], 1));
            (*s).phase = 2;
            take();
            fax_mod_tick_run(inst);
            assert_eq!((*s).phase, 3);
            OUTBOX_RESULT = 0xfffd;
            fax_mod_tick_run(inst);
            assert_eq!((*s).phase, 3);
            OUTBOX_RESULT = 0;
            fax_mod_tick_run(inst);
            assert_eq!((*s).phase, 4);
            let calls = take();
            assert_eq!(calls[calls.len() - 2], Call::Outbox(STATE + 0x12, 0));
        }
    }

    #[test]
    fn modulator_without_samples_fails() {
        let _mem = mem::fresh();
        let (inst, s) = modulator();
        unsafe {
            fax_mod_tick_run(inst);
            assert_eq!(((*s).error, mem::peek(STATUS1)), (1, ERROR));
            let next = fax_mod_tick_run(inst);
            assert_eq!(next, crate::rom::code_ptr!(fax_mod_tick_run));
        }
    }

    #[test]
    fn demodulator_sends_statuses_before_data() {
        let _mem = mem::fresh();
        let (inst, s) = demodulator();
        unsafe {
            (*s).statuses = 2;
            (*s).queue = [5, 0x1f, 0, 0, 0, 0, 0, 0, 0, 0, 0];
            (*s).fill = 3;
            (*s).flush = 1;
            (*s).input = 0x5400;
            (*s).input_write = 0x5400;
            OUTBOX_RESULT = 0;
            take();
            fax_demod_tick_run(inst);
            assert_eq!(((*s).status_packet[2], (*s).statuses), (0x1f, 1));
            fax_demod_tick_run(inst);
            fax_demod_tick_run(inst);
            assert_eq!(mem::peeks(PACKET, 3), [FRD | 1, 0x2003, END]);
            assert_eq!(((*s).fill, (*s).flush), (0, 2));
            let puts = take()
                .iter()
                .filter(|c| matches!(c, Call::Outbox(..)))
                .count();
            assert_eq!(puts, 3);
            assert_eq!(addr((*s).packet.get()), PACKET);
        }
    }
}
