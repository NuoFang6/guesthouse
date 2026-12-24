//! Strict validation of Windows packaged (Store) Application User Model IDs and retry policy for
//! ApplicationFrameHost windows whose CoreWindow child attaches late.

#[cfg(any(windows, test))]
pub use guesthouse_basics::aumid::{AUMID_PREFIX, has_aumid_prefix, is_packaged_aumid, packaged_shell_path};

/// Initial scans an ApplicationFrameHost waits for its CoreWindow before a temporary fallback.
pub const ID_TRIES_MOST: i32 = 3;
/// Interval between low-frequency retries for an unresolved ApplicationFrameHost window.
pub const ID_RETRY_MS: i64 = 2000;

#[derive(Default, Clone, Copy, Debug, PartialEq, Eq)]
pub struct IdentityState {
    pub tries: i32,
    pub settled: bool,
    pub unresolved: bool,
    pub retry_at: i64,
    pub woke_from: i64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IdentityAction {
    /// Wait for the next scan before exposing the window.
    Wait,
    /// Expose the window with its frame-host fallback for now, and keep retrying later.
    Fallback(u32),
    /// Resolved to the real program process id.
    Resolved(u32),
    /// Already settled; keep the current identity and try again later.
    KeepWaiting,
}

impl IdentityState {
    /// Whether `identify` should run on this scan for a cell.
    pub fn should_identify(&mut self, is_frame_host: bool, dormant_at: i64, now: i64) -> bool {
        if !self.settled {
            return true;
        }
        if !is_frame_host {
            return false;
        }
        if dormant_at != self.woke_from {
            self.woke_from = dormant_at;
            return true;
        }
        self.unresolved && now >= self.retry_at
    }

    /// Decides how to update a window's identity given its process id and any CoreWindow child pid.
    pub fn step(&mut self, is_frame_host: bool, pid: u32, core_pid: u32, now: i64) -> IdentityAction {
        self.tries = self.tries.saturating_add(1);
        if !is_frame_host {
            self.settled = true;
            self.unresolved = false;
            return IdentityAction::Resolved(pid);
        }
        if core_pid != 0 && core_pid != pid {
            self.settled = true;
            self.unresolved = false;
            return IdentityAction::Resolved(core_pid);
        }
        if self.settled {
            self.unresolved = true;
            self.retry_at = now + ID_RETRY_MS;
            return IdentityAction::KeepWaiting;
        }
        if self.tries <= ID_TRIES_MOST {
            return IdentityAction::Wait;
        }
        self.settled = true;
        self.unresolved = true;
        self.retry_at = now + ID_RETRY_MS;
        IdentityAction::Fallback(pid)
    }

    /// Schedules another retry if the CoreWindow process could not be queried yet.
    pub fn keep_retrying(&mut self, now: i64) {
        self.unresolved = true;
        self.retry_at = now + ID_RETRY_MS;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packaged_aumid_delegates_to_shared_validator() {
        assert!(is_packaged_aumid("Contoso..Editor_8wekyb3d8bbwe!App"));
        assert_eq!(
            packaged_shell_path(&format!("{AUMID_PREFIX}Contoso..Editor_8wekyb3d8bbwe!App")).as_deref(),
            Some("shell:AppsFolder\\Contoso..Editor_8wekyb3d8bbwe!App")
        );
        for bad in [
            "aumid:NUL_8wekyb3d8bbwe!App",
            "aumid:Contoso.Editor_8wekyb3d8bbwe!A.123",
            "aumid:Contoso.Editor_8wekyb3d8bbwe!App_1",
            "AUMID:Contoso.Editor_8wekyb3d8bbwe!App",
        ] {
            assert_eq!(packaged_shell_path(bad), None, "{bad}");
        }
        assert!(has_aumid_prefix("AUMID:anything"));
        assert!(!has_aumid_prefix("Tools/Editor"));
    }

    #[test]
    fn late_core_window_replaces_temporary_identity() {
        let mut id = IdentityState::default();
        // First three scans wait without settling.
        for scan in 0..3 {
            let t = scan * 1000;
            assert!(id.should_identify(true, 0, t));
            assert_eq!(id.step(true, 100, 0, t), IdentityAction::Wait);
            assert!(!id.settled);
        }
        // Fourth scan falls back temporarily so the window can appear, and stays unresolved.
        assert!(id.should_identify(true, 0, 3000));
        assert_eq!(id.step(true, 100, 0, 3000), IdentityAction::Fallback(100));
        assert!(id.settled && id.unresolved);

        // Low-frequency retry waits ID_RETRY_MS.
        assert!(!id.should_identify(true, 0, 4000));
        assert!(id.should_identify(true, 0, 5000));
        assert_eq!(id.step(true, 100, 0, 5000), IdentityAction::KeepWaiting);
        assert!(id.unresolved);

        // Waking from dormancy triggers an immediate retry before retry_at.
        assert!(id.should_identify(true, 5200, 5500));
        assert_eq!(id.step(true, 100, 4242, 5500), IdentityAction::Resolved(4242));
        assert!(id.settled && !id.unresolved);

        // Once resolved, steady scans do not re-query until another wake.
        assert!(!id.should_identify(true, 5200, 99999));
        // A later wake after suspend/resume re-checks and adopts a new CoreWindow pid.
        assert!(id.should_identify(true, 60000, 61000));
        assert_eq!(id.step(true, 100, 5353, 61000), IdentityAction::Resolved(5353));
    }
}
