//! The LAN jack as smoltcp's device.

use alloc::rc::Rc;
use alloc::vec::Vec;
use core::cell::RefCell;

use odp_boot_recovery::Link;
use odp_smol_bcmring::switch::{FRAME, Switch};
use odp_smol_bcmring::timer;
use smoltcp::phy::{Device, DeviceCapabilities, Medium, RxToken, TxToken};
use smoltcp::time::Instant;

const LINK_POLL_MS: u32 = 250;

/// Without a switch when the hardware does not work, as without a cable.
#[derive(Clone)]
pub struct Jack(Rc<RefCell<Inner>>);

struct Inner {
    switch: Option<Switch>,
    has_link: bool,
    polled: u32,
}

impl Jack {
    pub fn new(switch: Option<Switch>) -> Jack {
        Jack(Rc::new(RefCell::new(Inner {
            switch,
            has_link: false,
            polled: timer::ticks(),
        })))
    }

    pub fn stop(&self) {
        if let Some(switch) = self.0.borrow_mut().switch.take() {
            switch.stop();
        }
    }
}

impl Inner {
    /// Frames pass once the switch follows the jack's speed.
    fn poll_link(&mut self) -> bool {
        self.polled = timer::ticks();
        self.has_link = self.switch.as_mut().is_some_and(|s| s.link().is_some());
        self.has_link
    }
}

pub struct Received(Vec<u8>);

impl Link for Jack {
    fn has_link(&mut self) -> bool {
        self.0.borrow_mut().poll_link()
    }
}

impl Device for Jack {
    type RxToken<'a> = Received;
    type TxToken<'a> = Jack;

    fn receive(&mut self, _: Instant) -> Option<(Received, Jack)> {
        let mut inner = self.0.borrow_mut();
        if !inner.has_link && timer::since(inner.polled) >= LINK_POLL_MS * timer::TICKS_PER_MS {
            inner.poll_link();
        }
        let frame = inner.switch.as_mut()?.receive(<[u8]>::to_vec)?;
        Some((Received(frame), self.clone()))
    }

    fn transmit(&mut self, _: Instant) -> Option<Jack> {
        Some(self.clone())
    }

    fn capabilities(&self) -> DeviceCapabilities {
        let mut capabilities = DeviceCapabilities::default();
        capabilities.medium = Medium::Ethernet;
        capabilities.max_transmission_unit = FRAME;
        capabilities
    }
}

impl RxToken for Received {
    fn consume<R, F: FnOnce(&[u8]) -> R>(self, f: F) -> R {
        f(&self.0)
    }
}

impl TxToken for Jack {
    fn consume<R, F: FnOnce(&mut [u8]) -> R>(self, len: usize, f: F) -> R {
        match &mut self.0.borrow_mut().switch {
            Some(switch) => switch.send(len, f),
            None => f(&mut alloc::vec![0; len]),
        }
    }
}
