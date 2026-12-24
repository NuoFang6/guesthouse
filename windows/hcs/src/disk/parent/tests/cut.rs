//! What a power cut leaves of a machine's disks, from copies of their files made while Windows works on them.
//! Whatever Windows opens then as it is has to open after this has looked at it, too.

use super::*;
use std::sync::atomic::AtomicBool;

/// The table of a disk's blocks.
const TABLE: [u8; 16] = 0x2dc27766_f623_4200_9d64_115e9bfd4a08_u128.to_be_bytes();
const BLOCK: u64 = 2 * MIB;

/// A file's length, and what is in its first part.
type Head = (u64, Vec<u8>);

fn head(file: &File, most: u64) -> Option<Head> {
    let len = file.metadata().ok()?.len();
    Some((len, read(file, 0, len.min(most) as usize).ok()?))
}

/// The heads of the files, each time that one of them has changed while `work` is done.
fn pictures(files: &[&Path], most: u64, work: impl FnOnce()) -> Vec<Vec<Head>> {
    let done = AtomicBool::new(false);
    let mut pictures: Vec<Vec<Head>> = Vec::new();
    let raw = |path: &&Path| OpenOptions::new().read(true).share_mode(7).open(path).ok();
    std::thread::scope(|scope| {
        scope.spawn(|| {
            let mut open: Vec<Option<File>> = files.iter().map(raw).collect();
            while !done.load(Ordering::SeqCst) {
                for (open, path) in open.iter_mut().zip(files) {
                    if open.is_none() {
                        *open = raw(path);
                    }
                }
                let picture: Option<Vec<Head>> =
                    open.iter().map(|file| file.as_ref().and_then(|file| head(file, most))).collect();
                if let Some(picture) = picture
                    && pictures.last() != Some(&picture)
                {
                    pictures.push(picture);
                }
            }
        });
        work();
        done.store(true, Ordering::SeqCst);
    });
    pictures
}

/// Works on new disks until a picture is of what `look` wants. On a busy PC all of them can be of before and after.
fn until_seen<T>(look: impl FnMut() -> Option<T>) -> T {
    std::iter::repeat_with(look).take(40).flatten().next().expect("no picture is of the middle")
}

/// Puts the heads back into files that are otherwise as the work left them.
fn lay(files: &[&Path], picture: &[Head]) {
    for (path, (len, bytes)) in files.iter().zip(picture) {
        let file = OpenOptions::new().write(true).create(true).truncate(false).open(path).unwrap();
        file.set_len(*len).unwrap();
        assert_eq!(file.seek_write(bytes, 0).unwrap(), bytes.len());
    }
}

/// Writes whole blocks to the disk's start, as a guest would, and gives the disk another identity for it.
fn fill(path: &Path, count: u64, with: u8) {
    let file = open(path, true).unwrap();
    let list = read(&file, REGION_LISTS[0], LIST).unwrap();
    let table = list[16..].as_chunks::<32>().0.iter().find(|entry| is_guid(*entry, 0, &TABLE)).unwrap();
    let (table, end) = (le64(table, 16), file.metadata().unwrap().len().next_multiple_of(MIB));
    let block = vec![with; BLOCK as usize];
    for index in 0..count {
        let at = end + index * BLOCK;
        assert_eq!(file.seek_write(&block, at).unwrap(), block.len());
        file.seek_write(&(at | 6).to_le_bytes(), table + 8 * index).unwrap();
    }
    for at in HEADERS {
        let mut header = read(&file, at, PAGE).unwrap();
        header[32..48].fill(with);
        let sum = checksum(&header);
        header[4..8].copy_from_slice(&sum.to_le_bytes());
        write(&file, at, &header).unwrap();
    }
}

/// A machine's disk on its second snapshot, which is on its first.
struct Machine {
    folder: PathBuf,
    disk: PathBuf,
    two: PathBuf,
    one: PathBuf,
}

impl Machine {
    fn new(blocks: u64) -> Self {
        static MADE: AtomicU32 = AtomicU32::new(0);
        let name = format!("gh-cut-{}-{}", std::process::id(), MADE.fetch_add(1, Ordering::Relaxed));
        let folder = std::env::temp_dir().join(name);
        let snapshots = folder.join("snapshots");
        std::fs::create_dir_all(&snapshots).unwrap();
        let (disk, one, two) = (folder.join("m.vhdx"), snapshots.join("1.vhdx"), snapshots.join("2.vhdx"));
        create_vhdx(&disk, 4 << 30).unwrap();
        std::fs::rename(&disk, &one).unwrap();
        create_differencing_vhdx(&disk, &one).unwrap();
        fill(&disk, 3, 0x22);
        std::fs::rename(&disk, &two).unwrap();
        create_differencing_vhdx(&disk, &two).unwrap();
        fill(&disk, blocks, 0x33);
        Machine { folder, disk, two, one }
    }

    /// What comes before each time that Windows opens the machine's disk.
    fn hold(&self) -> io::Result<()> {
        names_no_parent(&self.one)?;
        name_parent(&self.disk, &self.two)?;
        name_parent(&self.two, &self.one)
    }

    /// Both files as they are cut off in a merge of the machine's disk into the second snapshot's.
    fn merged(&self) -> Vec<Vec<Head>> {
        let opened = VirtualDisk::open(&self.disk, Kind::Vhdx).unwrap();
        pictures(&self.files(), 4 * MIB, || opened.merge_into_parent().unwrap())
    }

    fn files(&self) -> [&Path; 2] {
        [&self.disk, &self.two]
    }
}

impl Drop for Machine {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.folder);
    }
}

fn opens(path: &Path) -> bool {
    VirtualDisk::open(path, Kind::Vhdx).is_ok()
}

fn has_words_in_its_log(path: &Path) -> bool {
    log_with_words(&open(path, false).unwrap()).is_ok_and(|log| log.is_some())
}

/// All that says where the disk's data is and what the disk is, without the headers and the log, which
/// differ each time that a disk is opened.
fn tables(path: &Path) -> (u64, Vec<u8>) {
    let file = open(path, false).unwrap();
    let mut head = read(&file, 0, 4 * MIB as usize).unwrap();
    let header = read(&file, HEADERS[0], PAGE).unwrap();
    let (log, len) = (le64(&header, 72) as usize, le32(&header, 68) as usize);
    head[..REGION_LISTS[0] as usize].fill(0);
    head[log..log + len].fill(0);
    (file.metadata().unwrap().len(), head)
}

/// Windows has the new words about the parent in the log for as long as it merges.
#[test]
fn a_machine_whose_merge_was_cut_off_opens_as_it_would_without_this() {
    until_seen(|| (looks_at_a_merge() > 0).then_some(()));
}

/// Says how many pictures had new words about the parent in the log.
fn looks_at_a_merge() -> u32 {
    let machine = Machine::new(40);
    let files = machine.files();
    let mut with_words = 0;
    for (index, picture) in machine.merged().iter().enumerate() {
        lay(&files, picture);
        let words = has_words_in_its_log(&machine.disk);
        // Windows gives the snapshot a new identity a moment before it tells the machine's disk.
        if !opens(&machine.disk) {
            continue;
        }
        let without = files.map(tables);
        with_words += u32::from(words);

        lay(&files, picture);
        machine.hold().unwrap_or_else(|error| panic!("picture {index}: {error}"));
        assert!(!has_words_in_its_log(&machine.disk), "picture {index}");
        assert!(opens(&machine.disk), "picture {index}");
        assert!(files.map(tables) == without, "picture {index}: Windows makes something else of it");
        let opened = VirtualDisk::open(&machine.disk, Kind::Vhdx).unwrap();
        assert!(is(&opened.parent().unwrap(), &machine.two), "picture {index}");
        opened.merge_into_parent().unwrap_or_else(|error| panic!("picture {index}, merged again: {error}"));
    }
    with_words
}

/// The moment of a merge at which the new words are in the log and not in their place yet.
fn merged_with_words_only_in_the_log() -> Option<(Machine, Vec<Head>)> {
    let machine = Machine::new(40);
    let files = machine.files();
    let region = words(&machine.disk).region.start;
    let page = region as usize..region as usize + 2 * LIST;
    let old = read(&open(&machine.disk, false).unwrap(), region, page.len()).unwrap();
    let picture = machine.merged().into_iter().find_map(|mut picture| {
        lay(&files, &picture);
        let file = open(&machine.disk, false).unwrap();
        let left = Log::of(&file, picture[0].0).unwrap()?.left(picture[0].0).unwrap();
        let mut then = old.clone();
        left.change(region, &mut then);
        drop(file);
        if then == old || then != picture[0].1[page.clone()] || !opens(&machine.disk) {
            return None;
        }
        picture[0].1[page.clone()].copy_from_slice(&old);
        Some(picture)
    })?;
    Some((machine, picture))
}

#[test]
fn a_power_cut_while_the_log_is_done_here_loses_nothing() {
    let (machine, picture) = until_seen(merged_with_words_only_in_the_log);
    let files = machine.files();
    lay(&files, &picture);
    machine.hold().unwrap();
    let whole = tables(&machine.disk);
    let (_, done) = head(&open(&machine.disk, false).unwrap(), 4 * MIB).unwrap();
    let before = &picture[0].1;
    let pages = (0..done.len()).step_by(PAGE);
    let changed = pages.filter(|&at| done[at..at + PAGE] != before[at..at + PAGE]);
    let (mut headers, mut writes): (Vec<usize>, Vec<usize>) =
        changed.partition(|&at| (at as u64) < REGION_LISTS[0]);
    assert!(headers.len() == 2 && !writes.is_empty(), "{headers:x?}, {writes:x?}");
    // In the order in which they are written, which the headers' own numbers tell.
    headers.sort_by_key(|&at| le64(&done, at + 8));
    let first_header = writes.len();
    writes.extend(headers);

    for whole_ones in 0..writes.len() {
        for of_the_next in [0, if whole_ones < first_header { PAGE / 2 } else { 20 }] {
            let mut cut = before.clone();
            for (index, &at) in writes.iter().enumerate().take(whole_ones + 1) {
                let len = if index < whole_ones { PAGE } else { of_the_next };
                cut[at..at + len].copy_from_slice(&done[at..at + len]);
            }
            lay(&files, &[(picture[0].0, cut), picture[1].clone()]);
            let what = format!("{whole_ones} of {} pages, and {of_the_next} bytes", writes.len());
            machine.hold().unwrap_or_else(|error| panic!("{what}: {error}"));
            assert!(opens(&machine.disk), "{what}");
            assert!(tables(&machine.disk) == whole, "{what}");
        }
    }
}

#[test]
fn a_disk_that_was_cut_off_as_it_grew_has_the_size_that_windows_sees() {
    until_seen(|| (looks_at_growing_disks() > 0).then_some(()));
}

fn looks_at_growing_disks() -> u32 {
    let folder = std::env::temp_dir().join(format!("gh-cut-grow-{}", std::process::id()));
    std::fs::create_dir_all(&folder).unwrap();
    let disk = folder.join("m.vhdx");
    let mut with_words = 0;
    // The table of the last has to go to another place in the file.
    for (from, to) in [(1u64 << 30, 3u64 << 30), (64 << 30, 200 << 30), (64 << 30, 6 << 40)] {
        let _ = std::fs::remove_file(&disk);
        create_vhdx(&disk, from).unwrap();
        let opened = VirtualDisk::open(&disk, Kind::Vhdx).unwrap();
        let pictures = pictures(&[&disk], 16 * MIB, || opened.grow(to).unwrap());
        drop(opened);
        let size = || VirtualDisk::open(&disk, Kind::Vhdx).and_then(|disk| disk.size());
        for (index, picture) in pictures.iter().enumerate() {
            lay(&[&disk], picture);
            with_words += u32::from(has_words_in_its_log(&disk));
            let Ok(without) = size() else { continue };
            lay(&[&disk], picture);
            names_no_parent(&disk).unwrap_or_else(|error| panic!("{to:#x}, picture {index}: {error}"));
            assert_eq!(size().unwrap(), without, "{to:#x}, picture {index}");
        }
    }
    std::fs::remove_dir_all(&folder).unwrap();
    with_words
}

#[test]
fn a_new_disk_on_a_snapshot_that_was_cut_off_opens_if_windows_opens_it() {
    let machine = Machine::new(3);
    let snapshot = machine.folder.join("snapshots").join("3.vhdx");
    std::fs::rename(&machine.disk, &snapshot).unwrap();
    let files = [machine.disk.as_path(), snapshot.as_path()];
    let pictures = pictures(&files, 8 * MIB, || create_differencing_vhdx(&machine.disk, &snapshot).unwrap());
    let hold = || name_parent(&machine.disk, &snapshot).and_then(|()| name_parent(&snapshot, &machine.two));
    for (index, picture) in pictures.iter().enumerate() {
        lay(&files, picture);
        let without = opens(&machine.disk);
        lay(&files, picture);
        // It's found to be damaged here, or by Windows, which is asked only once it names nothing else.
        let is_unreadable = is_unreadable(&machine.disk);
        let held = hold();
        let is_damaged = VirtualDisk::open_alone(&machine.disk).is_err_and(|error| error.is_damaged());
        assert_eq!(is_unreadable || is_damaged, !without, "picture {index}");
        assert!(is_unreadable != held.is_ok(), "picture {index}: {held:?}");
        assert_eq!(opens(&machine.disk), without, "picture {index}");
    }
}
