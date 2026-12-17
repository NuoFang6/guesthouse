//! One machine as the sidebar and its Overview show it: its state, the words the GTK app's card says
//! (`window/machine_card.rs`, `lines`), what can be done to it now, and the picture its screen left.

use crate::app::{App, Entry};
use guesthouse_app_core::machine::{Kind, Machine};
use guesthouse_app_core::start_checks::SECOND_INSTANCE_REFUSAL;
use guesthouse_app_core::tasks::{State, Status, no_slot_text};
use guesthouse_ui::areas::dialogs::PowerAsk;
use guesthouse_ui::{CredentialsVm, GuestKind, MachineIcon, MachineStatus, MachineVm, PowerEntryVm};
use std::time::SystemTime;

pub fn machine_vm(app: &App, entry: &Entry) -> MachineVm {
    let (machine, status) = (&entry.machine, &entry.status);
    let off = status.state == State::Off;
    let blocked = off && app.vm_running;
    let second = off && app.context.second_instance() && machine.has_gpu();
    let mut lines = lines(machine, status, !entry.logs.is_empty());
    if blocked {
        lines.push(no_slot_text(&app.context));
    }
    if second {
        lines.push(SECOND_INSTANCE_REFUSAL.to_owned());
    }
    lines.extend(entry.logs.iter().cloned());
    // A paused machine keeps its screen, which shows the picture it stopped at.
    let has_screen =
        matches!(status.state, State::Starting | State::Installing | State::Running | State::Paused);
    let windows = machine.kind == Kind::Windows;
    let running_idle = status.state == State::Running && !status.busy;
    let paused = status.state == State::Paused;
    // Shut Down and Restart of a paused machine continue it first, so the guest hears them.
    let can_shut_down = (running_idle || paused) && !status.busy;
    let power_menu = if off {
        Vec::new()
    } else {
        let entry = |label: &str, ask, enabled| PowerEntryVm { label: label.into(), ask, enabled };
        let mut menu = Vec::new();
        if paused {
            menu.push(entry("Continue", PowerAsk::Continue, !status.busy));
        } else if status.state == State::Running {
            menu.push(entry("Pause", PowerAsk::Pause, running_idle));
        }
        menu.extend([
            entry("Shut Down", PowerAsk::ShutDown, can_shut_down),
            entry("Restart", PowerAsk::Restart, can_shut_down),
            entry(
                "Force Restart",
                PowerAsk::ForceRestart,
                matches!(status.state, State::Running | State::Starting),
            ),
            entry("Force Off", PowerAsk::ForceOff, true),
        ]);
        menu
    };
    let screen_detail =
        if status.screen.is_empty() { machine_screen(machine) } else { status.screen.clone() };
    let graphics_detail = if status.guest_gpu.is_empty() {
        screen_detail
    } else {
        format!("{} · {screen_detail}", status.guest_gpu)
    };
    MachineVm {
        id: machine.id.clone(),
        name: machine.name.clone(),
        // The hero puts the graphics beside it, so Windows' own name doesn't say GPU-PV again.
        system_label: if windows { "Windows" } else { machine.kind_name() }.to_owned(),
        short_tag: short_tag(machine),
        icon: icon(machine),
        is_windows: windows,
        status: machine_status(machine, status),
        can_start: off && !status.busy && !blocked && !second,
        can_stop: !off,
        // The ··· menu's Delete asks in the Machine card, which removes only a machine that is off.
        can_delete: off && !status.busy,
        // A busy machine, or one starting or stopping, can only have its power cut, which asks first.
        stop_label: if can_shut_down { "Shut Down" } else { "Force Off" }.to_owned(),
        can_screen: has_screen,
        // GTK's app opened no Remote Desktop client: the row is left out (Remote Access, on the
        // Sharing tab, turns the guest's Remote Desktop on for a client of the user's own).
        can_rdp: false,
        rdp_note: String::new(),
        no_account: machine.kind == Kind::Plain,
        credentials: (app.sign_in_shown.as_deref() == Some(&machine.id))
            .then(|| app.sign_in(&machine.id))
            .flatten()
            .map(|(user, password)| CredentialsVm { user, password }),
        graphics_summary: graphics(machine),
        graphics_detail,
        compute_summary: format!("{} cores, {} GiB", machine.cores, machine.ram_gib),
        compute_detail: machine.kind_name().to_owned(),
        network_summary: network(machine).to_owned(),
        network_detail: network_detail(machine),
        access_summary: if entry.open.is_empty() {
            "Screen".to_owned()
        } else {
            format!("{} app windows open", entry.open.iter().map(|program| program.windows).sum::<u32>())
        },
        access_detail: shared(machine),
        install_step: (status.state == State::Installing && !status.step.is_empty())
            .then(|| status.step.clone()),
        preview_image: entry.picture.as_ref().map(|(_, image)| image.clone()),
        preview_age: entry.picture.as_ref().and_then(|(written, _)| age(*written)),
        activity_lines: lines,
        log_problem_count: usize::from(!status.error.is_empty()),
        use_rows: super::taking::rows(app, entry),
        needs_restart_banner: entry.waiting.clone().filter(|_| status.state == State::Running),
        power_menu,
        ..MachineVm::default()
    }
}

/// Status notices for a machine: error/card notes always stay visible above real QEMU/daemon logs,
/// while GPU identity now lives in the Graphics box (#997). When no runtime logs exist yet, the
/// summary line stands in.
pub fn lines(machine: &Machine, status: &Status, has_runtime_logs: bool) -> Vec<String> {
    let mut lines = Vec::new();
    if machine.installing && status.state == State::Off {
        lines.push("The install did not finish. Start runs it again from the beginning.".to_owned());
    } else if !has_runtime_logs {
        let state = status.state.name();
        lines.push(if !status.step.is_empty() {
            format!("{state}: {}", status.step)
        } else if status.screen.is_empty() {
            format!("{state}. {}", machine.summary())
        } else {
            format!("{state}. {}", machine.summary_showing(&status.screen))
        });
    }
    let notes = [
        &status.card_note,
        &status.error,
        &status.display_problem,
        &status.identity_note,
        &status.token_note,
        &status.jail_note,
    ];
    lines.extend(notes.into_iter().filter(|note| !note.is_empty()).cloned());
    if let Some(point) = &status.restore_point {
        let before = if point.automatic {
            "A snapshot was taken before the last start"
        } else {
            "The last start began from the snapshot it had gone back to"
        };
        lines.push(format!("{before}: {}. Settings, Storage, Snapshots goes back to it.", point.name));
    }
    lines
}

fn machine_status(machine: &Machine, status: &Status) -> MachineStatus {
    match status.state {
        State::Off if machine.installing => {
            MachineStatus::NeedsSetup { label: "Install unfinished".to_owned() }
        }
        State::Off | State::Failed => MachineStatus::Off,
        State::Starting => MachineStatus::Starting,
        State::Installing => MachineStatus::Installing { percent: None, label: "Installing".to_owned() },
        State::Running => MachineStatus::Running,
        State::Paused => MachineStatus::Paused,
        State::Stopping | State::StoppingStalled => MachineStatus::Stopping,
    }
}

/// What the machine is, for the icon it starts with: as the GTK app's card picked its icon.
pub fn guest_kind(machine: &Machine) -> GuestKind {
    match machine.kind {
        Kind::Windows => GuestKind::Windows,
        Kind::Linux => GuestKind::Linux,
        Kind::Plain if machine.android() => GuestKind::Android,
        Kind::Plain if machine.macos() => GuestKind::MacOs,
        Kind::Plain if machine.linux_gpu => GuestKind::Linux,
        Kind::Plain => GuestKind::Plain,
    }
}

/// The machine's icon: the one picked for it, or its kind's own.
pub fn icon(machine: &Machine) -> MachineIcon {
    MachineIcon::chosen(guest_kind(machine), machine.icon.as_deref(), machine.icon_color.as_deref())
}

fn short_tag(machine: &Machine) -> String {
    match machine.kind {
        Kind::Windows => "WIN",
        Kind::Linux => "LNX",
        Kind::Plain if machine.macos() => "MAC",
        Kind::Plain if machine.android() => "AND",
        Kind::Plain => "ISO",
    }
    .to_owned()
}

fn graphics(machine: &Machine) -> String {
    match machine.kind {
        Kind::Windows => "GPU-PV",
        Kind::Linux if machine.gpu_preview => "GPU preview",
        Kind::Plain if machine.linux_gpu || machine.macos() || machine.android() => "GPU preview",
        _ => "No GPU",
    }
    .to_owned()
}

fn machine_screen(machine: &Machine) -> String {
    format!("{}, {} Hz", machine.screen, machine.screen_refresh_hz())
}

fn network(machine: &Machine) -> &'static str {
    use guesthouse_app_core::network::Mode;
    match machine.network_mode {
        Mode::None => "Off",
        Mode::Bridged => "Bridged",
        Mode::Nat => "Shared",
    }
}

/// Under the network's name: where it goes if that is not plain, and the forwards a program on this PC
/// can use. With neither, which card the guest sees. All as saved: what a running machine really
/// has is the Network page's to say.
fn network_detail(machine: &Machine) -> String {
    use guesthouse_app_core::network::Mode;
    let nat = machine.network_mode == Mode::Nat && machine.kind != Kind::Linux;
    let mut parts = Vec::new();
    match machine.network_mode {
        _ if machine.kind == Kind::Linux => {}
        Mode::None => parts.push("No internet".to_owned()),
        Mode::Bridged => parts.push(format!("On {}", machine.bridge)),
        Mode::Nat if !machine.only_through.is_empty() => {
            parts.push(format!("Only through {}", machine.only_through));
        }
        Mode::Nat => {}
    }
    match machine.forwards.len() {
        _ if !nat => {}
        0 => {}
        1 => parts.push("1 port forward".to_owned()),
        many => parts.push(format!("{many} port forwards")),
    }
    if parts.is_empty() {
        let virtio = machine.virtio_net || machine.kind == Kind::Linux || machine.macos();
        parts.push(if virtio { "virtio network card" } else { "Intel network card" }.to_owned());
    }
    parts.join(", ")
}

/// Under Access: what this PC shares with the guest, as the Sharing and Storage pages have it set.
fn shared(machine: &Machine) -> String {
    let mut things = Vec::new();
    if !machine.android() && !machine.macos() && machine.clipboard {
        things.push("the clipboard".to_owned());
    }
    if machine.kind != Kind::Linux {
        if !machine.share.is_empty() {
            things.push("a folder".to_owned());
        }
        match machine.drives.len() {
            _ if machine.android() => {}
            0 => {}
            1 => things.push("1 drive".to_owned()),
            many => things.push(format!("{many} drives")),
        }
    }
    match things.as_slice() {
        [] => "Nothing shared".to_owned(),
        [one] => format!("Shares {one}"),
        [first @ .., last] => format!("Shares {} and {last}", first.join(", ")),
    }
}

/// "Updated 12 s ago", for the picture over the hero.
fn age(written: SystemTime) -> Option<String> {
    let seconds = SystemTime::now().duration_since(written).ok()?.as_secs();
    Some(match seconds {
        0..60 => format!("Updated {seconds} s ago"),
        60..3600 => format!("Updated {} min ago", seconds / 60),
        _ => "Updated over an hour ago".to_owned(),
    })
}
