//! What a VHDX says of the disk it's made on, read and written here and not by Windows.
//!
//! A machine's disk is made to name the right parent, by the machine's own list of snapshots, before Windows gets to
//! see it.
//!
//! Only what leads to a parent is read, and the log where it changes that. All else is left for Windows to judge.

use crate::text::{from_wide, wide};
use log::{Left, Log};
use std::fs::{File, OpenOptions};
use std::io;
use std::ops::Range;
use std::os::windows::fs::{FileExt, MetadataExt, OpenOptionsExt};
use std::path::{Component, Path, PathBuf};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ,
    GetVolumeNameForVolumeMountPointW, GetVolumePathNameW,
};

mod log;
#[cfg(test)]
pub(crate) mod tests;

const KIB: u64 = 1 << 10;
const MIB: u64 = 1 << 20;
const PAGE: usize = 4096;
/// The two headers, of which the one with the higher number holds.
const HEADERS: [u64; 2] = [64 * KIB, 128 * KIB];
/// Both copies of the list of regions, and the list at the start of the metadata's region.
const REGION_LISTS: [u64; 2] = [192 * KIB, 256 * KIB];
const LIST: usize = 64 << 10;
const MOST_ENTRIES: usize = 2047;
/// The end of the part with the headers and the lists of regions.
const HEAD_END: u64 = MIB;
/// Windows writes a locator of less than 2 KiB.
const LONGEST_LOCATOR: u32 = 64 << 10;

/// As they are in the file.
const METADATA: [u8; 16] = 0x8b7ca206_4790_4b9a_b8fe_575f050f886e_u128.to_be_bytes();
const FILE_PARAMETERS: [u8; 16] = 0xcaa16737_fa36_4d43_b3b6_33f0aa44e76b_u128.to_be_bytes();
const PARENT_LOCATOR: [u8; 16] = 0xa8d35f2d_b30b_454d_abf7_d3d84834ab0c_u128.to_be_bytes();
/// The kind of locator that names another VHDX file.
const VHDX_PARENT: [u8; 16] = 0xb04aefb7_d19e_4a81_b789_25b8e9445913_u128.to_be_bytes();

/// What goes with each other as [`Words::pairs`]: by which the parent is known, and where it is.
const LINKAGE: &str = "parent_linkage";
const LINKAGE_2: &str = "parent_linkage2";
const ABSOLUTE: &str = "absolute_win32_path";
const RELATIVE: &str = "relative_path";
const VOLUME: &str = "volume_path";

/// Has the disk at `path`, which is made on another, say that this is `parent` and nothing else. Windows still
/// finds out whether the disk there is the right one. A disk that says so already isn't written to, unless its log
/// still has something to change in that.
/// Nor is one that was made on something else than what is at `parent` now, as Windows would refuse it then, and
/// it could no longer be told where that is.
///
/// Nothing may have the disk open to write. Neither it nor `parent` is opened by Windows' own disk calls, and
/// no path that the disk names is opened at all.
pub fn name_parent(path: &Path, parent: &Path) -> io::Result<()> {
    let path = &itself(path)?;
    let refuse = |error| about(path, &error);
    finish_log(path)?;
    let words = Words::read(&View::of(&open(path, false)?)?).map_err(refuse)?;
    if words.lead_only_to(path, parent) {
        return Ok(());
    }
    if words.is_child && !words.know(&identity(&itself(parent)?)?) {
        let other = format!("it was made on another disk than {}, or that one has changed", parent.display());
        return Err(refuse(damaged(&other)));
    }
    let file = open(path, true)?;
    let view = View::of(&file)?;
    Words::read(&view).and_then(|words| words.replace(&file, path, parent, None)).map_err(refuse)?;
    let now = Words::read(&view).map_err(refuse)?;
    if now.lead_only_to(path, parent) {
        Ok(())
    } else {
        Err(refuse(io::Error::other("it doesn't name the disk it was told")))
    }
}

/// Whether the disk at `path` was made on `parent` as that is now, which it knows by its identity. This and [`names`]
/// open nothing that the disk names, and write nothing. What the disk's log still has to change counts as done.
pub fn knows(path: &Path, parent: &Path) -> io::Result<bool> {
    let words = words_after_log(&itself(path)?)?;
    let parent = itself(parent).and_then(|parent| identity(&parent));
    match parent {
        Ok(parent) => Ok(words.is_child && words.know(&parent)),
        // Nothing can be made on what isn't there, or is no disk.
        Err(error) if [io::ErrorKind::NotFound, io::ErrorKind::InvalidData].contains(&error.kind()) => {
            Ok(false)
        }
        Err(error) => Err(error),
    }
}

/// Whether the disk at `path` says that `parent` is where the one is that it's made on, whatever is there now.
pub fn names(path: &Path, parent: &Path) -> io::Result<bool> {
    let path = &itself(path)?;
    let words = words_after_log(path)?;
    Ok(words.is_child && words.lead_to(path, parent))
}

/// Has the disk at `path` know `parent`, which it names, by the identity that has now. Windows gives both disks
/// of a merge a new one, and a power cut between the two leaves them strangers. Whoever calls this knows that it
/// was so.
pub fn know_again(path: &Path, parent: &Path) -> io::Result<()> {
    let own = &itself(path)?;
    let refuse = |error| about(own, &error);
    finish_log(own)?;
    let now = identity(&itself(parent)?)?;
    let file = open(own, true)?;
    let words = Words::read(&View::of(&file)?).map_err(refuse)?;
    if !words.lead_to(own, parent) {
        return Err(refuse(io::Error::other(format!("it doesn't name {}", parent.display()))));
    }
    words.replace(&file, own, parent, Some(now)).map_err(refuse)?;
    drop(file);
    name_parent(path, parent)
}

/// Whether the file at `path` was read and doesn't say as a whole disk does what it's made on. One that was only
/// begun doesn't.
pub fn is_unreadable(path: &Path) -> bool {
    let look = || {
        let path = itself(path)?;
        identity(&path)?;
        words_after_log(&path)
    };
    match look() {
        Ok(words) => words.is_child && words.linkage().is_none(),
        Err(error) => error.kind() == io::ErrorKind::InvalidData,
    }
}

/// Refuses the disk at `path` if it says that it's made on another, once what its log says of that is done.
pub fn names_no_parent(path: &Path) -> io::Result<()> {
    let path = &itself(path)?;
    finish_log(path)?;
    let words = Words::read(&View::of(&open(path, false)?)?).map_err(|error| about(path, &error))?;
    if words.is_child || words.locator.is_some() {
        return Err(about(path, &damaged("it says that it's made on another disk, and it isn't")));
    }
    Ok(())
}

/// Does what the disk's log still has to change in what the disk says of itself, as after a power cut. Else
/// Windows would do it later, as it opens the disk. A log that only changes other things is left to
/// Windows, and nothing is written unless all of it makes sense.
fn finish_log(path: &Path) -> io::Result<()> {
    let refuse = |error| about(path, &error);
    if log_with_words(&open(path, false)?).map_err(refuse)?.is_none() {
        return Ok(());
    }
    let file = open(path, true)?;
    let Some(log) = log_with_words(&file).map_err(refuse)? else { return Ok(()) };
    let now = View::of(&file)?;
    let left = log.left(now.len).map_err(refuse)?;
    let then = View { len: left.len, left: Some(&left), ..now };
    Words::read(&then).and_then(|_| log.finish(&file, &left)).map_err(refuse)
}

/// What the disk says of its parent once its log is done, which it isn't here.
fn words_after_log(path: &Path) -> io::Result<Words> {
    let refuse = |error| about(path, &error);
    let file = open(path, false)?;
    let view = View::of(&file)?;
    let Some(log) = log_with_words(&file).map_err(refuse)? else { return Words::read(&view).map_err(refuse) };
    let left = log.left(view.len).map_err(refuse)?;
    Words::read(&View { len: left.len, left: Some(&left), ..view }).map_err(refuse)
}

/// The disk's log, if it could change what the disk says of itself. One that reaches too far is refused in any case.
fn log_with_words(file: &File) -> io::Result<Option<Log>> {
    let view = View::of(file)?;
    let Some(log) = Log::of(file, view.len)? else { return Ok(None) };
    let region = metadata_region(&view);
    let words = |change: &Range<u64>| {
        overlap(change, &(0..HEAD_END)) || region.as_ref().map_or(true, |region| overlap(change, region))
    };
    Ok(log.may_change(view.len)?.iter().any(words).then_some(log))
}

/// What a refusal of a damaged disk ends with, and no other error. It's for a machine's own disk: a disk that is
/// in no snapshot has something else said in its place.
pub const GO_BACK: &str = ". Go back to an earlier snapshot, or put a copy of this file back";

fn about(path: &Path, error: &io::Error) -> io::Error {
    let advice = if error.kind() == io::ErrorKind::InvalidData { GO_BACK } else { "" };
    io::Error::new(error.kind(), format!("The disk {} can't be used: {error}{advice}", path.display()))
}

/// The disk's own path, if `path` is a link to it. Windows goes by the folder that the disk itself is in. Only an
/// administrator can make a link in a machine's folder.
#[allow(clippy::disallowed_methods)] // the machine's disk as a file, not what is on it
fn itself(path: &Path) -> io::Result<PathBuf> {
    let is_link = path.symlink_metadata().map_err(|error| about(path, &error))?.is_symlink();
    if is_link { path.canonicalize().map_err(|error| about(path, &error)) } else { Ok(path.to_owned()) }
}

/// What the disk at `path` is known by to those that are made on it, as they have it in their words. It changes
/// with what is in the disk.
fn identity(path: &Path) -> io::Result<String> {
    let file = open(path, false)?;
    let (_, header) = log::newest_header(&file).map_err(|error| about(path, &error))?;
    let id = &header[32..48];
    let (start, end) = (le32(id, 0), u64::from_be_bytes(std::array::from_fn(|i| id[8 + i])));
    Ok(format!(
        "{{{start:08x}-{:04x}-{:04x}-{:04x}-{:012x}}}",
        le16(id, 4),
        le16(id, 6),
        end >> 48,
        end & !(0xffff << 48)
    ))
}

/// Opens the file, and not what a link there leads to. Nobody can write to it for as long.
#[allow(clippy::disallowed_methods)] // the machine's disk as a file, not what is on it
fn open(path: &Path, to_write: bool) -> io::Result<File> {
    let file = OpenOptions::new()
        .read(true)
        .write(to_write)
        .share_mode(FILE_SHARE_READ)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
        .map_err(|error| about(path, &error))?;
    let is = file.metadata()?;
    if !is.is_file() || is.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Err(about(path, &io::Error::other("it is a link, or no file")));
    }
    Ok(file)
}

fn damaged(what: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, what.to_owned())
}

fn le16(from: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([from[at], from[at + 1]])
}

fn le32(from: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(std::array::from_fn(|i| from[at + i]))
}

fn le64(from: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(std::array::from_fn(|i| from[at + i]))
}

/// Whether the GUID at `at` is `wanted`. A file has the first three of its parts the other way round.
fn is_guid(from: &[u8], at: usize, wanted: &[u8; 16]) -> bool {
    let guid = &from[at..at + 16];
    [3, 2, 1, 0, 5, 4, 7, 6].iter().zip(wanted).all(|(&from, wanted)| guid[from] == *wanted)
        && guid[8..] == wanted[8..]
}

/// The CRC-32C of a header or a list, in which its own place counts as zeros.
fn checksum(of: &[u8]) -> u32 {
    const OF_A_BYTE: [u32; 256] = {
        let mut table = [0; 256];
        let mut byte = 0;
        while byte < 256 {
            let (mut crc, mut bit) = (byte as u32, 0);
            while bit < 8 {
                crc = (crc >> 1) ^ (0x82f6_3b78 & (crc & 1).wrapping_neg());
                bit += 1;
            }
            table[byte] = crc;
            byte += 1;
        }
        table
    };
    let mut crc = !0u32;
    for (at, byte) in of.iter().enumerate() {
        crc ^= u32::from(if (4..8).contains(&at) { 0 } else { *byte });
        crc = (crc >> 8) ^ OF_A_BYTE[crc as usize & 0xff];
    }
    !crc
}

fn read(file: &File, at: u64, len: usize) -> io::Result<Vec<u8>> {
    let mut bytes = vec![0; len];
    let mut done = 0;
    while done < len {
        match file.seek_read(&mut bytes[done..], at + done as u64)? {
            0 => return Err(damaged("it ends too soon")),
            read => done += read,
        }
    }
    Ok(bytes)
}

fn write(file: &File, at: u64, bytes: &[u8]) -> io::Result<()> {
    if file.seek_write(bytes, at)? != bytes.len() {
        return Err(io::ErrorKind::WriteZero.into());
    }
    file.sync_all()
}

fn overlap(one: &Range<u64>, other: &Range<u64>) -> bool {
    one.start < other.end && other.start < one.end
}

/// A disk's file as it is, or as it will be once its log is done.
struct View<'a> {
    file: &'a File,
    left: Option<&'a Left>,
    len: u64,
}

impl<'a> View<'a> {
    fn of(file: &'a File) -> io::Result<Self> {
        Ok(Self { file, left: None, len: file.metadata()?.len() })
    }

    fn read(&self, at: u64, len: usize) -> io::Result<Vec<u8>> {
        let Some(left) = self.left else { return read(self.file, at, len) };
        // The file may still have to grow.
        let there = self.file.metadata()?.len().saturating_sub(at).min(len as u64) as usize;
        let mut bytes = read(self.file, at, there)?;
        bytes.resize(len, 0);
        left.change(at, &mut bytes);
        Ok(bytes)
    }
}

/// All that a disk says of its parent.
struct Words {
    /// The region with the metadata, and the parts of it that are taken, from its start.
    region: Range<u64>,
    taken: Vec<Range<u64>>,
    is_child: bool,
    /// Where in the file the entry of the locator is, and its names with their texts.
    locator: Option<(u64, Vec<(String, String)>)>,
}

impl Words {
    fn read(file: &View) -> io::Result<Self> {
        let region = metadata_region(file)?;
        let list = file.read(region.start, LIST)?;
        let count = usize::from(le16(&list, 10));
        if &list[..8] != b"metadata" || count > MOST_ENTRIES {
            return Err(damaged("the list of its metadata is broken"));
        }
        let mut words = Self { region, taken: Vec::new(), is_child: false, locator: None };
        words.taken.push(0..LIST as u64);
        let mut parameters = None;
        for (index, entry) in list[32..].as_chunks::<32>().0.iter().take(count).enumerate() {
            let (at, length) = (le32(entry, 16), le32(entry, 20));
            let place = u64::from(at)..u64::from(at) + u64::from(length);
            if place.end > words.region.end - words.region.start {
                return Err(damaged("a part of its metadata is past the end"));
            }
            let start = words.region.start + place.start;
            words.taken.push(place);
            if is_guid(entry, 0, &FILE_PARAMETERS) {
                if length != 8 || parameters.is_some() {
                    return Err(damaged("it doesn't say what kind of disk it is"));
                }
                parameters = Some(le32(&file.read(start, 8)?, 4));
            } else if is_guid(entry, 0, &PARENT_LOCATOR) {
                if length > LONGEST_LOCATOR || words.locator.is_some() {
                    return Err(damaged("it doesn't say clearly which disk it's made on"));
                }
                let pairs = pairs(&file.read(start, length as usize)?)
                    .ok_or_else(|| damaged("it doesn't say which disk it's made on"))?;
                words.locator = Some((words.region.start + 32 * (index as u64 + 1), pairs));
            }
        }
        let parameters = parameters.ok_or_else(|| damaged("it doesn't say what kind of disk it is"))?;
        words.is_child = parameters & 2 != 0;
        Ok(words)
    }

    /// What the disk knows the one by that it's made on.
    fn linkage(&self) -> Option<&(String, String)> {
        self.locator.iter().flat_map(|(_, pairs)| pairs).find(|(name, _)| name == LINKAGE)
    }

    /// Whether the disk was made on one of this identity.
    fn know(&self, identity: &str) -> bool {
        let pairs = self.locator.iter().flat_map(|(_, pairs)| pairs);
        let mut known = pairs.filter(|(name, _)| [LINKAGE, LINKAGE_2].contains(&name.as_str()));
        known.any(|(_, text)| text.eq_ignore_ascii_case(identity))
    }

    /// Whether one of the paths that the disk at `path` names is that of `parent`.
    fn lead_to(&self, path: &Path, parent: &Path) -> bool {
        let mut pairs = self.locator.iter().flat_map(|(_, pairs)| pairs);
        pairs.any(|(name, text)| match name.as_str() {
            ABSOLUTE => same_path(text, parent),
            VOLUME => by_volume(parent).is_some_and(|parent| same_path(text, Path::new(&parent))),
            RELATIVE => beside(path, text).is_some_and(|to| same_path(&to.to_string_lossy(), parent)),
            _ => false,
        })
    }

    /// Whether the disk at `path` names `parent` and no other file. A path from it to its parent goes wrong when
    /// it's moved, as each disk is that becomes a snapshot. One to a place beside the disk where nothing is does
    /// no harm.
    fn lead_only_to(&self, path: &Path, parent: &Path) -> bool {
        let Some((_, pairs)) = self.locator.as_ref().filter(|_| self.is_child) else { return false };
        let each_once = [LINKAGE, LINKAGE_2, ABSOLUTE, RELATIVE, VOLUME];
        let mut found: Vec<&str> = pairs.iter().map(|(name, _)| name.as_str()).collect();
        found.sort_unstable();
        let doubled = found.windows(2).any(|pair| pair[0] == pair[1]);
        let needed = [LINKAGE, ABSOLUTE].iter().all(|name| found.contains(name));
        needed
            && !doubled
            && found.iter().all(|name| each_once.contains(name))
            && pairs.iter().all(|(name, text)| match name.as_str() {
                ABSOLUTE => same_path(text, parent),
                VOLUME => by_volume(parent).is_some_and(|parent| same_path(text, Path::new(&parent))),
                RELATIVE => beside(path, text)
                    .is_some_and(|to| same_path(&to.to_string_lossy(), parent) || is_nothing(&to)),
                _ => true,
            })
    }

    /// Writes the locator anew in a free place, and only then has the list lead there, so that a crash leaves
    /// the one or the other. The parent is known by what it was, or by `identity` if there is one.
    fn replace(&self, file: &File, path: &Path, parent: &Path, identity: Option<String>) -> io::Result<()> {
        let (entry, pairs) = self
            .locator
            .as_ref()
            .filter(|_| self.is_child)
            .ok_or_else(|| damaged("it says that it's made on no other disk, and it is"))?;
        let linkage =
            self.linkage().ok_or_else(|| damaged("it doesn't say how to know the disk it's made on"))?;
        let mut new = vec![linkage.clone()];
        match identity {
            Some(identity) => new[0].1 = identity,
            // The other thing that it may know its parent by.
            None => new.extend(pairs.iter().find(|(name, _)| name == LINKAGE_2).cloned()),
        }
        let absolute = parent.to_str().ok_or_else(|| io::Error::other("its parent's path isn't text"))?;
        new.push((ABSOLUTE.to_owned(), absolute.to_owned()));
        let relative = path.parent().and_then(|folder| parent.strip_prefix(folder).ok());
        if let Some(relative) = relative.and_then(Path::to_str) {
            new.push((RELATIVE.to_owned(), format!(r".\{relative}")));
        }
        let item = locator(&new)?;
        let length = item.len() as u64;
        let mut places = (LIST as u64..self.region.end - self.region.start).step_by(PAGE);
        let place = places
            .find(|&at| {
                let place = at..at + length;
                place.end <= self.region.end - self.region.start
                    && !self.taken.iter().any(|taken| overlap(taken, &place))
            })
            .ok_or_else(|| io::Error::other("its metadata has no room for its parent's path"))?;
        write(file, self.region.start + place, &item)?;
        write(file, entry + 16, &[place as u32, length as u32].map(u32::to_le_bytes).concat())
    }
}

/// The names and texts in a locator.
fn pairs(item: &[u8]) -> Option<Vec<(String, String)>> {
    if item.len() < 20 || !is_guid(item, 0, &VHDX_PARENT) {
        return None;
    }
    let text = |at: u32, len: u16| {
        let bytes = item.get(at as usize..at as usize + usize::from(len))?;
        let units: Vec<u16> = bytes.as_chunks::<2>().0.iter().map(|unit| le16(unit, 0)).collect();
        String::from_utf16(&units).ok()
    };
    // More than the five there are would only have to be read to be refused.
    let count = Some(usize::from(le16(item, 18))).filter(|count| *count <= 16)?;
    (0..count)
        .map(|index| {
            let entry = item.get(20 + 12 * index..32 + 12 * index)?;
            Some((text(le32(entry, 0), le16(entry, 8))?, text(le32(entry, 4), le16(entry, 10))?))
        })
        .collect()
}

/// A locator with these names and texts.
fn locator(pairs: &[(String, String)]) -> io::Result<Vec<u8>> {
    let mut item = vec![0; 20 + 12 * pairs.len()];
    for (part, from) in [3, 2, 1, 0, 5, 4, 7, 6, 8, 9, 10, 11, 12, 13, 14, 15].into_iter().enumerate() {
        item[part] = VHDX_PARENT[from];
    }
    item[18..20].copy_from_slice(&(pairs.len() as u16).to_le_bytes());
    for (index, (name, text)) in pairs.iter().enumerate() {
        for (part, text) in [name, text].into_iter().enumerate() {
            let bytes: Vec<u8> = text.encode_utf16().flat_map(u16::to_le_bytes).collect();
            let length = u16::try_from(bytes.len()).map_err(|_| io::Error::other("a path is too long"))?;
            let entry = 20 + 12 * index;
            let at = item.len() as u32;
            item[entry + 4 * part..][..4].copy_from_slice(&at.to_le_bytes());
            item[entry + 8 + 2 * part..][..2].copy_from_slice(&length.to_le_bytes());
            item.extend(bytes);
        }
    }
    Ok(item)
}

/// Where the metadata is. The two lists of regions have to agree, so that it doesn't matter which one Windows
/// goes by.
fn metadata_region(file: &View) -> io::Result<Range<u64>> {
    let mut lists = Vec::new();
    for at in REGION_LISTS {
        let list = file.read(at, LIST)?;
        if &list[..4] == b"regi" && le32(&list, 4) == checksum(&list) {
            lists.push(list);
        }
    }
    let list = lists.pop().ok_or_else(|| damaged("neither list of its regions is whole"))?;
    if lists.pop().is_some_and(|other| other != list) {
        return Err(damaged("the two lists of its regions differ"));
    }
    let count = (le32(&list, 8) as usize).min(MOST_ENTRIES);
    let entries = list[16..].as_chunks::<32>().0.iter().take(count);
    let mut found = entries.filter(|entry| is_guid(*entry, 0, &METADATA));
    let (Some(entry), None) = (found.next(), found.next()) else {
        return Err(damaged("it doesn't say where its metadata is"));
    };
    let (start, length) = (le64(entry, 16), u64::from(le32(entry, 24)));
    match start.checked_add(length) {
        Some(end) if start >= HEAD_END && length >= MIB && end <= file.len => Ok(start..end),
        _ => Err(damaged("its metadata can't be where it says")),
    }
}

/// Whether both are the same file as Windows names them: in any case, with or without `\\?\` before a drive.
fn same_path(text: &str, path: &Path) -> bool {
    let plain = |path: &str| {
        let path = path.to_lowercase();
        match path.strip_prefix(r"\\?\") {
            Some(rest) if rest.as_bytes().get(1) == Some(&b':') => rest.to_owned(),
            _ => path,
        }
    };
    path.to_str().is_some_and(|path| plain(path) == plain(text))
}

/// Where a relative `text` leads from the disk at `path`, if that is in the disk's own folder or below.
fn beside(path: &Path, text: &str) -> Option<PathBuf> {
    let mut to = path.parent()?.to_owned();
    for part in Path::new(text).components() {
        match part {
            Component::CurDir => {}
            Component::Normal(name) if !name.to_string_lossy().contains(':') => to.push(name),
            _ => return None,
        }
    }
    Some(to)
}

#[allow(clippy::disallowed_methods)] // a place of the host's own, where nothing is to be
fn is_nothing(path: &Path) -> bool {
    path.symlink_metadata().is_err_and(|error| error.kind() == io::ErrorKind::NotFound)
}

/// `path` as it is named by its volume and not by a drive's letter, as Windows writes it too.
fn by_volume(path: &Path) -> Option<String> {
    let mut root = vec![0u16; super::PATH_UNITS];
    let text = wide(path);
    // SAFETY: the path ends in a zero, and the buffer is as long as said.
    if unsafe { GetVolumePathNameW(text.as_ptr(), root.as_mut_ptr(), root.len() as u32) } == 0 {
        return None;
    }
    let mut volume = [0u16; super::VOLUME_NAME_UNITS];
    // SAFETY: Windows ended the root in a zero, and the buffer is as long as said.
    if unsafe { GetVolumeNameForVolumeMountPointW(root.as_ptr(), volume.as_mut_ptr(), volume.len() as u32) }
        == 0
    {
        return None;
    }
    let rest = path.strip_prefix(from_wide(&root)).ok()?;
    Some(format!("{}{}", from_wide(&volume), rest.to_str()?))
}
