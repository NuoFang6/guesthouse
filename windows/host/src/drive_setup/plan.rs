//! The changes the setup makes, in words, from `drive-setup.list` beside the script, and the
//! manifest the setup leaves, as the host reads it back from the setup's disk.

use super::SETUP_LABEL;
use super::entry::Boot;

/// The setup's own list of its changes, a line each: families, a tab, the words.
pub const LIST: &str = include_str!("../../guest/linux/drive/drive-setup.list");

/// The changes the setup makes on a system of `family`, in the list's order.
pub fn system_changes(family: &str) -> Vec<String> {
    LIST.lines()
        .filter(|line| !line.starts_with('#') && !line.trim().is_empty())
        .filter_map(|line| line.split_once('\t'))
        .filter(|(families, _)| *families == "all" || families.split(',').any(|f| f == family))
        .map(|(_, words)| words.to_owned())
        .collect()
}

/// How the boot that sets the system up is made, in words: on Guesthouse's own disk, with the EFI
/// partition only read.
pub fn boot_changes(boot: &Boot) -> Vec<String> {
    let copied = match boot {
        Boot::SystemdBoot(plan) => format!(
            "Copies the system's systemd-boot, kernel ({}) and initramfs onto it, with an entry like {} that also runs the setup and then powers off.",
            plan.linux.trim_start_matches('/'),
            plan.from
        ),
        Boot::Grub(plan) => format!(
            "Copies the system's GRUB ({}) onto it, with settings that start the system's newest kernel with the setup and then power off.",
            plan.image
        ),
    };
    vec![
        format!(
            "The EFI partition isn't changed: Guesthouse only reads it. The setup's boot starts from a small disk of Guesthouse's own ({SETUP_LABEL}) instead, which is attached for that boot only."
        ),
        copied,
        "The disk also holds the setup's files and the host's GPU files. For that boot the machine doesn't see the EFI partition; the disk stands in for it where the system mounts it.".into(),
    ]
}

/// One line of the setup's manifest (`drive-manifest.sh`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Change {
    Added(String),
    Changed(String),
    Tree(String),
    Aside(String),
    Folder(String),
    Unit(String),
    Dkms(String),
    Package(String),
    Rebuild(String),
}

impl Change {
    /// The change in words, as the removal would take it back.
    pub fn undo_words(&self) -> String {
        match self {
            Change::Added(path) | Change::Tree(path) => format!("Removes {path}"),
            Change::Changed(path) | Change::Aside(path) => format!("Puts back {path} as it was"),
            Change::Folder(path) => format!("Removes the folder {path} if it's empty"),
            Change::Unit(name) => format!("Disables {name}"),
            Change::Dkms(module) => format!("Removes the DKMS module {module} from every kernel"),
            Change::Package(name) => format!("Marks the package {name} as no longer needed"),
            Change::Rebuild(what) => format!("Runs {what} again"),
        }
    }
}

pub const MANIFEST_HEADER: &str = "# guesthouse drive manifest 1";

/// The manifest's line (`drive-manifest.sh`) for a guest mode that stays off on Guesthouse's own VMM while that has
/// no GPU-PV. An older one is on there, and draws the desktop where nobody sees it.
pub const KNOWS_THE_OWN_VMM: &str = "# its guest mode knows Guesthouse's own VMM";

/// The manifest's changes, in the order they were made. A manifest of another version, or a line
/// it doesn't know, is refused, as its undo wouldn't be what this says.
pub fn parse_manifest(text: &str) -> Result<Vec<Change>, String> {
    let mut lines = text.lines();
    if lines.next().map(str::trim_end) != Some(MANIFEST_HEADER) {
        return Err("The setup's list of changes isn't one this Guesthouse reads.".into());
    }
    lines
        .filter(|line| !line.trim().is_empty() && !line.starts_with('#'))
        .map(|line| {
            let (kind, what) =
                line.split_once(' ').filter(|(_, what)| !what.is_empty() && !what.contains(' ')).ok_or_else(
                    || format!("A line of the setup's list isn't one this Guesthouse reads: {line}"),
                )?;
            let what = what.to_owned();
            let path = |what: String| {
                if what.starts_with('/') {
                    Ok(what)
                } else {
                    Err(format!("Not a whole path in the setup's list: {line}"))
                }
            };
            Ok(match kind {
                "add" => Change::Added(path(what)?),
                "change" => Change::Changed(path(what)?),
                "tree" => Change::Tree(path(what)?),
                "aside" => Change::Aside(path(what)?),
                "dir" => Change::Folder(path(what)?),
                "unit" => Change::Unit(what),
                "dkms" => Change::Dkms(what),
                "package" => Change::Package(what),
                "rebuild" => Change::Rebuild(what),
                _ => {
                    return Err(format!(
                        "A line of the setup's list isn't one this Guesthouse reads: {line}"
                    ));
                }
            })
        })
        .collect()
}

/// What the removal would do, last change first, from the manifest the setup left.
pub fn removal_changes(changes: &[Change]) -> Vec<String> {
    changes
        .iter()
        .rev()
        .filter(|change| !matches!(change, Change::Folder(_)))
        .map(Change::undo_words)
        .collect()
}
