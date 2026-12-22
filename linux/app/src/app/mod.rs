//! The controller: one thread owns the app's state (`App`), takes `Message`s in order, and after each
//! batch builds a new `AppModel` for the window (`view_model::build`). Anything slow is a job
//! (`jobs.rs`) that answers with a message. `app-core` is called in this process, as the GTK app does:
//! there is no service on Linux.
//!
//! The window is the main thread's (`window.rs`): it opens one when the controller asks, and tells it
//! when that window has closed. The controller decides what a close means: with the icon in the tray
//! the app stays, otherwise it ends.

mod jobs;
mod library;
pub(crate) mod logs;
mod look;
mod machine_bar;
mod message;
mod palette;
mod questions;
pub mod refresh;
mod requests;
pub mod running_tools;
pub mod updates;

pub use jobs::Jobs;
pub use message::Message;
pub use questions::Question;

use crate::actions::AreaState;
use crate::shell::notify::Notifier;
use crate::shell::prefs::{self, Look};
use crate::shell::sleep::SleepGuard;
use crate::shell::tray::Tray;
use guesthouse_app_core::context::Context;
use guesthouse_app_core::log::write_log;
use guesthouse_app_core::machine::{Machine, load};
use guesthouse_app_core::machine_use::{Counters, Use};
use guesthouse_app_core::settings::{Fields, read_prefs, write_prefs};
use guesthouse_app_core::tasks::Status;
use guesthouse_ui::{AppModel, CustomThemeColors, TabId, UiImage};
use std::sync::mpsc::{Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Instant, SystemTime};

/// One machine in the library, as the app knows it.
pub struct Entry {
    /// As its file was last read or saved.
    pub machine: Machine,
    pub status: Status,
    /// The last picture its screen left, and when it was written.
    pub picture: Option<(SystemTime, Arc<UiImage>)>,
    /// What its QEMU had taken at the last look, and from that and the look before, what it takes now.
    pub counters: Option<(Instant, Counters)>,
    pub taking: Option<Use>,
    /// What its next start brings it that this PC got while it ran, in a sentence.
    pub waiting: Option<String>,
    /// Recent lines from this machine's QEMU and Guesthouse daemon logs (#997).
    pub logs: Vec<String>,
}

impl Entry {
    pub fn new(machine: Machine) -> Self {
        Self {
            machine,
            status: Status::default(),
            picture: None,
            counters: None,
            taking: None,
            waiting: None,
            logs: Vec::new(),
        }
    }
}

/// A message at the window's corner. It goes by itself after `ticks_left` ticks of a second, as the
/// GTK app's toasts do, or when it is clicked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Toast {
    pub text: String,
    pub bad: bool,
    pub ticks_left: u32,
}

/// How long a note and a problem stay, in seconds: the GTK app's `TOAST_SECONDS` and
/// `PROBLEM_SECONDS`.
pub const TOAST_TICKS: u32 = 6;
pub const PROBLEM_TICKS: u32 = 10;
/// What a start over after a lost GPU says, the GTK app's words.
const STARTED_OVER: &str = "The graphics card was reset, so Guesthouse started over";

/// What the main thread is asked to do with the window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MainAsk {
    Open,
    Quit,
}

/// The window as the controller sees it.
#[derive(Debug, Default)]
pub struct WindowState {
    pub open: bool,
    /// The main thread was asked for a window and hasn't said it opened yet.
    pub asked: bool,
    /// The model says the window should close.
    pub closing: bool,
    /// Changed to ask the desktop to bring the open window forward (`AppModel::attention`).
    pub attention: u64,
    /// The desktop's token the latest ask came with (`AppModel::attention_token`).
    pub attention_token: Option<String>,
}

pub struct App {
    pub context: Arc<Context>,
    pub jobs: Jobs,
    /// The store's machines, in the order they were found.
    pub machines: Vec<Entry>,
    /// False until the first read of the store answers.
    pub loaded: bool,
    pub load_errors: Vec<String>,
    /// The id of the machine whose pages the window shows.
    pub selected: Option<String>,
    pub tab: TabId,
    /// All Machines shows in place of the machine's page.
    pub all_machines: bool,
    /// Whether the machine bar is on each machine's page (`machine_bar.rs`).
    pub machine_bar: bool,
    pub more_menu_open: bool,
    /// Changed to scroll the page to its end once (`AppModel::page_to_end`).
    pub page_to_end: u64,
    /// The token the window made for the screen about to open (`UiAction::ActivationToken`).
    pub activation_token: Option<String>,
    /// Settings shows in place of a machine's page or All Machines, whichever it was opened over. A
    /// sheet can be open over it.
    pub settings_open: bool,
    pub palette: Option<palette::Palette>,
    /// The look, its custom colors as they stand in their fields.
    pub look: Look,
    /// The custom colors as each last was one (`look.rs`).
    good_colors: CustomThemeColors,
    pub toast: Option<Toast>,
    /// The banner over the page: a newer release, machines that couldn't be read.
    pub news: Option<String>,
    pub question: Option<Question>,
    /// The machine whose account Overview shows, once asked.
    pub sign_in_shown: Option<String>,
    /// A VM runs in every slot, so no machine can start.
    pub vm_running: bool,
    /// This PC's memory at the last look, all of it and what was available, in bytes.
    pub ram: Option<(u64, u64)>,
    pub watch: refresh::Watch,
    /// The app's own saves of machine files, so a look begun before one isn't taken over it.
    pub writes: u64,
    pub updates: updates::Updates,
    pub at_login: bool,
    /// Nothing done by itself: no tidying of the store, no HDR note, no task a look would start, no
    /// pairing closed. What the person clicks still happens. For trying a build on a real store.
    pub look_only: bool,
    login_started: bool,
    pub starts_at_login: bool,
    pub window: WindowState,
    quitting: bool,
    /// Set once the controller is to stop.
    pub done: bool,
    pub tray: Option<Tray>,
    notifier: Option<Notifier>,
    sleep_guard: Option<SleepGuard>,
    /// Where the tray's clicks are sent.
    tray_inbox: Option<Sender<Message>>,
    /// Where the main thread hears `MainAsk`; none in tests.
    main: Option<Sender<MainAsk>>,
    /// The machine shown, for a start over after the GPU was lost (`gpu_loss.rs`).
    shown: Arc<Mutex<Option<String>>>,
    /// What each area keeps (`actions/AREA.rs`).
    pub areas: AreaState,
}

/// What `App::new` needs from the process around it.
pub struct Start {
    pub context: Arc<Context>,
    pub jobs: Jobs,
    pub at_login: bool,
    /// The machine to show first, after a start over.
    pub machine: Option<String>,
    /// This process is the start over after a lost GPU, which it says once, as the GTK app did.
    pub started_over: bool,
    pub main: Option<Sender<MainAsk>>,
    pub shown: Arc<Mutex<Option<String>>>,
    pub look_only: bool,
}

impl App {
    pub fn new(start: Start) -> Self {
        let prefs = read_prefs(&start.context);
        let look = prefs::look_here(&prefs);
        Self {
            good_colors: look.custom.clone(),
            look,
            starts_at_login: crate::shell::login::starts_at_login(&start.context.paths),
            context: start.context,
            jobs: start.jobs,
            machines: Vec::new(),
            loaded: false,
            load_errors: Vec::new(),
            selected: start.machine,
            tab: TabId::Overview,
            all_machines: false,
            machine_bar: prefs::wants_machine_bar(&prefs),
            more_menu_open: false,
            page_to_end: 0,
            activation_token: None,
            settings_open: false,
            palette: None,
            toast: start.started_over.then(|| Toast {
                text: STARTED_OVER.to_owned(),
                bad: false,
                ticks_left: PROBLEM_TICKS,
            }),
            news: None,
            question: None,
            sign_in_shown: None,
            vm_running: false,
            ram: None,
            watch: refresh::Watch::default(),
            writes: 0,
            updates: updates::Updates::default(),
            at_login: start.at_login,
            look_only: start.look_only,
            login_started: false,
            window: WindowState::default(),
            quitting: false,
            done: false,
            tray: None,
            notifier: None,
            sleep_guard: None,
            tray_inbox: None,
            main: start.main,
            shown: start.shown,
            areas: AreaState::default(),
        }
    }

    /// A test's app: no store read, no tray, no window thread, jobs held.
    #[cfg(test)]
    pub fn for_tests(context: Arc<Context>, machines: Vec<Machine>) -> Self {
        let mut app = Self::new(Start {
            context,
            jobs: Jobs::held(),
            at_login: false,
            look_only: false,
            machine: None,
            started_over: false,
            main: None,
            shown: Arc::default(),
        });
        app.loaded(machines, Vec::new());
        app.window.open = true;
        app
    }

    pub fn prefs(&self) -> Fields {
        read_prefs(&self.context)
    }

    /// Saves these fields into the preferences, keeping the rest.
    pub fn remember(&self, fields: Fields) {
        if let Err(failure) = write_prefs(&self.context, fields) {
            let _ = write_log(&self.context, &format!("app: could not remember a setting: {failure}"));
        }
    }

    pub fn toast(&mut self, text: impl Into<String>) {
        self.toast = Some(Toast { text: text.into(), bad: false, ticks_left: TOAST_TICKS });
    }

    /// Tells the user about a failure, and leaves it in the log with the rest of the story.
    pub fn problem(&mut self, text: impl Into<String>) {
        let text = text.into();
        let _ = write_log(&self.context, &format!("app: {text}"));
        self.toast = Some(Toast { text, bad: true, ticks_left: PROBLEM_TICKS });
    }

    pub fn entry(&self, id: &str) -> Option<&Entry> {
        self.machines.iter().find(|entry| entry.machine.id == id)
    }

    pub fn entry_mut(&mut self, id: &str) -> Option<&mut Entry> {
        self.machines.iter_mut().find(|entry| entry.machine.id == id)
    }

    /// The machine whose pages the window shows: the chosen one, or the first.
    pub fn current(&self) -> Option<&Entry> {
        self.selected.as_deref().and_then(|id| self.entry(id)).or_else(|| self.machines.first())
    }

    /// Changes a machine's file on a job's thread: `change` is made to the file as it is now, so a
    /// change made meanwhile by a task or `guesthouse-vm` stays. The window shows the file as saved
    /// once it answers (`Message::Saved`). This is how a page saves a setting.
    pub fn change_machine(
        &mut self,
        id: &str,
        what: &str,
        change: impl FnOnce(&mut Machine) + Send + 'static,
    ) {
        self.writes += 1;
        let id = id.to_owned();
        self.jobs.spawn(format!("{what} {id}"), move |context| {
            let saved = load(context, &id).and_then(|known| {
                let mut changed = known.clone();
                change(&mut changed);
                let current = changed.save_changes(context, &known)?;
                if current.cpu_scheduling != known.cpu_scheduling {
                    guesthouse_app_core::cpu_scheduling::start(context, &current);
                }
                Ok(current)
            });
            Message::Saved(id, saved.map(Box::new).map_err(|failure| failure.0))
        });
    }

    fn saved(&mut self, id: &str, saved: Result<Box<Machine>, String>) {
        self.writes += 1;
        match saved {
            Ok(machine) => {
                if let Some(entry) = self.entry_mut(id) {
                    entry.machine = *machine;
                }
            }
            Err(problem) => self.problem(problem),
        }
    }

    /// Applies one message.
    pub fn update(&mut self, message: Message) {
        match message {
            Message::Ui(action) => crate::actions::act(self, action),
            Message::Asked(asked) => self.asked(asked),
            Message::Tray(ask) => self.tray_asked(ask),
            Message::NotificationClicked => self.present(),
            Message::WindowOpened => self.window_opened(),
            Message::WindowClosed => self.window_closed(),
            Message::Tick => self.tick(),
            Message::Loaded(machines, errors) => {
                self.loaded(machines, errors);
                // First-run setup is offered once, as the GTK app does.
                crate::actions::new_machine::setup::offer(self);
            }
            Message::Looked(report) => {
                self.took_look(*report);
                // The Storage area reads the shown machine's disk again when it changed.
                crate::actions::storage::keep_up(self);
            }
            Message::Saved(id, saved) => self.saved(&id, saved),
            Message::Done(Err(problem)) => self.problem(problem),
            Message::Done(Ok(())) => {}
            Message::Updates(msg) => self.updates_took(msg),
            Message::ToolsKept(kept) => self.running_tools_kept(kept),
            area => crate::actions::took(self, area),
        }
        if let Ok(mut shown) = self.shown.lock() {
            *shown = self.current().map(|entry| entry.machine.id.clone());
        }
    }

    fn tell_main(&mut self, ask: MainAsk) {
        if let Some(main) = &self.main {
            let _ = main.send(ask);
        }
    }
}

/// Runs the controller on this thread until the app ends, sending each new model to the window that
/// is open (`models` holds its channel while it is).
pub fn run(mut app: App, inbox: Receiver<Message>, models: Arc<Mutex<Option<Sender<AppModel>>>>) {
    app.start();
    let mut last_sent: Option<AppModel> = None;
    while let Ok(message) = inbox.recv() {
        let mut opened = matches!(message, Message::WindowOpened);
        app.update(message);
        while let Ok(more) = inbox.try_recv() {
            opened |= matches!(more, Message::WindowOpened);
            app.update(more);
        }
        if opened {
            last_sent = None;
        }
        if app.window.open || app.window.asked {
            let model = crate::view_model::build(&app);
            if last_sent.as_ref() != Some(&model)
                && let Some(window) = models.lock().ok().and_then(|slot| slot.clone())
                && window.send(model.clone()).is_ok()
            {
                last_sent = Some(model);
            }
        } else {
            last_sent = None;
        }
        if app.done {
            break;
        }
    }
    app.stop();
}
