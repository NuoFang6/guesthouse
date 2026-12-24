// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Graphics cards that fail on demand, as no test may bring a real one down. What they copy is copied by a real
//! one behind them, so a viewer sees it. They are only believed to be slow, lost, or not up to it.

use std::collections::BTreeMap;
use std::io;
use std::os::windows::io::{AsRawHandle, OwnedHandle};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::thread;
use std::time::Duration;

use windows::Win32::Graphics::Dxgi::IDXGIAdapter1;

use super::super::super::cards::{Card, Cards, Progress};
use super::super::super::gpu::{Direct3D, Gpu};
use super::super::super::view::View;
use crate::os::{RawObject, new_notify_event, signal_event, take_event};

type Hook = Box<dyn FnOnce() + Send>;

/// What a test has the cards do.
#[derive(Default)]
pub(crate) struct Rules {
    /// They can't make textures.
    pub(crate) refuse: Vec<String>,
    /// Their copies don't end.
    pub(crate) slow: Vec<String>,
    /// A copy never even returns.
    pub(crate) hang: bool,
    /// What the guest does right before the next copy, and right after it.
    pub(crate) before: Option<Hook>,
    pub(crate) after: Option<Hook>,
    /// Each time that one was opened.
    pub(crate) opened: Vec<String>,
    pub(crate) pictures: usize,
    pub(crate) textures: usize,
    devices: BTreeMap<String, Weak<Device>>,
}

/// Windows has one for each card in a process, as long as anything that was made with it is there.
pub(crate) struct Device {
    lost: AtomicBool,
}

struct Shared {
    rules: Mutex<Rules>,
    changed: OwnedHandle,
    hanging: AtomicUsize,
}

#[derive(Clone)]
pub(crate) struct StandIn {
    cards: Vec<(String, IDXGIAdapter1)>,
    shared: Arc<Shared>,
}

impl StandIn {
    /// For all that tests may use. If that is only the one that every PC has, it is there under a second name
    /// too, as a card that the next one can stand in for.
    pub(crate) fn for_all() -> Self {
        let shared = Shared {
            rules: Mutex::default(),
            changed: new_notify_event().unwrap(),
            hanging: AtomicUsize::new(0),
        };
        let mut cards = Direct3D.list().unwrap();
        if let [(_, software)] = &cards[..] {
            cards.insert(0, ("Another card".to_string(), software.clone()));
        }
        Self { cards, shared: Arc::new(shared) }
    }

    /// For the one that every PC has, which is a program of Windows.
    pub(crate) fn for_software() -> Self {
        let mut all = Self::for_all();
        all.cards.drain(..all.cards.len() - 1);
        all
    }

    pub(crate) fn names(&self) -> Vec<String> {
        let mut names: Vec<_> = self.cards.iter().map(|(name, _)| name.clone()).collect();
        names.dedup();
        names
    }

    pub(crate) fn rules(&self) -> MutexGuard<'_, Rules> {
        self.shared.rules.lock().unwrap()
    }

    /// Have the copies come to their end again.
    pub(crate) fn speed_up(&self) {
        self.rules().slow.clear();
        signal_event(self.changed()).unwrap();
    }

    /// Have Windows restart all cards, or so it seems.
    pub(crate) fn lose_all(&self) {
        for device in self.rules().devices.values().filter_map(Weak::upgrade) {
            device.lost.store(true, Ordering::SeqCst);
        }
        signal_event(self.changed()).unwrap();
    }

    /// Whether anything is left that was made with a card.
    pub(crate) fn in_use(&self) -> bool {
        self.rules().devices.values().any(|device| device.strong_count() > 0)
    }

    pub(crate) fn is_hanging(&self) -> bool {
        self.shared.hanging.load(Ordering::SeqCst) > 0
    }

    fn changed(&self) -> RawObject {
        self.shared.changed.as_raw_handle() as RawObject
    }
}

impl Cards for StandIn {
    type Adapter = (String, IDXGIAdapter1);
    type Card = StandInCard;

    fn list(&self) -> io::Result<Vec<(String, Self::Adapter)>> {
        Ok(self.cards.iter().map(|card| (card.0.clone(), card.clone())).collect())
    }

    fn open(&self, (name, adapter): &Self::Adapter) -> io::Result<StandInCard> {
        let mut rules = self.rules();
        rules.opened.push(name.clone());
        let device = match rules.devices.get(name).and_then(Weak::upgrade) {
            Some(device) if device.lost.load(Ordering::SeqCst) => {
                return Err(io::Error::other("the lost one is still in use"));
            }
            Some(device) => device,
            None => Arc::new(Device { lost: AtomicBool::new(false) }),
        };
        rules.devices.insert(name.clone(), Arc::downgrade(&device));
        Ok(StandInCard { name: name.clone(), real: Direct3D.open(adapter)?, device, all: self.clone() })
    }
}

pub(crate) struct StandInCard {
    name: String,
    real: Gpu,
    device: Arc<Device>,
    all: StandIn,
}

impl StandInCard {
    fn check(&self) -> io::Result<()> {
        let lost = self.device.lost.load(Ordering::SeqCst);
        if lost { Err(io::Error::other("the card is lost")) } else { Ok(()) }
    }

    fn is_slow(&self) -> bool {
        self.all.rules().slow.contains(&self.name)
    }
}

impl Card for StandInCard {
    type Picture = (<Gpu as Card>::Picture, Arc<Device>);
    type Texture = (<Gpu as Card>::Texture, Arc<Device>);

    unsafe fn picture(&self, view: &View) -> io::Result<Self::Picture> {
        self.check()?;
        self.all.rules().pictures += 1;
        // SAFETY: as the caller says.
        Ok((unsafe { self.real.picture(view) }?, Arc::clone(&self.device)))
    }

    fn texture(&self, width: u32, height: u32, fourcc: u32) -> io::Result<Self::Texture> {
        self.check()?;
        let mut rules = self.all.rules();
        if rules.refuse.contains(&self.name) {
            return Err(io::Error::other("it is told to refuse"));
        }
        rules.textures += 1;
        Ok((self.real.texture(width, height, fourcc)?, Arc::clone(&self.device)))
    }

    fn handle(texture: &Self::Texture) -> RawObject {
        Gpu::handle(&texture.0)
    }

    unsafe fn copy(&mut self, view: &View, from: &Self::Picture, to: &Self::Texture) -> io::Result<()> {
        self.check()?;
        let (hang, before, after) = {
            let mut rules = self.all.rules();
            (rules.hang, rules.before.take(), rules.after.take())
        };
        if hang {
            self.all.shared.hanging.fetch_add(1, Ordering::SeqCst);
            loop {
                thread::park();
            }
        }
        if let Some(before) = before {
            before();
        }
        take_event(self.all.changed());
        // SAFETY: as the caller says.
        unsafe { self.real.copy(view, &from.0, &to.0) }?;
        if let Some(after) = after {
            while self.real.progress() == Progress::UnderWay {
                thread::sleep(Duration::from_millis(1));
            }
            after();
        }
        Ok(())
    }

    fn progress(&mut self) -> Progress {
        if self.device.lost.load(Ordering::SeqCst) {
            // The real one is not, and what it uses goes now.
            while self.real.progress() == Progress::UnderWay {
                thread::sleep(Duration::from_millis(1));
            }
            return Progress::Lost;
        }
        if self.is_slow() { Progress::UnderWay } else { self.real.progress() }
    }

    fn event(&self) -> RawObject {
        if self.is_slow() { self.all.changed() } else { self.real.event() }
    }
}
