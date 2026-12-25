//! Waits for the card. Windows sets an event when a fence gets there, and one of its own threads, which can
//! watch many events, then does what was to be done.

use std::ffi::c_void;
use std::io;
use std::os::windows::io::{AsHandle, AsRawHandle, BorrowedHandle, FromRawHandle, OwnedHandle};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use windows_sys::Win32::Foundation::{FILETIME, WAIT_OBJECT_0};
use windows_sys::Win32::System::Threading::{
    CloseThreadpoolWait, CreateEventW, CreateThreadpoolWait, PTP_CALLBACK_INSTANCE, PTP_WAIT,
    SetThreadpoolWait, WaitForSingleObject, WaitForThreadpoolWaitCallbacks,
};

use crate::objects::lock;

/// A guest's kernel has a wait or two for each of its threads. This many are a guest gone wrong.
const MOST_WAITS: usize = 16 * 1024;

/// An event without a name.
pub struct Event(OwnedHandle);

impl Event {
    pub fn new() -> io::Result<Self> {
        // SAFETY: no attributes and no name. It resets by itself, and isn't set.
        let handle = unsafe { CreateEventW(std::ptr::null(), 0, 0, std::ptr::null()) };
        if handle.is_null() {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: made just now, for this to own.
        Ok(Self(unsafe { OwnedHandle::from_raw_handle(handle) }))
    }
}

impl AsHandle for Event {
    fn as_handle(&self) -> BorrowedHandle<'_> {
        self.0.as_handle()
    }
}

struct Waiting {
    /// Closed once the wait is over.
    _event: Event,
    /// Hears whether the event was set.
    then: Box<dyn FnOnce(bool) + Send>,
    count: Arc<AtomicUsize>,
}

/// The waits of one program.
#[derive(Default)]
pub struct Waits {
    count: Arc<AtomicUsize>,
}

impl Waits {
    /// Whether one more may be started.
    pub fn has_room(&self) -> bool {
        self.count.load(Ordering::Relaxed) < MOST_WAITS
    }

    /// Runs `then` on another thread once the event is set. It may take as long as it likes to get there.
    pub fn when_set(&self, event: Event, then: impl FnOnce() + Send + 'static) -> io::Result<()> {
        self.start(event, None, Box::new(move |_| then()))
    }

    /// Runs `then` on another thread once the event is set or the time is up, and tells it whether it was set.
    pub fn when_set_within(
        &self,
        limit: Duration,
        event: Event,
        then: impl FnOnce(bool) + Send + 'static,
    ) -> io::Result<()> {
        self.start(event, Some(limit), Box::new(then))
    }

    fn start(
        &self,
        event: Event,
        limit: Option<Duration>,
        then: Box<dyn FnOnce(bool) + Send>,
    ) -> io::Result<()> {
        let handle = event.0.as_raw_handle();
        let waiting = Box::new(Waiting { _event: event, then, count: Arc::clone(&self.count) });
        let context = Box::into_raw(waiting);
        // SAFETY: the function below takes this very pointer, once. No environment means the process's own pool.
        let wait = unsafe { CreateThreadpoolWait(Some(is_set), context.cast(), std::ptr::null()) };
        if wait == 0 {
            let error = io::Error::last_os_error();
            // SAFETY: from `into_raw` above, and nobody was given it.
            drop(unsafe { Box::from_raw(context) });
            return Err(error);
        }
        self.count.fetch_add(1, Ordering::Relaxed);
        // From now on, in steps of 100 ns, which Windows takes as a number below zero.
        let limit = limit.map(|limit| -i64::try_from(limit.as_nanos() / 100).unwrap_or(i64::MAX));
        let limit =
            limit.map(|limit| FILETIME { dwLowDateTime: limit as u32, dwHighDateTime: (limit >> 32) as u32 });
        let limit = limit.as_ref().map_or(std::ptr::null(), std::ptr::from_ref);
        // SAFETY: the wait was made just now, and the event stays open until the function has run. Windows reads
        // the time in this call. Without one it waits for good.
        unsafe { SetThreadpoolWait(wait, handle, limit) };
        Ok(())
    }
}

unsafe extern "system" fn is_set(
    _instance: PTP_CALLBACK_INSTANCE,
    context: *mut c_void,
    wait: PTP_WAIT,
    result: u32,
) {
    // SAFETY: the pointer that `when_set` gave. A wait runs this once each time it's set or its
    // time is up, and only one of these comes.
    let waiting = unsafe { Box::from_raw(context.cast::<Waiting>()) };
    // SAFETY: the wait that runs this, which may be closed from here and is used no more.
    unsafe { CloseThreadpoolWait(wait) };
    waiting.count.fetch_sub(1, Ordering::Relaxed);
    (waiting.then)(result == WAIT_OBJECT_0);
}

struct Rung {
    event: Event,
    then: Box<dyn Fn() + Send + Sync>,
    is_over: Mutex<bool>,
}

/// An event that Windows may set again and again, and what is to be done each time. If it's set twice before anybody
/// gets to it, that is once, as it is for whoever waits for an event.
///
/// Taking it down waits for what is being done at that moment. So nothing that is done for it may ever drop a bell, or
/// a [`SyncObject`](crate::objects::SyncObject), which may have one: that would wait for itself.
pub struct Bell {
    wait: PTP_WAIT,
    /// Windows' threads have its address until the wait is closed. Null once it was taken down.
    rung: *mut Rung,
    count: Arc<AtomicUsize>,
}

// SAFETY: what is behind the pointer may be used by any thread, and only dropping the bell takes it away.
unsafe impl Send for Bell {}
// SAFETY: as above.
unsafe impl Sync for Bell {}

impl Bell {
    /// It counts as one of the waits for as long as it's there.
    pub fn new(waits: &Waits, then: impl Fn() + Send + Sync + 'static) -> io::Result<Self> {
        let rung = Rung { event: Event::new()?, then: Box::new(then), is_over: Mutex::new(false) };
        let handle = rung.event.0.as_raw_handle();
        let rung = Box::into_raw(Box::new(rung));
        // SAFETY: the function below only looks at what this points to, which stays until the wait is closed. No
        // environment means the process's own pool.
        let wait = unsafe { CreateThreadpoolWait(Some(rings), rung.cast(), std::ptr::null()) };
        if wait == 0 {
            let error = io::Error::last_os_error();
            // SAFETY: from `into_raw` above, and nobody was given it.
            drop(unsafe { Box::from_raw(rung) });
            return Err(error);
        }
        waits.count.fetch_add(1, Ordering::Relaxed);
        // SAFETY: the wait was made just now, and the event stays open for longer than it.
        unsafe { SetThreadpoolWait(wait, handle, std::ptr::null()) };
        Ok(Self { wait, rung, count: Arc::clone(&waits.count) })
    }

    /// The event alone, for an object that is still there and may set it. Nobody hears of that any more, and all that it
    /// was set for before has been done.
    pub fn quiet(mut self) -> Event {
        self.take_down().expect("it's taken down only here and as it's dropped")
    }

    fn take_down(&mut self) -> Option<Event> {
        if self.rung.is_null() {
            return None;
        }
        // SAFETY: from `into_raw`, and given back only below.
        let rung = unsafe { &*self.rung };
        let mut is_over = lock(&rung.is_over);
        *is_over = true;
        // SAFETY: the bell's own wait. Nobody starts it again after this, as they look first.
        unsafe { SetThreadpoolWait(self.wait, std::ptr::null_mut(), std::ptr::null()) };
        drop(is_over);
        // SAFETY: the same. Once those that are under way are through, no thread has the pointer any more.
        unsafe {
            WaitForThreadpoolWaitCallbacks(self.wait, 0);
            CloseThreadpoolWait(self.wait);
        }
        // SAFETY: nobody else has it, by the above, and neither does the bell from here on.
        let rung = unsafe { Box::from_raw(std::mem::replace(&mut self.rung, std::ptr::null_mut())) };
        // SAFETY: an open event, and no time to wait.
        if unsafe { WaitForSingleObject(rung.event.0.as_raw_handle(), 0) } == WAIT_OBJECT_0 {
            (rung.then)();
        }
        self.count.fetch_sub(1, Ordering::Relaxed);
        Some(rung.event)
    }
}

impl AsHandle for Bell {
    fn as_handle(&self) -> BorrowedHandle<'_> {
        // SAFETY: it's there until the bell is taken down, and nobody can ask then.
        unsafe { &*self.rung }.event.as_handle()
    }
}

impl Drop for Bell {
    /// Once this returns nothing more is done for the event, and all that it was set for before has been.
    fn drop(&mut self) {
        self.take_down();
    }
}

unsafe extern "system" fn rings(
    _instance: PTP_CALLBACK_INSTANCE,
    context: *mut c_void,
    wait: PTP_WAIT,
    _result: u32,
) {
    // SAFETY: the pointer that `Bell::new` gave. It's good until all of these are through.
    let rung = unsafe { &*context.cast::<Rung>() };
    (rung.then)();
    let is_over = lock(&rung.is_over);
    if !*is_over {
        // SAFETY: the wait that runs this, which is closed only after it, and an event that is there as long.
        unsafe { SetThreadpoolWait(wait, rung.event.0.as_raw_handle(), std::ptr::null()) };
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;
    use std::time::Duration;

    use windows_sys::Win32::System::Threading::SetEvent;

    use super::*;

    #[test]
    fn many_waits_end_in_the_order_their_events_are_set() {
        let waits = Waits::default();
        let (told, heard) = mpsc::channel();
        let mut handles = Vec::new();
        for number in 0..200 {
            let event = Event::new().unwrap();
            handles.push(event.as_handle().try_clone_to_owned().unwrap());
            let told = told.clone();
            waits.when_set(event, move || told.send(number).unwrap()).unwrap();
        }
        assert_eq!(waits.count.load(Ordering::Relaxed), 200);
        for (number, handle) in handles.iter().enumerate().rev() {
            // SAFETY: an open event.
            assert_ne!(unsafe { SetEvent(handle.as_raw_handle()) }, 0);
            assert_eq!(heard.recv_timeout(Duration::from_secs(20)), Ok(number));
        }
        assert_eq!(waits.count.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn a_wait_with_a_limit_ends_either_way() {
        let waits = Waits::default();
        let (told, heard) = mpsc::channel();
        let (never, set) = (Event::new().unwrap(), Event::new().unwrap());
        // SAFETY: an open event.
        assert_ne!(unsafe { SetEvent(set.as_handle().as_raw_handle()) }, 0);
        for (event, limit) in [(set, 20_000), (never, 1)] {
            let told = told.clone();
            let limit = Duration::from_millis(limit);
            waits.when_set_within(limit, event, move |in_time| told.send(in_time).unwrap()).unwrap();
            assert_eq!(heard.recv_timeout(Duration::from_secs(20)), Ok(limit.as_secs() > 1));
        }
        assert_eq!(waits.count.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn a_bell_rings_each_time_and_never_after_it_was_taken_down() {
        let waits = Waits::default();
        let (told, heard) = mpsc::channel();
        let told = Mutex::new(told);
        let bell = Bell::new(&waits, move || lock(&told).send(()).unwrap()).unwrap();
        // SAFETY: an open event.
        let ring = |event: &OwnedHandle| assert_ne!(unsafe { SetEvent(event.as_raw_handle()) }, 0);
        let event = bell.as_handle().try_clone_to_owned().unwrap();
        for _ in 0..100 {
            ring(&event);
            assert_eq!(heard.recv_timeout(Duration::from_secs(20)), Ok(()));
        }
        assert!(heard.try_recv().is_err(), "once for each");
        assert_eq!(waits.count.load(Ordering::Relaxed), 1);
        drop(bell);
        ring(&event);
        // Its end of the channel is gone too.
        assert_eq!(heard.recv_timeout(Duration::from_secs(20)), Err(mpsc::RecvTimeoutError::Disconnected));
        assert_eq!(waits.count.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn an_event_that_outlives_its_bell_can_still_be_set() {
        let waits = Waits::default();
        let done = Arc::new(AtomicUsize::new(0));
        let count = Arc::clone(&done);
        let bell = Bell::new(&waits, move || _ = count.fetch_add(1, Ordering::Relaxed)).unwrap();
        // SAFETY: an open event.
        let ring = |event: BorrowedHandle<'_>| assert_ne!(unsafe { SetEvent(event.as_raw_handle()) }, 0);
        ring(bell.as_handle());
        let event = bell.quiet();
        ring(event.as_handle());
        std::thread::sleep(Duration::from_millis(50));
        assert_eq!((done.load(Ordering::Relaxed), Arc::strong_count(&done)), (1, 1));
        assert_eq!(waits.count.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn what_a_bell_was_rung_for_is_done_before_it_is_gone() {
        let waits = Waits::default();
        for round in 0..500 {
            let done = Arc::new(AtomicUsize::new(0));
            let count = Arc::clone(&done);
            let bell = Bell::new(&waits, move || _ = count.fetch_add(1, Ordering::Relaxed)).unwrap();
            // SAFETY: an open event.
            assert_ne!(unsafe { SetEvent(bell.as_handle().as_raw_handle()) }, 0);
            drop(bell);
            assert_eq!(done.load(Ordering::Relaxed), 1, "round {round}");
        }
    }
}
