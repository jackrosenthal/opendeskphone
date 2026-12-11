//! XMODEM receiver (CRC-16, 128- and 1024-byte blocks), as `sx` and most
//! terminal programs send.

use crc::{CRC_16_XMODEM, Crc};
use odp_smol_ht5xx_boot0::soc::{time, uart, wdt};

const SOH: u8 = 0x01;
const STX: u8 = 0x02;
const EOT: u8 = 0x04;
const ACK: u8 = 0x06;
const NAK: u8 = 0x15;
const CAN: u8 = 0x18;
const RETRIES: u32 = 10;

pub enum Error {
    Cancelled,
    TooLarge,
    Failed,
}

fn getc(ms: u32) -> Option<u8> {
    let start = time::now();
    loop {
        if let Some(c) = uart::try_getc() {
            return Some(c);
        }
        wdt::poll();
        if time::since(start) > ms * time::TICKS_PER_MS {
            return None;
        }
    }
}

/// Drops input until the line has been idle for 200 ms.
fn purge() {
    while getc(200).is_some() {}
}

fn cancel() {
    (0..3).for_each(|_| uart::putc(CAN));
}

/// Receives one file into `buf`, returning its length rounded up to the
/// block size.
pub fn receive(buf: &mut [u8]) -> Result<usize, Error> {
    let crc = Crc::<u16>::new(&CRC_16_XMODEM);
    let mut block = [0u8; 1024 + 4];
    let (mut expected, mut len, mut errors) = (1u8, 0usize, 0);
    let mut started = false;
    let mut poked: Option<u32> = None;
    loop {
        if errors > RETRIES {
            cancel();
            return Err(Error::Failed);
        }
        if !started && poked.is_none_or(|t| time::since(t) >= 3_000 * time::TICKS_PER_MS) {
            uart::putc(b'C');
            poked = Some(time::now());
        }
        let Some(head) = getc(if started { 10_000 } else { 1_000 }) else {
            if started {
                errors += 1;
                uart::putc(NAK);
            }
            continue;
        };
        let size = match head {
            SOH => 128,
            STX => 1024,
            EOT if started => {
                uart::putc(ACK);
                return Ok(len);
            }
            CAN if getc(1_000) == Some(CAN) => return Err(Error::Cancelled),
            _ => continue,
        };
        let packet = &mut block[..size + 4];
        if packet.iter_mut().any(|b| match getc(1_000) {
            Some(c) => {
                *b = c;
                false
            }
            None => true,
        }) || packet[0] != !packet[1]
            || crc.checksum(&packet[2..size + 2])
                != u16::from_be_bytes([packet[size + 2], packet[size + 3]])
        {
            errors += 1;
            purge();
            uart::putc(NAK);
            continue;
        }
        started = true;
        errors = 0;
        if packet[0] == expected {
            let dst = buf.get_mut(len..len + size).ok_or_else(|| {
                cancel();
                Error::TooLarge
            })?;
            dst.copy_from_slice(&packet[2..size + 2]);
            len += size;
            expected = expected.wrapping_add(1);
        } else if packet[0] != expected.wrapping_sub(1) {
            cancel();
            return Err(Error::Failed);
        }
        uart::putc(ACK);
    }
}
