// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Changing the variables of a store that is in use. A power cut at any moment leaves each variable as it was
//! before the change or as it is after it.

use std::io;

use super::{ADDED, Guid, STATE, Store, VARIABLE_HEADER, Variable};

/// The file the store is in.
pub trait Medium {
    fn write(&mut self, at: usize, bytes: &[u8]) -> io::Result<()>;
    /// Come back when all that was written is on the disk.
    fn sync(&mut self) -> io::Result<()>;
}

/// The mark and the state, which make a record of the bytes behind them. Never on both sides of a sector's end.
pub(super) const MARK: usize = 4;
/// What a deleted variable's state lacks.
const NOT_DELETED: u8 = 1 << 1;
/// What is written last of a copy, and taken away first. A disk writes this many bytes all or not at all.
const FIRST_SECTOR: usize = 512;

impl Store {
    /// Set a variable, whether it is there or not. `Ok(false)` says that there is no room for it.
    pub fn put(&mut self, variable: &Variable, medium: &mut impl Medium) -> io::Result<bool> {
        let (all, end) = self.places_of_all().map_err(io::Error::other)?;
        let same = |other: &Variable| (other.vendor, &other.name) == (variable.vendor, &variable.name);
        let record = record(variable);
        if end + record.len() > self.to {
            let mut kept: Vec<Variable> =
                all.into_iter().map(|(_, other)| other).filter(|other| !same(other)).collect();
            kept.push(variable.clone());
            return self.rewrite(&kept, medium);
        }
        self.write(end + MARK, &record[MARK..], medium)?;
        medium.sync()?;
        self.write(end, &record[..MARK], medium)?;
        medium.sync()?;
        for (at, _) in all.iter().filter(|(_, other)| same(other)) {
            self.mark_deleted(*at, medium)?;
        }
        Ok(true)
    }

    /// Delete a variable, if it is there.
    pub fn delete(&mut self, vendor: Guid, name: &str, medium: &mut impl Medium) -> io::Result<()> {
        let (all, _) = self.places_of_all().map_err(io::Error::other)?;
        for (at, _) in all.iter().filter(|(_, other)| other.vendor == vendor && other.name == name) {
            self.mark_deleted(*at, medium)?;
        }
        medium.sync()
    }

    /// How many bytes there are for variables, headers and names included.
    pub fn room(&self) -> usize {
        self.to - self.from
    }

    /// Finish what a power cut interrupted. To be called once, before the first change. A store that is damaged stays
    /// as it is.
    pub fn recover(&mut self, medium: &mut impl Medium) -> io::Result<()> {
        let half = self.file.len() / 2;
        let copy = self.file.get(half..half + self.to).filter(|_| self.to <= half);
        if let Some(copy) = copy.filter(|copy| copy[..self.from] == self.file[..self.from]) {
            let copy = Self { file: copy.to_vec(), from: self.from, to: self.to };
            copy.places_of_all().map_err(io::Error::other)?;
            self.write(0, &copy.file, medium)?;
            self.end_rewrite(half, medium)?;
        }
        // What was begun and has no mark yet. A guest chose these bytes, so none of them may ever pass for a
        // variable.
        let (_, end) = self.places_of_all().map_err(io::Error::other)?;
        let rest = end.min(self.to)..self.to;
        if self.file[rest.clone()].iter().any(|&byte| byte != 0xff) {
            self.write(rest.start, &vec![0xff; rest.len()], medium)?;
            medium.sync()?;
        }
        Ok(())
    }

    fn write(&mut self, at: usize, bytes: &[u8], medium: &mut impl Medium) -> io::Result<()> {
        medium.write(at, bytes)?;
        self.file[at..at + bytes.len()].copy_from_slice(bytes);
        Ok(())
    }

    fn mark_deleted(&mut self, at: usize, medium: &mut impl Medium) -> io::Result<()> {
        let state = self.file[at + STATE] & !NOT_DELETED;
        self.write(at + STATE, &[state], medium)
    }

    /// Leave out what is deleted. The second half of the file, which is for the firmware's work, gets the whole
    /// new store first. As long as that copy has its first sector, it is what counts.
    fn rewrite(&mut self, kept: &[Variable], medium: &mut impl Medium) -> io::Result<bool> {
        let mut store = self.file[..self.from].to_vec();
        for variable in kept {
            store.resize(store.len().next_multiple_of(4), 0xff);
            store.extend(record(variable));
        }
        let half = self.file.len() / 2;
        if store.len() > self.to || self.to > half {
            return Ok(false);
        }
        store.resize(self.to, 0xff);
        self.write(half + FIRST_SECTOR, &store[FIRST_SECTOR..], medium)?;
        medium.sync()?;
        self.write(half, &store[..FIRST_SECTOR], medium)?;
        medium.sync()?;
        self.write(0, &store, medium)?;
        self.end_rewrite(half, medium)?;
        Ok(true)
    }

    fn end_rewrite(&mut self, half: usize, medium: &mut impl Medium) -> io::Result<()> {
        medium.sync()?;
        self.write(half, &[0xff; FIRST_SECTOR], medium)?;
        medium.sync()
    }
}

/// What a variable takes in a store.
pub fn size(name: &str, data: usize) -> usize {
    (VARIABLE_HEADER + 2 * (name.encode_utf16().count() + 1) + data).next_multiple_of(4)
}

/// A variable as it is in a store, its state "added".
pub(super) fn record(variable: &Variable) -> Vec<u8> {
    let Variable { vendor, name, attributes, time, data } = variable;
    let name: Vec<u8> = name.encode_utf16().chain([0]).flat_map(u16::to_le_bytes).collect();
    let mut header = [0; VARIABLE_HEADER];
    header[..2].copy_from_slice(&super::VARIABLE_MARK.to_le_bytes());
    header[STATE] = ADDED;
    header[4..8].copy_from_slice(&attributes.to_le_bytes());
    header[16..32].copy_from_slice(&time.0);
    header[36..40].copy_from_slice(&(name.len() as u32).to_le_bytes());
    header[40..44].copy_from_slice(&(data.len() as u32).to_le_bytes());
    header[44..].copy_from_slice(vendor);
    [&header, name.as_slice(), data].concat()
}
