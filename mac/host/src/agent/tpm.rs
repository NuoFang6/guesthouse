// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.0
//! Manages the per-VM `swtpm` TPM 2.0 emulator subprocess alongside QEMU, a helper record
//! (`helper`). It is started before QEMU and must open its control socket first; `--terminate`
//! ends it when QEMU goes, and an end of its own is only collected.

use super::helper::{Ends, Failed, Grace, Helper};
use super::{Agent, id_of};
use crate::launch::Launch;
use crate::security;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

const SOCKET_WAIT: Duration = Duration::from_secs(5);

impl Agent {
    /// `swtpm` of the machine with run folder `run_dir`; a start adds its arguments and socket.
    fn swtpm(&self, run_dir: &Path) -> Helper {
        let signed = self.shared.config.signed;
        Helper {
            name: "swtpm",
            machine: id_of(run_dir),
            run_dir: run_dir.to_path_buf(),
            program: Arc::new(move || {
                let exe = std::env::current_exe().and_then(fs::canonicalize).ok();
                security::find_swtpm(exe.as_deref(), signed)
            }),
            args: Vec::new(),
            log: security::TPM_LOG_FILE,
            pid_file: security::TPM_PID_FILE,
            socket: None,
            leaves: vec![run_dir.join(security::TPM_SOCKET)],
            in_run_dir: false,
            own_group: false,
            grace: Grace::TERM,
            ends: Ends::Collected,
            slot: None,
        }
    }

    /// Starts `swtpm` when `launch.tpm_state` / `launch.tpm_socket` are configured.
    pub(super) fn start_tpm(&self, launch: &Launch) -> Result<(), String> {
        let (Some(state_dir), Some(socket)) = (&launch.tpm_state, &launch.tpm_socket) else {
            return Ok(());
        };
        fs::create_dir_all(state_dir)
            .map_err(|e| format!("Cannot create TPM state folder {}: {e}", state_dir.display()))?;
        let _ = fs::set_permissions(state_dir, fs::Permissions::from_mode(0o700));

        let log_path = launch.run_dir.join(security::TPM_LOG_FILE);
        let swtpm = Helper {
            args: security::swtpm_args(state_dir, socket, &log_path).into_iter().map(Into::into).collect(),
            socket: Some((socket.clone(), SOCKET_WAIT)),
            ..self.swtpm(&launch.run_dir)
        };
        self.start_helper(&swtpm).map(drop).map_err(|failed| match failed {
            Failed::NotFound => {
                "This machine has vTPM 2.0 enabled, but swtpm was not found (install with: brew install swtpm)."
                    .to_owned()
            }
            Failed::Log(path, e) => format!("Cannot create {}: {e}", path.display()),
            Failed::Spawn(path, e) => format!("Cannot start swtpm ({}): {e}", path.display()),
            Failed::Ended(status, None) => format!("swtpm exited early ({status})."),
            Failed::Ended(_, Some(line)) => format!("swtpm failed to start: {line}"),
            Failed::NoSocket => "swtpm did not open its control socket in time.".to_owned(),
        })
    }

    /// Stops any `swtpm` process recorded in `run_dir`.
    pub(super) fn stop_tpm(&self, run_dir: &Path) {
        self.stop_helper(&self.swtpm(run_dir));
    }
}
