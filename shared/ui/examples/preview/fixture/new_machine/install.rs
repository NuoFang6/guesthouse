//! A machine's installation as the Mac app shows it: at work, failed, and done.

use super::super::{linux, show, windows_machine};
use guesthouse_ui::{AppModel, InstallProgressPhase, InstallProgressVm, InstallStepVm, MachineStatus};

const WINDOWS_STEPS: [&str; 5] = [
    "Check Windows ISO and download verified drivers",
    "Prepare the disk and firmware",
    "Install Windows 11 and complete sign-in",
    "Install Kosmodrom and Guesthouse Tools",
    "Verify display, network and Tools after restart",
];
const LINUX_STEPS: [&str; 4] =
    ["Download Ubuntu", "Install Ubuntu", "Install the Guesthouse graphics driver", "First start"];

/// `labels` with the first `done` of them done, and the next one as `state` and `detail` say.
fn steps(labels: &[&str], done: usize, state: &str, detail: &str) -> Vec<InstallStepVm> {
    let step = |(n, label): (usize, &&str)| {
        let (state, detail) = match n {
            n if n < done => ("done", "Done"),
            n if n == done => (state, detail),
            _ => ("pending", "Waiting"),
        };
        InstallStepVm { label: (*label).to_owned(), detail: detail.to_owned(), state: state.to_owned() }
    };
    labels.iter().enumerate().map(step).collect()
}

pub fn stage(model: &mut AppModel, state: &str) {
    let installing = |percent| MachineStatus::Installing { percent: Some(percent), label: String::new() };
    let (mut m, view) = match state {
        "install-linux" => {
            let view = InstallProgressVm {
                phase: InstallProgressPhase::Running,
                title: "Installing Studio".to_owned(),
                subtitle: "Installing guest system…".to_owned(),
                percent: Some(40),
                steps: steps(&LINUX_STEPS, 1, "active", "62%"),
                can_cancel: true,
                can_watch_screen: true,
            };
            (linux("Studio", installing(40)), view)
        }
        "install-failed" => {
            let choice = |id: &str, label: &str| (id.to_owned(), label.to_owned());
            let view = InstallProgressVm {
                phase: InstallProgressPhase::Failed {
                    code: Some("0x80070070".to_owned()),
                    choices: vec![
                        choice("open_screen", "Open Screen"),
                        choice("try_again", "Try Again"),
                        choice("choose_installer", "Choose Installer…"),
                        choice("open_without_driver", "Open Without Driver"),
                    ],
                },
                title: "Installing Studio".to_owned(),
                subtitle: "Windows was installed, but its graphics driver could not be put in it. The \
                           machine's disk has no room left for it."
                    .to_owned(),
                percent: Some(60),
                steps: steps(&WINDOWS_STEPS, 3, "failed", "Failed"),
                can_cancel: false,
                can_watch_screen: false,
            };
            (windows_machine("Studio", MachineStatus::Off), view)
        }
        "install-done" => {
            let view = InstallProgressVm {
                phase: InstallProgressPhase::Done {
                    account: "me".to_owned(),
                    password: Some("correct-horse".to_owned()),
                    test_mode_note: true,
                },
                title: "Studio".to_owned(),
                subtitle: "Windows reported an active network driver, guest agent and update task.\n\
                           Guesthouse Tools 0.3.242 and Kosmodrom answered."
                    .to_owned(),
                percent: Some(100),
                steps: steps(&WINDOWS_STEPS, 5, "", ""),
                can_cancel: false,
                can_watch_screen: false,
            };
            (windows_machine("Studio", MachineStatus::Running), view)
        }
        _ => {
            let view = InstallProgressVm {
                phase: InstallProgressPhase::Running,
                title: "Installing Studio".to_owned(),
                subtitle: "Choose Watch It Install to review the license, enter your key and set up a local \
                           account."
                    .to_owned(),
                percent: Some(50),
                steps: steps(&WINDOWS_STEPS, 2, "active", "In progress"),
                can_cancel: true,
                can_watch_screen: true,
            };
            (windows_machine("Studio", installing(50)), view)
        }
    };
    m.install_view = Some(view);
    show(model, m);
}
