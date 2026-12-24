// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! What is asked before a machine starts, as the Swift app asked it (`Library+Problems.swift`):
//! memory against what the machines that run hold, then what the Mac has free now, then the
//! room on the volume the machine's disk lies on, then a graphics driver known to be old or
//! missing when the Display tab offers its update. The core judges (`start_checks`); this reads the
//! Mac's facts off the loop thread (`work::run`) and shows the first problem in the app's dialog.
//! A refusal says why with the core's numbers; a warning offers Start Anyway and Cancel; a clear
//! check starts at once. Every way a start is asked for goes through here (`App::start_machine`):
//! the buttons, the palette, the keyboard, `--start NAME` and a second launch's ask.

use std::path::{Path, PathBuf};

use guesthouse_core::driver_version::{self, DriverState};
use guesthouse_core::start_checks::{self, Check as CoreCheck, Problem, Running};
use guesthouse_core::{install, telemetry};
use guesthouse_ui::{DialogKind, DialogVm, TabId};

use super::work;
use crate::app::App;

/// The checks, in the core's order (`rules::START_CHECK_ORDER`). Start Anyway passes one by.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StartCheck {
    Memory,
    Disk,
    Driver,
}

/// What the Mac said before a start: read on a thread of its own (`read_facts`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HostFacts {
    /// The Mac's memory, in MB; 0 when it would not say.
    pub host_mb: i64,
    /// Memory free now or given back at once, in MB; none when the Mac would not say.
    pub available_mb: Option<i64>,
    /// The machine's disk and the room on its volume; none when the disk is not there.
    pub disk: Option<DiskFacts>,
    /// What the core knows of the machine's graphics driver (`driver_version::state`): nothing
    /// while an update waits for this start.
    pub driver: Option<DriverState>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DiskFacts {
    /// The size the guest sees.
    pub size_bytes: i64,
    /// What the sparse file takes now.
    pub on_disk_bytes: i64,
    /// The room left on the volume the disk lies on.
    pub free_bytes: i64,
}

/// The question in the dialog, and what its confirm button does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Asked {
    pub machine: String,
    /// Checks already passed by with Start Anyway, plus this one when it offers that.
    pub passed: Vec<StartCheck>,
    pub for_apps: bool,
    pub answer: Answer,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Answer {
    /// Start Anyway: the checks again, without the ones passed by.
    StartAnyway,
    /// Not enough memory with others running: the machine's Hardware tab, to give it less.
    ChangeMemory,
    /// The Mac is nearly full: the machine's disk in Finder, on the volume that is full.
    ShowInFinder,
}

#[derive(Default)]
pub struct StartState {
    pub asked: Option<Asked>,
    /// Tests: these facts instead of the Mac's.
    #[cfg(test)]
    pub(crate) facts: Option<HostFacts>,
}

/// Reads the facts for machine `id` off the loop thread, then judges them on it and starts or
/// asks. `passed` are the checks the person already said to start without.
pub fn check(app: &mut App, id: &str, passed: Vec<StartCheck>, for_apps: bool) {
    let Some(entry) = app.entry(id) else { return };
    let disk = PathBuf::from(&entry.machine.disk);
    let folder = PathBuf::from(&entry.machine.folder);
    let support = app.support_dir.clone();
    let stand_in = stand_in(app);
    let id = id.to_owned();
    work::run(
        app,
        work::Key::Machine(id.clone()),
        work::Kind::CheckStart,
        move || {
            stand_in.unwrap_or_else(|| HostFacts {
                driver: Some(driver_version::state(&support, &folder)),
                ..read_facts(&disk)
            })
        },
        move |app, facts| decide(app, &id, passed, for_apps, &facts),
    );
}

#[cfg(test)]
fn stand_in(app: &App) -> Option<HostFacts> {
    app.areas.start.facts.clone()
}

#[cfg(not(test))]
fn stand_in(_: &App) -> Option<HostFacts> {
    None
}

/// The Mac's memory and the room on the volume of `disk` (the file itself, so a disk kept in a
/// folder elsewhere is measured where it lies). A few system calls: microseconds on the Mac's
/// own disk, but a volume elsewhere (a network share) may keep `statvfs` waiting.
pub fn read_facts(disk: &Path) -> HostFacts {
    use std::os::unix::fs::MetadataExt;
    let mb = |bytes: u64| i64::try_from(bytes / (1024 * 1024)).unwrap_or(i64::MAX);
    let available = telemetry::host_available_memory_bytes();
    let disk = std::fs::metadata(disk).ok().and_then(|meta| {
        let free = install::fetch::free_bytes(disk)?;
        Some(DiskFacts {
            size_bytes: i64::try_from(meta.len()).unwrap_or(i64::MAX),
            on_disk_bytes: i64::try_from(meta.blocks().saturating_mul(512)).unwrap_or(i64::MAX),
            free_bytes: i64::try_from(free).unwrap_or(i64::MAX),
        })
    });
    HostFacts {
        host_mb: mb(telemetry::host_total_memory_bytes()),
        available_mb: (available > 0).then(|| mb(available)),
        disk,
        driver: None,
    }
}

/// The first problem a start of `id` runs into, in the core's order, leaving out `passed`.
pub fn first_problem(
    app: &App,
    id: &str,
    passed: &[StartCheck],
    facts: &HostFacts,
) -> Option<(StartCheck, Problem)> {
    let entry = app.entry(id)?;
    let m = &entry.machine;
    let wanted_mb = i64::try_from(m.memory_mb).unwrap_or(i64::MAX);
    // The machines that hold memory: those the agent has up, still shutting down, or installing.
    let running: Vec<Running> = app
        .machines
        .iter()
        .filter(|other| other.machine.id != m.id && other.is_busy())
        .map(|other| Running {
            name: other.machine.name.clone(),
            memory_mb: i64::try_from(other.machine.memory_mb).unwrap_or(i64::MAX),
        })
        .collect();
    let running_mb = running.iter().map(|r| r.memory_mb).sum();
    let mut checks = Vec::new();
    if !passed.contains(&StartCheck::Memory) && facts.host_mb > 0 {
        checks.push((
            StartCheck::Memory,
            CoreCheck::Memory {
                machine: m.name.clone(),
                wanted_mb,
                host_mb: facts.host_mb,
                running,
                give_back: m.memory_give_back,
            },
        ));
    }
    if !passed.contains(&StartCheck::Memory) {
        checks.push((
            StartCheck::Memory,
            CoreCheck::MemoryNow {
                machine: m.name.clone(),
                wanted_mb,
                available_mb: facts.available_mb,
                running_mb,
                give_back: m.memory_give_back,
            },
        ));
    }
    if let Some(disk) = facts.disk.filter(|_| !passed.contains(&StartCheck::Disk)) {
        checks.push((
            StartCheck::Disk,
            CoreCheck::Disk {
                machine: m.name.clone(),
                size_bytes: disk.size_bytes,
                on_disk_bytes: disk.on_disk_bytes,
                free_bytes: disk.free_bytes,
            },
        ));
    }
    checks.into_iter().find_map(|(which, check)| start_checks::problem(&check).map(|p| (which, p))).or_else(
        || {
            let driver = facts.driver.as_ref().filter(|_| !passed.contains(&StartCheck::Driver))?;
            driver_problem(app, id, driver).map(|p| (StartCheck::Driver, p))
        },
    )
}

/// The Swift app's words for a driver that is old or missing (`ProblemText.swift`), with the line
/// that points to the update: only when the Display tab offers one now (the core found a package
/// for the guest, and this Mac's Guesthouse is new enough for it).
fn driver_problem(app: &App, id: &str, driver: &DriverState) -> Option<Problem> {
    let entry = app.entry(id)?;
    let name = entry.machine.name.clone();
    let offer =
        app.driver_cache.get(id).filter(|d| d.disabled_reason.is_none() && d.host_advice.is_none())?;
    let action = offer.action?.title();
    let (title, words) = match driver {
        DriverState::Old { .. } => (
            format!("The graphics driver in {name} is older than this Guesthouse"),
            "It still works. Updating takes about a minute and restarts the machine's screen, not the machine.",
        ),
        DriverState::Missing { .. } => (
            format!("The graphics driver in {name} is missing"),
            "Without it the machine is drawn by the processor, which is slow. Installing takes about a minute and restarts the machine's screen, not the machine.",
        ),
        DriverState::Unknown | DriverState::Current => return None,
    };
    Some(Problem {
        key: "driver_old".into(),
        kind: "driver_old".into(),
        machine: name.clone(),
        title,
        message: format!("{words} To do it, choose {action} on the Display tab, then start {name}."),
        running: None,
        start_anyway: true,
    })
}

/// On the loop thread with the facts in: starts `id`, or shows the first problem.
fn decide(app: &mut App, id: &str, passed: Vec<StartCheck>, for_apps: bool, facts: &HostFacts) {
    // Something else started or took it meanwhile: the start was asked before that.
    if app.entry(id).is_none_or(|entry| entry.is_busy()) {
        return;
    }
    let Some((which, problem)) = first_problem(app, id, &passed, facts) else {
        app.start_now(id, for_apps);
        return;
    };
    app.push_log(format!("Start of '{id}' held: {}", problem.title));
    let (answer, confirm) = if problem.start_anyway {
        (Answer::StartAnyway, "Start Anyway")
    } else if which == StartCheck::Memory {
        (Answer::ChangeMemory, "Change Memory")
    } else {
        (Answer::ShowInFinder, "Show in Finder")
    };
    let mut passed = passed;
    if answer == Answer::StartAnyway {
        passed.push(which);
    }
    app.more_menu_open = false;
    app.dialog = Some(DialogVm {
        title: problem.title,
        body: problem.message,
        confirm_label: confirm.into(),
        cancel_label: "Cancel".into(),
        destructive: false,
        confirm_enabled: true,
        kind: DialogKind::ForceStop(problem.machine),
    });
    app.areas.start.asked = Some(Asked { machine: id.to_owned(), passed, for_apps, answer });
}

/// The dialog's answer: `yes` for its confirm button. Cancel sends nothing.
pub fn answered(app: &mut App, yes: bool) {
    let Some(asked) = app.areas.start.asked.take() else { return };
    app.dialog = None;
    if !yes || asked.answer != Answer::StartAnyway {
        super::apps::cancel(app, &asked.machine);
    }
    if !yes {
        app.push_log(format!("Start of '{}' cancelled", asked.machine));
        return;
    }
    match asked.answer {
        Answer::StartAnyway => app.start_machine_with(&asked.machine, asked.passed, asked.for_apps),
        Answer::ChangeMemory => {
            if app.entry(&asked.machine).is_some() {
                app.show_machine(&asked.machine);
                app.tab = TabId::Hardware;
            }
        }
        Answer::ShowInFinder => {
            if let Some(entry) = app.entry(&asked.machine) {
                let disk = entry.machine.disk.clone();
                app.shell.show_in_finder(&disk);
            }
        }
    }
}
