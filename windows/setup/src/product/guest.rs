//! The graphics driver for a Windows machine that runs on a Mac: the driver package, the helper
//! that follows the window's size, and the Kosmodrom panel.

/// Its name, in headings and in Settings > Apps.
pub const NAME: &str = "Guesthouse Graphics";
/// The folder in Program Files: one of its own, as the Mac app keeps other helpers of the guest's
/// in `Guesthouse`, which removing this must leave.
pub const FOLDER: &str = r"Guesthouse\Graphics";
/// Our entry in Settings > Apps.
pub const UNINSTALL_KEY: &str = r"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\GuesthouseGraphics";
/// It has no service of its own: the driver is Windows' to start.
pub const SERVICE: Option<&str> = None;
/// Windows 10 is refused, as it always was.
pub const NEEDS_WINDOWS_11: bool = true;
/// What the welcome page says it is.
pub const SUMMARY: &str = "The graphics driver for this Windows machine on your Mac.";

/// The Kosmodrom panel, from the install folder, its shortcut in Start and the button that
/// opens it.
pub const APP_EXE: &str = r"Kosmodrom\guesthouse-kosm-panel.exe";
pub const APP_NAME: &str = "Kosmodrom";
pub const APP_TITLE: &str = "Kosmodrom";
pub const SHORTCUT: &str = "Kosmodrom.lnk";
pub const SHORTCUT_ABOUT: &str = "Kosmodrom graphics settings";
pub const OPEN_APP: &str = "Open Kosmodrom";

/// A PC's parts, which this has none of.
pub const VIEWER_EXE: &str = r"viewer\remoteman.exe";
pub const SCREEN_HOST_SETUP: &str = r"screen\remoteman-host-setup.exe";
/// The helper that follows the window's size runs from sign-in on, from the install folder; it
/// is ended before its file is replaced, and setup.ps1 starts it again.
pub const ALSO_ENDED: &[(&str, &str)] = &[("GuesthouseResize.exe", "the display helper")];
/// The install folder's folders that hold only this version's files.
pub const OWN_FOLDERS: &[&str] = &["driver", "Kosmodrom", "media"];
pub const OWN_PROGRAMS: &[&str] = &[];
/// Nothing asks whether an install got to its end.
pub const WHOLE: Option<&str> = None;

/// It keeps nothing of the person's.
pub const KEEPS_MACHINES: bool = false;

pub const STOP_TITLE: &str = "What is running";
pub fn stop_caption(uninstall: bool, _app_installed: bool) -> &'static str {
    if uninstall {
        "Kosmodrom and the display helper, closed if they are open"
    } else {
        "Kosmodrom and the display helper, closed first so that their files can be replaced"
    }
}
pub const STOP_WAIT: &str = "";
pub const STOP_REFUSED: &str = "";

pub const SETUP_TITLE: &str = "The graphics driver";
pub const SETUP_CAPTION: &str =
    "setup.ps1 gives Windows the driver, and starts the display helper for whoever is signed in";
pub const UNSETUP_TITLE: &str = "The graphics driver";
pub fn unsetup_caption(_delete_machines: bool) -> &'static str {
    "setup.ps1 takes the driver out of Windows and removes the display helper. The screen goes back to Windows' basic display after a restart"
}
/// What a dry run shows where setup.ps1 would have run.
pub const DRY_INSTALL: &str = "(dry run) the driver given to Windows, the display helper started";
pub const DRY_UNINSTALL: &str = "(dry run) the driver and the display helper removed";
/// setup.ps1 ended with 3010.
pub const RESTART_DETAIL: &str = "Windows has to restart before it uses the driver";
pub const RESTART_NOTICE: &str = "Windows has to restart before it uses the new driver.";
pub const RESTART_LOG: &str = "Windows has to restart before it uses the driver";

/// The welcome page's list.
pub fn installs(has_app: bool, _has_screen: bool) -> Vec<(&'static str, &'static str)> {
    let mut items = vec![
        (
            "The graphics driver",
            "Direct3D, Vulkan and OpenGL on your Mac's graphics card, for the desktop, apps and games.",
        ),
        ("The display helper", "Makes Windows' screen follow the size of its window on the Mac."),
    ];
    if has_app {
        items.push(("Kosmodrom", "The driver's settings, with a shortcut in Start."));
    }
    items
}
/// Under that list.
pub fn welcome_note() -> String {
    "Settings > Apps > Guesthouse Graphics removes it again.".to_string()
}
/// An earlier install is there.
pub const REPLACED: &str = "It is replaced.";

/// The page that asks before removing: its list.
pub fn removes(app_installed: bool) -> Vec<(&'static str, &'static str)> {
    let mut items = vec![
        ("The graphics driver", "Windows shows its basic display after the next restart."),
        ("The display helper", "Stopped, and no longer started at sign-in."),
    ];
    if app_installed {
        items.push(("Kosmodrom", "With its shortcut in Start."));
    }
    items.push(("Settings > Apps", "Its entry."));
    items
}

pub const PROGRESS: &str = "This takes a minute or so. The screen may go black for a moment while Windows changes drivers. The window can be closed when it is done.";
pub fn installed(_has_app: bool) -> &'static str {
    "Windows has the driver."
}
