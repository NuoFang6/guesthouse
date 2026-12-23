// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Disks in VHDX files, as the Windows app and Hyper-V make them: fixed ones, ones that grow, and ones that
//! are made on another disk, as a machine's own is on its last snapshot. Written from Microsoft's open
//! specification [MS-VHDX].
//!
//! What a guest writes to a block that has its place in the file goes straight there. Any other write changes
//! the table of the blocks, and that must hold through a power cut at any moment:
//!
//! 1. A block gets a new place, with all that is in it. The table on the disk still leads to the old one.
//! 2. With the guest's next flush, all of that is put on the disk.
//! 3. The changed pages of the table are written to the log, and that is put on the disk.
//! 4. They are written to the table itself. If this is cut short, the log has it done again.
//!
//! Each entry of the log stands alone, so what the one before it changed must be on the disk by then. A flush that
//! failed leaves that open, and the system may say so only once. So nothing is written after it, by anybody, until
//! the file is opened again and what is in its log is done again.
//!
//! A sector bitmap is only ever read. The first write to a block that is partly in the disk below brings all of
//! it here.

mod bits;
mod header;
mod layout;
mod log;
mod medium;
mod parent;
mod table;
#[cfg(test)]
pub(super) mod tests;

use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, RwLock};

use self::bits::{Guid, MIB, damaged, unknown};
use self::header::{Headers, News};
use self::layout::{Locator, Piece, Regions, Shape, read_metadata};
use self::medium::{Medium, Memory, View};
use self::table::{Block, Space, State, Table};
use super::{BlockBackend, BlockFlushMode, CowOverlayBackend, check_range, checked_len, share};
use crate::machine::DiskCowMode;
use crate::mem::volatile_zero_guest;

/// How many blocks may have changed before the table is written without the guest's asking. It bounds what is
/// lost if this process is killed.
const MOST_CHANGED: usize = 64;
/// How much is copied at once from the disk below.
const COPY: u64 = MIB;

/// Whether the file at `path` is to be a VHDX. The name decides and not what is in the file: a guest can write
/// what it likes to a raw disk, and could have it taken for a VHDX that is made on somebody else's.
pub(super) fn has_extension(path: &Path) -> bool {
    path.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("vhdx") || ext.eq_ignore_ascii_case("avhdx"))
}

struct Options {
    serial: String,
    flush_mode: BlockFlushMode,
    read_only: bool,
    /// The files of the disks that are made on this one.
    above: Vec<PathBuf>,
}

/// What changes with the guest's writes.
struct Tables {
    table: Table,
    space: Space,
    headers: Headers,
    log: Option<log::Writer>,
    file_len: u64,
    /// The headers say that the file and its data are no longer what they were.
    begun: bool,
    /// How many blocks have changed that the file's table doesn't know of.
    changed: usize,
    /// Places that are free once it does.
    freed: Vec<u64>,
}

/// What a request does to a part of a block.
enum Change<'a> {
    Write(&'a [(*const u8, usize)]),
    /// `true` if the place may be given up.
    Zero(bool),
    Discard,
}

/// What that means for the block.
enum Plan {
    Nothing,
    /// Goes to the place the block has.
    InPlace(u64),
    /// All of it becomes zeros. The place it had is free.
    Empty,
    /// It gets all its contents first.
    Fill,
}

pub(super) struct VhdxBackend {
    shape: Shape,
    view: View,
    below: Option<Arc<VhdxBackend>>,
    serial: String,
    flush_mode: BlockFlushMode,
    read_only: bool,
    tables: RwLock<Tables>,
    /// Why a flush or a write of the tables has failed. What is in the file holds together, and stays as it is.
    failed: OnceLock<String>,
    /// Counts what was written, so that a flush with nothing to do does nothing.
    written: AtomicU64,
    /// How much of that is on the disk.
    flushed: Mutex<u64>,
}

/// With `--disk-flush none` the guest's own flushes do nothing. The tables must hold together all the same.
fn for_tables(mode: BlockFlushMode) -> BlockFlushMode {
    if mode == BlockFlushMode::None { BlockFlushMode::Barrier } else { mode }
}

/// Opens the disk at `path` as [`super::open_machine_disk`] is asked to. A throwaway run only reads the file,
/// and writes to the one that `scratch` makes.
pub(super) fn open(
    path: &Path,
    read_only: bool,
    cow: DiskCowMode,
    scratch: impl FnOnce() -> io::Result<File>,
    serial: String,
    flush_mode: BlockFlushMode,
) -> io::Result<Arc<dyn BlockBackend>> {
    let throwaway = !read_only && cow != DiskCowMode::Off;
    if throwaway && cow == DiskCowMode::Reflink {
        return Err(io::Error::new(io::ErrorKind::Unsupported, "a VHDX can't be shared with a copy of it"));
    }
    let options = Options { serial, flush_mode, read_only: read_only || throwaway, above: Vec::new() };
    let disk = Arc::new(VhdxBackend::open(path, options)?);
    if throwaway {
        return Ok(Arc::new(CowOverlayBackend::new(disk, scratch()?, flush_mode)?));
    }
    Ok(disk)
}

impl VhdxBackend {
    fn open(path: &Path, options: Options) -> io::Result<Self> {
        let mut how = File::options();
        let file = share::open_claimed(how.read(true).write(!options.read_only), path)?;
        if !file.metadata()?.is_file() {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "disk image must be a regular file"));
        }
        let mut above = options.above.clone();
        above.push(parent::real(path));
        Self::on(Medium::File(file), options, |locator| parent::open(path, locator, above))
    }

    /// Checks all there is to check before the first write.
    fn on(
        medium: Medium,
        options: Options,
        find_parent: impl FnOnce(&Locator) -> io::Result<Arc<Self>>,
    ) -> io::Result<Self> {
        let len = medium.len()?;
        let mut identifier = [0; 8];
        if len >= MIB {
            medium.read(0, &mut identifier)?;
        }
        if &identifier != b"vhdxfile" {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "this is not a VHDX file, or not a whole one",
            ));
        }
        let mut headers = Headers::read(&medium)?;
        let log = headers.log(len)?;
        let replay = if headers.log_guid() == Guid::ZERO {
            None
        } else {
            if log.end - log.start > log::LONGEST {
                return Err(unknown("its log is longer than what is held in memory"));
            }
            let mut ring = vec![0; (log.end - log.start) as usize];
            medium.read(log.start, &mut ring)?;
            Some(log::read(&ring, headers.log_guid(), len, &log)?)
        };
        let dirty = replay.is_some();
        let mut view = View::new(medium, len, replay);
        let regions = Regions::read(&view, &log)?;
        let (shape, locator) = read_metadata(&view, &regions)?;
        let (table, space) = Table::read(&view, &regions, &shape)?;
        // The log may have the file grow, but not to more than a disk like this can need.
        let whole = regions.taken.iter().map(|range| range.end - range.start).sum::<u64>()
            + shape.blocks() * shape.block
            + shape.blocks().div_ceil(shape.chunk()) * MIB;
        if view.len() > len.max(whole.saturating_mul(2)) {
            return Err(damaged(format!("its log makes it {} bytes long", view.len())));
        }
        let below = match &locator {
            Some(locator) => {
                let below = find_parent(locator)?;
                if below.shape.sector != shape.sector {
                    return Err(damaged("the disk it is made on has other sectors"));
                }
                Some(below)
            }
            None => None,
        };

        let mode = for_tables(options.flush_mode);
        if dirty && !options.read_only {
            view.replay()?;
            view.medium.sync(mode)?;
            let news = News { file: Some(Guid::random()?), log: Some(Guid::ZERO), data: None };
            headers.update(&view.medium, news, || view.medium.sync(mode))?;
        }
        let tables = Tables {
            table,
            space,
            headers,
            log: None,
            file_len: view.len(),
            begun: false,
            changed: 0,
            freed: Vec::new(),
        };
        Ok(Self {
            shape,
            view,
            below,
            serial: options.serial,
            flush_mode: options.flush_mode,
            read_only: options.read_only,
            tables: RwLock::new(tables),
            failed: OnceLock::new(),
            written: AtomicU64::new(0),
            flushed: Mutex::new(0),
        })
    }

    fn data_guid(&self) -> Guid {
        self.tables.read().unwrap().headers.data_guid()
    }

    /// Nothing is written once something has failed for good.
    fn usable(&self) -> io::Result<()> {
        match self.failed.get() {
            Some(why) => Err(io::Error::other(format!(
                "the VHDX file is left as it is until it is opened again, as writing to it failed: {why}"
            ))),
            None => Ok(()),
        }
    }

    /// The first failure is the one that is told of.
    fn fail(&self, why: &io::Error) {
        let _ = self.failed.set(why.to_string());
    }

    /// Puts what is written on the disk. The caller holds the tables, to read them at least, so that nobody has
    /// changed them on the disk between a failure and the note of it.
    fn sync(&self) -> io::Result<()> {
        self.view.medium.sync(for_tables(self.flush_mode)).inspect_err(|why| self.fail(why))
    }

    /// Reads from the disk below, which may be smaller than this one.
    ///
    /// # Safety
    /// Each span must be writable memory.
    unsafe fn read_below(&self, offset: u64, len: u64, memory: &mut Memory<'_, *mut u8>) -> io::Result<()> {
        let end = self.below.as_ref().map_or(0, |below| below.shape.disk).min(self.shape.disk);
        let there = end.saturating_sub(offset).min(len);
        if let Some(below) = &self.below
            && there != 0
        {
            // SAFETY: as the caller promised.
            unsafe { below.readv(offset, &mut memory.take(there))? };
        }
        for (ptr, len) in memory.take(len - there) {
            // SAFETY: as the caller promised.
            unsafe { volatile_zero_guest(ptr, len) };
        }
        Ok(())
    }

    /// Which parts of `piece`, of a block that is only partly here, are here and which below.
    fn sectors(&self, tables: &Tables, piece: Piece) -> io::Result<Vec<(bool, u64)>> {
        let sector = u64::from(self.shape.sector);
        let list =
            tables.table.bitmap(piece.block)?.ok_or_else(|| damaged("a list of its sectors is gone"))?;
        let before = piece.block % self.shape.chunk() * (self.shape.block / sector);
        let (first, end) = (piece.within / sector, (piece.within + piece.len).div_ceil(sector));
        let mut bits = vec![0; ((before + end).div_ceil(8) - (before + first) / 8) as usize];
        self.view.read(list + (before + first) / 8, &mut bits)?;
        let mut runs: Vec<(bool, u64)> = Vec::new();
        for number in first..end {
            let bit = before + number - (before + first) / 8 * 8;
            let here = bits[(bit / 8) as usize] >> (bit % 8) & 1 != 0;
            let from = (number * sector).max(piece.within);
            let len = ((number + 1) * sector).min(piece.within + piece.len) - from;
            match runs.last_mut() {
                Some((same, so_far)) if *same == here => *so_far += len,
                _ => runs.push((here, len)),
            }
        }
        Ok(runs)
    }

    /// # Safety
    /// Each span must be writable memory.
    unsafe fn read_piece(
        &self,
        tables: &Tables,
        piece: Piece,
        memory: &mut Memory<'_, *mut u8>,
    ) -> io::Result<()> {
        let block = tables.table.block(piece.block);
        let offset = piece.block * self.shape.block + piece.within;
        // SAFETY: as the caller promised.
        unsafe {
            match block.state {
                State::Present => self.view.read_guest(block.at + piece.within, &memory.take(piece.len)),
                State::Absent => self.read_below(offset, piece.len, memory),
                State::Partial => {
                    let mut done = 0;
                    for (here, len) in self.sectors(tables, piece)? {
                        if here {
                            self.view.read_guest(block.at + piece.within + done, &memory.take(len))?;
                        } else {
                            self.read_below(offset + done, len, memory)?;
                        }
                        done += len;
                    }
                    Ok(())
                }
                State::Zero | State::Undefined | State::Unmapped => {
                    memory.take(piece.len).iter().for_each(|&(ptr, len)| volatile_zero_guest(ptr, len));
                    Ok(())
                }
            }
        }
    }

    fn plan(&self, block: Block, piece: Piece, change: &Change<'_>) -> Plan {
        let whole = piece.within == 0 && piece.len == self.shape.used(piece.block);
        match change {
            Change::Write(_) if block.state == State::Present => Plan::InPlace(block.at),
            Change::Write(_) => Plan::Fill,
            // To give up what the disk below has would free nothing.
            Change::Discard if !block.here() || !whole || self.shape.fixed => Plan::Nothing,
            Change::Discard => Plan::Empty,
            Change::Zero(give_up) => match block.state {
                State::Zero => Plan::Nothing,
                // The guest is owed zeros now, whatever another program would find there.
                State::Undefined | State::Unmapped => Plan::Empty,
                State::Absent if !self.shape.child => Plan::Nothing,
                _ if whole && (*give_up || !block.here()) && !self.shape.fixed => Plan::Empty,
                State::Present => Plan::InPlace(block.at),
                State::Absent | State::Partial => Plan::Fill,
            },
        }
    }

    fn put(&self, at: u64, len: u64, change: &Change<'_>) -> io::Result<()> {
        match change {
            // SAFETY: `writev`, which alone makes these, was promised that the spans are readable.
            Change::Write(spans) => unsafe { self.view.medium.write_guest(at, spans) },
            Change::Zero(_) | Change::Discard => self.view.medium.write_zeros(at, len),
        }
    }

    fn change(&self, piece: Piece, change: &Change<'_>) -> io::Result<()> {
        {
            let tables = self.tables.read().unwrap();
            self.usable()?;
            match self.plan(tables.table.block(piece.block), piece, change) {
                Plan::Nothing => return Ok(()),
                Plan::InPlace(at) if tables.begun => {
                    let done = self.put(at + piece.within, piece.len, change);
                    self.written.fetch_add(1, Ordering::Release);
                    return done;
                }
                _ => {}
            }
        }
        let mut tables = self.tables.write().unwrap();
        let tables = &mut *tables;
        self.usable()?;
        self.begin(tables)?;
        // Another request may have come first, so this is looked at again.
        let block = tables.table.block(piece.block);
        let done = match self.plan(block, piece, change) {
            Plan::Nothing => return Ok(()),
            Plan::InPlace(at) => self.put(at + piece.within, piece.len, change),
            Plan::Empty => {
                // On a fixed disk it keeps its place.
                let at = if self.shape.fixed { block.at } else { 0 };
                if at != block.at {
                    tables.freed.push(block.at);
                }
                tables.table.set(piece.block, Block { state: State::Zero, at });
                tables.changed += 1;
                Ok(())
            }
            Plan::Fill => self.fill(tables, block, piece, change),
        };
        self.written.fetch_add(1, Ordering::Release);
        done?;
        // With `--disk-flush none` the guest is told that it need not flush.
        let due = tables.changed >= MOST_CHANGED || self.flush_mode == BlockFlushMode::None;
        if due { self.commit(tables) } else { Ok(()) }
    }

    /// Before anything in the file changes, its headers say that it does.
    fn begin(&self, tables: &mut Tables) -> io::Result<()> {
        if tables.begun {
            return Ok(());
        }
        let news = News { file: Some(Guid::random()?), data: Some(Guid::random()?), log: None };
        tables.headers.update(&self.view.medium, news, || self.sync()).inspect_err(|why| self.fail(why))?;
        tables.begun = true;
        Ok(())
    }

    /// Gives a block all its contents, `change` among them, in a place of its own.
    fn fill(&self, tables: &mut Tables, old: Block, piece: Piece, change: &Change<'_>) -> io::Result<()> {
        let size = self.shape.block;
        let (at, not_zeros) = if old.at == 0 { tables.space.take(size) } else { (old.at, size) };
        let filled = self.reach(tables, at + size).and_then(|()| {
            let end = piece.within + piece.len;
            for (from, to) in [(0, piece.within), (end, size)] {
                let rest = Piece { block: piece.block, within: from, len: to - from };
                match old.state {
                    State::Partial => {
                        let mut from = from;
                        for (here, len) in self.sectors(tables, rest)? {
                            if !here {
                                self.bring(Piece { within: from, len, ..rest }, at)?;
                            }
                            from += len;
                        }
                    }
                    State::Absent if self.shape.child => self.bring(rest, at)?,
                    _ => self.view.medium.write_zeros(at + from, not_zeros.min(to).saturating_sub(from))?,
                }
            }
            self.put(at + piece.within, piece.len, change)
        });
        if filled.is_err() {
            if old.at == 0 {
                tables.space.give_back(at, size);
            }
            return filled;
        }
        tables.table.set(piece.block, Block { state: State::Present, at });
        tables.changed += 1;
        Ok(())
    }

    fn reach(&self, tables: &mut Tables, len: u64) -> io::Result<()> {
        if len > tables.file_len {
            self.view.medium.set_len(len)?;
            tables.file_len = len;
        }
        Ok(())
    }

    /// Copies a part of a block from the disk below to the block at `at`.
    fn bring(&self, piece: Piece, at: u64) -> io::Result<()> {
        let mut buf = vec![0; piece.len.min(COPY) as usize];
        let mut done = 0;
        while done < piece.len {
            let part = &mut buf[..(piece.len - done).min(COPY) as usize];
            let spans = [(part.as_mut_ptr(), part.len())];
            let offset = piece.block * self.shape.block + piece.within + done;
            // SAFETY: the buffer is our own, and nothing else uses it meanwhile.
            unsafe { self.read_below(offset, part.len() as u64, &mut Memory::new(&spans))? };
            self.view.medium.write(at + piece.within + done, part)?;
            done += part.len() as u64;
        }
        Ok(())
    }

    /// Has the file's table say what ours says.
    fn commit(&self, tables: &mut Tables) -> io::Result<()> {
        // The last entry of the log may be all that holds the table together. So no other follows it.
        self.try_commit(tables).inspect_err(|why| self.fail(why))
    }

    fn try_commit(&self, tables: &mut Tables) -> io::Result<()> {
        while tables.table.is_changed() {
            // The new blocks' contents, and what the entry before this one has changed.
            self.sync()?;
            let log = match &mut tables.log {
                Some(log) => log,
                none => none.insert(log::Writer::new(tables.headers.log(tables.file_len)?)?),
            };
            let pages = tables.table.take_changed(log::MOST_PAGES);
            let (at, entry) = log.entry(&pages, tables.file_len);
            self.view.medium.write(at, &entry)?;
            self.sync()?;
            if !log.named {
                let news = News { log: Some(log.guid), ..News::default() };
                tables.headers.update(&self.view.medium, news, || self.sync())?;
                log.named = true;
            }
            for (at, page) in &pages {
                self.view.medium.write(*at, page)?;
            }
        }
        tables.changed = 0;
        for at in tables.freed.drain(..) {
            tables.space.give_back(at, self.shape.block);
        }
        Ok(())
    }

    fn flush_now(&self) -> io::Result<()> {
        loop {
            {
                // Reads and writes in place go on meanwhile, but nobody changes the tables.
                let tables = self.tables.read().unwrap();
                self.usable()?;
                if !tables.table.is_changed() {
                    return self.sync();
                }
            }
            let mut tables = self.tables.write().unwrap();
            self.usable()?;
            if tables.table.is_changed() {
                return self.commit(&mut tables);
            }
            // Somebody else has written it meanwhile, but perhaps not flushed all that was there before this call.
        }
    }

    fn check_writable(&self) -> io::Result<()> {
        if self.read_only {
            return Err(io::Error::new(io::ErrorKind::PermissionDenied, "disk is read-only"));
        }
        Ok(())
    }

    /// Leaves a file with nothing in its log.
    fn close(&self) -> io::Result<()> {
        // Somebody who panicked with the tables in hand may have left them half changed.
        let Ok(mut tables) = self.tables.write() else { return Ok(()) };
        if self.usable().is_err() || !tables.begun {
            return Ok(());
        }
        self.commit(&mut tables)?;
        self.sync()?;
        if tables.log.as_ref().is_some_and(|log| log.named) {
            let news = News { log: Some(Guid::ZERO), ..News::default() };
            tables.headers.update(&self.view.medium, news, || self.sync())?;
        }
        Ok(())
    }
}

impl Drop for VhdxBackend {
    fn drop(&mut self) {
        if let Err(e) = self.close() {
            eprintln!("guesthouse-vmm: the VHDX file of the disk {} was not closed: {e}", self.serial);
        }
    }
}

impl BlockBackend for VhdxBackend {
    fn capacity_bytes(&self) -> u64 {
        self.shape.disk
    }

    fn logical_block_size(&self) -> u32 {
        self.shape.sector
    }

    fn physical_block_size(&self) -> u32 {
        self.shape.physical.max(self.shape.sector)
    }

    /// Only whole blocks are given up.
    fn discard_granularity(&self) -> u32 {
        self.shape.block as u32
    }

    fn writeback(&self) -> bool {
        self.flush_mode != BlockFlushMode::None
    }

    fn read_only(&self) -> bool {
        self.read_only
    }

    fn serial(&self) -> &str {
        &self.serial
    }

    unsafe fn readv(&self, offset: u64, slices: &mut [(*mut u8, usize)]) -> io::Result<()> {
        let len = checked_len(self.shape.disk, offset, slices)?;
        let mut memory = Memory::new(slices);
        for piece in self.shape.pieces(offset, len) {
            // Held until the data is here, as the place could be given to another block meanwhile.
            let tables = self.tables.read().unwrap();
            // SAFETY: the caller's spans are writable.
            unsafe { self.read_piece(&tables, piece, &mut memory)? };
        }
        Ok(())
    }

    unsafe fn writev(&self, offset: u64, slices: &[(*const u8, usize)]) -> io::Result<()> {
        self.check_writable()?;
        let len = checked_len(self.shape.disk, offset, slices)?;
        let mut memory = Memory::new(slices);
        self.shape
            .pieces(offset, len)
            .try_for_each(|piece| self.change(piece, &Change::Write(&memory.take(piece.len))))
    }

    fn flush(&self) -> io::Result<()> {
        // The guest and the end of the machine take what was written for saved if one flush after it succeeds.
        self.usable()?;
        if self.read_only || self.flush_mode == BlockFlushMode::None {
            return Ok(());
        }
        let wanted = self.written.load(Ordering::Acquire);
        let mut flushed = self.flushed.lock().unwrap();
        if *flushed < wanted {
            let until = self.written.load(Ordering::Acquire);
            self.flush_now()?;
            *flushed = until;
        }
        self.usable()
    }

    fn discard(&self, offset: u64, len: u64) -> io::Result<()> {
        self.check_writable()?;
        check_range(self.shape.disk, offset, len)?;
        self.shape.pieces(offset, len).try_for_each(|piece| self.change(piece, &Change::Discard))
    }

    fn write_zeroes(&self, offset: u64, len: u64, unmap: bool) -> io::Result<()> {
        self.check_writable()?;
        check_range(self.shape.disk, offset, len)?;
        self.shape.pieces(offset, len).try_for_each(|piece| self.change(piece, &Change::Zero(unmap)))
    }
}
