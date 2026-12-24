//! Application state, lifecycle, and module wiring backed by `guesthouse-ui` (`shared/ui`).

use std::net::IpAddr;
#[cfg(test)]
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::sync::mpsc::Sender;
use std::time::Duration;

use guesthouse_control::client::Unreached;
use guesthouse_control::report::{ProblemKind, issue_link};
#[allow(unused_imports)]
use guesthouse_control::{
    Answer, Bridging, Card, CardInfo, Event, HyperV, Machine, NetworkMode, ShareInfo, State, System,
};
use guesthouse_remote_view_core::share::ShareState;
use guesthouse_ui::{AccentColor, BackdropMode, CustomThemeColors, ThemeFlavor};

use crate::bridge::{self, Job, Looking, Seen, Watch, Window};
use crate::console::Console;
use crate::hyper_v::Feature;
use crate::log::Log;
use crate::palette;
use crate::preferences::{Preferences, WhenOut};
use crate::remote_view::{Ask, Facts, Viewing};
use crate::report::{self, Prepared};
use crate::update::{self, Updater, Updates};

mod app_modals_vm;
mod choices;
mod command_palette;
mod dispatch;
mod drive_setup;
mod forms;
mod lines;
mod message;
mod new_machine_vm;
mod pages;
mod pausing;
mod plan;
#[cfg(feature = "preview")]
mod preview;
mod preview_cache;
mod remote_view_asks;
mod report_steps;
mod service_ops;
mod stopping;
mod ui_actions;
pub mod view_model;

pub use crate::shell::{Layout, Section};
#[allow(unused_imports)]
pub use choices::*;
#[allow(unused_imports)]
pub use drive_setup::{DriveChecks, DriveMessage, Said as DriveSaid, SetupAsk, candidate as drive_candidate};
pub use forms::*;
pub use lines::{Kind, Line, new_log, now_ms};
pub use message::Message;
#[allow(unused_imports)]
pub use plan::{desktop_name, downloading, plan};

/// How often an app left open looks for a newer Guesthouse by itself.
const LOOK_EVERY: Duration = Duration::from_secs(24 * 60 * 60);
/// How long a message that something went well stays: long enough to read the longest of them.
const NEWS_LASTS: Duration = Duration::from_secs(6);
/// The most lines a log keeps. The oldest go first.
const LOG_LIMIT: usize = 500;
/// Default logical window width used for legacy layout tests.
const DEFAULT_WIDTH: f64 = 1160.0;

/// Where a folder chosen in the picker goes.
#[allow(dead_code)]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum FolderFor {
    Form,
    Machine(usize),
    Location,
    Move,
}

/// What the app starts with.
#[derive(Clone, PartialEq)]
pub struct Start {
    pub first: Seen,
}

impl Start {
    pub fn new() -> Start {
        if !live() {
            return Start { first: Err(String::new()) };
        }
        Start { first: bridge::status() }
    }
}

fn live() -> bool {
    #[cfg(feature = "preview")]
    return !preview::wanted();
    #[cfg(not(feature = "preview"))]
    true
}

/// The page that shows, or the sheet over it. All Machines isn't one of these: it takes the place of
/// a machine's page (`Main::all_machines`).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Page {
    /// No machine's page: there is no machine yet, or the service hasn't said.
    Welcome,
    /// The selected machine's, or All Machines in its place.
    Machine,
    /// The New Machine sheet, over `back_to`.
    New,
    /// The report's sheet, over `back_to`.
    Report,
    /// The app's Settings, a page of its own.
    AppSettings,
}

#[derive(Clone)]
pub struct ReportPage {
    pub machine: Option<String>,
    pub kind: ProblemKind,
    pub what: String,
    pub contact: String,
    pub stage: ReportStage,
}

impl Default for ReportPage {
    fn default() -> Self {
        ReportPage {
            machine: None,
            kind: ProblemKind::default(),
            what: String::new(),
            contact: String::new(),
            stage: ReportStage::Writing { problem: None },
        }
    }
}

#[derive(Clone)]
pub enum ReportStage {
    Writing { problem: Option<String> },
    Preparing,
    Ready(Ready),
}

#[derive(Clone)]
pub struct Ready {
    pub prepared: Prepared,
    pub sending: bool,
    pub id: Option<String>,
    pub problem: Option<String>,
    pub saved: Option<String>,
}

#[cfg(test)]
mod state_words_tests;

#[derive(Clone, PartialEq, Eq)]
pub struct Account {
    pub machine: String,
    pub user: String,
    pub password: String,
}

/// What the app last said, in a message over the page. One that says something went well goes by
/// itself (`NEWS_LASTS`), and one that says something went wrong stays until it's clicked.
#[derive(Clone, PartialEq, Eq)]
pub struct News {
    pub text: String,
    pub bad: bool,
    /// What went wrong, if doing it again can put it right.
    about: Option<About>,
}

/// What a message that something went wrong is about. It is old news once the same goes well.
#[derive(Clone, PartialEq, Eq, Debug)]
enum About {
    Copy,
    /// Making the machine the user's own.
    Owner(String),
    /// Setting up the system of a machine that starts from a drive.
    Drive(String),
    /// Making the machine.
    Making(String),
    /// Turning on a feature of Windows.
    Feature(Feature),
    Job(std::mem::Discriminant<Job>, String),
}

#[derive(Clone, PartialEq, Eq)]
pub enum ConsoleState {
    Waiting,
    Connecting,
    Connected,
    Ended(String),
}

pub struct OpenConsole {
    pub machine: String,
    pub state: ConsoleState,
    id: u64,
    window: Console,
}

#[derive(Clone, Default, PartialEq, Eq)]
pub struct Palette {
    pub query: String,
    pub at: usize,
}

#[derive(Clone, PartialEq, Eq)]
pub struct SnapshotAsk {
    pub machine: String,
    pub id: u64,
    pub label: String,
    pub revert: bool,
}

#[derive(Clone, PartialEq, Eq)]
pub struct Making {
    pub name: String,
    pub lines: Log<Line>,
    pub ended: Option<Option<String>>,
    /// Why it failed was said, by its sheet or by a message.
    pub told: bool,
}

/// Root state for the Windows app controller.
pub struct Main {
    pub seen: Seen,
    pub page: Page,
    /// The page under the open sheet, which can be Settings.
    pub back_to: Page,
    /// The page Settings was opened from.
    pub settings_back: Page,
    /// All Machines shows in place of the selected machine's page. Settings and the sheets open over
    /// it and leave this as it is, and it's `false` again whenever the app goes to a machine.
    pub all_machines: bool,
    pub section: Section,
    pub layout: Layout,
    pub more_menu_open: bool,
    pub selected: Option<String>,
    pub log: Log<Line>,
    watch: Option<Watch>,
    watch_id: u64,
    pub(super) rewatch: bool,
    pub account: Option<Account>,
    pub news: Option<News>,
    /// A message that something went wrong, which a good one shows in place of for its moment.
    held_news: Option<News>,
    /// Which news is the last, so that the end of an earlier one doesn't take it away.
    news_id: u64,
    pub deleting: Option<String>,
    /// The run of a machine that Force Stop would end, while that's asked about.
    pub force_ask: Option<stopping::Run>,
    /// The runs of machines that were sent a Stop, which would end at once by another.
    stops_sent: Vec<stopping::Run>,
    pub drive_ask: Option<drive_setup::SetupAsk>,
    pub drive_confirm: Option<drive_setup::ConfirmAsk>,
    pub updates: Updates,
    updater: Arc<dyn Updater>,
    look_stop: Arc<AtomicBool>,
    download_stop: Option<Arc<AtomicBool>>,
    pub install_ask: bool,
    pub closing: bool,
    pub preferences: Preferences,
    pub opens_at_sign_in: bool,
    #[allow(dead_code)]
    pub installed: bool,
    pub snapshot_ask: Option<SnapshotAsk>,
    pub snapshot_label: String,
    pub form: Form,
    pub report: ReportPage,
    pub draft: Option<Draft>,
    pub pending_fwd_host: String,
    pub pending_fwd_guest: String,
    pub pending_fwd_proto: String,
    pub bridge_ask: bool,
    /// The feature of Windows that the person is asked about before it's turned on.
    pub feature_ask: Option<Feature>,
    /// The one that the service was asked to turn on, until it has answered.
    pub feature_asking: Option<Feature>,
    pub assigning: Option<String>,
    watch_waits_for_owner: bool,
    pub restart_ask: bool,
    pub palette: Option<Palette>,
    pub making: Option<Making>,
    pending_open: Option<String>,
    pub console: Option<OpenConsole>,
    console_id: u64,
    jobs: Sender<Job>,
    window: Window,
    hwnd: Arc<AtomicIsize>,
    pub theme: ThemeFlavor,
    pub accent: AccentColor,
    pub backdrop: BackdropMode,
    pub custom_theme: CustomThemeColors,
    live: bool,
    pub viewing: Option<Viewing>,
    looking: Option<Looking>,
    looking_id: u64,
    pub(super) previews: preview_cache::PreviewCache,
}

impl Drop for Main {
    fn drop(&mut self) {
        self.look_stop.store(true, Ordering::Relaxed);
    }
}

pub const DELETE_KEY: &str = "delete";
pub const NEW_TAG: &str = " new";
pub const REPORT_TAG: &str = " report";

pub fn reportable(machines: &[Machine]) -> impl Iterator<Item = &Machine> {
    machines.iter().filter(|machine| !machine.needs_owner)
}

impl Main {
    /// Initializes controller state, reads user preferences, and connects to the service.
    pub fn new(start: Start, window: Window, hwnd: Arc<AtomicIsize>) -> Self {
        let live = live();
        let jobs = if live { bridge::start(window.clone()) } else { std::sync::mpsc::channel().0 };
        let preferences = match crate::preferences::folder().filter(|_| live) {
            Some(folder) => Preferences::read(&folder),
            None => Preferences::default(),
        };
        let installed = crate::system::installed();
        let mut main = Main {
            seen: Err(Unreached::NoService.words().to_owned()),
            page: Page::Welcome,
            back_to: Page::Welcome,
            settings_back: Page::Welcome,
            all_machines: false,
            section: Section::Overview,
            layout: Layout::of(DEFAULT_WIDTH),
            more_menu_open: false,
            selected: None,
            log: new_log(),
            watch: None,
            watch_id: 0,
            rewatch: false,
            account: None,
            news: None,
            held_news: None,
            news_id: 0,
            deleting: None,
            force_ask: None,
            stops_sent: Vec::new(),
            drive_ask: None,
            drive_confirm: None,
            bridge_ask: false,
            feature_ask: None,
            feature_asking: None,
            assigning: None,
            watch_waits_for_owner: false,
            restart_ask: false,
            palette: None,
            updates: Updates::new(installed, guesthouse_control::WINDOWS_VERSION),
            updater: Arc::new(crate::system::Network::new(
                crate::preferences::folder().filter(|_| live && installed).as_deref(),
            )),
            look_stop: Arc::new(AtomicBool::new(false)),
            download_stop: None,
            install_ask: false,
            closing: false,
            theme: preferences.theme,
            accent: preferences.accent,
            backdrop: preferences.backdrop,
            custom_theme: preferences.custom_theme.clone(),
            preferences,
            opens_at_sign_in: live && crate::system::opens_at_sign_in(),
            installed,
            snapshot_ask: None,
            snapshot_label: String::new(),
            form: Form::default(),
            report: ReportPage::default(),
            draft: None,
            pending_fwd_host: String::new(),
            pending_fwd_guest: String::new(),
            pending_fwd_proto: "tcp".to_owned(),
            making: None,
            pending_open: None,
            console: None,
            console_id: 0,
            jobs,
            window,
            hwnd,
            live,
            viewing: None,
            looking: None,
            looking_id: 0,
            previews: preview_cache::PreviewCache::default(),
        };
        main.updates.download_by_itself = main.preferences.when_out == WhenOut::Download;
        main.schedule_daily_look();
        #[cfg(feature = "preview")]
        if !live {
            preview::stage(&mut main);
            return main;
        }
        main.take_status(start.first.clone());
        if let Some(first) = main.status().and_then(|s| view_model::preferred_machine_name(&s.machines)) {
            main.enter(first, Section::Overview);
        }
        if main.looks_by_itself() {
            main.updates_step(update::Input::Look);
        }
        main
    }
}

pub fn looking_turned_off() -> bool {
    std::env::var("GUESTHOUSE_UPDATE_CHECK").is_ok_and(|value| value == "0")
}

pub fn notes_of(version: &str) -> String {
    format!("https://github.com/ruxnlabs/guesthouse/releases/tag/v{version}")
}

pub fn address(machine: &Machine) -> Option<IpAddr> {
    machine.address.as_deref().and_then(|text| text.parse().ok())
}

/// How to reach a Linux machine by SSH, each with a short title, to leave the command room: from this PC
/// with no network needed, and at the machine's own address. The smallest window still cuts the command,
/// and shows the whole of it under the pointer.
#[allow(dead_code)]
pub fn ssh_lines(machine: &Machine, user: &str) -> Vec<(&'static str, String)> {
    let mut lines = Vec::new();
    if let Some(port) = machine.ssh_port {
        lines.push(("SSH", guesthouse_control::ssh_line(port, user)));
    }
    if let Some(address) = address(machine) {
        lines.push(("SSH by IP", format!("ssh {user}@{address}")));
    }
    lines
}

#[cfg(test)]
mod tests;
