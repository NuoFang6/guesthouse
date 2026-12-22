// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Checks the signed guest manifests off the UI thread. Only an explicit driver action fetches a package.

use std::collections::HashMap;
use std::thread;
use std::time::{Duration, Instant};

use guesthouse_core::driver_update::{self, offer::Action};
use guesthouse_core::install::{fetch::CurlTransport, plan::Guest};
use serde_json::Value;

use super::{App, AppMsg, MachineEntry};

const CHECK_INTERVAL: Duration = Duration::from_secs(6 * 60 * 60);
const RETRY_INTERVAL: Duration = Duration::from_secs(15 * 60);

pub fn supported(entry: &MachineEntry) -> bool {
    entry.machine.kind == "windows" || entry.install.as_ref().is_some_and(|i| i.guest == Guest::Fedora)
}

#[derive(Debug, Clone)]
pub struct CachedDriverInfo {
    pub action: Option<Action>,
    pub disabled_reason: Option<String>,
    pub subtitle: String,
    pub host_advice: Option<String>,
    pub installed: Option<String>,
    pub windows_tools: Option<guesthouse_core::guest_channel::health::Tools>,
    pub tools_offer: Option<bool>,
    pub tools_pending: bool,
    pub tools_command: Option<String>,
    pub command: Option<String>,
    available: Option<String>,
}

impl CachedDriverInfo {
    pub fn from_status(status: &Value) -> Self {
        // The core orders the offers by relevance: Update before Reinstall.
        let offer = &status["offers"][0];
        let action = offer["action"].as_str().and_then(Action::from_name);
        let installed = status["installed"].as_str();
        let published = status["published"].as_str();
        let mut lines = vec![match (installed, published) {
            (Some(i), Some(p)) if i == p => format!("Up to date · {i}"),
            (Some(i), Some(p)) => format!("Installed {i} · Published {p}"),
            (Some(i), None) => format!("Installed {i} · Published version unknown"),
            (None, Some(p)) => format!("Installed version not reported · Published {p}"),
            (None, None) => "Driver version not reported".to_owned(),
        }];
        if let Some(message) = status["message"].as_str() {
            lines.push(message.to_owned());
        }
        let disabled_reason = (!offer["enabled"].as_bool().unwrap_or(false))
            .then(|| offer["reason"].as_str().unwrap_or("Driver action unavailable").to_owned());
        Self {
            action,
            disabled_reason,
            subtitle: lines.join(". "),
            host_advice: None,
            windows_tools: None,
            tools_offer: status["clipboard"]["offer"]["enabled"].as_bool(),
            tools_pending: status["clipboard"]["pending"].as_bool().unwrap_or(false),
            tools_command: status["clipboard"]["command"].as_str().map(String::from),
            installed: installed.map(str::to_owned),
            command: status["command"].as_str().map(String::from),
            available: (action == Some(Action::Update) && status["pending"].is_null())
                .then_some(published)
                .flatten()
                .map(String::from),
        }
    }
}

#[derive(Default)]
pub struct DriverChecks {
    pub checking: bool,
    pub repeat_host_notice: bool,
    pub preparing: Option<String>,
    checks: HashMap<Guest, (Instant, Option<String>)>,
}

impl DriverChecks {
    pub fn record(&mut self, guest: Guest, result: Result<String, String>) {
        self.checks.insert(guest, (Instant::now(), result.err()));
    }

    pub fn failed(&self, guest: Guest) -> bool {
        self.checks.get(&guest).is_some_and(|(_, err)| err.is_some())
    }

    fn next_check(&self, guest: Guest) -> Instant {
        self.checks.get(&guest).map_or_else(Instant::now, |(t, err)| {
            *t + if err.is_some() { RETRY_INTERVAL } else { CHECK_INTERVAL }
        })
    }

    fn due(&self, guest: Guest) -> bool {
        self.next_check(guest) <= Instant::now()
    }
}

impl App {
    fn automatic_driver_checks(&self) -> bool {
        self.prefs.auto_check_updates && !self.custom_support_dir
    }

    pub(super) fn next_driver_check(&self) -> Option<Instant> {
        if self.driver_checks.checking || !self.automatic_driver_checks() {
            return None;
        }
        self.machines
            .iter()
            .filter_map(|m| m.install.as_ref())
            .filter(|i| matches!(i.guest, Guest::Windows | Guest::Fedora))
            .map(|i| self.driver_checks.next_check(i.guest))
            .min()
    }

    pub fn check_driver_releases(&mut self, manual: bool) {
        self.driver_checks.repeat_host_notice |= manual;
        if self.driver_checks.checking || (!manual && !self.automatic_driver_checks()) {
            return;
        }
        let guests: Vec<_> = [Guest::Windows, Guest::Fedora]
            .into_iter()
            .filter(|&guest| manual || self.driver_checks.due(guest))
            .filter(|&guest| {
                self.machines.iter().any(|entry| entry.install.as_ref().is_some_and(|i| i.guest == guest))
            })
            .collect();
        if guests.is_empty() {
            return;
        }
        let support = self.support_dir.clone();
        let tx = self.tx.clone();
        self.driver_checks.checking = true;
        thread::spawn(move || {
            let results = guests
                .into_iter()
                .map(|guest| (guest, driver_update::look_for_published(&support, guest, &mut CurlTransport)))
                .collect();
            let _ = tx.send(AppMsg::DriverChecked(results));
        });
    }

    pub(super) fn show_driver_offers(&mut self, map: HashMap<String, CachedDriverInfo>) {
        let repeat =
            !self.driver_checks.checking && std::mem::take(&mut self.driver_checks.repeat_host_notice);
        let mut notices = Vec::new();
        for entry in &self.machines {
            let id = &entry.machine.id;
            let Some(info) = map.get(id) else { continue };
            let old = self.driver_cache.get(id);
            if let Some(advice) = &info.host_advice {
                let changed = old.and_then(|d| d.host_advice.as_ref()) != Some(advice);
                if changed && entry.is_running() {
                    self.shell.notify(
                        &format!("kosmodrom.host.{id}"),
                        &format!("Kosmodrom · {}", entry.machine.name),
                        advice,
                    );
                }
                if changed || repeat {
                    notices.push(format!("{}: {advice}", entry.machine.name));
                }
            } else if let Some(version) = &info.available
                && old.and_then(|d| d.available.as_ref()) != Some(version)
            {
                notices.push(format!(
                    "Driver {version} available for {}. Open Display to install.",
                    entry.machine.name
                ));
            }
        }
        self.driver_cache = map;
        if !notices.is_empty() {
            self.set_toast(notices.join(" "), false);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checks_run_once_per_guest_and_retry_failures_sooner() {
        let mut checks = DriverChecks::default();
        assert!(checks.due(Guest::Windows));
        checks.record(Guest::Windows, Ok("1.2.3".into()));
        assert!(!checks.due(Guest::Windows));
        assert!(checks.due(Guest::Fedora));
        checks.record(Guest::Fedora, Err("offline".into()));
        assert!(!checks.due(Guest::Fedora));
        for (t, _) in checks.checks.values_mut() {
            *t -= RETRY_INTERVAL;
        }
        assert!(checks.due(Guest::Fedora));
        assert!(!checks.due(Guest::Windows));
    }
}
