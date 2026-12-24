//! Service requests, machine watching, console management, updates, and preference helpers.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use guesthouse_control::client::Unreached;
use guesthouse_control::{
    Answer, Bridging, Card, CardInfo, Event, HyperV, Machine, NetworkMode, State, VmmBackend,
};

use super::*;
use crate::bridge::{self, Ended, Job, Seen};
use crate::console::{self, Console};
use crate::preferences::{Preferences, WhenOut};
use crate::report::Asked;
use crate::update;

impl Main {
    pub fn status(&self) -> Option<&bridge::Status> {
        self.seen.as_ref().ok()
    }

    pub fn machine(&self) -> Option<&Machine> {
        let name = self.selected.as_deref()?;
        self.status()?.machines.iter().find(|machine| machine.name == name)
    }

    pub fn busy(&self) -> bool {
        self.making.as_ref().is_some_and(|making| making.ended.is_none())
    }

    pub fn cards(&self) -> &[CardInfo] {
        self.status().map(|status| status.cards.as_slice()).unwrap_or_default()
    }

    pub fn card_choices(&self) -> Vec<Card> {
        let named = self.status().into_iter().flat_map(|status| &status.cards);
        let named = named.map(|card| Card::Named(card.name.clone()));
        std::iter::once(Card::Default).chain(named).chain(std::iter::once(Card::None)).collect()
    }

    pub fn settings_cards(&self) -> Vec<Card> {
        let mut choices = self.card_choices();
        if let Some(draft) = &self.draft
            && !choices.contains(&draft.card)
        {
            choices.insert(choices.len() - 1, draft.card.clone());
        }
        choices
    }

    pub fn bridging(&self) -> Option<&Bridging> {
        self.status().map(|status| &status.bridging)
    }

    pub fn hyper_v(&self) -> HyperV {
        self.bridging().map(|bridging| bridging.hyper_v.clone()).unwrap_or_default()
    }

    /// Where Windows' feature that Guesthouse's own VMM runs on stands.
    pub fn platform(&self) -> HyperV {
        self.status().map(|status| status.native_vmm.platform.clone()).unwrap_or_default()
    }

    /// The feature that is being turned on now, as this window asked or as the service says of another's.
    pub(super) fn turning_on(&self) -> Option<Feature> {
        self.feature_asking.or_else(|| {
            [(Feature::HyperV, self.hyper_v()), (Feature::HypervisorPlatform, self.platform())]
                .into_iter()
                .find(|(_, stands)| matches!(stands, HyperV::TurningOn { .. }))
                .map(|(feature, _)| feature)
        })
    }

    /// Has the service turn `feature` on. It does one at a time, and so does the app, whose buttons wait meanwhile.
    pub(super) fn turn_on(&mut self, feature: Feature) {
        if self.feature_asking.is_some() {
            return;
        }
        if !self.live {
            if let Ok(status) = &mut self.seen {
                match feature {
                    Feature::HyperV => {
                        status.bridging.hyper_v = HyperV::RestartPending;
                        status.bridging.reason = Some(crate::hyper_v::RESTART_LINE.to_owned());
                    }
                    Feature::HypervisorPlatform => status.native_vmm.platform = HyperV::RestartPending,
                }
            }
            let (words, bad) = crate::hyper_v::ended_words(feature, None);
            self.tell(words, bad);
            return;
        }
        self.feature_asking = Some(feature);
        bridge::enable(feature, self.window.clone());
    }

    pub(super) fn make_mine(&mut self) {
        let Some(name) =
            self.machine().filter(|machine| machine.needs_owner).map(|machine| machine.name.clone())
        else {
            return;
        };
        if self.assigning.is_some() {
            return;
        }
        if !self.live {
            self.tell("A preview doesn't give machines an owner.", false);
            return;
        }
        self.assigning = Some(name.clone());
        let window = self.window.clone();
        let spawned = std::thread::Builder::new().name("assign".into()).spawn(move || {
            let ended = match crate::assign::own_account() {
                Some(owner) => crate::assign::ask_elevated(&name, &owner),
                None => Err("The app couldn't read which account it runs as.".to_owned()),
            };
            window.tell(Message::MadeMine(name, ended));
        });
        if let Err(error) = spawned {
            self.assigning = None;
            self.tell(format!("The app couldn't start the helper: {error}"), true);
        }
    }

    pub(super) fn restart_windows(&mut self) {
        if !self.live {
            self.tell("A preview doesn't restart Windows.", false);
            return;
        }
        if let Err(words) = crate::system::restart_windows() {
            self.tell(words, true);
        }
    }

    pub fn network_choices(&self) -> Vec<NetworkMode> {
        let adapters =
            self.bridging().filter(|bridging| bridging.available).map(|bridging| &bridging.adapters);
        let named = adapters
            .into_iter()
            .flatten()
            .map(|adapter| NetworkMode::Bridged { adapter: adapter.name.clone() });
        let mut choices: Vec<NetworkMode> = std::iter::once(NetworkMode::Shared).chain(named).collect();
        if let Some(draft) = &self.draft
            && !choices.contains(&draft.network_mode)
        {
            choices.push(draft.network_mode.clone());
        }
        choices
    }

    pub(super) fn follow_draft(&mut self) {
        let Some(machine) = self.machine() else {
            self.draft = None;
            return;
        };
        let keep = self.draft.as_ref().is_some_and(|draft| {
            draft.machine == machine.name
                && machine.state == State::Off
                && (draft.saving
                    || draft.refused.is_some()
                    || draft.changed(machine)
                    || draft.size_typed(machine))
        });
        if !keep {
            self.draft = Some(Draft::of(machine));
        }
    }

    pub(super) fn edit(&mut self, change: impl FnOnce(&mut Draft)) {
        if let Some(draft) = &mut self.draft
            && !draft.saving
        {
            change(draft);
            draft.refused = None;
        }
    }

    pub(super) fn save_settings(&mut self) {
        let Some(machine) = self.machine() else { return };
        if machine.state != State::Off {
            return;
        }
        let Some(draft) = self.draft.as_ref().filter(|draft| !draft.saving) else { return };
        if draft.settings().is_none() || draft.problem().is_some() {
            return;
        }
        if matches!(draft.network_mode, NetworkMode::Bridged { .. })
            && draft.network_mode != machine.network_mode
        {
            self.bridge_ask = true;
            return;
        }
        self.keep_settings();
    }

    pub(super) fn keep_settings(&mut self) {
        let Some(draft) = self.draft.as_mut().filter(|draft| !draft.saving) else { return };
        let Some(settings) = draft.settings() else { return };
        if !self.live {
            let name = draft.machine.clone();
            if let Ok(status) = &mut self.seen
                && let Some(machine) = status.machines.iter_mut().find(|machine| machine.name == name)
            {
                machine.memory_mb = settings.memory_mb;
                machine.processors = settings.processors;
                machine.chosen_card = settings.card;
                machine.nvapi_wrapper = settings.nvapi_wrapper;
                machine.tpm = settings.tpm;
                machine.network = settings.network;
                machine.shares = settings.shares;
                machine.network_mode = settings.network_mode;
                machine.forwards = settings.forwards;
                machine.nested_virtualization = settings.nested_virtualization;
                machine.camera = settings.camera;
                machine.vmm_backend = settings.vmm_backend;
            }
            self.follow_draft();
            return;
        }
        draft.saving = true;
        self.ask(|name| Job::Change(name, settings));
    }

    pub(super) fn grow(&mut self) {
        let Some(machine) = self.machine() else { return };
        let Some(size_gb) = self.draft.as_ref().and_then(|draft| draft.growth(machine)) else { return };
        self.ask(|name| Job::Grow(name, size_gb));
    }

    pub(super) fn browse_folder(&mut self, target: FolderFor) {
        let window = self.window.clone();
        let opened = crate::system::pick_folder(self.hwnd(), move |path| {
            let _ = window.tell(Message::PickedFolder(target, path));
        });
        if !opened {
            self.tell("The folder picker didn't open. Type the folder's path instead.", true);
        }
    }

    pub(super) fn open_report(&mut self) {
        if self.page != Page::Report
            && matches!(self.report.stage, ReportStage::Writing { .. })
            && self.report.machine.is_none()
            && self.report.what.is_empty()
        {
            self.report.machine = self.selected.clone().filter(|name| {
                self.page == Page::Machine
                    && !self.all_machines
                    && self
                        .status()
                        .is_some_and(|status| reportable(&status.machines).any(|m| &m.name == name))
            });
        }
        self.go(Page::Report);
    }

    pub(super) fn asked(&self) -> Asked {
        let status = self.status();
        let machine = self.report.machine.clone().filter(|name| {
            status.is_some_and(|status| status.machines.iter().any(|machine| &machine.name == name))
        });
        Asked {
            machine_system: machine.as_ref().and_then(|name| {
                status?.machines.iter().find(|machine| &machine.name == name).map(|machine| machine.system)
            }),
            machine,
            machines: status
                .map(|status| status.machines.iter().map(|machine| machine.name.clone()).collect())
                .unwrap_or_default(),
            card: status.and_then(|status| {
                status.cards.iter().find(|card| card.default).map(|card| card.name.clone())
            }),
            kind: self.report.kind,
            description: self.report.what.clone(),
            contact: self.report.contact.clone(),
        }
    }

    /// Says something over whatever page shows: that it went well, for a moment, or that it went wrong,
    /// until that's clicked away. A good one over a bad one gives its place back.
    pub(super) fn tell(&mut self, text: impl Into<String>, bad: bool) {
        let before = self.news.replace(News { text: text.into(), bad, about: None });
        self.held_news = before.filter(|before| before.bad).or(self.held_news.take()).filter(|_| !bad);
        self.news_id += 1;
        if bad || !self.live {
            return;
        }
        let (id, window) = (self.news_id, self.window.clone());
        let _ = std::thread::Builder::new().name("news".into()).spawn(move || {
            std::thread::sleep(NEWS_LASTS);
            let _ = window.tell(Message::NewsDone(id));
        });
    }

    /// Says that `about` went wrong. The message goes when the same goes well (`went_well`), or is clicked.
    pub(super) fn tell_failed(&mut self, about: About, text: impl Into<String>) {
        self.tell(text, true);
        if let Some(news) = &mut self.news {
            news.about = Some(about);
        }
    }

    /// Drops the message that `about` went wrong before, shown or waiting under a good one.
    pub(super) fn went_well(&mut self, about: &About) {
        for news in [&mut self.news, &mut self.held_news] {
            news.take_if(|news| news.about.as_ref() == Some(about));
        }
    }

    /// Takes the message away, and shows again the bad one a good one was shown in place of.
    pub(super) fn put_news_away(&mut self) {
        self.news = self.held_news.take();
        // The good one's time, if it isn't up yet, isn't this one's.
        self.news_id += 1;
    }

    /// Says why a making failed, once: its sheet does, when nothing lies over it, and a message does
    /// anywhere else. The service has removed the machine by then.
    pub(super) fn tell_failed_making(&mut self) {
        let on_sheet = self.page == Page::New;
        if on_sheet && (self.palette.is_some() || self.asking()) {
            return;
        }
        let Some(making) = self.making.as_mut().filter(|making| !making.told) else { return };
        let Some(Some(reason)) = &making.ended else { return };
        let (words, name) = (format!("{} couldn't be made: {reason}", making.name), making.name.clone());
        making.told = true;
        if !on_sheet {
            self.tell_failed(About::Making(name), words);
        }
    }

    /// Asks the service for `job` on the selected machine.
    pub(super) fn ask(&mut self, job: impl FnOnce(String) -> Job) {
        if let Some(name) = self.selected.clone() {
            self.ask_of(name, job);
        }
    }

    /// Asks the service for `job` on the machine `name`, which All Machines shows with the others
    /// and needn't be the selected one.
    pub(super) fn ask_of(&mut self, name: String, job: impl FnOnce(String) -> Job) {
        if self.live {
            let _ = self.jobs.send(job(name));
        }
    }

    /// Opens the machine `name`'s screen, and lets its window come in front of this one.
    pub(super) fn open_screen(&mut self, name: String) {
        // SAFETY: a plain call with ASFW_ANY.
        unsafe { windows_sys::Win32::UI::WindowsAndMessaging::AllowSetForegroundWindow(u32::MAX) };
        self.ask_of(name, Job::View);
    }

    pub(super) fn select(&mut self, name: Option<String>) {
        self.selected = name;
        self.watch = None;
        self.rewatch = false;
        self.log.clear();
        self.account = None;
        self.draft = None;
        self.follow_draft();
        self.snapshot_label.clear();
        self.snapshot_ask = None;
        self.watch_waits_for_owner = self.machine().is_some_and(|machine| machine.needs_owner);
        if let Some(name) = self.selected.clone().filter(|_| self.live && !self.watch_waits_for_owner) {
            self.watch_id += 1;
            self.watch = Some(bridge::watch(self.watch_id, name, self.window.clone()));
        }
        self.check_machine_drive();
        self.refresh_selected_preview(true);
    }

    pub(super) fn refresh_selected_preview(&mut self, request_if_stale: bool) {
        if !self.live {
            return;
        }
        let Some(machine) = self.machine().cloned() else {
            return;
        };
        if machine.state != State::Running {
            return;
        }
        self.previews.refresh_from_disk(&machine.name);
        if request_if_stale
            && self.page == Page::Machine
            && self.section == Section::Overview
            && palette::can_open_screen(&machine, address(&machine).is_some())
            && (machine.vmm_backend == VmmBackend::Native
                || !preview_cache::live_viewer_window_open(&machine.name))
            && self.previews.needs_capture(&machine.name, Duration::from_secs(12))
        {
            self.previews.mark_asked(&machine.name);
            let _ = self.jobs.send(Job::CapturePreview(machine.name));
        }
    }

    pub(super) fn take_status(&mut self, seen: Seen) {
        let was_away = self.seen.is_err();
        self.seen = seen;
        if !was_away && self.seen.is_err() {
            self.updates_step(update::Input::ServiceGone);
        }
        self.follow_stops();
        let Ok(status) = &self.seen else { return };
        let names: Vec<String> = status.machines.iter().map(|machine| machine.name.clone()).collect();
        let preferred = view_model::preferred_machine_name(&status.machines);
        self.end_stopped_console();
        if let Some(wanted) = self.pending_open.clone()
            && names.contains(&wanted)
        {
            self.pending_open = None;
            self.enter(wanted, Section::Overview);
            self.follow_draft();
            self.refresh_selected_preview(true);
            return;
        }
        match &self.selected {
            Some(name) if !names.contains(name) => {
                // All Machines, if it shows, goes on showing the ones that are left.
                self.select(preferred);
                if names.is_empty() {
                    self.turn_pages(Page::Machine, Page::Welcome);
                }
            }
            Some(_) if self.rewatch && was_away => self.select(self.selected.clone()),
            Some(_) if self.watch_waits_for_owner && self.machine().is_some_and(|m| !m.needs_owner) => {
                self.select(self.selected.clone())
            }
            Some(_) => {}
            None => {
                // The first machine there is has its own page shown.
                if let Some(first) = preferred {
                    self.all_machines = false;
                    self.select(Some(first));
                    self.turn_pages(Page::Welcome, Page::Machine);
                }
            }
        }
        self.follow_draft();
        self.refresh_selected_preview(true);
    }

    pub(super) fn answered(&mut self, job: Job, answer: Result<Answer, Unreached>) {
        if let Job::Change(name, _) = &job
            && let Some(draft) = self.draft.as_mut().filter(|draft| &draft.machine == name)
        {
            draft.saving = false;
            if let Ok(Answer::Refused { reason }) = &answer {
                draft.refused = Some(reason.clone());
                return;
            }
        }
        if let Job::Stop(name) = &job
            && !matches!(answer, Ok(Answer::Ok))
        {
            self.forget_stop(name);
        }
        let about = About::Job(std::mem::discriminant(&job), job.machine().to_owned());
        if matches!(answer, Ok(Answer::Ok | Answer::Account { .. } | Answer::RemoteDesktop { .. })) {
            self.went_well(&about);
        }
        match (job, answer) {
            (Job::View(_), Ok(Answer::Ok)) => {}
            (Job::View(_), Ok(Answer::Refused { reason })) => self.tell_failed(about, reason),
            (Job::Change(name, _), Ok(Answer::Ok)) => {
                self.tell(format!("{name}'s settings are saved, for when it next starts."), false)
            }
            (Job::Account(machine), Ok(Answer::Account { user, password })) => {
                if self.selected.as_deref() == Some(machine.as_str()) {
                    self.account = Some(Account { machine, user, password });
                }
            }
            (Job::RemoteDesktop(_), Ok(Answer::RemoteDesktop { address, port })) => {
                if let Err(words) = crate::system::remote_desktop(&address, port) {
                    self.tell(words, true);
                }
            }
            (Job::Delete(name), Ok(Answer::Ok)) => {
                self.previews.remove(&name);
                self.tell(format!("{name} is deleted."), false);
            }
            (Job::CapturePreview(name), Ok(Answer::Ok)) => {
                self.previews.refresh_from_disk(&name);
            }
            (Job::CapturePreview(_), _) => {}
            (Job::Snapshot(name, label), Ok(Answer::Ok)) => {
                if self.selected.as_deref() == Some(name.as_str()) {
                    self.snapshot_label.clear();
                }
                self.tell(
                    format!("Taking the snapshot {label} of {name}. Its log says when it's done."),
                    false,
                );
            }
            (Job::Move(name, folder), Ok(Answer::Ok)) => {
                let to = if folder.as_os_str().is_empty() {
                    "where the service keeps its machines".to_owned()
                } else {
                    folder.display().to_string()
                };
                self.tell(format!("Moving {name}'s disks to {to}. Its log says how it goes."), false);
            }
            (Job::Duplicate(name), Ok(Answer::Ok)) => {
                self.tell(
                    format!("Duplicating {name}. Its log says what the copy is called and how it goes."),
                    false,
                );
            }
            (Job::Grow(name, size_gb), Ok(Answer::Ok)) => {
                if let Ok(status) = &mut self.seen
                    && let Some(machine) = status.machines.iter_mut().find(|machine| machine.name == name)
                {
                    machine.size_gb = Some(size_gb);
                }
                if let Some(draft) = self.draft.as_mut().filter(|draft| draft.machine == name) {
                    draft.size_gb = Some(size_gb as f64);
                }
                self.tell(
                    format!(
                        "{name}'s disk may grow to {size_gb} GB. The guest takes the room at its next start."
                    ),
                    false,
                );
            }
            (Job::SetAllowMcp(name, on), Ok(Answer::Ok)) => {
                if let Ok(status) = &mut self.seen
                    && let Some(machine) = status.machines.iter_mut().find(|m| m.name == name)
                {
                    machine.allow_mcp = on;
                }
                let word = if on { "on" } else { "off" };
                self.tell(format!("MCP control for {name} is {word}."), false);
            }
            (_, Ok(Answer::Ok)) => {}
            (_, Ok(Answer::Refused { reason })) => self.tell_failed(about, reason),
            (_, Ok(_)) => self.tell_failed(about, Unreached::Garbled.words()),
            (_, Err(unreached)) => self.tell_failed(about, unreached.words()),
        }
    }

    pub(super) fn watched(&mut self, events: Vec<Event>) {
        for event in &events {
            if let (Event::State(state), Some(name), Ok(status)) = (event, &self.selected, &mut self.seen)
                && let Some(machine) = status.machines.iter_mut().find(|machine| &machine.name == name)
            {
                if *state == State::Running && machine.state != State::Running {
                    // The last boot's, until the next status says this one's (`stopping.rs`).
                    machine.console_pipe = None;
                }
                machine.state = *state;
            }
        }
        self.follow_draft();
        self.end_stopped_console();
        self.log.extend(events.into_iter().map(Line::of));
    }

    pub(super) fn open_console(&mut self) {
        let Some(name) = self.selected.clone().filter(|_| self.live) else { return };
        if let Some(open) = &self.console
            && open.machine == name
        {
            open.window.front();
            return;
        }
        let Some(pipe) = self.machine().and_then(|machine| machine.console_pipe.clone()) else {
            self.tell(format!("{name}'s console isn't served yet. It's there once {name} runs."), true);
            return;
        };
        self.console = None;
        self.console_id += 1;
        let id = self.console_id;
        let window = self.window.clone();
        let title = format!("{name} \u{2014} Console");
        let opened = Console::open(&pipe, &title, false, true, move |event| {
            let _ = window.tell(Message::Consoled(id, event));
        });
        match opened {
            Ok(window) => {
                self.console =
                    Some(OpenConsole { machine: name, state: ConsoleState::Connecting, id, window });
            }
            Err(error) => self.tell(format!("The console's window couldn't be opened: {error}"), true),
        }
    }

    pub(super) fn consoled(&mut self, id: u64, event: console::Event) {
        let Some(open) = self.console.as_mut().filter(|open| open.id == id) else { return };
        match event {
            console::Event::Waiting => open.state = ConsoleState::Waiting,
            console::Event::Connecting => open.state = ConsoleState::Connecting,
            console::Event::Connected => open.state = ConsoleState::Connected,
            console::Event::Disconnected { reason, extended, words } => {
                let words = words.unwrap_or_else(|| format!("the control gave reason {reason}, {extended}."));
                open.state = ConsoleState::Ended(format!("Its session ended: {words}"));
            }
            console::Event::Problem(words) => open.state = ConsoleState::Ended(words),
            console::Event::Note(_) => {}
            console::Event::Closed => self.console = None,
        }
    }

    pub(super) fn end_stopped_console(&mut self) {
        let Some(open) = &self.console else { return };
        let Ok(status) = &self.seen else { return };
        let on = status.machines.iter().any(|machine| {
            machine.name == open.machine && !matches!(machine.state, State::Off | State::Failed)
        });
        if !on {
            open.window.disconnect();
            open.window.close();
            self.console = None;
        }
    }

    pub(super) fn watch_ended(&mut self, why: Ended) {
        self.watch = None;
        let text = match why {
            Ended::Refused(reason) => reason,
            Ended::Unreached(words) => {
                self.rewatch = true;
                format!("The log stopped: {words}")
            }
            Ended::Closed => {
                self.rewatch = true;
                "The service stopped sending this machine's log.".to_owned()
            }
        };
        self.log.push(Line { kind: Kind::Problem, text });
    }

    pub(super) fn choose(&mut self, choice: Choice) {
        if self.busy() {
            return;
        }
        let taken = self.machine_names();
        let was_drive = self.form.starts_from_drive();
        self.form.choose(choice, &taken);
        if choice == Choice::Drive && (!was_drive || self.form.drives.is_none()) {
            self.form.drives = None;
            bridge::drives(self.window.clone());
        }
    }

    pub fn machine_names(&self) -> Vec<String> {
        self.status()
            .map(|status| status.machines.iter().map(|machine| machine.name.clone()).collect())
            .unwrap_or_default()
    }

    pub(super) fn create(&mut self) {
        if self.busy() || !self.live {
            return;
        }
        let Some(machine) = self.form.machine() else { return };
        if !self.form.missing(&self.machine_names()).is_empty() {
            return;
        }
        self.making = Some(Making { name: machine.name.clone(), lines: new_log(), ended: None, told: false });
        bridge::create(machine, self.window.clone());
    }

    pub(super) fn remote_desktop(&mut self) {
        self.ask(Job::RemoteDesktop);
        if self.account.is_none() {
            self.ask(Job::Account);
        }
    }

    pub(super) fn updates_step(&mut self, input: update::Input) {
        let now = now_ms() / 1000;
        for effect in self.updates.step(input, now) {
            let (updater, window) = (self.updater.clone(), self.window.clone());
            match effect {
                update::Effect::Fetch { attempt } => bridge::look_for_update(updater, attempt, window),
                update::Effect::Download { attempt, latest } => {
                    let stop = Arc::new(AtomicBool::new(false));
                    self.download_stop = Some(stop.clone());
                    bridge::download_update(updater, attempt, latest, stop, window);
                }
                update::Effect::StopDownload => {
                    if let Some(stop) = self.download_stop.take() {
                        stop.store(true, Ordering::SeqCst);
                    }
                }
                update::Effect::Hash { attempt } => bridge::hash_update(updater, attempt, window),
                update::Effect::Discard => bridge::discard_update(updater),
                update::Effect::Launch { attempt, .. } => bridge::launch_update(updater, attempt, window),
                update::Effect::Close => self.closing = true,
            }
        }
    }

    pub fn machines(&self) -> &[Machine] {
        self.status().map(|status| status.machines.as_slice()).unwrap_or_default()
    }

    pub fn install_blocked(&self) -> Option<String> {
        update::install_blocked(self.machines(), self.busy())
    }

    pub(super) fn install(&mut self, asked: bool) {
        if !self.updates.ready() {
            return;
        }
        if let Some(why) = self.install_blocked() {
            self.tell(why, true);
            return;
        }
        let stops = self.status().is_none() || !update::stopped_by_install(self.machines()).is_empty();
        if !asked && stops {
            self.install_ask = true;
            return;
        }
        self.updates_step(update::Input::Install);
    }

    pub fn looks_by_itself(&self) -> bool {
        self.preferences.look_by_itself && !looking_turned_off()
    }

    pub(super) fn prefer(&mut self, change: impl FnOnce(&mut Preferences)) {
        let mut preferences = self.preferences.clone();
        change(&mut preferences);
        if preferences == self.preferences {
            return;
        }
        self.preferences = preferences;
        self.theme = self.preferences.theme;
        self.accent = self.preferences.accent;
        self.backdrop = self.preferences.backdrop;
        self.custom_theme = self.preferences.custom_theme.clone();
        self.updates.download_by_itself = self.preferences.when_out == WhenOut::Download;
        if !self.live {
            return;
        }
        let kept = match crate::preferences::folder() {
            Some(folder) => self.preferences.write(&folder).map_err(|error| error.to_string()),
            None => Err("Windows doesn't say where this user's app data is".to_owned()),
        };
        if let Err(why) = kept {
            self.tell(
                format!("The app's settings couldn't be kept: {why}. They last until it closes."),
                true,
            );
        }
    }

    /// Changes the custom theme's colors. The window is shown them as they're typed, and draws the
    /// last good one of any that isn't a color yet. That's also the one that's kept, so the next
    /// start never reads half a color.
    pub(super) fn set_colors(&mut self, change: impl FnOnce(&mut CustomThemeColors)) {
        let mut typed = self.custom_theme.clone();
        change(&mut typed);
        self.prefer(|preferences| preferences.keep_colors(&typed));
        self.custom_theme = typed;
    }

    pub(super) fn set_sign_in(&mut self, on: bool) {
        if on == self.opens_at_sign_in {
            return;
        }
        if !self.live {
            self.opens_at_sign_in = on;
            return;
        }
        match crate::system::set_opens_at_sign_in(on) {
            Ok(()) => self.opens_at_sign_in = crate::system::opens_at_sign_in(),
            Err(words) => self.tell(words, true),
        }
    }

    pub(super) fn open_page(&mut self, link: &str) {
        if self.live
            && let Err(words) = crate::system::open_link(link)
        {
            self.tell(words, true);
        }
    }

    pub(super) fn browse(&mut self) {
        let window = self.window.clone();
        let opened = crate::system::pick_image(self.hwnd(), move |path| {
            let _ = window.tell(Message::Picked(path));
        });
        if !opened {
            self.tell("The file dialog didn't open. Type the image's path instead.", true);
        }
    }

    pub(super) fn schedule_daily_look(&self) {
        let stop = Arc::clone(&self.look_stop);
        let window = self.window.clone();
        let _ = std::thread::Builder::new().name("look-daily".into()).spawn(move || {
            let step = Duration::from_secs(5);
            let mut waited = Duration::ZERO;
            while waited < LOOK_EVERY {
                if stop.load(Ordering::Relaxed) {
                    return;
                }
                let slice = (LOOK_EVERY - waited).min(step);
                std::thread::sleep(slice);
                waited += slice;
            }
            if !stop.load(Ordering::Relaxed) {
                let _ = window.tell(Message::LookDaily);
            }
        });
    }
}
