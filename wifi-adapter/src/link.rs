//! The phone link: the port, and the queues between it and the other
//! tasks.  The protocol itself is `opendeskphone_espwifi::adapter`, which
//! knows nothing of the chip.

use core::cell::{Cell, RefCell};
use core::convert::Infallible;
use core::time::Duration;

use embassy_futures::select::{Either, Either4, select, select4};
use embassy_sync::blocking_mutex::Mutex;
use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex as Cs;
use embassy_sync::channel::Channel;
use embassy_sync::signal::Signal;
use embassy_time::{Instant, Timer};
use embedded_io_async::{Read, Write};
use heapless::Vec;
use opendeskphone_espwifi::adapter::{Action, BootWatch, Link, Received};
use opendeskphone_espwifi::{
    AdapterHello, Decoder, Join, MAX_ENCODED, MAX_ETHERNET, MAX_FRAME, ScanResult, Security,
    Status, ToAdapter, ToHost, UPDATE_CHUNK, UpdateStatus, channel,
};

/// The frames of each channel the phone may send before it hears that
/// they were handled.
const WIFI_SLOTS: usize = 4;
const ETHERNET_SLOTS: usize = 8;
/// One, so that no frame of an image is on the wire while the flash, which
/// stops the CPU, is written.
const UPDATE_SLOTS: usize = 1;
const QUEUE: usize = 8;

#[cfg(feature = "link-uart")]
const MAX_BAUD: u32 = 5_000_000;

#[cfg(feature = "link-uart")]
use opendeskphone_espwifi::INITIAL_BAUD;

pub type Packet = Vec<u8, MAX_ETHERNET>;

pub enum Command {
    Scan { id: u8, ssid: Vec<u8, 32> },
    Join(JoinCommand),
    Leave { id: u8 },
}

pub struct JoinCommand {
    pub id: u8,
    pub ssid: Vec<u8, 32>,
    pub security: Security,
    pub passphrase: Vec<u8, 64>,
    pub hidden: bool,
    pub bssid: Option<[u8; 6]>,
    pub freq_mhz: u16,
}

// The queue holds one, in static memory.
#[allow(clippy::large_enum_variant)]
pub enum UpdateCommand {
    Begin {
        size: u32,
        sha256: [u8; 32],
    },
    Data {
        offset: u32,
        data: Vec<u8, UPDATE_CHUNK>,
    },
    End,
}

pub enum WifiOut {
    ScanResult {
        id: u8,
        bssid: [u8; 6],
        rssi: i8,
        freq_mhz: u16,
        security: Security,
        ssid: Vec<u8, 32>,
    },
    Status(Status),
}

/// Commands from the phone.  Each holds a credit until [`release`].
pub static COMMANDS: Channel<Cs, Command, WIFI_SLOTS> = Channel::new();
/// Ethernet frames from the phone.  Each holds a credit until [`release`].
pub static ETHERNET_IN: Channel<Cs, Packet, ETHERNET_SLOTS> = Channel::new();
/// To the phone, ahead of Ethernet frames; dropped while there is no
/// session.
pub static WIFI_OUT: Channel<Cs, WifiOut, QUEUE> = Channel::new();
/// Ethernet frames to the phone; dropped while there is no session.
pub static ETHERNET_OUT: Channel<Cs, Packet, QUEUE> = Channel::new();
/// Update frames from the phone.  Each holds a credit until [`release`].
pub static UPDATES: Channel<Cs, UpdateCommand, UPDATE_SLOTS> = Channel::new();
/// A session started or ended.
pub static RESET: Signal<Cs, ()> = Signal::new();
/// A session started (true) or ended, for the updater.
pub static SESSION: Signal<Cs, bool> = Signal::new();

/// Releases of the Wi-Fi, Ethernet, and update channels not yet given to
/// the link.
static RELEASED: Mutex<Cs, Cell<[u16; 3]>> = Mutex::new(Cell::new([0; 3]));
static UPDATE_STATUS: Signal<Cs, UpdateStatus> = Signal::new();
static WAKE: Signal<Cs, ()> = Signal::new();

const RELEASABLE: [u8; 3] = [channel::WIFI, channel::ETHERNET, channel::UPDATE];

/// A frame from [`COMMANDS`], [`ETHERNET_IN`], or [`UPDATES`] was handled.
pub fn release(ch: u8) {
    let Some(i) = RELEASABLE.iter().position(|&c| c == ch) else {
        return;
    };
    RELEASED.lock(|r| {
        let mut v = r.get();
        v[i] = v[i].saturating_add(1);
        r.set(v);
    });
    WAKE.signal(());
}

fn now() -> Duration {
    Duration::from_micros(Instant::now().as_micros())
}

fn instant(d: Duration) -> Instant {
    Instant::from_micros(d.as_micros() as u64)
}

impl Command {
    fn from_frame(msg: &ToAdapter<'_>) -> Option<Command> {
        let short = |b: &[u8]| Vec::from_slice(b).ok();
        Some(match *msg {
            ToAdapter::Scan { id, ssid } => Command::Scan {
                id,
                ssid: short(ssid)?,
            },
            ToAdapter::Join(Join {
                id,
                ssid,
                security,
                passphrase,
                hidden,
                bssid,
                freq_mhz,
            }) => Command::Join(JoinCommand {
                id,
                ssid: short(ssid)?,
                security,
                passphrase: Vec::from_slice(passphrase).ok()?,
                hidden,
                bssid,
                freq_mhz,
            }),
            ToAdapter::Leave { id } => Command::Leave { id },
            _ => return None,
        })
    }
}

/// The updater's answer, to send in place of any not yet sent.
pub fn report(s: UpdateStatus) {
    UPDATE_STATUS.signal(s);
    WAKE.signal(());
}

impl UpdateCommand {
    fn from_frame(msg: &ToAdapter<'_>) -> Option<UpdateCommand> {
        Some(match *msg {
            ToAdapter::UpdateBegin { size, sha256 } => UpdateCommand::Begin { size, sha256 },
            ToAdapter::UpdateData { offset, data } => UpdateCommand::Data {
                offset,
                data: Vec::from_slice(data).ok()?,
            },
            ToAdapter::UpdateEnd => UpdateCommand::End,
            _ => return None,
        })
    }
}

/// Drop everything queued between the phone and the other tasks.
fn clear(started: bool) {
    COMMANDS.clear();
    ETHERNET_IN.clear();
    UPDATES.clear();
    WIFI_OUT.clear();
    ETHERNET_OUT.clear();
    UPDATE_STATUS.reset();
    RELEASED.lock(|r| r.set([0; 3]));
    RESET.signal(());
    SESSION.signal(started);
}

fn on_received(link: &mut Link, r: Received<'_>) {
    match r {
        Received::Nothing => {}
        Received::Started { .. } => {
            log::info!("phone link: session started at {} baud", link.baud());
            clear(true);
        }
        Received::Wifi(m) => {
            if !Command::from_frame(&m).is_some_and(|c| COMMANDS.try_send(c).is_ok()) {
                link.release(channel::WIFI);
            }
        }
        Received::Ethernet(e) => {
            if !Packet::from_slice(e).is_ok_and(|p| ETHERNET_IN.try_send(p).is_ok()) {
                link.release(channel::ETHERNET);
            }
        }
        Received::Update(m) => {
            if !UpdateCommand::from_frame(&m).is_some_and(|c| UPDATES.try_send(c).is_ok()) {
                link.release(channel::UPDATE);
            }
        }
    }
}

/// `line_error` says which of the port's errors are framing errors or
/// glitches ([`Link::line_error`]).
async fn receive<R: Read>(
    rx: &mut R,
    link: &RefCell<Link>,
    line_error: fn(&R::Error) -> bool,
) -> Infallible {
    let mut decoder = Decoder::<MAX_FRAME>::new();
    let mut boot = BootWatch::default();
    let mut buf = [0u8; 128];
    loop {
        let n = match rx.read(&mut buf).await {
            Ok(n) => n,
            Err(e) => {
                decoder.reset();
                if line_error(&e) {
                    link.borrow_mut().line_error(now());
                    WAKE.signal(());
                }
                continue;
            }
        };
        if let Some(b) = boot.feed(&buf[..n]) {
            log::info!("phone link: the phone's bootloader: {b:?}");
            link.borrow_mut().boot(b, now());
            WAKE.signal(());
        }
        for &b in &buf[..n] {
            if let Some(Ok(f)) = decoder.feed(b) {
                let mut l = link.borrow_mut();
                let r = l.on_frame(&f, now());
                on_received(&mut l, r);
                WAKE.signal(());
            }
        }
    }
}

fn encode_wifi(link: &mut Link, m: &WifiOut, out: &mut [u8]) -> usize {
    match m {
        WifiOut::ScanResult {
            id,
            bssid,
            rssi,
            freq_mhz,
            security,
            ssid,
        } => link.encode(
            &ToHost::ScanResult(ScanResult {
                id: *id,
                bssid: *bssid,
                rssi: *rssi,
                freq_mhz: *freq_mhz,
                security: *security,
                ssid,
            }),
            now(),
            out,
        ),
        WifiOut::Status(s) => link.encode(&ToHost::Status(*s), now(), out),
    }
}

/// Returns the rate to change to, and whether it is on probation.
async fn transmit(tx: &mut impl Write, link: &RefCell<Link>) -> (u32, bool) {
    let mut out = [0u8; MAX_ENCODED];
    let mut wifi: Option<WifiOut> = None;
    let mut ethernet: Option<Packet> = None;
    let mut update: Option<UpdateStatus> = None;
    loop {
        let action = {
            let mut l = link.borrow_mut();
            let released = RELEASED.lock(|r| r.replace([0; 3]));
            for (&ch, &n) in RELEASABLE.iter().zip(&released) {
                for _ in 0..n {
                    l.release(ch);
                }
            }
            l.poll(now(), &mut out)
        };
        let at = match action {
            Action::Send(n) => {
                let _ = tx.write_all(&out[..n]).await;
                continue;
            }
            Action::SendAndSwitch(n, baud) => {
                let _ = tx.write_all(&out[..n]).await;
                let _ = tx.flush().await;
                return (baud, true);
            }
            Action::Switch(baud) => {
                let _ = tx.flush().await;
                return (baud, false);
            }
            Action::Ended => {
                log::info!("phone link: session ended");
                wifi = None;
                ethernet = None;
                update = None;
                clear(false);
                continue;
            }
            Action::Idle(at) => at,
        };
        // The Wi-Fi and update channels go first, so that a command's
        // answer waits for one Ethernet frame at most.
        let n = {
            let mut l = link.borrow_mut();
            if !l.session() {
                wifi = None;
                ethernet = None;
                update = None;
                WIFI_OUT.clear();
                ETHERNET_OUT.clear();
                UPDATE_STATUS.reset();
                None
            } else {
                if wifi.is_none() {
                    wifi = WIFI_OUT.try_receive().ok();
                }
                if ethernet.is_none() {
                    ethernet = ETHERNET_OUT.try_receive().ok();
                }
                if let Some(s) = UPDATE_STATUS.try_take() {
                    update = Some(s);
                }
                if l.can_send(channel::WIFI)
                    && let Some(m) = wifi.take()
                {
                    Some(encode_wifi(&mut l, &m, &mut out))
                } else if l.can_send(channel::UPDATE)
                    && let Some(s) = update.take()
                {
                    Some(l.encode(&ToHost::UpdateStatus(s), now(), &mut out))
                } else if l.can_send(channel::ETHERNET)
                    && let Some(p) = ethernet.take()
                {
                    Some(l.encode(&ToHost::Ethernet(&p), now(), &mut out))
                } else {
                    None
                }
            }
        };
        if let Some(n) = n {
            let _ = tx.write_all(&out[..n]).await;
            continue;
        }
        let (want_wifi, want_ethernet) = (wifi.is_none(), ethernet.is_none());
        let wifi_queued = async {
            if want_wifi {
                WIFI_OUT.receive().await
            } else {
                core::future::pending().await
            }
        };
        let ethernet_queued = async {
            if want_ethernet {
                ETHERNET_OUT.receive().await
            } else {
                core::future::pending().await
            }
        };
        match select4(
            WAKE.wait(),
            Timer::at(instant(at)),
            wifi_queued,
            ethernet_queued,
        )
        .await
        {
            Either4::Third(m) => wifi = Some(m),
            Either4::Fourth(p) => ethernet = Some(p),
            _ => {}
        }
    }
}

/// Run the link until it changes its rate.
async fn run<R: Read>(
    rx: &mut R,
    tx: &mut impl Write,
    link: &RefCell<Link>,
    line_error: fn(&R::Error) -> bool,
) -> (u32, bool) {
    match select(receive(rx, link, line_error), transmit(tx, link)).await {
        Either::First(never) => match never {},
        Either::Second(r) => r,
    }
}

fn new_link(hello: AdapterHello, max_baud: u32) -> RefCell<Link> {
    let hello = AdapterHello { max_baud, ..hello };
    RefCell::new(Link::new(
        hello,
        WIFI_SLOTS as u16,
        ETHERNET_SLOTS as u16,
        UPDATE_SLOTS as u16,
    ))
}

#[cfg(feature = "link-uart")]
fn uart_config(baud: u32) -> esp_hal::uart::Config {
    use esp_hal::uart::{Config, RxConfig};
    // A quarter of the 128-byte FIFO: about 100 µs of data at 3 Mbaud
    // before the task is woken, and 300 µs more before the FIFO overflows.
    Config::default()
        .with_baudrate(baud)
        .with_rx(RxConfig::default().with_fifo_full_threshold(32))
}

/// The UART is made here because a UART cannot move between executors.
#[cfg(feature = "link-uart")]
#[embassy_executor::task]
pub async fn uart(
    uart: esp_hal::peripherals::UART1<'static>,
    tx_pin: esp_hal::peripherals::GPIO7<'static>,
    rx_pin: esp_hal::peripherals::GPIO6<'static>,
    hello: AdapterHello,
) {
    let mut uart = esp_hal::uart::Uart::new(uart, uart_config(INITIAL_BAUD))
        .expect("configuring UART1")
        .with_tx(tx_pin)
        .with_rx(rx_pin)
        .into_async();
    let link = new_link(hello, MAX_BAUD);
    loop {
        let (baud, probation) = {
            let (rx, tx) = uart.split_mut();
            run(rx, tx, &link, |e| {
                matches!(
                    e,
                    esp_hal::uart::RxError::FrameFormatViolated
                        | esp_hal::uart::RxError::GlitchOccurred
                )
            })
            .await
        };
        if let Err(e) = uart.apply_config(&uart_config(baud)) {
            log::warn!("phone link: {baud} baud: {e:?}");
            continue;
        }
        if probation {
            log::info!("phone link: {baud} baud");
        } else if baud != INITIAL_BAUD {
            log::warn!("phone link: nothing heard at {} baud", link.borrow().baud());
        }
        link.borrow_mut().switched(baud, now(), probation);
    }
}

#[cfg(feature = "link-usb")]
#[embassy_executor::task]
pub async fn usb(usb: esp_hal::peripherals::USB_DEVICE<'static>, hello: AdapterHello) {
    let usb = esp_hal::usb::usb_serial_jtag::UsbSerialJtag::new(usb).into_async();
    let link = new_link(hello, 0);
    let (mut rx, mut tx) = usb.split();
    loop {
        run(&mut rx, &mut tx, &link, |_| false).await;
    }
}
