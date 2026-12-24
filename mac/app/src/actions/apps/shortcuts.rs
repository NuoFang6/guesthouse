// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! The Mac's opt-in list lives outside the machine (and its imports and snapshots).
use super::{App, MachineEntry, bundle::Receipt, enabled, run, viewer};
use crate::actions::work;
use guesthouse_core::app_windows::shortcut_id;
use guesthouse_ui::TabId;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{self, ErrorKind, Read};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

const MAX_BYTES: u64 = 512 * 1024;
const MAX_ENTRIES: usize = 128;

#[derive(Serialize, Deserialize)]
struct List {
    machine: String,
    inode: u64,
    programs: BTreeMap<String, Receipt>,
}

fn location(support: &Path, id: &str) -> PathBuf {
    support.join(format!("osmose-{}.json", shortcut_id(id)))
}

impl List {
    fn read(support: &Path, id: &str) -> io::Result<Self> {
        let path = location(support, id);
        let inode = support.join("Machines").join(id).symlink_metadata()?.ino();
        let file =
            match File::options().read(true).custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK).open(path) {
                Err(e) if e.kind() == ErrorKind::NotFound => {
                    return Ok(Self { machine: id.to_owned(), inode, programs: BTreeMap::new() });
                }
                result => result?,
            };
        if !file.metadata()?.is_file() {
            return Err(ErrorKind::InvalidData.into());
        }
        let mut bytes = vec![];
        file.take(MAX_BYTES + 1).read_to_end(&mut bytes)?;
        if bytes.len() as u64 > MAX_BYTES {
            return Err(ErrorKind::InvalidData.into());
        }
        let saved: Self = serde_json::from_slice(&bytes)?;
        if saved.machine != id
            || saved.inode != inode
            || saved.programs.len() > MAX_ENTRIES
            || !saved.programs.keys().all(|key| viewer::program_key(key))
        {
            return Err(io::Error::other("These Mac shortcuts no longer match the machine."));
        }
        Ok(saved)
    }

    fn save(&self, support: &Path) -> io::Result<()> {
        let path = location(support, &self.machine);
        if self.programs.is_empty() {
            return match fs::remove_file(path) {
                Err(e) if e.kind() == ErrorKind::NotFound => Ok(()),
                result => result,
            };
        }
        let mut tmp = tempfile::NamedTempFile::new_in(support)?;
        serde_json::to_writer(&mut tmp, &self)?;
        if tmp.as_file().metadata()?.len() > MAX_BYTES {
            return Err(io::Error::other("The shortcut list is full."));
        }
        tmp.persist(path)?;
        Ok(())
    }

    fn change(
        &mut self,
        support: &Path,
        root: &Path,
        key: String,
        add: Option<(String, String)>,
        run: &Path,
        register: bool,
    ) -> io::Result<String> {
        let id = &self.machine;
        if let Some((name, target)) = add {
            if self.programs.contains_key(&key) || self.programs.len() >= MAX_ENTRIES {
                return Err(io::Error::other("This shortcut already exists or the list is full."));
            }
            let icon = viewer::recent_icon(run, &target, &name);
            let (receipt, has_icon) = Receipt::install(root, id, &key, &name, icon.as_deref())?;
            self.programs.insert(key, receipt.clone());
            if let Err(e) = self.save(support) {
                receipt.remove(root, id)?;
                return Err(e);
            }
            if register && !receipt.register(root, id) {
                return Ok("Added to Mac Applications. Open the shortcut in Finder to register it.".into());
            }
            Ok(if has_icon { "Added to Mac Applications." } else {
                "Added to Mac Applications. To include its Windows icon, open the program once and add it again."
            }.into())
        } else {
            if let Some(item) = self.programs.remove(&key) {
                remove(item, root, id)?;
                self.save(support)?;
            }
            Ok("Removed from Mac Applications.".into())
        }
    }
}

fn remove(item: Receipt, root: &Path, id: &str) -> io::Result<()> {
    match item.remove(root, id) {
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(()),
        result => result,
    }
}

fn root(app: &App) -> io::Result<PathBuf> {
    // A test library must never publish to the login user's Applications folder.
    if app.custom_support_dir {
        return app.support_dir.canonicalize();
    }
    std::env::home_dir().ok_or_else(|| io::Error::other("Cannot find the home folder."))
}

pub(super) fn choices(app: &App, id: &str) -> BTreeMap<String, String> {
    List::read(&app.support_dir, id)
        .map(|list| list.programs.into_iter().map(|(key, item)| (key, item.name)).collect())
        .unwrap_or_default()
}

pub fn change(app: &mut App, entry: &MachineEntry, machine: String, key: String, add: bool) {
    if !enabled(entry) || entry.machine.id != machine || !viewer::program_key(&key) {
        return;
    }
    let program = if add {
        let program = match key.strip_prefix("menu:") {
            Some(id) => app
                .areas
                .apps
                .pages
                .get(&machine)
                .and_then(|p| p.programs.iter().find(|p| p.id == id))
                .map(|p| (p.name.clone(), p.target.clone())),
            None => super::BUILTINS
                .iter()
                .find(|(k, _)| *k == key)
                .map(|(_, name)| (name.to_string(), key.clone())),
        };
        if program.is_none() {
            app.set_toast("Refresh the Windows Start menu before adding this shortcut.", true);
            return;
        }
        program
    } else {
        None
    };
    let support = app.support_dir.clone();
    let register = !app.custom_support_dir;
    let root = root(app);
    let run = run(app, &machine);
    work::run(
        app,
        work::Key::Machine(machine.clone()),
        work::Kind::MacShortcut,
        move || {
            let mut list = List::read(&support, &machine)?;
            list.change(&support, &root?, key, program, &run, register)
        },
        |app, result| match result {
            Ok(message) => app.set_toast(message, false),
            Err(e) => app.set_toast(format!("Could not change the Mac shortcut. {e}"), true),
        },
    );
}

// Read the receipt before the machine moves to the Trash. A failed move changes nothing.
pub fn cleanup(app: &App, id: &str) -> impl FnOnce(&mut App) + use<> {
    let list = List::read(&app.support_dir, id);
    move |app| {
        let result = list.and_then(|mut list| {
            if list.programs.is_empty() {
                return Ok(());
            }
            let root = root(app)?;
            let mut problem = None;
            for item in std::mem::take(&mut list.programs).into_values() {
                if let Err(e) = remove(item, &root, &list.machine) {
                    problem = Some(e);
                }
            }
            // Revoke the grant even when a shortcut was manually moved or replaced.
            list.save(&app.support_dir)?;
            problem.map_or(Ok(()), Err)
        });
        if let Err(e) = result {
            app.set_toast(format!("Could not remove all Mac shortcuts. {e}"), true);
        }
    }
}

pub fn launch(app: &mut App, machine: String, program: String) {
    let Some(entry) = app.machines.iter().find(|e| shortcut_id(&e.machine.id) == machine).cloned() else {
        app.set_toast(
            "This Windows machine is no longer in Guesthouse. Remove the shortcut from Applications.",
            true,
        );
        return;
    };
    let id = &entry.machine.id;
    if !enabled(&entry) {
        app.set_toast("Osmose is turned off for this machine.", true);
        return;
    }
    let Some(key) = List::read(&app.support_dir, id)
        .ok()
        .and_then(|list| list.programs.into_keys().find(|k| shortcut_id(k) == program))
    else {
        app.set_toast("This Windows program is no longer in Mac Applications. Add it again in Osmose.", true);
        return;
    };
    app.show_machine(id);
    app.tab = TabId::Apps;
    if entry.is_busy() && !entry.is_running() && !matches!(entry.state.as_str(), "starting" | "paused") {
        app.set_toast("Wait until Windows is running or resume the machine, then try again.", true);
        return;
    }
    super::open(app, &entry, key);
}
