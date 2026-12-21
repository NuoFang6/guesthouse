// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.0
//! Keep the temporary link in the worker. Only local filenames and hashes reach the model.

use super::{App, AppMsg, MacNewKind, NewMachineAction, NewMachineState, PathBuf, windows};
use crate::actions::work;
use guesthouse_ui::areas::new_machine::{Secret, WindowsIsoVm};
use std::sync::Arc;
use std::time::{Duration, Instant};
use windows::get::{self, Progress};

#[derive(Default)]
pub enum WindowsDisc {
    #[default]
    Empty,
    Checking {
        _active: Arc<()>,
        progress: Option<Progress>,
    },
    Invalid(String),
    Unknown(String),
    Ready(windows::Installer, String),
}

impl WindowsDisc {
    pub fn busy(&self) -> bool {
        matches!(self, Self::Checking { .. })
    }

    pub fn approved(&self) -> Option<String> {
        match self {
            Self::Ready(_, sum) => Some(sum.clone()),
            _ => None,
        }
    }

    pub fn update(&mut self, value: Progress) {
        if let Self::Checking { progress, .. } = self {
            *progress = Some(value);
        }
    }
}

enum Input {
    File(PathBuf),
    Link(Secret),
    Confirm(PathBuf, String),
}

pub(super) fn choose(app: &mut App, path: PathBuf) {
    if !app.areas.new_machine.windows_disc.busy() {
        app.areas.new_machine.microsoft = None;
        start(app, Input::File(path));
    }
}

pub(super) fn act(app: &mut App, action: NewMachineAction) {
    let st = &mut app.areas.new_machine;
    if !st.open || st.kind != Some(MacNewKind::Windows) || st.windows_disc.busy() {
        return;
    }
    match action {
        NewMachineAction::DownloadDisc => {
            st.source_path.clear();
            st.windows_disc = WindowsDisc::Empty;
            st.microsoft =
                Some(get::suggested_language(&app.shell.defaults_get_string_array(None, "AppleLanguages")));
            app.shell.open_url(windows::INSTALLER_PAGE);
        }
        NewMachineAction::PasteWindowsLink(link) if st.microsoft.is_some() => start(app, Input::Link(link)),
        NewMachineAction::TrustWindowsIso => {
            if let WindowsDisc::Unknown(sum) = &st.windows_disc {
                let input = Input::Confirm(st.source_path.clone().into(), sum.clone());
                start(app, input);
            }
        }
        _ => {}
    }
}

fn check(
    input: Input,
    downloads: PathBuf,
    progress: &mut dyn FnMut(Progress) -> bool,
) -> Result<(PathBuf, WindowsDisc), String> {
    let (path, sum) = match input {
        Input::Link(link) => get::download(&downloads, &link.0, progress)?,
        Input::File(path) => {
            let sum = get::selected(&path, progress)?;
            if get::microsoft_language(&sum).is_none() {
                // Ask before even mounting unfamiliar media.
                return Ok((path, WindowsDisc::Unknown(sum)));
            }
            (path, sum)
        }
        Input::Confirm(path, approved) => {
            get::recheck(&path, &approved, progress)?;
            (path, approved)
        }
    };
    let disc = windows::inspect_installer(&path)?;
    Ok((path, WindowsDisc::Ready(disc, sum)))
}

fn start(app: &mut App, input: Input) {
    let downloads = app.support_dir.join("Downloads");
    let tx = app.tx.clone();
    let active = Arc::new(());
    let worker = Arc::downgrade(&active);
    let st = &mut app.areas.new_machine;
    st.source_path.clear();
    st.windows_disc = WindowsDisc::Checking { _active: active, progress: None };
    let started = work::run(
        app,
        work::Key::NewMachine,
        work::Kind::CheckInstaller,
        move || {
            // Closing the sheet or going back drops its only strong reference.
            if worker.upgrade().is_none() {
                return Err("Cancelled.".into());
            }
            let mut last = None::<Instant>;
            check(input, downloads, &mut |value| {
                if worker.upgrade().is_none() {
                    return false;
                }
                if last.is_none_or(|t| t.elapsed() >= Duration::from_millis(150)) {
                    last = Some(Instant::now());
                    return tx.send(AppMsg::WindowsProgress(value)).is_ok();
                }
                true
            })
        },
        |app, result| {
            let st = &mut app.areas.new_machine;
            if !st.open || st.kind != Some(MacNewKind::Windows) || !st.windows_disc.busy() {
                return;
            }
            st.windows_disc = match result {
                Ok((path, disc)) => {
                    let Some(name) = path.to_str() else {
                        st.windows_disc = WindowsDisc::Invalid("Choose an ISO with a valid filename.".into());
                        return;
                    };
                    st.source_path = name.to_owned();
                    st.microsoft = None;
                    disc
                }
                Err(why) => WindowsDisc::Invalid(why),
            };
        },
    );
    if !started {
        app.areas.new_machine.windows_disc =
            WindowsDisc::Invalid("Try again once the previous check finishes.".into());
    }
}

impl NewMachineState {
    pub fn windows_source(&self) -> (String, WindowsIsoVm) {
        let mut vm = WindowsIsoVm {
            paste: self.microsoft.is_some() && !self.windows_disc.busy(),
            confirm: matches!(self.windows_disc, WindowsDisc::Unknown(_)),
            progress: None,
        };
        let text = match &self.windows_disc {
            WindowsDisc::Checking { progress: Some(progress), .. } => {
                let (label, done, total) = match *progress {
                    Progress::Download(d, t) => ("Downloading Windows", d, t),
                    Progress::Verify(d, t) => ("Checking SHA-256", d, t),
                };
                let ratio = done as f32 / total.max(1) as f32;
                vm.progress = Some(ratio);
                format!(
                    "{label} · {:.0}% · {:.2} of {:.2} GB",
                    ratio * 100.,
                    done as f64 / 1e9,
                    total as f64 / 1e9
                )
            }
            WindowsDisc::Checking { .. } => "Checking the Windows installer…".into(),
            WindowsDisc::Unknown(sum) => format!(
                "This ISO’s SHA-256 matches no known Microsoft Windows 11 ARM64 image. It may be newer, incomplete or modified. Continue only if you trust it.\n{sum}\n{}",
                self.source_path
            ),
            WindowsDisc::Ready(disc, sum) => {
                let language = disc.language.as_deref().map_or(String::new(), |s| format!(" · {s}"));
                let origin = get::microsoft_language(sum).map_or_else(
                    || "Your ISO · SHA-256 not recognized".to_owned(),
                    |name| format!("Microsoft SHA-256 verified · {name}"),
                );
                format!("{origin} · ARM64 · Build {}{language}\n{}", disc.build, self.source_path)
            }
            _ => match self.microsoft {
                Some(lang) => format!(
                    "On Microsoft’s page, select Arm64 and confirm the language (suggested for this Mac: {lang}). Review the terms, then right-click the final download button and copy its link. Links last 24 hours. If the page changed, download in the browser and choose an ISO."
                ),
                None => "Get the ARM64 installer from Microsoft or choose a saved ISO.".into(),
            },
        };
        (text, vm)
    }
}
