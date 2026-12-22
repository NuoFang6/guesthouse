// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Sheet approval is for the bytes, including a custom ISO. Keep that approval across retries.
//! Check before inspecting the volume and again before booting from machine.json.

use super::{InstallInfo, Progress, RealSteps, Report, Source, Step, StepError, installer_of, windows};
use std::path::PathBuf;

impl RealSteps<'_> {
    pub(super) fn verify_windows_iso(
        &self,
        step: Step,
        info: &InstallInfo,
        approved: &str,
        progress: Progress,
    ) -> Result<bool, StepError> {
        let path = match (step, &info.source) {
            (Step::Fetch, Source::File { path }) => Some(PathBuf::from(path)),
            (Step::InstallSystem, _) => installer_of(&self.folder()),
            _ => None,
        }
        .ok_or_else(|| StepError::coded("bad_installer", "The approved Windows ISO is missing."))?;
        let mut running = true;
        let result = windows::get::recheck(&path, approved, &mut |event| {
            if let windows::get::Progress::Verify(done, total) = event {
                running = progress(Report::Bytes(done, Some(total)));
            }
            running
        });
        if !running {
            return Ok(false);
        }
        result.map_err(|why| {
            StepError::coded(
                "bad_installer",
                format!(
                    "{why} Restore the approved ISO or start a new installation to choose a different image."
                ),
            )
        })?;
        Ok(true)
    }
}
