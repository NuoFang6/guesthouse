//! New Machine as the Mac and Linux apps ask it, the first run, and a machine's installation. States,
//! in the words of the app that `GUESTHOUSE_APP_HOST` names where the two differ:
//!
//! - `new-kinds`: the first step. `new-windows`: Windows, its installer read. `new-ubuntu`: a Linux.
//!   `new-disc`: a disc not chosen yet. `new-creating`: the machine being made.
//! - Linux: `new-android`, `new-intel` (the card's driver missing), `new-recipe` (its text to agree to).
//! - Mac: `new-get` (the way to Microsoft's installer), `new-loading` (it loading), `new-unknown` (an
//!   ISO that is not known).
//! - `setup-check`, `setup-driver`, `setup-done`: the first run.
//! - `install-windows`, `install-linux`, `install-failed`, `install-done`: a machine's installation, as
//!   the Mac app shows it.
//! - The Windows app's New Machine: `new-iso`, `new-drive` (a drive to start from), `new-making`,
//!   `new-refused` and `new-native` (on Guesthouse's own VMM, which changed the card).

mod details;
mod install;
mod setup;
mod windows_app;

pub use windows_app::systems;

use guesthouse_ui::AppModel;
use guesthouse_ui::areas::new_machine::{DetailsVm, KindVm, NewMachineDialogVm, RecipeViewerVm};

/// Shows the state named `state`, if it is one of these.
pub fn stage(model: &mut AppModel, state: &str) {
    // Only the Mac app has these settings.
    let mac = model.areas.dialogs.mac_settings.is_some();
    let area = &mut model.areas.new_machine;
    let mut asked = |details: DetailsVm| area.dialog = Some(second_step(details));
    match state {
        "new-kinds" => area.dialog = Some(first_step(if mac { &MAC_KINDS } else { &LINUX_KINDS })),
        "new-windows" if mac => asked(details::mac_windows("ready")),
        "new-windows" => asked(details::windows()),
        "new-ubuntu" if mac => asked(details::mac_linux()),
        "new-ubuntu" => asked(details::ubuntu()),
        "new-disc" => asked(details::no_disc()),
        "new-get" => asked(details::mac_windows("get")),
        "new-loading" => asked(details::mac_windows("loading")),
        "new-unknown" => asked(details::mac_windows("unknown")),
        "new-android" => asked(details::android()),
        "new-intel" => asked(details::intel()),
        "new-creating" => {
            let mut dialog = second_step(if mac { details::mac_linux() } else { details::windows() });
            (dialog.creating, dialog.can_create) = (true, false);
            area.dialog = Some(dialog);
        }
        "new-recipe" => {
            asked(details::windows());
            area.viewer = Some(recipe());
        }
        "setup-check" => area.setup = Some(setup::check()),
        "setup-driver" => area.setup = Some(setup::driver()),
        "setup-done" => area.setup = Some(guesthouse_ui::areas::new_machine::SetupVm::Done),
        "install-windows" | "install-linux" | "install-failed" | "install-done" => {
            install::stage(model, state);
        }
        _ => windows_app::stage(model, state),
    }
}

type Kind = (&'static str, &'static str, bool);

const LINUX_KINDS: [Kind; 6] = [
    ("Windows", "With the GPU. From a Windows disc.", false),
    ("Ubuntu", "Installs itself, with the GPU.", false),
    ("Android", "Its own image. Play services if you want them.", true),
    ("macOS", "Apple's installer is downloaded.", true),
    ("Another System", "Any disc, installed by hand.", false),
    ("Import", "A machine exported from Guesthouse.", false),
];

const MAC_KINDS: [Kind; 5] = [
    ("Install Windows", "Windows 11 ARM64 Express with Kosmodrom and Guesthouse Tools", false),
    (
        "Express Linux Install",
        "Ubuntu, Debian or Fedora ARM64 with automatic setup and a graphics driver",
        false,
    ),
    (
        "Custom Linux ISO",
        "Use the installer on an ARM64 UEFI ISO. Driver support varies by distribution.",
        false,
    ),
    ("Use an Existing Disk", "Create a VM from an existing .img / .raw / .qcow2 disk image", false),
    ("Import .guesthouse Machine", "Import an exported .guesthouse bundle", false),
];

fn first_step(kinds: &[Kind]) -> NewMachineDialogVm {
    let kind = |(title, note, preview): &Kind| KindVm {
        title: (*title).to_owned(),
        note: (*note).to_owned(),
        preview: *preview,
    };
    NewMachineDialogVm {
        kinds: Some(kinds.iter().map(kind).collect()),
        details: None,
        note: None,
        can_create: false,
        creating: false,
    }
}

fn second_step(details: DetailsVm) -> NewMachineDialogVm {
    let mac_windows = details.windows_iso.is_some();
    let waits = details.windows_iso.as_ref().is_some_and(|iso| {
        // Until the installer is here and known, there is nothing to make a machine of.
        iso.paste || iso.confirm || iso.progress.is_some()
    });
    NewMachineDialogVm {
        kinds: None,
        can_create: details.ready && !waits,
        details: Some(details),
        note: mac_windows.then(|| {
            "Guesthouse checks the ISO’s SHA-256. Kosmodrom uses test signing. Without TPM and Secure Boot, \
             Microsoft support and updates are not guaranteed."
                .to_owned()
        }),
        creating: false,
    }
}

/// A recipe of the user's own, whose script is read before it runs.
fn recipe() -> RecipeViewerVm {
    let text = "Windows with room for games, and Steam.\n\
                \n\
                It is one of your own, from ~/.config/guesthouse/recipes/games.toml.\n\
                \n\
                Settings: 8 cores, 16 GiB of memory, 256 GiB of disk.\n\
                Lean Windows.\n\
                \n\
                Packages, from winget:\n\
                \x20 Valve.Steam\n\
                \n\
                A script, run as the administrator once Windows is installed:\n\
                \x20 $keep = 'C:\\Program Files (x86)\\Steam\\steamapps'\n\
                \x20 New-Item -ItemType Directory -Force -Path $keep | Out-Null\n\
                \x20 powercfg /change standby-timeout-ac 0\n\
                \x20 reg add HKCU\\Software\\Valve\\Steam /v StartupMode /t REG_DWORD /d 0 /f\n";
    RecipeViewerVm { title: "Games".to_owned(), text: text.to_owned(), yes: Some("Create".to_owned()) }
}
