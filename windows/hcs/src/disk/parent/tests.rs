mod cut;

use super::*;
use crate::disk::{Kind, VirtualDisk, create_differencing_vhdx, create_vhdx};
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::PathBuf;
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicU32, Ordering};
use windows_sys::Win32::Foundation::{ERROR_PIPE_LISTENING, GetLastError, INVALID_HANDLE_VALUE};
use windows_sys::Win32::Storage::FileSystem::PIPE_ACCESS_DUPLEX;
use windows_sys::Win32::System::Pipes::{ConnectNamedPipe, CreateNamedPipeW, PIPE_NOWAIT};

/// A disk and one made on it, in a folder of this test's own that goes with it.
struct Disks {
    folder: PathBuf,
    own: PathBuf,
    child: PathBuf,
}

impl Disks {
    fn new() -> Self {
        static MADE: AtomicU32 = AtomicU32::new(0);
        let name = format!("gh-parent-{}-{}", std::process::id(), MADE.fetch_add(1, Ordering::Relaxed));
        let folder = std::env::temp_dir().join(name);
        std::fs::create_dir_all(folder.join("else")).unwrap();
        let (own, child) = (folder.join("own.vhdx"), folder.join("child.vhdx"));
        create_vhdx(&own, 64 * MIB).unwrap();
        create_differencing_vhdx(&child, &own).unwrap();
        // One that Windows can't tell from the right one.
        std::fs::copy(&own, folder.join("else").join("copy.vhdx")).unwrap();
        Disks { folder, own, child }
    }

    /// What Windows wrote of the parent, but for `name`, which has `text` now. None takes it out.
    fn with(&self, name: &str, text: Option<&str>) -> Vec<(String, String)> {
        let (_, mut pairs) = words(&self.child).locator.unwrap();
        pairs.retain(|(there, _)| there != name);
        pairs.extend(text.map(|text| (name.to_owned(), text.to_owned())));
        pairs
    }

    /// Has the child say this of its parent.
    fn say(&self, pairs: &[(String, String)]) {
        let file = open(&self.child, true).unwrap();
        let words = Words::read(&View::of(&file).unwrap()).unwrap();
        let (entry, _) = words.locator.unwrap();
        let (item, place) = (locator(pairs).unwrap(), words.region.end - words.region.start - 64 * KIB);
        write(&file, words.region.start + place, &item).unwrap();
        write(&file, entry + 16, &[place as u32, item.len() as u32].map(u32::to_le_bytes).concat()).unwrap();
    }

    /// Where Windows reads the rest of the child from.
    fn reads_from(&self) -> PathBuf {
        VirtualDisk::open(&self.child, Kind::Vhdx).unwrap().parent().unwrap()
    }
}

impl Drop for Disks {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.folder);
    }
}

fn words(path: &Path) -> Words {
    Words::read(&View::of(&open(path, false).unwrap()).unwrap()).unwrap()
}

fn is(one: &Path, other: &Path) -> bool {
    same_path(one.to_str().unwrap(), other)
}

#[test]
fn what_windows_wrote_is_understood_and_left_as_it_is() {
    let disks = Disks::new();
    let pairs = words(&disks.child).locator.unwrap().1;
    let names: Vec<&str> = pairs.iter().map(|(name, _)| name.as_str()).collect();
    assert_eq!(names, [LINKAGE, ABSOLUTE, RELATIVE, VOLUME, LINKAGE_2]);
    let before = std::fs::read(&disks.child).unwrap();
    name_parent(&disks.child, &disks.own).unwrap();
    assert!(before == std::fs::read(&disks.child).unwrap(), "it was written to");

    // One that was moved, as a snapshot is, has a relative path that leads to nothing.
    let moved = disks.folder.join("else").join("moved.vhdx");
    std::fs::rename(&disks.child, &moved).unwrap();
    name_parent(&moved, &disks.own).unwrap();
    assert!(before == std::fs::read(&moved).unwrap(), "it was written to");
    // Unless there is something.
    std::fs::copy(&disks.own, disks.folder.join("else").join("own.vhdx")).unwrap();
    name_parent(&moved, &disks.own).unwrap();
    let opened = VirtualDisk::open(&moved, Kind::Vhdx).unwrap();
    assert!(is(&opened.parent().unwrap(), &disks.own));
}

#[test]
fn a_disk_that_names_another_is_made_to_name_its_own() {
    let disks = Disks::new();
    let copy = disks.folder.join("else").join("copy.vhdx");
    let copy = copy.to_str().unwrap();
    let mut doubled = disks.with(RELATIVE, Some(r".\else\copy.vhdx"));
    doubled.push((RELATIVE.into(), r".\own.vhdx".into()));
    let only_copy = [
        (LINKAGE.into(), words(&disks.child).locator.unwrap().1[0].1.clone()),
        (ABSOLUTE.into(), copy.into()),
    ];
    for said in [
        disks.with(ABSOLUTE, Some(copy)),
        disks.with(ABSOLUTE, None),
        disks.with(RELATIVE, Some(r".\else\copy.vhdx")),
        disks.with(RELATIVE, Some(r"..\nothing\own.vhdx")),
        disks.with(RELATIVE, Some(r".\own.vhdx:stream")),
        disks.with(RELATIVE, Some(copy)),
        disks.with(VOLUME, Some(r"\\?\Volume{00000000-0000-0000-0000-000000000000}\own.vhdx")),
        disks.with(VOLUME, Some(r"\\?\UNC\localhost\nothing\own.vhdx")),
        disks.with("another_path", Some(copy)),
        only_copy.to_vec(),
        doubled,
    ] {
        disks.say(&said);
        assert!(!words(&disks.child).lead_only_to(&disks.child, &disks.own), "{said:?}");
        name_parent(&disks.child, &disks.own).unwrap();
        assert!(is(&disks.reads_from(), &disks.own), "{said:?}");
    }
    // As Windows reads it, the last of them did lead to the other before.
    disks.say(&only_copy);
    assert!(is(&disks.reads_from(), Path::new(copy)));
}

/// A pipe of ours, which knows whether anybody opened it.
struct Pipe {
    end: OwnedHandle,
    far: String,
}

impl Pipe {
    fn new() -> Self {
        let name = format!("gh-parent-{}", std::process::id());
        let text = wide(format!(r"\\.\pipe\{name}"));
        // SAFETY: the name ends in a zero, and there are no security attributes.
        let end = unsafe {
            CreateNamedPipeW(text.as_ptr(), PIPE_ACCESS_DUPLEX, PIPE_NOWAIT, 1, 512, 512, 0, null())
        };
        assert_ne!(end, INVALID_HANDLE_VALUE);
        // SAFETY: made just now, and nobody else has it.
        Pipe { end: unsafe { OwnedHandle::from_raw_handle(end) }, far: format!(r"\\localhost\pipe\{name}") }
    }

    fn was_opened(&self) -> bool {
        // SAFETY: the pipe is open, and doesn't wait.
        let connected = unsafe { ConnectNamedPipe(self.end.as_raw_handle(), null_mut()) };
        // SAFETY: this only reads what the call left.
        connected != 0 || unsafe { GetLastError() } != ERROR_PIPE_LISTENING
    }
}

#[test]
fn nothing_that_the_disk_names_is_opened() {
    let disks = Disks::new();
    let pipe = Pipe::new();
    let mut far = vec![words(&disks.child).locator.unwrap().1[0].clone()];
    far.extend([ABSOLUTE, RELATIVE, VOLUME].map(|name| (name.to_owned(), pipe.far.clone())));
    disks.say(&far);
    assert!(!pipe.was_opened());
    name_parent(&disks.child, &disks.own).unwrap();
    assert!(is(&disks.reads_from(), &disks.own));
    names_no_parent(&disks.child).unwrap_err();
    disks.say(&far);
    assert!(knows(&disks.child, &disks.own).unwrap());
    assert!(!names(&disks.child, &disks.own).unwrap());
    know_again(&disks.child, &disks.own).unwrap_err();
    assert!(!is_unreadable(&disks.child));
    assert!(!pipe.was_opened(), "somebody opened it");

    // This is how it is without that.
    disks.say(&far);
    assert!(VirtualDisk::open(&disks.child, Kind::Vhdx).is_err());
    if !pipe.was_opened() {
        eprintln!("this Windows doesn't open it, so this shows nothing here");
    }
}

/// Gives the disk another identity, as a merge does.
fn give_identity(path: &Path, with: u8) {
    let file = open(path, true).unwrap();
    for at in HEADERS {
        let mut header = read(&file, at, PAGE).unwrap();
        header[32..48].fill(with);
        let sum = checksum(&header);
        header[4..8].copy_from_slice(&sum.to_le_bytes());
        write(&file, at, &header).unwrap();
    }
}

#[test]
fn a_disk_is_asked_what_it_is_made_on() {
    let disks = Disks::new();
    let stranger = disks.folder.join("stranger.vhdx");
    create_vhdx(&stranger, 64 * MIB).unwrap();
    let ask = |child: &Path, parent: &Path| (knows(child, parent).unwrap(), names(child, parent).unwrap());
    // Nothing was written to the child yet, so it is known by what its parent is.
    assert_eq!(ask(&disks.child, &disks.child), (true, false));
    give_identity(&disks.child, 5);
    let before = std::fs::read(&disks.child).unwrap();
    assert_eq!(ask(&disks.child, &disks.own), (true, true));
    assert_eq!(ask(&disks.child, &stranger), (false, false));
    assert_eq!(ask(&disks.child, &disks.child), (false, false));
    assert_eq!(ask(&disks.own, &stranger), (false, false), "one that is made on nothing");

    // A folder that was moved by hand.
    let moved = disks.folder.join("else").join("moved.vhdx");
    std::fs::copy(&disks.own, &moved).unwrap();
    assert_eq!(ask(&disks.child, &moved), (true, false));

    give_identity(&disks.own, 7);
    assert_eq!(ask(&disks.child, &disks.own), (false, true));
    std::fs::write(&disks.own, "no disk at all").unwrap();
    assert_eq!(ask(&disks.child, &disks.own), (false, true));
    std::fs::remove_file(&disks.own).unwrap();
    assert_eq!(ask(&disks.child, &disks.own), (false, true));
    assert!(before == std::fs::read(&disks.child).unwrap(), "it was written to");

    // Whoever has it open may be writing.
    let _held = OpenOptions::new().write(true).share_mode(3).open(&disks.child).unwrap();
    knows(&disks.child, &stranger).unwrap_err();
    names(&disks.child, &stranger).unwrap_err();
    assert!(!is_unreadable(&disks.child));
}

#[test]
fn a_parent_with_another_identity_is_known_again() {
    let disks = Disks::new();
    give_identity(&disks.own, 7);
    let opened = VirtualDisk::open(&disks.child, Kind::Vhdx).map(drop);
    assert!(opened.unwrap_err().parent_is_another(), "as Windows says");
    assert!(!knows(&disks.child, &disks.own).unwrap());
    know_again(&disks.child, &disks.own).unwrap();
    assert!(is(&disks.reads_from(), &disks.own));
    assert!(knows(&disks.child, &disks.own).unwrap());

    let stranger = disks.folder.join("stranger.vhdx");
    create_vhdx(&stranger, 64 * MIB).unwrap();
    let before = std::fs::read(&disks.child).unwrap();
    let refused = know_again(&disks.child, &stranger).unwrap_err().to_string();
    assert!(refused.contains("doesn't name") && refused.contains("stranger.vhdx"), "{refused}");
    know_again(&disks.own, &stranger).unwrap_err();
    assert!(before == std::fs::read(&disks.child).unwrap(), "it was written to");
}

/// Such a disk is one that was changed by hand, or whose machine's list of snapshots is wrong.
#[test]
fn a_disk_made_on_another_than_it_is_told_stays_as_it_is() {
    let disks = Disks::new();
    let stranger = disks.folder.join("stranger.vhdx");
    create_vhdx(&stranger, 64 * MIB).unwrap();
    let before = std::fs::read(&disks.child).unwrap();
    let refused = name_parent(&disks.child, &stranger).unwrap_err().to_string();
    assert!(refused.contains("made on another disk than") && refused.contains("stranger.vhdx"), "{refused}");
    let gone = name_parent(&disks.child, &disks.folder.join("gone.vhdx")).unwrap_err().to_string();
    assert!(gone.contains("gone.vhdx"), "{gone}");
    assert!(before == std::fs::read(&disks.child).unwrap(), "it was written to");
    assert!(is(&disks.reads_from(), &disks.own));
}

/// An administrator may have put the disk on another drive.
#[test]
fn a_disk_that_is_a_link_is_held_to_what_the_file_itself_leads_to() {
    let disks = Disks::new();
    let there = disks.folder.join("there");
    std::fs::create_dir_all(&there).unwrap();
    let link = disks.folder.join("link.vhdx");
    if let Err(error) = std::os::windows::fs::symlink_file(there.join("child.vhdx"), &link) {
        eprintln!("this user can't make links: {error}");
        return;
    }
    // Beside the link this is the right disk, and beside the file it's the other.
    std::fs::copy(&disks.own, there.join("own.vhdx")).unwrap();
    disks.say(&disks.with(ABSOLUTE, None));
    std::fs::rename(&disks.child, there.join("child.vhdx")).unwrap();
    let reads_from = || VirtualDisk::open(&link, Kind::Vhdx).unwrap().parent().unwrap();
    assert!(is(&reads_from(), &there.join("own.vhdx")));
    name_parent(&link, &disks.own).unwrap();
    assert!(is(&reads_from(), &disks.own));

    let own = disks.folder.join("own-link.vhdx");
    std::os::windows::fs::symlink_file(&disks.own, &own).unwrap();
    names_no_parent(&own).unwrap();
    names_no_parent(&link).unwrap_err();
}

#[test]
fn a_disk_that_is_on_its_own_names_nothing_and_one_that_is_not_says_so() {
    let disks = Disks::new();
    names_no_parent(&disks.own).unwrap();
    let refused = names_no_parent(&disks.child).unwrap_err().to_string();
    assert!(refused.contains("child.vhdx") && refused.contains("made on another disk"), "{refused}");
    let refused = name_parent(&disks.own, &disks.folder.join("else").join("copy.vhdx")).unwrap_err();
    assert!(refused.to_string().contains("made on no other disk"), "{refused}");
    disks.say(&disks.with(LINKAGE, None));
    name_parent(&disks.child, &disks.own).unwrap_err();
    std::fs::write(&disks.child, "no disk at all").unwrap();
    names_no_parent(&disks.child).unwrap_err();
    name_parent(&disks.child, &disks.own).unwrap_err();
    names_no_parent(&disks.folder).unwrap_err();
}

/// Has the disk name a log with one entry, which makes the page at `to` into `page`.
fn leave_a_log(path: &Path, to: u64, page: &[u8]) {
    let len = path.metadata().unwrap().len();
    leave_a_log_for(path, to, page, len);
}

const ZEROS: u64 = 2 << 30;

/// The same, with a file that is to be `last` bytes long. An empty `page` stands for `ZEROS` bytes of zeros.
fn leave_a_log_for(path: &Path, to: u64, page: &[u8], last: u64) {
    let file = open(path, true).unwrap();
    let guid = [7; 16];
    let mut place = 0;
    for at in HEADERS {
        let mut header = read(&file, at, PAGE).unwrap();
        place = le64(&header, 72);
        header[48..64].copy_from_slice(&guid);
        let sum = checksum(&header);
        header[4..8].copy_from_slice(&sum.to_le_bytes());
        write(&file, at, &header).unwrap();
    }
    let (at, number, len) = (8 * PAGE as u32, 5u64, file.metadata().unwrap().len());
    let mut entry = vec![0; 2 * PAGE];
    entry[..4].copy_from_slice(b"loge");
    entry[8..16].copy_from_slice(&[2 * PAGE as u32, at].map(u32::to_le_bytes).concat());
    entry[16..32].copy_from_slice(&[number, 1].map(u64::to_le_bytes).concat());
    entry[32..48].copy_from_slice(&guid);
    entry[48..64].copy_from_slice(&[len, last].map(u64::to_le_bytes).concat());
    entry[64..68].copy_from_slice(b"desc");
    entry[80..96].copy_from_slice(&[to, number].map(u64::to_le_bytes).concat());
    if page.is_empty() {
        entry.truncate(PAGE);
        entry[8..12].copy_from_slice(&(PAGE as u32).to_le_bytes());
        entry[64..68].copy_from_slice(b"zero");
        entry[72..80].copy_from_slice(&ZEROS.to_le_bytes());
    } else {
        entry[68..72].copy_from_slice(&page[PAGE - 4..]);
        entry[72..80].copy_from_slice(&page[..8]);
        entry[PAGE..].copy_from_slice(page);
        entry[PAGE..PAGE + 8].copy_from_slice(b"data\0\0\0\0");
        entry[2 * PAGE - 4..].copy_from_slice(&(number as u32).to_le_bytes());
    }
    let sum = checksum(&entry);
    entry[4..8].copy_from_slice(&sum.to_le_bytes());
    write(&file, place + u64::from(at), &entry).unwrap();
}

/// Windows does what the log says as it opens the disk.
#[test]
fn a_log_that_names_another_disk_is_done_and_put_right_before_windows_sees_it() {
    let disks = Disks::new();
    let copy = disks.folder.join("else").join("copy.vhdx");
    let region = words(&disks.child).region;
    let page = || read(&open(&disks.child, false).unwrap(), region.start, PAGE).unwrap();
    let before = page();
    disks.say(&[
        words(&disks.child).locator.unwrap().1[0].clone(),
        (ABSOLUTE.into(), copy.to_str().unwrap().into()),
    ]);
    let names_copy = page();
    let leave = || {
        write(&open(&disks.child, true).unwrap(), region.start, &before).unwrap();
        leave_a_log(&disks.child, region.start, &names_copy);
        assert!(words(&disks.child).lead_only_to(&disks.child, &disks.own), "only the log is wrong");
    };
    // This is how Windows reads it.
    leave();
    assert!(is(&disks.reads_from(), &copy));

    leave();
    name_parent(&disks.child, &disks.own).unwrap();
    assert!(Log::of(&open(&disks.child, false).unwrap(), u64::MAX).unwrap().is_none());
    assert!(is(&disks.reads_from(), &disks.own));
    leave();
    names_no_parent(&disks.child).unwrap_err();
    leave();
    let before = std::fs::read(&disks.child).unwrap();
    assert!(names(&disks.child, &copy).unwrap() && !names(&disks.child, &disks.own).unwrap());
    assert!(before == std::fs::read(&disks.child).unwrap(), "asking doesn't do the log");
}

#[test]
fn a_log_is_only_done_if_it_is_whole_and_changes_what_the_disk_says_of_itself() {
    let disks = Disks::new();
    let region = words(&disks.child).region;
    let page = read(&open(&disks.child, false).unwrap(), region.start, PAGE).unwrap();
    let bytes = || std::fs::read(&disks.child).unwrap();
    let left_alone = |to: u64| {
        leave_a_log(&disks.child, to, &page);
        let before = bytes();
        let done = name_parent(&disks.child, &disks.own);
        assert!(before == bytes(), "{to:#x}: it was written to");
        done.map_err(|error| error.to_string())
    };
    // Windows does this one itself.
    left_alone(region.end + 16 * MIB).unwrap();
    // No log changes the headers, or a part of a page.
    for to in [0, HEADERS[0], REGION_LISTS[1] + 1] {
        let refused = left_alone(to).unwrap_err();
        assert!(refused.contains("its log changes what"), "{to:#x}: {refused}");
        assert!(refused.contains("Go back to an earlier snapshot"), "{refused}");
    }
    // One that would break the disk isn't done either.
    leave_a_log(&disks.child, region.start, &[0; PAGE]);
    let before = bytes();
    let refused = name_parent(&disks.child, &disks.own).unwrap_err().to_string();
    assert!(refused.contains("the list of its metadata is broken") && before == bytes(), "{refused}");
    // Nor one that wasn't written whole.
    leave_a_log(&disks.child, region.start, &page);
    let file = open(&disks.child, true).unwrap();
    let place = le64(&read(&file, HEADERS[0], PAGE).unwrap(), 72) + 9 * PAGE as u64;
    write(&file, place + 100, &[0xee]).unwrap();
    drop(file);
    let refused = name_parent(&disks.child, &disks.own).unwrap_err().to_string();
    assert!(refused.contains("no change in its log is whole"), "{refused}");
}

/// None of those that are refused may be opened by Windows here.
#[test]
fn a_log_that_reaches_too_far_is_refused_before_windows_sees_it() {
    let disks = Disks::new();
    let region = words(&disks.child).region;
    let page = read(&open(&disks.child, false).unwrap(), region.start, PAGE).unwrap();
    let whole = std::fs::read(&disks.child).unwrap();
    let len = whole.len() as u64;
    const GIB: u64 = 1 << 30;
    // The one with a change of the words is done here, and the other left to Windows.
    let (words, data) = (region.start, len);
    for (to, last, page) in [
        (words, len + GIB + 1, &page[..]),
        (data, len + GIB + 1, &page),
        (words, u64::MAX, &page),
        (len + GIB, len, &page),
        (64 << 40, len, &page),
        (u64::MAX - 1, len, &page),
        (data, len, &[]),
        (words, len, &[]),
    ] {
        std::fs::write(&disks.child, &whole).unwrap();
        leave_a_log_for(&disks.child, to, page, last);
        let before = std::fs::read(&disks.child).unwrap();
        let what = format!("{to:#x}, {last:#x}, {}", page.len());
        let asked = [
            name_parent(&disks.child, &disks.own),
            names_no_parent(&disks.child),
            know_again(&disks.child, &disks.own),
            names(&disks.child, &disks.own).map(drop),
            knows(&disks.child, &disks.own).map(drop),
        ];
        for refused in asked {
            let refused = refused.expect_err(&what).to_string();
            assert!(refused.contains("its log wants it far longer than it is"), "{what}: {refused}");
        }
        assert!(before == std::fs::read(&disks.child).unwrap(), "{what}: it was written to");
    }
    // What a power cut can take is still given back.
    let lost = 16 * MIB;
    std::fs::write(&disks.child, &whole).unwrap();
    leave_a_log_for(&disks.child, words, &page, len + lost);
    name_parent(&disks.child, &disks.own).unwrap();
    assert_eq!(disks.child.metadata().unwrap().len(), len + lost);
    assert!(is(&disks.reads_from(), &disks.own));
}

/// Whatever is in it, the answer is yes or no.
#[test]
fn a_damaged_disk_is_answered_with_yes_or_no() {
    let disks = Disks::new();
    let region = words(&disks.child).region;
    let page = read(&open(&disks.child, false).unwrap(), region.start, PAGE).unwrap();
    leave_a_log(&disks.child, region.start, &page);
    let file = open(&disks.child, true).unwrap();
    let whole = read(&file, 0, region.end as usize).unwrap();
    let list = region.start as usize;
    let locator = list + le32(&whole, words_entry(&whole, list) + 16) as usize;
    let mut random = 0x9e37_79b9_7f4a_7c15u64;
    let mut next = |below: usize| {
        random ^= random << 13;
        random ^= random >> 7;
        random ^= random << 17;
        (random % below as u64) as usize
    };
    let header = HEADERS[0] as usize;
    let log = le64(&whole, header + 72) as usize + 8 * PAGE;
    for _ in 0..400 {
        let (part, len) =
            [(header, 80), (REGION_LISTS[0] as usize, 80), (list, 320), (locator, 100), (log, 128)][next(5)];
        let mut page = whole[part..part + LIST.min(whole.len() - part)].to_vec();
        for _ in 0..=next(3) {
            page[next(len)] = [0, 1, 0x7f, 0xff, next(256) as u8][next(5)];
        }
        let summed =
            if part == header { Some(PAGE) } else { (part == REGION_LISTS[0] as usize).then_some(LIST) };
        if let Some(len) = summed {
            let sum = checksum(&page[..len]);
            page[4..8].copy_from_slice(&sum.to_le_bytes());
        }
        assert_eq!(file.seek_write(&page, part as u64).unwrap(), page.len());
        let view = View::of(&file).unwrap();
        if let Ok(Some(log)) = log_with_words(&file)
            && let Ok(left) = log.left(view.len)
        {
            let _ = Words::read(&View { len: left.len, left: Some(&left), file: &file });
        }
        let _ = Words::read(&view).map(|words| words.lead_only_to(&disks.child, &disks.own));
        assert_eq!(file.seek_write(&whole[part..part + page.len()], part as u64).unwrap(), page.len());
    }
    Words::read(&View::of(&file).unwrap()).unwrap();
}

/// Where the locator's entry is in the file.
fn words_entry(whole: &[u8], list: usize) -> usize {
    (1..).map(|index| list + 32 * index).find(|&at| is_guid(whole, at, &PARENT_LOCATOR)).unwrap()
}
