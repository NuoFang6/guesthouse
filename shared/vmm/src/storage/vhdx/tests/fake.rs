// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! A file in memory that remembers each write, so that a test can cut the power after any of them, or have one
//! of them fail.

use std::collections::HashMap;
use std::io;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use super::super::bits::{PAGE, Page};

#[derive(Clone)]
pub(super) enum Event {
    Write(u64, Vec<u8>),
    Length(u64),
    /// Everything before it is on the disk.
    Sync,
    /// A sync that failed. What it was for is on the disk or lost, and no later one changes that.
    Lost,
    /// Something the test wants to know the time of.
    Mark,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Kind {
    Write,
    Length,
    Sync,
}

/// What is in the file. Pages nobody wrote to are zeros.
#[derive(Clone, Default)]
pub(super) struct Image {
    pub(super) len: u64,
    pages: HashMap<u64, Arc<Page>>,
}

impl Image {
    pub(super) fn of(bytes: &[u8]) -> Self {
        let mut image = Self { len: bytes.len() as u64, pages: HashMap::new() };
        image.write(0, bytes);
        image
    }

    pub(super) fn bytes(&self) -> Vec<u8> {
        let mut bytes = vec![0; self.len as usize];
        self.read(0, &mut bytes);
        bytes
    }

    /// Calls `each` with the parts of `len` bytes at `at`: the page, where in it, and which bytes.
    fn parts(at: u64, len: usize, mut each: impl FnMut(u64, usize, std::ops::Range<usize>)) {
        let mut done = 0;
        while done < len {
            let here = at + done as u64;
            let within = (here % PAGE as u64) as usize;
            let n = (PAGE - within).min(len - done);
            each(here / PAGE as u64, within, done..done + n);
            done += n;
        }
    }

    fn read(&self, at: u64, buf: &mut [u8]) {
        Self::parts(at, buf.len(), |page, within, bytes| match self.pages.get(&page) {
            Some(page) => {
                let n = bytes.len();
                buf[bytes].copy_from_slice(&page[within..within + n]);
            }
            None => buf[bytes].fill(0),
        });
    }

    pub(super) fn write(&mut self, at: u64, data: &[u8]) {
        Self::parts(at, data.len(), |page, within, bytes| {
            let part = &data[bytes];
            if self.pages.contains_key(&page) || part.iter().any(|byte| *byte != 0) {
                let page = self.pages.entry(page).or_insert_with(|| Arc::new([0; PAGE]));
                Arc::make_mut(page)[within..within + part.len()].copy_from_slice(part);
            }
        });
    }
}

#[derive(Default)]
struct State {
    image: Image,
    events: Vec<Event>,
    /// How many more writes, lengths and syncs succeed.
    left: Option<usize>,
    /// How many more of this kind succeed until one fails, and how long that takes to say so.
    once: Option<(Kind, usize, Duration)>,
    /// What had happened when it did.
    failed: Option<usize>,
}

#[derive(Default)]
pub(in super::super) struct Fake(Mutex<State>);

impl Fake {
    pub(super) fn new(image: Image) -> Self {
        Self(Mutex::new(State { image, ..State::default() }))
    }

    pub(super) fn image(&self) -> Image {
        self.0.lock().unwrap().image.clone()
    }

    pub(super) fn events(&self) -> Vec<Event> {
        self.0.lock().unwrap().events.clone()
    }

    pub(super) fn event_count(&self) -> usize {
        self.0.lock().unwrap().events.len()
    }

    /// The disk takes `count` more events and then nothing any more.
    pub(super) fn fail_after(&self, count: usize) {
        self.0.lock().unwrap().left = Some(count);
    }

    /// After `count` more of its kind, one write, length or sync fails. All works again after it.
    pub(super) fn fail_once(&self, kind: Kind, count: usize, slowly: Duration) {
        self.0.lock().unwrap().once = Some((kind, count, slowly));
    }

    /// How many events there were when it failed.
    pub(super) fn failed(&self) -> Option<usize> {
        self.0.lock().unwrap().failed
    }

    /// The time, as the number of an event.
    pub(super) fn mark(&self) -> usize {
        let mut state = self.0.lock().unwrap();
        state.events.push(Event::Mark);
        state.events.len() - 1
    }

    fn event(&self, mut event: Event) -> io::Result<()> {
        let mut state = self.0.lock().unwrap();
        let kind = match event {
            Event::Write(..) => Kind::Write,
            Event::Length(_) => Kind::Length,
            _ => Kind::Sync,
        };
        let mut fails = None;
        if let Some((what, left, slowly)) = &mut state.once
            && *what == kind
        {
            match left.checked_sub(1) {
                Some(less) => *left = less,
                None => fails = Some(*slowly),
            }
        }
        if let Some(slowly) = fails {
            state.once = None;
            state.failed = Some(state.events.len());
            match &mut event {
                // It got half of the way.
                Event::Write(at, data) => {
                    data.truncate(data.len() / 1024 * 512);
                    state.image.write(*at, data);
                    state.events.push(event);
                }
                Event::Sync => state.events.push(Event::Lost),
                _ => {}
            }
            drop(state);
            std::thread::sleep(slowly);
            return Err(io::Error::other("the drive was gone for a moment"));
        }
        if let Some(left) = &mut state.left {
            *left = left.checked_sub(1).ok_or(io::ErrorKind::StorageFull)?;
        }
        match &event {
            Event::Write(at, data) => {
                let end = at + data.len() as u64;
                assert!(end <= state.image.len, "a write to {end}, past the end of the file");
                state.image.write(*at, data);
            }
            Event::Length(len) => {
                assert!(*len > state.image.len, "the file only grows");
                state.image.len = *len;
            }
            _ => {}
        }
        state.events.push(event);
        Ok(())
    }

    pub(in super::super) fn len(&self) -> u64 {
        self.0.lock().unwrap().image.len
    }

    pub(in super::super) fn set_len(&self, len: u64) -> io::Result<()> {
        self.event(Event::Length(len))
    }

    pub(in super::super) fn read(&self, at: u64, buf: &mut [u8]) -> io::Result<()> {
        let state = self.0.lock().unwrap();
        if at + buf.len() as u64 > state.image.len {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        state.image.read(at, buf);
        Ok(())
    }

    pub(in super::super) fn write(&self, at: u64, data: &[u8]) -> io::Result<()> {
        self.event(Event::Write(at, data.to_vec()))
    }

    pub(in super::super) fn sync(&self) -> io::Result<()> {
        self.event(Event::Sync)
    }
}
