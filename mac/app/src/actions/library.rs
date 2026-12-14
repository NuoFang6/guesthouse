// SPDX-License-Identifier: GPL-2.0-or-later
//! Library & Overview action handlers (banners, auto-snapshot revert, Connect, Install choices).

use std::path::PathBuf;

use guesthouse_core::protocol::{Op, Secret as WireSecret};
use guesthouse_core::{auto_snapshot, snapshots};
use guesthouse_ui::{PathKind, PathRequest};

use crate::app::App;
use crate::shell::prefs::keychain_service;

pub fn handle_banner_action(app: &mut App, machine_id: &str, action_id: &str) {
    match action_id {
        "open_settings" => app.settings_open = true,
        "dismiss_failed" => {
            app.agent_states.remove(machine_id);
            app.reload_machines();
        }
        "revert_auto_snapshot" => {
            let dir = app.machines_dir();
            if let Ok(Some(snap)) = auto_snapshot::latest(&dir, machine_id) {
                // Off the loop thread, as the Storage tab's go back: about a second on a used disk.
                let (id, shown) = (machine_id.to_owned(), machine_id.to_owned());
                super::work::run(
                    app,
                    super::work::Key::Machine(id.clone()),
                    super::work::Kind::GoBack,
                    move || snapshots::go_back(&dir, &id, snap.id),
                    move |app, res| match res {
                        Ok(()) => {
                            app.agent_states.remove(&shown);
                            app.set_toast("Reverted to fallback snapshot", false);
                            app.reload_machines();
                        }
                        Err(e) => app.set_toast(e, true),
                    },
                );
            }
        }
        // The run folder, with QEMU's log chosen: host.out and screen.log are beside it.
        "show_run_folder" => {
            let run_dir = guesthouse_core::store::run_folder(&app.machines_dir(), machine_id);
            let qemu_log = run_dir.join("qemu.log");
            let shown = if qemu_log.is_file() { qemu_log } else { run_dir };
            app.shell.show_in_finder(&shown.display().to_string());
        }
        "show_graphics_log" => {
            let log = guesthouse_core::store::run_folder(&app.machines_dir(), machine_id).join("host.out");
            app.shell.show_in_finder(&log.display().to_string());
        }
        other => app.push_log(format!("Unhandled banner action '{other}' for '{machine_id}'")),
    }
}

pub fn handle_install_choice(app: &mut App, machine_id: &str, choice: &str) {
    if choice == "choose_installer" {
        app.choose_paths(
            PathRequest::new(
                0,
                PathKind::Open { folders: false, multiple: false, accept: Some("Choose Installer".into()) },
            ),
            super::PathFor::Dialogs(super::dialogs::PathFor::InstallInstaller(machine_id.to_string())),
        );
        return;
    }
    let pw = install_password_for(app, machine_id);
    app.agent.send(Op::InstallChoose {
        machine: machine_id.to_string(),
        choice: choice.to_string(),
        path: None,
        password: pw,
    });
}

pub fn chosen_install_installer(app: &mut App, machine_id: &str, path: PathBuf) {
    let pw = install_password_for(app, machine_id);
    app.agent.send(Op::InstallChoose {
        machine: machine_id.to_string(),
        choice: "choose_installer".to_string(),
        path: Some(path.to_string_lossy().into_owned()),
        password: pw,
    });
}

fn install_password_for(app: &App, machine_id: &str) -> Option<WireSecret> {
    let entry = app.entry(machine_id)?;
    let account = entry.install.as_ref()?.account.as_str();
    if account.is_empty() {
        return None;
    }
    app.shell.keychain_read(keychain_service(app.custom_support_dir), account).map(WireSecret)
}
