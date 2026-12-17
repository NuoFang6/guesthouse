//! A normal ZIP, with the plugin at its root or in one folder. The host
//! reviews the same private snapshot that it copies after approval.
use crate::{
    FOLDER_BYTES_MOST, FOLDER_FILES_MOST, Failure, MANIFEST_FILE, Manifest, Result, Run, folder_sha256,
};
use std::collections::BTreeSet;
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use tempfile::TempDir;
use zip::ZipArchive;

#[derive(Debug)]
pub struct Package {
    _temp: TempDir,
    folder: PathBuf,
    pub manifest: Manifest,
    pub sha256: String,
}

impl Package {
    pub fn folder(&self) -> &Path {
        &self.folder
    }
}

fn bad_zip(_: zip::result::ZipError) -> Failure {
    Failure::new("Cannot read this ZIP. Use a normal ZIP with Deflate or Store, without a password.")
}

fn safe_name(name: &str, directory: bool) -> Result<&str> {
    let name = if directory { name.strip_suffix('/').unwrap_or(name) } else { name };
    if name.is_empty()
        || name.len() > 1024
        || name.chars().any(|c| c.is_control() || c == ':' || c == '\\')
        || name.split('/').count() > 17
        || name.split('/').any(|part| matches!(part, "" | "." | "..") || part.ends_with([' ', '.']))
    {
        return Err(Failure::new("The ZIP has an unsafe name. Only relative plugin paths are allowed."));
    }
    Ok(name)
}

/// Read into a private staging folder. Nothing runs or replaces an installed
/// version until the user agrees. The original download can change or vanish.
pub fn open(path: &Path) -> Result<Package> {
    // A file picker may hand us a link. Check its target before opening and the actual
    // handle before parsing. Links inside the package are never accepted.
    let valid = |meta: fs::Metadata| meta.is_file() && meta.len() <= FOLDER_BYTES_MOST + (8 << 20);
    let invalid = || Failure::new("Choose a regular plugin ZIP file of at most 520 MiB.");
    if !valid(fs::metadata(path)?) {
        return Err(invalid());
    }
    let input = File::open(path)?;
    if !valid(input.metadata()?) {
        return Err(invalid());
    }
    let mut archive = ZipArchive::new(input).map_err(bad_zip)?;
    if archive.len() > FOLDER_FILES_MOST * 2
        || archive.decompressed_size().is_none_or(|n| n > u128::from(FOLDER_BYTES_MOST))
        || archive.has_overlapping_entries().map_err(bad_zip)?
    {
        return Err(Failure::new("The ZIP has overlapping entries or exceeds the plugin size limits."));
    }
    let temp = tempfile::tempdir()?;
    let mut paths = BTreeSet::new();
    let mut manifest = None;
    let mut files = 0;
    let mut left = FOLDER_BYTES_MOST;
    for index in 0..archive.len() {
        let mut entry = archive.by_index(index).map_err(bad_zip)?;
        let directory = entry.is_dir();
        let mode = entry.unix_mode().unwrap_or_default();
        if entry.encrypted()
            || entry.is_symlink()
            || !matches!(mode & 0o170000, 0 | 0o040000 | 0o100000)
            || !matches!(
                entry.compression(),
                zip::CompressionMethod::Deflated | zip::CompressionMethod::Stored
            )
        {
            return Err(Failure::new("Use only plain files and folders, with Deflate or Store."));
        }
        let raw = entry.name().map_err(bad_zip)?;
        let name = safe_name(&raw, directory)?;
        if !paths.insert(name.to_lowercase()) {
            return Err(Failure::new("The ZIP has a repeated path."));
        }
        if directory {
            continue;
        }
        files += 1;
        if files > FOLDER_FILES_MOST || entry.size() > left {
            return Err(Failure::new("A plugin may contain up to 4096 files and 512 MiB."));
        }
        let dest = temp.path().join(name);
        if dest.file_name().is_some_and(|p| p == MANIFEST_FILE)
            && (name.split('/').count() > 2
                || manifest.replace(dest.clone()).is_some()
                || entry.size() > crate::shelf::MANIFEST_BYTES_MOST)
        {
            return Err(Failure::new(
                "Include one plugin.toml at the top of the ZIP or inside a single folder.",
            ));
        }
        if let Some(parent) = dest.parent() {
            fs::create_dir_all(parent)?;
        }
        let mut out = File::create_new(&dest)?;
        let size = entry.size();
        if io::copy(&mut entry.by_ref().take(size + 1), &mut out)? != size {
            return Err(Failure::new("A ZIP entry has an unexpected size."));
        }
        left -= size;
        #[cfg(unix)]
        if mode & 0o111 != 0 {
            use std::os::unix::fs::PermissionsExt;
            out.set_permissions(fs::Permissions::from_mode(0o700))?;
        }
    }
    let file = manifest.ok_or_else(|| Failure::new("The ZIP is missing plugin.toml."))?;
    let folder = file.parent().ok_or_else(|| Failure::new("Missing plugin folder."))?.to_owned();
    if folder != temp.path() && fs::read_dir(temp.path())?.count() != 1 {
        return Err(Failure::new("Include just one plugin folder per ZIP."));
    }
    let manifest = crate::shelf::read_manifest(&folder)?;
    if let Run::Program(program) = manifest.run() {
        let executable = folder.join(program);
        if !executable.is_file() {
            return Err(Failure::new("The program named by run is missing from the ZIP."));
        }
        // File managers on Windows do not store executable permission bits.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(executable, fs::Permissions::from_mode(0o700))?;
        }
    }
    if let Some(windows) = &manifest.guest.windows {
        windows.check_files(&folder)?;
    }
    let sha256 = folder_sha256(&folder)?;
    Ok(Package { _temp: temp, folder, manifest, sha256 })
}
