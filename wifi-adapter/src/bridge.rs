//! Ethernet frames between the phone link and the Wi-Fi station.

use core::future::poll_fn;
use core::task::Poll;

use embassy_net_driver::{Driver, RxToken, TxToken};
use esp_radio::wifi::Interface;

use opendeskphone_espwifi::channel;

use crate::link::{self, ETHERNET_IN, ETHERNET_OUT, Packet};

enum Event {
    FromAir(Option<Packet>),
    FromPhone(Packet),
}

#[embassy_executor::task]
pub async fn run(mut station: Interface) {
    loop {
        let event = poll_fn(|cx| {
            if let Some((rx, _)) = Driver::receive(&mut station, cx) {
                return Poll::Ready(Event::FromAir(rx.consume(|f| Packet::from_slice(f).ok())));
            }
            ETHERNET_IN.poll_receive(cx).map(Event::FromPhone)
        })
        .await;
        match event {
            // A full queue drops the frame, as a full NIC ring would.
            Event::FromAir(Some(p)) => {
                let _ = ETHERNET_OUT.try_send(p);
            }
            Event::FromAir(None) => {}
            Event::FromPhone(p) => {
                let token = poll_fn(|cx| {
                    Driver::transmit(&mut station, cx).map_or(Poll::Pending, Poll::Ready)
                })
                .await;
                token.consume(p.len(), |b| b.copy_from_slice(&p));
                link::release(channel::ETHERNET);
            }
        }
    }
}
