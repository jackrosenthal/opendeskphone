//! The Synopsys DWMAC1000 Ethernet controller, by polling, with normal
//! descriptors.

#![no_std]

use core::marker::PhantomData;
use core::ptr::{read_volatile, write_volatile};
use core::sync::atomic::{Ordering, fence};

use odp_boot0::Hal;
use smoltcp::phy::{Device, DeviceCapabilities, Medium, RxToken, TxToken};
use smoltcp::time::Instant;

// Offsets of the registers.
const CONFIG: usize = 0;
const MII_ADDRESS: usize = 0x10;
const MII_DATA: usize = 0x14;
const MAC_HIGH: usize = 0x40;
const MAC_LOW: usize = 0x44;
const BUS_MODE: usize = 0x1000;
const TX_POLL: usize = 0x1004;
const RX_POLL: usize = 0x1008;
const RX_RING: usize = 0x100c;
const TX_RING: usize = 0x1010;
const OPERATION: usize = 0x1018;

const BUSY: u32 = 1;
/// The receiver and the transmitter, of the DMA and of the MAC.
const DMA_ON: u32 = 1 << 13 | 1 << 1;
const MAC_ON: u32 = 1 << 3 | 1 << 2;

const RING: usize = 32;
const BUFFER: usize = 1600;
const FRAME: usize = 1514;

const OWN: u32 = 1 << 31;
// The flags of a received frame.
const ERROR: u32 = 1 << 15;
const WHOLE: u32 = 3 << 8;
// The flags of a frame to send.
const SEND_WHOLE: u32 = 3 << 29;
const END_OF_RING: u32 = 1 << 25;

/// One of the DMA's descriptors: the status, the length and flags, the
/// buffer, and an unused word.
type Descriptor = [u32; 4];

#[repr(C)]
struct Memory {
    rx: [Descriptor; RING],
    tx: [Descriptor; RING],
    rx_data: [[u8; BUFFER]; RING],
    tx_data: [[u8; BUFFER]; RING],
}

/// The bytes that the controller shares with the program.
pub const MEMORY_LEN: usize = size_of::<Memory>();

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Speed {
    Mbit100,
    Mbit1000,
}

/// A controller, whose clocks and pins the program has set up.
#[derive(Clone, Copy, Debug)]
pub struct Controller {
    base: usize,
    memory: usize,
    divisor: u32,
    speed: Speed,
}

fn last(i: usize) -> u32 {
    if i == RING - 1 { END_OF_RING } else { 0 }
}

impl Controller {
    /// `divisor` is the MDIO clock's, as in bits 5:2 of the MII address
    /// register.
    ///
    /// # Safety
    ///
    /// The registers of a DWMAC1000 are at `base`.  The [`MEMORY_LEN`] bytes
    /// at the physical address `memory` are mapped there, are not cached, and
    /// have no other user.  At most one [`Mac`] exists at a time.
    pub const unsafe fn new(base: usize, memory: usize, divisor: u32, speed: Speed) -> Self {
        Controller {
            base,
            memory,
            divisor,
            speed,
        }
    }

    fn read(&self, register: usize) -> u32 {
        // SAFETY: a register, by the promise to `new`.
        unsafe { read_volatile((self.base + register) as *const u32) }
    }

    fn write(&self, register: usize, value: u32) {
        // SAFETY: as in `read`.
        unsafe { write_volatile((self.base + register) as *mut u32, value) }
    }

    fn mdio<H: Hal>(&self, command: u32) {
        let done = || {
            let start = H::ticks();
            while self.read(MII_ADDRESS) & BUSY != 0 && H::since(start) < 10 * H::ticks_per_ms() {}
        };
        done();
        self.write(MII_ADDRESS, command | self.divisor << 2 | BUSY);
        done();
    }

    pub fn mdio_read<H: Hal>(&self, phy: u32, register: u32) -> u32 {
        self.mdio::<H>(phy << 11 | register << 6);
        self.read(MII_DATA) & 0xffff
    }

    pub fn mdio_write<H: Hal>(&self, phy: u32, register: u32, value: u32) {
        self.write(MII_DATA, value);
        self.mdio::<H>(phy << 11 | register << 6 | 1 << 1);
    }

    /// Ends the DMA.
    pub fn stop(&self) {
        self.write(OPERATION, self.read(OPERATION) & !DMA_ON);
        self.write(CONFIG, self.read(CONFIG) & !MAC_ON);
    }

    fn shared(&self) -> *mut Memory {
        self.memory as *mut Memory
    }
}

/// A running controller, full duplex.
pub struct Mac<H> {
    controller: Controller,
    hal: PhantomData<H>,
    rx: usize,
    tx: usize,
}

impl<H: Hal> Mac<H> {
    pub fn new(controller: Controller, address: [u8; 6]) -> Self {
        let memory = controller.shared();
        controller.write(BUS_MODE, 1);
        let start = H::ticks();
        // Lasts forever without the PHY's clock.
        while controller.read(BUS_MODE) & 1 != 0 && H::since(start) < 500 * H::ticks_per_ms() {}
        for i in 0..RING {
            // SAFETY: the DMA does not run yet, and nobody else uses the
            // memory.
            unsafe {
                let buffer = |data: *const [u8; BUFFER]| data as usize as u32;
                let rx = [
                    OWN,
                    (FRAME as u32 + 6) | last(i),
                    buffer(&raw const (*memory).rx_data[i]),
                    0,
                ];
                let tx = [0, last(i), buffer(&raw const (*memory).tx_data[i]), 0];
                write_volatile(&raw mut (*memory).rx[i], rx);
                write_volatile(&raw mut (*memory).tx[i], tx);
            }
        }
        fence(Ordering::SeqCst);
        // Bursts of 8, and fixed bursts, as in U-Boot.
        controller.write(BUS_MODE, 1 << 16 | 8 << 8);
        let ring = controller.memory;
        controller.write(RX_RING, ring as u32);
        controller.write(TX_RING, (ring + size_of::<[Descriptor; RING]>()) as u32);
        let [a, b, c, d, e, f] = address;
        controller.write(MAC_HIGH, u32::from_le_bytes([e, f, 0, 0]));
        controller.write(MAC_LOW, u32::from_le_bytes([a, b, c, d]));
        // Whole frames.
        controller.write(OPERATION, 1 << 25 | 1 << 21 | DMA_ON);
        let speed = match controller.speed {
            Speed::Mbit100 => 1 << 15 | 1 << 14,
            Speed::Mbit1000 => 0,
        };
        controller.write(CONFIG, controller.read(CONFIG) | speed | 1 << 11 | MAC_ON);
        Mac {
            controller,
            hal: PhantomData,
            rx: 0,
            tx: 0,
        }
    }
}

pub struct Received(Controller, usize);
pub struct Send<'a>(Controller, &'a mut usize);

impl RxToken for Received {
    fn consume<R, F: FnOnce(&[u8]) -> R>(self, f: F) -> R {
        let memory = self.0.shared();
        // SAFETY: the DMA has given the buffer back until `OWN` is set.
        unsafe {
            let descriptor = &raw mut (*memory).rx[self.1];
            let status = read_volatile(&raw const (*descriptor)[0]);
            // The length counts the CRC.  A broken frame becomes an empty
            // one.
            let len = match status & (ERROR | WHOLE) {
                WHOLE => ((status >> 16 & 0x3fff) as usize)
                    .saturating_sub(4)
                    .min(FRAME),
                _ => 0,
            };
            let result = f(&(&(*memory).rx_data[self.1])[..len]);
            fence(Ordering::SeqCst);
            write_volatile(&raw mut (*descriptor)[0], OWN);
            self.0.write(RX_POLL, 1);
            result
        }
    }
}

impl TxToken for Send<'_> {
    fn consume<R, F: FnOnce(&mut [u8]) -> R>(self, len: usize, f: F) -> R {
        let memory = self.0.shared();
        let i = *self.1;
        // SAFETY: the DMA has given the buffer back until `OWN` is set.
        unsafe {
            let result = f(&mut (&mut (*memory).tx_data[i])[..len]);
            let descriptor = &raw mut (*memory).tx[i];
            write_volatile(&raw mut (*descriptor)[1], SEND_WHOLE | last(i) | len as u32);
            fence(Ordering::SeqCst);
            write_volatile(&raw mut (*descriptor)[0], OWN);
            fence(Ordering::SeqCst);
            self.0.write(TX_POLL, 1);
            *self.1 = (i + 1) % RING;
            result
        }
    }
}

impl<H: Hal> Device for Mac<H> {
    type RxToken<'a>
        = Received
    where
        H: 'a;
    type TxToken<'a>
        = Send<'a>
    where
        H: 'a;

    fn receive(&mut self, _: Instant) -> Option<(Received, Send<'_>)> {
        // SAFETY: reads a word that only the DMA writes.
        let status =
            unsafe { read_volatile(&raw const (*self.controller.shared()).rx[self.rx][0]) };
        if status & OWN != 0 {
            return None;
        }
        self.transmit(Instant::ZERO)?;
        let i = self.rx;
        self.rx = (i + 1) % RING;
        Some((
            Received(self.controller, i),
            Send(self.controller, &mut self.tx),
        ))
    }

    fn transmit(&mut self, _: Instant) -> Option<Send<'_>> {
        // SAFETY: as in `receive`.
        let status =
            unsafe { read_volatile(&raw const (*self.controller.shared()).tx[self.tx][0]) };
        (status & OWN == 0).then_some(Send(self.controller, &mut self.tx))
    }

    fn capabilities(&self) -> DeviceCapabilities {
        let mut capabilities = DeviceCapabilities::default();
        capabilities.medium = Medium::Ethernet;
        capabilities.max_transmission_unit = FRAME;
        capabilities
    }
}
