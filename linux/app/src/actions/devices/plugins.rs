//! The Plugins card: the plugins on this PC and how each stands on the machine shown, read on a job's
//! thread while the card's tab shows, and adding, turning on and off, removing and opening a plugin's
//! log, by the calls `guesthouse-vm plugins` makes. Turning one on asks first, in the card, with what it
//! may do, unless the machine has agreed to it as it is. A running machine starts or ends it by itself.
//! A plugin that is on has a row for each of its settings, found again by its index among the card's
//! setting rows, which a running machine's plugin is told at once.

mod remember;

use super::{Asked, DevicesMsg};
use crate::actions::PathFor;
use crate::app::{App, Message};
use crate::shell;
use guesthouse_app_core::machine::Machine;
use guesthouse_app_core::plugins::{
    self, Enabling, OnMachine, PluginRun, disable, enable, install, listing, log_file, on_machine,
    read_state, set_setting,
};
use guesthouse_app_core::processes::running_machine;
use guesthouse_app_core::slots;
use guesthouse_plugins_core::archive::{self, Package};
use guesthouse_plugins_core::{Capability, Manifest, Setting, SettingKind, SettingValue, sentences};
use guesthouse_ui::PathKind;
use guesthouse_ui::areas::dialogs::PluginDetailsVm;
use guesthouse_ui::areas::placement::{CardId, tab_of};
use std::path::PathBuf;

const TRUST_NOTE: &str = "Trust lets this extension use the reviewed permissions automatically on this machine. Signed updates must use the same key and permissions. Unsigned plugins must match exactly. Turn trust off at any time.";

/// How many ticks what was read is kept before it is read again while the card shows, as how a
/// plugin runs changes by itself.
const READ_AGAIN_TICKS: u32 = 3;

/// One plugin as it stands on a machine, and how it runs while the machine does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PluginFact {
    pub remembered: bool,
    pub on: OnMachine,
    pub run: Option<PluginRun>,
    pub license: Option<std::sync::Arc<str>>,
}

/// What was read, for one machine.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PluginFacts {
    pub machine: String,
    pub plugins: Vec<PluginFact>,
    /// Folders on the shelf that aren't plugins, each with why.
    pub problems: Vec<String>,
}

/// What the card keeps between messages.
#[derive(Debug, Default)]
pub struct PluginsState {
    /// Disclosure is local UI state. The empty set starts every machine compact.
    pub expanded: std::collections::BTreeSet<(String, String)>,
    pub facts: Option<PluginFacts>,
    reading: bool,
    asked_for: Option<String>,
    ticks: u32,
    /// A change is under way, so the card's buttons wait.
    pub changing: bool,
    pub(super) package: Option<Box<Package>>,
    /// What is typed in a setting's field until it is taken, by the machine, the plugin and the key.
    pub typed: Option<Typed>,
}

/// Text typed in a plugin setting's field.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Typed {
    pub machine: String,
    pub plugin: String,
    pub key: String,
    pub text: String,
}

/// The card's setting rows, in the order it shows them: each setting of each plugin that is on.
pub fn setting_rows(facts: &PluginFacts) -> impl Iterator<Item = (&PluginFact, &Setting)> {
    facts
        .plugins
        .iter()
        .filter(|fact| fact.on.enabled && fact.on.unfit.is_none())
        .flat_map(|fact| fact.on.entry.manifest.settings.iter().map(move |setting| (fact, setting)))
}

/// Reads them for a machine: the shelf, the machine's file, and the plugins' program's note while it runs.
pub fn read_facts(context: &guesthouse_app_core::context::Context, machine: &Machine) -> PluginFacts {
    let listing = listing(context);
    let notes = running_machine(context, machine)
        .map(|(number, _)| Some(slots::number(number)))
        .filter(|slot| plugins::pid(context, *slot).is_some())
        .map(|slot| context.notes_folder(slot));
    let state = notes.map(|notes| read_state(&notes)).unwrap_or_default();
    let plugins = on_machine(context, machine, &listing)
        .into_iter()
        .map(|on| {
            let run = state.plugins.get(&on.entry.manifest.id).cloned();
            let license = license_text(&on.entry.folder);
            PluginFact {
                remembered: remember::file(context, machine, &on.entry.manifest.id).is_file(),
                on,
                run,
                license,
            }
        })
        .collect();
    PluginFacts { machine: machine.id.clone(), plugins, problems: listing.problems }
}

/// Each second, on the card's tab: read again when the machine is another, or what was read is old.
pub fn tick(app: &mut App) {
    if tab_of(CardId::Plugins) != Some(app.tab) || !app.window.open {
        app.areas.devices.plugins.asked_for = None;
        return;
    }
    let Some(id) = app.current().map(|entry| entry.machine.id.clone()) else { return };
    let state = &mut app.areas.devices.plugins;
    state.ticks += 1;
    if state.asked_for.as_ref() != Some(&id) || state.ticks >= READ_AGAIN_TICKS {
        read(app);
    }
}

/// Reads them for the machine shown.
pub fn read(app: &mut App) {
    let Some(machine) = app.current().map(|entry| entry.machine.clone()) else { return };
    let state = &mut app.areas.devices.plugins;
    state.asked_for = Some(machine.id.clone());
    state.ticks = 0;
    if state.reading {
        return;
    }
    state.reading = true;
    app.jobs.spawn(format!("plugins {}", machine.id), move |context| {
        Message::Devices(DevicesMsg::Plugins(Box::new(read_facts(context, &machine))))
    });
}

pub fn took(app: &mut App, facts: PluginFacts) {
    let state = &mut app.areas.devices.plugins;
    state.reading = false;
    state.facts = Some(facts);
}

/// A change finished: what it said, or why it didn't happen, and the card is read again.
pub fn changed(app: &mut App, done: Result<String, String>) {
    app.areas.devices.plugins.changing = false;
    match done {
        Ok(said) if !said.is_empty() => app.toast(said),
        Ok(_) => {}
        Err(problem) => app.problem(problem),
    }
    read(app);
}

fn fact<'a>(app: &'a App, machine: &Machine, id: &str) -> Option<&'a PluginFact> {
    let facts = app.areas.devices.plugins.facts.as_ref().filter(|facts| facts.machine == machine.id)?;
    facts.plugins.iter().find(|fact| fact.on.entry.manifest.id == id)
}

/// Read only bounded, regular files at the package root. Never follow a link or interpret markup.
fn license_text(folder: &std::path::Path) -> Option<std::sync::Arc<str>> {
    use rustix::fs::{Mode, OFlags, open};
    use std::io::Read;

    const LIMIT: u64 = 64 * 1024;
    let mut notices = Vec::new();
    let mut licensed = false;
    for name in ["LICENSE", "LICENSE.txt", "COPYING", "NOTICE", "NOTICE.txt"] {
        let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK;
        let Ok(fd) = open(folder.join(name), flags, Mode::empty()) else { continue };
        let file = std::fs::File::from(fd);
        if !file.metadata().is_ok_and(|m| m.is_file()) {
            continue;
        }
        let mut bytes = Vec::new();
        let text = match file.take(LIMIT + 1).read_to_end(&mut bytes) {
            Ok(n) if n > 0 && n as u64 <= LIMIT => {
                let lines = String::from_utf8_lossy(&bytes).replace("\r\n", "\n");
                guesthouse_basics::text::shown(&lines, true)
            }
            _ => format!("Open {name} in the package to read the original text."),
        };
        licensed |= !name.starts_with("NOTICE");
        notices.push(format!("{name}\n{text}"));
    }
    if notices.is_empty() {
        return None;
    }
    if !licensed {
        notices.insert(0, "No plugin license file included.".to_owned());
    }
    Some(notices.join("\n\n").into())
}

#[test]
fn plugin_licenses_are_bounded_plain_text_and_ignore_links() {
    let scratch = guesthouse_app_core::testing::Scratch::new();
    let other = scratch.write("other", "Do not display");
    std::os::unix::fs::symlink(other, scratch.path("LICENSE")).unwrap();
    assert!(license_text(scratch.root()).is_none());
    scratch.write("NOTICE.txt", "First\r\nSecond");
    let notice = license_text(scratch.root()).unwrap();
    assert_eq!(&*notice, "No plugin license file included.\n\nNOTICE.txt\nFirst\nSecond");
    scratch.write("COPYING", vec![b'x'; 65537]);
    let text = license_text(scratch.root()).unwrap();
    assert!(text.contains("Open COPYING") && text.contains("First\nSecond"));
    assert!(!text.contains("xxx"));
}

/// Short action labels for the review. Keep details with the decision so a later
/// refresh of an installed plugin cannot change what a permission button shows.
pub fn permissions(manifest: &Manifest) -> Vec<PluginDetailsVm> {
    manifest.capabilities().into_iter().map(|capability| {
        let (title, note) = match capability {
            Capability::GuestInstall => ("Windows installation", "Review the programs and accounts before approving. Installers can make system-wide changes inside Windows."),
            Capability::Events => ("Machine events", "The plugin receives notifications for this machine, including restarts."),
            Capability::WatchScreen => ("Screen capture", "Anything visible on the guest display, including private content, can appear in the frames the plugin receives."),
            Capability::GuestPort => ("Guest ports", "Guesthouse connects the plugin to its guest program through the ports listed above."),
            Capability::MemoryStatus => ("Memory status", "The plugin sees total and available RAM on this PC, the machine's starting RAM and any RAM figures the guest reports. It cannot change the allocation with this permission."),
            Capability::MoveVcpus => ("CPU placement", "Changing which host cores run the virtual CPUs can affect performance on this PC."),
            Capability::UsbProvider => ("USB profiles", "Choose the group separately in USB Devices. Only its IDs, interface classes and selected roles are sent. The plugin can use its own guest port if granted."),
            Capability::UsbDevices => ("USB devices", "While the guest has a device, apps on this PC may lose access to it."),
            Capability::ShowScreen => ("Screen window", "The screen window may cover other windows on the selected monitor."),
        };
        let mut scope = guesthouse_plugins_core::permission_sentences(manifest, capability).join("\n");
        if capability == Capability::GuestInstall && let Some(windows) = &manifest.guest.windows {
            scope.push_str(&format!("\n\nWindows files · version {}", windows.version));
            for file in windows.sha256.keys() {
                scope.push_str(&format!("\n{file}"));
            }
        }
        PluginDetailsVm {
            title,
            name: format!("{} {} · {}", manifest.name, manifest.version, capability.word()),
            text: format!("{scope}\n\n{note}").into(),
        }
    }).collect()
}

#[test]
fn the_memory_permission_explains_both_sources_and_the_read_only_limit() {
    let manifest =
        Manifest::parse(include_str!("../../../../../shared/plugins/tests/golden/full.plugin.toml")).unwrap();
    let details = permissions(&manifest);
    let memory = details.iter().find(|detail| detail.title == "Memory status").unwrap();
    assert!(memory.name.contains("memory-status"));
    assert!(
        memory.text.contains("this PC")
            && memory.text.contains("guest")
            && memory.text.contains("cannot change")
    );
}

#[test]
fn windows_permission_details_include_the_accounts_commands_and_files() {
    let manifest =
        Manifest::parse(include_str!("../../../../../shared/plugins/tests/golden/payload-only.plugin.toml"))
            .unwrap();
    let details = permissions(&manifest);
    assert_eq!(details.len(), 1);
    assert_eq!(details[0].title, "Windows installation");
    let text = &details[0].text;
    assert!(text.contains("LOCAL SERVICE") && text.contains("setup.exe /quiet once, as SYSTEM"));
    assert!(text.contains("Windows files · version 1.0.0\nfonts-service.exe\nsetup.exe"));
}

pub fn show_permission(app: &mut App, machine: &Machine, index: usize) {
    use crate::actions::dialogs::{Open, show};
    let Some((id, asked)) = &app.areas.devices.question else { return };
    if id != &machine.id {
        return;
    }
    let permissions = match asked {
        Asked::InstallZip { permissions, .. } | Asked::PluginConsent { permissions, .. } => permissions,
        _ => return,
    };
    if let Some(details) = permissions.get(index) {
        show(app, Open::PluginDetails(details.clone()));
    }
}

/// Show the terms from the same snapshot as the row. Leave any pending consent untouched.
pub fn show_license(app: &mut App, machine: &Machine, plugin: Option<&str>) {
    use crate::actions::dialogs::{Open, show};

    let (name, text) = if let Some(id) = plugin {
        let Some(fact) = fact(app, machine, id) else { return };
        let manifest = &fact.on.entry.manifest;
        (format!("{} {}", manifest.name, manifest.version), &fact.license)
    } else {
        let Some((id, Asked::InstallZip { name, license, .. })) = &app.areas.devices.question else {
            return;
        };
        if id != &machine.id {
            return;
        }
        (name.clone(), license)
    };
    if let Some(text) = text {
        show(
            app,
            Open::PluginDetails(PluginDetailsVm { title: "License and notices", name, text: text.clone() }),
        );
    }
}

pub fn choose_zip(app: &mut App, machine: &Machine) {
    let kind = PathKind::Open { folders: false, multiple: false, accept: Some("Review".to_owned()) };
    app.choose_paths_as(
        kind,
        "Choose a Plugin ZIP",
        None,
        PathFor::Devices(super::PathFor::AddPluginZip(machine.id.clone())),
    );
}

pub fn open_zip(app: &mut App, id: String, path: PathBuf) {
    if app.areas.devices.plugins.changing || app.areas.devices.question.is_some() {
        return;
    }
    app.areas.devices.plugins.changing = true;
    app.jobs.spawn("review plugin ZIP".to_owned(), move |_| {
        let result = archive::open(&path).map(Box::new).map_err(|e| e.0);
        Message::Devices(DevicesMsg::PluginZip(id, result))
    });
}

pub fn review_zip(app: &mut App, id: String, result: Result<Box<Package>, String>) {
    app.areas.devices.plugins.changing = false;
    let package = match result {
        Err(problem) => {
            app.problem(problem);
            return;
        }
        Ok(p) => p,
    };
    let Some(machine) = app.current().map(|entry| &entry.machine) else { return };
    if machine.id != id || app.areas.devices.question.is_some() {
        return;
    }
    let manifest = &package.manifest;
    if let Err(problem) = plugins::compatible(machine, manifest) {
        app.problem(problem.0);
        return;
    }
    if remember::approved(&app.context, machine, manifest, package.folder(), &package.sha256) {
        let machine = machine.clone();
        let hash = package.sha256.clone();
        app.areas.devices.plugins.package = Some(package);
        return install_zip(app, &machine, &hash, false);
    }
    let mut lines = sentences(manifest);
    lines.push(TRUST_NOTE.to_owned());
    lines.insert(
        0,
        format!("Plugin ID: {}. Installing replaces any user copy with this ID on this PC.", manifest.id),
    );
    if manifest.guest.windows.is_some() {
        lines.push("Guesthouse will install the Windows component automatically at the next machine start. Check Windows for any additional prompts.".to_owned());
    }
    if !manifest.guest_ports.is_empty() {
        lines.push("Guest ports take effect at the next machine start.".to_owned());
    }
    let question = Asked::InstallZip {
        trust: false,
        license: license_text(package.folder()),
        name: format!("{} {}", manifest.name, manifest.version),
        sentences: lines,
        permissions: permissions(manifest),
        sha256: package.sha256.clone(),
    };
    app.areas.devices.plugins.package = Some(package);
    app.areas.devices.question = Some((id, question));
}

pub fn install_zip(app: &mut App, machine: &Machine, agreed: &str, remember: bool) {
    let Some(package) = app.areas.devices.plugins.package.take() else { return };
    if package.sha256 != agreed {
        return;
    }
    let machine = machine.clone();
    run(app, "install plugin ZIP", move |context| {
        plugins::compatible(&machine, &package.manifest).map_err(|e| e.0)?;
        if guesthouse_plugins_core::folder_sha256(package.folder()).map_err(|e| e.0)? != package.sha256 {
            return Err("The package changed. Choose the ZIP again.".to_owned());
        }
        let entry = install(context, package.folder()).map_err(|e| e.0)?;
        let id = &entry.manifest.id;
        match enable(context, &machine, id, Some(&package.sha256)).map_err(|e| e.0)? {
            Enabling::Done => {
                if remember {
                    remember::save(context, &machine, id, &package.sha256)?;
                }
                let name = &entry.manifest.name;
                if entry.manifest.guest.windows.is_some() {
                    Ok(format!("{name} is on. Windows installation is pending the next machine start."))
                } else {
                    Ok(format!("{name} is on for {}.", machine.name))
                }
            }
            Enabling::Asks { .. } => {
                Err("The installed plugin changed. Review it before turning it on.".to_owned())
            }
        }
    });
}

/// Add a Plugin: the plugin's folder, the one with its `plugin.toml`.
pub fn choose_folder(app: &mut App) {
    let kind = PathKind::Open { folders: true, multiple: false, accept: Some("Add".to_owned()) };
    app.choose_paths_as(kind, "Add a Plugin", None, PathFor::Devices(super::PathFor::AddPlugin));
}

pub fn add(app: &mut App, folder: PathBuf) {
    run(app, "add plugin", move |context| {
        let entry = install(context, &folder).map_err(|failure| failure.0)?;
        Ok(format!("{} {} was added.", entry.manifest.name, entry.manifest.version))
    });
}

/// Turn On: at once when the machine agreed to the plugin as it is, else asked first, with what it asks
/// as it was read, and the SHA-256 of the folder that was so, which the yes is for.
pub fn turn_on(app: &mut App, machine: &Machine, id: &str) {
    review_installed(app, machine, id, false);
}

fn review_installed(app: &mut App, machine: &Machine, id: &str, trust: bool) {
    let Some(fact) = fact(app, machine, id) else { return };
    if let Some(reason) = &fact.on.unfit {
        app.problem(reason.clone());
        return;
    }
    if !trust && fact.on.waits.is_none() {
        return switch(app, machine, id, true, None);
    }
    let Some(sha256) = fact.on.folder_sha256.clone() else { return };
    let manifest = &fact.on.entry.manifest;
    if !trust && remember::approved(&app.context, machine, manifest, &fact.on.entry.folder, &sha256) {
        return switch(app, machine, id, true, Some(sha256));
    }
    let asked = Asked::PluginConsent {
        trust,
        id: id.to_owned(),
        name: manifest.name.clone(),
        sentences: {
            let mut v = sentences(manifest);
            v.push(TRUST_NOTE.to_owned());
            v
        },
        permissions: permissions(manifest),
        sha256,
    };
    app.areas.devices.question = Some((machine.id.clone(), asked));
}

/// Turns it on, once the user said yes to the folder with the SHA-256 `agreed` when that was asked, or
/// off. One whose folder changed while they were asked isn't turned on, and Turn On asks again.
pub fn switch(app: &mut App, machine: &Machine, id: &str, on: bool, agreed: Option<String>) {
    switch_inner(app, machine, id, on, agreed, false)
}

pub fn set_trust(app: &mut App, machine: &Machine, id: &str, trust: bool) {
    let Some(current) = fact(app, machine, id) else { return };
    if current.remembered == trust {
        return;
    }
    if trust {
        if current.on.enabled {
            review_installed(app, machine, id, true);
        }
        return;
    }
    let path = remember::file(&app.context, machine, id);
    run(app, "forget plugin approval", move |_| match std::fs::remove_file(path) {
        Ok(()) => Ok(String::new()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
        Err(e) => Err(e.to_string()),
    });
}

pub fn switch_inner(
    app: &mut App,
    machine: &Machine,
    id: &str,
    on: bool,
    agreed: Option<String>,
    remember: bool,
) {
    let (machine, id) = (machine.clone(), id.to_owned());
    run(app, "plugin on or off", move |context| {
        if !on {
            disable(context, &machine, &id).map_err(|failure| failure.0)?;
            return Ok(String::new());
        }
        match enable(context, &machine, &id, agreed.as_deref()).map_err(|failure| failure.0)? {
            Enabling::Done => {
                if remember {
                    remember::save(context, &machine, &id, agreed.as_deref().ok_or("No reviewed folder")?)?;
                }
                Ok(String::new())
            }
            Enabling::Asks { .. } if agreed.is_some() => {
                Err(format!("{id} changed while you were asked, so it isn't on. Turn On asks again."))
            }
            Enabling::Asks { why, .. } => Err(why.sentence(&id)),
        }
    });
}

/// The setting row with index `n` on the machine's card, as its plugin's id and its row.
fn setting_at(app: &App, machine: &Machine, n: u16) -> Option<(String, Setting)> {
    let facts = app.areas.devices.plugins.facts.as_ref().filter(|facts| facts.machine == machine.id)?;
    let (fact, setting) = setting_rows(facts).nth(usize::from(n))?;
    Some((fact.on.entry.manifest.id.clone(), setting.clone()))
}

fn current_value<'a>(app: &'a App, machine: &Machine, plugin: &str, key: &str) -> Option<&'a SettingValue> {
    fact(app, machine, plugin)?.on.settings.get(key)
}

/// A toggle row flipped.
pub fn toggle_setting(app: &mut App, machine: &Machine, n: u16) {
    let Some((plugin, setting)) = setting_at(app, machine, n).filter(|(_, s)| s.kind == SettingKind::Toggle)
    else {
        return;
    };
    let on = matches!(current_value(app, machine, &plugin, &setting.key), Some(SettingValue::Toggle(true)));
    set(app, machine, plugin, setting.key, if on { "off" } else { "on" }.to_owned());
}

/// A choice row's chip with index `chosen`.
pub fn choose_setting(app: &mut App, machine: &Machine, n: u16, chosen: usize) {
    let Some((plugin, setting)) = setting_at(app, machine, n).filter(|(_, s)| s.kind == SettingKind::Choice)
    else {
        return;
    };
    let Some(choice) = setting.choices.get(chosen).cloned() else { return };
    set(app, machine, plugin, setting.key, choice);
}

/// Keeps what is typed in a number or text row's field.
pub fn typed(app: &mut App, n: u16, text: String) {
    let Some(machine) = app.current().map(|entry| entry.machine.clone()) else { return };
    let Some((plugin, setting)) = setting_at(app, &machine, n) else { return };
    let typed = Typed { machine: machine.id, plugin, key: setting.key, text };
    app.areas.devices.plugins.typed = Some(typed);
}

/// A number or text row's Set, or Enter in its field: what was typed there, which its row checks.
pub fn take_setting(app: &mut App, machine: &Machine, n: u16) {
    let Some((plugin, setting)) = setting_at(app, machine, n) else { return };
    let state = &mut app.areas.devices.plugins;
    let mine =
        |typed: &Typed| typed.machine == machine.id && typed.plugin == plugin && typed.key == setting.key;
    let Some(typed) = state.typed.take_if(|typed| mine(typed)) else { return };
    set(app, machine, plugin, setting.key, typed.text);
}

fn set(app: &mut App, machine: &Machine, plugin: String, key: String, text: String) {
    let machine = machine.clone();
    run(app, "plugin setting", move |context| {
        set_setting(context, &machine, &plugin, &key, &text)
            .map(|_| String::new())
            .map_err(|failure| failure.0)
    });
}

pub fn ask_remove(app: &mut App, machine: &Machine, id: &str) {
    let Some(fact) = fact(app, machine, id) else { return };
    let asked = Asked::RemovePlugin { id: id.to_owned(), name: fact.on.entry.manifest.name.clone() };
    app.areas.devices.question = Some((machine.id.clone(), asked));
}

pub fn remove(app: &mut App, id: String) {
    run(app, "remove plugin", move |context| {
        let entry = plugins::remove(context, &id).map_err(|failure| failure.0)?;
        Ok(format!("{} was removed.", entry.manifest.name))
    });
}

/// Opens the plugin's log on this machine in the desktop's own viewer.
pub fn open_log(app: &mut App, machine: &Machine, id: &str) {
    let file = log_file(&app.context, &machine.id, id);
    if !file.is_file() {
        return app.toast("Its program has written nothing on this machine yet.");
    }
    if let Err(error) = shell::open_in_desktop(&file.to_string_lossy()) {
        app.problem(format!("{} could not be opened: {error}", file.display()));
    }
}

fn run(
    app: &mut App,
    what: &str,
    work: impl FnOnce(&guesthouse_app_core::context::Context) -> Result<String, String> + Send + 'static,
) {
    app.areas.devices.plugins.changing = true;
    app.jobs
        .spawn(what.to_owned(), move |context| Message::Devices(DevicesMsg::PluginChanged(work(context))));
}
