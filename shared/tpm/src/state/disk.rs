// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! A disk for tests, with the host's cache before it.
//!
//! What was written can be read at once, by the next process too, but is on the disk only after a flush. Up to
//! then any of its sectors may be there and the others not.

use std::collections::BTreeSet;
use std::io;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use super::{Kind, Storage, write_new};

const SECTOR: usize = 512;

/// How it fails from now on.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Fault {
    /// A write gets this many sectors far, into the cache.
    Write(usize),
    /// All that was written stays where it is.
    Flush,
    /// The same, and the system takes it for written, as Linux does. No later flush brings it to the disk.
    Forget,
    /// This many calls still work, and then none.
    After(usize),
}

struct Inner {
    cache: Vec<u8>,
    disk: Vec<u8>,
    /// The sectors that the system won't write any more, unless somebody writes to them again.
    forgotten: BTreeSet<usize>,
    fault: Option<Fault>,
}

/// Clones are the same disk.
#[derive(Clone)]
pub struct Disk(Arc<Mutex<Inner>>);

impl Disk {
    pub fn of(bytes: Vec<u8>) -> Self {
        Self::with(bytes.clone(), bytes, BTreeSet::new())
    }

    fn with(cache: Vec<u8>, disk: Vec<u8>, forgotten: BTreeSet<usize>) -> Self {
        Self(Arc::new(Mutex::new(Inner { cache, disk, forgotten, fault: None })))
    }

    pub fn empty(kind: Kind) -> Self {
        Self::of(vec![0; kind.length() as usize])
    }

    /// With the file of a new TPM on it, which is called something else each time.
    pub fn new(kind: Kind, state: &[u8]) -> Self {
        static MADE: AtomicU64 = AtomicU64::new(1);
        let mut id = [0; 16];
        id[..8].copy_from_slice(&MADE.fetch_add(1, Ordering::Relaxed).to_le_bytes());
        let disk = Self::empty(kind);
        write_new(&disk, kind, &id, state).unwrap();
        disk
    }

    pub fn fail(&self, fault: impl Into<Option<Fault>>) {
        self.0.lock().unwrap().fault = fault.into();
    }

    /// What a process reads there.
    pub fn cached(&self) -> Vec<u8> {
        self.0.lock().unwrap().cache.clone()
    }

    fn not_flushed(&self) -> Vec<usize> {
        self.0.lock().unwrap().not_flushed()
    }

    /// Windows writes some sectors of its cache to the disk by itself: those whose bit is set, counted among
    /// the ones that aren't there yet.
    pub fn trickle(&self, which: u32) {
        let sectors = self.not_flushed();
        let inner = &mut *self.0.lock().unwrap();
        for (n, at) in sectors.into_iter().enumerate().filter(|(n, _)| which & 1 << n != 0) {
            assert!(n < 32);
            inner.disk[at..][..SECTOR].copy_from_slice(&inner.cache[at..][..SECTOR]);
        }
    }

    /// Every disk that can be found after the power has failed now.
    pub fn power_cuts(&self) -> impl Iterator<Item = Disk> + use<> {
        let sectors = self.not_flushed();
        assert!(sectors.len() < 16, "{} sectors", sectors.len());
        let inner = self.0.lock().unwrap();
        let (cache, disk, forgotten) = (inner.cache.clone(), inner.disk.clone(), inner.forgotten.clone());
        (0..1u32 << sectors.len()).map(move |which| {
            let cut = Self::with(cache.clone(), disk.clone(), forgotten.clone());
            cut.trickle(which);
            let left = cut.0.lock().unwrap().disk.clone();
            Self::of(left)
        })
    }
}

impl Inner {
    fn not_flushed(&self) -> Vec<usize> {
        let differ = |&at: &usize| self.cache[at..][..SECTOR] != self.disk[at..][..SECTOR];
        let sectors = (0..self.disk.len()).step_by(SECTOR).filter(differ);
        sectors.filter(|at| !self.forgotten.contains(at)).collect()
    }

    fn call(&mut self) -> io::Result<()> {
        if let Some(Fault::After(left)) = &mut self.fault {
            *left = left.checked_sub(1).ok_or(io::ErrorKind::StorageFull)?;
        }
        Ok(())
    }
}

impl Storage for Disk {
    fn read(&self, bytes: &mut [u8], offset: u64) -> io::Result<()> {
        bytes.copy_from_slice(&self.0.lock().unwrap().cache[offset as usize..][..bytes.len()]);
        Ok(())
    }

    fn write(&self, bytes: &[u8], offset: u64) -> io::Result<()> {
        let mut inner = self.0.lock().unwrap();
        inner.call()?;
        let far = match inner.fault {
            Some(Fault::Write(sectors)) => bytes.len().min(sectors * SECTOR),
            _ => bytes.len(),
        };
        let start = offset as usize;
        inner.cache[start..][..far].copy_from_slice(&bytes[..far]);
        inner.forgotten.retain(|&at| at + SECTOR <= start || at >= start + far);
        if matches!(inner.fault, Some(Fault::Write(_))) {
            Err(io::ErrorKind::StorageFull.into())
        } else {
            Ok(())
        }
    }

    fn flush(&self) -> io::Result<()> {
        let mut inner = self.0.lock().unwrap();
        inner.call()?;
        let sectors = inner.not_flushed();
        if inner.fault == Some(Fault::Forget) {
            inner.forgotten.extend(&sectors);
        }
        if matches!(inner.fault, Some(Fault::Flush | Fault::Forget)) {
            return Err(io::ErrorKind::StorageFull.into());
        }
        let Inner { cache, disk, .. } = &mut *inner;
        for at in sectors {
            disk[at..][..SECTOR].copy_from_slice(&cache[at..][..SECTOR]);
        }
        Ok(())
    }
}
