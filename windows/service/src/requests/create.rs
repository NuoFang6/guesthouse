//! Making a new machine: whether the request can be made (its name, size, user, edition, shares
//! and desktop), the folder it's kept in, and the work that makes its disks, as `Create` asks.

use super::*;

impl<W: Work> Service<W> {
    /// Why a machine can't be given `memory_mb` and `processors`, if it can't.
    pub(super) fn size_refusal(memory_mb: u64, processors: u32) -> Option<String> {
        let most = thread::available_parallelism().map_or(1, |count| count.get() as u32);
        if !(MEMORY_MB.0..=MEMORY_MB.1).contains(&memory_mb) {
            return Some(format!("A machine has {} to {} MB of memory.", MEMORY_MB.0, MEMORY_MB.1));
        }
        (!(1..=most).contains(&processors))
            .then(|| format!("A machine has 1 to {most} processors, as many as this PC has."))
    }

    /// Why a new machine can't be called `name`, if it can't.
    pub(super) fn name_refusal(&self, name: &str) -> Option<String> {
        if !usable_name(name) {
            return Some(
                "A machine's name is up to 40 letters, digits, - and _, and not one Windows keeps for a device."
                    .into(),
            );
        }
        (self.machines.find(name).is_some() || self.machines.store.folder(name).exists())
            .then(|| format!("There is a machine called {name} already."))
    }

    /// Why `machine` can't be made, if it can't.
    pub(super) fn refusal(&self, machine: &NewMachine, connection: &mut dyn Connection) -> Option<String> {
        if let Some(reason) = self.name_refusal(&machine.name) {
            return Some(reason);
        }
        if let Some(reason) = Self::size_refusal(machine.memory_mb, machine.processors) {
            return Some(reason);
        }
        if !(SIZE_GB.0..=SIZE_GB.1).contains(&machine.size_gb) {
            return Some(format!("A machine's disk is {} to {} GB.", SIZE_GB.0, SIZE_GB.1));
        }
        if let Some(problem) = user_problem(&machine.user) {
            return Some(problem);
        }
        if !valid_edition(&machine.edition) {
            return Some(
                "An edition is named with letters, digits and spaces, as Windows names them.".into(),
            );
        }
        if let Some(reason) = shares_refusal(&machine.shares) {
            return Some(reason);
        }
        // A desktop's packages come from Ubuntu's archive as it installs.
        if machine.desktop.is_some() && !machine.network {
            return Some(
                "A machine with a desktop needs its network, which brings the desktop as it installs.".into(),
            );
        }
        for share in &machine.shares {
            if let Err(reason) = share_refusal(share, connection) {
                return Some(reason);
            }
        }
        if let Some(distro) = machine.distro {
            return self.distro_refusal(distro, machine);
        }
        let image = &machine.image;
        (!image.is_absolute() || image.to_string_lossy().starts_with(r"\\"))
            .then(|| format!("{} isn't a file on this PC's own drives.", image.display()))
    }

    /// Why a machine of `distro`, which the service fetches, can't be made, if it can't.
    fn distro_refusal(&self, distro: Distro, machine: &NewMachine) -> Option<String> {
        let name = distro.name();
        if !machine.image.as_os_str().is_empty() {
            return Some(format!(
                "{name}'s installer is downloaded by Guesthouse, so it isn't given an image too. Choose \
                 {name}, or an image of your own, not both."
            ));
        }
        if machine.drive.is_some() {
            return Some(format!(
                "A machine started from this PC's own drive has its system there already, so it isn't \
                 given {name}'s installer."
            ));
        }
        self.work
            .net()
            .is_none()
            .then(|| format!("This service can't download {name}'s installer. Choose an image of your own."))
    }

    /// Opens `machine`'s image as the user, and has it read from then on by the path that open found,
    /// held as the user opened it until the machine is made. The service looking for the file itself
    /// would tell anyone whether a file is there in a folder they can't look in.
    pub(super) fn image(machine: &mut NewMachine, connection: &mut dyn Connection) -> Result<Held, String> {
        let (image, held) = connection.may_read(&machine.image)?;
        if !image.is_file() {
            return Err(format!("{} isn't a file.", machine.image.display()));
        }
        machine.image = image;
        Ok(held)
    }

    pub(super) fn create(self: &Arc<Self>, mut machine: NewMachine, connection: &mut dyn Connection) {
        if let (Some(distro), Some(_)) = (machine.distro, &machine.drive)
            && let Some(reason) = self.distro_refusal(distro, &machine)
        {
            let _ = connection.send(&Answer::Refused { reason });
            return;
        }
        if let Err(reason) = self.new_on_the_own_vmm(&machine) {
            let _ = connection.send(&Answer::Refused { reason });
            return;
        }
        if machine.drive.is_some() {
            return self.create_from_drive(machine, connection);
        }
        // A distribution's installer is the service's own download, which no user's file stands for.
        let image = self.refusal(&machine, connection).map_or_else(
            || match machine.distro {
                Some(_) => Ok(Box::new(()) as Held),
                None => Self::image(&mut machine, connection),
            },
            Err,
        );
        let image = match image {
            Ok(held) => held,
            Err(reason) => {
                let _ = connection.send(&Answer::Refused { reason });
                return;
            }
        };
        let name = machine.name.clone();
        // The folder it's to be kept in is checked as the user, and held until the machine's own
        // folder is made in it.
        let placement = match machine.folder.as_deref().filter(|folder| !folder.as_os_str().is_empty()) {
            Some(folder) => match self.placement(&name, folder, connection) {
                Ok(placement) => Some(placement),
                Err(reason) => {
                    let _ = connection.send(&Answer::Refused { reason });
                    return;
                }
            },
            None => None,
        };
        {
            let mut making = self.making.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            if let Some(other) = &*making {
                let other = if self.visible(other, &connection.asker()) { other } else { "Another machine" };
                let reason = format!("{other} is being made. One machine is made at a time, so wait for it.");
                let _ = connection.send(&Answer::Refused { reason });
                return;
            }
            if let Some(feature) = self.turning_on() {
                let name = feature.name();
                let reason =
                    format!("Windows' feature {name} is being turned on. Make the machine once that's done.");
                let _ = connection.send(&Answer::Refused { reason });
                return;
            }
            if let Err(reason) = self.machines.store.make(&name) {
                let _ = connection.send(&Answer::Refused { reason });
                return;
            }
            if let Some((place, _)) = &placement
                && let Err(reason) = self.make_place(&name, place)
            {
                let _ = self.machines.store.remove(&name);
                let _ = connection.send(&Answer::Refused { reason });
                return;
            }
            *making = Some(name.clone());
        }
        let settings = Settings {
            memory_mb: machine.memory_mb,
            processors: machine.processors,
            card: machine.given_card(),
            had_card: None,
            address: None,
            nvapi_wrapper: true,
            tpm: machine.tpm,
            network: machine.network,
            shares: machine.shares.clone(),
            network_mode: NetworkMode::Shared,
            forwards: Vec::new(),
            nested_virtualization: false,
            camera: false,
            vmm_backend: machine.vmm_backend,
            ssh_port: None,
            size_gb: Some(machine.size_gb),
            owner: Some(connection.asker().user),
            drive: None,
        };
        self.machines.lock().insert(name.clone(), Entry::new(settings, State::Installing));
        let (_, events) = self.machines.watch(&name).expect("the machine was just added");
        self.machines.tell(&name, Event::State(State::Installing));

        let service = Arc::clone(self);
        let work = thread::spawn(move || {
            let _image = image;
            service.make(machine)
        });
        let mut window_gone = false;
        let mut pass_on = |event: Event, connection: &mut dyn Connection| {
            if !window_gone && connection.send(&Answer::Event { event }).is_err() {
                window_gone = true;
            }
        };
        loop {
            match events.recv_timeout(CHECK) {
                Ok(event) => pass_on(event, connection),
                Err(RecvTimeoutError::Timeout) if work.is_finished() => break,
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => break,
            }
        }
        while let Ok(event) = events.try_recv() {
            pass_on(event, connection);
        }
        let reason =
            work.join().unwrap_or_else(|_| Err("Making the machine failed unexpectedly.".into())).err();
        let _ = connection.send(&Answer::Done { reason });
    }

    /// Why `folder` can't be where `name`'s disks go, if it can't, or the machine's folder in it, which
    /// doesn't exist yet, and the folder held open.
    pub(super) fn placement(
        &self,
        name: &str,
        folder: &Path,
        connection: &mut dyn Connection,
    ) -> Result<(PathBuf, Held), String> {
        if !folder.is_absolute() || folder.to_string_lossy().starts_with(r"\\") {
            return Err(format!("{} isn't a folder on this PC's own drives.", folder.display()));
        }
        if inside(folder, self.machines.store.root()) {
            return Err(format!(
                "{} is the service's own folder, or in it. Leave the place empty to keep a machine there.",
                folder.display()
            ));
        }
        // Asked as the user first, as for a share.
        let held = connection.may_place(folder)?;
        if !folder.is_dir() {
            return Err(format!("{} isn't a folder.", folder.display()));
        }
        // A machine's folder goes with all that's in it when the machine is moved or deleted.
        if self.machines.store.given_places().iter().any(|place| inside(folder, place)) {
            return Err(format!(
                "{} is a machine's own folder, or in it. Choose a folder outside of it.",
                folder.display()
            ));
        }
        // The folder as Windows has it, with its slashes the right way and its dots resolved.
        let place = std::path::absolute(folder).unwrap_or_else(|_| folder.to_owned()).join(name);
        if place.exists() {
            return Err(format!("{} is there already, so {name} isn't made in it.", place.display()));
        }
        Ok((place, held))
    }

    /// Makes `place`, the folder for the disks of the machine `name`, whose own folder is made,
    /// and gives the machine it.
    pub(super) fn make_place(&self, name: &str, place: &Path) -> Result<(), String> {
        self.work.private_folder(place)?;
        self.machines.store.locate(name, place).inspect_err(|_| {
            let _ = fs::remove_dir(place);
        })
    }

    /// `distro`'s installer, from the service's cache or downloaded into it now, and checked.
    fn fetch(&self, distro: Distro, sink: &dyn Sink) -> Result<PathBuf, String> {
        let net = self
            .work
            .net()
            .ok_or_else(|| format!("This service can't download {}'s installer.", distro.name()))?;
        let free = |folder: &Path| self.work.free_space(folder);
        crate::fetch::fetch(distro, &self.machines.store.images(), net, sink, &free)
    }

    /// Makes a new machine's disks, on a thread of its own, as it goes on if the window that asked
    /// closes. A machine that couldn't be made is deleted, folder and all, so its name is free again.
    pub(super) fn make(&self, machine: NewMachine) -> Result<(), String> {
        let name = machine.name.clone();
        let sink = self.machines.sink(&name);
        let store = &self.machines.store;
        let disk = store.disk(&name);
        let user = if machine.user.is_empty() { DEFAULT_USER.to_owned() } else { machine.user.clone() };
        // A distribution's installer is downloaded first, into the service's cache, and checked.
        let image = match machine.distro {
            Some(distro) => self.fetch(distro, sink.as_ref()),
            None => Ok(machine.image.clone()),
        };
        let card = machine.given_card();
        // One that is made without a card can be given this PC's default one later. It's kept by its name, as the
        // default can be another by then.
        let default_card = || self.cards().into_iter().find(|known| known.default);
        let room_for =
            if card == Card::None { default_card().map(|known| Card::Named(known.name)) } else { None };
        let prepare = |image: PathBuf| {
            let settings = PrepareSettings {
                size_gb: machine.size_gb,
                gpu: gpu_choice(&card),
                room_for: room_for.as_ref().map(gpu_choice),
                user,
                edition: machine.edition.trim().to_owned(),
                desktop: machine.desktop.map(|desktop| match desktop {
                    guesthouse_control::Desktop::Gnome => guesthouse_host_windows::machine::Desktop::Gnome,
                    guesthouse_control::Desktop::Plasma => guesthouse_host_windows::machine::Desktop::Plasma,
                    guesthouse_control::Desktop::Sway => guesthouse_host_windows::machine::Desktop::Sway,
                    guesthouse_control::Desktop::Hyprland => {
                        guesthouse_host_windows::machine::Desktop::Hyprland
                    }
                }),
                ..PrepareSettings::new(disk.clone(), image)
            };
            self.work.prepare(&settings, sink.as_ref())
        };
        let made = image.and_then(prepare).and_then(|()| keep_installer(store, &name, sink.as_ref()));
        // An Ubuntu guest's SSH port is chosen as it's made, so the app can say it from the start.
        let made = made.inspect(|()| {
            if let Some(said) = keep_port(&self.machines, &*self.work, &name).1 {
                self.work.log(&format!("{name}: {said}"));
            }
        });
        let made = made.and_then(|()| {
            // Only a Linux guest has a files disk, and which system the image holds is known by now.
            let is_linux = Record::load(&disk).is_ok_and(|record| record.guest == Guest::Linux);
            let settings = self.machines.lock().get_mut(&name).map(|entry| {
                if is_linux {
                    entry.settings.had_card = room_for.clone();
                }
                entry.settings.clone()
            });
            settings.map_or(Ok(()), |settings| store.save(&name, &settings))
        });
        match &made {
            Ok(()) => self.machines.tell(&name, Event::State(State::Off)),
            Err(error) => {
                self.machines.tell(&name, Event::Problem(error.clone()));
                self.machines.lock().remove(&name);
                if let Err(error) = store.remove(&name) {
                    // Nothing is watching the machine now, so this is the one place to say it.
                    eprintln!("The folder of a machine that couldn't be made was left: {error}");
                }
            }
        }
        *self.making.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
        made
    }
}
