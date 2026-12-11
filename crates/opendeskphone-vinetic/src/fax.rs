//! The fax data pump of a line's coder channel, for T.38: the demodulator
//! on the line's signal toward the network, or the modulator into the
//! coder channel's output toward the line.

use embassy_time::{Duration, Instant, Timer};
use opendeskphone_fxs::{FaxModulation, FaxPumpEvent, FxsError, Line};

use crate::chip::Chip;
use crate::regs::*;
use crate::{Error, MAX_PACKET, Packet, Vinetic, VineticPort, check_line};

/// The modulator's byte ring.
const RING: usize = 368;
/// Levels of `ECMD_COD_CHFAXDP` count 0.625 ms.  The modulator starts
/// with 50 ms of data and asks for more below 100 ms; the demodulator
/// sends a packet every 10 ms.
const MOD_START: u16 = 80;
const MOD_REQUEST: u16 = 160;
const DEMOD_SEND: u16 = 16;
/// 0 dB in both directions.
const GAINS: u16 = 0x6060;
/// The modulator's level, -13 dBm, and the length of tonal signals in ms.
const MOD_DBM: u16 = 13;
const MOD_SIGNAL_MS: u16 = 100;
/// The modulator takes a written packet into its ring within this time;
/// a data request after it is a new one.
const WRITE_SETTLE: Duration = Duration::from_millis(10);
/// At most this much data per request, for a short delay through the
/// ring at low rates.
const CHUNK_MS: u32 = 60;

/// The most bytes [`carrier_off_bytes`] gives.
const HOLD: usize = 15;

#[derive(Clone, Copy)]
pub(crate) enum Pump {
    Demod {
        modulation: Option<FaxModulation>,
        /// The newest bytes, which go out once later bytes show that
        /// the carrier was still on.
        held: [u8; HOLD],
        len: u8,
    },
    Mod {
        modulation: FaxModulation,
        last_write: Instant,
        requested: bool,
        ended: bool,
    },
}

// The queue's slots take the largest variant either way.
#[allow(clippy::large_enum_variant)]
pub(crate) enum FaxMsg {
    Event(FaxPumpEvent),
    Data(Packet),
}

fn standard(m: FaxModulation) -> u16 {
    match m {
        FaxModulation::V21 => 1,
        FaxModulation::V27ter2400 => 2,
        FaxModulation::V27ter4800 => 3,
        FaxModulation::V29_7200 => 4,
        FaxModulation::V29_9600 => 5,
        FaxModulation::V17_7200 => 6,
        FaxModulation::V17_9600 => 7,
        FaxModulation::V17_12000 => 8,
        FaxModulation::V17_14400 => 9,
    }
}

fn modulation(standard: u16) -> Option<FaxModulation> {
    Some(match standard {
        1 => FaxModulation::V21,
        2 => FaxModulation::V27ter2400,
        3 => FaxModulation::V27ter4800,
        4 => FaxModulation::V29_7200,
        5 => FaxModulation::V29_9600,
        6 => FaxModulation::V17_7200,
        7 => FaxModulation::V17_9600,
        8 => FaxModulation::V17_12000,
        9 => FaxModulation::V17_14400,
        _ => return None,
    })
}

fn bit_rate(m: FaxModulation) -> u32 {
    match m {
        FaxModulation::V21 => 300,
        FaxModulation::V27ter2400 => 2400,
        FaxModulation::V27ter4800 => 4800,
        FaxModulation::V29_7200 | FaxModulation::V17_7200 => 7200,
        FaxModulation::V29_9600 | FaxModulation::V17_9600 => 9600,
        FaxModulation::V17_12000 => 12000,
        FaxModulation::V17_14400 => 14400,
    }
}

fn is_v17(m: FaxModulation) -> bool {
    matches!(
        m,
        FaxModulation::V17_7200
            | FaxModulation::V17_9600
            | FaxModulation::V17_12000
            | FaxModulation::V17_14400
    )
}

/// The bytes that the demodulator passes after a carrier of `m` ends,
/// before it reports the end, demodulated from the silence during the
/// delay of its carrier detector.  Measured in the chip's loop from line 0
/// to line 1, the same at -13, -28, and -43 dBm: the largest count of
/// each modulation, at most one byte more than the smallest.
fn carrier_off_bytes(m: FaxModulation) -> usize {
    match m {
        FaxModulation::V21 => 0,
        FaxModulation::V27ter2400 => 2,
        FaxModulation::V27ter4800 => 3,
        FaxModulation::V29_7200 => 11,
        FaxModulation::V29_9600 => 15,
        FaxModulation::V17_7200 => 3,
        FaxModulation::V17_9600 => 4,
        FaxModulation::V17_12000 => 5,
        FaxModulation::V17_14400 => 6,
    }
}

/// The bytes a data request may bring: the ring holds at most the request
/// level and this.
fn request_size(m: FaxModulation) -> usize {
    let rate = bit_rate(m);
    let level = (u32::from(MOD_REQUEST) * 5 * rate).div_ceil(8 * 8000) as usize;
    let chunk = (CHUNK_MS * rate / 8000).max(2) as usize;
    chunk.min(RING - level).min(MAX_PACKET - 2)
}

pub(crate) fn stop<P: VineticPort>(chip: &mut Chip<P>, n: u16) -> Result<(), Error> {
    chip.eop(n, ECMD_COD_CHFAXDP, &[n << 8])
}

impl<P: VineticPort> Vinetic<P> {
    fn fax_msg(&self, n: u16, msg: FaxMsg) {
        if self.fax[usize::from(n)].try_send(msg).is_err() {
            log::warn!("vinetic: fax queue of line {n} full");
        }
    }

    fn fax_event_msg(&self, n: u16, ev: FaxPumpEvent) {
        self.fax_msg(n, FaxMsg::Event(ev));
    }

    /// A packet of the pump of line `n`.
    pub(crate) fn fax_packet(&self, chip: &mut Chip<P>, n: u16, kind: u16, bytes: &[u8]) {
        let Some(word) = bytes.get(..2).map(|w| u16::from_be_bytes([w[0], w[1]])) else {
            return;
        };
        let pump = self.with(|s| s.lines[usize::from(n)].fax);
        match (kind, pump) {
            (CMD1_FRS, Some(Pump::Demod { .. })) => match modulation(word) {
                Some(m) => {
                    self.with(|s| {
                        if let Some(Pump::Demod { modulation, .. }) =
                            &mut s.lines[usize::from(n)].fax
                        {
                            *modulation = Some(m);
                        }
                    });
                    self.fax_event_msg(n, FaxPumpEvent::Carrier(m));
                }
                None => log::debug!("vinetic: line {n} demodulator status {word:#06x}"),
            },
            (CMD1_FRS, Some(Pump::Mod { .. })) if word & FRS_MOD_END != 0 => {
                self.fax_end(chip, n, FaxPumpEvent::Sent);
            }
            (
                CMD1_FRD,
                Some(Pump::Demod {
                    modulation,
                    held,
                    len,
                }),
            ) => {
                let mut data = Packet::from_slice(&held[..usize::from(len)]).unwrap_or_default();
                if data.extend_from_slice(&bytes[2..]).is_err() {
                    log::warn!("vinetic: line {n} demodulated data too long");
                }
                let end = word & FRD_END != 0;
                let cut = data
                    .len()
                    .saturating_sub(modulation.map_or(0, carrier_off_bytes));
                if !end {
                    self.with(|s| {
                        if let Some(Pump::Demod { held, len, .. }) =
                            &mut s.lines[usize::from(n)].fax
                        {
                            held[..data.len() - cut].copy_from_slice(&data[cut..]);
                            *len = (data.len() - cut) as u8;
                        }
                    });
                }
                if cut > 0 {
                    data.truncate(cut);
                    self.fax_msg(n, FaxMsg::Data(data));
                }
                if end {
                    self.fax_end(chip, n, FaxPumpEvent::CarrierEnd);
                }
            }
            _ => log::debug!("vinetic: line {n} fax packet {kind:#06x} {word:#06x}"),
        }
    }

    fn fax_end(&self, chip: &mut Chip<P>, n: u16, ev: FaxPumpEvent) {
        self.with(|s| s.lines[usize::from(n)].fax = None);
        if stop(chip, n).is_err() {
            log::warn!("vinetic: line {n} fax pump stop timed out");
        }
        self.fax_event_msg(n, ev);
    }

    /// Data requests and errors of the running pumps.
    pub(crate) fn fax_poll(&self, chip: &mut Chip<P>, now: Instant) {
        for n in 0..u16::from(crate::LINES) {
            let Some(pump) = self.with(|s| s.lines[usize::from(n)].fax) else {
                continue;
            };
            let stat2 = chip.r16(EDSP_STAT2 + 4 * n as u8);
            if stat2 & STAT2_FDP_ERR != 0 {
                log::warn!("vinetic: line {n} fax pump error");
                self.fax_end(chip, n, FaxPumpEvent::Error);
                continue;
            }
            let Pump::Mod {
                modulation,
                last_write,
                requested: false,
                ended: false,
            } = pump
            else {
                continue;
            };
            if stat2 & STAT2_FDP_REQ != 0 && now >= last_write + WRITE_SETTLE {
                self.with(|s| {
                    if let Some(Pump::Mod { requested, .. }) = &mut s.lines[usize::from(n)].fax {
                        *requested = true;
                    }
                });
                self.fax_event_msg(n, FaxPumpEvent::Request(request_size(modulation)));
            }
        }
    }

    /// Stops what runs on line `n` and readies the line for a pump.
    async fn fax_start(
        &self,
        line: Line,
        start: impl FnOnce(&mut Chip<P>, u16) -> Result<(), Error>,
        pump: Pump,
    ) -> Result<(), FxsError> {
        let n = check_line(line)?;
        let mut chip = self.lock().await?;
        let (media, active, running) = self.with(|s| {
            let l = &s.lines[usize::from(n)];
            (
                l.media[0].is_some() || l.playing,
                l.fax_active,
                l.fax.is_some(),
            )
        });
        if media {
            return Err(FxsError);
        }
        if running {
            stop(&mut chip, n)?;
        }
        if !active {
            chip.eop(n, ECMD_SIG_MFTD, &[n, 0, 0])?;
            chip.eop(n, ECMD_ALM_NEARLEC, &[n])?;
        }
        self.with(|s| {
            let l = &mut s.lines[usize::from(n)];
            l.fax_active = true;
            l.fax = None;
        });
        self.fax[usize::from(n)].clear();
        start(&mut chip, n)?;
        self.with(|s| s.lines[usize::from(n)].fax = Some(pump));
        Ok(())
    }

    pub(crate) async fn pump_receive(
        &self,
        line: Line,
        primary: FaxModulation,
        alternative: Option<FaxModulation>,
        short_training: bool,
    ) -> Result<(), FxsError> {
        let training = if short_training && is_v17(primary) {
            FAXDEMOD_REUSE_EQ
        } else {
            FAXDEMOD_LONG
        };
        let second = alternative.map_or(FAXDEMOD_NO_ST2, |m| standard(m) << 5);
        let start = |chip: &mut Chip<P>, n: u16| {
            chip.eop(
                n,
                ECMD_COD_CHFAXDEMOD,
                &[training | second | standard(primary)],
            )?;
            chip.eop(
                n,
                ECMD_COD_CHFAXDP,
                &[
                    EN | FAXDP_MD | n << 8 | sig_out_a(n),
                    GAINS,
                    1,
                    1,
                    DEMOD_SEND,
                ],
            )
        };
        let pump = Pump::Demod {
            modulation: None,
            held: [0; HOLD],
            len: 0,
        };
        self.fax_start(line, start, pump).await
    }

    pub(crate) async fn pump_send(
        &self,
        line: Line,
        modulation: FaxModulation,
        long_training: bool,
    ) -> Result<(), FxsError> {
        let long = if long_training { FAXMOD_LONG } else { 0 };
        let start = |chip: &mut Chip<P>, n: u16| {
            chip.eop(
                n,
                ECMD_COD_CHFAXMOD,
                &[MOD_DBM << 8 | long | standard(modulation), MOD_SIGNAL_MS],
            )?;
            chip.eop(
                n,
                ECMD_COD_CHFAXDP,
                &[EN | n << 8, GAINS, MOD_START, MOD_REQUEST, 1],
            )
        };
        let pump = Pump::Mod {
            modulation,
            last_write: Instant::MIN,
            requested: false,
            ended: false,
        };
        self.fax_start(line, start, pump).await
    }

    pub(crate) async fn pump_write(
        &self,
        line: Line,
        data: &[u8],
        last: bool,
    ) -> Result<(), FxsError> {
        let n = check_line(line)?;
        let mut packet = Packet::new();
        let flag = if last { FRD_END } else { 0 };
        packet
            .extend_from_slice(&flag.to_be_bytes())
            .and_then(|()| packet.extend_from_slice(data))
            .map_err(|_| FxsError)?;
        let words = 2 + packet.len().div_ceil(2) as u16;
        let end = Instant::now() + Duration::from_millis(40);
        loop {
            {
                let mut chip = self.lock().await?;
                let ok = self.with(|s| match &mut s.lines[usize::from(n)].fax {
                    Some(Pump::Mod {
                        last_write,
                        requested,
                        ended,
                        ..
                    }) if !*ended => {
                        *last_write = Instant::now();
                        *requested = false;
                        *ended = last;
                        true
                    }
                    _ => false,
                });
                if !ok {
                    return Err(FxsError);
                }
                if chip.packet_room() >= words {
                    chip.packet_write(CMD1_FRD, n, &packet);
                    return Ok(());
                }
            }
            if Instant::now() >= end {
                return Err(FxsError);
            }
            Timer::after_millis(1).await;
        }
    }

    pub(crate) async fn pump_event(&self, line: Line, buf: &mut [u8]) -> FaxPumpEvent {
        let n = usize::from(line.0.min(crate::LINES - 1));
        match self.fax[n].receive().await {
            FaxMsg::Event(ev) => ev,
            FaxMsg::Data(data) => {
                let len = data.len().min(buf.len());
                buf[..len].copy_from_slice(&data[..len]);
                FaxPumpEvent::Data(len)
            }
        }
    }

    pub(crate) async fn pump_stop(&self, line: Line) -> Result<(), FxsError> {
        let n = check_line(line)?;
        let mut chip = self.lock().await?;
        let (active, running) = self.with(|s| {
            let l = &mut s.lines[usize::from(n)];
            (core::mem::take(&mut l.fax_active), l.fax.take().is_some())
        });
        if running {
            stop(&mut chip, n)?;
        }
        if active {
            chip.eop(n, ECMD_ALM_NEARLEC, &[NEARLEC_VOICE | n])?;
        }
        self.fax[usize::from(n)].clear();
        Ok(())
    }
}
