//! The command palette, Ctrl+K: which actions it offers now, and which of them a query finds, in
//! what order. It has nothing of Windows in it, so its tests run on any system.
//!
//! It offers only what the page's own buttons would do now, and each entry is the very messages
//! those buttons send, in order: an action on a machine whose page isn't the one shown goes to its
//! page first, as the buttons are there. So nothing can be done from the palette that the buttons
//! would refuse. What can't be undone isn't offered: Delete, and Force Stop, which turns a machine
//! off as pulling its plug would, are left to their own buttons.
//!
//! A query matches an entry when each of its words, in any order and any case, begins a word of the
//! entry's name or of its machine's name, or another word people know it by: `win st` finds Start win11,
//! and `stop` finds Shut Down. The entries are then in three runs, each in the palette's own order:
//! those whose name begins with the whole query, then those whose machine's name begins with its first
//! word, then the rest.

#![allow(dead_code)]

use guesthouse_control::{Card, Machine, State, System, VmmBackend};

use crate::shell::Section;

/// Whether a machine's Start can be pressed now, on its page, in All Machines and in the palette.
pub fn can_start(machine: &Machine) -> bool {
    matches!(machine.state, State::Off | State::Failed) && machine.working.is_none() && !machine.needs_owner
}

/// Whether a machine can be asked to shut down now: Shut Down, and not Force Stop, which its button
/// turns into once it's stopping, and which the palette doesn't offer. The service has a paused one go on
/// for that.
pub fn can_ask_to_stop(machine: &Machine) -> bool {
    matches!(machine.state, State::Starting | State::Running | State::Paused) && !machine.needs_owner
}

/// Whether Guesthouse's own VMM runs a machine. Only one of those can be paused, and it shows the screen itself, from
/// the firmware on, whatever the guest is and has.
pub fn is_on_own_vmm(machine: &Machine) -> bool {
    machine.vmm_backend == VmmBackend::Native
}

/// Whether a machine can be paused now, by the service's own rules.
pub fn can_pause(machine: &Machine) -> bool {
    machine.state == State::Running
        && is_on_own_vmm(machine)
        && machine.chosen_card == Card::None
        && machine.set_up
        && !machine.needs_owner
}

/// Whether a paused machine can go on now.
pub fn can_continue(machine: &Machine) -> bool {
    machine.state == State::Paused && !machine.needs_owner
}

/// Whether a machine that was asked to shut down can be turned off at once now, by Force Stop: its
/// guest may hang and never shut down. To the service it's a second Stop.
pub fn can_force_stop(machine: &Machine) -> bool {
    matches!(machine.state, State::Stopping | State::StoppingStalled) && !machine.needs_owner
}

/// Whether a Linux guest has a screen to open: one made with a desktop, one started from this PC's
/// own partitions, which is the user's own system and not a server Guesthouse made, or one on Guesthouse's own VMM.
pub fn linux_has_screen(machine: &Machine) -> bool {
    machine.desktop.is_some() || machine.drive.is_some() || is_on_own_vmm(machine)
}

/// Whether only the person can shut a machine's guest down, from inside it: one started from this PC's
/// own partitions has nothing of Guesthouse's to ask. Its Shut Down stops nothing by itself.
pub fn shuts_down_from_inside(machine: &Machine) -> bool {
    machine.drive.is_some()
}

/// Whether a machine's screen can be opened now: on and set up, and a Linux guest with a screen
/// (`linux_has_screen`). Guesthouse's viewer reaches the guest without the network; a Windows guest
/// still waits for an address, the sign that it's up. One that shuts down keeps its screen until it's
/// off: a program in it may ask whether to save something, and only the person can answer. On
/// Guesthouse's own VMM it's there for as long as the machine runs.
pub fn can_open_screen(machine: &Machine, has_address: bool) -> bool {
    let is_there = matches!(machine.state, State::Running | State::Paused) || can_force_stop(machine);
    if is_on_own_vmm(machine) {
        return is_there && !machine.needs_owner;
    }
    (if machine.system == System::Linux { linux_has_screen(machine) } else { has_address })
        && is_there
        && machine.set_up
        && !machine.needs_owner
}

/// One thing a palette entry does, as the button that does it would: each is one of the app's
/// messages.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Step {
    /// Go into a machine's page, on its Overview, as its card in All Machines does.
    Open(String),
    /// Show a section of the machine's page that's shown.
    Section(Section),
    /// The shown machine's Start, Shut Down, Pause, Continue and Open Screen.
    Start,
    Stop,
    Pause,
    Continue,
    Screen,
    /// The page with every machine on it, as the title bar's All Machines does.
    AllMachines,
    NewMachine,
    Settings,
    /// Hide the machine bar, or show it, as the app's menu does.
    MachineBar,
    Report,
    /// Look for a newer Guesthouse now, as Settings' Check Now does.
    Look,
}

/// What an entry is about, which the list shows as a heading over its entries.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Group {
    /// The machine whose page is shown, or another one, by name, with its state.
    Machine { name: String, state: State },
    /// The app's own: All Machines, New Machine, Settings, Send Report.
    App,
}

impl Group {
    pub fn heading(&self) -> String {
        match self {
            Group::Machine { name, state } => format!("{name} · {}", state.name()),
            Group::App => "App".to_owned(),
        }
    }
}

/// One thing the palette offers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    /// Which entry it is, unique in the list.
    pub key: String,
    /// What it's called.
    pub name: String,
    /// A few words beside it, if it needs them.
    pub hint: String,
    pub group: Group,
    /// What it does, in order.
    pub steps: Vec<Step>,
}

impl Entry {
    /// Other words it's found by, which the window doesn't use for it: Shut Down was Stop, and is in
    /// other programs, and Sharing has Remote View.
    fn also(&self) -> &'static str {
        match self.steps.last() {
            Some(Step::Stop) => "stop",
            Some(Step::Continue) => "resume",
            Some(Step::Section(Section::RemoteView)) => "remote view",
            _ => "",
        }
    }

    /// The machine it's about, if any.
    fn machine(&self) -> Option<&str> {
        match &self.group {
            Group::Machine { name, .. } => Some(name),
            Group::App => None,
        }
    }

    /// What the list's row is called by a screen reader: its name, its hint, and its group.
    pub fn spoken(&self) -> String {
        let mut words = self.name.clone();
        if !self.hint.is_empty() {
            words.push_str(", ");
            words.push_str(&self.hint);
        }
        if let Group::Machine { name, .. } = &self.group
            && !self.name.contains(name.as_str())
        {
            words.push_str(", ");
            words.push_str(name);
        }
        words
    }
}

/// Where the window is, as far as the palette goes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Here {
    /// A machine's page, by name, on a section.
    Machine(String, Section),
    /// Settings, All Machines, or a sheet over any page.
    Elsewhere,
}

/// What the palette is offered from: where the window is, the machines as the service last said
/// (none while it can't be asked), which of them have an address, whether a look for a newer
/// Guesthouse can be asked for now, and whether the machine bar shows.
pub struct Now<'a> {
    pub here: Here,
    /// `None` while the service can't be asked: then only the app's own are offered.
    pub machines: Option<&'a [Machine]>,
    /// Whether each machine, by name, has an address, for Open Screen.
    pub addressed: &'a dyn Fn(&Machine) -> bool,
    pub can_look: bool,
    pub machine_bar: bool,
}

const PAUSE_HINT: &str = "keeps it in memory";
const CONTINUE_HINT: &str = "goes on where it was";

/// What Shut Down does to a machine, beside it.
fn stop_hint(machine: &Machine) -> &'static str {
    if shuts_down_from_inside(machine) { "from inside it" } else { "asks its guest" }
}

/// What the palette offers now, in its own order: the shown machine's actions and its other
/// sections, then each other machine's, then the app's own.
pub fn entries(now: &Now) -> Vec<Entry> {
    let mut list = Vec::new();
    let shown = match &now.here {
        Here::Machine(name, section) => Some((name.as_str(), *section)),
        _ => None,
    };
    let machines = now.machines.unwrap_or_default();
    let shown_machine = shown.and_then(|(name, _)| machines.iter().find(|machine| machine.name == name));
    if let (Some(machine), Some((_, section))) = (shown_machine, shown) {
        let group = Group::Machine { name: machine.name.clone(), state: machine.state };
        let mut add = |key: &str, name: &str, hint: &str, steps: Vec<Step>| {
            list.push(Entry {
                key: format!("{key}:{}", machine.name),
                name: name.to_owned(),
                hint: hint.to_owned(),
                group: group.clone(),
                steps,
            });
        };
        if can_open_screen(machine, (now.addressed)(machine)) {
            add("screen", "Open Screen", "", vec![Step::Screen]);
        }
        if can_start(machine) {
            add("start", "Start", "boots it", vec![Step::Start]);
        }
        if can_ask_to_stop(machine) {
            add("stop", "Shut Down", stop_hint(machine), vec![Step::Stop]);
        }
        if can_pause(machine) {
            add("pause", "Pause", PAUSE_HINT, vec![Step::Pause]);
        }
        if can_continue(machine) {
            add("continue", "Continue", CONTINUE_HINT, vec![Step::Continue]);
        }
        // One that needs an owner has no sections until it has one.
        for other in Section::ALL.into_iter().filter(|other| *other != section && !machine.needs_owner) {
            add(&format!("section {}", other.label()), other.label(), "section", vec![Step::Section(other)]);
        }
    }
    for machine in
        machines.iter().filter(|machine| Some(machine.name.as_str()) != shown.map(|(name, _)| name))
    {
        let group = Group::Machine { name: machine.name.clone(), state: machine.state };
        let name = &machine.name;
        let open = Step::Open(name.clone());
        let mut add = |key: &str, words: String, hint: &str, steps: Vec<Step>| {
            list.push(Entry {
                key: format!("{key}:{name}"),
                name: words,
                hint: hint.to_owned(),
                group: group.clone(),
                steps,
            });
        };
        add("go", format!("Go to {name}"), "", vec![open.clone()]);
        if can_open_screen(machine, (now.addressed)(machine)) {
            add("screen", format!("Open {name}'s Screen"), "", vec![open.clone(), Step::Screen]);
        }
        if can_start(machine) {
            add("start", format!("Start {name}"), "boots it", vec![open.clone(), Step::Start]);
        }
        if can_ask_to_stop(machine) {
            add("stop", format!("Shut Down {name}"), stop_hint(machine), vec![open.clone(), Step::Stop]);
        }
        if can_pause(machine) {
            add("pause", format!("Pause {name}"), PAUSE_HINT, vec![open.clone(), Step::Pause]);
        }
        if can_continue(machine) {
            add("continue", format!("Continue {name}"), CONTINUE_HINT, vec![open, Step::Continue]);
        }
    }
    let mut app = |key: &str, name: &str, hint: &str, steps: Vec<Step>| {
        list.push(Entry {
            key: key.to_owned(),
            name: name.to_owned(),
            hint: hint.to_owned(),
            group: Group::App,
            steps,
        });
    };
    // With no machine there is no All Machines, and no bar.
    if !machines.is_empty() {
        app("all", "All Machines", "", vec![Step::AllMachines]);
    }
    if now.machines.is_some() {
        app("new", "New Machine", "", vec![Step::NewMachine]);
    }
    app("settings", "Settings", "", vec![Step::Settings]);
    if !machines.is_empty() {
        let words = if now.machine_bar { "Hide Machine Bar" } else { "Show Machine Bar" };
        app("bar", words, "", vec![Step::MachineBar]);
    }
    app("report", "Send Report", "", vec![Step::Report]);
    if now.can_look {
        app("look", "Look for Updates", "in Settings", vec![Step::Settings, Step::Look]);
    }
    list
}

/// The words of `text`, lowercase, split at spaces and at the dashes, underscores and apostrophes
/// inside a name, with each whole name too.
fn words(text: &str) -> Vec<String> {
    let mut found = Vec::new();
    for word in text.split_whitespace() {
        let word = word.to_lowercase();
        found.extend(word.split(['-', '_', '\'']).filter(|part| !part.is_empty()).map(str::to_owned));
        found.push(word);
    }
    found
}

/// The entries `query` finds, in the order described at the top: each word of the query begins a
/// word of the entry's name, its machine's or its other words, in any case. An empty query finds them
/// all.
pub fn matching(entries: &[Entry], query: &str) -> Vec<Entry> {
    let asked: Vec<String> = query.split_whitespace().map(str::to_lowercase).collect();
    if asked.is_empty() {
        return entries.to_vec();
    }
    let whole = query.trim().to_lowercase();
    let mut runs: [Vec<Entry>; 3] = Default::default();
    for entry in entries {
        let mut known = words(&entry.name);
        known.extend(words(entry.also()));
        if let Some(machine) = entry.machine() {
            known.extend(words(machine));
        }
        if !asked.iter().all(|word| known.iter().any(|known| known.starts_with(word.as_str()))) {
            continue;
        }
        let run = if entry.name.to_lowercase().starts_with(&whole) {
            0
        } else if entry.machine().is_some_and(|machine| machine.to_lowercase().starts_with(asked[0].as_str()))
        {
            1
        } else {
            2
        };
        runs[run].push(entry.clone());
    }
    runs.into_iter().flatten().collect()
}

/// A key pressed in the palette's box, by its virtual-key code: Up and Down move, Enter runs.
/// Escape is the dialog's own, which closes it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Key {
    Up,
    Down,
    Run,
}

impl Key {
    pub fn of(key: u32) -> Option<Key> {
        match key {
            0x26 => Some(Key::Up),
            0x28 => Some(Key::Down),
            0x0D => Some(Key::Run),
            _ => None,
        }
    }
}

/// Whether a key pressed is Ctrl+K, which opens the palette: K with Control, and neither Alt nor
/// Windows, so AltGr's characters and Windows' own shortcuts are left alone.
pub fn is_palette_key(key: u32, control: bool, alt: bool, windows: bool) -> bool {
    const K: u32 = 0x4B;
    key == K && control && !alt && !windows
}

/// Where the highlight goes from `at` on `key`, in a list `count` long: it stops at either end.
pub fn moved(at: usize, key: Key, count: usize) -> usize {
    match key {
        Key::Up => at.saturating_sub(1),
        Key::Down => (at + 1).min(count.saturating_sub(1)),
        Key::Run => at,
    }
}

#[cfg(test)]
mod tests;
