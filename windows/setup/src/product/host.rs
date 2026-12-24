//! Guesthouse for a Windows PC: the service, the app, and what a machine's screen needs.

/// Its name, in headings and in Settings > Apps.
pub const NAME: &str = "Guesthouse";
/// The folder in Program Files.
pub const FOLDER: &str = "Guesthouse";
/// Our entry in Settings > Apps.
pub const UNINSTALL_KEY: &str = r"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\Guesthouse";
/// The service setup.ps1 registers, stopped before its files are replaced.
pub const SERVICE: Option<&str> = Some("Guesthouse");
/// Windows 10 is refused: setup.ps1 checks for Windows 11 too.
pub const NEEDS_WINDOWS_11: bool = true;
/// What the welcome page says it is.
pub const SUMMARY: &str = "Windows and Linux machines that use your graphics card.";

/// The app, from the install folder, its shortcut in Start and the button that opens it.
pub const APP_EXE: &str = r"app\guesthouse-app.exe";
pub const APP_NAME: &str = "the Guesthouse app";
pub const APP_TITLE: &str = "Guesthouse app";
pub const SHORTCUT: &str = "Guesthouse.lnk";
pub const SHORTCUT_ABOUT: &str = "Guesthouse: Windows and Linux machines with your graphics card";
pub const OPEN_APP: &str = "Open Guesthouse";

/// remoteman's viewer, from the install folder, which the app starts to show a Windows guest's
/// screen: its release zip unpacked into `viewer\`.
pub const VIEWER_EXE: &str = r"viewer\remoteman.exe";
/// remoteman's host's installer, from the install folder, as remoteman releases it: the service
/// runs it in each Windows guest.
pub const SCREEN_HOST_SETUP: &str = r"screen\remoteman-host-setup.exe";
/// Programs from the install folder, other than the app, ended before their files are replaced.
pub const ALSO_ENDED: &[(&str, &str)] = &[(VIEWER_EXE, "remoteman's viewer")];
/// The install folder's folders that hold only this version's files: what an earlier install put
/// in them and this one doesn't have is deleted, so that an install without the screen leaves no
/// old remoteman for the service to give a guest, and one without Guesthouse's own VMM leaves no old
/// firmware for a new machine to start from.
pub const OWN_FOLDERS: &[&str] = &["app", "viewer", "screen", "firmware", "licences"];
/// The same for programs beside the service: those of Guesthouse's own VMM, whose licences go with that folder.
pub const OWN_PROGRAMS: &[&str] = &[
    "guesthouse-vmm.exe",
    "guesthouse-kosm-helper.exe",
    "guesthouse-camera-helper.exe",
    "guesthouse-tpm.exe",
    "guesthouse-folders.exe",
];
/// Written last, with the version, once every file was read back, and deleted before the first one changes. Without it
/// the service starts no machine on Guesthouse's own VMM, whose programs and firmware have to be of one version
/// (`is_whole` in `windows/host/src/windows/native_vmm.rs`).
pub const WHOLE: Option<&str> = Some("installed.txt");

/// It keeps machines in `C:\ProgramData`, which removing it may delete if the person asks.
pub const KEEPS_MACHINES: bool = true;

pub const STOP_TITLE: &str = "The running service";
pub fn stop_caption(uninstall: bool, app_installed: bool) -> &'static str {
    if uninstall {
        "Stopped, with the app if it is open. Each running machine is asked to shut down, which can take a minute"
    } else if app_installed {
        "Stopped first, with the app, so that their files can be replaced. Each running machine is asked to shut down, which can take a minute"
    } else {
        "Stopped first, so that its files can be replaced. Each running machine is asked to shut down, which can take a minute"
    }
}
pub const STOP_WAIT: &str =
    "Waiting for the service to stop: it asks each running machine to shut down first";
pub const STOP_REFUSED: &str =
    "A machine may still be shutting down. Shut the machines down, or wait a little, and try again";

pub const SETUP_TITLE: &str = "Virtual Machine Platform and the service";
pub const SETUP_CAPTION: &str = "setup.ps1 checks for Windows 11, turns on Virtual Machine Platform if it is off (never Hyper-V), and registers and starts the Guesthouse service";
pub const UNSETUP_TITLE: &str = "The service";
pub fn unsetup_caption(delete_machines: bool) -> &'static str {
    if delete_machines {
        "setup.ps1 removes the service, and deletes your machines too, as you chose"
    } else {
        "setup.ps1 removes the service. Your machines are not touched"
    }
}
/// What a dry run shows where setup.ps1 would have run.
pub const DRY_INSTALL: &str =
    "(dry run) Windows 11 and Virtual Machine Platform checked, the service registered and started";
pub const DRY_UNINSTALL: &str = "(dry run) the service stopped and removed";
/// setup.ps1 ended with 3010.
pub const RESTART_DETAIL: &str =
    "Virtual Machine Platform is on now. Windows has to restart before a machine can run";
pub const RESTART_NOTICE: &str =
    "Virtual Machine Platform was turned on, and Windows has to restart before a machine can run.";
pub const RESTART_LOG: &str = "Windows has to restart before a machine can run";

/// The welcome page's list.
pub fn installs(has_app: bool, has_screen: bool) -> Vec<(&'static str, &'static str)> {
    let mut items = vec![
        (
            "The Guesthouse service",
            "Starts with Windows and keeps your machines. It runs as the system, as the machines need it to.",
        ),
        (
            "Virtual Machine Platform",
            "The Windows feature the machines run on. It is turned on if it is off, and then Windows has to restart before a machine can run. Hyper-V is not turned on.",
        ),
    ];
    if has_app {
        items.push(("The Guesthouse app", "Where you make and run machines, with a shortcut in Start."));
    }
    if has_screen {
        items.push((
            "A Windows machine's screen",
            "remoteman: its host, which each Windows machine is given, and its viewer, which shows the machine's screen here.",
        ));
    }
    items
}
/// Under that list.
#[cfg(windows)]
pub fn welcome_note() -> String {
    format!(
        "Your machines are kept in {}, and an update leaves them alone. Settings > Apps > Guesthouse removes the rest again.",
        crate::system::data_dir().display()
    )
}
/// An earlier install is there.
pub const REPLACED: &str = "It is replaced; your machines are kept.";

/// The page that asks before removing: its list.
pub fn removes(app_installed: bool) -> Vec<(&'static str, &'static str)> {
    let mut items = vec![(
        "The Guesthouse service",
        "Stopped first. Each running machine is asked to shut down, which can take a minute.",
    )];
    if app_installed {
        items.push(("The Guesthouse app", "With its shortcut in Start."));
    }
    items.push(("Settings > Apps", "Its entry."));
    items
}

pub const PROGRESS: &str = "This takes a minute or so, longer if machines are running or Windows has to turn a feature on. The window can be closed when it is done.";
pub fn installed(has_app: bool) -> &'static str {
    if has_app {
        "The service is running and starts with Windows. Open the app to make a machine."
    } else {
        "The service is running and starts with Windows."
    }
}
