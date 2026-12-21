// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.0
//! App self-update checking and verified DMG download/install state.

use std::path::PathBuf;
use std::sync::mpsc::Sender;
use std::thread;

use guesthouse_core::self_update::{self, InstallStep};
use guesthouse_core::updates;
use serde::Deserialize;

use crate::app::message::AppMsg;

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
    /// The install's last step told, while `downloading`; `None` before the first.
    pub step: Option<InstallStep>,
    /// The last check failed.
    pub error: Option<String>,
    /// The last install failed; its words stay in the banner and in Settings until the next try.
    pub install_error: Option<String>,
    pub news_banner: Option<String>,
}

/// One megabyte as the banner counts them, as Finder does.
const MB: u64 = 1_000_000;

/// What the install is doing, in one sentence, as Settings shows it.
fn step_line(version: &str, step: Option<InstallStep>) -> String {
    match step {
        None => format!("Getting ready to update to Guesthouse {version}…"),
        Some(InstallStep::Downloading { got, total: Some(total) }) if total > 0 => {
            format!("Downloading Guesthouse {version}: {} of {} MB…", got / MB, total.div_ceil(MB))
        }
        Some(InstallStep::Downloading { got, .. }) => {
            format!("Downloading Guesthouse {version}: {} MB…", got / MB)
        }
        Some(InstallStep::Checking) => format!("Checking Guesthouse {version}'s download and signature…"),
        Some(InstallStep::Copying) => format!("Putting Guesthouse {version} in place…"),
    }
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
                self.install_error = None;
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

    /// The version being installed, or on offer.
    fn version(&self) -> &str {
        self.available.as_ref().map_or("", |offer| offer.version.as_str())
    }

    /// The banner over the page: the install's step while it runs, then what the check or the
    /// install last said, until dismissed.
    pub fn banner(&self) -> Option<String> {
        if self.downloading {
            return Some(format!(
                "{} Keep Guesthouse open; it starts again by itself.",
                step_line(self.version(), self.step)
            ));
        }
        self.news_banner.clone()
    }

    /// The banner's button: none while the install runs.
    pub fn banner_button(&self) -> Option<String> {
        if self.downloading || self.available.is_none() {
            return None;
        }
        Some(if self.install_error.is_some() { "Try Again" } else { "Install Update…" }.into())
    }

    /// An install step told by the install's thread; ignored once the install has ended.
    pub fn apply_step(&mut self, step: InstallStep) {
        if self.downloading {
            self.step = Some(step);
        }
    }

    /// The new app is in place and the swap waits for this one to quit: no button, nothing to dismiss.
    pub fn installed(&mut self, version: &str) {
        self.downloading = false;
        self.step = None;
        self.available = None;
        self.news_banner = Some(format!("Guesthouse {version} is in place. Guesthouse starts again now."));
    }

    /// The install ended without restarting: its words go in the banner, which offers to try again.
    pub fn install_failed(&mut self, err: String) {
        self.downloading = false;
        self.step = None;
        if self.available.is_some() {
            self.news_banner = Some(format!("Guesthouse {} didn't install: {err}", self.version()));
        }
        self.install_error = Some(err);
    }

    pub fn status_line(&self, current_version: &str) -> String {
        if self.downloading {
            return step_line(self.version(), self.step);
        }
        if self.checking {
            return "Checking for updates…".into();
        }
        if let Some(err) = &self.install_error {
            return format!("Update failed: {err}");
        }
        if let Some(err) = &self.error {
            return format!("Update check failed: {err}");
        }
        if let Some(info) = &self.available {
            return format!("Update {} ready to install", info.version);
        }
        format!("Up to date (v{current_version})")
    }

    pub fn start_install(
        &mut self,
        current_version: String,
        nightly: bool,
        app_bundle: PathBuf,
        machines: PathBuf,
        tx: Sender<AppMsg>,
    ) {
        if self.available.is_none() || self.downloading {
            return;
        }
        self.downloading = true;
        self.step = None;
        self.error = None;
        self.install_error = None;
        let pid = std::process::id();
        let started = thread::Builder::new().name("update-install".into()).spawn(move || {
            let tell = |step| {
                let _ = tx.send(AppMsg::UpdateStep(step));
            };
            let res = self_update::install_update_telling(
                &current_version,
                nightly,
                &app_bundle,
                pid,
                &machines,
                &tell,
            );
            let _ = tx.send(AppMsg::UpdateInstalled(res));
        });
        if let Err(err) = started {
            self.install_failed(format!("Couldn't start the update: {err}"));
        }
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

    fn offered() -> UpdateState {
        let mut state = UpdateState::default();
        state.apply_check(offer_from(NEWER, ""));
        state
    }

    #[test]
    fn each_step_of_an_install_reads_as_one_sentence() {
        let v = "0.1.20261214";
        assert_eq!(step_line(v, None), "Getting ready to update to Guesthouse 0.1.20261214…");
        let some = InstallStep::Downloading { got: 12_400_000, total: Some(30_964_913) };
        assert_eq!(step_line(v, Some(some)), "Downloading Guesthouse 0.1.20261214: 12 of 31 MB…");
        let unknown = InstallStep::Downloading { got: 5_000_000, total: None };
        assert_eq!(step_line(v, Some(unknown)), "Downloading Guesthouse 0.1.20261214: 5 MB…");
        assert!(step_line(v, Some(InstallStep::Checking)).starts_with("Checking Guesthouse 0.1.20261214"));
        assert_eq!(step_line(v, Some(InstallStep::Copying)), "Putting Guesthouse 0.1.20261214 in place…");
    }

    #[test]
    fn the_banner_follows_the_install_and_hides_its_button_while_it_runs() {
        let mut state = offered();
        assert_eq!(state.banner().as_deref(), Some("Guesthouse 0.1.20261214 is available"));
        assert_eq!(state.banner_button().as_deref(), Some("Install Update…"));

        state.downloading = true;
        assert!(state.banner().unwrap().starts_with("Getting ready"));
        assert!(state.banner().unwrap().ends_with("Keep Guesthouse open; it starts again by itself."));
        assert_eq!(state.banner_button(), None, "no second press while it runs");

        state.apply_step(InstallStep::Downloading { got: 3_000_000, total: Some(30_964_913) });
        assert!(state.banner().unwrap().starts_with("Downloading Guesthouse 0.1.20261214: 3 of 31 MB…"));
        assert_eq!(state.status_line("0.1.20261213"), "Downloading Guesthouse 0.1.20261214: 3 of 31 MB…");
        state.apply_step(InstallStep::Checking);
        assert!(state.banner().unwrap().starts_with("Checking"));
    }

    #[test]
    fn a_failed_install_says_so_in_the_banner_and_offers_to_try_again() {
        let mut state = offered();
        state.downloading = true;
        state.apply_step(InstallStep::Copying);
        state.install_failed("Stop running machines before updating: windows-11".into());
        assert!(!state.downloading);
        assert_eq!(
            state.banner().as_deref(),
            Some("Guesthouse 0.1.20261214 didn't install: Stop running machines before updating: windows-11")
        );
        assert_eq!(state.banner_button().as_deref(), Some("Try Again"));
        assert!(state.status_line("0.1.20261213").starts_with("Update failed: Stop running machines"));

        // A step that arrives after the end changes nothing.
        state.apply_step(InstallStep::Checking);
        assert_eq!(state.step, None);
        // The next check's offer starts afresh.
        state.apply_check(offer_from(NEWER, ""));
        assert_eq!(state.banner_button().as_deref(), Some("Install Update…"));
        assert_eq!(state.install_error, None);
    }

    #[test]
    fn once_in_place_the_banner_says_it_starts_again_with_no_button() {
        let mut state = offered();
        state.downloading = true;
        state.installed("0.1.20261214");
        assert_eq!(
            state.banner().as_deref(),
            Some("Guesthouse 0.1.20261214 is in place. Guesthouse starts again now.")
        );
        assert_eq!(state.banner_button(), None);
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
