// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! A disk for tests, with the host's cache before it.
//!
//! What was written can be read at once, by the next process too, but is on the disk only after a flush. Up to
//! then any of its sectors may be there and the others not.

use std::io;
use std::sync::{Arc, Mutex};

use super::{Kind, LENGTH, Storage, write_new};

const SECTOR: usize = 512;

/// How it fails from now on.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(in crate::devices::tpm_crb) enum Fault {
    /// A write gets this many sectors far, into the cache.
    Write(usize),
    /// All that was written stays where it is.
    Flush,
    /// This many calls still work, and then none.
    After(usize),
}

struct Inner {
    cache: Vec<u8>,
    disk: Vec<u8>,
    fault: Option<Fault>,
}

/// Clones are the same disk.
#[derive(Clone)]
pub(in crate::devices::tpm_crb) struct Disk(Arc<Mutex<Inner>>);

impl Disk {
    pub(in crate::devices::tpm_crb) fn of(bytes: Vec<u8>) -> Self {
        Self(Arc::new(Mutex::new(Inner { cache: bytes.clone(), disk: bytes, fault: None })))
    }

    pub(in crate::devices::tpm_crb) fn empty() -> Self {
        Self::of(vec![0; LENGTH as usize])
    }

    pub(in crate::devices::tpm_crb) fn new(state: &[u8]) -> Self {
        let disk = Self::empty();
        write_new(&disk, Kind::Builtin, state).unwrap();
        disk
    }

    pub(in crate::devices::tpm_crb) fn fail(&self, fault: impl Into<Option<Fault>>) {
        self.0.lock().unwrap().fault = fault.into();
    }

    /// What a process reads there.
    pub(in crate::devices::tpm_crb) fn cached(&self) -> Vec<u8> {
        self.0.lock().unwrap().cache.clone()
    }

    fn not_flushed(&self) -> Vec<usize> {
        let inner = self.0.lock().unwrap();
        let differ = |&at: &usize| inner.cache[at..][..SECTOR] != inner.disk[at..][..SECTOR];
        (0..inner.disk.len()).step_by(SECTOR).filter(differ).collect()
    }

    /// Windows writes some sectors of its cache to the disk by itself: those whose bit is set, counted among
    /// the ones that aren't there yet.
    pub(in crate::devices::tpm_crb) fn trickle(&self, which: u32) {
        let sectors = self.not_flushed();
        let inner = &mut *self.0.lock().unwrap();
        for (n, at) in sectors.into_iter().enumerate().filter(|(n, _)| which & 1 << n != 0) {
            assert!(n < 32);
            inner.disk[at..][..SECTOR].copy_from_slice(&inner.cache[at..][..SECTOR]);
        }
    }

    /// Every disk that can be found after the power has failed now.
    pub(in crate::devices::tpm_crb) fn power_cuts(&self) -> impl Iterator<Item = Disk> {
        let sectors = self.not_flushed();
        assert!(sectors.len() < 16, "{} sectors", sectors.len());
        let inner = self.0.lock().unwrap();
        let (cache, disk) = (inner.cache.clone(), inner.disk.clone());
        (0..1u32 << sectors.len()).map(move |which| {
            let cut =
                Self(Arc::new(Mutex::new(Inner { cache: cache.clone(), disk: disk.clone(), fault: None })));
            cut.trickle(which);
            let left = cut.0.lock().unwrap().disk.clone();
            Self::of(left)
        })
    }
}

impl Inner {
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
        inner.cache[offset as usize..][..far].copy_from_slice(&bytes[..far]);
        if matches!(inner.fault, Some(Fault::Write(_))) {
            Err(io::ErrorKind::StorageFull.into())
        } else {
            Ok(())
        }
    }

    fn flush(&self) -> io::Result<()> {
        let mut inner = self.0.lock().unwrap();
        inner.call()?;
        if inner.fault == Some(Fault::Flush) {
            return Err(io::ErrorKind::StorageFull.into());
        }
        inner.disk = inner.cache.clone();
        Ok(())
    }
}
