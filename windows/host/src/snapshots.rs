//! A stopped machine's snapshots, as a chain of disks. Taking one moves the machine's disk aside, to
//! stay as it is from then on, and gives the machine a new disk made on it, which holds only what's
//! written after. Going back to one gives the machine a new disk made on that one instead. The
//! firmware's state, with the TPM's, and the record beside the disk go into each snapshot as copies,
//! and come back with it, whichever VMM the state is of. What a snapshot hasn't got stays as the machine
//! has it: a machine that has run never becomes one that has no state (`firmware_state`).
//!
//! A snapshot that's deleted while a disk is still made on it is only hidden, and its file goes once
//! nothing is. When the machine's own disk is all that's made on it, the machine's disk is merged
//! into it, and it takes the machine's disk's place.
//!
//! The machine always has a disk. A new one is made under another name and renamed over the old, as
//! a rename replaces in one step. Taking a snapshot can't do that, as the disk has to move before
//! one can be made on it, so what it's doing is written in the index first, and `repair` finishes or
//! undoes it after a crash. The index is written last, through a file of its own renamed over it.
//!
//! After a crash as the machine went back, the index still names the snapshot from before, and older versions
//! went on with that. A merge by such an index would write into a snapshot that is kept, and a file that another
//! disk needs would be deleted. So the disks themselves are asked what they're made on, by `repair` and again
//! before a file is merged into or deleted.
//!
//! A merge gives both disks a new identity, the parent first, twice on its way. If the power fails in the
//! few milliseconds between, the machine's disk names a parent that isn't there any more and doesn't open.
//! All that the machine wrote is still in the two files, in the second case only in the deleted snapshot's. So
//! `repair` tells the disk its parent again, and nothing takes either file away while they can't be read.
//!
//! The disk work is behind [`Disks`], so all of this is tested without Windows.

#![allow(clippy::disallowed_methods)] // the host's own files, not a guest's disk

use crate::copied::Own;
use crate::firmware_state::{of_hyper_v, variables};
use crate::identity::same_path;
use crate::native_vmm::tpm_state;
use crate::record::Record;
use guesthouse_snapshot_core::windows_host::{
    Entry, INDEX, Index, NEW_INDEX, chain_in, folder, index_text, links_in, read_index, shown, snapshot_disk,
};
pub use guesthouse_snapshot_core::windows_host::{
    LONGEST_LABEL, MOST, Snapshot, checked_label, count_refusal,
};
use std::fs::{self, File};
use std::io::{ErrorKind, Read, Write};
use std::path::{Path, PathBuf};

/// What's asked of virtual disks.
pub trait Disks {
    /// Makes `child`, which must not be there yet, holding only what's written after and reading the
    /// rest from `parent`.
    fn differencing(&self, child: &Path, parent: &Path) -> Result<(), String>;
    /// Writes what `child` holds into its parent.
    fn merge_into_parent(&self, child: &Path) -> Result<(), String>;
    /// Whether `child`, a differencing disk, was made on `parent` as that is now. This and `names` open no disk
    /// that `child` names, and it's an error if it can't be read.
    fn knows(&self, child: &Path, parent: &Path) -> Result<bool, String>;
    /// Whether `child` says that the disk it's made on is at `parent`, whatever is there now.
    fn names(&self, child: &Path, parent: &Path) -> Result<bool, String>;
    /// Has `child`, which names `parent`, know it by the identity it has now.
    fn know_again(&self, child: &Path, parent: &Path) -> Result<(), String>;
    /// Whether `child`, a differencing disk, opens with those it's made on. It doesn't if its parent has
    /// another identity than the one it names. It's an error if anything else keeps it from opening. The disks that
    /// they name are opened, so `hold_to` comes first.
    fn knows_its_parent(&self, child: &Path) -> Result<bool, String>;
    /// Whether `disk` could be read, and doesn't say as a whole disk does what it's made on. Not so if it's in use.
    /// No disk that it names is opened.
    fn is_unreadable(&self, disk: &Path) -> bool;
    /// Whether Windows finds that `disk` isn't a whole virtual disk. Not so if it's in use, or for what's wrong with
    /// those it's made on. The disks that they name are opened, so `hold_to` comes first.
    fn is_damaged(&self, disk: &Path) -> bool;
    /// Makes `child`, a differencing disk, read the rest from `parent` in place of the disk it was
    /// made on. A disk stores where its parent is as a path, so one that's been copied still reads from
    /// the original until it's told. No disk is opened that `child` named before. One that was made on another
    /// than `parent`, or before that changed, isn't told and is an error.
    fn set_parent(&self, child: &Path, parent: &Path) -> Result<(), String>;
    /// Refuses `disk` if it says of itself that it's made on another, and opens none to find out.
    fn names_no_parent(&self, disk: &Path) -> Result<(), String>;
    /// Where `child`, a differencing disk, reads its parent from, as it finds it now. It's an error
    /// if it can't. The disks that they name are opened, so `hold_to` comes first.
    fn parent_of(&self, child: &Path) -> Result<PathBuf, String>;
    /// Copies the file with a TPM's state to `to`, which must not be there yet, and which no other account
    /// may read either, whatever its folder allows. The copy is on the disk then and not only in Windows' cache.
    fn copy_secret(&self, from: &Path, to: &Path) -> Result<(), String>;
}

/// What is kept beside a disk of a machine, and goes into a snapshot with it. The TPM's state is `true`.
fn beside(disk: &Path) -> [(PathBuf, bool); 4] {
    [
        (of_hyper_v(disk), false),
        (tpm_state(disk), true),
        (variables(disk), false),
        (Record::path(disk), false),
    ]
}

fn load(disk: &Path) -> Result<Index, String> {
    let path = folder(disk).join(INDEX);
    match fs::read_to_string(&path) {
        Ok(text) => read_index(&text).map_err(|error| format!("{}: {error}", path.display())),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(Index::default()),
        Err(error) => Err(format!("{}: {error}", path.display())),
    }
}

fn save(disk: &Path, index: &Index) -> Result<(), String> {
    let folder = folder(disk);
    fs::create_dir_all(&folder).map_err(|error| format!("{}: {error}", folder.display()))?;
    let path = folder.join(INDEX);
    let new = folder.join(NEW_INDEX);
    // On the disk and not only in Windows' cache, its name too, before what it says is begun. After a power cut
    // `repair` goes by it.
    File::create(&new)
        .and_then(|mut file| file.write_all(index_text(index).as_bytes()).and_then(|()| file.sync_all()))
        .map_err(|error| format!("{}: {error}", new.display()))?;
    changed();
    fs::rename(&new, &path)
        .and_then(|()| File::options().write(true).open(&path)?.sync_all())
        .map_err(|error| format!("{}: {error}", path.display()))?;
    changed();
    Ok(())
}

/// Called after each change of a file, which is where the tests cut the power.
pub(crate) fn changed() {
    #[cfg(test)]
    tests::whole_life::may_be_cut_off();
}

fn remove(file: impl AsRef<Path>) -> std::io::Result<()> {
    fs::remove_file(file)?;
    changed();
    Ok(())
}

/// Puts a finished file on the disk and not only in Windows' cache, before it takes another's place. Its name could
/// be there after a power cut and what's in it not.
fn flush(path: &Path) -> Result<(), String> {
    File::options()
        .write(true)
        .open(path)
        .and_then(|file| file.sync_all())
        .map_err(|error| format!("{}: {error}", path.display()))
}

/// Copies what is beside the disk `from` to beside the disk `to`. What isn't there goes there too, so a copy
/// never outlives its file.
fn copy_beside(from: &Path, to: &Path, disks: &dyn Disks) -> Result<(), String> {
    for ((from, secret), (to, _)) in beside(from).into_iter().zip(beside(to)) {
        remove_if_there(&to)?;
        let said = |error| format!("Copying {} to {}: {error}", from.display(), to.display());
        if !from.try_exists().map_err(|error| said(error.to_string()))? {
            continue;
        }
        if secret {
            disks.copy_secret(&from, &to).map_err(said)?;
            changed();
        } else {
            fs::copy(&from, &to).map_err(|error| said(error.to_string()))?;
            changed();
            flush(&to)?;
        }
    }
    Ok(())
}

fn remove_if_there(file: &Path) -> Result<(), String> {
    remove(file).or_else(|error| {
        if error.kind() == ErrorKind::NotFound { Ok(()) } else { Err(format!("{}: {error}", file.display())) }
    })
}

fn rename(from: &Path, to: &Path) -> Result<(), String> {
    fs::rename(from, to)
        .map_err(|error| format!("Moving {} to {}: {error}", from.display(), to.display()))?;
    changed();
    Ok(())
}

/// The machine's snapshots, oldest first, without those deleted.
pub fn list(disk: &Path) -> Result<Vec<Snapshot>, String> {
    Ok(shown(&load(disk)?))
}

/// The disks the machine's disk is made on, nearest first, which a machine must be able to open as
/// it does its own.
pub fn chain(disk: &Path) -> Result<Vec<PathBuf>, String> {
    chain_in(&load(disk)?, disk)
}

/// The disks of the machine's snapshots that its own disk isn't made on, which it has no business with
/// until it goes back to one of them.
pub fn set_aside(disk: &Path) -> Result<Vec<PathBuf>, String> {
    let index = load(disk)?;
    let chain = chain_in(&index, disk)?;
    let all = index.snapshots.iter().map(|entry| snapshot_disk(disk, entry.id));
    Ok(all.filter(|file| !chain.contains(file)).collect())
}

/// Has each of `disks_on_disks`, a disk and then those it's made on, nearest first, name the next as its parent, and
/// refuses the last if it names any.
///
/// The machine's list of snapshots is what counts, and not what a disk says. So this comes before every time that
/// Windows opens a disk of the machine's, or makes one on it.
fn hold_to(disks_on_disks: &[PathBuf], disks: &dyn Disks) -> Result<(), String> {
    disks_on_disks.last().map_or(Ok(()), |last| disks.names_no_parent(last))?;
    disks_on_disks.windows(2).try_for_each(|pair| disks.set_parent(&pair[0], &pair[1]))
}

/// Has the machine's disk and those it's made on name each other as the index does, and nothing else.
pub fn hold_to_index(disk: &Path, disks: &dyn Disks) -> Result<(), String> {
    hold_to(&with_chain(&load(disk)?, disk)?, disks)
}

fn with_chain(index: &Index, disk: &Path) -> Result<Vec<PathBuf>, String> {
    Ok([vec![disk.to_owned()], chain_in(index, disk)?].concat())
}

/// A snapshot's disk and those it's made on.
fn chain_from(id: u64, index: &Index, disk: &Path) -> Result<Vec<PathBuf>, String> {
    chain_in(&Index { current: Some(id), ..index.clone() }, disk)
}

/// Every disk of the machine that's made on another, each with the one it's made on: the machine's
/// own disk, and each snapshot's that has a parent. Deleted snapshots count, as their disks are
/// there while another is made on them, and those of another line of snapshots do too, which the
/// machine's chain doesn't pass through.
pub fn links(disk: &Path) -> Result<Vec<(PathBuf, PathBuf)>, String> {
    Ok(links_in(&load(disk)?, disk))
}

/// Puts right what a machine's folder holds that says where the folder is, after the whole folder
/// has been copied from `old` to `new`, which are the machine's disks. The machine's id is its id there
/// too, the installer a record names is the copy in the folder, and each differencing disk is told its
/// parent's new place, then asked where it reads its parent from, as one still reading the old copy would
/// read as the new until the old one is deleted. Told by a wrong index, one would read as another disk, so the
/// old ones are asked first. Nothing else may be using either.
pub fn relocate(old: &Path, new: &Path, disks: &dyn Disks) -> Result<(), String> {
    // Those of its snapshots have the machine's id too.
    put_right(old, new, disks, &|record| record.has_moved(old, new))
}

/// The same for a copy that is a machine of its own beside the one at `old`, which goes on as it is. Each of its
/// records, its snapshots' too, says what is the copy's `own`.
pub fn make_own(old: &Path, new: &Path, own: &Own, disks: &dyn Disks) -> Result<(), String> {
    put_right(old, new, disks, &|record| {
        own.give(record, new);
        true
    })
}

/// `change` is done to each record, and says whether that changed it.
fn put_right(
    old: &Path,
    new: &Path,
    disks: &dyn Disks,
    change: &dyn Fn(&mut Record) -> bool,
) -> Result<(), String> {
    for (child, parent) in links(old)? {
        if !disks.knows(&child, &parent)? {
            return Err(format!(
                "{} is made on another disk than {}, which the list of the machine's snapshots says.",
                child.display(),
                parent.display()
            ));
        }
    }
    let old_folder = old.parent().unwrap_or(Path::new("."));
    let new_folder = new.parent().unwrap_or(Path::new("."));
    let index = load(new)?;
    let mut disk_files = vec![new.to_owned()];
    disk_files.extend(index.snapshots.iter().map(|entry| snapshot_disk(new, entry.id)));
    for file in disk_files.iter().filter(|file| Record::path(file).exists()) {
        let mut record = Record::load(file)?;
        let mut changed = change(&mut record);
        if let Some(installer) = &record.installer
            && let Ok(inside) = installer.strip_prefix(old_folder)
        {
            record.installer = Some(new_folder.join(inside));
            changed = true;
        }
        if changed {
            record.save(file)?;
        }
    }
    let links = links(new)?;
    // Windows opens those too as it's asked below.
    for file in disk_files.iter().filter(|file| file.exists()) {
        if !links.iter().any(|(child, _)| child == file) {
            disks.names_no_parent(file)?;
        }
    }
    for (child, parent) in &links {
        disks.set_parent(child, parent)?;
    }
    for (child, parent) in &links {
        let reads = disks.parent_of(child)?;
        if !same_path(&reads, parent) {
            return Err(format!(
                "{} reads from {}, not {} where it was copied.",
                child.display(),
                reads.display(),
                parent.display()
            ));
        }
    }
    Ok(())
}

/// Whether the machine's disk is made on another, deleted snapshots' included. Such a disk can't grow.
pub fn made_on_another(disk: &Path) -> Result<bool, String> {
    Ok(load(disk)?.current.is_some())
}

/// The deleted snapshot's disk that the machine's own is being merged into. `collect` merges the two as soon as
/// the machine's is all that's made on it, so only a merge that didn't end leaves them.
fn merging_into(index: &Index, disk: &Path) -> Option<PathBuf> {
    let id = index.current?;
    let hidden = index.snapshots.iter().any(|entry| entry.id == id && entry.hidden);
    let others = index.snapshots.iter().any(|entry| entry.parent == Some(id));
    (hidden && !others).then(|| snapshot_disk(disk, id))
}

/// Where a disk is made that takes the place of the machine's once it's whole.
fn new_disk(disk: &Path) -> PathBuf {
    disk.with_extension("new.vhdx")
}

fn not_read(disk: &Path, parent: &Path, error: &str) -> String {
    format!(
        "Merging {} into {} was cut off, and they can't be read now: {error}. What the machine wrote last is in \
         these two files, and both are kept. Restart this PC and try again. To go back to a snapshot \
         without it, move both files to another folder first.",
        disk.display(),
        parent.display()
    )
}

/// The name that the disk of a machine that goes back is made under, with its state and its record beside it.
/// Older versions used `new.vhdx`. What a crash of theirs left may be older than what the machine has written
/// since, so it's never put in place.
fn going_back(disk: &Path) -> PathBuf {
    disk.with_extension("back.vhdx")
}

/// The disk goes last, and stays if one of those beside it can't be deleted. They are only ever made with it there,
/// so without it they belong to a disk that has been put in place, and `repair` puts them there too.
fn forget(new: &Path) -> Result<(), String> {
    beside(new).iter().try_for_each(|(file, _)| remove_if_there(file))?;
    remove_if_there(new)
}

/// Takes away what's beside a snapshot's disk that has gone.
fn forget_beside(disk: &Path) {
    for (file, _) in beside(disk) {
        let _ = remove(file);
    }
}

/// Puts what is beside a disk that has been renamed over the machine's in place too, the record last.
fn place_beside(new: &Path, disk: &Path) -> Result<(), String> {
    for ((from, _), (to, _)) in beside(new).into_iter().zip(beside(disk)) {
        if from.exists() {
            rename(&from, &to)?;
        }
    }
    Ok(())
}

/// Whether `child` is made on the snapshot `id`, and that is as it was then. Only the path that it names tells
/// two apart between which nothing was written, as a new disk has the identity of the one it's made on until it's
/// written to. One that names none of them, as when somebody moved the folder, is on any that it knows: they
/// hold the same.
fn is_made_on(id: u64, child: &Path, disk: &Path, index: &Index, disks: &dyn Disks) -> Result<bool, String> {
    let file = snapshot_disk(disk, id);
    if !disks.names(child, &file)? {
        for other in index.snapshots.iter().filter(|entry| entry.id != id) {
            if disks.names(child, &snapshot_disk(disk, other.id))? {
                return Ok(false);
            }
        }
    }
    disks.knows(child, &file)
}

/// The snapshot that `child` is made on, as it says itself, if the index says another one. None if it can't be
/// asked, or is made on none of them.
fn another_than(
    said: Option<u64>,
    child: &Path,
    disk: &Path,
    index: &Index,
    disks: &dyn Disks,
) -> Option<u64> {
    let said = said?;
    let names = |id: u64| disks.names(child, &snapshot_disk(disk, id));
    if names(said) != Ok(false) {
        return None;
    }
    let named = index.snapshots.iter().map(|entry| entry.id).find(|id| names(*id) == Ok(true))?;
    (disks.knows(child, &snapshot_disk(disk, named)) == Ok(true)).then_some(named)
}

/// Makes sure that no other snapshot is made on `id`, whose file is to be merged into or deleted. Only later
/// ones can be. So two whose disks don't open can't keep each other from being deleted.
fn check_none_on(id: u64, disk: &Path, index: &Index, disks: &dyn Disks) -> Result<(), String> {
    let file = snapshot_disk(disk, id);
    for entry in index.snapshots.iter().filter(|entry| entry.id > id) {
        let child = snapshot_disk(disk, entry.id);
        // One that names it and doesn't know it is broken, and that isn't made worse.
        let names = disks.names(&child, &file);
        let why = match names.and_then(|names| Ok(names || is_made_on(id, &child, disk, index, disks)?)) {
            Ok(true) => "it says so itself".to_owned(),
            Err(error) if child.exists() => error,
            _ => continue,
        };
        return Err(format!(
            "The deleted snapshot's disk {} is kept for now, as {} may be made on it: {why}.",
            file.display(),
            child.display()
        ));
    }
    Ok(())
}

/// Makes sure that the machine's disk is made on the snapshot that the index says. By a wrong one, a snapshot
/// that is kept would be merged into, or deleted under the disk.
fn check_current(disk: &Path, index: &Index, disks: &dyn Disks) -> Result<(), String> {
    let Some(id) = index.current else { return Ok(()) };
    let said = snapshot_disk(disk, id);
    if is_made_on(id, disk, disk, index, disks)? {
        return Ok(());
    }
    Err(format!(
        "{} is made on another disk than {}, which the list of its snapshots says. So none is taken or deleted, as \
         that could harm one that you keep. Going back to a snapshot puts it right, without what was written since.",
        disk.display(),
        said.display()
    ))
}

/// Finishes or undoes what a crash left half done, but for a merge, which goes on when a snapshot is next
/// deleted or gone back to. Says whether the machine's disk didn't open and does now. Nothing else may be
/// using the machine's disks.
pub fn repair(disk: &Path, disks: &dyn Disks) -> Result<bool, String> {
    let mut index = load(disk)?;
    let mut changed = false;
    if let Some(entry) = index.taking.take() {
        changed = true;
        let moved = snapshot_disk(disk, entry.id);
        if !disk.exists() && moved.exists() {
            // Moved, and no whole disk made on it: it goes back.
            let _ = remove(new_disk(disk));
            rename(&moved, disk)?;
        } else if disk.exists() && moved.exists() {
            // Both made, and only the index not written: the snapshot was taken.
            index.current = Some(entry.id);
            index.snapshots.push(entry);
        }
        // Not taken, so only its copies may be left.
        if !moved.exists() {
            forget_beside(&moved);
        }
    }
    // A collapse that renamed a hidden snapshot's disk over the machine's, with the index not yet
    // written, leaves the machine's disk made on that snapshot's parent.
    while let Some(id) = index.current {
        let Some(at) = index.snapshots.iter().position(|entry| entry.id == id) else { break };
        if snapshot_disk(disk, id).exists() || !index.snapshots[at].hidden {
            break;
        }
        index.current = index.snapshots.remove(at).parent;
        forget_beside(&snapshot_disk(disk, id));
        changed = true;
    }
    // One that nothing was made on, whose files were being taken away.
    let gone = |entry: &Entry| {
        let on_it = index.snapshots.iter().any(|other| other.parent == Some(entry.id));
        entry.hidden && !on_it && index.current != Some(entry.id) && !snapshot_disk(disk, entry.id).exists()
    };
    for id in index.snapshots.iter().filter(|entry| gone(entry)).map(|entry| entry.id).collect::<Vec<_>>() {
        let file = snapshot_disk(disk, id);
        forget_beside(&file);
        index.snapshots.retain(|entry| entry.id != id);
        changed = true;
    }
    // The machine went back, and its new disk is in place. What goes with that comes after it, the index last.
    let new = going_back(disk);
    if new.exists() {
        // It was never put in place, and neither was what goes with it.
        let _ = forget(&new);
    } else {
        place_beside(&new, disk)?;
    }
    if let Some(id) = another_than(index.current, disk, disk, &index, disks) {
        index.current = Some(id);
        changed = true;
    }
    for at in 0..index.snapshots.len() {
        let entry = &index.snapshots[at];
        if let Some(id) = another_than(entry.parent, &snapshot_disk(disk, entry.id), disk, &index, disks) {
            index.snapshots[at].parent = Some(id);
            changed = true;
        }
    }
    if changed {
        save(disk, &index)?;
    }
    if made_again(&index, disk, disks)? {
        return Ok(true);
    }
    let Some(parent) = merging_into(&index, disk) else { return Ok(false) };
    // What else keeps it from opening, such as a machine from an earlier run, is for whoever opens it next.
    // So is one that names another disk than that, which this isn't about.
    if disks.knows(disk, &parent) != Ok(false) || disks.names(disk, &parent) != Ok(true) {
        return Ok(false);
    }
    let chain = with_chain(&index, disk)?;
    let told = disks.know_again(disk, &parent).and_then(|()| hold_to(&chain, disks));
    match told.and_then(|()| disks.knows_its_parent(disk)) {
        Ok(true) => Ok(true),
        Ok(false) => Err(not_read(disk, &parent, "the one doesn't take the other for its parent")),
        Err(error) => Err(not_read(disk, &parent, &error)),
    }
}

/// Makes the machine's disk again if a crash cut off its making. Up to 0.24 a snapshot's new disk was made in the
/// machine's place. Only one that is damaged and has nothing in it, so all of the machine is in the snapshot below.
fn made_again(index: &Index, disk: &Path, disks: &dyn Disks) -> Result<bool, String> {
    let Some(id) = index.current else { return Ok(false) };
    let is_held = hold_to(&with_chain(index, disk)?, disks).is_ok();
    if !(if is_held { disks.is_damaged(disk) } else { disks.is_unreadable(disk) }) {
        return Ok(false);
    }
    let new = new_disk(disk);
    let _ = remove(&new);
    // If this can't be done, there's more wrong than that, and whoever opens the disk next says what.
    let empty = chain_from(id, index, disk).and_then(|chain| hold_to(&chain, disks)).is_ok()
        && disks.differencing(&new, &snapshot_disk(disk, id)).is_ok()
        && flush(&new).is_ok()
        && has_nothing(disk, &new).unwrap_or(false);
    let made = empty && rename(&new, disk).is_ok();
    if !made {
        let _ = remove(&new);
    }
    Ok(made)
}

/// Whether `disk` has nothing in it but what a `new` one on the same parent has. It isn't longer, and is empty where
/// that is. That's so in the list of blocks, which would name each that was written or emptied. The start of the log
/// isn't empty in a new one either, so what's there isn't seen.
fn has_nothing(disk: &Path, new: &Path) -> std::io::Result<bool> {
    const PAGE: usize = 4096;
    let (mut disk, mut new) = (File::open(disk)?, File::open(new)?);
    let mut left = disk.metadata()?.len();
    if left > new.metadata()?.len() {
        return Ok(false);
    }
    let (mut ours, mut theirs) = (vec![0; 256 * PAGE], vec![0; 256 * PAGE]);
    while left > 0 {
        let length = left.min(ours.len() as u64) as usize;
        disk.read_exact(&mut ours[..length])?;
        new.read_exact(&mut theirs[..length])?;
        let empty = |page: &[u8]| page.iter().all(|byte| *byte == 0);
        if ours[..length]
            .chunks(PAGE)
            .zip(theirs.chunks(PAGE))
            .any(|(our, their)| empty(their) && !empty(our))
        {
            return Ok(false);
        }
        left -= length as u64;
    }
    Ok(true)
}

/// Takes a snapshot of the stopped machine's disk, labelled `label`, at `now`. Returns its ID.
pub fn take(disk: &Path, label: &str, now: u64, disks: &dyn Disks) -> Result<u64, String> {
    repair(disk, disks)?;
    let mut index = load(disk)?;
    check_current(disk, &index, disks)?;
    let id = index.next_id.max(1);
    let moved = snapshot_disk(disk, id);
    let made_on = [vec![moved.clone()], chain_in(&index, disk)?].concat();
    let entry = Entry { id, label: label.to_owned(), taken: now, parent: index.current, hidden: false };
    index.next_id = id + 1;
    index.taking = Some(entry.clone());
    save(disk, &index)?;

    let new = new_disk(disk);
    let made = (|| {
        copy_beside(disk, &moved, disks)?;
        rename(disk, &moved)?;
        // Under another name until it's whole, so that a crash leaves no disk or a whole one.
        let _ = remove(&new);
        let placed = hold_to(&made_on, disks)
            .and_then(|()| disks.differencing(&new, &moved))
            .and_then(|()| flush(&new))
            .and_then(|()| rename(&new, disk));
        if let Err(error) = placed {
            // The disk goes back where it was, as it is still.
            let _ = remove(&new);
            rename(&moved, disk)?;
            return Err(error);
        }
        Ok(())
    })();
    index.taking = None;
    match made {
        Ok(()) => {
            index.snapshots.push(entry);
            index.current = Some(id);
            save(disk, &index)?;
            Ok(id)
        }
        // It couldn't go back, as when another program has it open. The index still says what was being done, so
        // `repair` takes it back later.
        Err(error) if moved.exists() => Err(error),
        Err(error) => {
            forget_beside(&moved);
            save(disk, &index)?;
            Err(error)
        }
    }
}

/// Gives the stopped machine a new disk made on snapshot `id`, with that snapshot's firmware state
/// and record, but the id it has now. What the machine's disk held since is gone. So it isn't done while
/// that can't be read, or couldn't until now, as whoever asks may only want a machine that starts again.
pub fn revert(disk: &Path, id: u64, disks: &dyn Disks) -> Result<(), String> {
    if repair(disk, disks)? {
        let said = "The machine's disk didn't open, as work on it had been cut off. That's put right now, and \
                    nothing is lost. Start the machine and see. If you still want to go back, do it again.";
        return Err(said.into());
    }
    let mut index = load(disk)?;
    if let Some(parent) = merging_into(&index, disk) {
        let chain = with_chain(&index, disk)?;
        match hold_to(&chain, disks).and_then(|()| disks.knows_its_parent(disk)) {
            Ok(true) => {}
            Ok(false) => return Err(not_read(disk, &parent, "another program had them open until now")),
            Err(error) => return Err(not_read(disk, &parent, &error)),
        }
    }
    if !index.snapshots.iter().any(|entry| entry.id == id && !entry.hidden) {
        return Err(format!("There's no snapshot {id}."));
    }
    let snapshot = snapshot_disk(disk, id);
    let new = going_back(disk);
    let _ = forget(&disk.with_extension("new.vhdx"));
    forget(&new)?;
    hold_to(&chain_from(id, &index, disk)?, disks)?;
    disks.differencing(&new, &snapshot)?;
    flush(&new)?;
    // The new disk's state and record are put beside it under its own name, then each is renamed over
    // the machine's.
    let placed = (|| {
        copy_beside(&snapshot, &new, disks)?;
        // The snapshot may be from before the machine had an id.
        if let Some(identity) = Record::load(disk).ok().and_then(|now| now.identity)
            && Record::path(&new).exists()
        {
            Record { identity: Some(identity), ..Record::load(&new)? }.save(&new)?;
            changed();
            flush(&Record::path(&new))?;
        }
        rename(&new, disk)?;
        place_beside(&new, disk)
    })();
    if let Err(error) = placed {
        // With the disk in place already, `repair` does the rest.
        if new.exists() {
            let _ = forget(&new);
        }
        return Err(error);
    }
    index.current = Some(id);
    save(disk, &index)?;
    collect(disk, &mut index, disks)
}

/// Deletes snapshot `id`. Its file goes now, or once nothing is made on it.
pub fn delete(disk: &Path, id: u64, disks: &dyn Disks) -> Result<(), String> {
    repair(disk, disks)?;
    let mut index = load(disk)?;
    check_current(disk, &index, disks)?;
    let Some(entry) = index.snapshots.iter_mut().find(|entry| entry.id == id && !entry.hidden) else {
        return Err(format!("There's no snapshot {id}."));
    };
    entry.hidden = true;
    save(disk, &index)?;
    collect(disk, &mut index, disks)
}

/// Takes away each deleted snapshot nothing is made on, and merges the machine's disk into a deleted
/// one only it is made on. Each can free another, so it goes on until neither does. One that can't go for now
/// stays, and is an error once the others have gone.
fn collect(disk: &Path, index: &mut Index, disks: &dyn Disks) -> Result<(), String> {
    loop {
        let mut changed = false;
        let mut stays = Ok(());
        let hidden: Vec<Entry> = index.snapshots.iter().filter(|entry| entry.hidden).cloned().collect();
        for entry in hidden {
            let snapshots_on = index.snapshots.iter().any(|other| other.parent == Some(entry.id));
            let machine_on = index.current == Some(entry.id);
            let file = snapshot_disk(disk, entry.id);
            if snapshots_on {
                continue;
            }
            check_current(disk, index, disks)?;
            if let Err(error) = check_none_on(entry.id, disk, index, disks) {
                stays = stays.and(Err(error));
                continue;
            }
            if machine_on {
                // The machine's disk into the snapshot's, which then takes its place. Nothing else is
                // made on the snapshot's, so the merge changes no other disk.
                hold_to(&with_chain(index, disk)?, disks)?;
                disks.merge_into_parent(disk)?;
                flush(&file)?;
                rename(&file, disk)?;
                index.current = entry.parent;
            } else {
                remove_if_there(&file)?;
            }
            forget_beside(&file);
            index.snapshots.retain(|other| other.id != entry.id);
            save(disk, index)?;
            changed = true;
        }
        if !changed {
            return stays;
        }
    }
}

#[cfg(test)]
pub(crate) mod tests;
