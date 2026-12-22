//! Copies of a machine and machines from elsewhere: a duplicate with a disk of its own, a throwaway
//! that starts clean, an export for another PC, and Import from the main menu. The GTK app's
//! `settings/copies.rs` and `import.rs`.

use super::{PathFor, StorageMsg, ask, change, has_extension, launch_with, take_ask};
use crate::app::{App, Entry, Message};
use guesthouse_app_core::duplicate::{
    DELETE_WORD, DUPLICATE_TASK, THROWAWAY_WORD, copy_name, plan_duplicate as plan,
};
use guesthouse_app_core::export::{EXPORT_TASK, EXTENSION, plan_export};
use guesthouse_app_core::import::import as import_file;
use guesthouse_app_core::machine::Machine;
use guesthouse_app_core::throwaway::set_throwaway;
use guesthouse_ui::areas::storage::{StorageAction, StorageAsk};
use guesthouse_ui::{FileFilter, PathKind};
use std::path::PathBuf;

/// Works out what the copy costs first, as that is what the question says.
pub(super) fn plan_duplicate(app: &mut App, machine: &Machine) {
    let id = machine.id.clone();
    ask(
        app,
        &id,
        StorageAsk::Duplicate {
            name: copy_name(machine),
            cost: None,
            throwaway: machine.throwaway,
            throwaway_locked: machine.throwaway,
            delete: false,
        },
    );
    // The question is in Copies, the page's last card.
    app.page_to_end += 1;
    let machine = machine.clone();
    app.jobs.spawn(format!("plan copy {id}"), move |context| {
        let planned = plan(context, &machine, &copy_name(&machine), false).map(|plan| plan.cost_text());
        Message::Storage(StorageMsg::Planned(machine.id.clone(), planned.map_err(|failure| failure.0)))
    });
}

/// What the copy costs is known. The rest of the question stays: a name can be typed by now.
pub(super) fn planned(app: &mut App, id: &str, planned: Result<String, String>) {
    match planned {
        Ok(cost_text) => {
            if let Some((about, StorageAsk::Duplicate { cost, .. })) = app.areas.storage.asking.as_mut()
                && about == id
            {
                *cost = Some(cost_text);
            }
        }
        Err(problem) => {
            take_ask(app, id);
            app.problem(problem);
        }
    }
}

/// The question's Throwaway and Delete It Once It Has Stopped: the second only with the first.
pub(super) fn toggle(app: &mut App, id: &str, action: &StorageAction) {
    let Some((about, StorageAsk::Duplicate { throwaway, throwaway_locked, delete, .. })) =
        app.areas.storage.asking.as_mut()
    else {
        return;
    };
    if about != id {
        return;
    }
    match action {
        StorageAction::ToggleCopyThrowaway if !*throwaway_locked => {
            *throwaway = !*throwaway;
            if !*throwaway {
                *delete = false;
            }
        }
        StorageAction::ToggleCopyDelete if *throwaway => *delete = !*delete,
        _ => {}
    }
}

pub(super) fn duplicate(app: &mut App, machine: &Machine) {
    let Some(StorageAsk::Duplicate { name, cost, throwaway, delete, .. }) = take_ask(app, &machine.id) else {
        return;
    };
    if cost.is_none() || name.trim().is_empty() {
        ask(
            app,
            &machine.id,
            StorageAsk::Duplicate { name, cost, throwaway, throwaway_locked: machine.throwaway, delete },
        );
        return;
    }
    let mut words = vec![name.trim().to_owned()];
    if throwaway {
        words.push(THROWAWAY_WORD.to_owned());
    }
    if throwaway && delete {
        words.push(DELETE_WORD.to_owned());
    }
    launch_with(app, machine, DUPLICATE_TASK, words);
}

pub(super) fn toggle_throwaway(app: &mut App, machine: &Machine) {
    let on = !machine.throwaway;
    change(app, &machine.id, "throwaway", move |context, machine| set_throwaway(context, machine, on));
}

/// Asks where the file goes; it is checked to fit before the task writes it.
pub(super) fn ask_export(app: &mut App, machine: &Machine) {
    let folder = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("/"));
    let kind = PathKind::Save { folder, name: Some(format!("{}.{EXTENSION}", machine.id)) };
    let filter = Some(FileFilter::new("Exported machines", EXTENSION));
    app.choose_paths_as(
        kind,
        "Export",
        filter,
        crate::actions::PathFor::Storage(PathFor::Export(machine.id.clone())),
    );
}

pub(super) fn export_to(app: &mut App, id: &str, path: PathBuf) {
    let Some(machine) = app.entry(id).map(|entry| entry.machine.clone()) else { return };
    app.jobs.spawn(format!("plan export {id}"), move |context| {
        let planned = plan_export(context, &machine, &path).map(|_| ()).map_err(|failure| failure.0);
        Message::Storage(StorageMsg::ExportPlanned(machine.id.clone(), path, planned))
    });
}

pub(super) fn export_planned(app: &mut App, id: &str, path: PathBuf, planned: Result<(), String>) {
    match planned {
        Ok(()) => {
            let Some(machine) = app.entry(id).map(|entry| entry.machine.clone()) else { return };
            launch_with(app, &machine, EXPORT_TASK, vec![path.to_string_lossy().into_owned()]);
        }
        Err(problem) => app.problem(problem),
    }
}

/// The main menu's Import Machine: the chooser for a file exported on another PC.
pub(super) fn ask_import(app: &mut App) {
    app.more_menu_open = false;
    let kind = PathKind::Open { folders: false, multiple: false, accept: Some("Import".to_owned()) };
    let filter = Some(FileFilter::new("Exported machines", EXTENSION));
    app.choose_paths_as(kind, "Import Machine", filter, crate::actions::PathFor::Storage(PathFor::Import));
}

/// Makes the machine on a thread, as a disk takes a while to read. If the app closes first, nothing of
/// it is left, and the next import or duplicate clears its folder.
pub(super) fn import(app: &mut App, file: PathBuf) {
    if !has_extension(&file, EXTENSION) {
        app.problem(format!(
            "{} is not a machine exported by Guesthouse. Choose a file that ends in .{EXTENSION}.",
            file.display()
        ));
        return;
    }
    app.toast("Importing the machine. It shows up here once it's whole.");
    app.jobs.spawn("import", move |context| {
        let made = import_file(context, &file, None, &mut |_| {})
            .map(|made| (Box::new(made.machine), made.notes))
            .map_err(|failure| failure.0);
        Message::Storage(StorageMsg::Imported(made))
    });
}

pub(super) fn imported(app: &mut App, made: Result<(Box<Machine>, Vec<String>), String>) {
    match made {
        Ok((machine, notes)) => {
            let mut text = format!("{} is imported.", machine.name);
            for note in &notes {
                text = format!("{text} {note}");
            }
            if app.entry(&machine.id).is_none() {
                app.machines.push(Entry::new(*machine));
            }
            app.toast(text);
        }
        Err(problem) => app.problem(problem),
    }
}
