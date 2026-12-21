// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.0
//! Windows media for the Mac sheet. Only a link deliberately pasted by the person reaches the
//! network. Never store that link. The installer receives a local path and the approved SHA-256.

mod http;
#[cfg(test)]
mod tests;

use crate::install::fetch::{free_bytes, gigabytes};
use sha2::{Digest, Sha256};
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

// From "Verify your download" on https://www.microsoft.com/en-us/software-download/windows11arm64
// on 2026-12-15. Keep older media identifiable when adding the next release.
const RELEASE: &str = include_str!("get/26H2.tsv");

fn languages() -> impl Iterator<Item = (&'static str, &'static str, &'static str)> {
    RELEASE.lines().filter_map(|line| {
        let (tag, rest) = line.split_once('\t')?;
        let (sum, name) = rest.split_once('\t')?;
        Some((tag, sum, name))
    })
}

/// The language to suggest on Microsoft's page. Only the visitor confirms the product language.
pub fn suggested_language(preferred: &[String]) -> &'static str {
    for tag in preferred {
        let tag = tag.replace('_', "-").to_ascii_lowercase();
        let base = tag.split('-').next().unwrap_or_default();
        let wanted = match base {
            "zh" if tag.contains("hant") || tag.ends_with("-hk") || tag.ends_with("-mo") => "zh-tw",
            "no" | "nn" => "nb-no",
            "en" if matches!(tag.as_str(), "en-au" | "en-nz" | "en-ie" | "en-in") => "en-gb",
            "es" if tag == "es-419" => "es-mx",
            "fr" if tag != "fr-ca" => "fr-fr",
            "pt" if tag != "pt-br" => "pt-pt",
            _ => &tag,
        };
        if let Some((_, _, name)) = languages()
            .find(|(t, ..)| t.eq_ignore_ascii_case(wanted))
            .or_else(|| languages().find(|(t, ..)| t.split_once('-').unwrap().0 == base))
        {
            return name;
        }
    }
    "English"
}

pub fn microsoft_language(sha256: &str) -> Option<&'static str> {
    languages().find(|(_, sum, _)| sum.eq_ignore_ascii_case(sha256)).map(|(_, _, name)| name)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Progress {
    Download(u64, u64),
    Verify(u64, u64),
}

type Report<'a> = &'a mut dyn FnMut(Progress) -> bool;
const STOPPED: &str = "Stopped. Paste the link again to resume the download.";
const CHANGED: &str = "The Windows ISO changed. Choose it again and check its SHA-256.";
const INTERRUPTED: &str =
    "Windows download interrupted. Check your connection and paste the link again to resume.";
const PAGE_CHANGED: &str = "Microsoft may have changed its download page. Open it again or download in your browser and choose an ISO.";
const EXPIRED: &str =
    "The Windows link may have expired. Get a new link from Microsoft (valid for 24 hours).";

fn io_error(e: std::io::Error) -> String {
    format!("Cannot read or save the Windows ISO. {e}")
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn same_file(a: &fs::Metadata, b: &fs::Metadata) -> bool {
    a.is_file()
        && b.is_file()
        && a.dev() == b.dev()
        && a.ino() == b.ino()
        && a.len() == b.len()
        && a.ctime() == b.ctime()
        && a.ctime_nsec() == b.ctime_nsec()
        && a.mtime() == b.mtime()
        && a.mtime_nsec() == b.mtime_nsec()
}

/// Hash the selected bytes, checking for a file still being written or replaced under us.
fn digest(path: &Path, progress: Report<'_>) -> Result<String, String> {
    let mut file = File::options()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .map_err(io_error)?;
    let before = file.metadata().map_err(io_error)?;
    let total = before.len();
    if !before.is_file() || total == 0 {
        return Err(CHANGED.into());
    }
    let mut hash = Sha256::new();
    let mut buffer = vec![0; 1024 * 1024];
    let mut done = 0;
    while done < total {
        if !progress(Progress::Verify(done, total)) {
            return Err(STOPPED.into());
        }
        let count = file.read(&mut buffer).map_err(io_error)?;
        if count == 0 {
            return Err(CHANGED.into());
        }
        hash.update(&buffer[..count]);
        done += count as u64;
    }
    if done != total || !same_file(&before, &fs::symlink_metadata(path).map_err(io_error)?) {
        return Err(CHANGED.into());
    }
    Ok(hex(&hash.finalize()))
}

pub fn selected(path: &Path, progress: Report<'_>) -> Result<String, String> {
    super::check_installer(path)?;
    digest(path, progress)
}

pub fn recheck(path: &Path, approved: &str, progress: Report<'_>) -> Result<(), String> {
    if digest(path, progress)? != approved {
        return Err(CHANGED.into());
    }
    Ok(())
}

pub fn download(downloads: &Path, link: &str, progress: Report<'_>) -> Result<(PathBuf, String), String> {
    let site = http::Site::default();
    acquire(&site, downloads, link.trim(), progress, free_bytes, |sum| microsoft_language(sum).is_some())
}

fn room(total: u64, have: u64, free: Option<u64>) -> Result<(), String> {
    let free = free.ok_or("Cannot check free space for Windows on this Mac.")?;
    let need = total - have + 256 * 1024 * 1024;
    if need > free {
        return Err(format!(
            "Not enough space for Windows ({}). Free at least {} more and retry.",
            gigabytes(total),
            gigabytes((need - free).div_ceil(100_000_000) * 100_000_000)
        ));
    }
    Ok(())
}

fn acquire(
    site: &http::Site,
    downloads: &Path,
    link: &str,
    progress: Report<'_>,
    available: fn(&Path) -> Option<u64>,
    known: impl Fn(&str) -> bool,
) -> Result<(PathBuf, String), String> {
    site.validate(link)?;
    let folder = downloads.join("Windows");
    fs::DirBuilder::new().recursive(true).mode(0o700).create(&folder).map_err(io_error)?;
    // SAFETY: geteuid has no preconditions.
    let uid = unsafe { libc::geteuid() };
    for dir in [downloads, &folder] {
        let meta = fs::symlink_metadata(dir).map_err(io_error)?;
        if !meta.is_dir() || meta.mode() & 0o022 != 0 || meta.uid() != uid {
            return Err("Cannot use this Windows download folder. Check its permissions.".into());
        }
    }
    // Never use a server-supplied filename or query string. A new signed link for the same
    // path can finish a partial transfer. Only a known full-file hash can promote it.
    let key = hex(&Sha256::digest(link.split('?').next().unwrap().as_bytes()));
    let part = folder.join(format!("{key}.part"));
    let file = folder.join(format!("{key}.iso"));
    let head = site.head(link)?;
    let total = head.length.ok_or(PAGE_CHANGED)?;
    if file.exists() && fs::symlink_metadata(&file).map_err(io_error)?.len() == total {
        let sum = digest(&file, progress)?;
        if known(&sum) {
            return Ok((file, sum));
        }
    }
    let mut out = OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(&part)
        .map_err(io_error)?;
    let meta = out.metadata().map_err(io_error)?;
    if !meta.is_file() || meta.nlink() != 1 || meta.mode() & 0o077 != 0 || out.try_lock().is_err() {
        return Err("Cannot resume this download. Check for another Windows download in progress.".into());
    }
    let mut have = meta.len();
    if have >= total || !head.ranges {
        have = 0;
    }
    room(total, have, available(&folder))?;
    if !progress(Progress::Download(have, total)) {
        return Err(STOPPED.into());
    }
    out.set_len(have).map_err(io_error)?;
    site.get(link, have, total, |reader, from| {
        if from != have {
            // A server can advertise byte ranges but still return the entire image.
            room(total, 0, available(&folder))?;
            out.set_len(0).map_err(io_error)?;
        }
        let mut done = from;
        let mut buf = vec![0; 256 * 1024];
        loop {
            let count = reader.read(&mut buf).map_err(|_| INTERRUPTED)?;
            if count == 0 {
                break;
            }
            done += count as u64;
            if done > total {
                return Err(PAGE_CHANGED.into());
            }
            out.write_all(&buf[..count]).map_err(io_error)?;
            if !progress(Progress::Download(done, total)) {
                return Err(STOPPED.into());
            }
        }
        if done != total {
            return Err(INTERRUPTED.into());
        }
        Ok(())
    })?;
    let saved = out.metadata().map_err(io_error)?;
    if saved.len() != total || !same_file(&saved, &fs::symlink_metadata(&part).map_err(io_error)?) {
        return Err(CHANGED.into());
    }
    let sum = digest(&part, progress)?;
    if !known(&sum) {
        fs::remove_file(&part).map_err(io_error)?;
        return Err(format!(
            "SHA-256 {sum} matches no known Microsoft Windows 11 ARM64 ISO. The download was discarded. Check Microsoft’s page or choose your own ISO."
        ));
    }
    if !same_file(&saved, &fs::symlink_metadata(&part).map_err(io_error)?) {
        return Err(CHANGED.into());
    }
    fs::rename(part, &file).map_err(io_error)?;
    Ok((file, sum))
}
