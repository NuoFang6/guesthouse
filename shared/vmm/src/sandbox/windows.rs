// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! What the VMM takes from itself on Windows, once all it works with is open and the partition is made. The
//! hypervisor's calls go through handles it has by then, and so do its disks, its log and its pipes.
//!
//! Alone it is less than on the other hosts: the process stays the user's, and [`STILL_CAN`] is what that
//! leaves a guest that breaks out. Only whoever starts a process can take that away on Windows, by starting it
//! with `guesthouse_jail::windows::Jail::for_machine`. The log says whether they did.

use std::io;
use std::path::Path;

use guesthouse_jail::windows::applied;
use guesthouse_jail::windows::from_inside::{Part, give_up};

use super::{SandboxStatus, enforce_require_sandbox, jail_wanted};

const STILL_CAN: &str = "read what the user can, end the user's programs, talk to this PC's own services";
/// The same in a container.
const STILL_CAN_CONTAINED: &str = "read what Windows lets every program read, change this machine's files";

/// Confine this process for good, and say in the log to what. A part that Windows doesn't take is named there
/// too, and with `require_sandbox` it is an error.
///
/// A file that is to be gone when the process ends has to be opened for that before this, with
/// `FILE_FLAG_DELETE_ON_CLOSE`. Its name can't be removed later.
pub fn enter(require_sandbox: bool) -> Result<SandboxStatus, String> {
    if !jail_wanted() {
        eprintln!("guesthouse-vmm: sandbox=disabled_dev");
        return enforce_require_sandbox(require_sandbox, SandboxStatus::DisabledByEnv);
    }
    let failed = give_up(&Part::ALL);
    eprintln!("{}", log_line(&failed, applied().app_container));
    enforce_require_sandbox(require_sandbox, status(&failed))
}

/// [`enter`] by the name it has on the other hosts, for a caller that has no file to remove at the end.
pub fn enter_strict(unlink_paths: &[&Path]) -> Result<SandboxStatus, String> {
    if let Some(path) = unlink_paths.first() {
        return Err(format!("a confined process can't remove {} on Windows", path.display()));
    }
    enter(true)
}

fn status(failed: &[(Part, io::Error)]) -> SandboxStatus {
    if failed.is_empty() {
        SandboxStatus::Applied { unlink_rules: 0 }
    } else {
        SandboxStatus::Partial { missing: failed.iter().map(|(part, _)| part.name()).collect() }
    }
}

fn log_line(failed: &[(Part, io::Error)], contained: bool) -> String {
    let gone = Part::ALL.iter().filter(|part| !failed.iter().any(|(missing, _)| missing == *part));
    let gone: Vec<&str> = gone.map(|part| part.name()).collect();
    let state = if failed.is_empty() { "applied" } else { "partial" };
    let container = if contained { "yes" } else { "no" };
    let mut line = format!(
        "guesthouse-vmm: sandbox={state} container={container} cannot=[{}] still_can=[",
        gone.join(", ")
    );
    for (part, error) in failed {
        line += &format!("{} ({error}), ", part.name());
    }
    line + if contained { STILL_CAN_CONTAINED } else { STILL_CAN } + "]"
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_part_that_did_not_take_is_named_and_refused_where_the_sandbox_is_required() {
        let all = log_line(&[], false);
        assert!(
            all.starts_with(
                "guesthouse-vmm: sandbox=applied container=no cannot=[start programs, make code, "
            ),
            "{all}"
        );
        assert!(all.ends_with(&format!("still_can=[{STILL_CAN}]")), "{all}");
        let contained = log_line(&[], true);
        assert!(contained.contains(" container=yes ") && !contained.contains("the user"), "{contained}");
        assert_eq!(status(&[]), SandboxStatus::Applied { unlink_rules: 0 });

        for part in Part::ALL {
            let failed = [(part, io::Error::from_raw_os_error(5))];
            let line = log_line(&failed, false);
            let (cannot, still) = line.split_once(" still_can=[").unwrap();
            assert!(cannot.starts_with("guesthouse-vmm: sandbox=partial container=no cannot=["), "{line}");
            assert!(!cannot.contains(part.name()) && still.starts_with(part.name()), "{line}");
            assert_eq!(enforce_require_sandbox(false, status(&failed)), Ok(status(&failed)));
            let refused = enforce_require_sandbox(true, status(&failed)).unwrap_err();
            assert!(refused.contains("--require-sandbox 1") && refused.contains(part.name()), "{refused}");
        }
    }
}
