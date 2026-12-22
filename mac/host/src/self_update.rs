// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Verified in-app self-update for Guesthouse on macOS: downloads a release `.dmg`, verifies
//! SHA-256 and Apple code signature/team, stages the replacement bundle beside the running app,
//! and launches a detached POSIX swapper that waits for this PID to exit, atomically swaps the
//! `.app`, and relaunches it.

use crate::agent;
use crate::process;
use crate::store;
use crate::updates::{self, DownloadInfo};
use guesthouse_update_check::{Found, found};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::fs::{self, File};
use std::io::Read;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

const EXPECTED_BUNDLE_ID: &str = "com.ruxn.guesthouse";
const DOWNLOAD_TIMEOUT_SECS: &str = "600";
const DEFAULT_MAX_DMG_BYTES: u64 = 1_500_000_000;
const MAX_DMG_BYTES: u64 = 2_000_000_000;

/// Summary returned to Swift after staging an update and spawning the swapper.
#[derive(Debug, Serialize, PartialEq, Eq)]
pub struct InstallOutcome {
    pub version: String,
    pub app_bundle: String,
    pub relaunching: bool,
}

/// Where an install stands, told to the app as it goes so its banner can say so.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InstallStep {
    /// The disk image is coming: bytes so far, and its size when the release file gives one.
    Downloading { got: u64, total: Option<u64> },
    /// Its checksum, Apple signature, team and version are being checked.
    Checking,
    /// The new app is being copied beside the running one.
    Copying,
}

/// How often the download's size on disk is read for the banner.
const PROGRESS_EVERY: Duration = Duration::from_millis(250);

struct MountGuard {
    mount_point: PathBuf,
}

impl Drop for MountGuard {
    fn drop(&mut self) {
        let _ = crate::environment::Child::Tool
            .command("/usr/bin/hdiutil")
            .args(["detach"])
            .arg(&self.mount_point)
            .arg("-force")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
}

/// Validates that `app_path` looks like a replaceable `.app` bundle in a writable directory.
pub fn check_target_bundle(app_path: &Path) -> Result<PathBuf, String> {
    if app_path.extension().and_then(|e| e.to_str()) != Some("app") {
        return Err(format!("Target is not an application bundle: {}", app_path.display()));
    }
    if !app_path.join("Contents/Info.plist").is_file() {
        return Err(format!("Target bundle has no Info.plist: {}", app_path.display()));
    }
    let parent = app_path
        .parent()
        .ok_or_else(|| format!("Target bundle has no parent directory: {}", app_path.display()))?;
    let canonical_parent =
        fs::canonicalize(parent).map_err(|e| format!("Cannot inspect {}: {e}", parent.display()))?;
    let probe = canonical_parent.join(format!(".guesthouse-update-write-{}", std::process::id()));
    File::create(&probe).map_err(|e| {
        format!("Cannot replace {} (move Guesthouse.app to a writable folder first): {e}", app_path.display())
    })?;
    let _ = fs::remove_file(&probe);
    let name = app_path
        .file_name()
        .ok_or_else(|| format!("Invalid application bundle name: {}", app_path.display()))?;
    Ok(canonical_parent.join(name))
}

/// Lists names of machines under `machines` whose QEMU process is currently alive.
pub fn running_machines(machines: &Path) -> Vec<String> {
    let Ok(listing) = store::list(machines) else {
        return Vec::new();
    };
    listing
        .machines
        .into_iter()
        .filter(|m| {
            let pid_file = store::run_folder(machines, &m.id).join(agent::PID_FILE);
            process::read_file(&pid_file).is_some_and(|pid| process::is_running(&pid))
        })
        .map(|m| m.name)
        .collect()
}

/// Verifies that the SHA-256 digest of `path` matches `expected_hex`.
pub fn verify_sha256(path: &Path, expected_hex: &str) -> Result<(), String> {
    let expected = expected_hex.trim().to_ascii_lowercase();
    if expected.len() != 64 || !expected.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("Invalid expected SHA-256 digest.".to_owned());
    }
    let mut file = File::open(path).map_err(|e| format!("Cannot read {}: {e}", path.display()))?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = file.read(&mut buf).map_err(|e| format!("Cannot read {}: {e}", path.display()))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    let actual: String = hasher.finalize().iter().map(|b| format!("{b:02x}")).collect();
    if actual != expected {
        return Err(format!("Downloaded update checksum mismatch (expected {expected}, got {actual})."));
    }
    Ok(())
}

/// Extracts the first `<key>mount-point</key><string>...</string>` from `hdiutil attach -plist` output.
pub fn parse_hdiutil_mount_point(plist_xml: &str) -> Option<PathBuf> {
    let key_idx = plist_xml.find("<key>mount-point</key>")?;
    let after_key = &plist_xml[key_idx + "<key>mount-point</key>".len()..];
    let start = after_key.find("<string>")? + "<string>".len();
    let rest = &after_key[start..];
    let end = rest.find("</string>")?;
    let raw = rest[..end].trim();
    if raw.is_empty() {
        return None;
    }
    let unescaped = raw.replace("&amp;", "&").replace("&lt;", "<").replace("&gt;", ">");
    Some(PathBuf::from(unescaped))
}

/// Parses `TeamIdentifier=<TEAM>` from `codesign -dv --verbose=4` stderr output, ignoring `not set`.
pub fn parse_codesign_team(text: &str) -> Option<String> {
    for line in text.lines() {
        if let Some(rest) = line.trim().strip_prefix("TeamIdentifier=") {
            let team = rest.trim();
            if !team.is_empty() && team != "not set" {
                return Some(team.to_owned());
            }
        }
    }
    None
}

/// Returns the POSIX `sh` script executed with positional args `$1=pid`, `$2=target_app`, `$3=staged_app`.
pub fn build_replace_script() -> &'static str {
    concat!(
        "set -eu\n",
        "pid=\"$1\"\n",
        "target=\"$2\"\n",
        "staged=\"$3\"\n",
        "backup=\"${target}.old.${pid}\"\n",
        "i=0\n",
        "while [ \"$i\" -lt 75 ] && kill -0 \"$pid\" 2>/dev/null; do\n",
        "    sleep 0.2\n",
        "    i=$((i + 1))\n",
        "done\n",
        "rm -rf \"$backup\"\n",
        "mv \"$target\" \"$backup\"\n",
        "if ! mv \"$staged\" \"$target\"; then\n",
        "    mv \"$backup\" \"$target\" || true\n",
        "    exit 1\n",
        "fi\n",
        "rm -rf \"$backup\"\n",
        "open -n \"$target\"\n",
    )
}

/// One string of the bundle's `Info.plist`.
fn bundle_string(app_bundle: &Path, key: &str) -> Result<String, String> {
    let plist = app_bundle.join("Contents/Info.plist");
    let out = crate::environment::Child::Tool
        .command("/usr/bin/plutil")
        .args(["-extract", key, "raw", "-o", "-"])
        .arg(&plist)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("Cannot inspect {}: {e}", plist.display()))?;
    if !out.status.success() {
        return Err(format!("Cannot read {key} from {}", plist.display()));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned())
}

fn check_bundle_identifier(app_bundle: &Path) -> Result<(), String> {
    let id = bundle_string(app_bundle, "CFBundleIdentifier")?;
    if id != EXPECTED_BUNDLE_ID {
        return Err(format!("Unexpected application bundle identifier: {id}"));
    }
    Ok(())
}

/// Refuses a bundle that is not newer than the running app, whatever the release file said. That
/// file comes over TLS alone, and an older release carries the same team's valid signature, so
/// without this whoever can answer for the file site could put an old, known-faulty build back.
pub fn refuse_downgrade(current_version: &str, candidate_version: &str) -> Result<(), String> {
    if guesthouse_update_check::newer(candidate_version, current_version) {
        return Ok(());
    }
    Err(format!(
        "The downloaded update is version {candidate_version}, which is not newer than {current_version}."
    ))
}

fn codesign_team(app_bundle: &Path) -> Option<String> {
    let out = crate::environment::Child::Tool
        .command("/usr/bin/codesign")
        .args(["-dv", "--verbose=4"])
        .arg(app_bundle)
        .stdin(Stdio::null())
        .output()
        .ok()?;
    let combined =
        format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    parse_codesign_team(&combined)
}

fn verify_candidate_bundle(candidate: &Path, expected_team: Option<&str>) -> Result<(), String> {
    if !candidate.is_dir() {
        return Err("Downloaded disk image does not contain Guesthouse.app.".to_owned());
    }
    check_bundle_identifier(candidate)?;
    let verify = crate::environment::Child::Tool
        .command("/usr/bin/codesign")
        .args(["--verify", "--deep", "--strict"])
        .arg(candidate)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("Cannot verify code signature: {e}"))?;
    if !verify.status.success() {
        let msg = String::from_utf8_lossy(&verify.stderr).trim().to_owned();
        return Err(format!("Downloaded update failed code signature verification: {msg}"));
    }
    if let Some(team) = expected_team {
        let candidate_team = codesign_team(candidate);
        if candidate_team.as_deref() != Some(team) {
            return Err("Downloaded update signing team does not match this app.".to_owned());
        }
        let assess = crate::environment::Child::Tool
            .command("/usr/sbin/spctl")
            .args(["--assess", "--type", "execute"])
            .arg(candidate)
            .stdin(Stdio::null())
            .output()
            .map_err(|e| format!("Cannot assess Gatekeeper policy: {e}"))?;
        if !assess.status.success() {
            let msg = String::from_utf8_lossy(&assess.stderr).trim().to_owned();
            return Err(format!("Downloaded update was rejected by Gatekeeper: {msg}"));
        }
    }
    Ok(())
}

fn download_dmg(info: &DownloadInfo, dest: &Path, progress: &dyn Fn(InstallStep)) -> Result<(), String> {
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("Cannot create {}: {e}", parent.display()))?;
    }
    let part = dest.with_extension("dmg.part");
    let _ = fs::remove_file(&part);
    let max_bytes = info.size.unwrap_or(DEFAULT_MAX_DMG_BYTES).min(MAX_DMG_BYTES).to_string();
    let mut child = crate::environment::Child::Tool
        .command(updates::CURL)
        .args([
            "--fail",
            "--silent",
            "--show-error",
            "--location",
            "--proto",
            "=https",
            "--proto-redir",
            "=https",
            "--max-time",
            DOWNLOAD_TIMEOUT_SECS,
            "--max-filesize",
            &max_bytes,
            "-o",
        ])
        .arg(&part)
        .arg(&info.url)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("Cannot run curl to download update: {e}"))?;
    let total = info.size;
    progress(InstallStep::Downloading { got: 0, total });
    // curl says nothing on stderr until it fails (`--silent --show-error`), so the pipe cannot
    // fill while this waits; the size of the part file on disk is the progress.
    while child.try_wait().map_err(|e| format!("Cannot wait for curl: {e}"))?.is_none() {
        std::thread::sleep(PROGRESS_EVERY);
        let got = fs::metadata(&part).map(|m| m.len()).unwrap_or(0);
        progress(InstallStep::Downloading { got, total });
    }
    let out = child.wait_with_output().map_err(|e| format!("Cannot wait for curl: {e}"))?;
    if !out.status.success() {
        let _ = fs::remove_file(&part);
        let msg = String::from_utf8_lossy(&out.stderr).trim().to_owned();
        return Err(format!("Failed to download update: {msg}"));
    }
    fs::rename(&part, dest).map_err(|e| {
        let _ = fs::remove_file(&part);
        format!("Cannot save update archive: {e}")
    })
}

fn attach_dmg(dmg: &Path) -> Result<MountGuard, String> {
    let out = crate::environment::Child::Tool
        .command("/usr/bin/hdiutil")
        .args(["attach", "-nobrowse", "-readonly", "-plist"])
        .arg(dmg)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("Cannot run hdiutil: {e}"))?;
    if !out.status.success() {
        let msg = String::from_utf8_lossy(&out.stderr).trim().to_owned();
        return Err(format!("Cannot mount update image: {msg}"));
    }
    let xml = String::from_utf8_lossy(&out.stdout);
    let mount_point = parse_hdiutil_mount_point(&xml)
        .ok_or_else(|| "Mounted update image has no readable mount point.".to_owned())?;
    Ok(MountGuard { mount_point })
}

/// Downloads, verifies, stages, and spawns the detached updater for `app_bundle`.
pub fn install_update(
    current_version: &str,
    nightly: bool,
    app_bundle: &Path,
    current_pid: u32,
    machines: &Path,
) -> Result<InstallOutcome, String> {
    install_update_telling(current_version, nightly, app_bundle, current_pid, machines, &|_| {})
}

/// `install_update`, telling `progress` each step as it begins and the download's bytes as they come.
pub fn install_update_telling(
    current_version: &str,
    nightly: bool,
    app_bundle: &Path,
    current_pid: u32,
    machines: &Path,
    progress: &dyn Fn(InstallStep),
) -> Result<InstallOutcome, String> {
    let running = running_machines(machines);
    if !running.is_empty() {
        return Err(format!("Stop running machines before updating: {}", running.join(", ")));
    }
    let target = check_target_bundle(app_bundle)?;
    let manifest = updates::fetch_manifest(nightly)
        .ok_or_else(|| "Could not fetch update metadata from the network.".to_owned())?;
    let Found::Newer(version) = found(current_version, Some(&manifest)) else {
        return Err("This copy of Guesthouse is already up to date.".to_owned());
    };
    let info = updates::parse_download(&manifest, nightly)
        .ok_or_else(|| "This update release does not include a verifiable disk image download.".to_owned())?;
    let support = store::support_folder().ok_or_else(|| "No home folder for update staging.".to_owned())?;
    let dmg_path = support.join("updates").join(&version).join(&info.file);
    download_dmg(&info, &dmg_path, progress)?;
    progress(InstallStep::Checking);
    if let Err(err) = verify_sha256(&dmg_path, &info.sha256) {
        let _ = fs::remove_file(&dmg_path);
        return Err(err);
    }

    let expected_team = codesign_team(&target);
    let mount = attach_dmg(&dmg_path)?;
    let candidate = mount.mount_point.join("Guesthouse.app");
    verify_candidate_bundle(&candidate, expected_team.as_deref())?;
    refuse_downgrade(current_version, &bundle_string(&candidate, "CFBundleShortVersionString")?)?;

    let parent = target.parent().ok_or_else(|| "Missing target parent folder.".to_owned())?;
    let staged = parent.join(format!(".Guesthouse.app.update.{current_pid}"));
    let _ = fs::remove_dir_all(&staged);
    progress(InstallStep::Copying);
    let copy = crate::environment::Child::Tool
        .command("/usr/bin/ditto")
        .arg(&candidate)
        .arg(&staged)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("Cannot stage update bundle: {e}"))?;
    if !copy.status.success() {
        let _ = fs::remove_dir_all(&staged);
        let msg = String::from_utf8_lossy(&copy.stderr).trim().to_owned();
        return Err(format!("Cannot stage update bundle: {msg}"));
    }
    drop(mount);

    let mut swap = crate::environment::Child::Tool.command("/bin/sh");
    swap.args(["-c", build_replace_script(), "guesthouse-updater"])
        .arg(current_pid.to_string())
        .arg(&target)
        .arg(&staged)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0);
    swap.spawn().map_err(|e| {
        let _ = fs::remove_dir_all(&staged);
        format!("Cannot launch update helper: {e}")
    })?;

    Ok(InstallOutcome { version: info.version, app_bundle: target.display().to_string(), relaunching: true })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_hdiutil_mount_point_from_plist() {
        let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0"><dict><key>system-entities</key><array><dict>
<key>dev-entry</key><string>/dev/disk5s1</string>
<key>mount-point</key><string>/Volumes/Guesthouse &amp; Nightly</string>
</dict></array></dict></plist>"#;
        assert_eq!(parse_hdiutil_mount_point(xml), Some(PathBuf::from("/Volumes/Guesthouse & Nightly")));
        assert_eq!(parse_hdiutil_mount_point("<plist></plist>"), None);
    }

    #[test]
    fn a_bundle_that_is_not_newer_than_the_running_app_is_refused() {
        assert!(refuse_downgrade("0.1.20261213", "0.1.20261214").is_ok());
        assert!(refuse_downgrade("0.20.1", "0.21.0").is_ok());
        // The same build again, an older one, and a version that cannot be read.
        for candidate in ["0.20.1", "0.19.9", "0.1.20261101", "", "9.9", "newest"] {
            let error = refuse_downgrade("0.20.1", candidate).unwrap_err();
            assert!(error.contains("not newer than 0.20.1"), "{candidate}: {error}");
        }
    }

    #[test]
    fn parses_codesign_team_identifier() {
        let signed = "Identifier=com.ruxn.guesthouse\nTeamIdentifier=ABCDE12345\n";
        assert_eq!(parse_codesign_team(signed).as_deref(), Some("ABCDE12345"));
        let adhoc = "Identifier=com.ruxn.guesthouse\nTeamIdentifier=not set\n";
        assert_eq!(parse_codesign_team(adhoc), None);
    }

    #[test]
    fn verify_sha256_checks_digest() {
        let dir = std::env::temp_dir().join(format!("gh-sha-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join("payload.bin");
        fs::write(&file, b"guesthouse-update").unwrap();
        let mut hasher = Sha256::new();
        hasher.update(b"guesthouse-update");
        let good: String = hasher.finalize().iter().map(|b| format!("{b:02x}")).collect();
        assert!(verify_sha256(&file, &good).is_ok());
        assert!(verify_sha256(&file, &"0".repeat(64)).is_err());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn check_target_bundle_rejects_non_app_and_accepts_writable_bundle() {
        let dir = std::env::temp_dir().join(format!("gh-bundle-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let app = dir.join("Guesthouse.app");
        fs::create_dir_all(app.join("Contents")).unwrap();
        fs::write(app.join("Contents/Info.plist"), "<plist/>").unwrap();
        assert!(check_target_bundle(&app).is_ok());
        assert!(check_target_bundle(&dir.join("PlainFolder")).is_err());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn replace_script_uses_positional_arguments_only() {
        let script = build_replace_script();
        assert!(script.contains("\"$1\"") && script.contains("\"$2\"") && script.contains("\"$3\""));
        assert!(script.contains("open -n \"$target\""));
    }
}
