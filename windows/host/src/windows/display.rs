//! Guesthouse's own screen in a Windows guest: what the viewer's picture and input need there.
//! The display driver, which the picture comes from, and the session helper, which gives the
//! viewer's keys and pointer to Windows, are in the program's guest folder, and go into the guest's
//! `C:\Guesthouse\display` before each start with the script that installs them
//! (`guest/display.ps1`, which `report.ps1` runs as SYSTEM).
//!
//! The driver is a build's DLL and INF, which aren't in git: a program folder without them still
//! gives the helper, and says the guest has no screen of ours.
//!
//! A guest with Guesthouse Tools (guest/windows-tools) has the driver and the helper, signed, in
//! `C:\Program Files\Guesthouse`. Where those are the very files the host would give, none are
//! given, a copy given before goes, and `display.ps1` uses the installed ones.
//!
//! Guesthouse's own VMM shows the guest's picture itself. A guest there gets the helper alone, which an MCP client's
//! text for the clipboard goes to.

use std::path::{Path, PathBuf};

use guesthouse_hcs::guest_volume::GuestVolume;

use crate::events::Sink;

/// Installs the driver and has the helper start with Windows, in the guest.
const SCRIPT: &str = include_str!("../../guest/display.ps1");
/// The driver's own installer and settings, as its folder has them.
const INSTALLER: &str = include_str!("../../../../guest/drivers/windows-display/setup/sign-and-install.ps1");
const SETTINGS: &str = include_str!("../../../../guest/drivers/windows-display/vdd_settings.xml");
/// The helper, from the program's folder.
const HELPER: &str = r"guest\guesthouse-screen-helper.exe";
/// The folder of a build of the driver, from the program's folder, and the two files it's made of.
const DRIVER_FOLDER: &str = r"guest\display-driver";
const DRIVER_FILES: [&str; 2] = ["GuesthouseDisplay.dll", "GuesthouseDisplay.inf"];
/// The catalog a release makes and signs for those two, optional: without one, the guest signs the
/// build itself (`sign-and-install.ps1`).
const CATALOG_FILE: &str = "GuesthouseDisplay.cat";
/// Where the guest has it all, from the root of its Windows volume: `display.ps1` names it as
/// `C:\Guesthouse\display`, and `report.ps1` the script in it.
pub(crate) const GUEST_FOLDER: &str = r"Guesthouse\display";
const SCRIPT_NAME: &str = "display.ps1";
const HELPER_NAME: &str = "guesthouse-screen-helper.exe";
/// Has the script leave the driver alone.
const NO_DRIVER_NAME: &str = "no-driver.txt";
/// The driver's files in the guest's folder, where `sign-and-install.ps1` looks for them.
const PACKAGE: &str = "pkg";
/// Where Guesthouse Tools installs, from the root of the guest's volume: the helper in it, the
/// driver's folder as the Linux host lays it out, with `pkg` in it.
const INSTALLED: &str = r"Program Files\Guesthouse";
const INSTALLED_DRIVER: &str = r"Program Files\Guesthouse\idd";

/// Gives the guest what its screen needs, from the folder the program is in.
pub(super) fn give(guest: &GuestVolume, sink: &dyn Sink) -> Result<(), String> {
    give_from(beside().as_deref(), guest, sink)
}

/// Gives the guest the helper alone, for Guesthouse's own VMM.
pub(super) fn give_helper(guest: &GuestVolume, sink: &dyn Sink) -> Result<(), String> {
    give_helper_from(beside().as_deref(), guest, sink)
}

#[allow(clippy::disallowed_methods)] // the host's own files, not a guest's disk
fn beside() -> Option<PathBuf> {
    std::env::current_exe().ok().and_then(|exe| Some(exe.parent()?.to_path_buf()))
}

#[allow(clippy::disallowed_methods)] // the host's own files, not a guest's disk
fn give_helper_from(beside: Option<&Path>, guest: &GuestVolume, sink: &dyn Sink) -> Result<(), String> {
    let folder = Path::new(GUEST_FOLDER);
    let said = |error: std::io::Error| error.to_string();
    guest.create_dir_all(folder).map_err(said)?;
    guest
        .write(folder.join(NO_DRIVER_NAME), "Guesthouse's own VMM shows the screen itself.\n")
        .map_err(said)?;
    guest.write(folder.join(SCRIPT_NAME), SCRIPT).map_err(said)?;
    let to = folder.join(HELPER_NAME);
    let why = match beside.map(|beside| beside.join(HELPER)).filter(|path| path.is_file()) {
        None => format!("its helper ({HELPER}) isn't beside the service"),
        Some(from) if installed_is(guest, &from, &Path::new(INSTALLED).join(HELPER_NAME)) => {
            installed_instead(guest, &[to], "the screen's helper", sink);
            return Ok(());
        }
        Some(from) => match super::copy_if_changed(&from, guest, &to) {
            Ok(true) => {
                sink.note(format!("The guest has the screen's helper, from {}.", from.display()));
                return Ok(());
            }
            Ok(false) => return Ok(()),
            Err(error) => format!("its helper wasn't copied: {error}"),
        },
    };
    sink.problem(format!("An MCP client can't set the guest's clipboard: {why}."));
    Ok(())
}

/// As [`give`], from `beside`. A file the host hasn't got is said, and leaves the guest without a
/// screen of ours, never without a boot.
#[allow(clippy::disallowed_methods)] // the host's own files, not a guest's disk
fn give_from(beside: Option<&Path>, guest: &GuestVolume, sink: &dyn Sink) -> Result<(), String> {
    let folder = Path::new(GUEST_FOLDER);
    let said = |error: std::io::Error| error.to_string();
    guest.create_dir_all(folder.join(PACKAGE)).map_err(said)?;
    let _ = guest.remove_file(folder.join(NO_DRIVER_NAME));
    guest.write(folder.join(SCRIPT_NAME), SCRIPT).map_err(said)?;
    guest.write(folder.join("sign-and-install.ps1"), INSTALLER).map_err(said)?;
    guest.write(folder.join("vdd_settings.xml"), SETTINGS).map_err(said)?;
    let source = |from: &str| beside.map(|beside| beside.join(from)).filter(|path| path.is_file());
    let mut copies = Vec::new();
    let helper = source(HELPER);
    if helper
        .as_deref()
        .is_some_and(|from| installed_is(guest, from, &Path::new(INSTALLED).join(HELPER_NAME)))
    {
        installed_instead(guest, &[folder.join(HELPER_NAME)], "the screen's helper", sink);
    } else {
        copies.push((helper, folder.join(HELPER_NAME), HELPER.to_owned(), "the screen's helper"));
    }
    let driver: Vec<_> =
        DRIVER_FILES.iter().map(|name| source(&format!(r"{DRIVER_FOLDER}\{name}"))).collect();
    let catalog = source(&format!(r"{DRIVER_FOLDER}\{CATALOG_FILE}"));
    let installed_driver = DRIVER_FILES.iter().zip(&driver).all(|(name, from)| {
        from.as_deref().is_some_and(|from| {
            installed_is(guest, from, &Path::new(INSTALLED_DRIVER).join(PACKAGE).join(name))
        })
    }) && catalog.as_deref().is_none_or(|from| {
        installed_is(guest, from, &Path::new(INSTALLED_DRIVER).join(PACKAGE).join(CATALOG_FILE))
    });
    if installed_driver {
        let mut given: Vec<_> = DRIVER_FILES.iter().map(|name| folder.join(PACKAGE).join(name)).collect();
        given.push(folder.join(PACKAGE).join(CATALOG_FILE));
        installed_instead(guest, &given, "Guesthouse's display driver", sink);
    } else if driver.iter().all(Option::is_some) {
        for (name, from) in DRIVER_FILES.iter().zip(driver) {
            let named = format!(r"{DRIVER_FOLDER}\{name}");
            copies.push((from, folder.join(PACKAGE).join(name), named, "Guesthouse's display driver"));
        }
        let guest_catalog = folder.join(PACKAGE).join(CATALOG_FILE);
        if let Some(from) = catalog {
            let named = format!(r"{DRIVER_FOLDER}\{CATALOG_FILE}");
            copies.push((Some(from), guest_catalog, named, "Guesthouse's display driver catalog"));
        } else if guest.is_file(&guest_catalog)
            && let Err(error) = guest.remove_file(&guest_catalog)
        {
            sink.problem(format!("The guest's screen: an older display driver catalog stays: {error}"));
        }
    } else {
        // Half a build is no build, and one the guest was given before stays.
        sink.problem(format!(
            "The guest has no screen from this build of Guesthouse: its display driver ({DRIVER_FOLDER}) isn't beside the service."
        ));
    }
    for (from, to, named, what) in copies {
        let Some(from) = from else {
            sink.problem(format!(
                "The guest's screen takes no keys or pointer: {what} ({named}) isn't beside the service."
            ));
            continue;
        };
        match super::copy_if_changed(&from, guest, &to) {
            Ok(true) => sink.note(format!("The guest has {what}, from {}.", from.display())),
            Ok(false) => {}
            Err(error) => sink.problem(format!("The guest's screen: {what} wasn't copied: {error}")),
        }
    }
    Ok(())
}

/// Whether the guest's install has `from`'s very bytes at `installed`.
#[allow(clippy::disallowed_methods)] // the host's own files, not a guest's disk
fn installed_is(guest: &GuestVolume, from: &Path, installed: &Path) -> bool {
    let Ok(given) = std::fs::read(from) else { return false };
    guest.read(installed, given.len() as u64 + 1).is_ok_and(|kept| kept == given)
}

/// The guest's install has these files as the host would give them: a copy given before goes, so
/// `display.ps1` takes the installed one.
fn installed_instead(guest: &GuestVolume, given: &[PathBuf], what: &str, sink: &dyn Sink) {
    let mut removed = false;
    for file in given.iter().filter(|file| guest.is_file(file)) {
        match guest.remove_file(file) {
            Ok(()) => removed = true,
            Err(error) => sink.problem(format!("The guest's screen: {what} given before stays: {error}")),
        }
    }
    if removed {
        sink.note(format!("The guest has {what} from Guesthouse Tools, the same as this build's."));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::events::{Event, Kept};

    fn problems(sink: &Kept) -> usize {
        sink.0.lock().unwrap().iter().filter(|event| matches!(event, Event::Problem(_))).count()
    }

    fn scratch(name: &str) -> (std::path::PathBuf, std::path::PathBuf) {
        let base = std::env::temp_dir().join(format!("gh-give-display-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let (program, volume) = (base.join("program"), base.join("volume"));
        std::fs::create_dir_all(program.join(DRIVER_FOLDER)).unwrap();
        std::fs::create_dir_all(&volume).unwrap();
        (program, volume)
    }

    #[test]
    fn the_guest_is_given_the_helper_the_driver_and_what_installs_them() {
        let (program, volume) = scratch("given");
        std::fs::write(program.join(HELPER), "helper").unwrap();
        for name in DRIVER_FILES {
            std::fs::write(program.join(DRIVER_FOLDER).join(name), name).unwrap();
        }
        let sink = Kept::default();
        give_from(Some(&program), &GuestVolume::open(&volume).unwrap(), &sink).unwrap();
        let folder = volume.join(GUEST_FOLDER);
        assert_eq!(std::fs::read_to_string(folder.join(SCRIPT_NAME)).unwrap(), SCRIPT);
        assert_eq!(std::fs::read_to_string(folder.join("sign-and-install.ps1")).unwrap(), INSTALLER);
        assert_eq!(std::fs::read_to_string(folder.join("vdd_settings.xml")).unwrap(), SETTINGS);
        assert_eq!(std::fs::read_to_string(folder.join(HELPER_NAME)).unwrap(), "helper");
        for name in DRIVER_FILES {
            assert_eq!(std::fs::read_to_string(folder.join(PACKAGE).join(name)).unwrap(), name);
        }
        assert_eq!(problems(&sink), 0);
        let _ = std::fs::remove_dir_all(program.parent().unwrap());
    }

    #[test]
    fn a_guest_of_the_own_vmm_is_given_the_helper_alone() {
        let (program, volume) = scratch("alone");
        for name in DRIVER_FILES {
            std::fs::write(program.join(DRIVER_FOLDER).join(name), name).unwrap();
        }
        let (sink, folder) = (Kept::default(), volume.join(GUEST_FOLDER));
        let guest = GuestVolume::open(&volume).unwrap();
        // A program folder without it keeps no machine from starting.
        give_helper_from(Some(&program), &guest, &sink).unwrap();
        assert_eq!(problems(&sink), 1);
        std::fs::write(program.join(HELPER), "helper").unwrap();
        give_helper_from(Some(&program), &guest, &sink).unwrap();
        assert_eq!(problems(&sink), 1);
        assert_eq!(std::fs::read_to_string(folder.join(SCRIPT_NAME)).unwrap(), SCRIPT);
        assert_eq!(std::fs::read_to_string(folder.join(HELPER_NAME)).unwrap(), "helper");
        assert!(folder.join(NO_DRIVER_NAME).is_file() && !folder.join(PACKAGE).exists());
        assert!(SCRIPT.contains(NO_DRIVER_NAME));
        // Hyper-V has the driver again.
        give_from(Some(&program), &guest, &sink).unwrap();
        assert!(
            !folder.join(NO_DRIVER_NAME).exists() && folder.join(PACKAGE).join(DRIVER_FILES[0]).is_file()
        );
        // With the one that Guesthouse Tools installed, no other is given.
        std::fs::create_dir_all(volume.join(INSTALLED)).unwrap();
        std::fs::write(volume.join(INSTALLED).join(HELPER_NAME), "helper").unwrap();
        give_helper_from(Some(&program), &guest, &sink).unwrap();
        assert!(!folder.join(HELPER_NAME).exists());
        assert_eq!(problems(&sink), 1);
        let _ = std::fs::remove_dir_all(program.parent().unwrap());
    }

    #[test]
    fn half_a_driver_is_not_given_and_one_given_before_stays() {
        let (program, volume) = scratch("half");
        std::fs::write(program.join(HELPER), "helper").unwrap();
        std::fs::write(program.join(DRIVER_FOLDER).join(DRIVER_FILES[0]), "newer").unwrap();
        let package = volume.join(GUEST_FOLDER).join(PACKAGE);
        std::fs::create_dir_all(&package).unwrap();
        std::fs::write(package.join(DRIVER_FILES[0]), "older").unwrap();
        let sink = Kept::default();
        give_from(Some(&program), &GuestVolume::open(&volume).unwrap(), &sink).unwrap();
        assert_eq!(std::fs::read_to_string(package.join(DRIVER_FILES[0])).unwrap(), "older");
        assert!(!package.join(DRIVER_FILES[1]).exists());
        assert_eq!(problems(&sink), 1);
        let _ = std::fs::remove_dir_all(program.parent().unwrap());
    }

    #[test]
    fn what_guesthouse_tools_installed_is_used_and_not_given_again() {
        let (program, volume) = scratch("installed");
        std::fs::write(program.join(HELPER), "helper").unwrap();
        for name in DRIVER_FILES {
            std::fs::write(program.join(DRIVER_FOLDER).join(name), name).unwrap();
        }
        let guest = GuestVolume::open(&volume).unwrap();
        let sink = Kept::default();
        give_from(Some(&program), &guest, &sink).unwrap();
        let folder = volume.join(GUEST_FOLDER);
        assert!(folder.join(HELPER_NAME).is_file() && folder.join(PACKAGE).join(DRIVER_FILES[0]).is_file());
        // The same files installed: those given before go, and nothing is given.
        let installed = volume.join(INSTALLED_DRIVER).join(PACKAGE);
        std::fs::create_dir_all(&installed).unwrap();
        for name in DRIVER_FILES {
            std::fs::write(installed.join(name), name).unwrap();
        }
        std::fs::write(volume.join(INSTALLED).join(HELPER_NAME), "helper").unwrap();
        give_from(Some(&program), &guest, &sink).unwrap();
        assert!(!folder.join(HELPER_NAME).exists());
        for name in DRIVER_FILES {
            assert!(!folder.join(PACKAGE).join(name).exists(), "{name}");
        }
        assert_eq!(
            std::fs::read_to_string(folder.join(SCRIPT_NAME)).unwrap(),
            SCRIPT,
            "the script still goes"
        );
        // A newer build than the installed one is given again.
        std::fs::write(program.join(DRIVER_FOLDER).join(DRIVER_FILES[0]), "newer").unwrap();
        give_from(Some(&program), &guest, &sink).unwrap();
        assert_eq!(std::fs::read_to_string(folder.join(PACKAGE).join(DRIVER_FILES[0])).unwrap(), "newer");
        assert!(folder.join(PACKAGE).join(DRIVER_FILES[1]).is_file(), "a build goes whole");
        assert!(!folder.join(HELPER_NAME).exists());
        assert_eq!(problems(&sink), 0);
        let _ = std::fs::remove_dir_all(program.parent().unwrap());
    }

    #[test]
    fn signed_catalog_goes_with_the_driver_and_leaves_when_absent() {
        let (program, volume) = scratch("catalog");
        std::fs::write(program.join(HELPER), "helper").unwrap();
        for name in DRIVER_FILES {
            std::fs::write(program.join(DRIVER_FOLDER).join(name), name).unwrap();
        }
        std::fs::write(program.join(DRIVER_FOLDER).join(CATALOG_FILE), "signed-cat").unwrap();
        let guest = GuestVolume::open(&volume).unwrap();
        let sink = Kept::default();
        give_from(Some(&program), &guest, &sink).unwrap();
        let pkg = volume.join(GUEST_FOLDER).join(PACKAGE);
        assert_eq!(std::fs::read_to_string(pkg.join(CATALOG_FILE)).unwrap(), "signed-cat");
        assert_eq!(problems(&sink), 0);
        // Without a catalog beside the service, a stale one in the guest goes away.
        std::fs::remove_file(program.join(DRIVER_FOLDER).join(CATALOG_FILE)).unwrap();
        give_from(Some(&program), &guest, &sink).unwrap();
        assert!(!pkg.join(CATALOG_FILE).exists());
        assert_eq!(problems(&sink), 0);
        let _ = std::fs::remove_dir_all(program.parent().unwrap());
    }

    #[test]
    fn the_scripts_agree_on_where_things_are() {
        let report = crate::guest::REPORT;
        assert!(report.contains(&format!(r"'C:\{GUEST_FOLDER}\{SCRIPT_NAME}'")));
        assert!(SCRIPT.contains(&format!(r"'C:\{GUEST_FOLDER}'")));
        assert!(SCRIPT.contains(&format!("'{HELPER_NAME}'")) && SCRIPT.contains("'sign-and-install.ps1'"));
        assert!(SCRIPT.contains("'pkg'") && INSTALLER.contains(r#""$folder\pkg""#));
        for name in DRIVER_FILES {
            assert!(SCRIPT.contains(&format!("'{name}'")), "{name}");
        }
        // The helper's own word for the mode the task starts it in.
        assert!(SCRIPT.contains("'--follow-session'"));
        // Where Guesthouse Tools installs (guest/windows-tools/payload.sh), and what it says it installed.
        assert!(SCRIPT.contains("Join-Path $env:ProgramFiles 'Guesthouse'"));
        assert!(SCRIPT.contains("'idd'") && SCRIPT.contains("'installed.txt'"));
        let payload = include_str!("../../../../guest/windows-tools/payload.sh");
        assert!(
            payload.contains(&format!("\"$out/{HELPER_NAME}\"")) && payload.contains("$out/idd/pkg/$name")
        );
        let setup = include_str!("../../../../guest/windows-tools/setup.ps1");
        assert!(setup.contains("$installedFile = Join-Path $driver 'installed.txt'"));
    }
}
