// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! What a program's process may have the guest's kernel told. The guest hears only what one of the program's messages
//! asked for, once for each, and only if that message was answered well: if not, the event may be gone. An event is
//! always one that the guest gave.
//!
//! A sync object can wake an event each time it's signaled. There the process says only which object that was, and the
//! event is the one that the guest gave for it. That holds from the answer which makes the object to the one that says
//! it's gone, whatever the process still says of it.

use std::collections::HashMap;

use guesthouse_messages::notice::Notice;
use guesthouse_messages::queue::PresentToken;
use guesthouse_messages::sync::{
    CreateSyncObject, KIND_CPU_NOTIFICATION, SignalSyncObject, WaitOnCpu, first_handle,
};
use guesthouse_messages::wire::u32_at;
use guesthouse_messages::{Command, HEADER_SIZE};

/// What a message has to do with what the guest is told.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Asks {
    /// This, once the card gets to where the message says.
    Once(Notice),
    /// To make an object on a device that wakes this event each time it's signaled.
    EachTime { device: u32, event: u64 },
    /// To take a sync object back.
    EndObject(u32),
    /// To take a device back, with all that is on it.
    EndDevice(u32),
}

pub fn asked_for(command: Command, message: &[u8]) -> Option<Asks> {
    match command {
        Command::WaitOnCpu => {
            let ask = WaitOnCpu::parse(message).ok()?;
            let release = u64::from(ask.release_event);
            Some(Asks::Once(Notice::WakeEvent { event: ask.event, release }))
        }
        Command::SignalSyncObject => {
            let ask = SignalSyncObject::parse(message).ok()?;
            ask.cpu_event.map(|event| Asks::Once(Notice::WakeEvent { event, release: 0 }))
        }
        Command::PresentToken => {
            let ask = PresentToken::parse(message).ok()?;
            Some(Asks::Once(Notice::PresentDone { token: ask.token }))
        }
        Command::CreateSyncObject => {
            const FLAGS: usize = HEADER_SIZE + 12;
            let ask = CreateSyncObject::parse(message).ok()?;
            // Windows makes none with any flags, so only one without is taken.
            let is_it = ask.kind == KIND_CPU_NOTIFICATION && u32_at(message, FLAGS) == Ok(0);
            let (device, event) = (first_handle(message).ok()?, ask.initial?);
            is_it.then_some(Asks::EachTime { device, event })
        }
        Command::DestroySyncObject => first_handle(message).ok().map(Asks::EndObject),
        Command::DestroyDevice => first_handle(message).ok().map(Asks::EndDevice),
        _ => None,
    }
}

/// The handle in an answer that says there is a new sync object. It's in there twice, and both have to be the same.
fn made(answer: &[u8]) -> Option<u32> {
    let [first, second] = [0, 4].map(|at| u32_at(answer, at).unwrap_or(0));
    (first == second && first != 0).then_some(first)
}

/// Whether an answer that begins with a status says that all went well, as the guest's kernel sees it.
pub fn is_well(answer: &[u8]) -> bool {
    u32_at(answer, 0).is_ok_and(|status| status.cast_signed() >= 0)
}

/// What becomes of it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Told {
    Now,
    /// Something is missing yet: the message's answer, or the process' word that it's time.
    Later,
    Never,
}

/// Of messages that ask for the same.
#[derive(Default)]
struct Count {
    unanswered: u32,
    /// How many of those the process has told of already, as it may.
    early: u32,
    /// They were answered well, and the process hasn't told of them.
    owed: u32,
}

/// An object that wakes an event.
struct Waker {
    device: u32,
    event: u64,
    /// The guest took it back without waiting for an answer, so it may have let go of the event already.
    is_taken_back: bool,
}

/// What the messages of one program asked for.
#[derive(Default)]
pub struct Notices {
    once: HashMap<Notice, Count>,
    /// By their handles.
    each_time: HashMap<u32, Waker>,
    /// How many notices are owed, and how many objects there are that wake an event.
    count: usize,
}

impl Notices {
    /// How many messages count on after their answers because of what is here.
    pub fn count(&self) -> usize {
        self.count
    }

    /// Such a message is on its way to the process. The guest may not wait for the answer.
    pub fn ask(&mut self, asks: Asks, waits: bool) {
        match asks {
            Asks::Once(notice) => self.once.entry(notice).or_default().unanswered += 1,
            Asks::EachTime { .. } => {}
            _ if waits => {}
            _ => self.each_of(asks).for_each(|(_, waker)| waker.is_taken_back = true),
        }
    }

    /// Those that end with this message.
    fn each_of(&mut self, asks: Asks) -> impl Iterator<Item = (&u32, &mut Waker)> {
        self.each_time.iter_mut().filter(move |(handle, waker)| match asks {
            Asks::EndObject(object) => **handle == object,
            Asks::EndDevice(device) => waker.device == device,
            _ => false,
        })
    }

    /// The process has answered such a message. What it says is told now, if anything is. The error is that it can't
    /// be true.
    pub fn answered(&mut self, asks: Asks, answer: &[u8]) -> Result<Option<Notice>, &'static str> {
        match asks {
            Asks::Once(notice) => {
                let told = self.once_answered(notice, is_well(answer));
                return Ok((told == Told::Now).then_some(notice));
            }
            Asks::EachTime { device, event } => {
                let Some(object) = made(answer) else { return Ok(None) };
                let waker = Waker { device, event, is_taken_back: false };
                if self.each_time.insert(object, waker).is_some() {
                    return Err("two sync objects by one handle");
                }
                self.count += 1;
            }
            // Whatever the answer is, the guest has let go of it.
            Asks::EndObject(_) | Asks::EndDevice(_) => {
                let ended: Vec<u32> = self.each_of(asks).map(|(&handle, _)| handle).collect();
                self.count -= ended.len();
                for object in ended {
                    self.each_time.remove(&object);
                }
            }
        }
        Ok(None)
    }

    /// The process says that this object was signaled: whether it may, and the event to wake for it.
    pub fn rang(&self, object: u32) -> Option<Option<u64>> {
        self.each_time.get(&object).map(|waker| (!waker.is_taken_back).then_some(waker.event))
    }

    fn once_answered(&mut self, notice: Notice, well: bool) -> Told {
        self.change(notice, |count| {
            count.unanswered = count.unanswered.checked_sub(1)?;
            if !well {
                count.early = count.early.min(count.unanswered);
                return None;
            }
            if count.early > 0 {
                count.early -= 1;
                return Some(Told::Now);
            }
            count.owed += 1;
            Some(Told::Later)
        })
    }

    /// The process says that it's time.
    pub fn told(&mut self, notice: Notice) -> Told {
        self.change(notice, |count| {
            if count.owed > 0 {
                count.owed -= 1;
                return Some(Told::Now);
            }
            count.early = Some(count.early + 1).filter(|&early| early <= count.unanswered)?;
            Some(Told::Later)
        })
    }

    fn change(&mut self, notice: Notice, how: impl FnOnce(&mut Count) -> Option<Told>) -> Told {
        let Some(count) = self.once.get_mut(&notice) else { return Told::Never };
        let owed = count.owed as usize;
        let told = how(count);
        self.count = self.count - owed + count.owed as usize;
        if count.unanswered == 0 && count.owed == 0 {
            self.once.remove(&notice);
        }
        told.unwrap_or(Told::Never)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ONE: Notice = Notice::WakeEvent { event: 1, release: 1 };

    impl Notices {
        fn ask_once(&mut self) {
            self.ask(Asks::Once(ONE), true);
        }

        fn make(&mut self, device: u32, event: u64, object: u32) {
            let asks = Asks::EachTime { device, event };
            self.ask(asks, true);
            assert_eq!(self.answered(asks, &answer(object, object)), Ok(None));
        }

        fn end(&mut self, asks: Asks, status: u32) {
            self.ask(asks, true);
            assert_eq!(self.answered(asks, &status.to_le_bytes()), Ok(None));
        }
    }

    fn answer(first: u32, second: u32) -> Vec<u8> {
        let mut answer = [first.to_le_bytes(), second.to_le_bytes()].concat();
        answer.resize(32, 0);
        answer
    }

    #[test]
    fn an_object_wakes_its_event_each_time_until_it_is_gone() {
        let mut notices = Notices::default();
        assert_eq!(notices.rang(7), None, "nobody made it");
        notices.make(1, 0xE7, 7);
        notices.make(1, 0xE8, 8);
        notices.make(2, 0xE9, 9);
        assert_eq!(notices.count(), 3);
        for _ in 0..3 {
            assert_eq!(
                [7, 8, 9].map(|object| notices.rang(object)),
                [0xE7, 0xE8, 0xE9].map(|e| Some(Some(e)))
            );
        }
        // The guest waits for the answer, and has the event until then. Also if it's told that this went wrong.
        notices.ask(Asks::EndObject(7), true);
        assert_eq!(notices.rang(7), Some(Some(0xE7)));
        assert_eq!(notices.answered(Asks::EndObject(7), &0xC000_000Du32.to_le_bytes()), Ok(None));
        assert_eq!((notices.rang(7), notices.rang(8), notices.count()), (None, Some(Some(0xE8)), 2));
        // Its handle can come again.
        notices.make(2, 0xEA, 7);
        assert_eq!(notices.rang(7), Some(Some(0xEA)));

        notices.end(Asks::EndDevice(2), 0);
        assert_eq!([7, 8, 9].map(|object| notices.rang(object)), [None, Some(Some(0xE8)), None]);
        // If the guest doesn't wait, the process may still say it, and nobody is told.
        notices.ask(Asks::EndDevice(1), false);
        assert_eq!(notices.rang(8), Some(None));
        assert_eq!(notices.answered(Asks::EndDevice(1), &[0; 4]), Ok(None));
        assert_eq!((notices.rang(8), notices.count()), (None, 0));
    }

    #[test]
    fn only_an_object_that_was_made_wakes_an_event() {
        let mut notices = Notices::default();
        let asks = Asks::EachTime { device: 1, event: 5 };
        // Both have to be the same.
        for (first, second) in [(0, 0), (7, 8), (0, 7), (7, 0)] {
            assert_eq!(notices.answered(asks, &answer(first, second)), Ok(None));
            assert_eq!([7, 8].map(|object| notices.rang(object)), [None; 2]);
        }
        assert_eq!(notices.answered(asks, &[]), Ok(None));
        notices.make(1, 5, 7);
        assert!(notices.answered(asks, &answer(7, 7)).is_err(), "it's there already");
        // It isn't the same as being woken once by a message, though it's the same event.
        assert_eq!(notices.told(Notice::WakeEvent { event: 5, release: 0 }), Told::Never);

        let message = |kind: u32, flags: u32| {
            let mut message = vec![0; HEADER_SIZE];
            [9, 0, kind, flags, 5, 0].into_iter().for_each(|word: u32| message.extend(word.to_le_bytes()));
            asked_for(Command::CreateSyncObject, &message)
        };
        assert_eq!(message(KIND_CPU_NOTIFICATION, 0), Some(Asks::EachTime { device: 9, event: 5 }));
        assert_eq!([message(KIND_CPU_NOTIFICATION, 1), message(5, 0)], [None; 2]);
    }

    #[test]
    fn each_message_brings_one_notice_if_it_was_answered_well() {
        let mut notices = Notices::default();
        assert_eq!(notices.told(ONE), Told::Never);

        // In either order.
        notices.ask_once();
        assert_eq!([notices.once_answered(ONE, true), notices.told(ONE)], [Told::Later, Told::Now]);
        assert_eq!(notices.told(ONE), Told::Never);
        notices.ask_once();
        assert_eq!([notices.told(ONE), notices.once_answered(ONE, true)], [Told::Later, Told::Now]);
        assert_eq!(notices.told(ONE), Told::Never);

        // The same event again and again, and one of the messages was refused.
        (0..3).for_each(|_| notices.ask_once());
        assert_eq!([(); 4].map(|()| notices.told(ONE)), [Told::Later, Told::Later, Told::Later, Told::Never]);
        let answers = [false, true, true].map(|well| notices.once_answered(ONE, well));
        assert_eq!(answers, [Told::Never, Told::Now, Told::Now]);
        assert_eq!(notices.told(ONE), Told::Never);

        // To let go of an event is another matter than to wake it.
        notices.ask_once();
        notices.once_answered(ONE, true);
        assert_eq!(notices.told(Notice::WakeEvent { event: 1, release: 0 }), Told::Never);
        assert_eq!(notices.told(Notice::PresentDone { token: [1, 1, 0] }), Told::Never);
        assert_eq!(notices.told(ONE), Told::Now);
        assert!(notices.once.is_empty() && notices.count() == 0);
    }
}
