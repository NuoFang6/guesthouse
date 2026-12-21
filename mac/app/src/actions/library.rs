// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.0
//! Library & Overview action handlers (banners, auto-snapshot revert, Connect, Install choices).

use std::io::{self, Write};
use std::os::unix::fs::{FileTypeExt, PermissionsExt};
use std::path::{Path, PathBuf};

use guesthouse_core::protocol::{Op, Secret as WireSecret};
use guesthouse_core::{auto_snapshot, snapshots};
use guesthouse_ui::{PathKind, PathRequest, TabId, UiAction};

use crate::app::App;
use crate::shell::prefs::keychain_service;

pub fn handle_banner_action(app: &mut App, machine_id: &str, action_id: &str) {
    match action_id {
        "open_settings" => app.settings_open = true,
        "open_storage" => super::act(app, UiAction::SelectTab(TabId::Storage)),
        "open_serial" => {
            let Some(run) = app.entry(machine_id).and_then(|entry| entry.serial_console_dir()) else {
                return;
            };
            if let Err(e) = console_command(run).and_then(|path| app.shell.open_in_terminal(&path)) {
                app.set_toast(format!("Could not open the serial console. {e}"), true);
            }
        }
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

// Keep machine names and paths out of the script. The serial socket is beside it.
const CONSOLE: &str = r#"#!/bin/sh
cd "$(/usr/bin/dirname "$0")" || exit 1
saved=$(/bin/stty -g) || exit 1
trap '/bin/stty "$saved"' EXIT
trap 'exit 1' HUP INT TERM
printf '%s\n' 'Press Return to show the guest prompt. Close this window to disconnect.'
/bin/stty raw -echo || exit 1
/usr/bin/nc -U ./serial.sock
"#;

fn console_command(run: &Path) -> io::Result<PathBuf> {
    let socket = run.join("serial.sock");
    if !socket.symlink_metadata().is_ok_and(|m| m.file_type().is_socket()) {
        return Err(io::Error::other("The machine’s serial socket is unavailable."));
    }
    guesthouse_core::store::make_run_folder_private(run)?;
    let command = run.join("Serial Console.command");
    let mut tmp = tempfile::NamedTempFile::new_in(run)?;
    tmp.write_all(CONSOLE.as_bytes())?;
    tmp.as_file().set_permissions(std::fs::Permissions::from_mode(0o700))?;
    tmp.persist(&command)?;
    Ok(command)
}

pub fn handle_install_choice(app: &mut App, machine_id: &str, choice: &str) {
    if choice == "open_screen" {
        app.open_screen(machine_id);
        return;
    }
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
    let info = entry.install.as_ref()?;
    if !info.needs_answer_password() {
        return None;
    }
    saved_password(app, info).map(WireSecret)
}

pub(crate) fn saved_password(
    app: &App,
    info: &guesthouse_core::install::state::InstallInfo,
) -> Option<String> {
    if info.account.is_empty() || info.windows_express {
        return None;
    }
    app.shell.keychain_read(&keychain_service(app.custom_support_dir, info.keychain_id), &info.account)
}
