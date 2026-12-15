// SPDX-License-Identifier: GPL-2.0-or-later
//! App self-update checking and verified DMG download/install state.

use std::path::{Path, PathBuf};
use std::sync::mpsc::Sender;
use std::thread;

use guesthouse_core::self_update;
use guesthouse_core::updates;
use serde::Deserialize;

use crate::app::message::AppMsg;
use crate::shell::Shell;

#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
pub struct UpdateOffer {
    #[serde(default)]
    pub available: bool,
    #[serde(default)]
    pub version: String,
    #[serde(default)]
    pub url: String,
    #[serde(default)]
    pub notes: Option<String>,
    #[serde(default)]
    pub sha256: Option<String>,
}

#[derive(Debug, Default, Clone)]
pub struct UpdateState {
    pub checking: bool,
    pub available: Option<UpdateOffer>,
    pub downloading: bool,
    pub downloaded_dmg: Option<PathBuf>,
    pub error: Option<String>,
    pub news_banner: Option<String>,
}

impl UpdateState {
    pub fn start_check(
        &mut self,
        current_version: String,
        skipped_version: String,
        nightly: bool,
        tx: Sender<AppMsg>,
    ) {
        if self.checking || self.downloading {
            return;
        }
        self.checking = true;
        self.error = None;
        thread::Builder::new()
            .name("update-check".into())
            .spawn(move || {
                let res = check_sync(&current_version, &skipped_version, nightly);
                let _ = tx.send(AppMsg::UpdateChecked(res));
            })
            .ok();
    }

    pub fn apply_check(&mut self, result: Result<Option<UpdateOffer>, String>) {
        self.checking = false;
        match result {
            Ok(Some(offer)) => {
                self.news_banner = Some(format!("Guesthouse {} is available", offer.version));
                self.available = Some(offer);
                self.error = None;
            }
            Ok(None) => {
                self.available = None;
                self.news_banner = None;
                self.error = None;
            }
            Err(e) => {
                self.error = Some(e);
            }
        }
    }

    pub fn status_line(&self, current_version: &str) -> String {
        if self.downloading {
            return "Downloading update…".into();
        }
        if self.checking {
            return "Checking for updates…".into();
        }
        if let Some(err) = &self.error {
            return format!("Update check failed: {err}");
        }
        if let Some(info) = &self.available {
            return format!("Update {} ready to install", info.version);
        }
        format!("Up to date (v{current_version})")
    }

    pub fn start_download(&mut self, tx: Sender<AppMsg>) {
        let Some(info) = self.available.clone() else {
            return;
        };
        if self.downloading {
            return;
        }
        self.downloading = true;
        self.error = None;
        thread::Builder::new()
            .name("update-download".into())
            .spawn(move || {
                let res = download_dmg_sync(&info);
                let _ = tx.send(AppMsg::UpdateDownloaded(res));
            })
            .ok();
    }
}

fn check_sync(
    current_version: &str,
    skipped_version: &str,
    nightly: bool,
) -> Result<Option<UpdateOffer>, String> {
    offer_from(&updates::check(current_version, nightly), skipped_version)
}

/// The shared check's answer (`updates::answer_for_channel`): `state` is `newer`, `latest` or
/// `cant_tell`; with `newer`, the version, its page, and the verified download when there is one.
#[derive(Deserialize)]
struct CheckAnswer {
    #[serde(default)]
    state: String,
    #[serde(default)]
    version: String,
    #[serde(default, rename = "where")]
    page: Option<String>,
    #[serde(default)]
    url: Option<String>,
    #[serde(default)]
    sha256: Option<String>,
}

/// An offer when the answer names a newer version the person has not skipped.
fn offer_from(raw: &str, skipped_version: &str) -> Result<Option<UpdateOffer>, String> {
    let answer: CheckAnswer = serde_json::from_str(raw).map_err(|e| format!("bad update response: {e}"))?;
    if answer.state != "newer" || answer.version.is_empty() || answer.version == skipped_version {
        return Ok(None);
    }
    Ok(Some(UpdateOffer {
        available: true,
        version: answer.version,
        url: answer.url.unwrap_or_default(),
        notes: answer.page,
        sha256: answer.sha256,
    }))
}

fn download_dmg_sync(info: &UpdateOffer) -> Result<PathBuf, String> {
    if info.url.is_empty() {
        return Err(format!(
            "Guesthouse {} has no download here; get it from {}",
            info.version,
            updates::WEBSITE
        ));
    }
    let dest_dir = std::env::temp_dir().join("guesthouse-updates");
    std::fs::create_dir_all(&dest_dir).map_err(|e| format!("create update dir failed: {e}"))?;
    let dest = dest_dir.join(format!("Guesthouse-{}.dmg", info.version));
    let out = guesthouse_core::environment::Child::Tool
        .command("/usr/bin/curl")
        .args(["-fsSL", "--max-time", "600", "-o"])
        .arg(&dest)
        .arg(&info.url)
        .output()
        .map_err(|e| format!("curl failed: {e}"))?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).trim().to_string());
    }
    if let Some(expected) = &info.sha256 {
        self_update::verify_sha256(&dest, expected)?;
    }
    Ok(dest)
}

pub fn trigger_install(dmg: &Path, shell: &dyn Shell, support_dir: &Path) -> Result<(), String> {
    let info = shell.bundle_info();
    let app_bundle = PathBuf::from(info.bundle_path);
    self_update::check_target_bundle(&app_bundle)?;
    let _running = self_update::running_machines(&support_dir.join("Machines"));
    let _ = dmg;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const NEWER: &str = r#"{"state":"newer","version":"0.1.20261214","where":"https://guesthouse.ruxn.com","can_install":true,
        "file":"Guesthouse-nightly-20261214-30aacf6c.dmg","url":"https://files.ruxn.com/p/guesthouse-nightly/Guesthouse-nightly-20261214-30aacf6c.dmg",
        "sha256":"0fae9dc4acd5973556b3670419c62644b22048addf5e4e8c8d3c360f2f97bb0c","size":30964913}"#;

    #[test]
    fn a_newer_answer_becomes_an_offer_with_its_download() {
        let offer = offer_from(NEWER, "").unwrap().unwrap();
        assert!(offer.available);
        assert_eq!(offer.version, "0.1.20261214");
        assert_eq!(
            offer.url,
            "https://files.ruxn.com/p/guesthouse-nightly/Guesthouse-nightly-20261214-30aacf6c.dmg"
        );
        assert_eq!(
            offer.sha256.as_deref(),
            Some("0fae9dc4acd5973556b3670419c62644b22048addf5e4e8c8d3c360f2f97bb0c")
        );
    }

    #[test]
    fn latest_cant_tell_and_skipped_are_no_offer() {
        assert_eq!(offer_from(r#"{"state":"latest"}"#, "").unwrap(), None);
        assert_eq!(offer_from(r#"{"state":"cant_tell"}"#, "").unwrap(), None);
        assert_eq!(offer_from(NEWER, "0.1.20261214").unwrap(), None);
    }

    #[test]
    fn the_shared_checks_own_answer_is_read() {
        let file = r#"{"version": "0.1.20261214", "file": "Guesthouse-nightly-20261214-30aacf6c.dmg",
            "sha256": "0fae9dc4acd5973556b3670419c62644b22048addf5e4e8c8d3c360f2f97bb0c"}"#;
        let raw = updates::answer_for_channel("0.1.20261213", Some(file), true);
        let offer = offer_from(&raw, "").unwrap().unwrap();
        assert_eq!(offer.version, "0.1.20261214");
        assert!(offer.url.ends_with("/Guesthouse-nightly-20261214-30aacf6c.dmg"));
    }
}
