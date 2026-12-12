//! Call progress tones: the [`Tone`]s of each [`ToneSet`] as [`Program`]s
//! of a tone generator, which the D-series' media and the ATAs' VINETIC
//! play, and [`synth`], which plays them in software.

#![no_std]

#[cfg(test)]
extern crate std;

pub mod synth;

/// A set of call progress tones.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum ToneSet {
    /// North America's Precise Tone Plan.
    #[default]
    Precise,
    /// A Bell System No. 5 crossbar office of the 1950s and 1960s.
    No5Crossbar,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Tone {
    Dial,
    /// Three bursts of dial tone, then steady: a call is on hold.
    RecallDial,
    Ringback,
    Busy,
    Reorder,
    /// A 300 ms burst every 10 s, heard by the telephone only.
    CallWaiting,
    Confirm,
    /// The howler of [`off_hook_warning`].
    OffHookWarning,
}

/// A tone generator's program: up to four frequencies, and up to six
/// cadence steps.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Program {
    /// Hz and dBm0 of each frequency; 0 Hz is unused.
    pub freqs: [(u16, i8); 4],
    /// Each step's length in ms, and the frequencies that sound, bit `n`
    /// for `freqs[n]`.  A step of 0 ms lasts until the tone stops.  The
    /// steps repeat from the first.
    pub steps: &'static [(u16, u8)],
    pub repeat: Option<Repeat>,
}

/// The steps through `steps[last]` play `times` times (1 to 8) before the
/// steps after it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Repeat {
    pub last: u8,
    pub times: u8,
}

/// One part of the off-hook warning.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Part {
    /// A program for this many seconds.
    Tone(&'static Program, u16),
    /// G.729 frames of 10 ms.
    Recording(&'static [u8]),
}

/// The off-hook warning: the permanent signal tone, a recording, and the
/// howler, repeating until hang-up.
pub fn off_hook_warning(set: ToneSet) -> [Part; 3] {
    let permanent_signal = match set {
        ToneSet::Precise => &precise::LOUD_REORDER,
        ToneSet::No5Crossbar => &no5_crossbar::HIGH_TONE,
    };
    [
        Part::Tone(permanent_signal, 10),
        Part::Recording(opendeskphone_prompts::PLEASE_HANG_UP),
        Part::Tone(program(set, Tone::OffHookWarning), 60),
    ]
}

/// `list`, padded with unused frequencies.
pub const fn freqs(list: &[(u16, i8)]) -> [(u16, i8); 4] {
    let mut out = [(0, 0); 4];
    let mut i = 0;
    while i < list.len() {
        out[i] = list[i];
        i += 1;
    }
    out
}

/// `unity * 10^(db / 20)`, rounded; whole decibels from -60 to +20.
pub const fn gain(unity: u32, db: i32) -> u32 {
    // 10^(1/20) in Q16.
    const STEP: u64 = 73_533;
    let mut a = (unity as u64) << 16;
    let mut d = db;
    while d > 0 {
        a = (a * STEP) >> 16;
        d -= 1;
    }
    while d < 0 {
        a = (a << 16) / STEP;
        d += 1;
    }
    ((a + (1 << 15)) >> 16) as u32
}

mod precise {
    use super::*;

    const DIAL_FREQS: [(u16, i8); 4] = freqs(&[(350, -13), (440, -13)]);
    pub const DIAL: Program = Program {
        freqs: DIAL_FREQS,
        steps: &[(0, 0b11)],
        repeat: None,
    };
    const THREE_BURSTS: Option<Repeat> = Some(Repeat { last: 1, times: 3 });
    pub const RECALL_DIAL: Program = Program {
        freqs: DIAL_FREQS,
        steps: &[(100, 0b11), (100, 0), (0, 0b11)],
        repeat: THREE_BURSTS,
    };
    pub const CONFIRM: Program = Program {
        freqs: DIAL_FREQS,
        steps: &[(100, 0b11), (100, 0), (0, 0)],
        repeat: THREE_BURSTS,
    };
    pub const RINGBACK: Program = Program {
        freqs: freqs(&[(440, -19), (480, -19)]),
        steps: &[(2000, 0b11), (4000, 0)],
        repeat: None,
    };
    const LOW_FREQS: [(u16, i8); 4] = freqs(&[(480, -24), (620, -24)]);
    pub const BUSY: Program = Program {
        freqs: LOW_FREQS,
        steps: &[(500, 0b11), (500, 0)],
        repeat: None,
    };
    pub const REORDER: Program = Program {
        freqs: LOW_FREQS,
        steps: &[(250, 0b11), (250, 0)],
        repeat: None,
    };
    /// Reorder at the loudest that does not clip.
    pub const LOUD_REORDER: Program = Program {
        freqs: freqs(&[(480, -4), (620, -4)]),
        ..REORDER
    };
    pub const CALL_WAITING: Program = Program {
        freqs: freqs(&[(440, -13)]),
        steps: &[(300, 1), (10_000, 0)],
        repeat: None,
    };
    /// The loudest that does not clip: the four peaks nearly meet in each
    /// burst.
    pub const HOWLER: Program = Program {
        freqs: freqs(&[(1400, -10), (2060, -10), (2450, -10), (2600, -10)]),
        steps: &[(100, 0b1111), (100, 0)],
        repeat: None,
    };
}

/// The tones of a ringing and tone plant (e.g., the 803C), as AT&T's
/// "Notes on Distance Dialing" (1956) gives them.  An amplitude-modulated
/// tone is its carrier and two side frequencies, 10 dB below the carrier
/// for a modulation depth of 0.63: the plants' trough to peak ratio of
/// about 1 to 4.
mod no5_crossbar {
    use super::*;

    /// 600 Hz modulated by 120 Hz.
    const LOW_TONE: [(u16, i8); 4] = freqs(&[(600, -11), (480, -21), (720, -21)]);
    pub const DIAL: Program = Program {
        freqs: LOW_TONE,
        steps: &[(0, 0b111)],
        repeat: None,
    };
    pub const RECALL_DIAL: Program = Program {
        freqs: LOW_TONE,
        steps: &[(100, 0b111), (100, 0), (0, 0b111)],
        repeat: Some(Repeat { last: 1, times: 3 }),
    };
    pub const CONFIRM: Program = Program {
        freqs: LOW_TONE,
        steps: &[(100, 0b111), (100, 0), (0, 0)],
        repeat: Some(Repeat { last: 1, times: 3 }),
    };
    /// 420 Hz modulated by 40 Hz, on the ringing cycle.
    pub const RINGBACK: Program = Program {
        freqs: freqs(&[(420, -19), (380, -29), (460, -29)]),
        steps: &[(2000, 0b111), (4000, 0)],
        repeat: None,
    };
    /// 60 interruptions per minute.
    pub const BUSY: Program = Program {
        freqs: LOW_TONE,
        steps: &[(500, 0b111), (500, 0)],
        repeat: None,
    };
    /// 120 interruptions per minute, as a local office times them.
    pub const REORDER: Program = Program {
        freqs: LOW_TONE,
        steps: &[(300, 0b111), (200, 0)],
        repeat: None,
    };
    /// High tone, which a permanent signal holding trunk returns, at the
    /// loudest that does not clip.
    pub const HIGH_TONE: Program = Program {
        freqs: freqs(&[(500, 2)]),
        steps: &[(0, 1)],
        repeat: None,
    };
}

pub fn program(set: ToneSet, tone: Tone) -> &'static Program {
    use ToneSet::*;
    match (set, tone) {
        (Precise, Tone::Dial) => &precise::DIAL,
        (Precise, Tone::RecallDial) => &precise::RECALL_DIAL,
        (Precise, Tone::Ringback) => &precise::RINGBACK,
        (Precise, Tone::Busy) => &precise::BUSY,
        (Precise, Tone::Reorder) => &precise::REORDER,
        (Precise, Tone::Confirm) => &precise::CONFIRM,
        (No5Crossbar, Tone::Dial) => &no5_crossbar::DIAL,
        (No5Crossbar, Tone::RecallDial) => &no5_crossbar::RECALL_DIAL,
        (No5Crossbar, Tone::Ringback) => &no5_crossbar::RINGBACK,
        (No5Crossbar, Tone::Busy) => &no5_crossbar::BUSY,
        (No5Crossbar, Tone::Reorder) => &no5_crossbar::REORDER,
        (No5Crossbar, Tone::Confirm) => &no5_crossbar::CONFIRM,
        // Call waiting came after these offices, and the receiver off-hook
        // tone late in them.
        (_, Tone::CallWaiting) => &precise::CALL_WAITING,
        (_, Tone::OffHookWarning) => &precise::HOWLER,
    }
}
