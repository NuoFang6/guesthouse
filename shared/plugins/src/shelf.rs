//! Where plugins are found: the ones that come with the app, and the user's own, each a folder named
//! for its plugin's id with a `plugin.toml` in it. A folder that isn't a plugin is listed as a problem
//! with its name, and never stops the others. A plugin of the user's takes the place of the app's of the
//! same id, so a newer copy can be added over the one the app brings. Where the two folders are is the
//! host's.

use crate::failure::{Failure, Result};
use crate::folder::copy_folder;
use crate::manifest::{MANIFEST_FILE, Manifest};
use crate::shape::{id_problem, shown};
use serde::{Deserialize, Serialize};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

/// A manifest bigger than this isn't read to find out it is too big.
pub(crate) const MANIFEST_BYTES_MOST: u64 = crate::manifest::FILE_LONGEST as u64;
const MOST_PLUGINS: usize = 200;
/// Beside a plugin being added: its copy as it is made, and the copy it replaces as it goes.
const NEW_PREFIX: &str = ".new-";
const OLD_PREFIX: &str = ".old-";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Source {
    /// Comes with the app.
    App,
    /// The user's own, added from a folder.
    Yours,
}

impl Source {
    pub fn word(self) -> &'static str {
        match self {
            Self::App => "app",
            Self::Yours => "yours",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub source: Source,
    pub folder: PathBuf,
    pub manifest: Manifest,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Listing {
    /// In the order of their ids.
    pub entries: Vec<Entry>,
    /// Folders that were not plugins, each said with its name.
    pub problems: Vec<String>,
}

impl Listing {
    pub fn find(&self, id: &str) -> Option<&Entry> {
        self.entries.iter().find(|entry| entry.manifest.id == id)
    }
}

/// Every plugin there is: `shipped` holds the ones that come with the app, and `yours` the user's own.
pub fn list(shipped: &Path, yours: &Path) -> Listing {
    let mut listing = Listing::default();
    read_folder(yours, Source::Yours, &mut listing);
    let mut app = Listing::default();
    read_folder(shipped, Source::App, &mut app);
    let taken = |entry: &Entry| listing.find(&entry.manifest.id).is_some();
    let app_entries: Vec<Entry> = app.entries.into_iter().filter(|entry| !taken(entry)).collect();
    listing.entries.extend(app_entries);
    listing.problems.extend(app.problems);
    listing.entries.sort_by(|one, other| one.manifest.id.cmp(&other.manifest.id));
    listing
}

fn read_folder(folder: &Path, source: Source, into: &mut Listing) {
    let Ok(read) = fs::read_dir(folder) else { return };
    let mut folders: Vec<PathBuf> = read
        .flatten()
        .filter(|entry| !entry.file_name().to_string_lossy().starts_with('.'))
        .map(|entry| entry.path())
        .filter(|path| fs::symlink_metadata(path).is_ok_and(|found| found.is_dir()))
        .collect();
    folders.sort();
    for folder in folders.into_iter().take(MOST_PLUGINS) {
        let name = folder.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
        match read_plugin(&folder) {
            Ok(manifest) => into.entries.push(Entry { source, folder, manifest }),
            Err(failure) => into.problems.push(format!("{}/{}: {failure}", source.word(), shown(&name))),
        }
    }
}

/// A source folder can have any name. Check the file before reading and bound a growing file too.
pub(crate) fn read_manifest(folder: &Path) -> Result<Manifest> {
    let file = folder.join(MANIFEST_FILE);
    let found = fs::symlink_metadata(&file)
        .map_err(|_| Failure(format!("There is no {MANIFEST_FILE} in the folder.")))?;
    if !found.is_file() || found.len() > MANIFEST_BYTES_MOST {
        return Err(Failure(format!("Its {MANIFEST_FILE} is not a plugin's manifest.")));
    }
    let mut text = String::new();
    fs::File::open(file)?
        .take(MANIFEST_BYTES_MOST + 1)
        .read_to_string(&mut text)
        .map_err(|_| Failure(format!("Its {MANIFEST_FILE} is not text.")))?;
    Manifest::parse(&text)
}

/// The manifest of the plugin in `folder`, which must be named for its id.
pub fn read_plugin(folder: &Path) -> Result<Manifest> {
    let manifest = read_manifest(folder)?;
    let name = folder.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
    if name != manifest.id {
        return Err(Failure(format!(
            "The folder is called {}, and its plugin's id is {}. A plugin's folder has its id for a name.",
            shown(&name),
            manifest.id
        )));
    }
    Ok(manifest)
}

/// Copies the plugin in `from` to the user's plugins in `yours`, in a folder named for its id, in place
/// of an earlier copy of the same id. Its manifest and every file are checked before anything changes,
/// each file of its Windows payload against the SHA-256 the manifest gives it too, and the earlier copy
/// stays until the new one is whole. `from` may have any name.
pub fn install(from: &Path, yours: &Path) -> Result<Entry> {
    if !fs::symlink_metadata(from).is_ok_and(|found| found.is_dir()) {
        return Err(Failure::new("A plugin is added from its folder, the one with its plugin.toml in it."));
    }
    let manifest = read_manifest(from)?;
    if let Some(windows) = &manifest.guest.windows {
        windows.check_files(from)?;
    }
    let target = yours.join(&manifest.id);
    if same_folder(from, &target) {
        return Err(Failure(format!("{} is already one of your plugins.", manifest.name)));
    }
    fs::create_dir_all(yours)?;
    let new = yours.join(format!("{NEW_PREFIX}{}", manifest.id));
    let old = yours.join(format!("{OLD_PREFIX}{}", manifest.id));
    let _ = fs::remove_dir_all(&new);
    let _ = fs::remove_dir_all(&old);
    if let Err(failure) = copy_folder(from, &new) {
        let _ = fs::remove_dir_all(&new);
        return Err(failure);
    }
    let replacing = target.exists();
    if replacing {
        fs::rename(&target, &old)?;
    }
    if let Err(error) = fs::rename(&new, &target) {
        if replacing {
            let _ = fs::rename(&old, &target);
        }
        let _ = fs::remove_dir_all(&new);
        return Err(error.into());
    }
    let _ = fs::remove_dir_all(&old);
    Ok(Entry { source: Source::Yours, folder: target, manifest })
}

fn same_folder(one: &Path, other: &Path) -> bool {
    matches!((one.canonicalize(), other.canonicalize()), (Ok(one), Ok(other)) if one == other)
}

/// Deletes the user's copy of a plugin. One that comes with the app can't be deleted.
pub fn remove(yours: &Path, id: &str) -> Result<()> {
    if let Some(problem) = id_problem(id) {
        return Err(Failure(problem));
    }
    let folder = yours.join(id);
    if !fs::symlink_metadata(&folder).is_ok_and(|found| found.is_dir()) {
        return Err(Failure(format!("{id} is not one of your plugins.")));
    }
    Ok(fs::remove_dir_all(folder)?)
}
