//! The gateway between two SpanDSP fax terminals: an audio fax machine on
//! the line side, behind a data pump made of SpanDSP's modems, and
//! SpanDSP's T.38 terminal on the network side, across a network that
//! drops datagrams.  Each test sends one page (`data/page.tif`, 1728 x
//! 400) one way.
//!
//! `data/page.tif` is `data/page.txt` set in type by netpbm, in
//! `nix shell nixpkgs#netpbm` from `tests/data`:
//!
//! ```text
//! pbmtext -builtin fixed -lspace 4 < page.txt | pamenlarge -xscale 2 |
//!     pnmpad -width 1728 -height 400 -halign 0.5 -valign 0.5 -white |
//!     pamtotiff -g3 -xresolution 204 -yresolution 98 -resolutionunit inch \
//!         -rowsperstrip 400 > page.tif
//! ```
//!
//! Run in `nix develop` with
//! `cargo test -p opendeskphone-t38 --features spandsp`; `SPANDSP_LOG=1` shows
//! both terminals' T.30 logs.

#![cfg(feature = "spandsp")]

use std::collections::VecDeque;
use std::ffi::{CString, c_int, c_void};
use std::ptr::null_mut;

use opendeskphone_t38::udptl::{self, Decoder, Encoder};
use opendeskphone_t38::{Command, Config, Gateway, Modulation, PumpEvent};

#[allow(non_camel_case_types)]
mod ffi {
    use std::ffi::{c_char, c_int, c_void};

    pub type put_bit = extern "C" fn(*mut c_void, c_int);
    pub type get_bit = extern "C" fn(*mut c_void) -> c_int;
    pub type tx_packet = extern "C" fn(*mut c_void, *mut c_void, *const u8, c_int, c_int) -> c_int;
    pub type phase_e = extern "C" fn(*mut c_void, *mut c_void, c_int);

    pub const CARRIER_DOWN: c_int = -1;
    pub const TRAINING_SUCCEEDED: c_int = -4;
    pub const TRAINING_FAILED: c_int = -5;
    pub const END_OF_DATA: c_int = -7;
    pub const FSK_V21CH2: usize = 1;
    pub const FSK_SYNC: c_int = 1;
    pub const LOG_FLOW: c_int = 5 | 0x0400 | 0x2000;

    #[repr(C)]
    pub struct FskSpec {
        name: *const c_char,
        freq_zero: c_int,
        freq_one: c_int,
        tx_level: c_int,
        min_level: c_int,
        baud_rate: c_int,
    }

    #[repr(C)]
    #[derive(Default, Debug)]
    pub struct Stats {
        pub bit_rate: c_int,
        pub ecm: c_int,
        pub pages_tx: c_int,
        pub pages_rx: c_int,
        rest: [c_int; 11],
    }

    unsafe extern "C" {
        pub static preset_fsk_specs: [FskSpec; 10];
        pub fn fsk_tx_init(
            s: *mut c_void,
            spec: *const FskSpec,
            f: get_bit,
            ud: *mut c_void,
        ) -> *mut c_void;
        pub fn fsk_tx(s: *mut c_void, amp: *mut i16, len: c_int) -> c_int;
        pub fn fsk_tx_free(s: *mut c_void) -> c_int;
        pub fn fsk_rx_init(
            s: *mut c_void,
            spec: *const FskSpec,
            mode: c_int,
            f: put_bit,
            ud: *mut c_void,
        ) -> *mut c_void;
        pub fn fsk_rx(s: *mut c_void, amp: *const i16, len: c_int) -> c_int;
        pub fn fsk_rx_free(s: *mut c_void) -> c_int;
        pub fn v27ter_tx_init(
            s: *mut c_void,
            rate: c_int,
            tep: c_int,
            f: get_bit,
            ud: *mut c_void,
        ) -> *mut c_void;
        pub fn v27ter_tx(s: *mut c_void, amp: *mut i16, len: c_int) -> c_int;
        pub fn v27ter_tx_free(s: *mut c_void) -> c_int;
        pub fn v27ter_rx_init(
            s: *mut c_void,
            rate: c_int,
            f: put_bit,
            ud: *mut c_void,
        ) -> *mut c_void;
        pub fn v27ter_rx_restart(s: *mut c_void, rate: c_int, old: c_int) -> c_int;
        pub fn v27ter_rx(s: *mut c_void, amp: *const i16, len: c_int) -> c_int;
        pub fn v27ter_rx_free(s: *mut c_void) -> c_int;
        pub fn v29_tx_init(
            s: *mut c_void,
            rate: c_int,
            tep: c_int,
            f: get_bit,
            ud: *mut c_void,
        ) -> *mut c_void;
        pub fn v29_tx(s: *mut c_void, amp: *mut i16, len: c_int) -> c_int;
        pub fn v29_tx_free(s: *mut c_void) -> c_int;
        pub fn v29_rx_init(s: *mut c_void, rate: c_int, f: put_bit, ud: *mut c_void)
        -> *mut c_void;
        pub fn v29_rx_restart(s: *mut c_void, rate: c_int, old: c_int) -> c_int;
        pub fn v29_rx(s: *mut c_void, amp: *const i16, len: c_int) -> c_int;
        pub fn v29_rx_free(s: *mut c_void) -> c_int;
        pub fn v17_tx_init(
            s: *mut c_void,
            rate: c_int,
            tep: c_int,
            f: get_bit,
            ud: *mut c_void,
        ) -> *mut c_void;
        pub fn v17_tx_restart(s: *mut c_void, rate: c_int, tep: c_int, short: c_int) -> c_int;
        pub fn v17_tx(s: *mut c_void, amp: *mut i16, len: c_int) -> c_int;
        pub fn v17_tx_free(s: *mut c_void) -> c_int;
        pub fn v17_rx_init(s: *mut c_void, rate: c_int, f: put_bit, ud: *mut c_void)
        -> *mut c_void;
        pub fn v17_rx_restart(s: *mut c_void, rate: c_int, short: c_int) -> c_int;
        pub fn v17_rx(s: *mut c_void, amp: *const i16, len: c_int) -> c_int;
        pub fn v17_rx_free(s: *mut c_void) -> c_int;

        pub fn fax_init(s: *mut c_void, calling: c_int) -> *mut c_void;
        pub fn fax_rx(s: *mut c_void, amp: *mut i16, len: c_int) -> c_int;
        pub fn fax_tx(s: *mut c_void, amp: *mut i16, len: c_int) -> c_int;
        pub fn fax_set_transmit_on_idle(s: *mut c_void, on: c_int);
        pub fn fax_get_t30_state(s: *mut c_void) -> *mut c_void;
        pub fn fax_free(s: *mut c_void) -> c_int;
        pub fn t38_terminal_init(
            s: *mut c_void,
            calling: c_int,
            f: tx_packet,
            ud: *mut c_void,
        ) -> *mut c_void;
        pub fn t38_terminal_get_t30_state(s: *mut c_void) -> *mut c_void;
        pub fn t38_terminal_get_t38_core_state(s: *mut c_void) -> *mut c_void;
        pub fn t38_terminal_send_timeout(s: *mut c_void, samples: c_int) -> c_int;
        pub fn t38_terminal_free(s: *mut c_void) -> c_int;
        pub fn t38_core_rx_ifp_packet(
            s: *mut c_void,
            buf: *const u8,
            len: c_int,
            seq: u16,
        ) -> c_int;
        pub fn t38_set_t38_version(s: *mut c_void, version: c_int);
        pub fn t30_set_tx_file(s: *mut c_void, file: *const c_char, start: c_int, stop: c_int);
        pub fn t30_set_rx_file(s: *mut c_void, file: *const c_char, stop: c_int);
        pub fn t30_set_phase_e_handler(s: *mut c_void, f: phase_e, ud: *mut c_void);
        pub fn t30_set_ecm_capability(s: *mut c_void, on: c_int) -> c_int;
        pub fn t30_set_supported_modems(s: *mut c_void, modems: c_int) -> c_int;
        pub fn t30_get_transfer_statistics(s: *mut c_void, stats: *mut Stats);
        pub fn t30_get_logging_state(s: *mut c_void) -> *mut c_void;
        pub fn v17_rx_get_logging_state(s: *mut c_void) -> *mut c_void;
        pub fn span_log_set_level(s: *mut c_void, level: c_int) -> c_int;
        pub fn span_log_set_tag(s: *mut c_void, tag: *const c_char) -> c_int;
    }

    pub fn v21() -> *const FskSpec {
        unsafe { &raw const preset_fsk_specs[FSK_V21CH2] }
    }
}

fn trace(args: std::fmt::Arguments<'_>) {
    if std::env::var_os("SPANDSP_LOG").is_some() {
        eprintln!("{args}");
    }
}

/// 10 ms of 8 kHz audio.
const STEP: usize = 80;
const STEP_MS: u64 = 10;

fn rate(m: Modulation) -> c_int {
    m.bit_rate() as c_int
}

/// Bytes of `ms` of data at the modulation's rate, at least 2.
fn bytes_of(m: Modulation, ms: u32) -> usize {
    (m.bit_rate() * ms / 8000).max(2) as usize
}

#[derive(Debug)]
enum RxEv {
    Carrier(Modulation),
    Data(Vec<u8>),
    End,
}

/// What the receive callbacks share: the carrier, the bits packed first
/// bit in the least significant bit, and the events in order.
#[derive(Default)]
struct RxBits {
    fast: Option<Modulation>,
    active: Option<Modulation>,
    /// The V.21 demodulator syncs on two HDLC flags, as the VINETIC's
    /// does; carrier energy alone (such as a fast modulation) is no
    /// V.21 signal.
    shift: u8,
    flags: u32,
    since_flag: u32,
    byte: u8,
    bits: u8,
    events: Vec<RxEv>,
    retrain: bool,
}

impl RxBits {
    fn data_bit(&mut self, bit: c_int) {
        self.byte |= ((bit & 1) as u8) << self.bits;
        self.bits += 1;
        if self.bits == 8 {
            let b = std::mem::take(&mut self.byte);
            self.bits = 0;
            match self.events.last_mut() {
                Some(RxEv::Data(d)) => d.push(b),
                _ => self.events.push(RxEv::Data(vec![b])),
            }
        }
    }

    fn start(&mut self, m: Modulation) {
        self.active = Some(m);
        self.events.push(RxEv::Carrier(m));
    }

    fn end(&mut self) {
        self.byte = 0;
        self.bits = 0;
        self.events.push(RxEv::End);
    }
}

extern "C" fn put_v21(ud: *mut c_void, bit: c_int) {
    let s = unsafe { &mut *(ud as *mut RxBits) };
    if bit < 0 {
        if bit == ffi::CARRIER_DOWN && s.active == Some(Modulation::V21) {
            s.end();
        }
        return;
    }
    match s.active {
        None => {
            s.shift = s.shift >> 1 | ((bit & 1) as u8) << 7;
            s.since_flag += 1;
            if s.shift == 0x7E {
                s.flags = if s.since_flag == 8 { s.flags + 1 } else { 1 };
                s.since_flag = 0;
                if s.flags == 2 {
                    s.start(Modulation::V21);
                }
            }
        }
        Some(Modulation::V21) => s.data_bit(bit),
        Some(_) => {}
    }
}

extern "C" fn put_fast(ud: *mut c_void, bit: c_int) {
    let s = unsafe { &mut *(ud as *mut RxBits) };
    let fast = s.fast;
    match bit {
        ffi::TRAINING_SUCCEEDED if s.active.is_none() => s.start(fast.unwrap()),
        ffi::TRAINING_FAILED => s.retrain = true,
        ffi::CARRIER_DOWN if s.active.is_some() && s.active == fast => s.end(),
        b if b >= 0 && s.active.is_some() && s.active == fast => s.data_bit(b),
        _ => {}
    }
}

#[derive(Default)]
struct TxBits {
    bytes: VecDeque<u8>,
    byte: u8,
    left: u8,
    last: bool,
    underrun: bool,
}

extern "C" fn get_bit(ud: *mut c_void) -> c_int {
    let s = unsafe { &mut *(ud as *mut TxBits) };
    if s.left == 0 {
        match s.bytes.pop_front() {
            Some(b) => {
                s.byte = b;
                s.left = 8;
            }
            None if s.last => return ffi::END_OF_DATA,
            None => {
                s.underrun = true;
                return 1;
            }
        }
    }
    let bit = s.byte & 1;
    s.byte >>= 1;
    s.left -= 1;
    c_int::from(bit)
}

/// A data pump of SpanDSP modems that behaves as the VINETIC's: one
/// carrier per receive command, bytes on request for the modulator.
struct Pump {
    rx: Box<RxBits>,
    v21_rx: *mut c_void,
    fast_rx: *mut c_void,
    listening: bool,
    tx: Box<TxBits>,
    modem: Option<(Modulation, *mut c_void)>,
}

impl Pump {
    fn new() -> Pump {
        Pump {
            rx: Box::default(),
            v21_rx: null_mut(),
            fast_rx: null_mut(),
            listening: false,
            tx: Box::default(),
            modem: None,
        }
    }

    fn free_rx(&mut self) {
        unsafe {
            if !self.v21_rx.is_null() {
                ffi::fsk_rx_free(self.v21_rx);
            }
            if !self.fast_rx.is_null() {
                match self.rx.fast {
                    Some(m) if m.is_v17() => ffi::v17_rx_free(self.fast_rx),
                    Some(Modulation::V29_7200 | Modulation::V29_9600) => {
                        ffi::v29_rx_free(self.fast_rx)
                    }
                    _ => ffi::v27ter_rx_free(self.fast_rx),
                };
            }
        }
        self.v21_rx = null_mut();
        self.fast_rx = null_mut();
        self.listening = false;
    }

    fn free_tx(&mut self) {
        if let Some((m, s)) = self.modem.take() {
            unsafe {
                match m {
                    Modulation::V21 => ffi::fsk_tx_free(s),
                    m if m.is_v17() => ffi::v17_tx_free(s),
                    Modulation::V29_7200 | Modulation::V29_9600 => ffi::v29_tx_free(s),
                    _ => ffi::v27ter_tx_free(s),
                };
            }
        }
    }

    fn command(&mut self, c: Command) {
        trace(format_args!("pump {c:?}"));
        self.free_tx();
        match c {
            Command::Receive {
                primary,
                alternative,
                short_training,
            } => {
                assert!(alternative.is_none() || alternative == Some(Modulation::V21));
                let fast = (primary != Modulation::V21).then_some(primary);
                // The demodulator keeps its equalizer for short training.
                let keep = !self.fast_rx.is_null() && self.rx.fast == fast;
                if keep {
                    unsafe {
                        ffi::fsk_rx_free(self.v21_rx);
                    }
                    self.v21_rx = null_mut();
                } else {
                    self.free_rx();
                }
                *self.rx = RxBits {
                    fast,
                    ..RxBits::default()
                };
                let ud = &mut *self.rx as *mut RxBits as *mut c_void;
                unsafe {
                    self.v21_rx =
                        ffi::fsk_rx_init(null_mut(), ffi::v21(), ffi::FSK_SYNC, put_v21, ud);
                    match fast {
                        Some(m) if keep && m.is_v17() => {
                            ffi::v17_rx_restart(self.fast_rx, rate(m), c_int::from(short_training));
                        }
                        Some(m) if keep => {
                            if matches!(m, Modulation::V29_7200 | Modulation::V29_9600) {
                                ffi::v29_rx_restart(self.fast_rx, rate(m), 0);
                            } else {
                                ffi::v27ter_rx_restart(self.fast_rx, rate(m), 0);
                            }
                        }
                        Some(m) => {
                            self.fast_rx = if m.is_v17() {
                                let r = ffi::v17_rx_init(null_mut(), rate(m), put_fast, ud);
                                if std::env::var_os("SPANDSP_LOG").is_some() {
                                    let log = ffi::v17_rx_get_logging_state(r);
                                    ffi::span_log_set_level(log, ffi::LOG_FLOW);
                                    ffi::span_log_set_tag(log, c"pumprx".as_ptr());
                                }
                                r
                            } else if matches!(m, Modulation::V29_7200 | Modulation::V29_9600) {
                                ffi::v29_rx_init(null_mut(), rate(m), put_fast, ud)
                            } else {
                                ffi::v27ter_rx_init(null_mut(), rate(m), put_fast, ud)
                            };
                        }
                        None => {}
                    }
                }
                self.listening = true;
            }
            Command::Send {
                modulation: m,
                long_training,
            } => {
                self.listening = false;
                *self.tx = TxBits::default();
                let ud = &mut *self.tx as *mut TxBits as *mut c_void;
                let s = unsafe {
                    match m {
                        Modulation::V21 => ffi::fsk_tx_init(null_mut(), ffi::v21(), get_bit, ud),
                        m if m.is_v17() => {
                            let s = ffi::v17_tx_init(null_mut(), rate(m), 0, get_bit, ud);
                            ffi::v17_tx_restart(s, rate(m), 0, c_int::from(!long_training));
                            s
                        }
                        Modulation::V29_7200 | Modulation::V29_9600 => {
                            ffi::v29_tx_init(null_mut(), rate(m), 0, get_bit, ud)
                        }
                        _ => ffi::v27ter_tx_init(null_mut(), rate(m), 0, get_bit, ud),
                    }
                };
                self.modem = Some((m, s));
            }
        }
    }

    /// One step: audio from the line in, audio to the line out.
    fn step(&mut self, gw: &mut Gateway, now: u64, from_line: &[i16], to_line: &mut [i16]) {
        while let Some(c) = gw.command(now) {
            self.command(c);
        }
        to_line.fill(0);
        if self.listening {
            unsafe {
                ffi::fsk_rx(self.v21_rx, from_line.as_ptr(), STEP as c_int);
                if !self.fast_rx.is_null() {
                    let m = self.rx.fast.unwrap();
                    let p = from_line.as_ptr();
                    if m.is_v17() {
                        ffi::v17_rx(self.fast_rx, p, STEP as c_int);
                    } else if matches!(m, Modulation::V29_7200 | Modulation::V29_9600) {
                        ffi::v29_rx(self.fast_rx, p, STEP as c_int);
                    } else {
                        ffi::v27ter_rx(self.fast_rx, p, STEP as c_int);
                    }
                    if std::mem::take(&mut self.rx.retrain) {
                        if m.is_v17() {
                            ffi::v17_rx_restart(self.fast_rx, rate(m), 0);
                        } else if matches!(m, Modulation::V29_7200 | Modulation::V29_9600) {
                            ffi::v29_rx_restart(self.fast_rx, rate(m), 0);
                        } else {
                            ffi::v27ter_rx_restart(self.fast_rx, rate(m), 0);
                        }
                    }
                }
            }
            for ev in std::mem::take(&mut self.rx.events) {
                trace(format_args!("pump {ev:?}"));
                match ev {
                    RxEv::Carrier(m) => gw.on_pump(PumpEvent::Carrier(m), now),
                    RxEv::Data(d) => gw.on_pump(PumpEvent::Data(&d), now),
                    RxEv::End => {
                        self.listening = false;
                        gw.on_pump(PumpEvent::CarrierEnd, now);
                        break;
                    }
                }
            }
            return;
        }
        let Some((m, s)) = self.modem else {
            return;
        };
        if !self.tx.last && self.tx.bytes.len() < bytes_of(m, 100) {
            let mut buf = vec![0; bytes_of(m, 60)];
            let (n, last) = gw.modulator_data(&mut buf, now);
            self.tx.bytes.extend(&buf[..n]);
            self.tx.last = last;
        }
        let out = to_line.as_mut_ptr();
        let n = unsafe {
            match m {
                Modulation::V21 => ffi::fsk_tx(s, out, STEP as c_int),
                m if m.is_v17() => ffi::v17_tx(s, out, STEP as c_int),
                Modulation::V29_7200 | Modulation::V29_9600 => ffi::v29_tx(s, out, STEP as c_int),
                _ => ffi::v27ter_tx(s, out, STEP as c_int),
            }
        };
        if self.tx.underrun {
            self.free_tx();
            gw.on_pump(PumpEvent::Error, now);
        } else if (n as usize) < STEP {
            self.free_tx();
            gw.on_pump(PumpEvent::Sent, now);
        }
    }
}

/// One way of the network: a fixed delay, and a loss of one datagram in
/// `1 / loss` on average, from a fixed seed.
struct Link {
    queue: VecDeque<(u64, Vec<u8>)>,
    seed: u64,
    loss: f64,
    sent: usize,
    dropped: usize,
}

impl Link {
    fn new(seed: u64, loss: f64) -> Link {
        Link {
            queue: VecDeque::new(),
            seed,
            loss,
            sent: 0,
            dropped: 0,
        }
    }

    fn send(&mut self, now: u64, d: Vec<u8>) {
        self.seed = self
            .seed
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        self.sent += 1;
        if ((self.seed >> 33) as f64 / (1u64 << 31) as f64) < self.loss {
            self.dropped += 1;
            return;
        }
        self.queue.push_back((now + 30, d));
    }

    fn due(&mut self, now: u64) -> Vec<Vec<u8>> {
        let mut out = Vec::new();
        while self.queue.front().is_some_and(|(t, _)| *t <= now) {
            out.push(self.queue.pop_front().unwrap().1);
        }
        out
    }
}

#[derive(Default)]
struct Terminal {
    /// The completion code of T.30 phase E.
    result: Option<c_int>,
}

extern "C" fn phase_e(_: *mut c_void, ud: *mut c_void, code: c_int) {
    unsafe { (*(ud as *mut Terminal)).result = Some(code) };
}

/// The datagrams of the T.38 terminal, with how many copies each.
#[derive(Default)]
struct Outbox {
    encoder: Option<Encoder>,
    out: Vec<(Vec<u8>, c_int)>,
}

extern "C" fn tx_packet(
    _: *mut c_void,
    ud: *mut c_void,
    buf: *const u8,
    len: c_int,
    count: c_int,
) -> c_int {
    let o = unsafe { &mut *(ud as *mut Outbox) };
    let ifp = unsafe { std::slice::from_raw_parts(buf, len as usize) };
    let d = o.encoder.as_mut().unwrap().encode(ifp);
    o.out.push((d, count));
    0
}

fn configure(t30: *mut c_void, ecm: bool, tag: &str) {
    unsafe {
        ffi::t30_set_ecm_capability(t30, c_int::from(ecm));
        ffi::t30_set_supported_modems(t30, 7);
        if std::env::var_os("SPANDSP_LOG").is_some() {
            let log = ffi::t30_get_logging_state(t30);
            ffi::span_log_set_level(log, ffi::LOG_FLOW);
            let tag = CString::new(tag).unwrap();
            ffi::span_log_set_tag(log, tag.into_raw());
        }
    }
}

fn stats(t30: *mut c_void) -> ffi::Stats {
    let mut s = ffi::Stats::default();
    unsafe { ffi::t30_get_transfer_statistics(t30, &mut s) };
    s
}

/// Sends the page from the line's fax machine (`from_line`) or from the
/// T.38 terminal, and checks that both ends finish with the page.
fn relay(name: &str, from_line: bool, ecm: bool, max_bit_rate: u32, loss: f64) {
    let page = CString::new(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/data/page.tif")).unwrap();
    let rx_file = CString::new(format!("{}/{name}.tif", env!("CARGO_TARGET_TMPDIR"))).unwrap();
    let mut audio_end = Box::<Terminal>::default();
    let mut t38_end = Box::<Terminal>::default();
    let mut outbox = Box::new(Outbox {
        encoder: Some(Encoder::new(3, 400)),
        out: Vec::new(),
    });
    let (fax, t38, fax_t30, t38_t30, core);
    unsafe {
        fax = ffi::fax_init(null_mut(), c_int::from(from_line));
        ffi::fax_set_transmit_on_idle(fax, 1);
        fax_t30 = ffi::fax_get_t30_state(fax);
        t38 = ffi::t38_terminal_init(
            null_mut(),
            c_int::from(!from_line),
            tx_packet,
            &mut *outbox as *mut Outbox as *mut c_void,
        );
        t38_t30 = ffi::t38_terminal_get_t30_state(t38);
        core = ffi::t38_terminal_get_t38_core_state(t38);
        ffi::t38_set_t38_version(core, 0);
        let (tx, rx) = if from_line {
            (fax_t30, t38_t30)
        } else {
            (t38_t30, fax_t30)
        };
        ffi::t30_set_tx_file(tx, page.as_ptr(), -1, -1);
        ffi::t30_set_rx_file(rx, rx_file.as_ptr(), -1);
        configure(fax_t30, ecm, "line");
        configure(t38_t30, ecm, "t38");
        ffi::t30_set_phase_e_handler(
            fax_t30,
            phase_e,
            &mut *audio_end as *mut Terminal as *mut c_void,
        );
        ffi::t30_set_phase_e_handler(
            t38_t30,
            phase_e,
            &mut *t38_end as *mut Terminal as *mut c_void,
        );
    }

    let mut gw = Gateway::new(Config {
        version: 0,
        max_bit_rate,
        max_datagram: 400,
        redundancy: 3,
    });
    let mut pump = Pump::new();
    let mut to_net = Link::new(1, loss);
    let mut from_net = Link::new(2, loss);
    let mut decoder = Decoder::default();
    let mut up = [0i16; STEP];
    let mut down = [0i16; STEP];
    let mut now = 0;
    while now < 180_000 && (audio_end.result.is_none() || t38_end.result.is_none()) {
        unsafe {
            let n = ffi::fax_tx(fax, up.as_mut_ptr(), STEP as c_int) as usize;
            up[n..].fill(0);
        }
        pump.step(&mut gw, now, &up, &mut down);
        unsafe { ffi::fax_rx(fax, down.as_mut_ptr(), STEP as c_int) };
        while let Some(d) = gw.datagram() {
            to_net.send(now, d);
        }
        for d in to_net.due(now) {
            let d = udptl::parse(&d).unwrap();
            for (seq, p) in decoder.receive(&d).packets {
                unsafe { ffi::t38_core_rx_ifp_packet(core, p.as_ptr(), p.len() as c_int, seq) };
            }
        }
        unsafe { ffi::t38_terminal_send_timeout(t38, STEP as c_int) };
        for (d, count) in std::mem::take(&mut outbox.out) {
            for _ in 0..count {
                from_net.send(now, d.clone());
            }
        }
        for d in from_net.due(now) {
            gw.on_datagram(&d, now);
        }
        now += STEP_MS;
    }
    let (fs, ts) = (stats(fax_t30), stats(t38_t30));
    eprintln!(
        "{name}: {} s; line {:?} {fs:?}; T.38 {:?} {ts:?}; datagrams lost {}/{} and {}/{}",
        now / 1000,
        audio_end.result,
        t38_end.result,
        to_net.dropped,
        to_net.sent,
        from_net.dropped,
        from_net.sent
    );
    pump.free_rx();
    pump.free_tx();
    unsafe {
        ffi::fax_free(fax);
        ffi::t38_terminal_free(t38);
    }
    assert_eq!(audio_end.result, Some(0), "the line's fax machine failed");
    assert_eq!(t38_end.result, Some(0), "the T.38 terminal failed");
    let (sender, receiver) = if from_line { (fs, ts) } else { (ts, fs) };
    assert_eq!((sender.pages_tx, receiver.pages_rx), (1, 1));
    assert_eq!(receiver.ecm != 0, ecm);
    assert_eq!(receiver.bit_rate as u32, max_bit_rate);
}

#[test]
fn line_to_network() {
    relay("line-to-network", true, false, 14400, 0.05);
}

#[test]
fn network_to_line() {
    relay("network-to-line", false, false, 14400, 0.05);
}

#[test]
fn line_to_network_ecm() {
    relay("line-to-network-ecm", true, true, 14400, 0.05);
}

#[test]
fn network_to_line_ecm() {
    relay("network-to-line-ecm", false, true, 14400, 0.05);
}

#[test]
fn line_to_network_v29() {
    relay("line-to-network-v29", true, false, 9600, 0.05);
}

#[test]
fn network_to_line_v29() {
    relay("network-to-line-v29", false, false, 9600, 0.05);
}
