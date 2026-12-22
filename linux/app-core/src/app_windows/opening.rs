//! What the small window of `guesthouse --app` says while a program is being opened, and what it
//! offers when the opening stops. A click on a launcher entry has no terminal, and a machine that is
//! off takes a minute to come up, so without this a person sees nothing at all for that minute, and
//! nothing ever when it fails. Words and choices only, so that they are tested without a display.

use super::launcher;
use crate::context::Context;
use crate::machine::Machine;

/// How far an opening has come.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Stage {
    /// The machine is paused, and is let go on.
    Continuing,
    /// The machine is off or coming up, and is waited for.
    Starting,
    /// The machine runs, and the helper in its guest is waited for.
    Reaching,
    /// The helper answers and has been asked for the program.
    Asking,
}

/// Why an opening stopped, which decides the way on that is offered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Why {
    NotWindows,
    /// App windows is off for the machine.
    Off,
    /// The machine's whole screen is open in the app, and a machine shows one or the other.
    ScreenOpen,
    /// The machine is not running and did not get there.
    NotStarted,
    /// The desktop session is not a Wayland one. Only a caller with a display can find this.
    NotWayland,
    Other,
}

/// An opening that stopped, in the words a command prints.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stopped {
    pub why: Why,
    pub text: String,
}

impl Stopped {
    pub fn new(why: Why, text: impl Into<String>) -> Self {
        Self { why, text: text.into() }
    }
}

/// What a program with no name to go by is called.
const NO_NAME: &str = "the program";

/// A name from the program word alone: the file's name without `.exe`, the last part of a Start menu
/// id, or a packaged app's own name out of its ID.
pub fn derived_name(program: &str) -> String {
    let last = program.rsplit(['\\', '/']).next().unwrap_or(program);
    // `Microsoft.WindowsNotepad_8wekyb3d8bbwe!App` is Microsoft's `WindowsNotepad`.
    let last = match last.split_once('!') {
        Some((package, _)) => {
            let family = package.split('_').next().unwrap_or(package);
            family.rsplit('.').next().unwrap_or(family)
        }
        None => last,
    };
    let lower = last.to_lowercase();
    let stem = [".exe", ".lnk"]
        .iter()
        .find(|ending| lower.ends_with(*ending))
        .map_or(last, |ending| &last[..last.len() - ending.len()]);
    let stem = stem.trim();
    if stem.is_empty() { NO_NAME.to_owned() } else { stem.to_owned() }
}

/// What the program is called in the window: the name of its launcher entry without the machine's,
/// as that is what the person clicked, else a name from the program word.
pub fn program_name(context: &Context, machine: &Machine, program: &str, start_menu: bool) -> String {
    let ending = launcher::entry_name("", machine);
    // The name before it has no bracket, so the first one opens the machine's part.
    let ending = ending.split_once(" (").map(|(_, machine)| format!(" ({machine}")).unwrap_or_default();
    launcher::list_all(context, machine)
        .into_iter()
        .find(|entry| entry.program == program && entry.start_menu == start_menu)
        .map(|entry| entry.name.strip_suffix(&ending).unwrap_or(&entry.name).trim().to_owned())
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| derived_name(program))
}

pub fn title(program: &str) -> String {
    format!("Opening {program}")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StepState {
    Done,
    Now,
    Later,
}

/// One line of the list the window shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Step {
    pub text: String,
    pub state: StepState,
}

/// The lines for an opening that began with `first` and has come as far as `stage`. A machine that was
/// already running has no line about starting, as nothing was started.
pub fn steps(machine: &str, program: &str, stage: Stage, first: Stage) -> Vec<Step> {
    let line = |at: Stage, now: String, done: String, later: String| {
        let (state, text) = match stage.cmp(&at) {
            std::cmp::Ordering::Greater => (StepState::Done, done),
            std::cmp::Ordering::Equal => (StepState::Now, now),
            std::cmp::Ordering::Less => (StepState::Later, later),
        };
        Step { text, state }
    };
    let mut steps = Vec::new();
    if matches!(first, Stage::Continuing | Stage::Starting) {
        let verb = if first == Stage::Continuing { "Continuing" } else { "Starting" };
        let coming = format!("{verb} {machine}");
        steps.push(line(first, coming.clone(), format!("{machine} is running"), coming));
    }
    let waiting = "Waiting for Windows".to_owned();
    steps.push(line(Stage::Reaching, waiting.clone(), "Windows is ready".to_owned(), waiting));
    let opening = title(program);
    steps.push(line(Stage::Asking, opening.clone(), opening.clone(), opening));
    steps
}

/// What the line says while a running machine is shut down so that it starts again with app windows on.
pub fn shutting_down(machine: &str) -> String {
    format!("Shutting down {machine}")
}

/// What the line says while the app is asked to close the machine's screen.
pub fn closing_screen(machine: &str) -> String {
    format!("Closing the screen of {machine}")
}

/// The one thing the window can do about an opening that stopped.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    /// Turns app windows on for a machine that is off, and opens the program.
    TurnOn,
    /// The same for a machine that runs, which has to start again for it.
    TurnOnAndRestart,
    /// Has the app close the machine's screen, and opens the program.
    CloseScreen,
    Again,
}

impl Action {
    pub fn label(self) -> &'static str {
        match self {
            Self::TurnOn => "Turn On and Open",
            Self::TurnOnAndRestart => "Turn On and Restart",
            Self::CloseScreen => "Close the Screen and Open",
            Self::Again => "Try Again",
        }
    }
}

/// What the window shows for an opening that stopped.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Offer {
    pub heading: String,
    pub body: String,
    pub action: Option<Action>,
    /// Whether the app's log is offered too, where what went wrong is written.
    pub log: bool,
}

pub const NOT_WAYLAND: &str = "App windows need a Wayland desktop session, and this one is not (an X11 \
session, or GDK_BACKEND set to x11). Log in with a Wayland session to use them; the machine's own screen \
works in either.";

/// The offer for an opening of `program` in `machine` that stopped. `running` is whether the machine
/// runs now, which a switch that counts from its next start has to say.
pub fn offer(stopped: &Stopped, machine: &str, program: &str, running: bool) -> Offer {
    let not_opened = format!("{program} was not opened");
    let (heading, body, action, log) = match stopped.why {
        Why::Off if running => (
            format!("App windows is off for {machine}"),
            format!(
                "The switch counts from the machine's next start. {machine} is running, and a restart \
                 closes whatever is open in it."
            ),
            Some(Action::TurnOnAndRestart),
            false,
        ),
        Why::Off => (
            format!("App windows is off for {machine}"),
            "Turn it on to open this machine's programs as windows of their own.".to_owned(),
            Some(Action::TurnOn),
            false,
        ),
        Why::ScreenOpen => (
            format!("The screen of {machine} is open"),
            "A machine shows its screen or its app windows, one at a time.".to_owned(),
            Some(Action::CloseScreen),
            false,
        ),
        Why::NotWayland => ("This needs a Wayland session".to_owned(), NOT_WAYLAND.to_owned(), None, false),
        Why::NotStarted => {
            (format!("{machine} did not start"), stopped.text.clone(), Some(Action::Again), true)
        }
        Why::NotWindows => (not_opened, stopped.text.clone(), None, false),
        Why::Other => (not_opened, stopped.text.clone(), Some(Action::Again), true),
    };
    Offer { heading, body, action, log }
}
