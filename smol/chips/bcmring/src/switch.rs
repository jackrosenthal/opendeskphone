//! The Ethernet switch, the FIFOs between the switch and the CPU, and the
//! DMA channels that serve the FIFOs.
//!
//! Only the LAN jack is in use: each frame carries a Broadcom tag with the
//! jack's port, in both directions, and the PC jack stays off.  The set-up
//! is that of Linux's `b53`, `b53-bcmring`, and `bcmring-enet`.

use core::ptr::{read_volatile, write_volatile};
use core::sync::atomic::{Ordering, fence};

use crate::chipc;
use crate::regs::{self, DMAC1, SWITCH, SWITCH_FIFO, SWITCH_WRAPPER};
use crate::timer;

const CONTROL: usize = SWITCH_WRAPPER;
const MII_ADDRESS: usize = SWITCH_WRAPPER + 0x08;
const MII_WRITE: usize = SWITCH_WRAPPER + 0x10;
const MII_READ: usize = SWITCH_WRAPPER + 0x18;
const MII_COMMAND: usize = SWITCH_WRAPPER + 0x20;
const CPU_SPEED: usize = SWITCH_WRAPPER + 0x90;

const READY: u32 = 1 << 23;
const LAN_PHY_DOWN: u32 = 1 << 15 | 1 << 13;
const PC_PHY_DOWN: u32 = 1 << 16 | 1 << 14;
const COMMAND_READ: u32 = 0x0E;
const COMMAND_WRITE: u32 = 0x0D;
const COMMAND_BUSY: u32 = 1 << 3;

const LAN: u32 = 0;
const PC: u32 = 1;
const CPU: u32 = 8;
/// The ports that exist.
const PORTS: u32 = 0x11F;

/// A register of the switch: the page and the number.
const fn register(page: usize, number: usize) -> usize {
    SWITCH + (page << 11) + (number << 3)
}

const fn port_control(port: u32) -> usize {
    register(0x00, port as usize)
}
const MODE: usize = register(0x00, 0x0B);
const CPU_OVERRIDE: usize = register(0x00, 0x0E);
const FORWARDING: usize = register(0x00, 0x21);
const UNICAST_FLOOD: usize = register(0x00, 0x32);
const MULTICAST_FLOOD: usize = register(0x00, 0x34);
const IP_MULTICAST_FLOOD: usize = register(0x00, 0x36);
const NO_LEARNING: usize = register(0x00, 0x3C);
const AGING: usize = register(0x00, 0x88);
const GLOBAL: usize = register(0x02, 0x00);
const TAGS: usize = register(0x02, 0x03);
const VLAN_COMMAND: usize = register(0x05, 0x80);
const VLAN_INDEX: usize = register(0x05, 0x81);
const VLAN_ENTRY: usize = register(0x05, 0x83);
const fn port_mask(port: u32) -> usize {
    register(0x31, port as usize * 2)
}
const VLAN_CONTROL0: usize = register(0x34, 0x00);
const VLAN_CONTROL1: usize = register(0x34, 0x01);
const VLAN_CONTROL3: usize = register(0x34, 0x03);
const VLAN_CONTROL4: usize = register(0x34, 0x05);
const VLAN_CONTROL5: usize = register(0x34, 0x06);
const fn default_vlan(port: u32) -> usize {
    register(0x34, 0x10 + port as usize * 2)
}
const LAN_EAP: usize = register(0x42, 0x20);

const PORT_OFF: u32 = 3;
const CPU_ON: u32 = 7 << 2;
const MANAGED: u32 = 1 << 0;
const FORWARD: u32 = 1 << 1;
/// 1000 Mbit/s, full duplex, and the link, in place of the port's own
/// state.
const CPU_LINK: u32 = 1 << 7 | 2 << 2 | 1 << 1 | 1 << 0;
const START: u32 = 1 << 7;
const VLAN_WRITE: u32 = 0;
const VLAN_CLEAR: u32 = 2;
/// The 802.1X block's mode in which all that comes in goes to the CPU.
const EAP_TO_CPU: u32 = 3 << 19;

const RX_CONFIG: usize = SWITCH_FIFO + 0x08;
const RX_STATUS: usize = SWITCH_FIFO + 0x10;
const RX_DATA: usize = SWITCH_FIFO + 0x8000;
const TX_CONFIG: usize = SWITCH_FIFO + 0x1_0000;
const TX_CONTROL: usize = SWITCH_FIFO + 0x1_0008;
const TX_STATUS: usize = SWITCH_FIFO + 0x1_0010;
const TX_DATA: usize = SWITCH_FIFO + 0x1_8000;

const RX_CONFIG_STOCK: u32 = 0x9004_0010;
const TX_CONFIG_STOCK: u32 = 0x9000_0013;

const fn channel(n: usize, register: usize) -> usize {
    DMAC1 + n * 0x58 + register
}
const LIST: usize = 0x10;
const CONTROL_LOW: usize = 0x18;
const CONTROL_HIGH: usize = 0x1C;
const RX_STATUS_FROM: usize = 0x30;
const TX_STATUS_FROM: usize = 0x38;
const CONFIG_LOW: usize = 0x40;
const CONFIG_HIGH: usize = 0x44;
const INT_MASKS: [usize; 5] = [0x310, 0x318, 0x320, 0x328, 0x330];
const INT_CLEARS: [usize; 5] = [0x338, 0x340, 0x348, 0x350, 0x358];
const DMA_ENABLE: usize = DMAC1 + 0x398;
const CHANNELS: usize = DMAC1 + 0x3A0;

const RX: usize = 2;
const TX: usize = 3;
const RX_LOW: u32 = 0x1A40_8036;
const TX_LOW: u32 = 0x1890_1036;
/// In the lists only.  The controller's interrupts are masked.
const INTERRUPT: u32 = 1 << 0;
const PRIORITY: u32 = 0xE0;
const RX_HIGH: u32 = 0x46;
const TX_HIGH: u32 = 0x826;
const DONE: u32 = 1 << 12;

const RING: usize = 64;
const BUFFER: usize = 2048;
const CRC: usize = 4;
const TAG: usize = 4;
/// Where the tag goes: after the two addresses.
const TAG_AT: usize = 12;
/// The largest frame, without the CRC.
pub const FRAME: usize = 1514;
/// The smallest frame, without the CRC.
const FRAME_MIN: usize = 60;

const READY_MS: u32 = 50;
const MII_MS: u32 = 10;
const SEND_MS: u32 = 10;

/// An item of a list for the DMA controller.
#[repr(C, align(32))]
struct Item {
    from: u32,
    to: u32,
    next: u32,
    low: u32,
    high: u32,
    rx_status: u32,
    tx_status: u32,
    unused: u32,
}

/// What the DMA controller reads and writes.
#[repr(C, align(32))]
pub struct Memory {
    rx: [Item; RING],
    tx: [Item; 2],
    tx_control: [u32; 2],
    rx_data: [[u8; BUFFER]; RING],
    tx_data: [u8; BUFFER],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    /// The switch does not come out of reset.
    NotReady,
    /// The LAN jack's PHY does not answer.
    Phy,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Speed {
    M10,
    M100,
    M1000,
}

pub struct Switch {
    memory: *mut Memory,
    next: usize,
    gigabit: bool,
    link: Option<Speed>,
}

impl Switch {
    /// Sets the switch up and starts to receive.  `gigabit` is for boards
    /// whose LAN jack takes 1000 Mbit/s.
    ///
    /// # Safety
    ///
    /// `memory` must be DDR that is not cached and that nobody else uses
    /// until [`Switch::stop`].
    pub unsafe fn start(memory: *mut Memory, gigabit: bool) -> Result<Switch, Error> {
        quiesce();
        chipc::bring_up_switch();
        timer::delay_us(2500);
        if !wait(READY_MS, || read(CONTROL) & READY != 0) {
            return Err(Error::NotReady);
        }
        set_up_switch();
        // SAFETY: the caller gives the memory, and the DMA is stopped.
        unsafe { set_up_dma(memory) };
        let mut switch = Switch {
            memory,
            next: 0,
            gigabit,
            link: None,
        };
        switch.set_up_phy()?;
        Ok(switch)
    }

    fn set_up_phy(&mut self) -> Result<(), Error> {
        let id = phy_read(2);
        if id == 0 || id == 0xFFFF {
            return Err(Error::Phy);
        }
        if self.gigabit {
            // No early wake of the DAC, which some link partners need.
            phy_write(0x17, 0x0F08);
            let v = phy_read(0x15);
            phy_write(0x15, v & !0x0200);
            phy_write(0x17, 0);
        }
        // Power down without a cable, and a lower speed for a bad cable.
        phy_write(0x1C, 0xA821);
        phy_write(0x18, 0x7007);
        let v = phy_read(0x18);
        phy_write(0x18, v | 0x8017);

        phy_write(4, 0x01E1);
        phy_write(9, if self.gigabit { 0x0200 } else { 0 });
        phy_write(0, 0x1200);
        Ok(())
    }

    /// The link of the LAN jack, whose speed the CPU's port follows from
    /// here on.
    pub fn link(&mut self) -> Option<Speed> {
        // The link bit stays 0 after a loss until read.
        phy_read(1);
        let state = phy_read(1);
        let link = (state & 1 << 2 != 0 && state & 1 << 5 != 0).then(|| {
            if self.gigabit && phy_read(10) & 1 << 11 != 0 {
                Speed::M1000
            } else if phy_read(4) & phy_read(5) & 0x0180 != 0 {
                Speed::M100
            } else {
                Speed::M10
            }
        });
        if link != self.link {
            self.link = link;
            let code = match link? {
                Speed::M10 => 2,
                Speed::M100 => 1,
                Speed::M1000 => 4,
            };
            modify(CPU_SPEED, 0x07, code);
        }
        link
    }

    /// Hands a received frame, without the tag and the CRC, to `f`.
    pub fn receive<R>(&mut self, f: impl FnOnce(&[u8]) -> R) -> Option<R> {
        let status = match self.received(self.next) {
            Some(status) => status,
            None => {
                self.next = self.resync()?;
                self.received(self.next)?
            }
        };
        let i = self.next;
        self.next = (i + 1) % RING;
        fence(Ordering::SeqCst);
        // SAFETY: the DMA is done with the buffer until the item is armed.
        let data = unsafe { &mut (*self.memory).rx_data[i] };
        let len = (status >> 13 & 0xFFFF) as usize;
        let result = (TAG_AT + TAG + CRC..=FRAME + TAG + CRC)
            .contains(&len)
            .then(|| {
                data.copy_within(..TAG_AT, TAG);
                f(&data[TAG..len - CRC])
            });
        // SAFETY: as above; the length, which arms the item, goes last.
        unsafe {
            let item = &raw mut (*self.memory).rx[i];
            write_volatile(&raw mut (*item).rx_status, 0);
            write_volatile(&raw mut (*item).tx_status, 0);
            fence(Ordering::SeqCst);
            write_volatile(&raw mut (*item).high, BUFFER as u32);
        }
        result
    }

    /// The status of a received frame in item `i`.
    fn received(&self, i: usize) -> Option<u32> {
        // SAFETY: words that only the DMA changes.
        let (status, high) = unsafe {
            let item = &raw const (*self.memory).rx[i];
            (
                read_volatile(&raw const (*item).rx_status),
                read_volatile(&raw const (*item).high),
            )
        };
        (status != 0 && high & DONE != 0).then_some(status)
    }

    /// The next item with a frame.  The DMA goes on around the ring when
    /// the CPU is late, and so may leave an armed item behind.
    fn resync(&self) -> Option<usize> {
        (1..RING)
            .map(|n| (self.next + n) % RING)
            .find(|&i| self.received(i).is_some())
    }

    /// Sends a frame of `len` bytes, at most [`FRAME`], that `f` writes.
    pub fn send<R>(&mut self, len: usize, f: impl FnOnce(&mut [u8]) -> R) -> R {
        if !wait(SEND_MS, || regs::read(CHANNELS) & 1 << TX == 0) {
            // The last frame is lost, like any other.
            regs::write(CHANNELS, 1 << (TX + 8));
        }
        let memory = self.memory;
        // SAFETY: the DMA is done with the last frame.
        let data = unsafe { &mut (*memory).tx_data };
        let result = f(&mut data[TAG..TAG + len]);
        data.copy_within(TAG..TAG + TAG_AT, 0);
        data[TAG_AT..TAG_AT + TAG].copy_from_slice(&[1 << 5, 0, 0, 1 << LAN]);
        // The switch makes the CRC, in place of the last bytes.
        let end = len.max(FRAME_MIN) + TAG + CRC;
        data[TAG + len..end].fill(0);
        let item = |from, to: usize, next, low, words: usize| Item {
            from,
            to: to as u32,
            next,
            low,
            high: words as u32,
            rx_status: 0,
            tx_status: 0,
            unused: 0,
        };
        // SAFETY: as above, and the list is not in use.
        let list = unsafe {
            let last = (end as u32 - 1) & 7;
            write_volatile(&raw mut (*memory).tx_control, [1 << 16 | last << 8, 0]);
            let control = &raw const (*memory).tx_control as u32;
            let data = &raw const (*memory).tx_data as u32;
            let [first, second] = [0, 1].map(|i| &raw mut (*memory).tx[i]);
            write_volatile(first, item(control, TX_CONTROL, second as u32, TX_LOW, 1));
            write_volatile(
                second,
                item(data, TX_DATA, 0, TX_LOW | INTERRUPT, end.div_ceil(8)),
            );
            first as u32
        };
        fence(Ordering::SeqCst);
        regs::write(channel(TX, LIST), list);
        regs::write(CHANNELS, 1 << (TX + 8) | 1 << TX);
        result
    }

    /// Ends the DMA, and holds the switch in reset.
    pub fn stop(self) {
        quiesce();
        regs::write(DMA_ENABLE, 0);
        chipc::reset_switch();
    }
}

/// Stops the DMA controller, which may run from an earlier program.
fn quiesce() {
    chipc::open_dmac1();
    regs::write(DMA_ENABLE, 1);
    regs::write(CHANNELS, 0xFF00);
    for register in INT_MASKS {
        regs::write(DMAC1 + register, 0xFF00);
    }
    for register in INT_CLEARS {
        regs::write(DMAC1 + register, 0xFF);
    }
    wait(SEND_MS, || regs::read(CHANNELS) & 0xFF == 0);
}

/// # Safety
///
/// As for [`Switch::start`], with the DMA controller stopped.
unsafe fn set_up_dma(memory: *mut Memory) {
    for i in 0..RING {
        // SAFETY: in the caller's memory.
        unsafe {
            let item = Item {
                from: RX_DATA as u32,
                to: &raw const (*memory).rx_data[i] as u32,
                next: &raw const (*memory).rx[(i + 1) % RING] as u32,
                low: RX_LOW | INTERRUPT,
                high: BUFFER as u32,
                rx_status: 0,
                tx_status: 0,
                unused: 0,
            };
            write_volatile(&raw mut (*memory).rx[i], item);
        }
    }
    regs::write(RX_CONFIG, RX_CONFIG_STOCK);
    set_up_channel(RX, RX_LOW, RX_HIGH, RX_STATUS as u32, 0);
    regs::write(TX_CONFIG, TX_CONFIG_STOCK);
    set_up_channel(TX, TX_LOW, TX_HIGH, 0, TX_STATUS as u32);
    fence(Ordering::SeqCst);
    // SAFETY: takes an address only.
    let list = unsafe { &raw const (*memory).rx[0] };
    regs::write(channel(RX, LIST), list as u32);
    regs::write(CHANNELS, 1 << (RX + 8) | 1 << RX);
}

fn set_up_channel(n: usize, low: u32, high: u32, rx_status: u32, tx_status: u32) {
    regs::write(channel(n, CONTROL_LOW), low);
    regs::write(channel(n, CONTROL_HIGH), 0);
    regs::write(channel(n, CONFIG_LOW), PRIORITY);
    regs::write(channel(n, CONFIG_HIGH), high);
    regs::write(channel(n, RX_STATUS_FROM), rx_status);
    regs::write(channel(n, TX_STATUS_FROM), tx_status);
}

fn set_up_switch() {
    // Frames from the CPU have no valid CRC.
    modify(VLAN_CONTROL5, 0, 1 << 0);
    modify(MODE, MANAGED | FORWARD, 0);
    regs::write(AGING, START | 1 << 1 | 1 << 0);
    wait(READY_MS, || read(AGING) & START == 0);
    regs::write(AGING, 1 << 1);

    // One VLAN, 0, of all ports, without tags and checks.
    vlan_command(VLAN_CLEAR);
    modify(VLAN_CONTROL0, 0, 1 << 7 | 1 << 6 | 1 << 5);
    modify(VLAN_CONTROL1, 1 << 2, 1 << 3);
    regs::write(VLAN_CONTROL3, 0);
    modify(VLAN_CONTROL4, 3 << 6, 2 << 6);
    modify(VLAN_CONTROL5, 1 << 3 | 1 << 2, 0);
    for port in (0..=CPU).filter(|port| PORTS & 1 << port != 0) {
        regs::write(default_vlan(port), 0);
    }
    regs::write(VLAN_INDEX, 0);
    regs::write(VLAN_ENTRY, PORTS << 9 | PORTS);
    vlan_command(VLAN_WRITE);

    modify(FORWARDING, 0, 1 << 7 | 1 << 6 | 1 << 0);
    for register in [
        UNICAST_FLOOD,
        MULTICAST_FLOOD,
        IP_MULTICAST_FLOOD,
        NO_LEARNING,
    ] {
        modify(register, 0, 1 << LAN | 1 << CPU);
    }
    for port in PC..CPU {
        modify(port_control(port), 0, PORT_OFF);
    }
    modify(CONTROL, LAN_PHY_DOWN, PC_PHY_DOWN);
    regs::write(port_mask(LAN), 1 << LAN | 1 << CPU);
    modify(port_mask(CPU), 0, 1 << CPU);
    regs::write(LAN_EAP, 0);
    regs::write(LAN_EAP + 4, EAP_TO_CPU);

    // Tags on the CPU's port, which is the port for management.
    modify(GLOBAL, 3 << 6 | 1 << 5 | 1 << 0, 1 << 7 | 1 << 1);
    modify(TAGS, 0, 1 << 0);
    regs::write(CPU_OVERRIDE, CPU_LINK);
    modify(CPU_SPEED, 7 << 4, 4 << 4);
    regs::write(port_control(CPU), CPU_ON);
    regs::write(port_control(LAN), 0);
    modify(MODE, 0, MANAGED | FORWARD);
}

fn vlan_command(command: u32) {
    regs::write(VLAN_COMMAND, START | command);
    wait(READY_MS, || read(VLAN_COMMAND) & START == 0);
}

fn read(register: usize) -> u32 {
    chipc::settle_switch();
    regs::read(register)
}

fn modify(register: usize, clear: u32, set: u32) {
    regs::write(register, read(register) & !clear | set);
}

/// Whether `done` came true in `ms`.
fn wait(ms: u32, done: impl Fn() -> bool) -> bool {
    let start = timer::ticks();
    while !done() {
        if timer::since(start) > ms * timer::TICKS_PER_MS {
            return false;
        }
    }
    true
}

fn mii(register: u32, command: u32) {
    regs::write(MII_ADDRESS, (0x10 + LAN) << 8 | register << 1);
    regs::write(MII_COMMAND, command);
    wait(MII_MS, || read(MII_COMMAND) & COMMAND_BUSY == 0);
}

fn phy_read(register: u32) -> u32 {
    mii(register, COMMAND_READ);
    read(MII_READ) & 0xFFFF
}

fn phy_write(register: u32, value: u32) {
    regs::write(MII_WRITE, value);
    mii(register, COMMAND_WRITE);
}
