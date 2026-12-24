//! Translates [`UiAction`] events from `shared/ui` into [`Main`] state updates and service jobs.

use std::sync::atomic::Ordering;

use guesthouse_control::{Card, NetworkMode, VmmBackend};
use guesthouse_ui::{TextFieldId, UiAction};

use super::*;
use crate::bridge::{self, Job};
use crate::palette::Key;
use crate::preferences::WhenOut;
use crate::remote_view::Ask;
use crate::update;

impl Main {
    /// Handles a user action emitted from the shared GPUI view.
    pub(super) fn handle_ui_action(&mut self, action: UiAction) {
        match action {
            UiAction::CloseWindow | UiAction::MinimizeWindow | UiAction::MaximizeOrRestoreWindow => {}
            UiAction::ToggleMachineBar => self.toggle_machine_bar(),
            UiAction::SelectMachine(name) => {
                self.more_menu_open = false;
                self.leave_for(false);
                self.enter(name, self.section);
            }
            UiAction::ShowAllMachines(all) => {
                self.more_menu_open = false;
                self.leave_for(all);
            }
            UiAction::SelectTab(guesthouse_ui::TabId::Plugins) => {}
            UiAction::SelectTab(tab) => {
                self.more_menu_open = false;
                self.section = section_for_tab(tab);
                if self.selected.is_none()
                    && let Some(first) =
                        self.status().and_then(|s| view_model::preferred_machine_name(&s.machines))
                {
                    self.select(Some(first));
                }
                self.leave_for(false);
            }
            UiAction::StartMachine(name) => self.start_machine(name),
            UiAction::StopMachine(name) | UiAction::CancelInstall(name) => self.stop_machine(&name),
            UiAction::OpenScreen(name) => self.open_screen(name),
            UiAction::ToggleMoreMenu => self.more_menu_open = !self.more_menu_open,
            UiAction::CloseMoreMenu => self.more_menu_open = false,
            UiAction::OpenNewMachine => {
                self.more_menu_open = false;
                // Why the last one failed goes, once it was said.
                if self.making.as_ref().is_some_and(|making| making.told) {
                    self.making = None;
                }
                self.go(Page::New);
                if self.form.choice.is_none() {
                    self.choose(CHOICES[0]);
                }
            }
            UiAction::OpenSettings => {
                self.more_menu_open = false;
                self.update(Message::OpenSettings);
            }
            UiAction::OpenReport => {
                self.more_menu_open = false;
                self.open_report();
            }
            UiAction::OpenPalette => {
                self.more_menu_open = false;
                self.update(Message::OpenPalette);
            }
            UiAction::CloseModal => self.close_the_open_one(),
            // The line that Windows has to restart isn't a message, and stays until it has.
            UiAction::DismissToast => self.put_news_away(),
            // The page's news is a newer Guesthouse, which Settings goes on saying is out.
            UiAction::DismissNews => self.updates_step(update::Input::PutAside),
            UiAction::CopyText(text) => self.update(Message::Copy(text)),
            UiAction::BrowseInstallerIso => self.browse(),
            UiAction::BrowseSharedFolder => self.browse_folder(FolderFor::Form),
            UiAction::SetTheme(theme) => self.prefer(|p| p.theme = theme),
            UiAction::SetAccent(accent) => self.prefer(|p| p.accent = accent),
            UiAction::SetBackdrop(backdrop) => self.prefer(|p| p.backdrop = backdrop),
            UiAction::ApplyCustomThemePreset(id) => {
                let next = if id == "light" {
                    guesthouse_ui::CustomThemeColors::light_preset()
                } else {
                    guesthouse_ui::CustomThemeColors::dark_preset()
                };
                self.set_colors(|colors| *colors = next);
            }
            UiAction::ToggleAppAutostart => self.set_sign_in(!self.opens_at_sign_in),
            UiAction::ToggleAutoUpdate => {
                let next = !self.preferences.look_by_itself;
                self.prefer(|p| p.look_by_itself = next);
            }
            UiAction::SetWhenOut(id) => {
                let wo = if id == "tell" { WhenOut::Tell } else { WhenOut::Download };
                self.prefer(|p| p.when_out = wo);
            }
            UiAction::LookForUpdate => self.updates_step(update::Input::Look),
            UiAction::DownloadUpdate => self.updates_step(update::Input::Download),
            UiAction::CancelUpdate => self.updates_step(update::Input::Cancel),
            UiAction::LaterUpdate => self.updates_step(update::Input::PutAside),
            // The news has one button, for the next step: the download, and then the install.
            UiAction::ApplyUpdate if self.updates.ready() => self.install(false),
            UiAction::ApplyUpdate => self.updates_step(update::Input::Download),
            UiAction::OpenReleaseNotes => {
                let ver = self
                    .updates
                    .newer()
                    .map(|l| l.version.clone())
                    .unwrap_or_else(|| guesthouse_control::WINDOWS_VERSION.to_owned());
                self.update(Message::ReleaseNotes(ver));
            }
            UiAction::OpenLicences => self.update(Message::Licenses),
            UiAction::RunAssignOwner => self.make_mine(),
            UiAction::RetryService => self.retry_service(),
            UiAction::OpenConsole => self.open_console(),
            UiAction::ReconnectConsole => self.update(Message::Reconnect),
            UiAction::CloseConsole => self.update(Message::CloseConsole),
            UiAction::OpenRemoteDesktop => self.remote_desktop(),
            UiAction::ShowSignIn => self.ask(Job::Account),
            UiAction::WatchAgainLog => self.select(self.selected.clone()),
            UiAction::AskDeleteMachine(name) => {
                self.more_menu_open = false;
                self.deleting = Some(name);
            }
            UiAction::ToggleRemoteView(_) => self.toggle_remote_view(),
            UiAction::RequestRemotePin(_) => self.ask_remote_view(Ask::OpenPairing),
            UiAction::StopRemotePairing => self.ask_remote_view(Ask::StopPairing),
            UiAction::AcceptRemotePairing => self.ask_remote_view(Ask::Accept),
            UiAction::DeclineRemotePairing => self.ask_remote_view(Ask::Decline),
            UiAction::ToggleRemotePermission { fingerprint, what, on } => {
                if let Some(&static_what) =
                    guesthouse_remote_view_core::share::PERMISSIONS.iter().find(|&&w| w == what)
                {
                    self.ask_remote_view(Ask::Allow { fingerprint, what: static_what, on });
                }
            }
            UiAction::RemoveRemoteDevice(fp) => self.ask_remove(fp),
            UiAction::ToggleMcp(_) => {
                if let Some(on) = self.machine().map(|m| !m.allow_mcp) {
                    self.ask(|name| Job::SetAllowMcp(name, on));
                }
            }
            UiAction::HardwareDeltaMemory(delta_gb) => self.delta_hw_memory(delta_gb),
            UiAction::HardwareDeltaCpu(delta) => self.delta_hw_cpu(delta),
            UiAction::HardwareSelectGpuMode(mode) => self.select_hw_gpu_mode(&mode),
            UiAction::HardwareToggleDlss => self.edit(|d| d.nvapi_wrapper = !d.nvapi_wrapper),
            UiAction::HardwareToggleTpm => self.edit(|d| d.tpm = !d.tpm),
            UiAction::HardwareToggleNested => {
                self.edit(|d| d.nested_virtualization = !d.nested_virtualization)
            }
            UiAction::HardwareToggleNative => self.edit(|d| {
                d.vmm_backend = match d.vmm_backend {
                    VmmBackend::HyperV => VmmBackend::Native,
                    VmmBackend::Native => VmmBackend::HyperV,
                }
            }),
            UiAction::UndoMachineSettings => self.update(Message::UndoSettings),
            UiAction::SaveHardware => self.save_settings(),
            UiAction::ToggleNetworkEnabled => self.edit(|d| d.network = !d.network),
            UiAction::SelectNetworkMode(mode_id) => self.select_network_mode(&mode_id),
            UiAction::CycleForwardProtocol => {
                self.pending_fwd_proto = if self.pending_fwd_proto == "tcp" { "udp" } else { "tcp" }.into();
            }
            UiAction::AddPortForward => self.add_port_forward(),
            UiAction::RemovePortForward(idx_str) => {
                if let Ok(idx) = idx_str.parse::<usize>() {
                    self.edit(|d| {
                        if idx < d.forwards.len() {
                            d.forwards.remove(idx);
                        }
                    });
                }
            }
            UiAction::SaveNetwork => self.save_settings(),
            UiAction::EnableHyperV => self.feature_ask = Some(Feature::HyperV),
            UiAction::EnableHypervisorPlatform => self.feature_ask = Some(Feature::HypervisorPlatform),
            UiAction::RestartWindows => self.restart_ask = true,
            UiAction::StorageDeltaDisk(delta_gb) => self.delta_storage_disk(delta_gb),
            UiAction::GrowDisk => self.grow(),
            UiAction::MoveDisks => self.browse_folder(FolderFor::Move),
            UiAction::MoveDisksDefault => self.update(Message::MoveDefault),
            UiAction::AddSharedFolder => {
                let mut target_idx = None;
                self.edit(|d| {
                    if d.shares.len() < guesthouse_control::MOST_SHARES {
                        target_idx = Some(d.shares.len());
                        d.shares.push(ShareRow::default());
                    }
                });
                if let Some(idx) = target_idx {
                    self.browse_folder(FolderFor::Machine(idx));
                }
            }
            UiAction::BrowseShareRow(idx) => self.browse_folder(FolderFor::Machine(idx)),
            UiAction::ToggleShareReadOnly(idx) => {
                self.edit(|d| {
                    if let Some(row) = d.shares.get_mut(idx) {
                        row.read_only = !row.read_only;
                    }
                });
            }
            UiAction::RemoveSharedFolder(label_or_idx) => {
                self.edit(|d| {
                    if let Ok(idx) = label_or_idx.parse::<usize>()
                        && idx < d.shares.len()
                    {
                        d.shares.remove(idx);
                    } else {
                        d.shares.retain(|s| s.folder != label_or_idx);
                    }
                });
            }
            UiAction::SaveStorage => self.save_settings(),
            UiAction::AskDriveSetup { remove } => {
                if let Some(name) = self.selected.clone() {
                    self.drive_message(drive_setup::DriveMessage::Ask(name, remove));
                }
            }
            UiAction::ConfirmDrive => {
                if let Some(name) = self.selected.clone() {
                    self.drive_message(drive_setup::DriveMessage::AskConfirm(name));
                }
            }
            UiAction::RecheckDrive => {
                if let Some(src) = self.machine().and_then(|m| m.drive.clone()) {
                    self.drive_message(drive_setup::DriveMessage::CheckAgain(src));
                }
            }
            UiAction::TakeSnapshot => self.update(Message::TakeSnapshot),
            UiAction::RestoreSnapshot(name) => self.prompt_snapshot(&name, true),
            UiAction::DeleteSnapshot(name) => self.prompt_snapshot(&name, false),
            UiAction::SelectNewSystem(idx) => {
                if let Some(choice) = CHOICES.get(idx).copied() {
                    self.choose(choice);
                }
            }
            UiAction::SelectNewEdition(idx) => {
                if idx < EDITIONS.len() {
                    self.form.edition = idx;
                }
            }
            UiAction::SelectNewDesktop(idx) => self.form.choose_desktop(idx),
            UiAction::SelectNewCard(idx) => {
                if let Some(card) = self.card_choices().get(idx).cloned() {
                    self.form.card = card;
                }
            }
            UiAction::ToggleNewTpm => self.form.tpm = !self.form.tpm,
            // It can always be turned off, and on only where the PC can run it.
            UiAction::ToggleNewNative => {
                let can = self.status().is_some_and(|status| status.native_vmm.available);
                self.form.native = !self.form.native && can;
            }
            UiAction::ToggleNewNetwork => self.form.network = !self.form.network,
            UiAction::ToggleNewShareReadOnly => {
                self.form.share_read_only = !self.form.share_read_only;
            }
            UiAction::BrowseNewLocation => self.browse_folder(FolderFor::Location),
            UiAction::BrowseNewShareFolder => self.browse_folder(FolderFor::Form),
            UiAction::ToggleNewDrivePartition { drive, partition, selected } => {
                self.form.choose_partition(drive, partition, selected);
            }
            UiAction::DeltaNewMemory(delta_gb) => {
                let cur = self.form.memory_mb.unwrap_or(8192.0) / 1024.0;
                let next = (cur + f64::from(delta_gb)).clamp(2.0, 128.0);
                self.form.type_size(|f| &mut f.memory_mb, Some((next * 1024.0).round()));
            }
            UiAction::DeltaNewCpu(delta) => {
                let cur = self.form.processors.unwrap_or(4.0);
                let next = (cur + f64::from(delta)).clamp(1.0, 32.0);
                self.form.type_size(|f| &mut f.processors, Some(next));
            }
            UiAction::DeltaNewDisk(delta_gb) => {
                let cur = self.form.size_gb.unwrap_or(128.0);
                let next = (cur + f64::from(delta_gb)).clamp(24.0, 1024.0);
                self.form.type_size(|f| &mut f.size_gb, Some(next));
            }
            UiAction::SubmitNewMachine => {
                let missing = self.form.missing(&self.machine_names());
                if let Some(first) = missing.first() {
                    self.tell(*first, true);
                } else {
                    self.create();
                }
            }
            UiAction::PaletteMove(delta) => {
                self.palette_key(if delta < 0 { Key::Up } else { Key::Down });
            }
            UiAction::PaletteRunKey(key) => self.run_palette(&key),
            UiAction::PaletteRunSelected => self.palette_key(Key::Run),
            UiAction::SelectReportMachine(idx) => self.update(Message::ReportMachine(Some(idx))),
            UiAction::SelectReportKind(idx) => self.update(Message::ReportKind(Some(idx))),
            UiAction::PrepareReport => self.prepare_report(),
            UiAction::SendReport => self.send_report(),
            UiAction::SaveReportFile => self.save_report(),
            UiAction::OpenReportIssue => self.open_issue(),
            UiAction::ResetReport => self.start_over(),
            UiAction::ConfirmDialog => self.answer_active_dialog(true),
            UiAction::CancelDialog => self.answer_active_dialog(false),
            UiAction::TextChanged { field, value } => self.apply_text_change(field, value),
            // This app opens its own file dialogs (Browse...), so it never asks the window for one.
            UiAction::PathsChosen { .. } => {}
            UiAction::PathsFailed { .. } => {}
            UiAction::ActivationToken(_) => {}
            // The areas' actions: this app shows none of the areas.
            UiAction::Display(_)
            | UiAction::Storage(_)
            | UiAction::Network(_)
            | UiAction::Devices(_)
            | UiAction::NewMachine(_)
            | UiAction::Dialogs(_) => {}
        }
        self.follow_remote_view();
    }

    /// Closes what's on top, and only that: a question is answered with no, then the palette, then
    /// the sheet, then Settings, which is the page under them.
    fn close_the_open_one(&mut self) {
        self.more_menu_open = false;
        if self.asking() {
            self.answer_active_dialog(false);
        } else if self.palette.is_some() {
            self.palette = None;
        } else {
            self.back();
        }
    }

    fn answer_active_dialog(&mut self, confirmed: bool) {
        if self.deleting.is_some() {
            self.update(Message::DeleteAnswered(confirmed));
        } else if self.force_ask.is_some() {
            self.update(Message::ForceStopAnswered(confirmed));
        } else if self.drive_confirm.is_some() {
            self.drive_message(drive_setup::DriveMessage::ConfirmAnswered(confirmed));
        } else if self.drive_ask.is_some() {
            self.drive_message(drive_setup::DriveMessage::Answered(confirmed));
        } else if self.snapshot_ask.is_some() {
            self.update(Message::SnapshotAnswered(confirmed));
        } else if self.bridge_ask {
            self.update(Message::BridgeAnswered(confirmed));
        } else if self.feature_ask.is_some() {
            self.update(Message::FeatureAnswered(confirmed));
        } else if self.restart_ask {
            self.update(Message::RestartAnswered(confirmed));
        } else if self.install_ask {
            self.update(Message::InstallAnswered(confirmed));
        } else if self.viewing.as_ref().is_some_and(|v| v.removing.is_some()) {
            self.update(Message::RemoveAnswered(confirmed));
        }
    }

    pub(super) fn retry_service(&self) {
        if !self.live {
            return;
        }
        let window = self.window.clone();
        let _ = std::thread::Builder::new().name("retry-status".into()).spawn(move || {
            let _ = window.tell(Message::Status(bridge::status()));
        });
    }

    fn toggle_remote_view(&mut self) {
        if let (Some(viewing), Some(facts)) = (&self.viewing, self.remote_view_facts()) {
            let next_on = !viewing.on(&facts);
            self.ask_remote_view(Ask::Switch(next_on));
        }
    }

    fn delta_hw_memory(&mut self, delta_gb: i32) {
        self.edit(|d| {
            let cur_gb = (d.memory_mb.unwrap_or(8192.0) / 1024.0).round() as i32;
            let next_gb = (cur_gb + delta_gb).clamp(2, 128);
            d.memory_mb = Some(f64::from(next_gb * 1024));
        });
    }

    fn delta_hw_cpu(&mut self, delta: i32) {
        self.edit(|d| {
            let cur = d.processors.unwrap_or(4.0).round() as i32;
            let next = (cur + delta).clamp(1, 32);
            d.processors = Some(f64::from(next));
        });
    }

    fn delta_storage_disk(&mut self, delta_gb: i32) {
        let min_gb = self.machine().and_then(|m| m.size_gb).map(|g| g.max(16) as i32).unwrap_or(24);
        self.edit(|d| {
            let cur = d.size_gb.unwrap_or(f64::from(min_gb)).round() as i32;
            let next = (cur + delta_gb).clamp(min_gb, 2048);
            d.size_gb = Some(f64::from(next));
        });
    }

    fn select_hw_gpu_mode(&mut self, mode: &str) {
        let choices = self.settings_cards();
        let chosen = match mode {
            "None" => Card::None,
            "Auto" | "Default" => Card::Default,
            other => choices
                .into_iter()
                .find(|c| matches!(c, Card::Named(n) if n == other))
                .unwrap_or(Card::Default),
        };
        self.edit(|d| d.card = chosen);
    }

    fn select_network_mode(&mut self, id: &str) {
        let mode = if id == "shared" {
            NetworkMode::Shared
        } else if let Some(adapter) = id.strip_prefix("bridged:") {
            NetworkMode::Bridged { adapter: adapter.to_owned() }
        } else {
            return;
        };
        self.edit(|d| d.network_mode = mode);
    }

    fn add_port_forward(&mut self) {
        let Ok(host) = self.pending_fwd_host.trim().parse::<u16>() else { return };
        let Ok(guest) = self.pending_fwd_guest.trim().parse::<u16>() else { return };
        if host == 0 || guest == 0 {
            return;
        }
        self.edit(|d| {
            if d.forwards.len() < guesthouse_control::MOST_FORWARDS {
                d.forwards.push(ForwardRow { host: Some(f64::from(host)), guest: Some(f64::from(guest)) });
            }
        });
        self.pending_fwd_host.clear();
        self.pending_fwd_guest.clear();
    }

    fn prompt_snapshot(&mut self, name: &str, revert: bool) {
        let Some(machine) = self.machine() else { return };
        let all = &machine.snapshots;
        let Some(snap) = all.iter().find(|s| view_model::snapshot_name(all, s) == name) else { return };
        self.snapshot_ask =
            Some(SnapshotAsk { machine: machine.name.clone(), id: snap.id, label: name.to_owned(), revert });
    }

    fn apply_text_change(&mut self, field: TextFieldId, value: String) {
        match field {
            TextFieldId::PaletteSearch => {
                if let Some(p) = &mut self.palette {
                    p.query = value;
                    p.at = 0;
                }
            }
            TextFieldId::NewMachineName => self.form.type_name(value),
            TextFieldId::NewMachineInstaller => self.form.image = value,
            TextFieldId::NewMachineUser => self.form.user = value,
            TextFieldId::NewMachineLocation => self.form.location = value,
            TextFieldId::NewMachineShareFolder => self.form.share_folder = value,
            TextFieldId::SnapshotName => self.snapshot_label = value,
            TextFieldId::PortForwardHost => self.pending_fwd_host = value,
            TextFieldId::PortForwardGuest => self.pending_fwd_guest = value,
            TextFieldId::ReportNote => self.report.what = value,
            TextFieldId::ReportContact => self.report.contact = value,
            TextFieldId::CustomBgColor => self.set_colors(|colors| colors.bg = value),
            TextFieldId::CustomSurfaceColor => self.set_colors(|colors| colors.surface = value),
            TextFieldId::CustomTextColor => self.set_colors(|colors| colors.text = value),
            TextFieldId::CustomAccentColor => self.set_colors(|colors| colors.accent = value),
            // The areas' fields: this app shows none of the areas.
            TextFieldId::Display(_)
            | TextFieldId::Storage(_)
            | TextFieldId::Network(_)
            | TextFieldId::Devices(_)
            | TextFieldId::NewMachine(_)
            | TextFieldId::Dialogs(_) => {}
        }
    }

    pub(super) fn hwnd(&self) -> isize {
        self.hwnd.load(Ordering::Relaxed)
    }
}

pub(super) fn section_for_tab(tab: guesthouse_ui::TabId) -> Section {
    match tab {
        guesthouse_ui::TabId::Overview => Section::Overview,
        guesthouse_ui::TabId::Sharing => Section::RemoteView,
        guesthouse_ui::TabId::Hardware => Section::Hardware,
        guesthouse_ui::TabId::Network => Section::Network,
        guesthouse_ui::TabId::Storage => Section::Storage,
        // Tabs this app doesn't list: the window never sends them here.
        guesthouse_ui::TabId::Display
        | guesthouse_ui::TabId::Devices
        | guesthouse_ui::TabId::Apps
        | guesthouse_ui::TabId::Plugins
        | guesthouse_ui::TabId::Advanced => Section::Overview,
    }
}

pub(super) fn tab_for_section(section: Section) -> guesthouse_ui::TabId {
    match section {
        Section::Overview => guesthouse_ui::TabId::Overview,
        Section::RemoteView => guesthouse_ui::TabId::Sharing,
        Section::Hardware => guesthouse_ui::TabId::Hardware,
        Section::Network => guesthouse_ui::TabId::Network,
        Section::Storage => guesthouse_ui::TabId::Storage,
    }
}
