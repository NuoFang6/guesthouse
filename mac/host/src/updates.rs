// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.0
//! Whether a newer Guesthouse for the Mac is out, on the shared check (`guesthouse-update-check`,
//! which the Linux and Windows hosts use): a release publishes a small file, the file says the
//! newest version, and the shared code decides what that means for the running one. This only
//! looks and says. It does not download or install anything.
//!
//! The Mac's file is `guesthouse-macos-latest.json` beside the Windows host's at the owner's file
//! site, in the shared format (`{"version": "0.2.0", "notes": "<release page>"}`). Until a Mac
//! release publishes it the file is not there, and the check says it cannot tell.

use guesthouse_update_check::{Found, LONGEST, found, parse};
use serde::Deserialize;
use serde_json::json;
use std::process::Stdio;

/// Where a Mac release publishes the file.
pub const LATEST_URL: &str = "https://files.ruxn.com/p/guesthouse/guesthouse-macos-latest.json";
/// Base URL for stable `.dmg` artifacts when the manifest omits an explicit `url`.
pub const STABLE_BASE_URL: &str = "https://files.ruxn.com/p/guesthouse/";
/// Where the nightly build publishes its file: the same shape (`version`, and more that the shared
/// check ignores: `commit`, `date`, `file`, `size`, `sha256`, `minimum_macos`). Its version is the
/// release's major and minor and the date as the patch (0.1.20261128), so a nightly is newer than
/// the release it follows and older than the next one.
pub const NIGHTLY_URL: &str = "https://files.ruxn.com/p/guesthouse-nightly/guesthouse-macos-nightly.json";
/// Base URL for nightly `.dmg` artifacts when the manifest omits an explicit `url`.
pub const NIGHTLY_BASE_URL: &str = "https://files.ruxn.com/p/guesthouse-nightly/";
/// Where to go when the file names no release page.
pub const WEBSITE: &str = "https://guesthouse.ruxn.com";
const FETCH_SECONDS: &str = "20";
/// The system's own curl, by its full path: a `curl` earlier in `PATH` must not fetch what the
/// app then installs.
pub(crate) const CURL: &str = "/usr/bin/curl";
const MAX_FILENAME_LEN: usize = 200;

/// Verified download metadata parsed from a stable or nightly Mac release manifest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DownloadInfo {
    pub version: String,
    pub file: String,
    pub url: String,
    pub sha256: String,
    pub size: Option<u64>,
    pub minimum_macos: Option<String>,
}

#[derive(Deserialize)]
struct ManifestDownloadFields {
    file: Option<String>,
    url: Option<String>,
    sha256: Option<String>,
    size: Option<u64>,
    minimum_macos: Option<String>,
}

fn is_safe_dmg_filename(file: &str) -> bool {
    !file.is_empty()
        && file.len() <= MAX_FILENAME_LEN
        && file.ends_with(".dmg")
        && !file.contains('/')
        && !file.contains('\\')
        && !file.contains("..")
        && !file.chars().any(|c| c.is_whitespace() || c.is_control())
}

fn is_trusted_download_url(url: &str) -> bool {
    if url.is_empty() || url.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return false;
    }
    url.starts_with(STABLE_BASE_URL)
        || url.starts_with(NIGHTLY_BASE_URL)
        || url.starts_with("https://github.com/ruxnlabs/guesthouse/releases/")
}

/// Parses and validates `.dmg` download metadata from `latest_file`.
pub fn parse_download(latest_file: &str, nightly: bool) -> Option<DownloadInfo> {
    let latest = parse(latest_file)?;
    let fields: ManifestDownloadFields = serde_json::from_str(latest_file).ok()?;
    let file = fields.file?.trim().to_owned();
    if !is_safe_dmg_filename(&file) {
        return None;
    }
    let sha256_raw = fields.sha256?;
    let sha256 = sha256_raw.trim().to_ascii_lowercase();
    if sha256.len() != 64 || !sha256.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let url = match fields.url.map(|u| u.trim().to_owned()).filter(|u| !u.is_empty()) {
        Some(explicit) if is_trusted_download_url(&explicit) => explicit,
        Some(_) => return None,
        None => {
            let base = if nightly { NIGHTLY_BASE_URL } else { STABLE_BASE_URL };
            format!("{base}{file}")
        }
    };
    Some(DownloadInfo {
        version: latest.version,
        file,
        url,
        sha256,
        size: fields.size.filter(|&s| s > 0),
        minimum_macos: fields.minimum_macos.map(|s| s.trim().to_owned()).filter(|s| !s.is_empty()),
    })
}

/// The latest file, fetched with the system's curl: https only, a time limit, and no more than the
/// file can be.
fn fetch_latest(url: &str) -> Option<String> {
    let output = crate::environment::Child::Tool
        .command(CURL)
        .args(["--fail", "--silent", "--location", "--proto", "=https", "--proto-redir", "=https"])
        .args(["--max-time", FETCH_SECONDS])
        .args(["--max-filesize", &LONGEST.to_string(), url])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    output.status.success().then(|| String::from_utf8_lossy(&output.stdout).into_owned())
}

/// Fetches the manifest JSON for `nightly` (or stable) release channel.
pub fn fetch_manifest(nightly: bool) -> Option<String> {
    let url = if nightly { NIGHTLY_URL } else { LATEST_URL };
    fetch_latest(url)
}

/// What a check found, as JSON for the app: `state` is `newer`, `latest` or `cant_tell`; with
/// `newer`, `version`, `where`, and optional self-install metadata (`can_install`, `file`, `size`).
pub fn answer(current: &str, latest_file: Option<&str>) -> String {
    answer_for_channel(current, latest_file, false)
}

/// Evaluates `latest_file` for `current` on the requested `nightly` or stable channel.
pub fn answer_for_channel(current: &str, latest_file: Option<&str>, nightly: bool) -> String {
    match found(current, latest_file) {
        Found::Newer(version) => {
            let page = latest_file.and_then(parse).map(|l| l.notes).filter(|n| !n.is_empty());
            let dl = latest_file.and_then(|text| parse_download(text, nightly));
            let mut obj = json!({
                "state": "newer",
                "version": version,
                "where": page.unwrap_or_else(|| WEBSITE.to_owned()),
                "can_install": dl.is_some(),
            });
            if let Some(info) = dl {
                obj["file"] = json!(info.file);
                obj["url"] = json!(info.url);
                obj["sha256"] = json!(info.sha256);
                if let Some(size) = info.size {
                    obj["size"] = json!(size);
                }
            }
            obj
        }
        Found::Latest => json!({"state": "latest"}),
        Found::CantTell | Found::NotInstalled => json!({"state": "cant_tell"}),
    }
    .to_string()
}

/// Whether `version` is a nightly's: the release's major and minor and an eight-digit date as the
/// patch (0.1.20261214), as `NIGHTLY_URL`'s file names them. A release's patch is a small number.
pub fn is_nightly_version(version: &str) -> bool {
    let mut parts = version.trim().split('.');
    match (parts.next(), parts.next(), parts.next(), parts.next()) {
        (Some(_), Some(_), Some(patch), None) => {
            patch.len() == 8 && patch.starts_with("20") && patch.bytes().all(|b| b.is_ascii_digit())
        }
        _ => false,
    }
}

/// Looks at the network once and answers as `answer_for_channel` does, at the nightly file's address
/// when `nightly` is set (the person turned the nightly channel on) and at the release file's if not.
pub fn check(current: &str, nightly: bool) -> String {
    answer_for_channel(current, fetch_manifest(nightly).as_deref(), nightly)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_newer_nightly_carries_its_download_address() {
        let file = r#"{"version": "0.1.20261214", "commit": "30aacf6c", "file": "Guesthouse-nightly-20261214-30aacf6c.dmg",
            "size": 30964913, "sha256": "0fae9dc4acd5973556b3670419c62644b22048addf5e4e8c8d3c360f2f97bb0c"}"#;
        let said: serde_json::Value =
            serde_json::from_str(&answer_for_channel("0.1.20261213", Some(file), true)).unwrap();
        assert_eq!(said["state"], "newer");
        assert_eq!(said["version"], "0.1.20261214");
        assert_eq!(said["can_install"], true);
        assert_eq!(
            said["url"],
            "https://files.ruxn.com/p/guesthouse-nightly/Guesthouse-nightly-20261214-30aacf6c.dmg"
        );
    }

    #[test]
    fn nightly_versions_are_told_from_releases() {
        assert!(is_nightly_version("0.1.20261214"));
        assert!(!is_nightly_version("0.19.1"));
        assert!(!is_nightly_version("0.2.0"));
        assert!(!is_nightly_version("0.1.2026121"));
        assert!(!is_nightly_version("0.1.20261214.1"));
        assert!(!is_nightly_version(""));
    }

    const FILE: &str =
        r#"{"version": "0.2.0", "notes": "https://github.com/ruxnlabs/guesthouse/releases/tag/mac-v0.2.0"}"#;

    #[test]
    fn a_newer_release_is_named_with_its_page() {
        let said: serde_json::Value = serde_json::from_str(&answer("0.1.0", Some(FILE))).unwrap();
        assert_eq!(said["state"], "newer");
        assert_eq!(said["version"], "0.2.0");
        assert_eq!(said["where"], "https://github.com/ruxnlabs/guesthouse/releases/tag/mac-v0.2.0");
    }

    #[test]
    fn with_no_page_the_website_is_where() {
        let said: serde_json::Value =
            serde_json::from_str(&answer("0.1.0", Some(r#"{"version": "0.2.0"}"#))).unwrap();
        assert_eq!(said["where"], WEBSITE);
    }

    #[test]
    fn the_same_or_a_newer_copy_is_the_latest() {
        assert_eq!(answer("0.2.0", Some(FILE)), r#"{"state":"latest"}"#);
        assert_eq!(answer("0.3.0", Some(FILE)), r#"{"state":"latest"}"#);
    }

    #[test]
    fn no_file_or_a_wrong_one_cannot_tell() {
        assert_eq!(answer("0.1.0", None), r#"{"state":"cant_tell"}"#);
        assert_eq!(answer("0.1.0", Some("garbled")), r#"{"state":"cant_tell"}"#);
        // A release page that is not the project's own is never shown.
        assert_eq!(
            answer("0.1.0", Some(r#"{"version":"0.2.0","notes":"https://example.com/"}"#)),
            r#"{"state":"cant_tell"}"#
        );
    }

    #[test]
    fn the_mac_file_is_beside_the_windows_one() {
        assert!(LATEST_URL.starts_with("https://files.ruxn.com/p/guesthouse/"));
    }

    #[test]
    fn the_nightly_file_is_read_with_the_fields_the_check_ignores() {
        let sum = "a".repeat(64);
        let file = format!(
            r#"{{"version": "0.1.20261128", "commit": "abc1234", "date": "2026-11-28",
            "file": "Guesthouse-nightly.dmg", "size": 1234, "sha256": "{sum}", "minimum_macos": "27.0"}}"#
        );
        let said: serde_json::Value = serde_json::from_str(&answer("0.1.20261127", Some(&file))).unwrap();
        assert_eq!(said["state"], "newer");
        assert_eq!(said["version"], "0.1.20261128");
        assert_eq!(said["can_install"], true);
        assert_eq!(said["file"], "Guesthouse-nightly.dmg");
        assert_eq!(said["size"], 1234);
        // The release it follows is older than its nightlies, and the next release is newer.
        assert_eq!(answer("0.1.20261128", Some(&file)), r#"{"state":"latest"}"#);
        assert!(answer("0.1.0", Some(&file)).contains("newer"));
        assert_eq!(answer("0.2.0", Some(&file)), r#"{"state":"latest"}"#);
        assert_eq!(NIGHTLY_URL, "https://files.ruxn.com/p/guesthouse-nightly/guesthouse-macos-nightly.json");
    }

    #[test]
    fn parse_download_validates_filename_sha256_and_url() {
        let sum = "0123456789abcdef".repeat(4);
        let valid_nightly = format!(
            r#"{{"version": "0.1.20261203", "file": "Guesthouse-nightly.dmg", "size": 4200, "sha256": "{sum}"}}"#
        );
        let parsed = parse_download(&valid_nightly, true).unwrap();
        assert_eq!(parsed.url, "https://files.ruxn.com/p/guesthouse-nightly/Guesthouse-nightly.dmg");
        assert_eq!(parsed.sha256, sum);
        assert_eq!(parsed.size, Some(4200));

        let valid_stable =
            format!(r#"{{"version": "0.2.0", "file": "Guesthouse-0.2.0.dmg", "sha256": "{sum}"}}"#);
        assert_eq!(
            parse_download(&valid_stable, false).unwrap().url,
            "https://files.ruxn.com/p/guesthouse/Guesthouse-0.2.0.dmg"
        );

        let traversal = format!(r#"{{"version": "0.2.0", "file": "../bad.dmg", "sha256": "{sum}"}}"#);
        assert_eq!(parse_download(&traversal, true), None);

        let bad_ext = format!(r#"{{"version": "0.2.0", "file": "Guesthouse.pkg", "sha256": "{sum}"}}"#);
        assert_eq!(parse_download(&bad_ext, true), None);

        let bad_sha = r#"{"version": "0.2.0", "file": "Guesthouse.dmg", "sha256": "not-hex"}"#;
        assert_eq!(parse_download(bad_sha, false), None);

        let untrusted_url = format!(
            r#"{{"version": "0.2.0", "file": "Guesthouse.dmg", "url": "https://evil.example/a.dmg", "sha256": "{sum}"}}"#
        );
        assert_eq!(parse_download(&untrusted_url, false), None);
    }
}
