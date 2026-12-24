//! The folders of this PC that a machine shares: which may be shared, and which of them a start holds.

use super::*;

impl<W: Work> Service<W> {
    /// The folders that a start of `name` shares, held open, and the user's token that they were opened with.
    ///
    /// Each share is checked again at every start, as whoever is starting the machine, and held
    /// open while it runs: what was checked when it was chosen could have been put in a link's
    /// place since, and the boot gives the folder to the machine as the system. One refused
    /// leaves only itself out, and its slot empty, so the others keep their names in the guest.
    pub(super) fn hold_shares(
        &self,
        name: &str,
        settings: &Settings,
        connection: &mut dyn Connection,
    ) -> (HeldShares, Vec<host_settings::Share>) {
        let (mut held, mut shares) = (HeldShares::default(), Vec::new());
        if settings.shares.is_empty() {
            return (held, shares);
        }
        // Guesthouse's own VMM has them opened with the rights of whoever starts the machine, and the machine is
        // its owner's.
        let is_owner = settings.owner.as_deref() == Some(connection.asker().user.as_str());
        if settings.vmm_backend == VmmBackend::Native && !is_owner {
            let words = "This boot shares no folders: only the machine's owner shares them, and somebody else \
                         started it.";
            self.machines.tell(name, Event::Problem(words.into()));
            return (held, shares);
        }
        for (slot, share) in settings.shares.iter().enumerate() {
            match share_refusal(share, connection) {
                Ok(folder) => {
                    held.folders.push(folder);
                    shares.push(host_settings::Share {
                        folder: share.folder.clone(),
                        read_only: share.read_only,
                        slot,
                    });
                }
                Err(reason) => self.machines.tell(
                    name,
                    Event::Problem(format!("This boot doesn't share {}: {reason}", share.folder.display())),
                ),
            }
        }
        if !shares.is_empty() {
            held.user = connection.user();
        }
        (held, shares)
    }
}

/// Why `share` can't be shared, if it can't: a folder on this PC's own drives, which the user asking
/// may read, write unless it's read-only, and give others into.
pub(super) fn share_refusal(share: &Share, connection: &mut dyn Connection) -> Result<Held, String> {
    let folder = &share.folder;
    if !folder.is_absolute() || folder.to_string_lossy().starts_with(r"\\") {
        return Err(format!("{} isn't a folder on this PC's own drives.", folder.display()));
    }
    // Asked as the user first, as for an image.
    let held = connection.may_share(folder, share.read_only)?;
    if !folder.is_dir() {
        return Err(format!("{} isn't a folder.", folder.display()));
    }
    Ok(held)
}
