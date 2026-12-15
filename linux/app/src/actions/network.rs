//! The Network area's actions (network, forwards, Remote Desktop and SSH, Remote View pairing, MCP, token, sharing): what its controls ask, what is typed in its fields, the
//! files chosen for it, and its jobs' answers. Its view-model is `view_model/network.rs`; the window's
//! side is `shared/ui/src/areas/network.rs`. `linux/app/README.md` says how to add to it.
//!
//! What the pages need of the host (its interfaces, passt, the bridge, OpenSSH's installer, the
//! guest's Remote Access, the token file, the shared folder's address) is read on a job (`facts.rs`),
//! again every few seconds while the window is open (`tick`); so is Remote View (`remote.rs`) while
//! the Remote View card's tab shows a Windows machine, and the card's sharing while a machine runs.

pub mod facts;
pub mod remote;

use crate::app::{App, Message};
use facts::Facts;
use guesthouse_app_core::agent::import_token;
use guesthouse_app_core::card_share::look::{self as share, CardShare, Looks, Running};
use guesthouse_app_core::context::Context;
use guesthouse_app_core::library::unused_mac;
use guesthouse_app_core::machine::{Machine, load};
use guesthouse_app_core::network::{Mode, Protocol};
use guesthouse_app_core::network_settings::{
    add_forward, read_forward, remove_forward, set_bridge, set_dns, set_mac, set_network, set_only_through,
};
use guesthouse_app_core::remote_access::{APPLY_TASK, Reaches, Service, choose, reaches_by};
use guesthouse_app_core::start_checks::share_problem;
use guesthouse_app_core::tasks::State;
use guesthouse_app_core::{Failure, Result};
use guesthouse_ui::PathKind;
use guesthouse_ui::areas::network::{NetworkAction, NetworkField};
use guesthouse_ui::areas::placement::{CardId, tab_of};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Instant;

/// How many ticks lie between two looks at the host's facts.
const FACTS_EVERY: u32 = 3;
/// And between two looks at Remote View and at the card, as GTK's pages look every two seconds.
const LOOK_EVERY: u32 = 2;

/// What the area keeps between messages, in `App::areas.network`.
#[derive(Debug)]
pub struct NetworkState {
    /// What is typed in a field and not saved yet, by machine.
    pub typed: HashMap<(String, NetworkField), String>,
    /// The forward being added: its machine and its protocol.
    pub adding: Option<(String, Protocol)>,
    pub bridge_help_open: bool,
    /// What the host says, for each machine looked at, and whether a look is under way.
    pub facts: HashMap<String, Facts>,
    pub reading_facts: bool,
    pub ticks: u32,
    pub views: HashMap<String, remote::ViewState>,
    /// The cards with a machine running on them, as last looked.
    pub cards: Vec<CardShare>,
    pub card_looks: Looks,
    pub reading_cards: bool,
    /// What the card's times count from.
    pub started: Instant,
}

impl Default for NetworkState {
    fn default() -> Self {
        Self {
            typed: HashMap::new(),
            adding: None,
            bridge_help_open: false,
            facts: HashMap::new(),
            reading_facts: false,
            ticks: 0,
            views: HashMap::new(),
            cards: Vec::new(),
            card_looks: Looks::new(),
            reading_cards: false,
            started: Instant::now(),
        }
    }
}

/// Its jobs' answers, as `Message::Network`.
pub enum NetworkMsg {
    Facts(String, Box<Facts>),
    /// A forward added, or why it wasn't.
    ForwardAdded(String, std::result::Result<Box<Machine>, String>),
    /// Remote Access's choice for a service went to the guest's settings, or didn't.
    Chosen(String, Service, bool, std::result::Result<(), String>),
    TokenImported(String, std::result::Result<(), String>),
    Viewed(Box<remote::Viewed>),
    Cards(Vec<CardShare>, Looks),
}

/// What a chooser it opened was for (`App::choose_paths`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PathFor {
    Token(String),
    Folder(String),
}

fn current(app: &App) -> Option<Machine> {
    app.current().map(|entry| entry.machine.clone())
}

/// Changes a machine with one of app-core's settings functions, which check what they're given and
/// save the file, on a job's thread; the window shows the file as saved.
fn save(
    app: &mut App,
    id: &str,
    what: &str,
    change: impl FnOnce(&Context, &mut Machine) -> Result<()> + Send + 'static,
) {
    app.writes += 1;
    let id = id.to_owned();
    app.jobs.spawn(format!("{what} {id}"), move |context| {
        let saved =
            load(context, &id).and_then(|mut machine| change(context, &mut machine).map(|()| machine));
        Message::Saved(id, saved.map(Box::new).map_err(|failure| failure.0))
    });
}

/// What is typed in `field` for `id`, taken: it is saved now, or refused and shown again as saved.
fn take_typed(app: &mut App, id: &str, field: NetworkField) -> Option<String> {
    app.areas.network.typed.remove(&(id.to_owned(), field))
}

pub fn act(app: &mut App, action: NetworkAction) {
    let Some(machine) = current(app) else { return };
    let id = machine.id.clone();
    match action {
        NetworkAction::ChooseToken => {
            let kind = PathKind::Open { folders: false, multiple: false, accept: Some("Choose".to_owned()) };
            let filter = Some(guesthouse_ui::FileFilter::new("Token files", "token"));
            let asker = super::PathFor::Network(PathFor::Token(id));
            app.choose_paths_as(kind, "Choose the Guest Token File", filter, asker);
        }
        NetworkAction::ChooseMode(n) => {
            let Some(mode) = Mode::ALL.get(n).copied() else { return };
            save(app, &id, "network", move |context, machine| set_network(context, machine, mode));
        }
        NetworkAction::ChooseThrough(n) => {
            let names = facts::through_names(app.areas.network.facts.get(&id), &machine.only_through);
            let name = n.checked_sub(1).and_then(|at| names.get(at)).cloned().unwrap_or_default();
            save(app, &id, "only through", move |context, machine| set_only_through(context, machine, &name));
        }
        NetworkAction::Apply(field) => apply(app, &id, field),
        NetworkAction::BridgeHelp => app.areas.network.bridge_help_open ^= true,
        NetworkAction::TogglePasst => {
            app.change_machine(&id, "passt", |machine| machine.passt = !machine.passt)
        }
        NetworkAction::NewMac => {
            take_typed(app, &id, NetworkField::Mac);
            save(app, &id, "new mac", |context, machine| {
                let mac = unused_mac(context);
                set_mac(context, machine, &mac)
            });
        }
        NetworkAction::StartAddingForward => app.areas.network.adding = Some((id, Protocol::ALL[0])),
        NetworkAction::CancelAddingForward => stop_adding(app, &id),
        NetworkAction::ChooseProtocol(n) => {
            if let (Some((_, protocol)), Some(chosen)) = (&mut app.areas.network.adding, Protocol::ALL.get(n))
            {
                *protocol = *chosen;
            }
        }
        NetworkAction::AddForward => add(app, &id),
        NetworkAction::RemoveForward(n) => {
            let Some(item) = machine.forwards.get(n).cloned() else { return };
            save(app, &id, "remove forward", move |context, machine| remove_forward(context, machine, &item));
        }
        NetworkAction::ToggleService(n) => toggle_service(app, &machine, n),
        NetworkAction::ToggleLargeMtu => {}
        NetworkAction::ToggleClipboard => {
            app.change_machine(&id, "clipboard", |machine| machine.clipboard = !machine.clipboard);
        }
        NetworkAction::ToggleDragFiles => {
            app.change_machine(&id, "drag files", |machine| machine.file_drop_off = !machine.file_drop_off);
        }
        NetworkAction::ChooseFolder => {
            let kind = PathKind::Open { folders: true, multiple: false, accept: Some("Choose".to_owned()) };
            app.choose_paths_as(
                kind,
                "Choose a Folder to Share",
                None,
                super::PathFor::Network(PathFor::Folder(id)),
            );
        }
        NetworkAction::ClearFolder => set_folder(app, &id, String::new()),
        NetworkAction::ToggleReadOnly => {
            app.change_machine(&id, "read only", |machine| {
                machine.share_read_only = !machine.share_read_only
            });
        }
        NetworkAction::ToggleVirtioFs | NetworkAction::ToggleProjectFiles => {}
        NetworkAction::ToggleMcp => {
            app.change_machine(&id, "mcp", |machine| machine.allow_mcp = !machine.allow_mcp);
        }
        NetworkAction::RemoteView(action) => remote::act(app, &machine, action),
    }
}

fn apply(app: &mut App, id: &str, field: NetworkField) {
    let Some(text) = take_typed(app, id, field) else { return };
    match field {
        NetworkField::Dns => save(app, id, "dns", move |context, machine| set_dns(context, machine, &text)),
        NetworkField::Bridge => {
            save(app, id, "bridge", move |context, machine| set_bridge(context, machine, &text));
        }
        NetworkField::Mac => save(app, id, "mac", move |context, machine| set_mac(context, machine, &text)),
        NetworkField::ForwardHost | NetworkField::ForwardGuest => {}
    }
}

fn stop_adding(app: &mut App, id: &str) {
    app.areas.network.adding = None;
    take_typed(app, id, NetworkField::ForwardHost);
    take_typed(app, id, NetworkField::ForwardGuest);
}

fn add(app: &mut App, id: &str) {
    let state = &app.areas.network;
    let Some((_, protocol)) = state.adding.clone().filter(|(adding, _)| adding == id) else { return };
    let typed = |field| state.typed.get(&(id.to_owned(), field)).cloned().unwrap_or_default();
    let (host, guest) = (typed(NetworkField::ForwardHost), typed(NetworkField::ForwardGuest));
    app.writes += 1;
    let id = id.to_owned();
    app.jobs.spawn(format!("add forward {id}"), move |context| {
        let added = load(context, &id).and_then(|mut machine| {
            let item = read_forward(context, &machine, protocol, &host, &guest)?;
            add_forward(context, &mut machine, item).map(|()| machine)
        });
        Message::Network(NetworkMsg::ForwardAdded(id, added.map(Box::new).map_err(|failure| failure.0)))
    });
}

fn toggle_service(app: &mut App, machine: &Machine, n: usize) {
    let Some(service) = Service::ALL.get(n).copied() else { return };
    let Some(facts) = app.areas.network.facts.get(&machine.id) else { return };
    let on = facts.access.get(service) != Some(true);
    let (id, machine) = (machine.id.clone(), machine.clone());
    app.jobs.spawn(format!("remote access {id}"), move |context| {
        let chosen = choose(context, &machine, service, on).map_err(|failure| failure.0);
        Message::Network(NetworkMsg::Chosen(id, service, on, chosen))
    });
}

fn set_folder(app: &mut App, id: &str, path: String) {
    save(app, id, "shared folder", move |context, machine| {
        if let Some(problem) = share_problem(context, &path) {
            return Err(Failure(problem));
        }
        machine.share = path;
        machine.save(context)?;
        if !machine.share.is_empty() {
            // The folder's address is shown from now on; the guest is given it at the next start.
            let _ = guesthouse_app_core::agent::share_key(context, machine);
        }
        Ok(())
    });
}

pub fn typed(app: &mut App, field: NetworkField, value: String) {
    if let Some(id) = app.current().map(|entry| entry.machine.id.clone()) {
        app.areas.network.typed.insert((id, field), value);
    }
}

pub fn chosen(app: &mut App, what: PathFor, paths: Vec<PathBuf>) {
    let Some(path) = paths.into_iter().next() else { return };
    match what {
        PathFor::Folder(id) => set_folder(app, &id, path.display().to_string()),
        PathFor::Token(id) => {
            app.jobs.spawn(format!("import token {id}"), move |context| {
                let imported = load(context, &id)
                    .and_then(|machine| import_token(context, &machine, Path::new(&path)))
                    .map_err(|failure| failure.0);
                Message::Network(NetworkMsg::TokenImported(id, imported))
            });
        }
    }
}

pub fn took(app: &mut App, msg: NetworkMsg) {
    match msg {
        NetworkMsg::Facts(id, facts) => {
            app.areas.network.reading_facts = false;
            app.areas.network.facts.insert(id, *facts);
        }
        NetworkMsg::ForwardAdded(id, Ok(machine)) => {
            app.writes += 1;
            stop_adding(app, &id);
            if let Some(entry) = app.entry_mut(&id) {
                entry.machine = *machine;
            }
        }
        NetworkMsg::ForwardAdded(_, Err(problem)) => app.problem(problem),
        NetworkMsg::Chosen(id, service, on, Ok(())) => chose(app, &id, service, on),
        NetworkMsg::Chosen(_, _, _, Err(problem)) => app.problem(problem),
        NetworkMsg::TokenImported(id, Ok(())) => {
            if let Some(facts) = app.areas.network.facts.get_mut(&id) {
                facts.token_missing = false;
            }
        }
        NetworkMsg::TokenImported(_, Err(problem)) => app.problem(problem),
        NetworkMsg::Viewed(viewed) => remote::took(app, *viewed),
        NetworkMsg::Cards(cards, looks) => {
            let state = &mut app.areas.network;
            state.reading_cards = false;
            state.cards = cards;
            state.card_looks = looks;
        }
    }
}

/// A Remote Access choice is in the guest's settings: the apply task takes it to a running Windows
/// now, and otherwise its next start or its install does.
fn chose(app: &mut App, id: &str, service: Service, on: bool) {
    if let Some(facts) = app.areas.network.facts.get_mut(id) {
        facts.access.set(service, on);
    }
    let Some(entry) = app.entry(id) else { return };
    let machine = entry.machine.clone();
    match reaches_by(&machine, &entry.status) {
        Reaches::Now => app.launch_task(&machine, APPLY_TASK, None),
        later => app.toast(later.text()),
    }
}

/// Each second, from the controller's tick: the looks the area keeps going while the window is open.
pub fn tick(app: &mut App) {
    if !app.window.open {
        return;
    }
    app.areas.network.ticks += 1;
    let ticks = app.areas.network.ticks;
    if let Some(entry) = app.current() {
        let machine = entry.machine.clone();
        let running = entry.status.state == State::Running;
        let state = &app.areas.network;
        let adding = state.adding.as_ref().is_some_and(|(id, _)| *id == machine.id);
        let stale = state
            .facts
            .get(&machine.id)
            .is_none_or(|facts| !facts.fits(&machine) || (adding && facts.beside.is_none()));
        if !state.reading_facts && (stale || ticks.is_multiple_of(FACTS_EVERY)) {
            app.areas.network.reading_facts = true;
            let id = machine.id.clone();
            app.jobs.spawn(format!("network facts {id}"), move |context| {
                Message::Network(NetworkMsg::Facts(
                    id,
                    Box::new(facts::read(context, &machine, running, adding)),
                ))
            });
        }
        // A look at Remote View can close pairing and write what it holds: none in a look-only run.
        if !app.look_only && tab_of(CardId::RemoteView) == Some(app.tab) && ticks.is_multiple_of(LOOK_EVERY) {
            remote::look(app);
        }
    }
    look_at_cards(app, ticks);
}

/// The card's sharing, looked at while a machine runs and its card's tab or Overview shows.
fn look_at_cards(app: &mut App, ticks: u32) {
    let running: Vec<Running> = app
        .machines
        .iter()
        .filter(|entry| entry.status.state == State::Running)
        .filter_map(|entry| {
            let slot = entry.status.slot?;
            let qemu = entry.status.qemu.map(|seen| seen.pid);
            Some(Running { machine: entry.machine.clone(), slot, qemu })
        })
        .collect();
    let state = &mut app.areas.network;
    if running.is_empty() {
        state.cards.clear();
        state.card_looks.clear();
        return;
    }
    // Overview says the shown machine's part of it too.
    let shows = tab_of(CardId::CardShare) == Some(app.tab) || app.tab == guesthouse_ui::TabId::Overview;
    if !shows || state.reading_cards || !ticks.is_multiple_of(LOOK_EVERY) {
        return;
    }
    state.reading_cards = true;
    let (before, at) = (state.card_looks.clone(), state.started.elapsed());
    app.jobs.spawn("card share", move |context| {
        let (cards, looks) = share::look(context, &running, &before, at);
        Message::Network(NetworkMsg::Cards(cards, looks))
    });
}
