//! Moving a stopped machine's disks to another folder, or back to the service's own: checked as a
//! new machine's place is, copied on a thread of its own, checked, and only then the old taken away.

use super::*;

/// What's said to who asks for a second copy meanwhile.
pub(super) const ONE_COPY: &str =
    "Another machine's disks are being copied. That's done for one at a time, so wait for it.";

/// Kept while a machine's disks are copied, for a move or a duplicate. Only one is at a time, as each
/// goes by the room that is free when it begins.
pub(super) struct Copying(Arc<AtomicBool>);

impl Drop for Copying {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

impl<W: Work> Service<W> {
    /// Leave to copy a machine's disks, if none are being copied.
    pub(super) fn begin_copying(&self) -> Option<Copying> {
        (!self.copying.swap(true, Ordering::SeqCst)).then(|| Copying(Arc::clone(&self.copying)))
    }

    /// Moves a stopped machine's disks to a folder of its name in `folder`, or back to the service's
    /// own folder if `folder` is empty. The user asking is checked as for a new machine's place, and
    /// there must be room. What's left is done on a thread of its own, as the copy takes a while, with
    /// the machine marked busy: see [`Service::move_disks`].
    pub(super) fn move_machine(
        self: &Arc<Self>,
        asked: &str,
        folder: PathBuf,
        connection: &mut dyn Connection,
    ) -> Answer {
        let Some(name) = self.machines.find(asked) else { return no_machine(asked) };
        if let Some(refused) = self.unusable(&name) {
            return refused;
        }
        {
            let entries = self.machines.lock();
            let Some(entry) = entries.get(&name) else { return no_machine(asked) };
            if !entry.idle() {
                return Answer::Refused {
                    reason: format!(
                        "{name} is {}. Stop it first: its disks are moved while it's off.",
                        busy_words(entry)
                    ),
                };
            }
        }
        let store = &self.machines.store;
        let source = store.place(&name);
        let own = folder.as_os_str().is_empty();
        let target = if own { store.folder(&name) } else { folder.join(&name) };
        let refused = |reason: String| Answer::Refused { reason };
        if same_place(&target, &source) {
            return refused(format!("{name}'s disks are in {} already.", source.display()));
        }
        if inside(&target, &source) {
            return refused(format!(
                "{} is inside the folder the disks are in now, so they can't be moved there.",
                target.display()
            ));
        }
        let (target, held) = if own {
            match tree(&target) {
                Ok(left) if left.is_empty() => (target, Box::new(()) as Held),
                Ok(_) => {
                    return refused(format!(
                        "{} has files in it that aren't the machine's own, so the disks aren't moved there.",
                        target.display()
                    ));
                }
                Err(reason) => return refused(reason),
            }
        } else {
            match self.placement(&name, &folder, connection) {
                Ok(placed) => placed,
                Err(reason) => return refused(reason),
            }
        };
        let needed = match tree(&source) {
            Ok(files) => files.values().sum::<u64>(),
            Err(reason) => return refused(reason),
        };
        let on = if own { target.clone() } else { target.parent().map_or(folder, Path::to_owned) };
        let Some(copying) = self.begin_copying() else { return refused(ONE_COPY.into()) };
        if let Some(reason) = self.room_refusal(&on, needed, SPARE) {
            return refused(reason);
        }
        let doing = format!("Moving its disks to {}", target.display());
        self.in_background(&name.clone(), doing, move |service, _| {
            let _copying = copying;
            service.move_disks(&name, &source, &target, own, held)
        })
    }

    /// Why `needed` bytes of disks can't be copied to a folder in `on` with `spare` left free, if
    /// there's no room.
    pub(super) fn room_refusal(&self, on: &Path, needed: u64, spare: u64) -> Option<String> {
        match self.work.free_space(on) {
            Ok(free) if free >= needed.saturating_add(spare) => None,
            Ok(free) => Some(format!(
                "{} has {} free. The disks take {}, and {} has to stay free, so there isn't room.",
                on.display(),
                size_words(free),
                size_words(needed),
                size_words(spare)
            )),
            Err(reason) => Some(reason),
        }
    }

    /// Copies a machine's disks, and everything beside them, to `target`, then checks the copy, then
    /// makes it the machine's place, and only then deletes the old. The machine is where it was until
    /// the copy has been checked and its disks have been told where they are, and a copy that fails
    /// any step is deleted. A `target` that isn't the machine's own folder is made here, as the
    /// system's and administrators'. `parent` holds the folder it's made in until it's made.
    fn move_disks(
        &self,
        name: &str,
        source: &Path,
        target: &Path,
        own: bool,
        parent: Held,
    ) -> Result<String, String> {
        let store = &self.machines.store;
        let sink = self.machines.sink(name);
        let old_disk = store.disk(name);
        if !own {
            self.work.private_folder(target)?;
        }
        let held = if own { Ok(Box::new(()) as Held) } else { store.hold(target) };
        drop(parent);
        // The copy is emptied while it's held and then let go, as a machine is deleted. One that isn't
        // held, as it couldn't be, may not be the folder that was made, so only an empty one goes.
        let discard = |held: Option<Held>, why: String| {
            let remove = || fs::remove_dir(target).map_err(|error| format!("{}: {error}", target.display()));
            let left = match (own, held) {
                (true, held) => {
                    drop(held);
                    remove_disks(target)
                }
                (false, Some(held)) => {
                    let emptied = empty(target);
                    drop(held);
                    emptied.and_then(|()| remove())
                }
                (false, None) => remove(),
            };
            match left {
                Ok(()) => format!("{why} {name} is where it was."),
                Err(error) => format!(
                    "{why} {name} is where it was, but the partial copy in {} couldn't be deleted: {error}",
                    target.display()
                ),
            }
        };
        let held = held.map_err(|why| discard(None, why))?;
        let copied = self.copy_disks(source, target, &old_disk, &*sink).and_then(|()| {
            // The copy's disks are read from each other where they are now.
            snapshots::relocate(&old_disk, &target.join(format!("{name}.vhdx")), self.work.disks())
        });
        if let Err(error) = copied {
            return Err(discard(Some(held), error));
        }
        // The record is written, and the place changed, in one step.
        let mut held = Some(held);
        let (was, old_held) = match store.switch(name, target, &mut held) {
            Ok(before) => before,
            Err(error) => return Err(discard(held, format!("The new place couldn't be kept: {error}"))),
        };
        let deleted = if own_folder(store, name, &was) {
            remove_disks(&was)
        } else {
            let emptied = empty(&was);
            drop(old_held);
            emptied.and_then(|()| fs::remove_dir(&was).map_err(|error| format!("{}: {error}", was.display())))
        };
        if let Err(error) = deleted {
            sink.problem(format!(
                "The disks are moved, but the old copy in {} couldn't be deleted, and is left: {error}",
                was.display()
            ));
        }
        Ok(format!("Moved its disks to {}.", target.display()))
    }

    /// Copies what's in `source` to `target`, and checks every file is there at its size. The copy's disks
    /// still name each other where they were.
    pub(super) fn copy_disks(
        &self,
        source: &Path,
        target: &Path,
        old_disk: &Path,
        sink: &dyn Sink,
    ) -> Result<(), String> {
        // The copies are told what they're made on by the list of snapshots, so that has to be right.
        snapshots::repair(old_disk, self.work.disks())?;
        let before = tree(source)?;
        let total: u64 = before.values().sum();
        sink.note(format!("Copying {} files, {}, to {}.", before.len(), size_words(total), target.display()));
        let mut done = 0;
        copy_tree(source, target, true, self.work.disks(), &mut |file: &str, bytes: u64| {
            done += bytes;
            if bytes >= LARGE_FILE {
                sink.note(format!("Copied {file}: {} of {}.", size_words(done), size_words(total)));
            }
        })?;
        let after = tree(target)?;
        if let Some((file, size)) = before.iter().find(|(file, size)| after.get(*file) != Some(size)) {
            return Err(match after.get(file) {
                Some(copied) => format!("The copy of {file} is {copied} bytes, not the {size} it is."),
                None => format!("The copy of {file} is missing."),
            });
        }
        if after.len() != before.len() {
            return Err("The copy has files the original doesn't.".into());
        }
        sink.note("Checked the copy: every file is there, at the size it is.");
        Ok(())
    }
}
