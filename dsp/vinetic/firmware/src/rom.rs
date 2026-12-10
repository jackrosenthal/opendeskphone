//! Routines of the mask ROM.  `fwbuild` supplies the addresses from
//! `symbols/rom.sym`.
//!
//! Each binding states where its signature comes from:
//!
//! - **(H)** read from the routine's code in the ROM.
//! - **(M)** inferred from call sites only.
//! - **(L)** a guess.
//!
//! # Not bound
//!
//! These routines need an entry in `bindings.toml` first:
//!
//! | Routine | Address | Registers, from the ROM code |
//! |---|---|---|
//! | `util_for_each_instance` | 0xA2C0 | `r0` first instance, `r4` stride, `a0l` count, `a1` callback as a 32-bit code pointer; the callback gets `r0` and the index in `a0` (H) |

#[cfg(target_arch = "msp430")]
unsafe extern "C" {
    /// (H) ROM 0xA2B4: `repeat r4` over `xor *r0++,a0l,a0l`.
    /// `bindings.toml` puts the count in `r4`.
    fn util_memzero(dst: *mut u16, count: u16);
}

/// Zero `count` words at `dst`; `count` is below 0x8000.
#[cfg(target_arch = "msp430")]
pub unsafe fn memzero(dst: *mut u16, count: u16) {
    unsafe { util_memzero(dst, count) }
}

#[cfg(not(target_arch = "msp430"))]
pub unsafe fn memzero(dst: *mut u16, count: u16) {
    unsafe { dst.write_bytes(0, count as usize) }
}

/// (H) ROM 0xB51C, as a code pointer: the stage that does no work.
#[cfg(target_arch = "msp430")]
pub fn stage_bypass() -> u32 {
    unsafe extern "C" {
        fn stage_bypass();
    }
    stage_bypass as usize as u32
}

#[cfg(not(target_arch = "msp430"))]
pub fn stage_bypass() -> u32 {
    0xb51c
}

/// (H) ROM 0xA2DA: the checks of a command that binds a resource to a
/// channel, e.g., a LEC.  `bindings.toml` has the registers.
///
/// The data word has the enable bit in bit 15 and the resource in the
/// bits of `resource_mask`; `shadow` has the stored word of each channel,
/// which the routine leaves alone.  The channel is CMD1 and
/// `channel_mask`, and `records + channel * record_stride` its record.
/// The word at `ch_cmd + channel * ch_cmd_stride` has the channel's
/// enable bit in bit 15.
///
/// - **Read:** the stored word becomes the data word.
/// - **Command error:** a channel of `channels` or more; a write that sets
///   the enable bit with the channel disabled or with a resource of
///   `resources` or more; a write that changes the resource while the
///   enable bit stays set.
///
/// The result is the channel's record.  The ROM also returns the channel
/// in `rn4` (0 when out of range), the resource in `rn5` (the stored
/// word's when the data word has bit 15 clear, 0 after an error of the
/// resource checks), the data word xor the stored word in `rn7`, `r0` at
/// the data word, `a0` = `stage_bypass`, `a1` = 0, and `z2` clear after an
/// error of the resource checks.  The routine changes `rn3` and leaves
/// both `ccfg` in dynamic mode.
#[cfg(target_arch = "msp430")]
unsafe extern "C" {
    pub fn cmd_check_channel_resource(
        cmd: *mut u16,
        records: *mut u16,
        shadow: *mut u16,
        ch_cmd: *mut u16,
        resources: u16,
        channels: u16,
        resource_mask: u16,
        ch_cmd_stride: u16,
        channel_mask: u16,
        record_stride: u16,
    ) -> *mut u16;
}

#[cfg(not(target_arch = "msp430"))]
#[allow(clippy::too_many_arguments)]
pub unsafe fn cmd_check_channel_resource(
    cmd: *mut u16,
    records: *mut u16,
    shadow: *mut u16,
    ch_cmd: *mut u16,
    resources: u16,
    channels: u16,
    resource_mask: u16,
    ch_cmd_stride: u16,
    channel_mask: u16,
    record_stride: u16,
) -> *mut u16 {
    use crate::data::CMD_ERR_FLAGS;
    unsafe {
        let mut channel = *cmd & channel_mask;
        if channel >= channels {
            crate::cmd::command_error();
            channel = 0;
        }
        let data = cmd.add(2);
        let old = *shadow.add(channel as usize);
        let word = if *cmd & 0x8000 != 0 { old } else { *data };
        // After the channel error, a read keeps the data word.
        if *CMD_ERR_FLAGS & 0x100 == 0 {
            *data = word;
        }
        let old_resource = old & resource_mask;
        let new_resource = word & resource_mask;
        let ch_off = !*ch_cmd.add((channel * ch_cmd_stride) as usize);
        let out_of_range = !new_resource.wrapping_sub(resources);
        let enabling = !old & *data & (ch_off | out_of_range);
        let moved = if old_resource != new_resource {
            old & *data
        } else {
            0
        };
        if (enabling | moved) & 0x8000 != 0 {
            crate::cmd::command_error();
        }
        records.add((channel * record_stride) as usize)
    }
}

/// A callback of `per_channel`: the data words of the command, and the
/// table entry of the channel.  The ROM keeps `r2`, `r3`, `r7`, and `a3`
/// across the call, which the compiler's convention preserves.
pub type PerChannel = unsafe extern "C" fn(data: *mut u16, entry: *mut u16);

#[cfg(target_arch = "msp430")]
unsafe extern "C" {
    /// (H) ROM 0xA31A; `bindings.toml` has the registers.
    fn cmd_per_channel(
        cmd: *mut u16,
        table: *mut u16,
        stride: u16,
        mask: u16,
        count: u16,
        cmd1: u16,
        write: u32,
        read: u32,
    );
}

/// Run a command's callback on the table entry of its channel.
///
/// `cmd1` is CMD1 as the routine shall see the word; the channel is
/// `cmd1 & mask`, and the entry `table + channel * stride`.  A read runs
/// `read`, a write `write`.  A channel of `count` or more is a command
/// error without a call.  A write with bit 13 (broadcast) set runs `write`
/// on each of the `count` entries, without the channel check.
#[cfg(target_arch = "msp430")]
#[allow(clippy::too_many_arguments)]
#[inline(always)]
pub unsafe fn per_channel(
    cmd: *mut u16,
    table: *mut u16,
    stride: u16,
    mask: u16,
    count: u16,
    cmd1: u16,
    write: PerChannel,
    read: PerChannel,
) {
    unsafe {
        cmd_per_channel(
            cmd,
            table,
            stride,
            mask,
            count,
            cmd1,
            write as usize as u32,
            read as usize as u32,
        )
    }
}

#[cfg(not(target_arch = "msp430"))]
#[allow(clippy::too_many_arguments)]
pub unsafe fn per_channel(
    cmd: *mut u16,
    table: *mut u16,
    stride: u16,
    mask: u16,
    count: u16,
    cmd1: u16,
    write: PerChannel,
    read: PerChannel,
) {
    unsafe {
        // Bit 15 of this word is clear for a broadcast write only.
        let flags = !(cmd1 << 2) | cmd1;
        let single = flags & 0x8000 != 0;
        let channel = cmd1 & mask;
        let callback = if cmd1 & 0x8000 != 0 { read } else { write };
        if !channel.wrapping_sub(count) & flags & 0x8000 != 0 {
            return crate::cmd::command_error();
        }
        let (first, passes) = if single {
            (channel.wrapping_mul(stride), 1)
        } else {
            (0, count)
        };
        let mut entry = table.add(first as usize);
        for _ in 0..passes {
            callback(cmd.add(2), entry);
            entry = entry.add(stride as usize);
        }
    }
}

/// Routines without arguments that the start hooks and the interrupt body
/// call.  (M) `bindings.toml`
/// counts every register that the convention preserves as changed, since
/// the routines were read only as far as their purpose.  A host records
/// the calls.
macro_rules! rom_routines {
    ($($(#[$m:meta])* $name:ident),* $(,)?) => {
        #[cfg(target_arch = "msp430")]
        unsafe extern "C" {
            $($(#[$m])* pub fn $name();)*
        }

        $(
            #[cfg(not(target_arch = "msp430"))]
            pub unsafe fn $name() {
                host::routine(stringify!($name));
            }
        )*
    };
}

rom_routines! {
    /// ROM 0xBF34: the LEC tick and memory blocks.
    lec_init_tick_and_mem,
    /// ROM 0xAE62: clears the four words of `SIG_CH_CFG`.
    rom_sig_init_clear_ch_shadow,
    /// ROM 0xAE6A: calls hooks 0x1D0 and 0x1D2 for each signaling
    /// channel.
    rom_sig_init_channels,
    /// ROM 0xB728: the caller ID receiver records at 0xC09.
    cidrx_init_all,
    /// ROM 0xB722: clears the four words at 0x74.
    cidrx_clear_cfg,
    /// ROM 0xE238: calls ROM 0xE16C, and sets 0x1032 and 0x1037 to 0x1039.
    rom_init_e238,
    /// ROM 0xE6DA: clears 0x1034 to 0x1036.
    rom_init_e6da,
    /// ROM 0xEF84.
    sys_detect_lines,
    /// ROM 0xA19A, 0xDFE2, 0xA254, 0xA1F4, 0xE2EA: the work of the periodic
    /// interrupt; 0xDFE2 serves the mailbox.
    rom_tick_a19a,
    rom_tick_mailbox,
    rom_tick_a254,
    rom_tick_a1f4,
    rom_tick_e2ea,
    /// ROM 0xF172: the chip and line registers.
    rom_sys_read_chip_config,
    /// ROM 0xF1EE: the line DC control of both lines.
    rom_alm_tick,
    /// ROM 0xA7B0: the module callbacks.
    rom_run_module_list,
    /// ROM 0xA7E4: selects the next task.
    rom_task_select,
    /// ROM 0xA7FC: switches to the stack of the selected task and returns
    /// from the interrupt; the call does not return.
    rom_ctx_restore_switch,
}

#[cfg(target_arch = "msp430")]
unsafe extern "C" {
    /// (H) ROM 0xE018: clears the decoder trace's flags at 0xFFF5 and
    /// 0xFFF6, and copies 0xFFF1 to 0xFFF7.
    pub fn rom_trace_restart();
}

#[cfg(not(target_arch = "msp430"))]
pub unsafe fn rom_trace_restart() {
    host::routine("rom_trace_restart");
}

#[cfg(target_arch = "msp430")]
unsafe extern "C" {
    /// (M) ROM 0xC3EE: the AGC state from the coefficient record.
    pub fn agc_init(record: *mut crate::data::AgcCoef);
    /// (M) ROM 0xC428: one sample through the AGC.
    pub fn agc_process(record: *mut crate::data::AgcCoef, input: *mut u16, output: *mut u16);
}

#[cfg(not(target_arch = "msp430"))]
pub unsafe fn agc_init(_record: *mut crate::data::AgcCoef) {
    host::routine("agc_init");
}

#[cfg(not(target_arch = "msp430"))]
pub unsafe fn agc_process(_record: *mut crate::data::AgcCoef, _input: *mut u16, _output: *mut u16) {
    host::routine("agc_process");
}

/// (H) ROM 0xC3D6: the defaults of an `ECMD_AGC_COEF` record.
#[cfg(target_arch = "msp430")]
unsafe extern "C" {
    pub fn agc_coef_init(record: *mut u16);
}

#[cfg(not(target_arch = "msp430"))]
pub unsafe fn agc_coef_init(record: *mut u16) {
    host::routine("agc_coef_init");
    unsafe {
        record
            .add(1)
            .copy_from([0x888, 0x4010, 0x401, 0x1f40, 0x80].as_ptr(), 5)
    };
}

/// The code pointer of a function, by its name.  A host gets a value from
/// the name, or the address of a ROM routine.
macro_rules! code_ptr {
    ($name:ident) => {{
        #[cfg(target_arch = "msp430")]
        {
            unsafe extern "C" {
                fn $name();
            }
            $name as usize as u32
        }
        #[cfg(not(target_arch = "msp430"))]
        {
            $crate::rom::host_code_ptr(stringify!($name))
        }
    }};
    ($name:ident, $addr:literal) => {{
        #[cfg(target_arch = "msp430")]
        {
            unsafe extern "C" {
                fn $name();
            }
            $name as usize as u32
        }
        #[cfg(not(target_arch = "msp430"))]
        {
            $addr as u32
        }
    }};
}

pub(crate) use code_ptr;

/// Distinct even values below 0x8000, where code lies.
#[cfg(not(target_arch = "msp430"))]
pub const fn host_code_ptr(name: &str) -> u32 {
    let name = name.as_bytes();
    let mut hash: u32 = 0x811c_9dc5;
    let mut i = 0;
    while i < name.len() {
        hash = (hash ^ name[i] as u32).wrapping_mul(0x0100_0193);
        i += 1;
    }
    (hash ^ hash >> 16) & 0x7ffe
}

/// (H) ROM 0xB516: the tick function and the signaling stage that do no
/// work.
pub fn tick_idle() -> u32 {
    code_ptr!(cod_tick_idle, 0xb516)
}

// The task kernel.  A task is a number from 1 to 16; the routines return
// 1 for a known task and 0 otherwise, and take 0xFFFF, which the firmware
// stores for "no task", as unknown.  The routines change `r0`, `r1`,
// `r4`, `r5`, `rn4`, `rn5`, `a0l`, `a1`, and `a2`, and leave `ccfg1` in
// dynamic mode.  Called from a command handler, which runs in the
// periodic interrupt, the routines return to the caller.
#[cfg(target_arch = "msp430")]
unsafe extern "C" {
    /// (H) ROM 0xA472; `bindings.toml` has the registers.  Takes a free
    /// task block and returns its number, or 0xFFFF without a free block.
    ///
    /// The block gets `arg`, which the task's code receives in `r0`, the
    /// stack address, the priority in the low word of `priority` and a
    /// queue selector in the high word, and the entry.  `period` 1 in
    /// the low word makes a task that runs on every tick from the next
    /// one; another value queues the task as ready.  (M) for the roles
    /// of the high words.
    pub fn os_task_create(arg: *mut u16, stack: u16, priority: u32, period: u32, entry: u32)
    -> u16;
    /// (H) ROM 0xA55E: the task starts at `entry` when the task runs
    /// next.
    pub fn os_task_set_entry(task: u16, entry: u32);
    /// (H) ROM 0xA5E2: frees the task block.
    pub fn os_task_delete(task: u16);
    /// (H) ROM 0xA654: takes a ready or running task off its queue.
    pub fn os_task_suspend(task: u16);
    /// (H) ROM 0xA59C: the state word of the task block, 0 for task 0 or a
    /// task beyond the table.
    pub fn os_task_state(task: u16) -> u16;
    /// (H) ROM 0xA6D2: queues a task in state 2 as ready.
    pub fn os_task_resume(task: u16);
    /// (H) ROM 0xE2B4: 0 when the packet at the head of the inbox, at data
    /// 0xF2E, has the second word `key` under the mask 0x1F0F; -1 for an
    /// empty inbox and -2 for another channel's packet.
    pub fn pkt_in_peek_channel(key: u16) -> u16;
    /// (H) ROM 0xE1BC: removes the packets from the inbox whose second
    /// word, under the mask 0x1F0F, equals `key`.
    pub fn pkt_in_flush_channel(key: u16);
    /// (H) ROM 0xE182: copies the command packet at `pkt` to the outbox;
    /// `queue` 0 selects the first list, another value the second.
    /// Returns 0, or 0xFFFD when the outbox has too little room.
    pub fn pkt_outbox_put(pkt: *mut u16, queue: u16) -> u16;
}

/// Declares ROM routines that follow the calling convention, and for a
/// host, models that record the call and return 0.
macro_rules! convention_routines {
    ($($(#[$m:meta])* fn $name:ident($($arg:ident: $t:ty),*) $(-> $ret:ty)?;)*) => {
        #[cfg(target_arch = "msp430")]
        unsafe extern "C" {
            $($(#[$m])* pub fn $name($($arg: $t),*) $(-> $ret)?;)*
        }
        $(
            #[cfg(not(target_arch = "msp430"))]
            $(#[$m])*
            pub unsafe fn $name($($arg: $t),*) $(-> $ret)? {
                let _ = ($($arg,)*);
                host::record_codec(stringify!($name));
                Default::default()
            }
        )*
    };
}

// The codecs.  An instance block starts with the addresses of the
// routine's state and buffers; each routine follows the calling
// convention and keeps `ecfg` and `pacfg`.
convention_routines! {
    /// (H) ROM 0xD7B4: compress `inst[2]` linear samples to G.711, one
    /// code per word at `out`, and then pack the codes two to a word, the
    /// first in the high byte.  `inst[1]` is 0x80 for u-law.
    fn g711_compress(inst: *mut u16, samples: *const u16, out: *mut u16);
    /// (H) ROM 0xD8A0: expand `inst[2]` G.711 codes, two to a word with
    /// the first in the high byte, to linear samples, through the table
    /// at `inst[0] + inst[1]`.  An odd count expands the word at
    /// `out[inst[2] - 1]` as the last code.
    fn g711_expand(inst: *mut u16, codes: *const u16, out: *mut u16);
    /// (H) ROM 0xD8D0: expand the code in the low byte of `*code` to
    /// `*out`.
    fn g711_expand_one(inst: *mut u16, code: *const u16, out: *mut u16);
    /// (H) ROM 0xD8E8: set up a G.726 coder from the block of state
    /// address, work address, two constants, the rate code (2 to 5), and
    /// two flags.
    fn g726_init(block: *mut u16);
    /// (H) ROM 0xD938: decode the G.726 code in the low byte of `*code`
    /// to the sample at `*out`.
    fn g726_decode_block(inst: *mut u16, code: *const u16, out: *mut u16);
    /// (H) ROM 0xDC68: set up the concealment state from the block of
    /// state, history, and work addresses.
    fn plc_init(block: *mut u16);
    /// (H) ROM 0xDCDE: the concealment learns the `block[3]` samples at
    /// `pcm`.
    fn plc_add_frame(block: *mut u16, pcm: *mut u16);
    /// (H) ROM 0xDD94: `block[3]` concealed samples to `out`.
    fn plc_conceal(block: *mut u16, out: *mut u16);
    /// (H) ROM 0xE79C: set up a VAD instance from the coefficients at
    /// 0x0C75.
    fn vad_init(inst: *mut u16);
    /// (H) ROM 0xE7E6: the VAD and SID step on the `inst[8]` samples of
    /// `frame`; `inst[0xc]` is 0 after silence.
    fn vad_run(inst: *mut u16, frame: *const u16, out: *mut u16);
    /// (H) ROM 0xE964: set up a comfort noise generator.
    fn cng_init(inst: *mut u16);
    /// (H) ROM 0xE980: `samples` of comfort noise to `out` from the SID
    /// parameters at `sid`.
    fn cng_run(inst: *mut u16, sid: *const u16, out: *mut u16, samples: u16);
    /// (H) ROM 0x13CBC: set up a G.729 encoder from the block of state,
    /// work, and buffer addresses, two constants, the annex, and flags.
    fn g729_enc_init(inst: *mut u16);
    /// (H) ROM 0x13D2E: encode a frame of 80 samples to the bytes at
    /// `out`; `inst[9]` is the count of bytes.
    fn g729_encode(inst: *mut u16, samples: *const u16, out: *mut u16);
    /// (H) ROM 0x182E0: set up a G.723.1 encoder; `bindings.toml` selects
    /// data page 1.
    fn g723_enc_init(inst: *mut u16);
    /// (H) ROM 0x18890: encode a frame of 240 samples to the bytes at
    /// `out`; `inst[7]` is the frame type.  Data page 1.
    fn g723_encode(inst: *mut u16, samples: *const u16, out: *mut u16);
    /// (H) ROM 0x1CBB4: set up an iLBC encoder for frames of `ms`
    /// milliseconds, 20 or 30.
    fn ilbc_enc_init(inst: *mut u16, ms: u16);
    /// (H) ROM 0x1CC9E: encode the `inst[6]` samples of a frame to the
    /// bytes at `out`.
    fn ilbc_encode(inst: *mut u16, samples: *const u16, out: *mut u16);
}
#[cfg(not(target_arch = "msp430"))]
pub use host::{
    os_task_create, os_task_delete, os_task_resume, os_task_set_entry, os_task_state,
    os_task_suspend, pkt_in_flush_channel, pkt_in_peek_channel, pkt_outbox_put,
};

/// Models of the kernel routines that record the calls, for tests.
#[cfg(not(target_arch = "msp430"))]
pub mod host {
    use std::sync::Mutex;

    #[derive(Clone, Copy, Debug, PartialEq)]
    pub enum Call {
        Create {
            arg: u16,
            stack: u16,
            priority: u32,
            period: u32,
            entry: u32,
        },
        SetEntry(u16, u32),
        Delete(u16),
        Suspend(u16),
        Resume(u16),
        Flush(u16),
        /// The event cancel hook: the channel's record and the negated
        /// event number.
        EventCancel(u16, u16),
        /// A packet to the outbox, and the queue.
        Outbox(u16, u16),
        Codec(&'static str),
        /// A routine of `rom_routines!`, or an AGC routine.
        Routine(&'static str),
    }

    static CALLS: Mutex<Vec<Call>> = Mutex::new(Vec::new());

    /// The task number that the first `os_task_create` after `take`
    /// returns; the next ones count up.
    pub const FIRST_TASK: u16 = 5;

    fn record(call: Call) -> u16 {
        let mut calls = CALLS.lock().unwrap_or_else(|e| e.into_inner());
        calls.push(call);
        let creates = calls.iter().filter(|c| matches!(c, Call::Create { .. }));
        FIRST_TASK - 1 + creates.count() as u16
    }

    /// The calls since the last `take`.
    pub fn take() -> Vec<Call> {
        std::mem::take(&mut *CALLS.lock().unwrap_or_else(|e| e.into_inner()))
    }

    pub unsafe fn os_task_create(
        arg: *mut u16,
        stack: u16,
        priority: u32,
        period: u32,
        entry: u32,
    ) -> u16 {
        record(Call::Create {
            arg: crate::mem::addr(arg),
            stack,
            priority,
            period,
            entry,
        })
    }

    pub unsafe fn os_task_set_entry(task: u16, entry: u32) {
        record(Call::SetEntry(task, entry));
    }

    pub unsafe fn os_task_delete(task: u16) {
        record(Call::Delete(task));
    }

    pub unsafe fn os_task_suspend(task: u16) {
        record(Call::Suspend(task));
    }

    /// The state that `os_task_state` returns.
    pub static mut TASK_STATE: u16 = 0;

    pub unsafe fn os_task_state(_task: u16) -> u16 {
        unsafe { TASK_STATE }
    }

    pub unsafe fn os_task_resume(task: u16) {
        record(Call::Resume(task));
    }

    pub unsafe fn pkt_in_flush_channel(key: u16) {
        record(Call::Flush(key));
    }

    /// What `pkt_in_peek_channel` returns.
    pub static mut PEEK: u16 = 0xffff;

    pub unsafe fn pkt_in_peek_channel(_key: u16) -> u16 {
        unsafe { PEEK }
    }

    pub fn event_cancel(task: u16, neg_id: u16) {
        record(Call::EventCancel(task, neg_id));
    }

    /// The result of `pkt_outbox_put`.
    pub static mut OUTBOX_RESULT: u16 = 0;

    pub unsafe fn pkt_outbox_put(pkt: *mut u16, queue: u16) -> u16 {
        record(Call::Outbox(crate::mem::addr(pkt), queue));
        unsafe { OUTBOX_RESULT }
    }

    /// A call of a codec routine, by name.
    pub fn record_codec(name: &'static str) {
        record(Call::Codec(name));
    }

    pub fn routine(name: &'static str) {
        record(Call::Routine(name));
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::cmd::testing::{BUF, failed};
    use crate::mem::{at, host};

    /// Adds the first data word to the entry.
    unsafe extern "C" fn write(data: *mut u16, entry: *mut u16) {
        unsafe { *entry += *data }
    }

    unsafe extern "C" fn read(data: *mut u16, entry: *mut u16) {
        unsafe { *data = *entry }
    }

    fn run(cmd1: u16, mask: u16) {
        host::poke(BUF, &[cmd1, 0x6001, 5]);
        unsafe { per_channel(at(BUF), at(0x3000), 3, mask, 4, cmd1, write, read) };
    }

    #[test]
    fn one_channel() {
        let _mem = host::fresh();
        host::poke(0x3000, &[1, 0, 0, 2, 0, 0, 3, 0, 0, 4]);
        run(0x0602, 3);
        assert_eq!(host::peeks(0x3000, 10), [1, 0, 0, 2, 0, 0, 8, 0, 0, 4]);
        run(0x8603, 3);
        assert_eq!((host::peek(BUF + 2), failed()), (4, false));
        // Broadcast does not apply to a read.
        run(0xa601, 3);
        assert_eq!((host::peek(BUF + 2), failed()), (2, false));
    }

    #[test]
    fn broadcast_write() {
        let _mem = host::fresh();
        run(0x2602, 3);
        assert_eq!(host::peeks(0x3000, 10), [5, 0, 0, 5, 0, 0, 5, 0, 0, 5]);
        assert!(!failed());
    }

    #[test]
    fn channel_out_of_range() {
        let _mem = host::fresh();
        run(0x0604, 7);
        assert_eq!((host::peek(0x300c), failed()), (0, true));
        // A broadcast write skips the check.
        host::poke(0x6af, &[0]);
        run(0x2607, 7);
        assert_eq!((host::peek(0x3000), failed()), (5, false));
    }
}
