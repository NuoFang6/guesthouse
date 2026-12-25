//! What the starter knows of the card: how often it was reset, and how much of its memory each program's process has.
//! A VMM in its sandbox can't ask Windows for either.

use std::collections::BTreeSet;
use std::os::windows::io::BorrowedHandle;
use std::sync::{Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use super::words::Looked;
use super::{LAST_WORD, UNCOUNTED};
use crate::counts::Card;
use crate::resets::{Counted, TooMany};

/// How often Windows is asked.
pub const LOOK_EVERY: Duration = Duration::from_millis(500);
/// A count that is older says nothing of now.
const FRESH: Duration = Duration::from_secs(3);
/// How long a program that is to start waits for a count. The first takes as long as Windows needs to find the card.
const WAITS: Duration = Duration::from_secs(if cfg!(test) { 1 } else { 10 });
/// Why there is no count then.
const NO_ANSWER: &str = "its driver doesn't answer";
/// By then the VMM has ended the programs that nobody counts resets for, if it does as it should.
pub const TOO_LATE: Duration =
    if cfg!(test) { Duration::from_secs(1) } else { UNCOUNTED.saturating_add(LAST_WORD) };
/// Reasons why Windows doesn't say how much memory a process has that the log is told.
const MOST_REASONS: usize = 8;

#[derive(Default)]
struct State {
    counted: Counted,
    /// When Windows last said its count.
    when: Option<Instant>,
    /// Why it said none when it was last asked.
    why: Option<String>,
    looked: Looked,
    /// Why it didn't say how much memory a process has, each once.
    reasons: BTreeSet<String>,
}

/// Why no program may start.
#[derive(Debug, PartialEq, Eq)]
pub enum NotNow {
    TooMany,
    Uncounted(String),
}

pub struct Watch {
    card: Box<dyn Card>,
    state: Mutex<State>,
    changed: Condvar,
}

impl Watch {
    pub fn new(card: Box<dyn Card>) -> Self {
        Self { card, state: Mutex::default(), changed: Condvar::new() }
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Asks for the count, and says what was too many if that is so. Only one thread may do this, or two counts could
    /// be noted in the wrong order. Nothing is locked while Windows takes its time.
    pub fn count(&self) -> Option<TooMany> {
        let count = self.card.resets();
        let mut state = self.state();
        let now = Instant::now();
        let too_many = state
            .counted
            .next(count.as_ref().copied().map_err(String::as_str), now, |line| eprintln!("{line}"));
        state.why = count.as_ref().err().cloned();
        if count.is_ok() {
            state.when = Some(now);
            state.looked.times += 1;
        }
        state.looked.too_many = state.looked.too_many.or(too_many);
        self.changed.notify_all();
        state.looked.too_many
    }

    /// Asks how much memory each of these processes has, which go by Windows' numbers for them.
    pub fn weigh<'a>(&self, processes: impl Iterator<Item = (u32, BorrowedHandle<'a>)>) {
        let (mut memory, mut reasons) = (Vec::new(), Vec::new());
        for (number, process) in processes {
            let bytes = self.card.memory_of(process);
            memory.push((number, bytes.as_ref().ok().copied()));
            reasons.extend(bytes.err());
        }
        let mut state = self.state();
        state.looked.memory = memory;
        for why in reasons {
            if state.reasons.len() < MOST_REASONS && !state.reasons.contains(&why) {
                eprintln!(
                    "Windows gives no number for a program's memory on the graphics card, maybe as it uses none: {why}"
                );
                state.reasons.insert(why);
            }
        }
    }

    pub fn looked(&self) -> Looked {
        self.state().looked.clone()
    }

    /// Whether a program may start, or why not. None does while there is no count of the card's resets.
    pub fn may_start(&self) -> Result<(), NotNow> {
        let until = Instant::now() + WAITS;
        let mut state = self.state();
        loop {
            if state.looked.too_many.is_some() {
                return Err(NotNow::TooMany);
            }
            if let Some(why) = &state.why {
                return Err(NotNow::Uncounted(why.clone()));
            }
            // Windows may take its time for the next one, and says nothing until then.
            if state.counted.is_counting() && state.when.is_some_and(|when| when.elapsed() < FRESH) {
                return Ok(());
            }
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(NotNow::Uncounted(NO_ANSWER.into()));
            }
            state = self.changed.wait_timeout(state, left).unwrap_or_else(|e| e.into_inner()).0;
        }
    }

    /// Whether the guest's programs have gone on for too long without a count, and the VMM hasn't ended them. It's
    /// said once.
    pub fn is_too_late(&self) -> bool {
        self.state().counted.is_too_late(Instant::now(), TOO_LATE)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc::{Receiver, Sender, channel};
    use std::thread;

    use super::*;
    use crate::handles::this_process;

    /// It says what the test says next, and waits for that.
    struct Slow {
        asked: Sender<()>,
        says: Mutex<Receiver<u32>>,
    }

    impl Card for Slow {
        fn resets(&self) -> Result<u32, String> {
            self.asked.send(()).unwrap();
            self.says.lock().unwrap().recv().map_err(|e| e.to_string())
        }

        fn memory_of(&self, _: BorrowedHandle<'_>) -> Result<u64, String> {
            Err("it has none".into())
        }
    }

    fn slow() -> (Watch, Receiver<()>, Sender<u32>) {
        let ((asked, was_asked), (say, says)) = (channel(), channel());
        (Watch::new(Box::new(Slow { asked, says: Mutex::new(says) })), was_asked, say)
    }

    /// The VMM asks what the starter has seen, and has to get an answer also while Windows gives none.
    #[test]
    fn what_was_seen_is_said_while_windows_takes_its_time() {
        let (watch, was_asked, say) = slow();
        thread::scope(|scope| {
            scope.spawn(|| [(); 2].map(|()| watch.count()));
            was_asked.recv().unwrap();
            assert_eq!(watch.looked(), Looked::default());
            assert_eq!(watch.may_start(), Err(NotNow::Uncounted(NO_ANSWER.into())));
            say.send(3).unwrap();
            was_asked.recv().unwrap();
            assert_eq!(watch.may_start(), Ok(()));
            assert_eq!(watch.looked().times, 1);
            say.send(9).unwrap();
        });
        let looked = watch.looked();
        assert_eq!((looked.times, looked.too_many), (2, Some(TooMany::WithinAMinute)));
        assert_eq!(watch.may_start(), Err(NotNow::TooMany));
    }

    #[test]
    fn memory_that_windows_says_nothing_of_is_not_none() {
        let (watch, _was_asked, _say) = slow();
        watch.weigh([(7, this_process())].into_iter());
        assert_eq!(watch.looked().memory, [(7, None)]);
        assert_eq!(watch.state().reasons.len(), 1);
        watch.weigh(std::iter::empty());
        assert_eq!(watch.looked().memory, []);
    }
}
