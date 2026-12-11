//! Register access and the command and packet mailboxes, without waiting
//! on the executor: a command takes the chip a few sample periods at most.

use embassy_time::{Duration, Instant};

use crate::regs::*;
use crate::{Error, VineticPort};

const CMD_TIMEOUT: Duration = Duration::from_millis(50);

pub struct Chip<P> {
    pub port: P,
    pub cmd_errors: u32,
}

impl<P: VineticPort> Chip<P> {
    pub fn new(port: P) -> Chip<P> {
        Chip {
            port,
            cmd_errors: 0,
        }
    }

    fn select(&mut self, reg: u8) -> u8 {
        if reg < INDIRECT {
            return reg;
        }
        self.write_direct(ADDR, u16::from(reg));
        DATA
    }

    fn write_direct(&mut self, reg: u8, value: u16) {
        self.port.write8(reg, value as u8);
        self.port.write8(reg + 1, (value >> 8) as u8);
    }

    fn read_direct(&mut self, reg: u8) -> u16 {
        let low = self.port.read8(reg);
        u16::from(low) | u16::from(self.port.read8(reg + 1)) << 8
    }

    pub fn r16(&mut self, reg: u8) -> u16 {
        let reg = self.select(reg);
        self.read_direct(reg)
    }

    pub fn w16(&mut self, reg: u8, value: u16) {
        let reg = self.select(reg);
        self.write_direct(reg, value)
    }

    /// Reads `reg` until `done` accepts the value.
    pub fn poll(
        &mut self,
        reg: u8,
        timeout: Duration,
        done: impl Fn(u16) -> bool,
    ) -> Result<u16, Error> {
        let end = Instant::now() + timeout;
        loop {
            let value = self.r16(reg);
            if done(value) {
                return Ok(value);
            }
            if Instant::now() >= end {
                return Err(Error::Timeout);
            }
        }
    }

    /// Writes one command once the inbox has room for it.
    pub fn cmd(&mut self, words: &[u16]) -> Result<(), Error> {
        let need = words.len() as u16;
        self.poll(BOX_CLEN, CMD_TIMEOUT, |v| v >> 8 >= need)?;
        for &w in words {
            self.write_direct(BOX_CDATA, w);
        }
        Ok(())
    }

    /// An EOP write: `data` behind the two header words.
    pub fn eop(&mut self, ch: u16, ecmd: u16, data: &[u16]) -> Result<(), Error> {
        self.cmd_with(CMD1_EOP | ch, ecmd, data)
    }

    pub fn sop(&mut self, ch: u16, ecmd: u16, data: &[u16]) -> Result<(), Error> {
        self.cmd_with(CMD1_SOP | ch, ecmd, data)
    }

    pub fn cmd_with(&mut self, cmd1: u16, cmd2: u16, data: &[u16]) -> Result<(), Error> {
        let mut words: heapless::Vec<u16, 256> = heapless::Vec::new();
        words
            .extend_from_slice(&[cmd1, cmd2 | data.len() as u16])
            .map_err(|_| Error::Image)?;
        words.extend_from_slice(data).map_err(|_| Error::Image)?;
        self.cmd(&words)
    }

    /// Sends a read command for `out.len()` words and stores the answer's
    /// data in `out`.
    pub fn read_cmd(&mut self, cmd1: u16, cmd2: u16, out: &mut [u16]) -> Result<(), Error> {
        let n = out.len() as u16;
        self.cmd(&[cmd1 | CMD1_RD, cmd2 & !CMD2_LEN | n])?;
        self.poll(BOX_CLEN, CMD_TIMEOUT, |v| v & 0xFF >= n + 2)?;
        let header = [self.read_direct(BOX_CDATA), self.read_direct(BOX_CDATA)];
        for w in out.iter_mut() {
            *w = self.read_direct(BOX_CDATA);
        }
        if header[0] != cmd1 | CMD1_RD {
            return Err(Error::Answer);
        }
        Ok(())
    }

    pub fn eop_read(&mut self, ch: u16, ecmd: u16, out: &mut [u16]) -> Result<(), Error> {
        self.read_cmd(CMD1_EOP | ch, ecmd, out)
    }

    pub fn sop_read(&mut self, ch: u16, ecmd: u16, out: &mut [u16]) -> Result<(), Error> {
        self.read_cmd(CMD1_SOP | ch, ecmd, out)
    }

    /// Acknowledges a command error.  The firmware takes the words behind
    /// the acknowledge for the next command, so the acknowledge goes twice
    /// in one write.
    pub fn ack_cmd_error(&mut self) -> Result<(), Error> {
        self.cmd_errors += 1;
        self.cmd(&[CMD1_EOP, ECMD_CMDERR_ACK, CMD1_EOP, ECMD_CMDERR_ACK])?;
        self.poll(ERR, CMD_TIMEOUT, |v| v & ERR_CMD == 0)?;
        self.w16(ERR_INT, ERR_CMD);
        Ok(())
    }

    /// Free words of the packet inbox.
    pub fn packet_room(&mut self) -> u16 {
        self.r16(BOX_VLEN) >> 8
    }

    /// Writes one packet of `kind` (CMD1_VOP, CMD1_EVT) for channel `ch`;
    /// the caller checked [`Chip::packet_room`] for `2 + (len + 1) / 2`
    /// words.
    pub fn packet_write(&mut self, kind: u16, ch: u16, bytes: &[u8]) {
        let words = bytes.len().div_ceil(2) as u16;
        let odd = if bytes.len() % 2 == 1 { CMD2_ODD } else { 0 };
        self.write_direct(BOX_VDATA, kind | ch);
        self.write_direct(BOX_VDATA, odd | words);
        for pair in bytes.chunks(2) {
            let w = u16::from(pair[0]) << 8 | u16::from(*pair.get(1).unwrap_or(&0));
            self.write_direct(BOX_VDATA, w);
        }
    }

    /// Reads one packet of the packet outbox into `buf`: CMD1 and the
    /// length, `None` with an empty outbox.  A packet longer than `buf`
    /// is read and dropped with a length of 0.
    pub fn packet_read(&mut self, buf: &mut [u8]) -> Result<Option<(u16, usize)>, Error> {
        if self.r16(BOX_VLEN) & 0xFF < 2 {
            return Ok(None);
        }
        let cmd1 = self.read_direct(BOX_VDATA);
        let cmd2 = self.read_direct(BOX_VDATA);
        let words = cmd2 & CMD2_LEN;
        self.poll(BOX_VLEN, CMD_TIMEOUT, |v| v & 0xFF >= words)?;
        let len = 2 * usize::from(words) - usize::from(cmd2 & CMD2_ODD != 0 && words > 0);
        let fits = len <= buf.len();
        for i in 0..usize::from(words) {
            let [hi, lo] = self.read_direct(BOX_VDATA).to_be_bytes();
            if fits {
                buf[2 * i] = hi;
                if 2 * i + 1 < len {
                    buf[2 * i + 1] = lo;
                }
            }
        }
        Ok(Some((cmd1, if fits { len } else { 0 })))
    }
}
