// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! The messages byte by byte, and guests that answer wrongly, late or not at all.

use std::sync::mpsc;

use super::*;
use crate::devices::vmbus::{InMemoryVmbusChannel, VmbusPacket};

const NEWEST: Versions = Versions { frame: 3, message: 0x2_0003 };
const REFUSED: u32 = 0x8000_4005;

/// The device without its thread, so that nothing happens between two steps of a test.
struct Guest {
    device: Arc<HvShutdown>,
    channel: Arc<InMemoryVmbusChannel>,
}

impl Guest {
    fn new() -> Self {
        let guest = Self { device: HvShutdown::new(), channel: InMemoryVmbusChannel::new(1, 8192) };
        guest.open();
        guest
    }

    /// A guest whose service has chosen `versions`.
    fn ready(versions: Versions) -> Self {
        let guest = Self::new();
        guest.choose(versions);
        guest
    }

    fn open(&self) {
        self.device.on_open(self.channel.handle(), &[0; 120]).unwrap();
    }

    fn state<T>(&self, of: impl FnOnce(&mut State) -> T) -> T {
        of(&mut self.device.service.state.lock().unwrap())
    }

    fn stage(&self) -> Stage {
        self.state(|state| state.session.as_ref().unwrap().stage)
    }

    fn answer(&self) -> Option<ShutdownAnswer> {
        self.state(|state| state.answer.take())
    }

    fn says(&self, payload: Vec<u8>) {
        let kind = VmbusPacketKind::Inband;
        self.channel.push_from_guest(VmbusPacket {
            kind,
            flags: 0,
            transaction_id: 0,
            ranges: vec![],
            payload,
        });
        self.device.on_notify(&self.channel.handle());
    }

    /// The next message to the guest.
    fn hears(&self) -> Option<Vec<u8>> {
        self.channel.pop_to_guest().map(|packet| packet.payload)
    }

    fn choose(&self, versions: Versions) {
        self.state(State::time_is_up);
        let offer = self.hears().unwrap();
        self.says(chosen(&offer, 1, 1, versions));
    }
}

/// `message` sent back as an answer to it, as Linux does it.
fn answered(message: &[u8], status: u32) -> Vec<u8> {
    let mut data = message.to_vec();
    data[20..24].copy_from_slice(&status.to_le_bytes());
    data[25] = TRANSACTION | RESPONSE;
    data
}

fn chosen(offer: &[u8], frames: u16, messages: u16, versions: Versions) -> Vec<u8> {
    let mut data = answered(offer, 0);
    data[18..20].copy_from_slice(&16u16.to_le_bytes());
    data[28..30].copy_from_slice(&frames.to_le_bytes());
    data[30..32].copy_from_slice(&messages.to_le_bytes());
    data[36..40].copy_from_slice(&versions.frame.to_le_bytes());
    data[40..44].copy_from_slice(&versions.message.to_le_bytes());
    data
}

#[test]
fn it_is_offered_as_hyper_vs() {
    let config = HvShutdown::new().config();
    assert_eq!(VmbusGuid::parse("0e0b6031-5213-4934-818b-38d90ced39db"), Ok(config.class_id));
    assert_eq!(VmbusGuid::parse("b6650ff7-33bc-4840-8048-e0676786f393"), Ok(config.instance_id));
    assert_eq!(config.channel_flags, 0x2010);
    assert_eq!(le32(&config.user_data, 0), 4);
}

#[test]
fn the_versions_are_offered_first() {
    let guest = Guest::new();
    assert_eq!(guest.hears(), None, "not before the guest has its channel");
    guest.state(State::time_is_up);
    let offer = guest.hears().unwrap();
    let header = [1, 0, 0, 0, 52, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 32, 0, 0, 0, 0, 0, 0, 3, 0, 0];
    assert_eq!(offer[..HEADER], header);
    assert_eq!(offer[HEADER..HEADER + 8], [2, 0, 4, 0, 0, 0, 0, 0]);
    let versions: Vec<_> = offer[HEADER + 8..].chunks(2).map(|number| le16(number, 0)).collect();
    assert_eq!(versions, [1, 0, 3, 0, 1, 0, 3, 0, 3, 1, 3, 2]);
    assert_eq!(guest.stage(), Stage::Offered);
}

#[test]
fn the_guest_is_asked_in_the_versions_that_it_chose_and_agrees() {
    for versions in [NEWEST, Versions { frame: 1, message: 1 }] {
        for force in [false, true] {
            let guest = Guest::ready(versions);
            assert_eq!(guest.stage(), Stage::Ready(versions));
            assert_eq!(guest.hears(), None, "nobody has asked for it yet");
            assert!(guest.device.ask(force));
            let asked = guest.hears().unwrap();
            assert_eq!(asked.len(), HEADER + 2060);
            assert_eq!((le32(&asked, 0), le32(&asked, 4)), (1, 2080));
            assert_eq!((le32(&asked, 8), le32(&asked, 14)), (versions.frame, versions.message));
            assert_eq!((le16(&asked, 12), le16(&asked, 18), le32(&asked, 20)), (3, 2060, 0));
            assert_eq!(asked[24..28], [1, 3, 0, 0], "the second message, and a request");
            let body = [28, 32, 36].map(|at| le32(&asked, at));
            assert_eq!(body, [0x8000_0000, 0, u32::from(force)]);
            assert!(asked[40..].iter().all(|byte| *byte == 0));
            guest.says(answered(&asked, 0));
            assert_eq!(guest.answer(), Some(ShutdownAnswer::Agrees));
            guest.state(State::time_is_up);
            assert_eq!(guest.answer(), None, "it has answered");
        }
    }
}

#[test]
fn a_guest_that_refuses_can_still_be_asked_by_force() {
    let guest = Guest::ready(NEWEST);
    assert!(guest.device.ask(false));
    guest.says(answered(&guest.hears().unwrap(), REFUSED));
    assert_eq!(guest.answer(), Some(ShutdownAnswer::Refuses(REFUSED)));
    assert!(!guest.device.ask(false), "it was asked by this already");
    assert_eq!(guest.hears(), None);
    assert!(guest.device.ask(true));
    assert_eq!(le32(&guest.hears().unwrap(), 36), 1);
    assert!(!guest.device.ask(false) && !guest.device.ask(true));
}

#[test]
fn a_guest_that_does_not_answer_is_given_up_and_a_late_answer_changes_nothing() {
    let guest = Guest::ready(NEWEST);
    assert!(guest.device.ask(false));
    let asked = guest.hears().unwrap();
    let deadline = guest.state(|state| state.session.as_ref().unwrap().deadline).unwrap();
    assert!(deadline <= Instant::now() + ANSWER_PATIENCE);
    guest.state(State::time_is_up);
    assert_eq!(guest.answer(), Some(ShutdownAnswer::Silent));
    guest.says(answered(&asked, 0));
    assert_eq!(guest.answer(), None);
}

#[test]
fn what_is_no_answer_to_the_question_is_passed_over() {
    let guest = Guest::ready(NEWEST);
    assert!(guest.device.ask(false));
    let asked = guest.hears().unwrap();
    let good = answered(&asked, 0);
    let changed = |at: usize, to: u8| {
        let mut data = good.clone();
        data[at] = to;
        data
    };
    let wrong = [
        Vec::new(),
        good[..HEADER - 1].to_vec(),
        changed(24, 0),                     // to the message before
        changed(25, TRANSACTION | REQUEST), // a question
        changed(25, RESPONSE),
        changed(12, 4), // of the time sync
        changed(12, 0), // versions again
    ];
    for data in wrong {
        guest.says(data);
        assert_eq!(guest.answer(), None);
        assert_eq!(guest.stage(), Stage::Ready(NEWEST));
    }
    // One that says it's longer than it is, or is no longer than its header, is one all the same.
    let mut short = good[..HEADER].to_vec();
    short[18..20].copy_from_slice(&u16::MAX.to_le_bytes());
    guest.says(short);
    assert_eq!(guest.answer(), Some(ShutdownAnswer::Agrees));
}

#[test]
fn versions_that_were_not_offered_leave_the_guest_unasked() {
    let guest = Guest::new();
    guest.state(State::time_is_up);
    let offer = guest.hears().unwrap();
    let mut failed = chosen(&offer, 1, 1, NEWEST);
    failed[20] = 1;
    for wrong in [
        chosen(&offer, 0, 0, NEWEST), // Linux has none of them
        chosen(&offer, 1, u16::MAX, NEWEST),
        chosen(&offer, 1, 1, Versions { frame: 2, message: 3 }),
        chosen(&offer, 1, 1, Versions { frame: 3, message: 0x3_0003 }),
        chosen(&offer, 1, 1, NEWEST)[..HEADER + 15].to_vec(),
        failed,
    ] {
        guest.says(wrong);
        assert_eq!(guest.stage(), Stage::Offered);
        assert!(!guest.device.ask(false));
        assert_eq!(guest.hears(), None);
    }
    // It was wished for meanwhile.
    guest.says(chosen(&offer, 1, 1, NEWEST));
    assert_eq!(le16(&guest.hears().unwrap(), 12), SHUTDOWN);
}

#[test]
fn a_guest_that_comes_later_or_comes_back_is_asked_then() {
    let guest = Guest::new();
    assert!(!guest.device.ask(false), "it isn't up yet");
    guest.choose(NEWEST);
    guest.says(answered(&guest.hears().unwrap(), 0));
    assert_eq!(guest.answer(), Some(ShutdownAnswer::Agrees));

    // It was restarting already.
    guest.device.on_reset();
    assert!(!guest.device.ask(false), "it's gone");
    guest.open();
    guest.choose(NEWEST);
    assert_eq!(le16(&guest.hears().unwrap(), 12), SHUTDOWN);

    // Somebody restarts it.
    guest.device.forget();
    guest.device.on_reset();
    guest.open();
    guest.choose(NEWEST);
    assert_eq!(guest.hears(), None);
}

#[test]
fn a_guest_that_comes_back_without_end_is_not_asked_without_end() {
    let guest = Guest::new();
    assert!(!guest.device.ask(true));
    let mut asked = 0;
    for _ in 0..MOST_ASKS * 2 {
        guest.choose(NEWEST);
        asked += u32::from(guest.hears().is_some());
        guest.device.on_close();
        guest.open();
    }
    assert_eq!(asked, MOST_ASKS);
}

#[test]
fn a_question_without_room_waits_for_the_guest_and_not_for_longer_than_an_answer() {
    let guest = Guest::ready(NEWEST);
    let handle = guest.channel.handle();
    assert!(handle.send_inband(&[0; 8192], 0, false).unwrap());
    assert!(guest.device.ask(false));
    assert_eq!(guest.hears().unwrap().len(), 8192);
    assert_eq!(guest.hears(), None);
    guest.device.on_notify(&handle);
    assert_eq!(le16(&guest.hears().unwrap(), 12), SHUTDOWN);

    assert!(handle.send_inband(&[0; 8192], 0, false).unwrap());
    assert!(guest.device.ask(true));
    guest.state(State::time_is_up);
    assert_eq!(guest.answer(), Some(ShutdownAnswer::Silent));
    guest.hears().unwrap();
    guest.device.on_notify(&handle);
    assert_eq!(guest.hears(), None);
}

#[test]
fn the_thread_offers_the_versions_tells_the_answer_and_ends() {
    const LONG: Duration = Duration::from_secs(20);
    let device = HvShutdown::new();
    let (tell, told) = mpsc::channel();
    device.when_answered(Box::new(move |answer| tell.send(answer).unwrap()));
    device.start_worker().unwrap();
    device.start_worker().unwrap();
    let guest = Guest { device, channel: InMemoryVmbusChannel::new(1, 8192) };
    let hears = || {
        let until = Instant::now() + LONG;
        loop {
            if let Some(message) = guest.hears() {
                return message;
            }
            assert!(Instant::now() < until, "nothing came");
            thread::sleep(Duration::from_millis(1));
        }
    };
    guest.open();
    // More than is looked at in one turn, and the guest signals once.
    let offer = hears();
    for _ in 0..NOTIFY_BATCH * 2 {
        let empty = VmbusPacket {
            kind: VmbusPacketKind::Inband,
            flags: 0,
            transaction_id: 0,
            ranges: vec![],
            payload: vec![],
        };
        guest.channel.push_from_guest(empty);
    }
    assert!(!guest.device.ask(false));
    guest.says(chosen(&offer, 1, 1, NEWEST));
    let asked = hears();
    guest.says(answered(&asked, REFUSED));
    assert_eq!(told.recv_timeout(LONG), Ok(ShutdownAnswer::Refuses(REFUSED)));
    // Nobody answers this one.
    assert!(guest.device.ask(true));
    assert_eq!(told.recv_timeout(LONG), Ok(ShutdownAnswer::Silent));
    guest.device.shutdown();
    guest.device.shutdown();
    assert!(!guest.device.ask(true));
    assert!(guest.device.start_worker().is_err());
    assert!(guest.device.on_open(guest.channel.handle(), &[0; 120]).is_err());
}
