// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Sync objects that wake an event of the guest's kernel each time they're signaled.

use guesthouse_messages::notice::Notice;

use super::super::channel::Line;
use super::super::program::{MESSAGE_COST, MOST_LOOKS};
use super::unruly::{RINGING, guest_with, told};
use super::*;

const EVENT: u64 = 0xFFFF_8000_0000_0E40;

fn wakes(event: u64) -> Vec<u8> {
    let mut bytes = Vec::new();
    Notice::WakeEvent { event, release: 0 }.encode(&mut bytes);
    bytes
}

fn create(device: u32, event: u64) -> Message {
    const WAKES_AN_EVENT: u32 = 4;
    let message = Message::new(Command::CreateSyncObject).u32(0, device).u32(8, WAKES_AN_EVENT);
    message.u32(12, 0).u64(16, event).u64(88, 0)
}

fn destroy(object: u32) -> Message {
    Message::new(Command::DestroySyncObject).u32(0, object)
}

#[test]
fn an_object_wakes_the_guests_event_each_time_it_is_signaled() {
    let guest = Guest::new(Vendor::Amd);
    let one = guest.program();
    let device = guest.device(one);
    let context = processes::context(&guest, one, device);
    let make = |event| {
        let answer = guest.ask(one, &create(device, event));
        let [object, same] = [0, 4].map(|at| u32_at(&answer, at).unwrap());
        assert!(object != 0 && object == same);
        object
    };
    let signal = |object| {
        let message = Message::new(Command::SignalSyncObject).u32(0, 1).u32(4, 0).u32(8, 1);
        guest.status(one, &message.u32(32, object).u32(36, context))
    };
    let (first, second) = (make(EVENT), make(EVENT + 0x40));
    let asked = || guest.card.programs.common().asked.load(Ordering::Relaxed);
    assert_eq!(asked(), 2 * MESSAGE_COST, "they count as long as they're there");
    for _ in 0..10 {
        for (object, event) in [(first, EVENT), (second, EVENT + 0x40)] {
            assert_eq!(signal(object), Status::SUCCESS);
            guest.wait_for(|packet| (packet.payload == wakes(event)).then_some(()));
        }
    }
    // What was signaled before is told before the answer.
    assert_eq!(signal(first), Status::SUCCESS);
    assert_eq!(guest.status(one, &destroy(first)), Status::SUCCESS);
    assert_eq!(told(&guest), [wakes(EVENT)]);
    guest.wait_for(|packet| (packet.payload == wakes(EVENT)).then_some(()));
    assert_ne!(signal(first), Status::SUCCESS);
    assert_eq!(guest.status(one, &Message::new(Command::DestroyDevice).u32(0, device)), Status::SUCCESS);
    assert_eq!((told(&guest).len(), asked()), (0, 0));
    // The process is there after all that.
    guest.device(one);
    guest.end(one);
    guest.is_at_rest();
}

/// Only the guest's kernel says which event it is, and when it's over.
#[test]
fn a_process_can_wake_only_what_is_there() {
    const ITS_OBJECT: u64 = 7;
    // The process says that this object was signaled, before it answers.
    let ring = |object| wait_on_cpu(1, 1, 1, object);
    let made = [create(1, EVENT), ring(ITS_OBJECT), ring(ITS_OBJECT)];
    let on_another = [create(2, EVENT), Message::new(Command::DestroyDevice).u32(0, 1), ring(ITS_OBJECT)];
    let twice = [create(1, EVENT), create(1, EVENT), ring(ITS_OBJECT)];
    let unknown = [create(1, EVENT), ring(ITS_OBJECT), ring(ITS_OBJECT + 1)];
    let gone = [create(1, EVENT), destroy(ITS_OBJECT as u32), ring(ITS_OBJECT)];
    let on_a_device = [create(1, EVENT), Message::new(Command::DestroyDevice).u32(0, 1), ring(ITS_OBJECT)];
    for (name, messages, heard, goes_on) in [
        ("made", made, 2, true),
        ("on another device", on_another, 1, true),
        ("two by one handle", twice, 0, false),
        ("one that isn't there", unknown, 1, false),
        ("one that is gone", gone, 0, false),
        ("one whose device is gone", on_a_device, 0, false),
    ] {
        let guest = guest_with(RINGING, MOST_LOOKS);
        let one = guest.program();
        for message in &messages {
            guest.ask(one, message);
        }
        // What came before this has been dealt with then.
        let next = guest.ask(one, &Message::new(Command::DestroyDevice).u32(0, 9));
        assert_eq!(next == [0; 4], goes_on, "{name}");
        assert_eq!(told(&guest), vec![wakes(EVENT); heard], "{name}");
        guest.end(one);
        guest.is_at_rest();
        assert_eq!(guest.card.programs.common().asked.load(Ordering::Relaxed), 0, "{name}");
    }
}

/// A process that says it on and on fills nothing up, and the others' get there.
#[test]
fn an_event_waits_once_for_room_on_the_way_to_the_guest() {
    let line = Arc::new(Line::new(Arc::default()));
    let channel = CardChannel::new(Role::Global, Arc::clone(&line), Arc::new(tables::Nobody));
    // There is room for one.
    let ring = InMemoryVmbusChannel::new(1, 60);
    channel.on_open(ring.handle(), &[0; 120]).unwrap();
    let (one, other) = (EVENT, EVENT + 1);
    let once = |event| Notice::WakeEvent { event, release: 1 };
    line.wake(one);
    for _ in 0..1000 {
        line.wake(one);
        line.wake(other);
    }
    // These are owed, each of them.
    line.notice(once(one));
    line.notice(once(one));
    channel.start().unwrap();
    let mut heard = Vec::new();
    let until = Instant::now() + PATIENCE;
    while heard.len() < 5 {
        heard.extend(std::iter::from_fn(|| ring.pop_to_guest()).map(|packet| packet.payload));
        assert!(Instant::now() < until, "{} came", heard.len());
        thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(heard, [wakes(one), wakes(one), wakes(other), processes::wake(one), processes::wake(one)]);
    // The guest has seen those, so the next is a new one.
    line.wake(one);
    thread::sleep(Duration::from_millis(50));
    assert_eq!(ring.pop_to_guest().map(|packet| packet.payload), Some(wakes(one)));
    assert!(ring.pop_to_guest().is_none());
}
