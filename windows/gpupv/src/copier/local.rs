//! The copier on threads of this process, with the same words and the same limits, for tests and for a try on a
//! card without a guest.

use std::collections::HashMap;
use std::io;
use std::os::windows::io::{BorrowedHandle, IntoRawHandle, OwnedHandle};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;

use super::host::{Asker, Caller, Host, Owner, Pipes, Place, Process, State};
use super::wire::{Model, Order, Screen, Word};
use super::{Started, serve, start};
use crate::picture::ScreensCopies;
use crate::picture::pages::View;
use crate::picture::{Copier, CopierSays, Said};

/// What becomes of the next copy.
pub type Holds = Arc<dyn Fn() -> ScreensCopies + Send + Sync>;

struct Threads {
    holds: Holds,
    /// One that was started before, for the first of them.
    started: Mutex<Option<Started>>,
}

/// It ends by itself when its pipe is closed.
struct Thread;

impl Place for Threads {
    type Process = Thread;

    fn start(&self) -> io::Result<(Thread, Pipes)> {
        let (input, to) = io::pipe()?;
        let (from, output) = io::pipe()?;
        let holds = Arc::clone(&self.holds);
        let started = self.started.lock().unwrap().take();
        thread::Builder::new().name("copier".into()).spawn(move || {
            let start = |screen| started.map_or_else(|| start(screen), Ok);
            let served = serve(input, output, start, |direct3d| direct3d.hold_up(holds()));
            served.unwrap_or_else(|e| eprintln!("the copier: {e}"));
        })?;
        Ok((Thread, (Box::new(to), Box::new(from))))
    }
}

impl Process for Thread {
    fn give_surface(&self, surface: BorrowedHandle<'_>) -> io::Result<u64> {
        Ok(surface.try_clone_to_owned()?.into_raw_handle().expose_provenance() as u64)
    }

    fn give_buffer(&self, section: BorrowedHandle<'_>) -> io::Result<u64> {
        self.give_surface(section)
    }
}

#[derive(Default)]
struct Heard {
    buffer: Option<Arc<View>>,
    waiting: HashMap<u64, CopierSays>,
    state: Option<State>,
}

struct Ear(Arc<Mutex<Heard>>);

struct Keeper {
    heard: Arc<Mutex<Heard>>,
    changed: Arc<Condvar>,
    logs: Box<dyn Fn(&State) + Send>,
}

impl Asker for Ear {
    fn buffer(&self, section: BorrowedHandle<'_>, _bytes: u64) {
        self.0.lock().unwrap().buffer = Some(Arc::new(View::of(section).unwrap()));
    }

    fn answer(&self, word: Word) {
        let mut heard = self.0.lock().unwrap();
        let buffer = heard.buffer.clone();
        let (number, said) = match word {
            Word::Copied { number, made } => (number, Said::Copied(made, buffer.unwrap())),
            Word::NotCopied { number, kind, why } => (number, Said::Not(kind, why)),
            Word::Modelled { number, data } => (number, Said::Model(data)),
            Word::Begun { number } => return heard.waiting.get_mut(&number).unwrap()(Said::Begun),
            word => panic!("{word:?}"),
        };
        let mut say = heard.waiting.remove(&number).unwrap();
        drop(heard);
        say(said);
    }
}

impl Owner for Keeper {
    fn now(&self, state: State) {
        (self.logs)(&state);
        self.heard.lock().unwrap().state = Some(state);
        self.changed.notify_all();
    }

    fn is_over(&self) -> bool {
        matches!(self.heard.lock().unwrap().state, Some(State::Ended { .. }))
    }
}

/// A copier and the VMM's side of it, both in this process.
pub struct Local {
    caller: Caller,
    _host: Host,
    heard: Arc<Mutex<Heard>>,
    changed: Arc<Condvar>,
}

impl Local {
    pub fn new(screen: Screen, holds: Holds, logs: impl Fn(&State) + Send + 'static) -> io::Result<Self> {
        Self::on(screen, None, holds, logs)
    }

    /// The same with a Direct3D that has started already.
    pub(crate) fn on(
        screen: Screen,
        started: Option<Started>,
        holds: Holds,
        logs: impl Fn(&State) + Send + 'static,
    ) -> io::Result<Self> {
        let place = Threads { holds, started: Mutex::new(started) };
        let (heard, changed) = (Arc::new(Mutex::default()), Arc::new(Condvar::new()));
        let keeper =
            Keeper { heard: Arc::clone(&heard), changed: Arc::clone(&changed), logs: Box::new(logs) };
        let host = Host::new(place, screen, keeper)?;
        Ok(Self { caller: host.asker(Ear(Arc::clone(&heard))), _host: host, heard, changed })
    }

    /// Starts it and waits until it's there. The host has a limit for that.
    pub fn is_ready(&self) -> Result<(), String> {
        self.caller.prepare();
        let heard = self.changed.wait_while(self.heard.lock().unwrap(), |heard| heard.state.is_none());
        match &heard.unwrap().state {
            Some(State::Ended { why, .. }) => Err(why.clone()),
            _ => Ok(()),
        }
    }
}

impl Copier for Local {
    fn prepare(&self) {
        self.caller.prepare();
    }

    fn open(&self, surface: u64, handle: OwnedHandle) {
        self.caller.open(surface, handle);
    }

    fn forget(&self, surface: u64) {
        self.caller.forget(surface);
    }

    fn copy(&self, order: Order, say: CopierSays) {
        self.heard.lock().unwrap().waiting.insert(order.number, say);
        self.caller.copy(order);
    }

    fn model(&self, model: Model, say: CopierSays) {
        self.heard.lock().unwrap().waiting.insert(model.number, say);
        self.caller.model(model);
    }
}
