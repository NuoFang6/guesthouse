// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Changing the variables of a store that is in use. A power cut at any moment leaves each variable as it was
//! before the change or as it is after it.

use std::io;

use super::{ADDED, EMPTY, Guid, Places, STATE, Store, VARIABLE_HEADER, Variable};

/// The file the store is in.
pub trait Medium {
    /// All of it, as the system has it. After a write that failed, a disk may have less.
    fn read(&mut self) -> io::Result<Vec<u8>>;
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
        let Places { all, end, .. } = self.places_of_all().map_err(io::Error::other)?;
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
        // The new one counts already. A mark that doesn't reach the disk is made again by the next `recover`.
        let old: Vec<_> = all.iter().filter(|(_, other)| same(other)).map(|(at, _)| *at).collect();
        self.mark_deleted(&old, medium)?;
        Ok(true)
    }

    /// Delete a variable, if it is there.
    pub fn delete(&mut self, vendor: Guid, name: &str, medium: &mut impl Medium) -> io::Result<()> {
        let Places { all, replaced, .. } = self.places_of_all().map_err(io::Error::other)?;
        self.mark_deleted(&replaced, medium)?;
        // Older values first, with those `put` has marked, or one of them could count again after a power cut.
        medium.sync()?;
        let these = all.iter().filter(|(_, other)| other.vendor == vendor && other.name == name);
        self.mark_deleted(&these.map(|(at, _)| *at).collect::<Vec<_>>(), medium)?;
        medium.sync()
    }

    /// How many bytes there are for variables, headers and names included.
    pub fn room(&self) -> usize {
        self.to - self.from
    }

    /// Finish what a power cut interrupted. To be called once, before the first change. A store that is damaged stays
    /// as it is.
    pub fn recover(&mut self, medium: &mut impl Medium) -> io::Result<()> {
        // If the last process couldn't sync, the disk may lack what the system shows here. So nothing may rely on
        // it before it was written and synced once more.
        let half = self.file.len() / 2;
        let copy = self.file.get(half..half + self.to).filter(|_| self.to <= half);
        if let Some(copy) = copy.filter(|copy| copy[..self.from] == self.file[..self.from]) {
            let copy = Self { file: copy.to_vec(), from: self.from, to: self.to };
            copy.places_of_all().map_err(io::Error::other)?;
            self.write(half, &copy.file[..FIRST_SECTOR], medium)?;
            medium.sync()?;
            self.write(0, &copy.file, medium)?;
            self.end_rewrite(half, medium)?;
        }
        let Places { replaced, end, .. } = self.places_of_all().map_err(io::Error::other)?;
        let mut live = self.file[..self.to].to_vec();
        // What was begun and has no mark yet. A guest chose these bytes, so none of them may ever pass for a
        // variable.
        live[end.min(self.to)..].fill(EMPTY);
        self.write(0, &live, medium)?;
        if self.to <= half {
            self.write(half, &[EMPTY; FIRST_SECTOR], medium)?;
        }
        medium.sync()?;
        self.mark_deleted(&replaced, medium)?;
        if replaced.is_empty() { Ok(()) } else { medium.sync() }
    }

    /// After a write that failed: put `variables` there, which are those that count, whatever the write has left. Until
    /// this ends well, the store can't be changed.
    pub fn write_again(&mut self, variables: &[Variable], medium: &mut impl Medium) -> io::Result<()> {
        let mut fresh = Self::open(medium.read()?).map_err(io::Error::other)?;
        if (fresh.from, fresh.to, fresh.file.len()) != (self.from, self.to, self.file.len()) {
            return Err(io::Error::other("this is another store than before"));
        }
        fresh.recover(medium)?;
        if !fresh.rewrite(variables, medium)? {
            return Err(io::ErrorKind::StorageFull.into());
        }
        *self = fresh;
        Ok(())
    }

    fn write(&mut self, at: usize, bytes: &[u8], medium: &mut impl Medium) -> io::Result<()> {
        medium.write(at, bytes)?;
        self.file[at..at + bytes.len()].copy_from_slice(bytes);
        Ok(())
    }

    fn mark_deleted(&mut self, places: &[usize], medium: &mut impl Medium) -> io::Result<()> {
        places.iter().try_for_each(|at| {
            let state = self.file[at + STATE] & !NOT_DELETED;
            self.write(at + STATE, &[state], medium)
        })
    }

    /// Leave out what is deleted. The second half of the file, which is for the firmware's work, gets the whole
    /// new store first. As long as that copy has its first sector, it is what counts.
    fn rewrite(&mut self, kept: &[Variable], medium: &mut impl Medium) -> io::Result<bool> {
        let mut store = self.file[..self.from].to_vec();
        for variable in kept {
            store.resize(store.len().next_multiple_of(4), EMPTY);
            store.extend(record(variable));
        }
        let half = self.file.len() / 2;
        if store.len() > self.to || self.to > half {
            return Ok(false);
        }
        store.resize(self.to, EMPTY);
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
        self.write(half, &[EMPTY; FIRST_SECTOR], medium)?;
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
