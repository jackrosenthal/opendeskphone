//! XMODEM receiver (CRC-16, 128- and 1024-byte blocks), as `sx` and most
//! terminal programs send.

use crc::{CRC_16_XMODEM, Crc};

use crate::Hal;

const SOH: u8 = 0x01;
const STX: u8 = 0x02;
const EOT: u8 = 0x04;
const ACK: u8 = 0x06;
const NAK: u8 = 0x15;
const CAN: u8 = 0x18;
const RETRIES: u32 = 10;

#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    Cancelled,
    TooLarge,
    Failed,
    /// No block arrived before the start timeout.
    Timeout,
}

fn getc<H: Hal>(ms: u32) -> Option<u8> {
    let start = H::ticks();
    loop {
        if let Some(c) = H::try_getc() {
            return Some(c);
        }
        H::poll_watchdog();
        if H::since(start) > ms * H::ticks_per_ms() {
            return None;
        }
    }
}

/// Drops input until the line has been idle for 200 ms.
fn purge<H: Hal>() {
    while getc::<H>(200).is_some() {}
}

fn cancel<H: Hal>() {
    (0..3).for_each(|_| H::putc(CAN));
}

/// Receives one file into `buf`, returning its length rounded up to the
/// block size.  With `start_ms`, gives up when no block has arrived that
/// long after the call.  Once blocks arrive, retries are bounded: line
/// noise in place of a block counts as a failed block.
pub fn receive<H: Hal>(buf: &mut [u8], start_ms: Option<u32>) -> Result<usize, Error> {
    let crc = Crc::<u16>::new(&CRC_16_XMODEM);
    let mut block = [0u8; 1024 + 4];
    let (mut expected, mut len, mut errors) = (1u8, 0usize, 0);
    let mut started = false;
    let mut poked: Option<u32> = None;
    let begin = H::ticks();
    loop {
        if errors > RETRIES {
            cancel::<H>();
            return Err(Error::Failed);
        }
        if !started && start_ms.is_some_and(|ms| H::since(begin) >= ms * H::ticks_per_ms()) {
            return Err(Error::Timeout);
        }
        if !started && poked.is_none_or(|t| H::since(t) >= 3_000 * H::ticks_per_ms()) {
            H::putc(b'C');
            poked = Some(H::ticks());
        }
        let Some(head) = getc::<H>(if started { 10_000 } else { 1_000 }) else {
            if started {
                errors += 1;
                H::putc(NAK);
            }
            continue;
        };
        let size = match head {
            SOH => 128,
            STX => 1024,
            EOT if started => {
                H::putc(ACK);
                return Ok(len);
            }
            CAN if getc::<H>(1_000) == Some(CAN) => return Err(Error::Cancelled),
            _ if started => {
                errors += 1;
                purge::<H>();
                H::putc(NAK);
                continue;
            }
            _ => continue,
        };
        let packet = &mut block[..size + 4];
        if packet.iter_mut().any(|b| match getc::<H>(1_000) {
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
            purge::<H>();
            H::putc(NAK);
            continue;
        }
        started = true;
        errors = 0;
        if packet[0] == expected {
            let dst = buf.get_mut(len..len + size).ok_or_else(|| {
                cancel::<H>();
                Error::TooLarge
            })?;
            dst.copy_from_slice(&packet[2..size + 2]);
            len += size;
            expected = expected.wrapping_add(1);
        } else if packet[0] != expected.wrapping_sub(1) {
            cancel::<H>();
            return Err(Error::Failed);
        }
        H::putc(ACK);
    }
}

#[cfg(test)]
mod tests {
    use core::cell::RefCell;
    use std::collections::VecDeque;
    use std::vec::Vec;

    use super::*;

    /// A sender that sends its next message only once the receiver has
    /// answered the last one, on a clock that ticks once per reading.
    #[derive(Default)]
    struct Line {
        ticks: u32,
        messages: VecDeque<Vec<u8>>,
        sending: VecDeque<u8>,
        answered: bool,
        sent: Vec<u8>,
    }

    std::thread_local! {
        static LINE: RefCell<Line> = RefCell::default();
    }

    struct Fake;

    impl Hal for Fake {
        fn ticks() -> u32 {
            LINE.with_borrow_mut(|l| {
                l.ticks = l.ticks.wrapping_add(1);
                l.ticks
            })
        }
        fn ticks_per_ms() -> u32 {
            1
        }
        fn feed_watchdog() {}
        fn putc(c: u8) {
            LINE.with_borrow_mut(|l| {
                l.sent.push(c);
                l.answered = true;
            });
        }
        fn try_getc() -> Option<u8> {
            LINE.with_borrow_mut(|l| {
                if l.sending.is_empty() && l.answered {
                    l.answered = false;
                    l.sending = l.messages.pop_front().unwrap_or_default().into();
                }
                l.sending.pop_front()
            })
        }
    }

    fn block(n: u8, fill: u8) -> Vec<u8> {
        let data = [fill; 128];
        let crc = Crc::<u16>::new(&CRC_16_XMODEM).checksum(&data);
        let mut b = std::vec![SOH, n, !n];
        b.extend_from_slice(&data);
        b.extend_from_slice(&crc.to_be_bytes());
        b
    }

    fn receive_from(
        messages: &[Vec<u8>],
        timeout: Option<u32>,
    ) -> (Result<usize, Error>, Vec<u8>, Vec<u8>) {
        LINE.set(Line {
            messages: messages.iter().cloned().collect(),
            ..Line::default()
        });
        let mut buf = std::vec![0; 1024];
        let result = receive::<Fake>(&mut buf, timeout);
        (result, buf, LINE.with_borrow(|l| l.sent.clone()))
    }

    #[test]
    fn repeated_block_is_acked_and_dropped() {
        let (result, buf, sent) = receive_from(
            &[
                block(1, 0xAA),
                block(1, 0xAA),
                block(2, 0xBB),
                std::vec![EOT],
            ],
            None,
        );
        assert_eq!(result, Ok(256));
        assert!(buf[..128].iter().all(|&b| b == 0xAA));
        assert!(buf[128..256].iter().all(|&b| b == 0xBB));
        assert_eq!(sent, [b'C', ACK, ACK, ACK, ACK]);
    }

    #[test]
    fn bad_crc_is_naked_and_resent() {
        let mut bad = block(1, 0xAA);
        *bad.last_mut().unwrap() ^= 1;
        let (result, buf, sent) = receive_from(&[bad, block(1, 0xAA), std::vec![EOT]], None);
        assert_eq!(result, Ok(128));
        assert!(buf[..128].iter().all(|&b| b == 0xAA));
        assert_eq!(sent, [b'C', NAK, ACK, ACK]);
    }

    #[test]
    fn sender_cancels() {
        let (result, _, _) = receive_from(&[block(1, 0xAA), std::vec![CAN, CAN]], None);
        assert_eq!(result, Err(Error::Cancelled));
    }

    #[test]
    fn gives_up_without_a_first_block() {
        let (result, _, sent) = receive_from(&[], Some(5_000));
        assert_eq!(result, Err(Error::Timeout));
        assert_eq!(sent, [b'C', b'C']);
    }

    #[test]
    fn noise_after_the_first_block_fails() {
        let mut messages = std::vec![block(1, 0xAA)];
        messages.resize(RETRIES as usize + 3, std::vec![0x55; 3]);
        let (result, _, sent) = receive_from(&messages, None);
        assert_eq!(result, Err(Error::Failed));
        assert!(sent.ends_with(&[CAN; 3]));
    }
}
