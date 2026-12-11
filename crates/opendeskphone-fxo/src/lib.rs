//! FXO port telephony: the [`Fxo`] driver interface of a board's
//! connection to a telephone line, and the [`daa`] detectors that turn the
//! pins of a data access arrangement into its events.

#![no_std]
// The trunk logic and the drivers run inside one firmware on a
// single-threaded executor, so the futures of `Fxo` need no `Send`.
#![allow(async_fn_in_trait)]

extern crate alloc;

pub mod daa;

use alloc::string::String;

use embassy_time::{Duration, Timer};
pub use opendeskphone_fxs::Line;
use opendeskphone_fxs::LineMedia;

/// How long [`Fxo::flash`] holds the line on hook.
pub const FLASH: Duration = Duration::from_millis(100);

/// The default longest battery interruption that counts as an
/// open-switching interval.
pub const DEFAULT_MAX_OSI: Duration = Duration::from_millis(200);

/// The shortest open-switching limit [`Fxo::set_max_osi`] takes; shorter
/// values become this.
pub const MIN_MAX_OSI: Duration = Duration::from_millis(10);

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Polarity {
    Normal,
    Reversed,
}

/// Caller ID received from the line.
#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub struct CallerId {
    pub number: String,
    pub name: String,
    /// Month, day, hour, and minute in the exchange's local time.
    pub time: Option<(u8, u8, u8, u8)>,
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub enum FxoEvent {
    /// The exchange started ringing the line.
    RingStart(Line),
    /// No ring signal for longer than the ring's period: the end of one
    /// ring of the cadence.
    RingStop(Line),
    BatteryPresent(Line),
    /// The battery stayed away longer than the open-switching limit.
    BatteryLost(Line),
    /// The battery went away and came back within the open-switching
    /// limit: the exchange's disconnect signal.
    OpenSwitching(Line),
    Polarity(Line, Polarity),
    /// Another telephone on the line went off hook.
    ParallelOffHook(Line),
    ParallelOnHook(Line),
    CallerId(Line, CallerId),
    Fault(Line),
}

#[derive(Debug)]
pub struct FxoError;

/// The board's FXO ports, numbered as the board numbers all of the board's
/// lines.  All methods take `&self`; implementations synchronize inside.
pub trait Fxo: LineMedia {
    async fn next_event(&self) -> FxoEvent;
    /// Seizes (`true`) or releases the line.
    async fn set_hook(&self, line: Line, off_hook: bool) -> Result<(), FxoError>;
    /// Sends DTMF toward the exchange and returns when the last digit has
    /// ended.  Digits are 0-9, 10 = '*', 11 = '#', and 12-15 = A-D.
    async fn dial(&self, line: Line, digits: &[u8]) -> Result<(), FxoError>;
    fn set_max_osi(&self, line: Line, max: Duration);

    /// Puts an off-hook line on hook for [`FLASH`].
    async fn flash(&self, line: Line) -> Result<(), FxoError> {
        self.set_hook(line, false).await?;
        Timer::after(FLASH).await;
        self.set_hook(line, true).await
    }
}
