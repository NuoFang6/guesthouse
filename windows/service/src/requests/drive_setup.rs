//! Whether the system on a drive machine's partitions can be set up to draw with the host's card,
//! what the setup changes, and readying the one start that makes those changes (or takes them back
//! out): `DriveCheck`, `DriveSetupPlan` and `DriveSetup`. Each reads or writes the partitions
//! themselves, so only an administrator may ask, and never while a machine runs from them.

use super::*;
use guesthouse_control::{DriveSetupPlan, DriveSource, Support};
use guesthouse_host_windows::drive_setup::{check::Found, plan};

impl<W: Work> Service<W> {
    pub(super) fn drive_check(&self, source: &DriveSource, asker: &Asker) -> Answer {
        if !asker.administrator {
            return Answer::Refused { reason: ADMINISTRATORS_ONLY.into() };
        }
        let source = match self.source_to_check(source) {
            Ok(source) => source,
            Err(reason) => return Answer::Refused { reason },
        };
        match self.work.drive_check(&source) {
            Ok(found) => Answer::DriveCheck { check: found.check },
            Err(reason) => Answer::Refused { reason },
        }
    }

    /// `source` with the numbers of now, if it can be read: not with a partition that Windows has
    /// mounted, or while a machine runs from it.
    fn source_to_check(&self, source: &DriveSource) -> Result<DriveSource, String> {
        let drives = self.work.drives();
        let source = source.here(&drives)?;
        if let Some(drive) = drives.iter().find(|drive| drive.number == source.drive) {
            let mounted = |part: &&guesthouse_control::HostPartition| {
                source.partitions.contains(&part.number) && !part.mounted.is_empty()
            };
            if let Some(part) = drive.partitions.iter().find(mounted) {
                return Err(format!(
                    "Partition {} of {} is mounted at {}, so it isn't looked at.",
                    part.number,
                    drive.name,
                    part.mounted.join(", ")
                ));
            }
        }
        let entries = self.machines.lock();
        let running = entries.iter().find(|(_, entry)| {
            !entry.idle() && entry.settings.drive.as_ref().is_some_and(|other| other.overlaps(&source))
        });
        match running {
            Some((name, _)) => {
                Err(format!("{name} is running from those partitions. Look again once it's off."))
            }
            None => Ok(source),
        }
    }

    /// The drive machine `asked`, off and idle, and what its partitions hold.
    fn drive_machine(&self, asked: &str, asker: &Asker) -> Result<(String, DriveSource, Found), Box<Answer>> {
        if !asker.administrator {
            return Err(Box::new(Answer::Refused { reason: ADMINISTRATORS_ONLY.into() }));
        }
        let Some(name) = self.machines.find(asked) else { return Err(Box::new(no_machine(asked))) };
        let (source, idle) = {
            let entries = self.machines.lock();
            let entry = &entries[&name];
            (entry.settings.drive.clone(), entry.idle())
        };
        let Some(source) = source else {
            return Err(Box::new(Answer::Refused {
                reason: format!("{name} has a disk of its own: there's nothing on a drive to set up."),
            }));
        };
        if !idle {
            return Err(Box::new(Answer::Refused {
                reason: format!("{name} has to be off, as its partitions are read and written."),
            }));
        }
        let source =
            source.here(&self.work.drives()).map_err(|reason| Box::new(Answer::Refused { reason }))?;
        let found = self.work.drive_check(&source).map_err(|reason| Box::new(Answer::Refused { reason }))?;
        Ok((name, source, found))
    }

    pub(super) fn drive_setup_plan(&self, asked: &str, remove: bool, asker: &Asker) -> Answer {
        let (name, _, found) = match self.drive_machine(asked, asker) {
            Ok(found) => found,
            Err(answer) => return *answer,
        };
        let Some(boot) = found.boot.as_ref() else {
            return Answer::Refused { reason: found.check.line() };
        };
        let system_changes = if remove {
            let kept = self.work.kept_drive_manifest(&self.machines.store.disk(&name));
            match kept.as_deref().map(plan::parse_manifest) {
                Some(Ok(changes)) => plan::removal_changes(&changes),
                Some(Err(reason)) => return Answer::Refused { reason },
                None => vec![
                    "Undoes exactly the list the setup left in /var/lib/guesthouse/manifest, last change first, and removes the setup's own scripts. Guesthouse has no copy of that list, so its lines can't be shown here.".into(),
                ],
            }
        } else {
            if found.check.support != Support::Supported {
                return Answer::Refused { reason: found.check.line() };
            }
            plan::system_changes(&found.check.family)
        };
        let plan = DriveSetupPlan {
            check: found.check.clone(),
            remove,
            boot_changes: plan::boot_changes(boot),
            system_changes,
        };
        Answer::DriveSetupPlan { plan }
    }

    /// The card whose driver a setup of `name` puts in. One that was taken away counts if this PC still has it, as the
    /// machine can have it back with no other setup.
    fn card_of_setup(&self, name: &str) -> Card {
        let settings = self.machines.lock()[name].settings.clone();
        let made_for = settings.made_for_card();
        let cards = self.cards();
        let is_here =
            resolved(made_for, &cards).is_some_and(|card| cards.iter().any(|known| known.name == card));
        if is_here { made_for.clone() } else { settings.card }
    }

    pub(super) fn drive_setup(&self, asked: &str, remove: bool, asker: &Asker) -> Answer {
        let (name, source, found) = match self.drive_machine(asked, asker) {
            Ok(found) => found,
            Err(answer) => return *answer,
        };
        if found.boot.is_none() || (!remove && found.check.support != Support::Supported) {
            return Answer::Refused { reason: found.check.line() };
        }
        let doing =
            if remove { "Readying the removal of Guesthouse's setup" } else { "Readying Guesthouse's setup" };
        {
            let mut entries = self.machines.lock();
            let Some(entry) = entries.get_mut(&name) else { return no_machine(asked) };
            if !entry.idle() {
                return Answer::Refused { reason: format!("{name} is {}.", busy_words(entry)) };
            }
            // Its drive was read without the lock, and another can have been confirmed meanwhile. Once
            // it's busy, none can be.
            if entry.settings.drive.as_ref().and_then(|now| now.identity.as_ref()) != source.identity.as_ref()
            {
                return Answer::Refused {
                    reason: format!(
                        "{name}'s drive was changed meanwhile. Look at what the setup does again."
                    ),
                };
            }
            entry.busy = Some(doing.to_owned());
        }
        self.machines.tell(&name, Event::Note(format!("{doing}.")));
        let card = self.card_of_setup(&name);
        let disk = self.machines.store.disk(&name);
        let sink = self.machines.sink(&name);
        // A removal puts no driver in, and the PC may no longer have the machine's card.
        let card = if remove { GpuChoice::None } else { gpu_choice(&card) };
        let armed = self.work.drive_setup(&source, &disk, remove, &card, sink.as_ref());
        if let Some(entry) = self.machines.lock().get_mut(&name) {
            entry.busy = None;
        }
        match armed {
            Ok(()) => Answer::Done { reason: None },
            Err(reason) => {
                self.machines.tell(&name, Event::Problem(reason.clone()));
                Answer::Done { reason: Some(reason) }
            }
        }
    }
}

const ADMINISTRATORS_ONLY: &str = "Only an administrator may look at or set up the system on this PC's own partitions, \
    as it reads and writes them as the system.";
