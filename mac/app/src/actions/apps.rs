// SPDX-License-Identifier: GPL-2.0-or-later
use crate::app::{App, MachineEntry, message::AppMsg};
use guesthouse_basics::{capped_line::read_capped_line, json_file::write_json};
use guesthouse_core::{app_windows as viewer, launch::WINDOWS, store};
use guesthouse_ui::areas::devices::{AppsVm, DevicesSwitch, ProgramVm, SwitchVm};
use guesthouse_window_cells_core::{App as Program, GuestMessage, MOST_APPS_LINE_BYTES, parse_guest_line};
use std::collections::HashMap;
use std::io::{BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::time::{Duration, Instant};

#[derive(Default)]
pub struct State {
    pages: HashMap<String, Page>,
    pending: HashMap<String, (String, Instant)>,
}

#[derive(Default)]
struct Page {
    programs: Vec<Program>,
    all: bool,
    looking: bool,
    error: Option<String>,
}

fn enabled(entry: &MachineEntry) -> bool {
    entry.machine.kind == WINDOWS && Path::new(&entry.machine.folder).join("app-windows").is_file()
}

fn run(app: &App, id: &str) -> std::path::PathBuf {
    store::run_folder(&app.machines_dir(), id)
}

pub fn page(app: &App, entry: &MachineEntry) -> Option<AppsVm> {
    let m = &entry.machine;
    if m.kind != WINDOWS {
        return None;
    }
    let on = enabled(entry);
    let st = &app.areas.apps;
    let page = st.pages.get(&m.id);
    let ready = entry.is_running() && run(app, &m.id).join("apps.sock").exists();
    let mut vm = AppsVm {
        switch: SwitchVm {
            key: DevicesSwitch::AppWindows,
            title: "Enable Osmose".into(),
            subtitle: "Open Windows programs alongside Mac apps.".into(),
            info: "Requires the Guesthouse Osmose helper in the signed-in Windows session.".into(),
            on,
            can_edit: !entry.is_installing() && m.startable,
        },
        heading: "Windows Apps".into(),
        note: (on && entry.is_busy() && !ready).then(|| "Restart this machine to enable Osmose.".into()),
        footnote: concat!(
            "Show Screen returns to the Windows desktop. ",
            "In Dock Menu adds shortcuts to the viewer’s Dock menu."
        )
        .into(),
        ..Default::default()
    };
    if !on {
        return Some(vm);
    }
    vm.graphics_advice =
        app.driver_cache.get(&m.id).and_then(|d| d.installed.as_deref()).and_then(viewer::graphics_advice);
    let active = ready && run(app, &m.id).join("apps.active").exists();
    if helper().is_some() && !active {
        vm.setup = Some(guesthouse_ui::areas::devices::ButtonVm {
            label: "Copy Osmose Helper to Windows Desktop".into(),
            action: guesthouse_ui::areas::devices::DevicesAction::OpenApp("setup".into()),
            enabled: ready && m.guest_agent.is_some(),
            destructive: false,
        });
        if ready {
            vm.note = Some(
                concat!(
                    "For first use, copy GuesthouseOsmose.exe to Windows and open it there. ",
                    "Add a shortcut in shell:startup to run it at sign-in."
                )
                .into(),
            );
        }
    }
    let pins = viewer::pins(Path::new(&m.folder));
    let mut add = |id: &str, name: &str, subtitle: &str| {
        vm.programs.push(ProgramVm {
            id: id.into(),
            name: name.into(),
            subtitle: subtitle.into(),
            in_launcher: pins.contains_key(id),
            can_open: !entry.is_busy() || ready,
            opening: st.pending.get(&m.id).is_some_and(|(key, _)| key == id),
            ..Default::default()
        });
    };
    for (id, name) in
        [("notepad.exe", "Notepad"), ("calc.exe", "Calculator"), ("explorer.exe", "File Explorer")]
    {
        add(id, name, id);
    }
    let mut hidden = 0;
    if let Some(page) = page {
        for p in &page.programs {
            if p.minor && !page.all && !pins.contains_key(&format!("menu:{}", p.id)) {
                hidden += 1;
                continue;
            }
            add(&format!("menu:{}", p.id), &p.name, &p.target);
        }
        vm.looking = page.looking;
        vm.message = page.error.clone();
    }
    for (key, name) in &pins {
        if key.starts_with("menu:") && !page.is_some_and(|p| p.programs.iter().any(|a| key[5..] == a.id)) {
            add(key, name, "Pinned shortcut");
        }
    }
    if hidden > 0 {
        vm.more = Some(format!("{hidden} more shortcuts"));
    }
    if !entry.is_busy() {
        vm.message = Some("Open starts this machine. Sign in to list Start menu programs.".into());
    }
    if ready && !vm.looking && vm.message.is_none() && page.is_none() {
        vm.message = Some("Sign in to Windows to list Start menu programs.".into());
    }
    if active && page.is_none_or(|p| p.programs.is_empty()) {
        vm.message = Some("Choose Show Screen and reopen Osmose to refresh the Start menu.".into());
    }
    if vm.looking {
        vm.message = Some("Reading the Windows Start menu…".into());
    }
    vm.try_again = ready && !active && vm.message.is_some() && !vm.looking;
    Some(vm)
}

pub fn toggle(app: &mut App, entry: &MachineEntry) {
    if entry.machine.kind != WINDOWS || !entry.machine.startable || entry.is_installing() {
        return;
    }
    let id = &entry.machine.id;
    let file = Path::new(&entry.machine.folder).join("app-windows");
    let off = enabled(entry);
    let result = if off { std::fs::remove_file(file) } else { write_json(&file, &true) };
    if let Err(e) = result {
        app.set_toast(e.to_string(), true);
        return;
    }
    if off {
        app.areas.apps.pending.remove(id);
        app.areas.apps.pages.remove(id);
        let _ = viewer::send(&run(app, id), "desktop");
    }
    app.reload_machines();
}

pub fn pin(app: &mut App, entry: &MachineEntry, key: String, on: bool) {
    if !enabled(entry) {
        return;
    }
    let folder = Path::new(&entry.machine.folder);
    let mut pins = viewer::pins(folder);
    if on {
        let Some(p) = page(app, entry).and_then(|vm| vm.programs.into_iter().find(|p| p.id == key)) else {
            return;
        };
        pins.insert(key, p.name);
    } else {
        pins.remove(&key);
    }
    if let Err(e) = write_json(&folder.join(viewer::PINS), &pins) {
        app.set_toast(e.to_string(), true);
    }
}

pub fn show_all(app: &mut App, id: String) {
    app.areas.apps.pages.entry(id).or_default().all = true;
}

pub fn look(app: &mut App) {
    let Some(entry) = app.current().filter(|e| enabled(e) && e.is_running()) else { return };
    let id = entry.machine.id.clone();
    let path = run(app, &id);
    if !path.join("apps.sock").exists() || path.join("apps.active").exists() {
        return;
    }
    let page = app.areas.apps.pages.entry(id.clone()).or_default();
    if page.looking {
        return;
    }
    page.looking = true;
    let tx = app.tx.clone();
    std::thread::spawn(move || {
        let result = read_catalog(&path)
            .map_err(|e| format!("Could not read the Start menu. Check the Osmose helper in Windows. {e}"));
        let _ = tx.send(AppMsg::Programs(id, result));
    });
}

fn read_catalog(run: &Path) -> Result<Vec<Program>, String> {
    let stream = UnixStream::connect(run.join("apps.sock")).map_err(|e| e.to_string())?;
    stream.set_read_timeout(Some(Duration::from_secs(8))).map_err(|e| e.to_string())?;
    stream.set_write_timeout(Some(Duration::from_secs(2))).map_err(|e| e.to_string())?;
    let mut reader = BufReader::new(&stream);
    if read_capped_line(&mut reader, 128).map_err(|e| e.to_string())?.as_deref() != Some("ready") {
        return Err("Helper unavailable.".into());
    }
    writeln!(&stream, "catalog").map_err(|e| e.to_string())?;
    let line = read_capped_line(&mut reader, MOST_APPS_LINE_BYTES)
        .map_err(|e| e.to_string())?
        .ok_or("Helper closed.")?;
    match parse_guest_line(&line, MOST_APPS_LINE_BYTES).map_err(|e| e.to_string())? {
        GuestMessage::Answer(a) if a.re == 1 && a.ok => a.apps.ok_or("Missing programs.".into()),
        _ => Err("Unexpected catalog reply.".into()),
    }
}

pub fn found(app: &mut App, id: String, result: Result<Vec<Program>, String>) {
    let Some(page) = app.areas.apps.pages.get_mut(&id) else { return };
    page.looking = false;
    match result {
        Ok(programs) => {
            page.programs = programs;
            page.error = None;
        }
        Err(e) => page.error = Some(e),
    }
    resume(app, &id);
}

fn helper() -> Option<std::path::PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let file = exe.parent()?.parent()?.join("Resources/GuesthouseOsmose.exe");
    file.is_file().then_some(file)
}

pub fn cancel(app: &mut App, id: &str) {
    app.areas.apps.pending.remove(id);
}

pub fn open(app: &mut App, entry: &MachineEntry, key: String) {
    if !enabled(entry) {
        return;
    }
    let id = &entry.machine.id;
    if key == "setup" {
        if entry.is_running()
            && let (Some(file), Some(socket)) = (helper(), entry.machine.guest_agent.clone())
        {
            app.open_screen(id);
            let tx = app.tx.clone();
            std::thread::spawn(move || {
                let result = guesthouse_core::guest_files::send_files(Path::new(&socket), &[file])
                    .map(|_| Some("Open GuesthouseOsmose.exe on the Windows desktop.".into()));
                let _ = tx.send(AppMsg::JobFinished {
                    label: "Osmose".into(),
                    machine: None,
                    install_info: None,
                    result,
                });
            });
        }
        return;
    }
    if !entry.is_busy() || app.areas.apps.pages.get(id).is_some_and(|p| p.looking) {
        app.areas.apps.pending.insert(id.clone(), (key, Instant::now()));
        if !entry.is_busy() {
            app.start_machine(id);
        }
    } else if entry.is_running() {
        app.open_viewer(id, Some(&key));
    }
}

pub fn resume(app: &mut App, id: &str) {
    if app.areas.apps.pages.get(id).is_some_and(|p| p.looking) {
        return;
    }
    if app.entry(id).is_some_and(|e| e.is_running() && enabled(e))
        && let Some((key, when)) = app.areas.apps.pending.remove(id)
        && when.elapsed() < Duration::from_secs(120)
    {
        app.open_viewer(id, Some(&key));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn app_windows_catalog_uses_the_private_port_without_starting_an_overlay() {
        let temp = tempfile::tempdir().unwrap();
        let listener = std::os::unix::net::UnixListener::bind(temp.path().join("apps.sock")).unwrap();
        let peer = std::thread::spawn(move || {
            let (mut client, _) = listener.accept().unwrap();
            writeln!(client, "ready").unwrap();
            assert_eq!(
                read_capped_line(&mut BufReader::new(&client), 128).unwrap().as_deref(),
                Some("catalog")
            );
            let reply = r#"{"t":"answer","re":1,"ok":true,"apps":[{"name":"Editor","id":"app-1"}]}"#;
            writeln!(client, "{reply}").unwrap();
        });
        let programs = read_catalog(temp.path()).unwrap();
        assert_eq!(programs[0].name, "Editor");
        peer.join().unwrap();
    }
}
