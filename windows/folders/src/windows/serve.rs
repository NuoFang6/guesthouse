// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Serves folders to a guest by 9P2000.L.
//!
//! The guest is taken to be hostile. A message is as long as was agreed on and no longer, and there is a most of
//! everything that a guest can have this program keep. What it does with a folder's files is what the program's
//! user may do with them, and in a folder that is shared read-only nothing is even opened for writing.

use std::collections::HashMap;
use std::fs::File;
use std::io;
use std::sync::Arc;

use guesthouse_p9::wire::{Decoder, Encoder, HEADER, msg};
use guesthouse_p9::{AT_REMOVEDIR, Errno, NOFID, Qid, Timespec, VERSION, getattr, open, setattr};

use super::ends::Ends;
use super::errno::{self, Refused};
use super::tree::{self, Entry, Folder, Make, Seen, same};
use crate::link::{self, Kind};
use crate::names;

/// The least and the most of a message. Linux asks for 64 KB here, and takes no less than the least.
const LEAST_MESSAGE: u32 = 4096;
const MOST_MESSAGE: u32 = 128 << 10;
/// What a guest may have open at once on one connection: names, files, and bytes of listings.
const MOST_FIDS: usize = 16 << 10;
const MOST_FILES: usize = 8 << 10;
const MOST_LISTED: usize = 64 << 20;
/// The longest path in a folder, in units of UTF-16.
const LONGEST_PATH: usize = 4096;
/// What a reply's own fields take before its data.
const READ_HEADER: usize = HEADER + 4;
/// The type of file system that Linux knows 9P by.
const FILE_SYSTEM: u32 = 0x0102_1997;
/// Any change of the times, to one that the guest names or to now.
const TIMES: u32 = setattr::ATIME | setattr::MTIME;

/// The messages that the guests' side for Windows has no use for.
mod more {
    pub const TSYMLINK: u8 = 16;
    pub const TMKNOD: u8 = 18;
    pub const TREADLINK: u8 = 22;
    pub const TLOCK: u8 = 52;
    pub const TGETLOCK: u8 = 54;
    pub const TLINK: u8 = 70;
    pub const TFLUSH: u8 = 108;
    pub const TREMOVE: u8 = 122;
    /// `F_UNLCK`: nobody else has a lock there.
    pub const NOT_LOCKED: u8 = 2;
}

/// A name that the guest has for something in a folder.
struct Fid {
    folder: usize,
    /// From the shared folder on. It's looked up anew each time.
    path: Vec<u16>,
    open: Open,
}

enum Open {
    Not,
    File { file: File, read: bool, write: bool, append: bool },
    Folder { entries: Vec<Entry>, bytes: usize },
}

/// The body of a reply.
type Reply = Result<Encoder, Refused>;

/// One connection of a guest.
pub struct Session {
    folders: Arc<[Folder]>,
    /// None until the guest and this have agreed on it.
    message: Option<usize>,
    /// What has come of the next message.
    pending: Vec<u8>,
    fids: HashMap<u32, Fid>,
    files: usize,
    listed: usize,
}

/// The connection can't go on, as what comes is no 9P.
#[derive(Debug)]
pub struct Broken;

impl Session {
    pub fn new(folders: Arc<[Folder]>) -> Self {
        Session { folders, message: None, pending: Vec::new(), fids: HashMap::new(), files: 0, listed: 0 }
    }

    /// Takes what the guest sent, and gives `reply` the answer to each message that is whole.
    pub fn take(
        &mut self,
        mut data: &[u8],
        mut reply: impl FnMut(&[u8]) -> io::Result<()>,
    ) -> Result<(), Broken> {
        while !data.is_empty() {
            // The length first, and then as much as it says.
            let wanted = match self.pending.first_chunk::<4>() {
                None => 4,
                Some(length) => {
                    let length = u32::from_le_bytes(*length) as usize;
                    let most = self.message.unwrap_or(LEAST_MESSAGE as usize);
                    if !(HEADER..=most).contains(&length) {
                        return Err(Broken);
                    }
                    length
                }
            };
            let (now, later) = data.split_at(data.len().min(wanted - self.pending.len()));
            self.pending.extend_from_slice(now);
            data = later;
            if wanted > 4 && self.pending.len() == wanted {
                let message = std::mem::take(&mut self.pending);
                reply(&self.answer(&message)?).map_err(|_| Broken)?;
                // Its room is used again.
                self.pending = message;
                self.pending.clear();
            }
        }
        Ok(())
    }

    fn answer(&mut self, message: &[u8]) -> Result<Vec<u8>, Broken> {
        let kind = message[4];
        let tag = u16::from_le_bytes([message[5], message[6]]);
        let mut body = Decoder::new(&message[HEADER..]);
        // Nothing is agreed on before that one.
        if self.message.is_none() && kind != msg::TVERSION {
            return Err(Broken);
        }
        let reply = self.handle(kind, tag, &mut body).unwrap_or_else(|Refused(error)| {
            let mut reply = Encoder::new(msg::RLERROR, tag);
            reply.u32(error);
            reply
        });
        reply.finish().map_err(|_| Broken)
    }

    fn handle(&mut self, kind: u8, tag: u16, body: &mut Decoder) -> Reply {
        let mut reply = Encoder::new(kind.wrapping_add(1), tag);
        match kind {
            msg::TVERSION => self.version(body, &mut reply)?,
            msg::TATTACH => self.attach(body, &mut reply)?,
            msg::TWALK => self.walk(body, &mut reply)?,
            msg::TGETATTR => self.attributes(body, &mut reply)?,
            msg::TSETATTR => self.set_attributes(body)?,
            msg::TLOPEN => self.open(body, &mut reply)?,
            msg::TLCREATE => self.create(body, &mut reply)?,
            msg::TREAD => self.read(body, &mut reply)?,
            msg::TWRITE => self.write(body, &mut reply)?,
            msg::TREADDIR => self.list(body, &mut reply)?,
            msg::TMKDIR => self.make_folder(body, &mut reply)?,
            msg::TUNLINKAT => self.unlink(body)?,
            msg::TRENAMEAT => self.rename(body)?,
            msg::TSTATFS => self.room(body, &mut reply)?,
            msg::TFSYNC => {
                if let Open::File { file, write: true, .. } = &self.fid(body.u32()?)?.open {
                    file.sync_all()?;
                }
            }
            msg::TCLUNK => {
                let fid = body.u32()?;
                self.forget(fid).ok_or(Refused(errno::EBADF))?;
            }
            // The guest has let go of it whatever the answer is. It removes things by their folder instead.
            more::TREMOVE => {
                let fid = body.u32()?;
                self.forget(fid);
                return Err(Refused(errno::EOPNOTSUPP));
            }
            // Each message is answered before the next is read, so there is never one left to call back.
            more::TFLUSH => {}
            // The guest itself keeps its programs' locks from each other, and nobody else has any.
            more::TLOCK => {
                self.fid(body.u32()?)?;
                reply.u8(0);
            }
            more::TGETLOCK => {
                self.fid(body.u32()?)?;
                body.u8()?;
                let (start, length, process) = (body.u64()?, body.u64()?, body.u32()?);
                reply.u8(more::NOT_LOCKED).u64(start).u64(length).u32(process).str(&body.str()?)?;
            }
            more::TREADLINK => return Err(Refused(Errno::EACCES)),
            // Nothing that leads out of the folder is made in it, for whoever would follow it on this PC.
            more::TSYMLINK | more::TLINK | more::TMKNOD => return Err(Refused(errno::EPERM)),
            _ => return Err(Refused(errno::EOPNOTSUPP)),
        }
        Ok(reply)
    }

    fn fid(&self, fid: u32) -> Result<&Fid, Refused> {
        self.fids.get(&fid).ok_or(Refused(errno::EBADF))
    }

    /// Of `fid`, the folder that it is in, and its path there.
    fn place(&self, fid: u32) -> Result<(&Folder, &[u16]), Refused> {
        let fid = self.fid(fid)?;
        Ok((&self.folders[fid.folder], &fid.path))
    }

    /// The same for something that is to be changed.
    fn place_to_change(&self, fid: u32) -> Result<(&Folder, &[u16]), Refused> {
        let (folder, path) = self.place(fid)?;
        if folder.read_only { Err(Refused(Errno::EROFS)) } else { Ok((folder, path)) }
    }

    fn keep(&mut self, fid: u32, folder: usize, path: Vec<u16>) -> Result<(), Refused> {
        if fid == NOFID || self.fids.contains_key(&fid) {
            return Err(Refused(Errno::EINVAL));
        }
        if self.fids.len() >= MOST_FIDS {
            return Err(Refused(errno::EMFILE));
        }
        self.fids.insert(fid, Fid { folder, path, open: Open::Not });
        Ok(())
    }

    fn forget(&mut self, fid: u32) -> Option<()> {
        match self.fids.remove(&fid)?.open {
            Open::Not => {}
            Open::File { .. } => self.files -= 1,
            Open::Folder { bytes, .. } => self.listed -= bytes,
        }
        Some(())
    }

    fn version(&mut self, body: &mut Decoder, reply: &mut Encoder) -> Result<(), Refused> {
        let (most, version) = (body.u32()?, body.str()?);
        // It starts everything over, whatever was there.
        self.fids.clear();
        (self.files, self.listed) = (0, 0);
        self.message = None;
        if most < LEAST_MESSAGE {
            return Err(Refused(Errno::EINVAL));
        }
        let most = most.min(MOST_MESSAGE);
        let known = version == VERSION;
        if known {
            self.message = Some(most as usize);
        }
        reply.u32(most).str(if known { VERSION } else { "unknown" })?;
        Ok(())
    }

    fn attach(&mut self, body: &mut Decoder, reply: &mut Encoder) -> Result<(), Refused> {
        let (fid, _authentication, _user, name) = (body.u32()?, body.u32()?, body.str()?, body.str()?);
        let folder =
            self.folders.iter().position(|folder| folder.name == name).ok_or(Refused(Errno::ENOENT))?;
        let seen = self.folders[folder].look(&[])?;
        self.keep(fid, folder, Vec::new())?;
        seen.qid().put(reply);
        Ok(())
    }

    fn walk(&mut self, body: &mut Decoder, reply: &mut Encoder) -> Result<(), Refused> {
        let (fid, new, count) = (body.u32()?, body.u32()?, body.u16()?);
        if usize::from(count) > guesthouse_p9::MAX_WALK {
            return Err(Refused(Errno::EINVAL));
        }
        let from = self.fid(fid)?;
        if !matches!(from.open, Open::Not) {
            return Err(Refused(Errno::EINVAL));
        }
        let (index, mut path) = (from.folder, from.path.clone());
        let folder = &self.folders[index];
        let mut found = Vec::new();
        let mut stopped = None;
        for step in 0..count {
            let name = body.str()?;
            // Nothing has a name that is none.
            let next = below(&path, &name).map_err(|refused| match refused {
                Refused(Errno::EINVAL) => Refused(Errno::ENOENT),
                other => other,
            });
            let seen = next.and_then(|next| {
                path = next;
                folder.look(&path)
            });
            match seen {
                Ok(seen) => {
                    found.push(seen.qid());
                    // Nothing is behind a file, and what is behind a link isn't looked at.
                    if !seen.is_dir() && step + 1 < count {
                        stopped = Some(Refused(if seen.link { Errno::EACCES } else { Errno::ENOTDIR }));
                    }
                }
                Err(refused) => stopped = Some(refused),
            }
            if stopped.is_some() {
                break;
            }
        }
        match stopped {
            // Only the first is told of so. For the others the guest sees that there is less than it asked for.
            Some(refused) if found.is_empty() => return Err(refused),
            Some(_) => {}
            None => {
                if new == fid {
                    self.forget(fid);
                }
                self.keep(new, index, path)?;
            }
        }
        reply.u16(found.len() as u16);
        found.iter().for_each(|qid| qid.put(reply));
        Ok(())
    }

    /// What `fid` is now. A file that is open is asked itself, as it may have no name any more.
    fn seen(&self, fid: u32) -> Result<Seen, Refused> {
        match &self.fid(fid)?.open {
            Open::File { file, .. } => tree::look(file),
            _ => {
                let (folder, path) = self.place(fid)?;
                folder.look(path)
            }
        }
    }

    fn attributes(&self, body: &mut Decoder, reply: &mut Encoder) -> Result<(), Refused> {
        let seen = self.seen(body.u32()?)?;
        reply.u64(getattr::BASIC | getattr::BTIME);
        seen.qid().put(reply);
        // Its owner is the guest's own root, and a folder never says how many others are in it.
        reply.u32(seen.mode()).u32(0).u32(0).u64(if seen.is_dir() { 1 } else { u64::from(seen.links) });
        reply.u64(0).u64(seen.size).u64(4096).u64(seen.allocated.div_ceil(512));
        for time in [seen.accessed, seen.written, seen.changed, seen.created] {
            let time = tree::from_file_time(time);
            reply.u64(time.sec).u64(time.nsec);
        }
        // Neither a generation nor a version of the data.
        reply.u64(0).u64(0);
        Ok(())
    }

    fn set_attributes(&self, body: &mut Decoder) -> Result<(), Refused> {
        let (fid, valid, mode, _user, _group, size) =
            (body.u32()?, body.u32()?, body.u32()?, body.u32()?, body.u32()?, body.u64()?);
        let mut time = || -> Result<_, Refused> { Ok(Timespec { sec: body.u64()?, nsec: body.u64()? }) };
        let (accessed, written) = (time()?, time()?);
        let (folder, path) = self.place_to_change(fid)?;
        let has = |bits: u32| valid & bits != 0;
        if has(setattr::SIZE) {
            match &self.fid(fid)?.open {
                Open::File { file, write: true, .. } => tree::resize(file, size)?,
                _ => folder.resize(path, size)?,
            }
        }
        // Who owns it is Windows' business. A guest that sets that is told that all is well, as `cp -a` and `tar`
        // would stop otherwise.
        if has(setattr::MODE | TIMES) {
            let time = |set: u32, exact: u32, time: Timespec| match (has(set), has(exact)) {
                (false, _) => Ok(0),
                (true, false) => tree::now(),
                (true, true) => tree::to_file_time(time).ok_or(Refused(Errno::EINVAL)),
            };
            let accessed = time(setattr::ATIME, setattr::ATIME_SET, accessed)?;
            let written = time(setattr::MTIME, setattr::MTIME_SET, written)?;
            let read_only = has(setattr::MODE).then_some(mode & 0o222 == 0);
            folder.change(path, accessed, written, read_only)?;
        }
        Ok(())
    }

    fn open(&mut self, body: &mut Decoder, reply: &mut Encoder) -> Result<(), Refused> {
        let (fid, flags) = (body.u32()?, body.u32()?);
        if !matches!(self.fid(fid)?.open, Open::Not) {
            return Err(Refused(Errno::EINVAL));
        }
        let (read, write) = access(flags)?;
        let empty = flags & open::O_TRUNC != 0;
        let (folder, path) = if write || empty { self.place_to_change(fid)? } else { self.place(fid)? };
        let seen = folder.look(path)?;
        let open = if seen.is_dir() {
            if write || empty {
                return Err(Refused(Errno::EISDIR));
            }
            // It's read when the guest reads it.
            Open::Folder { entries: Vec::new(), bytes: 0 }
        } else if seen.link {
            return Err(Refused(Errno::EACCES));
        } else if flags & open::O_DIRECTORY != 0 {
            return Err(Refused(Errno::ENOTDIR));
        } else {
            self.room_for_a_file()?;
            let file = folder.file(path, read, write || empty)?;
            if empty {
                tree::resize(&file, 0)?;
            }
            Open::File { file, read, write, append: flags & open::O_APPEND != 0 }
        };
        self.opened(fid, open, seen.qid(), reply);
        Ok(())
    }

    fn create(&mut self, body: &mut Decoder, reply: &mut Encoder) -> Result<(), Refused> {
        let (fid, name, flags, mode) = (body.u32()?, body.str()?, body.u32()?, body.u32()?);
        if !matches!(self.fid(fid)?.open, Open::Not) {
            return Err(Refused(Errno::EINVAL));
        }
        let (read, write) = access(flags)?;
        self.room_for_a_file()?;
        let (folder, path) = self.place_to_change(fid)?;
        let path = below(path, &name)?;
        let empty = flags & open::O_TRUNC != 0;
        let how = Make {
            read,
            write: write || empty,
            anew: flags & open::O_EXCL != 0,
            read_only: mode & 0o222 == 0,
        };
        let file = folder.make_file(&path, how)?;
        if empty {
            tree::resize(&file, 0)?;
        }
        let qid = tree::look(&file)?.qid();
        // From here on the guest means the file by it, and not the folder any more.
        self.fids.get_mut(&fid).ok_or(Refused(errno::EBADF))?.path = path;
        self.opened(fid, Open::File { file, read, write, append: flags & open::O_APPEND != 0 }, qid, reply);
        Ok(())
    }

    fn room_for_a_file(&self) -> Result<(), Refused> {
        if self.files < MOST_FILES { Ok(()) } else { Err(Refused(errno::EMFILE)) }
    }

    fn opened(&mut self, fid: u32, open: Open, qid: Qid, reply: &mut Encoder) {
        if let Some(fid) = self.fids.get_mut(&fid) {
            self.files += usize::from(matches!(open, Open::File { .. }));
            fid.open = open;
        }
        qid.put(reply);
        // As much at once as a message holds.
        reply.u32(0);
    }

    /// The most bytes of data that a reply may have.
    fn most(&self, asked: u32) -> usize {
        (asked as usize).min(self.message.unwrap_or(READ_HEADER) - READ_HEADER)
    }

    fn read(&self, body: &mut Decoder, reply: &mut Encoder) -> Result<(), Refused> {
        let (fid, offset, count) = (body.u32()?, body.u64()?, body.u32()?);
        let Open::File { file, read: true, .. } = &self.fid(fid)?.open else {
            return Err(Refused(errno::EBADF));
        };
        let mut data = vec![0; self.most(count)];
        let read = tree::read(file, offset, &mut data)?;
        reply.u32(read as u32).bytes(&data[..read]);
        Ok(())
    }

    fn write(&self, body: &mut Decoder, reply: &mut Encoder) -> Result<(), Refused> {
        let (fid, offset, count) = (body.u32()?, body.u64()?, body.u32()?);
        let data = body.take(count as usize)?;
        let Open::File { file, write: true, append, .. } = &self.fid(fid)?.open else {
            return Err(Refused(errno::EBADF));
        };
        reply.u32(tree::write(file, (!append).then_some(offset), data)? as u32);
        Ok(())
    }

    fn list(&mut self, body: &mut Decoder, reply: &mut Encoder) -> Result<(), Refused> {
        let (fid, offset, count) = (body.u32()?, body.u64()?, body.u32()?);
        let Open::Folder { bytes, .. } = self.fid(fid)?.open else {
            return Err(Refused(Errno::ENOTDIR));
        };
        // From the start it's what is there now, and from then on the rest of that, whatever changes meanwhile.
        if offset == 0 {
            let (folder, path) = self.place(fid)?;
            let others = self.listed - bytes;
            let entries = folder.entries(path, MOST_LISTED - others)?;
            let bytes = entries.iter().map(|entry| size_of::<Entry>() + entry.name.len()).sum();
            self.listed = others + bytes;
            if let Some(fid) = self.fids.get_mut(&fid) {
                fid.open = Open::Folder { entries, bytes };
            }
        }
        let Open::Folder { entries, .. } = &self.fid(fid)?.open else {
            return Err(Refused(Errno::ENOTDIR));
        };
        let most = self.most(count);
        let start = usize::try_from(offset).unwrap_or(usize::MAX).min(entries.len());
        let mut data = Encoder::default();
        let mut used = 0;
        for (index, entry) in entries.iter().enumerate().skip(start) {
            let size = Qid::SIZE + 8 + 1 + 2 + entry.name.len();
            if used + size > most {
                // The guest would take none at all for the end.
                if used == 0 {
                    return Err(Refused(Errno::EINVAL));
                }
                break;
            }
            used += size;
            entry.qid.put(&mut data);
            data.u64(index as u64 + 1).u8(entry.ty).str(&entry.name)?;
        }
        reply.u32(used as u32).bytes(data.written());
        Ok(())
    }

    fn make_folder(&self, body: &mut Decoder, reply: &mut Encoder) -> Result<(), Refused> {
        let (fid, name) = (body.u32()?, body.str()?);
        let (folder, path) = self.place_to_change(fid)?;
        folder.make_folder(&below(path, &name)?)?.qid().put(reply);
        Ok(())
    }

    fn unlink(&self, body: &mut Decoder) -> Result<(), Refused> {
        let (fid, name, flags) = (body.u32()?, body.str()?, body.u32()?);
        let (folder, path) = self.place_to_change(fid)?;
        folder.remove(&below(path, &name)?, flags & AT_REMOVEDIR != 0)
    }

    fn rename(&mut self, body: &mut Decoder) -> Result<(), Refused> {
        let (from, old, to, new) = (body.u32()?, body.str()?, body.u32()?, body.str()?);
        let index = self.fid(from)?.folder;
        if self.fid(to)?.folder != index {
            return Err(Refused(errno::EXDEV));
        }
        let (folder, path) = self.place_to_change(from)?;
        let old = below(path, &old)?;
        let new = below(self.place(to)?.1, &new)?;
        folder.rename(&old, &new)?;
        // The guest goes on using what it has for it and for what is in it.
        for fid in self.fids.values_mut().filter(|fid| fid.folder == index) {
            let ends = matches!(fid.path.get(old.len()), None | Some(&SEPARATOR));
            if ends && fid.path.get(..old.len()).is_some_and(|start| same(start, &old)) {
                fid.path.splice(..old.len(), new.iter().copied());
            }
        }
        Ok(())
    }

    fn room(&self, body: &mut Decoder, reply: &mut Encoder) -> Result<(), Refused> {
        let room = self.place(body.u32()?)?.0.room()?;
        reply.u32(FILE_SYSTEM).u32(room.unit).u64(room.units).u64(room.free).u64(room.available);
        // Windows counts no files.
        reply.u64(0).u64(0).u64(0).u32(names::LONGEST as u32);
        Ok(())
    }
}

const SEPARATOR: u16 = b'\\' as u16;

/// The path of `name` in the folder at `path`.
fn below(path: &[u16], name: &str) -> Result<Vec<u16>, Refused> {
    let name = names::plain(name).map_err(|refused| match refused {
        names::Refused::TooLong => Refused(errno::ENAMETOOLONG),
        names::Refused::NotPlain => Refused(Errno::EINVAL),
    })?;
    if path.len() + 1 + name.len() > LONGEST_PATH {
        return Err(Refused(errno::ENAMETOOLONG));
    }
    let mut below = Vec::with_capacity(path.len() + 1 + name.len());
    below.extend_from_slice(path);
    if !path.is_empty() {
        below.push(SEPARATOR);
    }
    below.extend_from_slice(&name);
    Ok(below)
}

/// Whether `flags` are for reading and for writing.
fn access(flags: u32) -> Result<(bool, bool), Refused> {
    match flags & open::O_ACCMODE {
        open::O_RDONLY => Ok((true, false)),
        open::O_WRONLY => Ok((false, true)),
        open::O_RDWR => Ok((true, true)),
        _ => Err(Refused(Errno::EINVAL)),
    }
}

/// Serves the connections that come through one pair of pipes, one after another, until the VMM closes it.
pub fn serve(ends: Ends, folders: &Arc<[Folder]>) -> io::Result<()> {
    let Ends { from, to } = ends;
    let (mut from, mut data) = (io::BufReader::with_capacity(link::MOST, from), Vec::new());
    let mut open: Option<(u32, Session)> = None;
    while let Some(frame) = link::read(&mut from, &mut data)? {
        let number = frame.connection;
        match (frame.kind, &mut open) {
            (Kind::Open, _) => open = Some((number, Session::new(Arc::clone(folders)))),
            (Kind::Close, _) => open = None,
            (Kind::Data, Some((current, session))) if *current == number => {
                let mut failed = None;
                let sent = session.take(&data, |reply| {
                    reply
                        .chunks(link::MOST)
                        .try_for_each(|part| link::write(&to, Kind::Data, number, part))
                        .inspect_err(|error| {
                            failed = Some(io::Error::from(error.kind()));
                        })
                });
                if let Some(error) = failed {
                    return Err(error);
                }
                if sent.is_err() {
                    open = None;
                    link::write(&to, Kind::Close, number, &[])?;
                }
            }
            // It was on its way as the connection ended.
            (Kind::Data, _) => {}
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;
