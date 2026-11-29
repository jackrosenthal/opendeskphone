//! The serial Wi-Fi adapter's announcement.  An ESP32-C3 on the EHS header
//! sends its hello unsolicited, every 250 ms, at 115200 8N1, until the phone
//! answers.  Detection only listens, so a headset adapter on the port hears
//! nothing from it.

use std::time::{Duration, Instant};

use super::link::{EhsHost, Timing};
use super::{EhsPort, SerialConfig};
use crate::Result;

/// The magic in every hello, which no EHS headset adapter sends.  The hello
/// is COBS-framed, and the magic's bytes are all nonzero, so they reach the
/// wire unchanged.
pub const HELLO_MAGIC: &[u8] = &opendeskphone_espwifi::MAGIC;

impl SerialConfig {
    /// The Wi-Fi adapter's hello: 115200 baud, 8 data bits, no parity, one
    /// stop bit.
    pub const WIFI_HELLO: SerialConfig = SerialConfig {
        baud: 115_200,
        data_bits: 8,
        parity: super::Parity::None,
        stop_bits: 1,
    };
}

/// Listens for [`Timing::wifi_listen`]; true once a hello has been heard.
pub(super) fn heard(
    port: &mut dyn EhsPort,
    timing: &Timing,
    host: &mut dyn EhsHost,
) -> Result<bool> {
    port.configure(SerialConfig::WIFI_HELLO)?;
    let end = Instant::now() + timing.wifi_listen;
    let mut window: Vec<u8> = Vec::with_capacity(HELLO_MAGIC.len() + 64);
    let mut buf = [0u8; 64];
    while !host.stop() {
        let now = Instant::now();
        if now >= end {
            break;
        }
        let n = port.read(&mut buf, (end - now).min(Duration::from_millis(100)))?;
        window.extend_from_slice(&buf[..n]);
        if window.windows(HELLO_MAGIC.len()).any(|w| w == HELLO_MAGIC) {
            return Ok(true);
        }
        let keep = window.len().min(HELLO_MAGIC.len() - 1);
        window.drain(..window.len() - keep);
    }
    Ok(false)
}
