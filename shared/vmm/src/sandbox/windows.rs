// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! What the VMM takes from itself on Windows, once all it works with is open and the partition is made. The
//! hypervisor's calls go through handles it has by then, and so do its disks, its log and its pipes.
//!
//! Alone it is less than on the other hosts: the process stays the user's, and [`STILL_CAN`] is what that
//! leaves a guest that breaks out. Only whoever starts a process can take that away on Windows, by starting it
//! with `guesthouse_jail::windows::Jail::for_machine`. The log says whether they did, and with
//! `--require-sandbox 1` they have to.
//!
//! Neither way limits how much memory it takes, see `Jail::memory_limit`.

use std::io;
use std::path::Path;

use guesthouse_jail::windows::applied;
use guesthouse_jail::windows::from_inside::{Part, give_up};

use super::{SandboxStatus, enforce_require_sandbox, jail_wanted};

/// Without a container. The third is why `cannot` has other computers in it only for the process itself:
/// Windows' DNS service asks them for whatever name it is asked for.
const STILL_CAN: [&str; 5] = [
    "read what the user can",
    "end the user's programs",
    "have Windows look up names on the network",
    "talk to this PC's own services",
    "put reparse points on the files it has open",
];
/// With a net helper that the VMM started itself. One that is in a jail is given to the VMM by whoever starts both.
const OWN_NET_HELPER: &str = "talk to a net helper that runs as the user in no sandbox";
/// The same in a container.
const STILL_CAN_CONTAINED: [&str; 2] =
    ["read what Windows lets every program read", "change this machine's files"];

/// Confine this process for good, and say in the log to what. A part that Windows doesn't take is named there
/// too, and so is a net helper that this process started itself, if it has an `own_net_helper`. With
/// `require_sandbox` that is an error, and so is a start without a container.
///
/// A file that is to be gone when the process ends has to be opened for that before this, with
/// `FILE_FLAG_DELETE_ON_CLOSE`. Its name can't be removed later.
pub fn enter(require_sandbox: bool, own_net_helper: bool) -> Result<SandboxStatus, String> {
    if !jail_wanted() {
        eprintln!("guesthouse-vmm: sandbox=disabled_dev");
        return enforce_require_sandbox(require_sandbox, SandboxStatus::DisabledByEnv);
    }
    let contained = applied().contained();
    let failed = give_up(&Part::ALL);
    let open = still_can(contained, own_net_helper);
    eprintln!("{}", log_line(&failed, contained, &open));
    enforce_require_sandbox(require_sandbox, status(&failed, contained, &open)).map_err(|refused| {
        if contained { refused } else { format!("{refused}. It has to be started in a container of its own") }
    })
}

/// [`enter`] by the name it has on the other hosts, for a caller that has no file to remove at the end.
pub fn enter_strict(unlink_paths: &[&Path]) -> Result<SandboxStatus, String> {
    if let Some(path) = unlink_paths.first() {
        return Err(format!("a confined process can't remove {} on Windows", path.display()));
    }
    enter(true, false)
}

/// What it can do that it couldn't in a whole sandbox, but for the parts that failed.
fn still_can(contained: bool, own_net_helper: bool) -> Vec<&'static str> {
    let user: &[&str] = if contained { &[] } else { &STILL_CAN };
    user.iter().copied().chain(own_net_helper.then_some(OWN_NET_HELPER)).collect()
}

fn status(failed: &[(Part, io::Error)], contained: bool, open: &[&'static str]) -> SandboxStatus {
    if failed.is_empty() && contained && open.is_empty() {
        SandboxStatus::Applied { unlink_rules: 0 }
    } else {
        let missing = failed.iter().map(|(part, _)| part.name()).chain(open.iter().copied()).collect();
        SandboxStatus::Partial { missing }
    }
}

fn log_line(failed: &[(Part, io::Error)], contained: bool, open: &[&str]) -> String {
    let gone = Part::ALL.iter().filter(|part| !failed.iter().any(|(missing, _)| missing == *part));
    let gone: Vec<&str> = gone.map(|part| part.name()).collect();
    let state = if failed.is_empty() && contained && open.is_empty() { "applied" } else { "partial" };
    let container = if contained { "yes" } else { "no" };
    let mut line = format!(
        "guesthouse-vmm: sandbox={state} container={container} cannot=[{}] still_can=[",
        gone.join(", ")
    );
    for (part, error) in failed {
        line += &format!("{} ({error}), ", part.name());
    }
    let always: &[&str] = if contained { &STILL_CAN_CONTAINED } else { &[] };
    line + &[always, open].concat().join(", ") + "]"
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(failed: &[(Part, io::Error)], contained: bool) -> String {
        log_line(failed, contained, &still_can(contained, false))
    }

    fn state(failed: &[(Part, io::Error)], contained: bool) -> SandboxStatus {
        status(failed, contained, &still_can(contained, false))
    }

    #[test]
    fn a_net_helper_outside_of_the_sandbox_is_named() {
        for contained in [false, true] {
            let open = still_can(contained, true);
            let line = log_line(&[], contained, &open);
            assert!(
                line.contains("sandbox=partial ") && line.ends_with(&format!(", {OWN_NET_HELPER}]")),
                "{line}"
            );
            let refused = enforce_require_sandbox(true, status(&[], contained, &open)).unwrap_err();
            assert!(refused.contains(OWN_NET_HELPER), "{refused}");
        }
        assert!(!line(&[], false).contains("net helper"));
    }

    #[test]
    fn the_log_names_what_the_guest_is_left_with() {
        let plain = line(&[], false);
        let start = "guesthouse-vmm: sandbox=partial container=no cannot=[start programs, make code, ";
        assert!(plain.starts_with(start), "{plain}");
        assert!(plain.ends_with(&format!(" still_can=[{}]", STILL_CAN.join(", "))), "{plain}");
        let contained = line(&[], true);
        let start = "guesthouse-vmm: sandbox=applied container=yes cannot=[start programs, make code, ";
        assert!(contained.starts_with(start) && !contained.contains("the user"), "{contained}");
        let words = Part::ALL
            .map(Part::name)
            .into_iter()
            .chain(STILL_CAN)
            .chain(STILL_CAN_CONTAINED)
            .chain([OWN_NET_HELPER]);
        assert!(words.into_iter().all(|words| !words.contains(',')), "one of them reads as two");
    }

    #[test]
    fn a_required_sandbox_has_every_part_and_a_container() {
        assert_eq!(state(&[], true), SandboxStatus::Applied { unlink_rules: 0 });
        assert!(enforce_require_sandbox(true, state(&[], true)).is_ok());
        let refused = enforce_require_sandbox(true, state(&[], false)).unwrap_err();
        assert!(refused.contains("--require-sandbox 1") && refused.contains(STILL_CAN[0]), "{refused}");
        assert!(enforce_require_sandbox(false, state(&[], false)).is_ok());

        for part in Part::ALL {
            let failed = [(part, io::Error::from_raw_os_error(5))];
            let line = line(&failed, true);
            let (cannot, still) = line.split_once(" still_can=[").unwrap();
            assert!(cannot.starts_with("guesthouse-vmm: sandbox=partial container=yes cannot=["), "{line}");
            assert!(!cannot.contains(part.name()) && still.starts_with(part.name()), "{line}");
            assert_eq!(state(&failed, true), SandboxStatus::Partial { missing: vec![part.name()] });
            let refused = enforce_require_sandbox(true, state(&failed, true)).unwrap_err();
            assert!(refused.contains(part.name()), "{refused}");
        }
    }
}
