//! The Apps page: Osmose on the Mac app, app windows on the Linux app.

use super::{asked, button};
use guesthouse_ui::areas::devices::{AppsVm, DevicesAction, DevicesSwitch, ProgramVm, SwitchVm};

pub fn osmose(running: bool) -> AppsVm {
    let on = !asked("apps-off");
    let mut vm = AppsVm {
        switch: SwitchVm {
            key: DevicesSwitch::AppWindows,
            title: "Enable Osmose".to_owned(),
            subtitle: "Open Windows programs alongside Mac apps.".to_owned(),
            info: "Requires the Guesthouse Osmose helper in the signed-in Windows session.".to_owned(),
            on,
            can_edit: true,
        },
        heading: "Windows Apps".to_owned(),
        footnote: "Show Screen returns to the Windows desktop. Add to Mac puts a shortcut in Applications → \
                   Guesthouse. Open the program once first for its Windows icon. In Dock Menu adds shortcuts to \
                   the viewer’s Dock menu."
            .to_owned(),
        ..AppsVm::default()
    };
    if !on {
        return vm;
    }
    vm.graphics_advice = Some(
        "Windows reports graphics driver 0.3.240. If Notepad opens with a black editing area, check Display for \
         driver 0.3.242 or later."
            .to_owned(),
    );
    vm.note = Some(
        "For automatic startup, shut down Windows and choose Display → Update Windows Tools. On older guests you \
         can copy GuesthouseOsmose.exe to the desktop, open it and add a shortcut in shell:startup."
            .to_owned(),
    );
    vm.setup = Some(button(
        "Copy Osmose Helper to Windows Desktop",
        DevicesAction::OpenApp("setup".to_owned()),
        running,
    ));
    if !running {
        vm.message = Some("Open starts this machine. Sign in to list Start menu programs.".to_owned());
    } else if asked("asked") {
        vm.message = Some("Choose Show Screen and reopen Osmose to refresh the Start menu.".to_owned());
        vm.try_again = true;
    }
    vm.programs = programs([
        ("Notepad", "notepad.exe"),
        ("Calculator", "calc.exe"),
        ("File Explorer", "explorer.exe"),
        ("Blender 5.1", r"C:\Program Files\Blender Foundation\Blender 5.1\blender-launcher.exe"),
    ]);
    #[cfg(target_os = "macos")]
    for (n, program) in vm.programs.iter_mut().enumerate() {
        program.mac_shortcut = Some(("Windows 11".to_owned(), n == 0));
    }
    vm.more = Some("6 more shortcuts".to_owned());
    vm
}

/// `named` as rows, the first in the launcher and the second being opened; in `apps-many` with enough
/// others that the list scrolls by itself.
fn programs<const N: usize>(named: [(&str, &str); N]) -> Vec<ProgramVm> {
    let row = |n: usize, name: &str, about: &str| ProgramVm {
        id: format!("menu:{n}"),
        name: name.to_owned(),
        subtitle: about.to_owned(),
        can_open: true,
        opening: n == 1,
        in_launcher: n == 0,
        ..ProgramVm::default()
    };
    let mut all: Vec<ProgramVm> =
        named.iter().enumerate().map(|(n, (name, about))| row(n, name, about)).collect();
    if asked("apps-many") {
        all.extend((N..N + 20).map(|n| row(n, &format!("Program {n}"), "Not running")));
    }
    all
}

pub fn app_windows(name: &str, running: bool) -> AppsVm {
    let on = !asked("apps-off");
    let mut vm = AppsVm {
        switch: SwitchVm {
            key: DevicesSwitch::AppWindows,
            title: "Show Apps as Their Own Windows".to_owned(),
            subtitle: "A Windows program opens like a Linux one, without the Windows desktop around it."
                .to_owned(),
            info: "With this on, the machine starts with a way for Guesthouse to reach a helper in Windows. The \
                   switch counts from the machine's next start."
                .to_owned(),
            on,
            can_edit: true,
        },
        heading: "Programs Found in Windows".to_owned(),
        footnote: "Opening an app starts this machine if it is off. The whole desktop stays one click away on the \
                   machine's card."
            .to_owned(),
        ..AppsVm::default()
    };
    if !on {
        vm.note = running.then(|| {
            "This machine started with app windows on. The switch counts from its next start, and until then its \
             helper stays reachable."
                .to_owned()
        });
        vm.message = Some(
            "App windows is off for this machine. Turn it on above, and the programs of Windows are listed here."
                .to_owned(),
        );
        return vm;
    }
    vm.count = Some("1 in the Linux launcher".to_owned());
    if asked("asked") {
        vm.message =
            Some(format!("The programs of {name} could not be listed. The helper didn't answer in time."));
        vm.try_again = true;
        return vm;
    }
    if !running {
        vm.heading = "Programs in the Launcher".to_owned();
        vm.message = Some(format!(
            "{name} is off, so Windows cannot list its programs. These are the ones already in the launcher, and \
             each starts the machine when opened. The full list shows when the machine runs."
        ));
        vm.programs = programs([("Blender 5.1", "Starts the machine to open")]);
        return vm;
    }
    vm.programs = programs([
        ("Blender 5.1", "Open now, 2 windows"),
        ("Calculator", "Not running"),
        ("Notepad", "Open now, 1 window"),
        ("Paint", "Not running"),
    ]);
    vm.more = Some("6 more, such as uninstallers and help files".to_owned());
    vm
}
