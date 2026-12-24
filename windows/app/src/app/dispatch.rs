//! Central message dispatcher for [`Main`].

use std::path::PathBuf;
use std::sync::atomic::Ordering;

use guesthouse_control::report::ProblemKind;
use guesthouse_ui::UiAction;

use super::*;
use crate::bridge::Job;
use crate::preferences::WhenOut;
use crate::remote_view::Ask;
use crate::update;

impl Main {
    /// Applies one message to `self`, mutating application state and triggering background work.
    pub fn update(&mut self, message: Message) {
        match message {
            Message::Ui(action) => self.handle_ui_action(action),
            Message::Closed => {
                self.look_stop.store(true, Ordering::Relaxed);
                self.watch = None;
                self.looking = None;
                self.console = None;
            }
            Message::Hwnd(hwnd) => self.hwnd.store(hwnd, Ordering::Relaxed),
            Message::Status(seen) => self.take_status(seen),
            Message::PreviewTick => self.refresh_selected_preview(true),
            Message::Answered(job, answer) => self.answered(job, answer),
            Message::Watched(id, events) if id == self.watch_id && self.watch.is_some() => {
                self.watched(events)
            }
            Message::WatchEnded(id, why) if id == self.watch_id && self.watch.is_some() => {
                self.watch_ended(why)
            }
            Message::Watched(..) | Message::WatchEnded(..) => {}
            Message::Creating(event) => {
                if let Some(making) = &mut self.making {
                    making.lines.push(Line::of(event));
                }
            }
            Message::Created(ended) => {
                if let Some(reason) = ended {
                    if let Some(making) = &mut self.making {
                        making.ended = Some(Some(reason));
                    }
                } else if let Some(making) = self.making.take() {
                    self.form = Form::default();
                    let name = making.name;
                    self.went_well(&About::Making(name.clone()));
                    let exists =
                        self.status().is_some_and(|status| status.machines.iter().any(|m| m.name == name));
                    if exists {
                        self.pending_open = None;
                        self.enter(name, Section::Overview);
                    } else {
                        self.pending_open = Some(name);
                        self.page = self.resting_page();
                        self.retry_service();
                    }
                }
            }
            Message::Navigate(Some(tag)) if tag == NEW_TAG => self.go(Page::New),
            Message::Navigate(Some(tag)) if tag == REPORT_TAG => self.open_report(),
            Message::Navigate(Some(name)) => self.enter(name, self.section),
            Message::Navigate(None) => {}
            Message::Open(name) => self.enter(name, Section::Overview),
            Message::Back => self.back(),
            Message::Section(label) => {
                if let Some(section) = label.as_deref().and_then(Section::of_label)
                    && self.machine().is_some()
                {
                    self.section = section;
                    self.leave_for(false);
                    if section == Section::Overview {
                        self.refresh_selected_preview(true);
                    }
                }
            }
            Message::Layout(layout) => self.layout = layout,
            Message::Focus => {}
            Message::NewMachine => self.handle_ui_action(UiAction::OpenNewMachine),
            Message::NewMachineAs(choice) => {
                self.go(Page::New);
                if !self.busy() {
                    self.choose(choice);
                }
            }
            Message::OpenReport => self.open_report(),
            Message::ReportMachine(index) => {
                let names: Vec<String> = self
                    .status()
                    .map(|status| reportable(&status.machines).map(|machine| machine.name.clone()).collect())
                    .unwrap_or_default();
                self.report.machine =
                    index.and_then(|index| index.checked_sub(1)).and_then(|n| names.get(n).cloned());
            }
            Message::ReportKind(Some(index)) => {
                if let Some(kind) = ProblemKind::ALL.get(index) {
                    self.report.kind = *kind;
                }
            }
            Message::ReportKind(None) => {}
            Message::ReportWhat(text) => self.report.what = text,
            Message::ReportContact(text) => self.report.contact = text,
            Message::ReportPrepare => self.prepare_report(),
            Message::ReportPrepared(result) => {
                if matches!(self.report.stage, ReportStage::Preparing) {
                    self.report.stage = match result {
                        Ok(prepared) => ReportStage::Ready(Ready {
                            prepared,
                            sending: false,
                            id: None,
                            problem: None,
                            saved: None,
                        }),
                        Err(problem) => ReportStage::Writing { problem: Some(problem) },
                    };
                }
            }
            Message::ReportSend => self.send_report(),
            Message::ReportSent(result) => {
                if let Some(ready) = self.ready() {
                    ready.sending = false;
                    match result {
                        Ok(id) => ready.id = Some(id),
                        Err(problem) => ready.problem = Some(problem),
                    }
                }
            }
            Message::ReportSave => self.save_report(),
            Message::ReportSaved(result) => {
                if let Some(ready) = self.ready() {
                    match result {
                        Ok(path) => {
                            ready.saved = Some(path.display().to_string());
                            ready.problem = None;
                        }
                        Err(problem) => ready.problem = Some(problem),
                    }
                }
            }
            Message::ReportIssue => self.open_issue(),
            Message::ReportStartOver => self.start_over(),
            Message::Start => {
                if let Some(name) = self.selected.clone() {
                    self.start_machine(name);
                }
            }
            Message::Stop => {
                if let Some(name) = self.selected.clone() {
                    self.stop_machine(&name);
                }
            }
            Message::Pause | Message::Continue => {
                if let Some(name) = self.selected.clone() {
                    self.pause_machine(&name, matches!(message, Message::Pause));
                }
            }
            Message::ForceStopAnswered(confirmed) => self.force_stop_answered(confirmed),
            Message::More(key) => match key.as_deref() {
                Some(DELETE_KEY) => self.deleting = self.selected.clone(),
                Some(REPORT_TAG) => self.open_report(),
                _ => {}
            },
            Message::DeleteAnswered(confirmed) => {
                if let Some(name) = self.deleting.take()
                    && confirmed
                {
                    let _ = self.jobs.send(Job::Delete(name));
                }
            }
            Message::SignIn => self.ask(Job::Account),
            Message::Screen => {
                if let Some(name) = self.selected.clone() {
                    self.open_screen(name);
                }
            }
            Message::Console => self.open_console(),
            Message::Reconnect => {
                if let Some(open) = &mut self.console {
                    open.state = ConsoleState::Connecting;
                    open.window.reconnect();
                }
            }
            Message::CloseConsole => self.console = None,
            Message::Consoled(id, event) => self.consoled(id, event),
            Message::RemoteDesktop => self.remote_desktop(),
            Message::Copy(text) => {
                if crate::system::copy(self.hwnd(), &text) {
                    self.went_well(&About::Copy);
                    self.tell("Copied.", false);
                } else {
                    self.tell_failed(About::Copy, "The clipboard couldn't be reached. Try again.");
                }
            }
            Message::WatchAgain => self.select(self.selected.clone()),
            Message::Name(name) => self.form.type_name(name),
            Message::Image(image) => self.form.image = image,
            Message::Choose(choice) => self.choose(choice),
            Message::Drives(drives) => {
                self.form.drives = Some(drives);
                self.check_drives();
            }
            Message::Drive(message) => self.drive_message(message),
            Message::DrivePartition(drive, partition, on) => {
                self.form.choose_partition(drive, partition, on.unwrap_or(false));
            }
            Message::Browse => self.browse(),
            Message::Picked(path) => {
                if let Some(path) = path {
                    self.form.image = path.display().to_string();
                }
            }
            Message::Memory(value) => self.form.type_size(|form| &mut form.memory_mb, value),
            Message::Processors(value) => self.form.type_size(|form| &mut form.processors, value),
            Message::Size(value) => self.form.type_size(|form| &mut form.size_gb, value),
            Message::Card(Some(index)) => {
                if let Some(card) = self.card_choices().get(index) {
                    self.form.card = Some(card.clone());
                }
            }
            Message::Card(None) => {}
            Message::Edition(Some(index)) if index < EDITIONS.len() => self.form.edition = index,
            Message::Edition(_) => {}
            Message::Desktop(Some(index)) => self.form.choose_desktop(index),
            Message::Desktop(None) => {}
            Message::User(user) => self.form.user = user,
            Message::Tpm(on) => self.form.tpm = on,
            Message::Network(on) => self.form.network = on,
            Message::ShareFolder(folder) => self.form.share_folder = folder,
            Message::ShareReadOnly(checked) => self.form.share_read_only = checked.unwrap_or(false),
            Message::BrowseFolder(target) => self.browse_folder(target),
            Message::PickedFolder(_, None) => {}
            Message::PickedFolder(FolderFor::Form, Some(path)) => {
                self.form.share_folder = path.display().to_string();
            }
            Message::PickedFolder(FolderFor::Machine(index), Some(path)) => self.edit(|draft| {
                if let Some(row) = draft.shares.get_mut(index) {
                    row.folder = path.display().to_string();
                }
            }),
            Message::PickedFolder(FolderFor::Location, Some(path)) => {
                self.form.location = path.display().to_string();
            }
            Message::PickedFolder(FolderFor::Move, Some(path)) => self.ask(|name| Job::Move(name, path)),
            Message::Location(folder) => self.form.location = folder,
            Message::MoveDefault => self.ask(|name| Job::Move(name, PathBuf::new())),
            Message::Create => self.create(),
            Message::SetMemory(value) => self.edit(|draft| draft.memory_mb = value),
            Message::SetProcessors(value) => self.edit(|draft| draft.processors = value),
            Message::SetCard(Some(index)) => {
                if let Some(card) = self.settings_cards().get(index).cloned() {
                    self.edit(|draft| draft.choose_card(card));
                }
            }
            Message::SetCard(None) => {}
            Message::SetDlss(on) => self.edit(|draft| draft.nvapi_wrapper = on),
            Message::SaveSettings => self.save_settings(),
            Message::BridgeAnswered(confirmed) => {
                if std::mem::take(&mut self.bridge_ask) && confirmed {
                    self.keep_settings();
                }
            }
            Message::SetNetworkMode(Some(index)) => {
                if let Some(mode) = self.network_choices().get(index).cloned() {
                    self.edit(|draft| draft.network_mode = mode);
                }
            }
            Message::SetNetworkMode(None) => {}
            Message::AddForward => self.edit(|draft| {
                if draft.forwards.len() < guesthouse_control::MOST_FORWARDS {
                    draft.forwards.push(ForwardRow::NEW);
                }
            }),
            Message::RemoveForward(index) => self.edit(|draft| {
                if index < draft.forwards.len() {
                    draft.forwards.remove(index);
                }
            }),
            Message::SetForwardHost(index, value) => self.edit(|draft| {
                if let Some(row) = draft.forwards.get_mut(index) {
                    row.host = value;
                }
            }),
            Message::SetForwardGuest(index, value) => self.edit(|draft| {
                if let Some(row) = draft.forwards.get_mut(index) {
                    row.guest = value;
                }
            }),
            Message::UndoSettings => {
                self.bridge_ask = false;
                self.draft = None;
                self.follow_draft();
            }
            Message::SetTpm(on) => self.edit(|draft| draft.tpm = on),
            Message::SetNested(on) => self.edit(|draft| draft.nested_virtualization = on),
            Message::SetNetwork(on) => self.edit(|draft| draft.network = on),
            Message::AddShare => self.edit(|draft| {
                if draft.shares.len() < guesthouse_control::MOST_SHARES {
                    draft.shares.push(ShareRow::default());
                }
            }),
            Message::RemoveShare(index) => self.edit(|draft| {
                if index < draft.shares.len() {
                    draft.shares.remove(index);
                }
            }),
            Message::SetShareFolder(index, folder) => self.edit(|draft| {
                if let Some(row) = draft.shares.get_mut(index) {
                    row.folder = folder;
                }
            }),
            Message::SetShareReadOnly(index, checked) => self.edit(|draft| {
                if let Some(row) = draft.shares.get_mut(index) {
                    row.read_only = checked.unwrap_or(false);
                }
            }),
            Message::SetSize(value) => self.edit(|draft| draft.size_gb = value),
            Message::Grow => self.grow(),
            Message::SnapshotLabel(label) => self.snapshot_label = label,
            Message::TakeSnapshot => {
                let label = self.snapshot_label.trim().to_owned();
                if !label.is_empty() {
                    self.ask(|name| Job::Snapshot(name, label));
                }
            }
            Message::RevertSnapshot(id) | Message::DeleteSnapshot(id) => {
                let revert = matches!(message, Message::RevertSnapshot(_));
                if let Some(machine) = self.machine()
                    && let Some(snapshot) = machine.snapshots.iter().find(|snapshot| snapshot.id == id)
                {
                    self.snapshot_ask = Some(SnapshotAsk {
                        machine: machine.name.clone(),
                        id,
                        label: snapshot.label.clone(),
                        revert,
                    });
                }
            }
            Message::SnapshotAnswered(confirmed) => {
                if let Some(ask) = self.snapshot_ask.take()
                    && confirmed
                    && self.live
                {
                    let job = if ask.revert {
                        Job::Revert(ask.machine, ask.id)
                    } else {
                        Job::DeleteSnapshot(ask.machine, ask.id)
                    };
                    let _ = self.jobs.send(job);
                }
            }
            Message::NewsDone(id) if id == self.news_id => self.put_news_away(),
            Message::NewsDone(_) => {}
            Message::OpenSettings => {
                if self.live {
                    self.opens_at_sign_in = crate::system::opens_at_sign_in();
                }
                // A color left half typed the last time is the kept one again.
                self.custom_theme = self.preferences.custom_theme.clone();
                self.go(Page::AppSettings);
            }
            Message::SetLookByItself(on) => self.prefer(|preferences| preferences.look_by_itself = on),
            Message::SetSignIn(on) => self.set_sign_in(on),
            Message::Look => self.updates_step(update::Input::Look),
            Message::LookDaily => {
                self.schedule_daily_look();
                if self.looks_by_itself() {
                    self.updates_step(update::Input::Look);
                }
            }
            Message::Looked(attempt, fetched) => {
                self.updates_step(update::Input::Looked { attempt, fetched })
            }
            Message::SetWhenOut(Some(index)) => {
                if let Some(when_out) = WhenOut::ALL.get(index).copied() {
                    self.prefer(|preferences| preferences.when_out = when_out);
                }
            }
            Message::SetWhenOut(None) => {}
            Message::GetUpdate => self.updates_step(update::Input::Download),
            Message::CancelUpdate => self.updates_step(update::Input::Cancel),
            Message::UpdateProgress(attempt, got, total) => {
                self.updates_step(update::Input::Progress { attempt, got, total })
            }
            Message::Downloaded(attempt, result) => {
                self.updates_step(update::Input::Downloaded { attempt, result })
            }
            Message::Hashed(attempt, result) => self.updates_step(update::Input::Hashed { attempt, result }),
            Message::Install => self.install(false),
            Message::InstallAnswered(confirmed) => {
                if std::mem::take(&mut self.install_ask) && confirmed {
                    self.install(true);
                }
            }
            Message::Launched(attempt, result) => {
                self.updates_step(update::Input::Launched { attempt, result })
            }
            Message::InstallerEnded(attempt, code) => {
                self.updates_step(update::Input::InstallerEnded { attempt, code })
            }
            Message::LaterUpdate => self.updates_step(update::Input::PutAside),
            Message::ReleaseNotes(version) => {
                let link = match self.updates.newer() {
                    Some(latest) if latest.version == version && !latest.notes.is_empty() => {
                        latest.notes.clone()
                    }
                    _ => notes_of(&version),
                };
                self.open_page(&link);
            }
            Message::Licenses => {
                if self.live
                    && let Err(words) = crate::system::open_licenses()
                {
                    self.tell(words, true);
                }
            }
            Message::TurnOnFeature(feature) => self.feature_ask = Some(feature),
            Message::FeatureAnswered(confirmed) => {
                if let Some(feature) = self.feature_ask.take().filter(|_| confirmed) {
                    self.turn_on(feature);
                }
            }
            Message::FeatureNote => {}
            Message::FeatureDone(feature, reason) => {
                self.feature_asking = None;
                let (words, bad) = crate::hyper_v::ended_words(feature, reason.as_deref());
                if bad {
                    self.tell_failed(About::Feature(feature), words);
                } else {
                    self.went_well(&About::Feature(feature));
                    self.tell(words, false);
                }
            }
            Message::MakeMine => self.make_mine(),
            Message::MadeMine(name, ended) => {
                self.assigning = None;
                match ended {
                    Ok(()) => {
                        if let Ok(status) = &mut self.seen
                            && let Some(machine) = status.machines.iter_mut().find(|m| m.name == name)
                        {
                            machine.needs_owner = false;
                        }
                        self.went_well(&About::Owner(name.clone()));
                        self.tell(format!("{name} is yours now."), false)
                    }
                    Err(words) => self.tell_failed(About::Owner(name), words),
                }
            }
            Message::RestartWindows => self.restart_ask = true,
            Message::RestartAnswered(confirmed) => {
                if std::mem::take(&mut self.restart_ask) && confirmed {
                    self.restart_windows();
                }
            }
            Message::OpenPalette => {
                if self.palette.is_none() && !self.asking() {
                    self.palette = Some(Palette::default());
                }
            }
            Message::PaletteQuery(query) => {
                if let Some(palette) = &mut self.palette {
                    palette.query = query;
                    palette.at = 0;
                }
            }
            Message::PaletteKey(key) => self.palette_key(key),
            Message::PaletteRun(key) => self.run_palette(&key),
            Message::PaletteClosed => self.palette = None,
            Message::SetAllowMcp(on) => {
                if self.machine().is_some_and(|m| m.allow_mcp != on) {
                    self.ask(|name| Job::SetAllowMcp(name, on));
                }
            }
            Message::RemoteView(ask) => self.ask_remote_view(ask),
            Message::RemoteViewAnswered(id, ask, answer) if id == self.looking_id => {
                self.remote_view_answered(ask, answer)
            }
            Message::RemoteViewSeen(id, seen, address) if id == self.looking_id => {
                self.remote_view_seen(seen, address)
            }
            Message::RemoteViewAnswered(..) | Message::RemoteViewSeen(..) => {}
            Message::RemoveDevice(fingerprint) => self.ask_remove(fingerprint),
            Message::RemoveAnswered(confirmed) => {
                let removing = self.viewing.as_mut().and_then(|viewing| viewing.removing.take());
                if let Some((fingerprint, _)) = removing
                    && confirmed
                {
                    self.ask_remote_view(Ask::Revoke(fingerprint));
                }
            }
        }
        self.follow_force_ask();
        self.tell_failed_making();
        self.follow_remote_view();
    }
}
