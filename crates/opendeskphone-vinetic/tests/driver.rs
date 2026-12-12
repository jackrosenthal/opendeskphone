//! The driver against a model of the chip: the command and packet
//! sequences of the download, initialization, and each line function.

mod fake;

use core::future::Future;

use embassy_futures::block_on;
use embassy_futures::select::{Either, select};
use embassy_time::{Duration, Instant, Timer, with_timeout};
use opendeskphone_fxs::{
    CallerId, Codec, Coin, FaxModulation, FaxPumpEvent, FaxSignal, Fxs, FxsEvent, Line, LineMedia,
    MediaConfig, MediaMode, Tone, ToneSet,
};
use opendeskphone_vinetic::{Bank, Error, Firmware, ImageKind, Version};

use fake::{Chip, Pins, Port, Shared};

const BBD: &[u8] = include_bytes!("../../../dsp/vinetic/bbd/usa.bin");

fn pram() -> Vec<u8> {
    // 300 instructions at 0, 100 one-instruction records as the CLIW
    // table has, and a short record with the CRC trailer.
    let code: Vec<u16> = (0..900).map(|i| i as u16 * 7).collect();
    let mut records = vec![(0, code)];
    records.extend((0..100).map(|i| (0x800 + 4 * i, vec![i as u16; 3])));
    records.push((0x1000, vec![1, 2, 3, 0, 0, 0xABCD]));
    fake::image(&records)
}

fn dram() -> Vec<u8> {
    fake::image(&[(0x0078, (0..300).collect()), (0xB4A2, vec![9; 8])])
}
type Vin = Bank<Port, Pins>;

/// A bank of `chips` behind one reset and one interrupt line.
fn bank(chips: &[Shared]) -> Vin {
    Bank::new(chips.iter().map(|c| Port(c.clone())), Pins(chips.to_vec()))
}

fn start(vin: &Vin) -> Vec<Result<Version, Error>> {
    let (p, d) = (pram(), dram());
    block_on(vin.start(Firmware { pram: &p, dram: &d }, BBD))
}

fn started() -> (Shared, Vin) {
    let chip = Chip::new();
    let vin = bank(std::slice::from_ref(&chip));
    start(&vin)[0].unwrap();
    chip.borrow_mut().commands.clear();
    (chip, vin)
}

/// Runs `body` with the driver's service loop beside it.
fn with_run<T>(vin: &Vin, body: impl Future<Output = T>) -> T {
    block_on(async {
        match select(vin.run(), body).await {
            Either::First(never) => never,
            Either::Second(t) => t,
        }
    })
}

async fn event(vin: &Vin) -> FxsEvent {
    with_timeout(Duration::from_secs(2), vin.next_event())
        .await
        .expect("no event")
}

#[test]
fn download_and_bring_up() {
    let chip = Chip::new();
    start(&bank(std::slice::from_ref(&chip)))[0].unwrap();
    let c = chip.borrow();

    assert_eq!(c.commands[0], [0x0600, 0xFA00]);
    let pram_writes = c.sent(0x0602, 0xF900);
    assert_eq!(
        pram_writes.iter().map(|w| w.len() - 2).collect::<Vec<_>>(),
        [[252, 252, 252, 144].as_slice(), &[3; 100], &[6]].concat()
    );
    assert_eq!(
        c.pram.get(&(3 * 299 + 2)),
        Some(&((3 * 299 + 2) as u16 * 7))
    );
    assert_eq!(c.dram.get(&0xB4A9), Some(&9));
    assert_eq!(c.sent(0x0600, 0xFF00), [vec![0x0600, 0xFF00]]);
    // GLB_CTRL: RST, ED, and HBOOT 3.
    assert_eq!(c.reg(0x04) & 0x030F, 0x0303);

    // The ring configuration of the BBD, with the amplitude floor.
    let ring = c.sent(0x0100, 0x0200);
    assert_eq!(&ring[0][2..5], &[0x00A4, 0x6CD0, 0x3993]);
    // DTMF receiver on the line's signal, and the lines in standby.
    assert_eq!(
        c.sent(0x0601, 0xCC00),
        [vec![0x0601, 0xCC02, 0xE21C, 0x0060]]
    );
    assert_eq!(c.sent(0x0601, 0x4400), [vec![0x0601, 0x4401, 0x8011]]);
    assert_eq!(c.sent(0x0600, 0x4100), [vec![0x0600, 0x4101, 0x9118]]);
    assert_eq!(c.records[&(0x0100, 0x0000)], [1]);
    assert_eq!(c.records[&(0x0101, 0x0000)], [1]);
}

#[test]
fn download_crc_mismatch() {
    let chip = Chip::new();
    chip.borrow_mut().corrupt = true;
    let result = start(&bank(&[chip]));
    assert!(matches!(
        result[0],
        Err(Error::Crc {
            ram: ImageKind::Pram,
            ..
        })
    ));
}

#[test]
fn hook_flash_and_hang_up() {
    let (chip, vin) = started();
    with_run(&vin, async {
        chip.borrow_mut().hook(0, true);
        assert_eq!(event(&vin).await, FxsEvent::OffHook(Line(0)));
        assert!(vin.off_hook(Line(0)));

        chip.borrow_mut().hook(0, false);
        Timer::after_millis(300).await;
        chip.borrow_mut().hook(0, true);
        assert_eq!(event(&vin).await, FxsEvent::Flash(Line(0)));

        chip.borrow_mut().hook(0, false);
        assert_eq!(event(&vin).await, FxsEvent::OnHook(Line(0)));
    });
    // Standby after the hang-up.
    assert_eq!(
        chip.borrow().sent(0x0100, 0x0000).last().unwrap(),
        &[0x0100, 0x0001, 1]
    );
}

#[test]
fn dtmf_and_fax_tones() {
    let (chip, vin) = started();
    with_run(&vin, async {
        chip.borrow_mut().edsp(1, 0x8000, 0x8000 | 11 << 10, 0, 0);
        assert_eq!(event(&vin).await, FxsEvent::Digit(Line(1), 11));
        // CNG (index 16) from the telephone, then CED (index 4) from the
        // network: bits 15..13 hold the high bits, 3..2 the low ones.
        chip.borrow_mut().edsp(0, 0, 0, 0x1F00, 16 << 8);
        assert_eq!(event(&vin).await, FxsEvent::Fax(Line(0), FaxSignal::Cng));
        chip.borrow_mut().edsp(0, 0, 0, 0xE00C, 16 << 8 | 1 << 13);
        assert_eq!(event(&vin).await, FxsEvent::Fax(Line(0), FaxSignal::Ced));
    });
}

fn media(codec: Codec, pt: u8) -> MediaConfig {
    MediaConfig {
        codec,
        payload_type: pt,
        telephone_event_pt: Some(101),
        coin_events: false,
        ptime_ms: 20,
        ssrc: 0x1234_5678,
        mode: MediaMode::Voice,
    }
}

#[test]
fn media_and_packets() {
    let (chip, vin) = started();
    with_run(&vin, async {
        vin.start_media(Line(1), media(Codec::Pcma, 8))
            .await
            .unwrap();
        {
            let c = chip.borrow();
            // A-law (type 2) in the high byte of the first type word.
            let tx = &c.sent(0x0601, 0x7100)[0];
            assert_eq!(&tx[2..4], &[0x1234, 0x5678]);
            assert_eq!(tx[5] >> 8, 8);
            assert_eq!(c.sent(0x0601, 0x7900)[0][2] >> 8, 8);
            assert_eq!(c.sent(0x0601, 0x5000)[0][5], 0x8000 | 101 << 8 | 101);
            assert_eq!(c.sent(0x0601, 0x4400)[0][2], 0xC011);
            // Input from the signaling channel; HP, PF, CNG, BFI, DEC,
            // 20 ms, A-law.
            assert_eq!(
                c.sent(0x0601, 0x6100)[0],
                [0x0601, 0x6105, 0x812A, 0xF842, 0x6060, 0, 0]
            );
        }

        let voice = [0x80, 8, 0, 1, 0, 0, 0, 160, 1, 2, 3, 4, 0xAA];
        vin.send_rtp(Line(1), &voice).await.unwrap();
        let mut event = voice;
        event[1] = 101;
        vin.send_rtp(Line(1), &event[..12]).await.unwrap();
        {
            let c = chip.borrow();
            assert_eq!(
                c.packets[0],
                [
                    0x0401, 0x2007, 0x8008, 0x0001, 0x0000, 0x00A0, 0x0102, 0x0304, 0xAA00
                ]
            );
            assert_eq!(c.packets[1][..2], [0x0501, 0x0006]);
        }

        chip.borrow_mut()
            .voutbox
            .extend([0x0401, 0x2007, 0x8008, 1, 0, 160, 0x0102, 0x0304, 0xBB00]);
        let mut buf = [0; 64];
        let len = with_timeout(Duration::from_secs(1), vin.recv_rtp(Line(1), &mut buf))
            .await
            .unwrap();
        assert_eq!(
            &buf[..len],
            &[0x80, 8, 0, 1, 0, 0, 0, 160, 1, 2, 3, 4, 0xBB]
        );

        vin.set_media_mode(Line(1), MediaMode::Fax).await.unwrap();
        {
            let c = chip.borrow();
            // G.711 A-law VBD without filters, and the LEC off.
            assert_eq!(c.sent(0x0601, 0x6100).last().unwrap()[3], 0x085E);
            assert_eq!(c.sent(0x0601, 0x2200).last().unwrap()[2], 0x0001);
        }
        vin.stop_media(Line(1)).await.unwrap();
        assert_eq!(
            chip.borrow().sent(0x0601, 0x6100).last().unwrap()[2],
            0x0100
        );
    });
}

#[test]
fn coin_deposits() {
    let (chip, vin) = started();
    with_run(&vin, async {
        let mut cfg = media(Codec::G729, 18);
        vin.start_media(Line(1), cfg).await.unwrap();
        assert_eq!(chip.borrow().sent(0x0601, 0x4500)[0][2], 0x8001);
        cfg.coin_events = true;
        vin.stop_media(Line(1)).await.unwrap();
        vin.start_media(Line(1), cfg).await.unwrap();
        assert_eq!(
            chip.borrow().sent(0x0601, 0x4500).last().unwrap()[2],
            0x8801
        );
        // A dime upstream, then a quarter: each the code's change.
        let coin = || with_timeout(Duration::from_secs(1), vin.coin_deposit(Line(1)));
        chip.borrow_mut().edsp(1, 0, 0, 0x1F00, 0x1C << 8);
        assert_eq!(coin().await, Ok(Coin::Dime));
        chip.borrow_mut().edsp(1, 0, 0, 0x1F00, 0);
        Timer::after_millis(20).await;
        chip.borrow_mut().edsp(1, 0, 0, 0x1F00, 0x1D << 8);
        assert_eq!(coin().await, Ok(Coin::Quarter));
        // Code 0x1C downstream is no coin.
        chip.borrow_mut().edsp(1, 0, 0, 0xE00C, 0xE000);
        assert!(coin().await.is_err());
    });
}

#[test]
fn telephone_events_through_the_generator() {
    let (chip, vin) = started();
    with_run(&vin, async {
        // No telephone events before the media starts.
        assert!(vin.send_event(Line(1), 0, 120, 66).await.is_err());
        vin.start_media(Line(1), media(Codec::Pcmu, 0))
            .await
            .unwrap();
        vin.send_event(Line(1), 0, 120, 66).await.unwrap();
        vin.send_event(Line(1), 0, 120, 33).await.unwrap();
        assert_eq!(
            chip.borrow().sent(0x0601, 0x4E00),
            [
                vec![0x0601, 0x4E02, 0x8007, 120],
                vec![0x0601, 0x4E02, 0x8003, 120]
            ]
        );
        // Leg 1 has no event unit.
        assert!(vin.send_event(Line(1), 1, 120, 66).await.is_err());
    });
}

#[test]
fn three_way_legs() {
    let (chip, vin) = started();
    with_run(&vin, async {
        vin.start_media(Line(1), media(Codec::Pcmu, 0))
            .await
            .unwrap();
        vin.start_leg(Line(1), 1, media(Codec::Pcmu, 0))
            .await
            .unwrap();
        let c = chip.borrow();
        // Leg 1 on coder channel 3 hears the line and leg 0.
        assert_eq!(
            c.sent(0x0603, 0x6100).last().unwrap()[2..6],
            [0x8312, 0xF843, 0x6060, 0x1900]
        );
        // Leg 0 hears the line and leg 1.
        assert_eq!(c.sent(0x0601, 0x6100).last().unwrap()[5], 0x1B00);
        // The line hears both.
        assert_eq!(
            c.sent(0x0601, 0x2100).last().unwrap()[2..],
            [0x802B, 0x6060, 0x1B00, 0]
        );
    });
}

#[test]
fn tone_program() {
    let (chip, vin) = started();
    block_on(vin.set_tone(Line(0), Some(Tone::Busy))).unwrap();
    let c = chip.borrow();
    let coef = &c.sent(0x0600, 0xD100)[0];
    assert_eq!(coef.len(), 27);
    assert_eq!(&coef[7..9], &[3932, 5079]);
    assert_eq!(
        c.sent(0x0600, 0x4A00).last().unwrap(),
        &[0x0600, 0x4A01, 0x8010]
    );
}

#[test]
fn ringing_with_caller_id() {
    let (chip, vin) = started();
    let cid = CallerId {
        number: "5551234",
        name: "ALICE",
        time: None,
    };
    with_run(&vin, async {
        vin.set_ringing(Line(0), true, Some(cid)).await.unwrap();
        assert_eq!(chip.borrow().sent(0x0100, 0x0000).last().unwrap()[2], 3);
        // The first pause, then the sender with 300 seizure and 180 mark
        // bits.
        Timer::after_millis(2600).await;
        assert_eq!(chip.borrow().sent(0x0100, 0x0000).last().unwrap()[2], 2);
        assert_eq!(
            chip.borrow().sent(0x0600, 0xC800)[0][2..],
            [0x25A5, 300, 180, 10]
        );
        assert_eq!(chip.borrow().sent(0x0600, 0x4200)[0][2], 0x8010);
        for _ in 0..3 {
            chip.borrow_mut().edsp(0, 0x0002, 0x0003, 0, 0);
            Timer::after_millis(20).await;
        }
        let c = chip.borrow();
        let data = c.sent(0x0600, 0xC900);
        // 19 message bytes in one request: 10 words, the last one odd.
        assert_eq!(data.len(), 1);
        assert_eq!(data[0][2], 1);
        assert_eq!(data[0].len(), 3 + 10);
        assert_eq!(data[0][3], 0x8010);
        // Auto deactivation after the last data.
        assert_eq!(c.sent(0x0600, 0x4200).last().unwrap()[2], 0x2010);
    });
}

#[test]
fn local_playback() {
    let (chip, vin) = started();
    let ulaw = [0x55; 400];
    with_run(&vin, async {
        vin.play(Line(0), &ulaw).await.unwrap();
    });
    let c = chip.borrow();
    assert_eq!(c.packets.len(), 3);
    assert_eq!(c.packets[2][..4], [0x0400, 0x0056, 0x8000, 0x0002]);
    assert_eq!(c.packets[2][2 + 6 + 39..2 + 6 + 41], [0x5555, 0xFFFF]);
    let cod = c.sent(0x0600, 0x6100);
    // A decoder alone, then off.
    assert_eq!(cod[0][3], 0x0840);
    assert_eq!(cod.last().unwrap()[2], 0x0000);
}

#[test]
fn synthesized_tone() {
    let (chip, vin) = started();
    vin.set_tone_set(ToneSet::No5Crossbar);
    with_run(&vin, async {
        vin.set_tone(Line(1), Some(Tone::OffHookWarning))
            .await
            .unwrap();
        Timer::after_millis(110).await;
        vin.set_tone(Line(1), None).await.unwrap();
    });
    let c = chip.borrow();
    assert!(c.sent(0x0601, 0xD100).is_empty());
    let cod = c.sent(0x0601, 0x6100);
    assert_eq!(cod[0][3], 0x0840);
    assert_eq!(cod.last().unwrap()[2], 0x0100);
    // Two packets ahead, then one each 20 ms.
    assert!((7..=9).contains(&c.packets.len()), "{}", c.packets.len());
    for (k, p) in c.packets.iter().enumerate() {
        assert_eq!(p[..2], [0x0401, 0x0056]);
        assert_eq!(p[3], k as u16);
        assert!(p[8..].iter().any(|&w| w != 0xFFFF));
    }
}

#[test]
fn off_hook_warning_takes_the_high_level_path() {
    let (chip, vin) = started();
    // Active, reversed polarity.
    chip.borrow_mut()
        .records
        .insert((0x0101, 0x0000), vec![0x8002]);
    let opmod = || chip.borrow().sent(0x0101, 0x0000);
    with_run(&vin, async {
        vin.set_tone(Line(1), Some(Tone::OffHookWarning))
            .await
            .unwrap();
        assert_eq!(opmod(), [vec![0x0101, 0x0001, 0xC002]]);
        vin.set_tone(Line(1), Some(Tone::OffHookWarning))
            .await
            .unwrap();
        assert_eq!(opmod().len(), 1);
        vin.set_tone(Line(1), Some(Tone::Busy)).await.unwrap();
        assert_eq!(opmod().last().unwrap()[2], 0x8002);
        vin.set_tone(Line(1), Some(Tone::OffHookWarning))
            .await
            .unwrap();
        vin.start_media(Line(1), media(Codec::Pcmu, 0))
            .await
            .unwrap();
        assert_eq!(opmod().last().unwrap()[2], 0x8002);
    });
    // Only the busy tone loads the tone generator.
    assert_eq!(chip.borrow().sent(0x0601, 0xD100).len(), 1);
}

const CID: CallerId<'static> = CallerId {
    number: "5551234",
    name: "",
    time: None,
};

/// Line `n`'s call waiting commands in order: `M` and `U` mute and unmute
/// the far end, `S` and `C` load the SAS and the CAS, `O` stops the tone
/// generator, and `F` starts the FSK.
fn trace(chip: &Shared, n: u16) -> String {
    chip.borrow()
        .commands
        .iter()
        .filter(|c| c[0] == 0x0600 | n)
        .filter_map(|c| match c[1] & 0xFF00 {
            0x6100 => Some(if c[2] & 0xFF == 0 { 'M' } else { 'U' }),
            0xD100 => Some(if c[7] == 3604 { 'S' } else { 'C' }),
            0x4A00 if c[2] & 0x8000 == 0 => Some('O'),
            0x4200 if c[2] & 0x8000 != 0 => Some('F'),
            _ => None,
        })
        .collect()
}

/// Starts media on line `n` and forgets the commands so far.
async fn talking(chip: &Shared, vin: &Vin, n: u8) {
    vin.start_media(Line(n), media(Codec::Pcmu, 0))
        .await
        .unwrap();
    chip.borrow_mut().commands.clear();
}

#[test]
fn call_waiting_with_ack() {
    let (chip, vin) = started();
    let dtmf = |c: &Shared| c.borrow().sent(0x0600, 0x4400).last().unwrap()[2];
    with_run(&vin, async {
        talking(&chip, &vin, 0).await;
        let start = Instant::now();
        let at = |ms| Timer::at(start + Duration::from_millis(ms));
        vin.send_caller_id(Line(0), CID).await.unwrap();
        // SAS: 440 Hz in place of the voice, with the far end muted.
        assert_eq!(trace(&chip, 0), "MOS");
        assert_eq!(
            chip.borrow().sent(0x0600, 0x4A00).last().unwrap()[2],
            0x8020
        );
        assert_eq!(dtmf(&chip), 0x8010);
        at(340).await;
        assert_eq!(chip.borrow().sent(0x0600, 0xD100)[1][7..9], [17448, 22528]);
        at(420).await;
        assert_eq!(trace(&chip, 0), "MOSOCO");
        // The telephone's acknowledgement (D) is no digit event.
        chip.borrow_mut().edsp(0, 0x8000, 0x8000 | 15 << 10, 0, 0);
        at(560).await;
        assert_eq!(chip.borrow().sent(0x0600, 0xC800)[0][2..5], [0x25A5, 0, 80]);
        assert_eq!(chip.borrow().sent(0x0600, 0x4200)[0][2], 0x8020);
        assert_eq!(trace(&chip, 0), "MOSOCOF");
        // The sender ends, and the line and the events come back.
        chip.borrow_mut().edsp(0, 0x0001, 0, 0, 0);
        at(600).await;
        assert_eq!(trace(&chip, 0), "MOSOCOFU");
        assert_eq!(dtmf(&chip), 0xC010);
        chip.borrow_mut().edsp(0, 0x8000, 0x8000 | 5 << 10, 0, 0);
        assert_eq!(event(&vin).await, FxsEvent::Digit(Line(0), 5));
        // The repeat: SAS alone.
        at(10400).await;
        assert_eq!(trace(&chip, 0), "MOSOCOFUMOSOU");
        // Answered during the next SAS: the alert stops, then the far end
        // hears the line.
        at(20150).await;
        assert_eq!(trace(&chip, 0), "MOSOCOFUMOSOUMOS");
        vin.set_tone(Line(0), None).await.unwrap();
        assert_eq!(trace(&chip, 0), "MOSOCOFUMOSOUMOSOU");
        at(30400).await;
        assert_eq!(trace(&chip, 0), "MOSOCOFUMOSOUMOSOU");
    });
}

#[test]
fn call_waiting_repeats() {
    let (chip, vin) = started();
    with_run(&vin, async {
        talking(&chip, &vin, 0).await;
        talking(&chip, &vin, 1).await;
        let start = Instant::now();
        let at = |ms| Timer::at(start + Duration::from_millis(ms));
        // Line 0 with caller ID that the telephone leaves unacknowledged,
        // line 1 without.
        vin.send_caller_id(Line(0), CID).await.unwrap();
        vin.set_tone(Line(1), Some(Tone::CallWaiting))
            .await
            .unwrap();
        at(700).await;
        let (mut cid, mut plain) = (String::from("MOSOCOU"), String::from("MOSOU"));
        for k in 1..=3 {
            at(10000 * k - 100).await;
            assert_eq!(trace(&chip, 0), cid);
            assert_eq!(trace(&chip, 1), plain);
            at(10000 * k + 150).await;
            assert_eq!(trace(&chip, 0), format!("{cid}MOS"));
            at(10000 * k + 400).await;
            cid.push_str("MOSOU");
            plain.push_str("MOSOU");
        }
        assert_eq!(trace(&chip, 0), cid);
        assert_eq!(trace(&chip, 1), plain);
    });
}

#[test]
fn call_waiting_caller_gives_up() {
    let (chip, vin) = started();
    with_run(&vin, async {
        talking(&chip, &vin, 0).await;
        let start = Instant::now();
        vin.set_tone(Line(0), Some(Tone::CallWaiting))
            .await
            .unwrap();
        Timer::at(start + Duration::from_millis(5000)).await;
        vin.set_tone(Line(0), None).await.unwrap();
        Timer::at(start + Duration::from_millis(10400)).await;
        assert_eq!(trace(&chip, 0), "MOSOUO");
    });
}

#[test]
fn rotary_digit() {
    let (chip, vin) = started();
    with_run(&vin, async {
        chip.borrow_mut().hook(1, true);
        assert_eq!(event(&vin).await, FxsEvent::OffHook(Line(1)));
        for _ in 0..2 {
            chip.borrow_mut().hook(1, false);
            Timer::after_millis(60).await;
            chip.borrow_mut().hook(1, true);
            Timer::after_millis(40).await;
        }
        assert_eq!(event(&vin).await, FxsEvent::Digit(Line(1), 2));
    });
}

async fn fax_event(vin: &Vin, line: Line, buf: &mut [u8]) -> FaxPumpEvent {
    with_timeout(Duration::from_secs(1), vin.fax_event(line, buf))
        .await
        .expect("no fax event")
}

#[test]
fn fax_demodulator() {
    let (chip, vin) = started();
    with_run(&vin, async {
        vin.fax_receive(
            Line(1),
            FaxModulation::V17_14400,
            Some(FaxModulation::V21),
            false,
        )
        .await
        .unwrap();
        {
            let c = chip.borrow();
            // Without the tone detectors and the echo canceller.
            assert_eq!(c.sent(0x0601, 0x4500).last().unwrap()[2..], [0x0001, 0, 0]);
            assert_eq!(c.sent(0x0601, 0x2200).last().unwrap()[2], 0x0001);
            // V.17 at 14400 bit/s with long training, or V.21.
            assert_eq!(c.sent(0x0601, 0x7B00), [vec![0x0601, 0x7B01, 0x8029]]);
            // On the line's signal toward the network.
            assert_eq!(
                c.sent(0x0601, 0x6800),
                [vec![0x0601, 0x6805, 0xC12A, 0x6060, 1, 1, 16]]
            );
        }
        chip.borrow_mut().voutbox.extend([
            0x1101, 0x0001, 0x0009, // status: V.17 trained
            0x1001, 0x2004, 0x0000, 0x0102, 0x0304, 0x0500, // five bytes
            0x1001, 0x0003, 0x8000, 0x0607, 0x0809, // the last packet
        ]);
        let mut buf = [0; 64];
        let line = Line(1);
        assert_eq!(
            fax_event(&vin, line, &mut buf).await,
            FaxPumpEvent::Carrier(FaxModulation::V17_14400)
        );
        // V.17 at 14400 bit/s passes six bytes after the carrier ends: the
        // newest six wait for later bytes, and the end drops them.
        assert_eq!(fax_event(&vin, line, &mut buf).await, FaxPumpEvent::Data(3));
        assert_eq!(buf[..3], [1, 2, 3]);
        assert_eq!(
            fax_event(&vin, line, &mut buf).await,
            FaxPumpEvent::CarrierEnd
        );
        assert_eq!(
            chip.borrow().sent(0x0601, 0x6800).last().unwrap()[1..],
            [0x6801, 0x0100]
        );

        // Short training reuses the equalizer.
        vin.fax_receive(
            line,
            FaxModulation::V17_14400,
            Some(FaxModulation::V21),
            true,
        )
        .await
        .unwrap();
        assert_eq!(chip.borrow().sent(0x0601, 0x7B00)[1][2], 0x4029);
        vin.fax_stop(line).await.unwrap();
        let c = chip.borrow();
        assert_eq!(
            c.sent(0x0601, 0x6800).last().unwrap()[1..],
            [0x6801, 0x0100]
        );
        assert_eq!(c.sent(0x0601, 0x2200).last().unwrap()[2], 0x8441);
    });
}

#[test]
fn fax_modulator() {
    let (chip, vin) = started();
    let line = Line(0);
    with_run(&vin, async {
        vin.fax_send(line, FaxModulation::V29_9600, false)
            .await
            .unwrap();
        {
            let c = chip.borrow();
            assert_eq!(c.sent(0x0600, 0x7A00), [vec![0x0600, 0x7A02, 0x0D05, 100]]);
            assert_eq!(
                c.sent(0x0600, 0x6800),
                [vec![0x0600, 0x6805, 0x8000, 0x6060, 80, 160, 1]]
            );
        }
        chip.borrow_mut().regs.insert(0x42, 0x0001);
        let mut buf = [0; 8];
        // 60 ms at 9600 bit/s.
        assert_eq!(
            fax_event(&vin, line, &mut buf).await,
            FaxPumpEvent::Request(72)
        );
        vin.fax_write(line, &[1, 2, 3], true).await.unwrap();
        assert_eq!(
            chip.borrow().packets[0],
            [0x1000, 0x2003, 0x8000, 0x0102, 0x0300]
        );
        // A finished signal asks for no more.
        Timer::after_millis(30).await;
        assert!(vin.fax_write(line, &[4], false).await.is_err());
        chip.borrow_mut().regs.insert(0x42, 0);
        chip.borrow_mut().voutbox.extend([0x1100, 0x0001, 0x8000]);
        assert_eq!(fax_event(&vin, line, &mut buf).await, FaxPumpEvent::Sent);

        vin.fax_send(line, FaxModulation::V21, false).await.unwrap();
        chip.borrow_mut().regs.insert(0x42, 0x0020);
        assert_eq!(fax_event(&vin, line, &mut buf).await, FaxPumpEvent::Error);
    });
}

fn chips(n: usize) -> Vec<Shared> {
    (0..n).map(|_| Chip::new()).collect()
}

#[test]
fn one_reset_and_a_download_per_chip() {
    for n in [2, 4] {
        let chips = chips(n);
        let vin = bank(&chips);
        assert_eq!(vin.lines(), 2 * n as u8);
        assert!(start(&vin).iter().all(Result::is_ok));
        for c in &chips {
            let c = c.borrow();
            assert_eq!(c.resets, 1);
            assert_eq!(c.sent(0x0600, 0xFF00).len(), 1);
            assert_eq!(c.dram.get(&0xB4A9), Some(&9));
        }
    }
}

#[test]
fn events_and_commands_by_port() {
    let chips = chips(4);
    let vin = bank(&chips);
    assert!(start(&vin).iter().all(Result::is_ok));
    for c in &chips {
        c.borrow_mut().commands.clear();
    }
    with_run(&vin, async {
        chips[2].borrow_mut().hook(1, true);
        assert_eq!(event(&vin).await, FxsEvent::OffHook(Line(5)));
        assert!(vin.off_hook(Line(5)));
        assert!(!vin.off_hook(Line(1)));
        chips[3]
            .borrow_mut()
            .edsp(0, 0x8000, 0x8000 | 11 << 10, 0, 0);
        assert_eq!(event(&vin).await, FxsEvent::Digit(Line(6), 11));
        vin.set_tone(Line(3), Some(Tone::Busy)).await.unwrap();
    });
    for (i, c) in chips.iter().enumerate() {
        let utg = c.borrow().sent(0x0601, 0x4A00);
        if i == 1 {
            assert_eq!(utg.last().unwrap(), &[0x0601, 0x4A01, 0x8011]);
        } else {
            assert!(utg.is_empty());
        }
    }
}

#[test]
fn failed_chips_fault_their_ports() {
    let chips = chips(4);
    chips[1].borrow_mut().revision = 0x5260;
    chips[3].borrow_mut().corrupt = true;
    let vin = bank(&chips);
    let results = start(&vin);
    assert_eq!(results[1], Err(Error::Revision(0x5260)));
    assert_eq!(
        results[1].unwrap_err().to_string(),
        "VINETIC V2.1 is not supported"
    );
    assert!(matches!(results[3], Err(Error::Crc { .. })));
    assert!(results[0].is_ok() && results[2].is_ok());
    assert!(chips[1].borrow().commands.is_empty());
    with_run(&vin, async {
        for port in [2, 3, 6, 7] {
            assert_eq!(event(&vin).await, FxsEvent::Fault(Line(port)));
        }
        assert!(vin.set_tone(Line(2), Some(Tone::Busy)).await.is_err());
        assert!(vin.set_tone(Line(7), Some(Tone::Busy)).await.is_err());
        chips[2].borrow_mut().hook(0, true);
        assert_eq!(event(&vin).await, FxsEvent::OffHook(Line(4)));
    });
}

#[test]
fn no_spin_while_another_chip_holds_the_interrupt() {
    let chips = chips(2);
    chips[1].borrow_mut().revision = 0x5260;
    let vin = bank(&chips);
    start(&vin);
    chips[1].borrow_mut().stuck_irq = true;
    with_run(&vin, async {
        for _ in 0..2 {
            event(&vin).await;
        }
        let before = chips[0].borrow().stat_reads;
        Timer::after_millis(100).await;
        let reads = chips[0].borrow().stat_reads - before;
        // About two wakes per tick: the tick, and the interrupt still
        // asserted after the tick.
        assert!(reads <= 60, "{reads} STAT_INT reads in 100 ms");
        chips[0].borrow_mut().hook(0, true);
        assert_eq!(event(&vin).await, FxsEvent::OffHook(Line(0)));
    });
}

#[test]
fn ports_left_out_of_the_lines() {
    let chip = Chip::new();
    let vin = bank(std::slice::from_ref(&chip)).with_lines(1);
    assert_eq!(vin.lines(), 1);
    start(&vin)[0].unwrap();
    with_run(&vin, async {
        chip.borrow_mut().hook(1, true);
        Timer::after_millis(200).await;
        assert!(!vin.off_hook(Line(1)));
        assert!(vin.set_tone(Line(1), Some(Tone::Busy)).await.is_err());
        chip.borrow_mut().hook(0, true);
        assert_eq!(event(&vin).await, FxsEvent::OffHook(Line(0)));
    });
}
