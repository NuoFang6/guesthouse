//! Machines started from some of this PC's own partitions, with no disk of its own: the drives a
//! machine may be made from, making one, and what is refused to one. Its boot reads and writes the
//! partitions raw, as the system, so only an administrator may make one, start one, or list the
//! drives; a partition Windows has mounted is never given to one.

use super::*;
use guesthouse_control::{DriveSource, HostDrive};
use guesthouse_host_windows::drive_setup::files;

impl<W: Work> Service<W> {
    pub(super) fn drives(&self, asker: &Asker) -> Answer {
        if !asker.administrator {
            return Answer::Refused { reason: ADMINISTRATORS_ONLY.into() };
        }
        Answer::Drives { drives: self.work.drives() }
    }

    /// What `request` may not do to a machine started from a drive, or by whom, if anything.
    pub(super) fn drive_refusal(&self, request: &Request, asker: &Asker) -> Option<Answer> {
        if let Request::Create { machine } = request {
            return (machine.drive.is_some() && !asker.administrator)
                .then(|| Answer::Refused { reason: ADMINISTRATORS_ONLY.into() });
        }
        let name = owners::named(request)?;
        let name = self.machines.find(name)?;
        let source = self.machines.lock().get(&name)?.settings.drive.clone()?;
        match request {
            Request::Start { .. } if !asker.administrator => {
                Some(Answer::Refused { reason: ADMINISTRATORS_ONLY.into() })
            }
            // The start itself finds the drive again before it touches anything. Said here, it's said
            // at once.
            Request::Start { .. } => source
                .here(&self.work.drives())
                .err()
                .map(|reason| Answer::Refused { reason: format!("{name} can't start. {reason}") }),
            Request::Grow { .. }
            | Request::Snapshot { .. }
            | Request::Revert { .. }
            | Request::DeleteSnapshot { .. }
            | Request::Move { .. }
            | Request::Duplicate { .. } => Some(Answer::Refused {
                reason: format!(
                    "{name} starts from this PC's own partitions and has no disk of its own, so it has no \
                     snapshots, nothing to grow and nothing to move or copy."
                ),
            }),
            _ => None,
        }
    }

    /// `source`, as the person was just shown it, with its numbers among `drives` now, if machine `name`
    /// may start from it.
    fn usable_source(
        &self,
        name: &str,
        source: &DriveSource,
        drives: &[HostDrive],
    ) -> Result<DriveSource, String> {
        let here = source.here(drives).map_err(|_| {
            source.alike(drives).unwrap_or_else(|| {
                "That drive isn't there any more as it was shown. Choose it again.".to_owned()
            })
        });
        match self.source_refusal(name, here.as_ref().unwrap_or(source), drives) {
            // What a drive that isn't told apart would be refused for anyway says more.
            Some(reason) if here.is_ok() || source.identity.is_none() || source.partitions.is_empty() => {
                Err(reason)
            }
            _ => here,
        }
    }

    /// Why machine `name` can't start from `source`, with the numbers of now, if it can't: the drive
    /// and its partitions must be there, none mounted by Windows, and none another machine starts from.
    fn source_refusal(&self, name: &str, source: &DriveSource, drives: &[HostDrive]) -> Option<String> {
        if source.partitions.is_empty() {
            return Some("Choose the partitions the machine starts from.".into());
        }
        let mut seen = source.partitions.clone();
        seen.sort_unstable();
        seen.dedup();
        if seen.len() != source.partitions.len() {
            return Some("A partition is chosen twice.".into());
        }
        let Some(drive) = drives.iter().find(|drive| drive.number == source.drive) else {
            return Some(format!("This PC has no GPT drive {}.", source.drive));
        };
        if drive.windows {
            return Some(format!(
                "Windows runs from {}, so none of its partitions can be given to a machine.",
                drive.name
            ));
        }
        for number in &source.partitions {
            let Some(partition) = drive.partitions.iter().find(|partition| partition.number == *number)
            else {
                return Some(format!("{} has no partition {number}.", drive.name));
            };
            if !partition.mounted.is_empty() {
                return Some(format!(
                    "Partition {number} of {} is mounted at {}, so Windows uses it. Only partitions Windows \
                     doesn't mount can be given to a machine.",
                    drive.name,
                    partition.mounted.join(", ")
                ));
            }
        }
        let entries = self.machines.lock();
        let taken = entries.iter().find(|(other, entry)| {
            *other != name && entry.settings.drive.as_ref().is_some_and(|other| other.overlaps(source))
        });
        taken.map(|(name, _)| format!("{name} starts from some of those partitions already."))
    }

    /// Makes a machine that starts from the partitions `machine.drive` names: a folder for its record
    /// and firmware settings, and nothing else, as the system it boots is on the partitions.
    pub(super) fn create_from_drive(&self, machine: NewMachine, connection: &mut dyn Connection) {
        let refuse = |connection: &mut dyn Connection, reason: String| {
            let _ = connection.send(&Answer::Refused { reason });
        };
        let Some(source) = machine.drive.clone() else { return };
        if !usable_name(&machine.name) {
            return refuse(
                connection,
                "A machine's name is up to 40 letters, digits, - and _, and not one Windows keeps for a device."
                    .into(),
            );
        }
        let name = machine.name.clone();
        if self.machines.find(&name).is_some() || self.machines.store.folder(&name).exists() {
            return refuse(connection, format!("There is a machine called {name} already."));
        }
        if let Some(reason) = Self::size_refusal(machine.memory_mb, machine.processors) {
            return refuse(connection, reason);
        }
        let source = match self.usable_source(&name, &source, &self.work.drives()) {
            Ok(source) => source,
            Err(reason) => return refuse(connection, reason),
        };
        if let Err(reason) = self.machines.store.make(&name) {
            return refuse(connection, reason);
        }
        let disk = self.machines.store.disk(&name);
        let record = Record { guest: Guest::Linux, installed: true, ..Record::default() };
        let settings = Settings {
            network: machine.network,
            // The system on the partitions has its own; it boots with no TPM. It's given the card
            // asked for, which it uses only if it has the guest's half of GPU-PV.
            tpm: false,
            card: machine.given_card(),
            owner: Some(connection.asker().user),
            drive: Some(source),
            vmm_backend: machine.vmm_backend,
            ..Settings::basic(machine.memory_mb, machine.processors, machine.given_card())
        };
        let saved = record.save(&disk).and_then(|()| self.machines.store.save(&name, &settings));
        if let Err(reason) = saved {
            let _ = self.machines.store.remove(&name);
            return refuse(connection, reason);
        }
        self.machines.lock().insert(name.clone(), Entry::new(settings, State::Off));
        self.machines.tell(&name, Event::State(State::Off));
        let _ = connection.send(&Answer::Done { reason: None });
    }

    /// Has machine `asked` start from `source` from now on, which the person was shown and confirmed:
    /// a machine from when only a drive's number was kept, or one whose drive has been changed since.
    pub(super) fn confirm_drive(&self, asked: &str, source: &DriveSource, asker: &Asker) -> Answer {
        let refused = |reason: String| Answer::Refused { reason };
        if !asker.administrator {
            return refused(ADMINISTRATORS_ONLY.into());
        }
        let Some(name) = self.machines.find(asked) else { return no_machine(asked) };
        if self.machines.lock().get(&name).is_none_or(|entry| entry.settings.drive.is_none()) {
            return refused(format!("{name} has a disk of its own, so there's no drive to confirm."));
        }
        let source = match self.usable_source(&name, source, &self.work.drives()) {
            Ok(source) => source,
            Err(reason) => return refused(reason),
        };
        let words = source.words();
        let readied;
        {
            let mut entries = self.machines.lock();
            let Some(entry) = entries.get_mut(&name) else { return no_machine(asked) };
            if !entry.idle() {
                return refused(format!("{name} is {}.", busy_words(entry)));
            }
            // A readied setup, and the list of what one changed, are about the system it had.
            let same = entry.settings.drive.as_ref().is_some_and(|had| had.same_partitions(&source));
            readied = match files::forget(&self.machines.store.disk(&name), same) {
                Ok(readied) => readied,
                Err(reason) => return refused(format!("{name}'s drive wasn't changed. {reason}")),
            };
            let settings = Settings { drive: Some(source), ..entry.settings.clone() };
            if let Err(reason) = self.machines.store.save(&name, &settings) {
                return refused(reason);
            }
            entry.settings = settings;
        }
        self.machines.tell(&name, Event::Note(format!("It starts from {words}, as confirmed.")));
        if readied {
            let note = "The setup that was readied for its next start is gone. Ready it again.";
            self.machines.tell(&name, Event::Note(note.into()));
        }
        Answer::Done { reason: None }
    }
}

const ADMINISTRATORS_ONLY: &str = "Only an administrator may start a machine from this PC's own partitions, \
    as it reads and writes them as the system.";
