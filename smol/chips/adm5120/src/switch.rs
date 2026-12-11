//! The built-in switch and its CPU port DMA as one smoltcp Ethernet
//! device.
//!
//! One port-based VLAN group holds the chosen PHY ports and the CPU port,
//! so the switch bridges those ports in hardware and the CPU is one host on
//! the bridge.  Only the low-priority rings carry frames; the
//! high-priority ring registers point at idle descriptors.  Rings and
//! buffers live in the linker script's DMA region and are accessed through
//! KSEG1.

use core::future::poll_fn;
use core::marker::PhantomData;
use core::ptr::{read_volatile, write_volatile};
use core::sync::atomic::{AtomicBool, Ordering, compiler_fence};
use core::task::Poll;

use embassy_sync::waitqueue::AtomicWaker;
use smoltcp::phy::{self, Device, DeviceCapabilities, Medium};
use smoltcp::time::Instant;

use crate::{intc, regs, timer};

const PHY_STATUS: usize = regs::SWITCH + 0x14;
const CPUP_CONF: usize = regs::SWITCH + 0x24;
const PORT_CONF0: usize = regs::SWITCH + 0x28;
const VLAN_G1: usize = regs::SWITCH + 0x40;
const VLAN_G2: usize = regs::SWITCH + 0x44;
const SEND_TRIG: usize = regs::SWITCH + 0x48;
const MAC_WT0: usize = regs::SWITCH + 0x58;
const MAC_WT1: usize = regs::SWITCH + 0x5C;
const PHY_CNTL2: usize = regs::SWITCH + 0x7C;
const PHY_CNTL3: usize = regs::SWITCH + 0x80;
const PRI_CNTL: usize = regs::SWITCH + 0x84;
const VLAN_PRI: usize = regs::SWITCH + 0x88;
const TOS_EN: usize = regs::SWITCH + 0x8C;
const INT_STATUS: usize = regs::SWITCH + 0xB0;
const INT_MASK: usize = regs::SWITCH + 0xB4;
const SHDA: usize = regs::SWITCH + 0xD0;
const SLDA: usize = regs::SWITCH + 0xD4;
const RHDA: usize = regs::SWITCH + 0xD8;
const RLDA: usize = regs::SWITCH + 0xDC;

const CPUP_CONF_DCPUP: u32 = 1 << 0;
const CPUP_CONF_CRCP: u32 = 1 << 1;
const CPUP_CONF_DUNP_SHIFT: u32 = 9;
const CPUP_CONF_DMCP_SHIFT: u32 = 16;
const PORT_CONF0_DP: u32 = 0x3F;
const PORT_CONF0_EMCP: u32 = 0x3F << 8;
const PORT_CONF0_BP: u32 = 0x3F << 16;
const PHY_CNTL2_ANE: u32 = 0x1F;
const PHY_CNTL2_NORMAL: u32 = 0x1F << 20;
const PHY_CNTL3_FXE_SHIFT: u32 = 17;
const MAC_WT0_MAWC: u32 = 1 << 0;
const MAC_WT0_MWD: u32 = 1 << 1;
const MAC_WT0_WVE: u32 = 1 << 6;
const MAC_WT0_WAF_STATIC: u32 = 7 << 13;
const INT_SLD: u32 = 1 << 1;
const INT_RLD: u32 = 1 << 3;
const INT_LDF: u32 = 1 << 5;
const INT_PSC: u32 = 1 << 18;
const INT_ALL: u32 = 0x01FD_EFFF;
const INT_DATA: u32 = INT_SLD | INT_RLD | INT_LDF;

const DESC_OWN: u32 = 1 << 31;
const DESC_EOR: u32 = 1 << 28;
const DESC_ADDR: u32 = 0x01FF_FFFF;
const CPU_PORT: u32 = 6;

const RX_DESCS: usize = 64;
const TX_DESCS: usize = 32;
const BUF_LEN: usize = 1536;
const DESCS_BYTES: usize = 0x800;
const RX_BUFS: usize = DESCS_BYTES;
const TX_BUFS: usize = RX_BUFS + RX_DESCS * BUF_LEN;
/// Bytes of the linker script's DMA region that the rings use.
pub const DMA_BYTES: usize = TX_BUFS + TX_DESCS * BUF_LEN;
const MTU: usize = 1514;

#[repr(C)]
struct Desc {
    buf1: u32,
    buf2: u32,
    buflen: u32,
    misc: u32,
}

unsafe extern "C" {
    static __dma_start: u8;
    static __dma_end: u8;
}

fn dma_base() -> usize {
    (&raw const __dma_start as usize & 0x1FFF_FFFF) | 0xA000_0000
}

fn phys(kseg1: usize) -> u32 {
    kseg1 as u32 & 0x1FFF_FFFF
}

fn desc(i: usize) -> *mut Desc {
    (dma_base() + 16 * i) as *mut Desc
}

fn rx_desc(i: usize) -> *mut Desc {
    desc(i)
}

fn tx_desc(i: usize) -> *mut Desc {
    desc(RX_DESCS + i)
}

fn idle_rx() -> *mut Desc {
    desc(RX_DESCS + TX_DESCS)
}

fn idle_tx() -> *mut Desc {
    desc(RX_DESCS + TX_DESCS + 1)
}

fn rx_buf(i: usize) -> usize {
    dma_base() + RX_BUFS + i * BUF_LEN
}

fn tx_buf(i: usize) -> usize {
    dma_base() + TX_BUFS + i * BUF_LEN
}

fn barrier() {
    compiler_fence(Ordering::SeqCst);
    unsafe { core::arch::asm!("sync", options(nostack)) };
}

/// Stops the CPU port, every PHY port, and the switch interrupts, then
/// waits for DMA in flight.
pub(crate) fn quiesce() {
    regs::write(INT_MASK, INT_ALL);
    regs::modify(CPUP_CONF, |v| v | CPUP_CONF_DCPUP);
    regs::modify(PORT_CONF0, |v| v | PORT_CONF0_DP);
    timer::delay_us(10_000);
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Link {
    pub speed_100: bool,
    pub full_duplex: bool,
}

/// The link state of PHY port `port`.
pub fn link(port: u8) -> Option<Link> {
    let s = regs::read(PHY_STATUS);
    (s & 1 << port != 0).then_some(Link {
        speed_100: s & 1 << (8 + port) != 0,
        full_duplex: s & 1 << (16 + port) != 0,
    })
}

static WAKER: AtomicWaker = AtomicWaker::new();
static FIRED: AtomicBool = AtomicBool::new(false);

fn isr() {
    let status = regs::read(INT_STATUS) & !regs::read(INT_MASK);
    if status & INT_DATA != 0 {
        // Masked until the net task waits again.
        regs::modify(INT_MASK, |v| v | INT_DATA);
    }
    regs::write(INT_STATUS, status);
    if status != 0 {
        FIRED.store(true, Ordering::Release);
        WAKER.wake();
    }
}

/// Resolves when a frame arrives, a transmit completes, the receive ring
/// fills, or a port's link changes.
pub async fn wait_irq() {
    poll_fn(|cx| {
        WAKER.register(cx.waker());
        if FIRED.swap(false, Ordering::Acquire) {
            return Poll::Ready(());
        }
        critical_section::with(|_| regs::modify(INT_MASK, |v| v & !INT_DATA));
        Poll::Pending
    })
    .await
}

/// The switch's Ethernet device.  Create one with [`Switch::new`].
pub struct Switch {
    rx_next: usize,
    tx_head: usize,
    tx_tail: usize,
}

impl Switch {
    /// Bridges `ports` (a PHY port bitmask) with the CPU port in VLAN
    /// group 0, programs `mac` as a static address-table entry, and starts
    /// DMA.  Broadcast and multicast from the ports reach the CPU; unknown
    /// unicast does not.
    ///
    /// # Safety
    ///
    /// Call once; the linker script's DMA region must be unused otherwise.
    pub unsafe fn new(mac: [u8; 6], ports: u8) -> Self {
        let dma_len = &raw const __dma_end as usize - &raw const __dma_start as usize;
        assert!(dma_len >= DMA_BYTES, "DMA region too small");
        quiesce();
        let ports = ports as u32 & 0x1F;

        regs::write(
            CPUP_CONF,
            CPUP_CONF_DCPUP
                | CPUP_CONF_CRCP
                | 0x3F << CPUP_CONF_DUNP_SHIFT
                | 0x3F << CPUP_CONF_DMCP_SHIFT,
        );
        regs::write(PORT_CONF0, PORT_CONF0_DP | PORT_CONF0_EMCP | PORT_CONF0_BP);
        regs::modify(PHY_CNTL2, |v| v | PHY_CNTL2_ANE | PHY_CNTL2_NORMAL);
        // Unused PHYs stay in fiber mode, which keeps their copper link
        // down.
        regs::modify(PHY_CNTL3, |v| {
            (v & !(0x1F << PHY_CNTL3_FXE_SHIFT)) | (!ports & 0x1F) << PHY_CNTL3_FXE_SHIFT
        });
        regs::write(PRI_CNTL, 0);
        regs::write(VLAN_PRI, 0);
        regs::write(TOS_EN, 0);
        regs::write(INT_STATUS, INT_ALL);

        unsafe {
            for i in 0..RX_DESCS {
                arm_rx(i);
            }
            for i in 0..TX_DESCS {
                write_volatile(
                    tx_desc(i),
                    Desc {
                        buf1: if i == TX_DESCS - 1 { DESC_EOR } else { 0 },
                        buf2: 0,
                        buflen: 0,
                        misc: 0,
                    },
                );
            }
            write_volatile(
                idle_rx(),
                Desc {
                    buf1: DESC_EOR,
                    buf2: 0,
                    buflen: 0,
                    misc: 0,
                },
            );
            write_volatile(
                idle_tx(),
                Desc {
                    buf1: DESC_EOR,
                    buf2: 0,
                    buflen: 0,
                    misc: 0,
                },
            );
        }
        barrier();
        regs::write(SHDA, phys(idle_tx() as usize));
        regs::write(SLDA, phys(tx_desc(0) as usize));
        regs::write(RHDA, phys(idle_rx() as usize));
        regs::write(RLDA, phys(rx_desc(0) as usize));

        write_mac(0, mac);
        regs::write(VLAN_G1, ports | 1 << CPU_PORT);
        regs::write(VLAN_G2, 0);

        // Multicast (and broadcast) from the bridged ports to the CPU.
        regs::modify(CPUP_CONF, |v| v & !(ports << CPUP_CONF_DMCP_SHIFT));
        regs::modify(PORT_CONF0, |v| v & !ports);
        regs::modify(CPUP_CONF, |v| v & !CPUP_CONF_DCPUP);

        intc::set_handler(intc::SWITCH, isr);
        regs::write(INT_MASK, INT_ALL & !(INT_DATA | INT_PSC));
        intc::enable(intc::SWITCH);
        Switch {
            rx_next: 0,
            tx_head: 0,
            tx_tail: 0,
        }
    }

    fn rx_ready(&self) -> bool {
        unsafe { read_volatile(&raw const (*rx_desc(self.rx_next)).buf1) & DESC_OWN == 0 }
    }

    fn tx_reclaim(&mut self) {
        while self.tx_tail != self.tx_head {
            let d = tx_desc(self.tx_tail % TX_DESCS);
            if unsafe { read_volatile(&raw const (*d).buf1) } & DESC_OWN != 0 {
                break;
            }
            self.tx_tail = self.tx_tail.wrapping_add(1);
        }
    }

    fn tx_free(&mut self) -> bool {
        self.tx_reclaim();
        self.tx_head.wrapping_sub(self.tx_tail) < TX_DESCS
    }
}

fn write_mac(vlan: u32, mac: [u8; 6]) {
    regs::write(
        MAC_WT1,
        u32::from_le_bytes([mac[2], mac[3], mac[4], mac[5]]),
    );
    regs::write(
        MAC_WT0,
        (u16::from_le_bytes([mac[0], mac[1]]) as u32) << 16
            | MAC_WT0_WAF_STATIC
            | MAC_WT0_WVE
            | vlan << 3
            | MAC_WT0_MAWC,
    );
    let start = timer::now_ms();
    for _ in 0..1000 {
        if regs::read(MAC_WT0) & MAC_WT0_MWD != 0 {
            return;
        }
        timer::delay_us(1);
    }
    log::error!(
        "switch: address table write timed out after {} ms",
        timer::now_ms() - start
    );
}

unsafe fn arm_rx(i: usize) {
    let d = rx_desc(i);
    unsafe {
        write_volatile(&raw mut (*d).buf2, 0);
        write_volatile(&raw mut (*d).buflen, BUF_LEN as u32);
        write_volatile(&raw mut (*d).misc, 0);
        barrier();
        let eor = if i == RX_DESCS - 1 { DESC_EOR } else { 0 };
        write_volatile(
            &raw mut (*d).buf1,
            DESC_OWN | eor | (phys(rx_buf(i)) & DESC_ADDR),
        );
    }
}

// Both tokens of a receive borrow the device; the receive token touches
// only `rx_next` and the transmit token only `tx_head`, through the raw
// pointer.
pub struct RxToken<'a> {
    sw: *mut Switch,
    _p: PhantomData<&'a mut Switch>,
}

pub struct TxToken<'a> {
    sw: *mut Switch,
    _p: PhantomData<&'a mut Switch>,
}

impl phy::RxToken for RxToken<'_> {
    fn consume<R, F: FnOnce(&[u8]) -> R>(self, f: F) -> R {
        let i = unsafe { (*self.sw).rx_next };
        let misc = unsafe { read_volatile(&raw const (*rx_desc(i)).misc) };
        // The length includes the FCS.
        let len = (((misc >> 16) & 0x7FF) as usize).clamp(4, BUF_LEN) - 4;
        let frame = unsafe { core::slice::from_raw_parts(rx_buf(i) as *const u8, len) };
        let r = f(frame);
        unsafe { arm_rx(i) };
        unsafe { (*self.sw).rx_next = (i + 1) % RX_DESCS };
        r
    }
}

impl phy::TxToken for TxToken<'_> {
    fn consume<R, F: FnOnce(&mut [u8]) -> R>(self, len: usize, f: F) -> R {
        let i = unsafe { (*self.sw).tx_head } % TX_DESCS;
        let buf = unsafe { core::slice::from_raw_parts_mut(tx_buf(i) as *mut u8, BUF_LEN) };
        let len = len.min(MTU);
        let r = f(&mut buf[..len]);
        // Pad runts to the 60-byte minimum; the switch appends the FCS.
        let len = if len < 60 {
            buf[len..60].fill(0);
            60
        } else {
            len
        };
        let d = tx_desc(i);
        unsafe {
            write_volatile(&raw mut (*d).buf2, 0);
            write_volatile(&raw mut (*d).buflen, len as u32);
            write_volatile(&raw mut (*d).misc, (len as u32) << 16 | 1);
            barrier();
            let eor = if i == TX_DESCS - 1 { DESC_EOR } else { 0 };
            write_volatile(
                &raw mut (*d).buf1,
                DESC_OWN | eor | (phys(tx_buf(i)) & DESC_ADDR),
            );
        }
        barrier();
        unsafe { (*self.sw).tx_head = (*self.sw).tx_head.wrapping_add(1) };
        regs::write(SEND_TRIG, 1);
        r
    }
}

impl Device for Switch {
    type RxToken<'a> = RxToken<'a>;
    type TxToken<'a> = TxToken<'a>;

    fn receive(&mut self, _: Instant) -> Option<(RxToken<'_>, TxToken<'_>)> {
        if !self.rx_ready() || !self.tx_free() {
            return None;
        }
        let sw = self as *mut Switch;
        Some((
            RxToken {
                sw,
                _p: PhantomData,
            },
            TxToken {
                sw,
                _p: PhantomData,
            },
        ))
    }

    fn transmit(&mut self, _: Instant) -> Option<TxToken<'_>> {
        self.tx_free().then_some(TxToken {
            sw: self,
            _p: PhantomData,
        })
    }

    fn capabilities(&self) -> DeviceCapabilities {
        let mut caps = DeviceCapabilities::default();
        caps.medium = Medium::Ethernet;
        caps.max_transmission_unit = MTU;
        caps.max_burst_size = Some(TX_DESCS);
        caps
    }
}
