// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
use crate::app::{App, MachineEntry, message::AppMsg};
use guesthouse_basics::json_file::write_json;
use guesthouse_core::protocol::{AppWindowsState, Op, Response};
use guesthouse_core::{app_windows as viewer, launch::WINDOWS, store};
use guesthouse_ui::areas::devices::{AppsVm, DevicesSwitch, ProgramVm, SwitchVm};
use guesthouse_window_cells_core::App as Program;
use serde::Deserialize;
use std::collections::{HashMap, HashSet};
use std::io::{BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::time::{Duration, Instant};

mod bundle;
pub mod shortcuts;

const BUILTINS: [(&str, &str); 3] =
    [("notepad.exe", "Notepad"), ("calc.exe", "Calculator"), ("explorer.exe", "File Explorer")];

#[derive(Default)]
pub struct State {
    pages: HashMap<String, Page>,
    pending: HashMap<String, (String, Instant)>,
    ignored_unknown: HashSet<u64>,
    pending_continue: HashMap<u64, String>,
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
    let paused_ready = entry.state == "paused" && run(app, &m.id).join("apps.sock").exists();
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
        note: (on && entry.is_busy() && !ready && !paused_ready)
            .then(|| "Restart this machine to enable Osmose.".into()),
        footnote: concat!(
            "Show Screen returns to the Windows desktop. ",
            "Add to Mac puts a shortcut in Applications → Guesthouse. Open the program once first for its Windows icon. ",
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
    let tools = guesthouse_core::driver_update::clipboard_parts::record(Path::new(&m.folder));
    let managed = tools.helper_version >= 4 && tools.helper_failed.is_none();
    let bundled = helper().is_some();
    let guidance = if managed {
        "Guesthouse Tools starts Osmose automatically when you sign in to Windows."
    } else if bundled {
        "For automatic startup, shut down Windows and choose Display → Update Windows Tools. On older guests you can copy GuesthouseOsmose.exe to the desktop, open it and add a shortcut in shell:startup."
    } else {
        "This build does not include the Osmose helper. Use a Mac build with GuesthouseOsmose.exe to update Windows Tools."
    };
    vm.note = Some(match vm.note {
        Some(restart) => format!("{restart} {guidance}"),
        None => guidance.into(),
    });
    if !managed && bundled && !active {
        vm.setup = Some(guesthouse_ui::areas::devices::ButtonVm {
            label: "Copy Osmose Helper to Windows Desktop".into(),
            action: guesthouse_ui::areas::devices::DevicesAction::OpenApp("setup".into()),
            enabled: ready && m.guest_agent.is_some(),
            destructive: false,
        });
    }
    let pins = viewer::pins(Path::new(&m.folder));
    let shortcuts = shortcuts::choices(app, &m.id);
    let mut add = |id: &str, name: &str, subtitle: &str, listed: bool| {
        let installed = shortcuts.contains_key(id);
        vm.programs.push(ProgramVm {
            id: id.into(),
            name: name.into(),
            subtitle: subtitle.into(),
            in_launcher: pins.contains_key(id),
            mac_shortcut: (listed || installed).then(|| (m.id.clone(), installed)),
            can_open: !entry.is_busy() || ready || paused_ready,
            opening: st.pending.get(&m.id).is_some_and(|(key, _)| key == id),
            ..Default::default()
        });
    };
    for (id, name) in BUILTINS {
        add(id, name, id, true);
    }
    let mut hidden = 0;
    if let Some(page) = page {
        for p in &page.programs {
            let key = format!("menu:{}", p.id);
            if p.minor && !page.all && !pins.contains_key(&key) && !shortcuts.contains_key(&key) {
                hidden += 1;
                continue;
            }
            add(&key, &p.name, &p.target, true);
        }
        vm.looking = page.looking;
        vm.message = page.error.clone();
    }
    for (key, name) in pins.iter().chain(shortcuts.iter().filter(|(k, _)| !pins.contains_key(*k))) {
        if key.starts_with("menu:") && !page.is_some_and(|p| p.programs.iter().any(|a| key[5..] == a.id)) {
            add(key, name, "Saved shortcut", false);
        }
    }
    if hidden > 0 {
        vm.more = Some(format!("{hidden} more shortcuts"));
    }
    if !entry.is_busy() {
        vm.message = Some("Open starts this machine. Sign in to list Start menu programs.".into());
    }
    if paused_ready && !vm.looking {
        vm.message = Some("This machine is paused. Open continues it and opens the program.".into());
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
    if off && super::work::refuse(app, id) {
        return;
    }
    let result = if off { std::fs::remove_file(file) } else { write_json(&file, &true) };
    if let Err(e) = result {
        app.set_toast(e.to_string(), true);
        return;
    }
    if off {
        shortcuts::cleanup(app, id)(app);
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
    let Some(mut pins) = viewer::stored_pins(folder) else {
        app.set_toast("Could not read the saved Dock menu.", true);
        return;
    };
    if on {
        if pins.len() >= viewer::MAX_PINS && !pins.contains_key(&key) {
            app.set_toast(format!("The Dock menu holds up to {} shortcuts.", viewer::MAX_PINS), true);
            return;
        }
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

const MAX_PROGRAMS: usize = 2048;

#[derive(Deserialize)]
struct Catalog {
    t: String,
    re: u64,
    ok: bool,
    #[serde(deserialize_with = "programs")]
    apps: Vec<Program>,
}

// Read the array one entry at a time. This port requests no catalog icons.
fn programs<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Vec<Program>, D::Error> {
    struct Programs;
    impl<'de> serde::de::Visitor<'de> for Programs {
        type Value = Vec<Program>;
        fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
            f.write_str("a list of Start menu programs")
        }
        fn visit_seq<A: serde::de::SeqAccess<'de>>(self, mut seq: A) -> Result<Vec<Program>, A::Error> {
            let mut seen = HashSet::new();
            let mut apps = Vec::new();
            while let Some(mut app) = seq.next_element::<Program>()? {
                if apps.len() == MAX_PROGRAMS {
                    return Err(serde::de::Error::custom("Too many programs"));
                }
                app.icon = String::new();
                app.name = viewer::label(&app.name);
                app.target =
                    if viewer::packaged_id(&app.id) { app.id.clone() } else { viewer::label(&app.target) };
                if viewer::menu_id(&app.id) && !app.name.is_empty() && seen.insert(app.id.clone()) {
                    apps.push(app);
                }
            }
            Ok(apps)
        }
    }
    d.deserialize_seq(Programs)
}

fn catalog(line: &str) -> Result<Vec<Program>, String> {
    match serde_json::from_str::<Catalog>(line) {
        Ok(c) if c.t == "answer" && c.re == 1 && c.ok => Ok(c.apps),
        _ => Err("Invalid or oversized Start menu reply.".into()),
    }
}

struct Until<'a>(&'a UnixStream, Instant);

impl std::io::Read for Until<'_> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let left = self.1.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(std::io::ErrorKind::TimedOut.into());
        }
        self.0.set_read_timeout(Some(left))?;
        self.0.read(buf)
    }
}

fn read_catalog(run: &Path) -> Result<Vec<Program>, String> {
    let stream = UnixStream::connect(run.join("apps.sock")).map_err(|e| e.to_string())?;
    stream.set_write_timeout(Some(Duration::from_secs(2))).map_err(|e| e.to_string())?;
    let mut reader = BufReader::new(Until(&stream, Instant::now() + Duration::from_secs(8)));
    viewer::wait_ready(&mut reader).map_err(|_| "Helper unavailable.")?;
    writeln!(&stream, "catalog").map_err(|e| e.to_string())?;
    let line = viewer::record(&mut reader, 4 << 20).map_err(|e| e.to_string())?;
    catalog(&line)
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
    guesthouse_core::install::windows::osmose_helper()
}

pub fn cancel(app: &mut App, id: &str) {
    app.areas.apps.pending.remove(id);
}

pub fn notify_state(app: &mut App, id: &str, state: AppWindowsState) {
    let req = app.agent.send(Op::AppWindows { machine: id.to_owned(), state });
    let ignored = &mut app.areas.apps.ignored_unknown;
    if ignored.len() >= 256 {
        ignored.clear();
    }
    ignored.insert(req);
}

/// Handles replies to Osmose rest-coordination requests. Returns `true` when the reply is
/// consumed and must not raise a generic error toast (for example, an older agent replying
/// `unknown variant` to `Op::AppWindows`).
pub fn handle_reply(app: &mut App, resp: &Response) -> bool {
    if app.areas.apps.ignored_unknown.remove(&resp.id) {
        return resp.ok || resp.error.as_deref().is_some_and(|e| e.contains("unknown variant"));
    }
    if let Some(id) = app.areas.apps.pending_continue.remove(&resp.id)
        && !resp.ok
    {
        app.areas.apps.pending.remove(&id);
    }
    false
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
    if !viewer::program_key(&key) {
        return;
    }
    if !entry.is_busy() {
        app.areas.apps.pending.insert(id.clone(), (key, Instant::now()));
        app.start_machine_for_apps(id);
    } else if entry.state == "paused" {
        if !run(app, id).join("apps.sock").exists() {
            app.set_toast("Restart this machine to enable Osmose.", true);
            return;
        }
        app.areas.apps.pending.insert(id.clone(), (key, Instant::now()));
        let req = app.continue_machine_for_apps(id.clone());
        app.areas.apps.pending_continue.insert(req, id.clone());
    } else if entry.state == "starting" || app.areas.apps.pages.get(id).is_some_and(|p| p.looking) {
        if entry.is_running() {
            notify_state(app, id, AppWindowsState::Opening);
        }
        app.areas.apps.pending.insert(id.clone(), (key, Instant::now()));
    } else if entry.is_running() {
        notify_state(app, id, AppWindowsState::Opening);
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
    fn app_windows_catalog_keeps_unique_named_shortcuts_without_icons() {
        let line = r#"{"t":"answer","re":1,"ok":true,"apps":[
          {"name":"Edit\nText","id":"Tools/Edit","icon":"unused","target":"Ä\tB"},
          {"name":"Duplicate","id":"Tools/Edit"},{"name":"Other","id":""}]}"#;
        let apps = catalog(line).unwrap();
        assert_eq!(apps.len(), 1);
        assert_eq!(apps[0].name, "Edit Text");
        assert_eq!(apps[0].target, "Ä B");
        assert!(apps[0].icon.is_empty());
        let many: Vec<_> =
            (0..=MAX_PROGRAMS).map(|i| serde_json::json!({"id":i.to_string(),"name":"App"})).collect();
        assert!(
            catalog(&serde_json::json!({"t":"answer","re":1,"ok":true,"apps":many}).to_string()).is_err()
        );
    }

    #[test]
    fn app_windows_catalog_deadline_applies_to_the_whole_exchange() {
        let (a, _b) = UnixStream::pair().unwrap();
        let mut reader = BufReader::new(Until(&a, Instant::now()));
        assert_eq!(viewer::record(&mut reader, 128).unwrap_err().kind(), std::io::ErrorKind::TimedOut);
    }
    #[test]
    fn app_windows_catalog_uses_the_private_port_without_starting_an_overlay() {
        let temp = tempfile::tempdir().unwrap();
        let listener = std::os::unix::net::UnixListener::bind(temp.path().join("apps.sock")).unwrap();
        let peer = std::thread::spawn(move || {
            let (mut client, _) = listener.accept().unwrap();
            writeln!(client, "ready").unwrap();
            assert_eq!(viewer::record(&mut BufReader::new(&client), 128).unwrap(), "catalog");
            let reply = r#"{"t":"answer","re":1,"ok":true,"apps":[{"name":"Editor","id":"app-1"}]}"#;
            writeln!(client, "{reply}").unwrap();
        });
        let programs = read_catalog(temp.path()).unwrap();
        assert_eq!(programs[0].name, "Editor");
        peer.join().unwrap();
    }

    #[test]
    fn app_windows_catalog_accepts_strict_packaged_ids_and_keeps_them_opaque() {
        let line = r#"{"t":"answer","re":1,"ok":true,"apps":[
          {"name":"Contoso Editor","id":"aumid:Contoso.Editor_8wekyb3d8bbwe!App","target":"C:\\spoofed.exe"},
          {"name":"Bad Args","id":"aumid:Contoso.Editor_8wekyb3d8bbwe!App /c calc"},
          {"name":"Bad Path","id":"aumid:../Evil_8wekyb3d8bbwe!App"},
          {"name":"Bad Url","id":"aumid:https://evil.example_8wekyb3d8bbwe!App"},
          {"name":"Bad Colon","id":"aumid:Contoso.Editor_8wekyb3d8bbwe!App:extra"}]}"#;
        let apps = catalog(line).unwrap();
        assert_eq!(apps.len(), 1);
        assert_eq!(apps[0].id, "aumid:Contoso.Editor_8wekyb3d8bbwe!App");
        assert_eq!(apps[0].target, "aumid:Contoso.Editor_8wekyb3d8bbwe!App");
        assert_eq!(apps[0].name, "Contoso Editor");
    }
}
