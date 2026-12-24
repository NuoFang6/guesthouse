//! The folders of this PC that a machine shares. The VMM opens no file of a user's, so another program serves them
//! to the guest through it (`guesthouse-folders`). It's there twice, each in a jail of its own: one that the guest
//! talks to, in a container, and one that opens the files for it, with the rights of the user who starts the machine
//! and never with the system's.

use crate::events::{Event, Sink};
use crate::machine::Guest;
use crate::native_vmm::{HeldShares, share_port};
use crate::settings::{BootSettings, Share};
use guesthouse_folders::windows::name_ends;
use guesthouse_folders::windows::start::{Programs, Started, start};
use guesthouse_folders::windows::tree::Folder;
use guesthouse_jail::windows::User;
use guesthouse_tpm::log::pass_on;
use std::fs::File;
use std::io;
use std::os::windows::io::{AsHandle, OwnedHandle};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::thread;

pub(super) struct Shares {
    program: PathBuf,
    port: u32,
    folders: Vec<(Share, OwnedHandle)>,
    user: Option<OwnedHandle>,
}

impl Shares {
    /// Those of the machine's that are held, if there are any, and what there is to say of the others. The machine
    /// starts without those, as on Hyper-V.
    pub(super) fn of(
        settings: &BootSettings,
        held: &HeldShares,
        program: &Path,
        guest: Guest,
    ) -> (Option<Self>, Vec<Event>) {
        let (mut folders, mut told) = (Vec::new(), Vec::new());
        for (number, share) in settings.shares.iter().enumerate() {
            let folder = held.folders.get(number).and_then(|held| held.downcast_ref::<File>());
            // By its path alone it could be another folder than the one that the user may share.
            let copy = folder.ok_or_else(|| io::Error::other("nobody holds it")).and_then(File::try_clone);
            match copy {
                Ok(folder) => folders.push((share.clone(), folder.into())),
                Err(error) => told.push(Event::Problem(format!(
                    "This boot doesn't share {}: {error}",
                    share.folder.display()
                ))),
            }
        }
        if folders.is_empty() {
            return (None, told);
        }
        let user = held.user.as_ref().and_then(|user| user.downcast_ref::<OwnedHandle>());
        let user = match user.map(OwnedHandle::try_clone).transpose() {
            Ok(user) => user,
            Err(error) => {
                told.push(Event::Problem(format!("This boot shares no folders: {error}")));
                return (None, told);
            }
        };
        (Some(Self { program: program.to_owned(), port: share_port(guest), folders, user }), told)
    }

    pub(super) fn list(&self) -> Vec<Share> {
        self.folders.iter().map(|(share, _)| share.clone()).collect()
    }

    #[allow(clippy::disallowed_methods)] // the host's own program
    pub(super) fn has_program(&self) -> Result<(), String> {
        if self.program.is_file() {
            Ok(())
        } else {
            Err(format!(
                "What serves shared folders isn't installed: there is no {}.",
                self.program.display()
            ))
        }
    }

    /// Starts both for one start of the VMM of `machine`, which inherits the handles and is told the words.
    pub(super) fn start(
        &self,
        machine: u128,
        sink: &Arc<dyn Sink>,
    ) -> io::Result<(Programs, Vec<OwnedHandle>, [String; 4])> {
        let folders = self.folders.iter().map(|(share, root)| {
            Ok(Folder { name: share.name(), read_only: share.read_only, root: root.try_clone()? })
        });
        // Without a token that is whoever runs this, whom the jail refuses if it's one of the system's accounts.
        let user = self.user.as_ref().map_or(User::Own, |token| User::Of(token.as_handle()));
        let folders = folders.collect::<io::Result<_>>()?;
        let Started { programs, ends, log } = start(&self.program, user, machine, folders)?;
        let sink = Arc::clone(sink);
        thread::spawn(move || pass_on(log, |line| sink.note(line)));
        let (option, handles) = name_ends(ends);
        let words = ["--share-port".to_owned(), self.port.to_string(), "--share-handles".to_owned(), option];
        Ok((programs, handles, words))
    }
}
