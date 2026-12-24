//! Duplicating a stopped machine: its files are copied and checked as a move copies them, the copy is given
//! what two machines can't both have, and only then is it a machine. Until its settings are written, which is
//! last, nothing lists it, and what a failure or a crash left of it is taken away.

use super::disk_tree::flush_tree;
use super::moving::ONE_COPY;
use super::*;
use guesthouse_control::Forward;
use guesthouse_host_windows::copied::{Own, RANDOM};
use guesthouse_host_windows::identity::MachineId;
use guesthouse_host_windows::{screen, ssh};

/// How often a card's address is made anew, if another machine has it already.
const TRIES: usize = 8;
/// What has to stay free beside a copy, in bytes, as it stays there and other machines' disks grow meanwhile.
const COPY_SPARE: u64 = 10 << 30;

impl<W: Work> Service<W> {
    /// Makes `copy` out of the stopped machine `asked`, in a folder of its name in `folder`: beside the
    /// original's if none is given, and in the service's own if it's empty. Without a name it's given
    /// one that is free. What's checked is checked as for a new machine and for a move. The rest is done
    /// on a thread of its own, with the original marked busy.
    pub(super) fn duplicate(
        self: &Arc<Self>,
        asked: &str,
        copy: Option<String>,
        folder: Option<PathBuf>,
        connection: &mut dyn Connection,
    ) -> Answer {
        let Some(name) = self.machines.find(asked) else { return no_machine(asked) };
        if let Some(refused) = self.unusable(&name) {
            return refused;
        }
        let refused = |reason: String| Answer::Refused { reason };
        {
            let entries = self.machines.lock();
            let Some(entry) = entries.get(&name) else { return no_machine(asked) };
            if !entry.idle() {
                return refused(format!(
                    "{name} is {}. Stop it first: its disks are copied while it's off.",
                    busy_words(entry)
                ));
            }
        }
        if let Some(reason) = copy.as_deref().and_then(|copy| self.name_refusal(copy)) {
            return refused(reason);
        }
        let store = &self.machines.store;
        if !Record::load(&store.disk(&name)).unwrap_or_default().installed {
            return refused(format!(
                "{name} isn't set up yet. A machine can be duplicated once its first boot has set it up."
            ));
        }
        let source = store.place(&name);
        let beside = source.parent().filter(|_| !own_folder(store, &name, &source)).map(Path::to_owned);
        let copy = copy.unwrap_or_else(|| {
            // A folder of that name may be there too, such as one that was a machine's.
            let there =
                |copy: &str| folder.is_none() && beside.as_ref().is_some_and(|at| at.join(copy).exists());
            copy_name(&name, |copy| self.name_refusal(copy).is_none() && !there(copy))
        });
        let folder = folder.unwrap_or_else(|| beside.unwrap_or_default());
        let placement = if folder.as_os_str().is_empty() {
            None
        } else {
            match self.placement(&copy, &folder, connection) {
                Ok(placement) => Some(placement),
                Err(reason) => return refused(reason),
            }
        };
        let needed = match tree(&source) {
            Ok(files) => files.values().sum::<u64>(),
            Err(reason) => return refused(reason),
        };
        let on = placement.as_ref().and_then(|(place, _)| place.parent()).unwrap_or(store.root());
        let Some(copying) = self.begin_copying() else { return refused(ONE_COPY.into()) };
        if let Some(reason) = self.room_refusal(on, needed, COPY_SPARE) {
            return refused(reason);
        }
        let mut word = [0; 16];
        self.work.random(&mut word);
        // Its name is taken from here on. If two ask for the same one, the second is refused.
        if let Err(reason) = store.begin_copy(&copy, &MachineId(u128::from_le_bytes(word)).to_string()) {
            return refused(reason);
        }
        if let Some((place, _)) = &placement
            && let Err(reason) =
                self.work.private_folder(place).and_then(|()| store.locate_copy(&copy, place))
        {
            let _ = store.discard_copy(&copy);
            return refused(reason);
        }
        let owner = connection.asker().user;
        let (from, to) = (name.clone(), copy.clone());
        let answer = self.in_background(&name, format!("Duplicating it as {copy}"), move |service, _| {
            let _copying = copying;
            service.make_copy(&from, &to, owner)
        });
        if answer != Answer::Ok {
            let _ = store.discard_copy(&copy);
        }
        answer
    }

    fn make_copy(&self, name: &str, copy: &str, owner: String) -> Result<String, String> {
        match self.copy_files(name, copy).and_then(|()| self.keep_copy(name, copy, owner)) {
            Ok(()) => Ok(format!("Duplicated it as {copy}.")),
            Err(why) => Err(match self.machines.store.discard_copy(copy) {
                Ok(()) => format!("{why} {copy} wasn't made, and {name} is as it was."),
                Err(error) => format!(
                    "{why} {copy} wasn't made, and {name} is as it was. What was copied couldn't be deleted, and is \
                     when Guesthouse's service next starts: {error}"
                ),
            }),
        }
    }

    /// The copy's files, with names, records and links between its disks that are its own.
    fn copy_files(&self, name: &str, copy: &str) -> Result<(), String> {
        let store = &self.machines.store;
        let (old_disk, disk) = (store.disk(name), store.disk(copy));
        let target = store.place(copy);
        // Gigabytes that nothing needs once it's set up.
        drop_installer(store, name, &old_disk);
        self.copy_disks(&store.place(name), &target, &old_disk, &*self.machines.sink(name))?;
        rename_files(&target, name, copy)?;
        // What the original's guest wrote to its console.
        let _ = fs::remove_file(disk.with_extension("console.log"));
        // The copy's first start makes it a viewer's key of its own.
        let viewer = screen::state_beside(&disk);
        if viewer.exists() {
            fs::remove_dir_all(&viewer).map_err(|error| format!("{}: {error}", viewer.display()))?;
        }
        snapshots::make_own(&old_disk, &disk, &self.own()?, self.work.disks())?;
        // All of it is on the disk before anything says that it's a machine.
        flush_tree(&target)?;
        flush_tree(&store.folder(copy))
    }

    /// Whether nothing listens on `port` now, neither on every address of this PC's, as a forward does
    /// on Hyper-V, nor on its loopback alone, as one does on Guesthouse's own VMM.
    fn can_forward(&self, port: u16) -> bool {
        self.work.network().port_free(port) && self.work.port_free(port)
    }

    /// What tells the copy from every other machine, its card's address among it, which no other here has.
    fn own(&self) -> Result<Own, String> {
        let names: Vec<String> = self.machines.lock().keys().cloned().collect();
        let taken: Vec<String> = names
            .iter()
            .filter_map(|name| Record::load(&self.machines.store.disk(name)).unwrap_or_default().mac)
            .collect();
        for _ in 0..TRIES {
            let mut bytes = [0; RANDOM];
            self.work.random(&mut bytes);
            let own = Own::from_random(&bytes);
            if !taken.iter().any(|mac| mac.eq_ignore_ascii_case(&own.mac)) {
                return Ok(own);
            }
        }
        Err("No address could be made for its network card that no other machine has.".into())
    }

    /// Makes the copied files a machine, of `owner`'s, and says in its log what it has of the original's. Its
    /// remote view and MCP clients are off, as they are for a new machine.
    fn keep_copy(&self, name: &str, copy: &str, owner: String) -> Result<(), String> {
        let store = &self.machines.store;
        let (settings, left_out) = {
            let mut entries = self.machines.lock();
            let Some(original) = entries.get(name).map(|entry| entry.settings.clone()) else {
                return Err(no_machine_words(name));
            };
            let taken = entries.values().flat_map(|entry| {
                let forwards = entry.settings.forwards.iter().map(|forward| forward.host_port);
                forwards.chain(entry.settings.ssh_port)
            });
            let (forwards, left_out) =
                own_forwards(&original.forwards, taken.collect(), |port| self.can_forward(port));
            let settings =
                Settings { address: None, ssh_port: None, forwards, owner: Some(owner), ..original };
            store.finish_copy(copy, &settings)?;
            entries.insert(copy.to_owned(), Entry::new(settings.clone(), State::Off));
            (settings, left_out)
        };
        let guest = Record::load(&store.disk(copy)).unwrap_or_default().guest;
        for said in what_it_has(name, guest, &settings, &left_out) {
            self.machines.tell(copy, Event::Note(said));
        }
        if let Some(said) = keep_port(&self.machines, &*self.work, copy).1 {
            self.work.log(&format!("{copy}: {said}"));
        }
        Ok(())
    }
}

/// `name-copy`, or `name-copy-2` and on if that isn't `free`. A long name is cut to what a machine's may be.
fn copy_name(name: &str, free: impl Fn(&str) -> bool) -> String {
    let ends = std::iter::once("-copy".to_owned()).chain((2..).map(|number| format!("-copy-{number}")));
    let mut names = ends.filter_map(|end| {
        // A machine's name is plain ASCII, so each byte is a letter.
        (1..=name.len())
            .rev()
            .map(|length| format!("{}{end}", &name[..length]))
            .find(|copy| usable_name(copy))
    });
    names.find(|copy: &String| free(copy)).expect("there are more numbers than machines")
}

/// Gives each file and folder at the top that has the original's name the copy's.
fn rename_files(folder: &Path, old: &str, new: &str) -> Result<(), String> {
    let said = |path: &Path, error: io::Error| format!("{}: {error}", path.display());
    let entries: Vec<_> =
        fs::read_dir(folder).and_then(Iterator::collect).map_err(|error: io::Error| said(folder, error))?;
    for entry in entries {
        let name = entry.file_name().to_string_lossy().into_owned();
        let Some((first, rest)) = name.split_once('.').filter(|(first, _)| first.eq_ignore_ascii_case(old))
        else {
            continue;
        };
        let to = folder.join(format!("{new}.{rest}"));
        if to.exists() {
            return Err(format!("{first}.{rest} can't be renamed, as {} is there.", to.display()));
        }
        fs::rename(entry.path(), &to).map_err(|error| said(&to, error))?;
    }
    Ok(())
}

/// The forwards of `kept`, each from the next port of this PC that isn't in `taken`, isn't kept for guests'
/// SSH and is `free`, and those there's no such port for.
fn own_forwards(
    kept: &[Forward],
    mut taken: Vec<u16>,
    free: impl Fn(u16) -> bool,
) -> (Vec<Forward>, Vec<Forward>) {
    let (mut own, mut left_out) = (Vec::new(), Vec::new());
    for forward in kept {
        let usable = |port: &u16| {
            !(ssh::PORTS.0..=ssh::PORTS.1).contains(port) && !taken.contains(port) && free(*port)
        };
        match (forward.host_port..=u16::MAX).skip(1).find(usable) {
            Some(host_port) => {
                taken.push(host_port);
                own.push(Forward { host_port, ..*forward });
            }
            None => left_out.push(*forward),
        }
    }
    (own, left_out)
}

/// What the person has to know of the copy of `name` before it runs beside the original, for its log.
fn what_it_has(name: &str, guest: Guest, settings: &Settings, left_out: &[Forward]) -> Vec<String> {
    let mut said = vec![match guest {
        Guest::Linux => format!(
            "This is a copy of {name}, with its account, password and snapshots. As it first starts it makes itself \
             SSH host keys and a machine id of its own, and restarts once. Until then it goes by {name}'s, so start it \
             for the first time while {name} is off."
        ),
        Guest::Windows => format!(
            "This is a copy of {name}, with its account, password and snapshots. Windows in it has the same computer \
             name too, so rename it in Windows' settings if both are to run at once. Devices that are paired with \
             {name} aren't paired with this one."
        ),
    }];
    if guest == Guest::Windows && settings.tpm {
        said.push(format!(
            "Its TPM is a copy of {name}'s, so BitLocker should open its disk as it does there. If it asks for a \
             recovery key, that's {name}'s: keep it."
        ));
    }
    let words = |forwards: &[Forward]| {
        let each = forwards.iter().map(|forward| format!("{} to {}", forward.host_port, forward.guest_port));
        each.collect::<Vec<_>>().join(", ")
    };
    if !settings.forwards.is_empty() {
        said.push(format!(
            "{name} has its ports of this PC, so this one's forwards are {}.",
            words(&settings.forwards)
        ));
    }
    if !left_out.is_empty() {
        said.push(format!("No port of this PC was free for {name}'s forwards {}.", words(left_out)));
    }
    said
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_copys_name_is_free_and_one_a_machine_can_have() {
        let taken = ["win-copy", "win-copy-2"];
        let free = |copy: &str| !taken.contains(&copy);
        assert_eq!(copy_name("ubuntu", free), "ubuntu-copy");
        assert_eq!(copy_name("win", free), "win-copy-3");
        let long = "a".repeat(40);
        assert_eq!(copy_name(&long, free), format!("{}-copy", "a".repeat(35)));
    }

    #[test]
    fn a_copys_forwards_are_from_ports_nobody_has() {
        let forward = |host_port, guest_port| Forward { host_port, guest_port };
        let kept = [forward(8080, 80), forward(8081, 81), forward(2200, 22), forward(65535, 9)];
        let (own, left_out) = own_forwards(&kept, vec![8080, 8081, 2200, 65535, 8083], |port| port != 8082);
        assert_eq!(own, [forward(8084, 80), forward(8085, 81), forward(3000, 22)]);
        assert_eq!(left_out, [forward(65535, 9)]);
    }
}
