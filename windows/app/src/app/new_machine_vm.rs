//! Builds [`NewMachineVm`] snapshots from live [`Main`] and [`Form`] state.

use guesthouse_basics::words::size_as_maker_says;
use guesthouse_control::Card;
use guesthouse_ui::{DriveOptionVm, DrivePartitionVm, NewMachineVm, NewSystemOption};

use super::{CHOICES, Choice, DESKTOPS, EDITIONS, Main, Page, downloading, drive_candidate, plan};

/// Beside the cards while none is chosen by itself.
const NO_CARD_YET: &str = "Changed to None, as Guesthouse's own VMM can't give a machine a card yet. It goes back to \
                           Auto when Native Backend is turned off.";

/// Beside the cards of a Linux machine that is made without one on a PC that has none, as its files disk is then made
/// with no room for a driver. Elsewhere it has room for the PC's default card, which can be given to it later.
const STAYS_WITHOUT: &str = "A Linux machine that is made without a card can't be given one later.";

/// Builds the full-featured New Machine modal view-model snapshot.
pub(super) fn build(main: &Main) -> NewMachineVm {
    let f = &main.form;
    let system_index = f.choice.and_then(|c| CHOICES.iter().position(|x| *x == c)).unwrap_or(0);

    let systems: Vec<NewSystemOption> = CHOICES
        .iter()
        .map(|choice| {
            let id = match choice {
                Choice::Distro(d) => d.name().to_lowercase(),
                Choice::Windows => "windows".into(),
                Choice::LinuxIso => "linux-iso".into(),
                Choice::Drive => "drive".into(),
            };
            NewSystemOption {
                id,
                label: choice.title().into(),
                needs_installer: choice.takes_image(),
                hint: choice.line().into(),
            }
        })
        .collect();

    let is_windows = f.choice == Some(Choice::Windows);
    let is_linux = matches!(f.choice, Some(Choice::Distro(_) | Choice::LinuxIso));
    let drive_mode = f.starts_from_drive();

    let editions: Vec<String> = EDITIONS
        .iter()
        .map(|e| if e.is_empty() { "Auto (Pro or first)".to_owned() } else { (*e).to_owned() })
        .collect();
    let desktops: Vec<String> = DESKTOPS.iter().map(|(name, _)| (*name).to_owned()).collect();

    let card_choices = main.card_choices();
    let given_card = f.given_card();
    let card_index = card_choices.iter().position(|c| *c == given_card).unwrap_or(0);
    let changed = (f.card.is_none() && given_card == Card::None).then_some(NO_CARD_YET);
    let stays = (is_linux && given_card == Card::None && main.cards().is_empty()).then_some(STAYS_WITHOUT);
    let card_notes: Vec<&str> = changed.into_iter().chain(stays).collect();
    let card_note = (!card_notes.is_empty()).then(|| card_notes.join(" "));
    let cards: Vec<String> = card_choices
        .into_iter()
        .map(|c| match c {
            Card::Default => "Auto (Default)".into(),
            Card::None => "None (CPU only)".into(),
            Card::Named(n) => n,
        })
        .collect();

    let (drives_loading, drives_error, drive_options) = if drive_mode {
        match &f.drives {
            None => (true, None, Vec::new()),
            Some(Err(why)) => (false, Some(why.clone()), Vec::new()),
            Some(Ok(list)) => {
                let opts = list
                    .iter()
                    .map(|drv| {
                        let checked_note = drive_candidate(drv).and_then(|src| f.drive_checks.of(&src)).map(
                            |said| match said {
                                None => "Looking at what's installed on it...".into(),
                                Some(Ok(check)) => format!("[{}] {}", check.badge(), check.line()),
                                Some(Err(why)) => {
                                    format!("What's installed couldn't be looked at: {why}")
                                }
                            },
                        );
                        let partitions = drv
                            .partitions
                            .iter()
                            .map(|part| {
                                let mounted = !part.mounted.is_empty();
                                let selected =
                                    f.drive == Some(drv.number) && f.partitions.contains(&part.number);
                                let name_part = if part.name.is_empty() {
                                    part.kind.clone()
                                } else {
                                    format!("{} · {}", part.kind, part.name)
                                };
                                let mount_note = if mounted {
                                    format!(" (mounted {})", part.mounted.join(", "))
                                } else {
                                    String::new()
                                };
                                DrivePartitionVm {
                                    number: part.number,
                                    label: format!(
                                        "#{} · {} · {}{}",
                                        part.number,
                                        name_part,
                                        size_as_maker_says(part.size),
                                        mount_note
                                    ),
                                    mounted,
                                    selected,
                                }
                            })
                            .collect();

                        DriveOptionVm {
                            drive: drv.number,
                            label: format!(
                                "{} (drive {}, {})",
                                drv.name,
                                drv.number,
                                size_as_maker_says(drv.size)
                            ),
                            is_windows_drive: drv.windows,
                            checked_note,
                            partitions,
                        }
                    })
                    .collect();
                (false, None, opts)
            }
        }
    } else {
        (false, None, Vec::new())
    };

    let plan_lines = plan(f);
    let missing_lines: Vec<String> =
        f.missing(&main.machine_names()).into_iter().map(str::to_owned).collect();

    let (making_lines, dl_label, dl_pct, error) = if let Some(mk) = &main.making {
        let lines: Vec<String> = mk.lines.iter().map(|l| l.text.clone()).collect();
        let dl = downloading(&mk.lines);
        let pct = dl.as_ref().map(|d| (d.done * 100.0).round() as u8);
        let lbl = dl.map(|d| format!("Downloading {}", d.what));
        let err = mk.ended.as_ref().and_then(|e| e.clone());
        (lines, lbl, pct, err)
    } else {
        (Vec::new(), None, None, None)
    };

    let own_vmm = main.status().map(|status| status.native_vmm.clone()).unwrap_or_default();
    let native_refused = own_vmm.reason.filter(|_| !own_vmm.available);

    NewMachineVm {
        open: main.page == Page::New,
        name: f.name.clone(),
        system_index,
        systems,
        is_windows,
        is_linux,
        drive_mode,
        editions,
        edition_index: f.edition,
        desktops,
        desktop_index: f.desktop,
        installer_path: f.image.clone(),
        user: f.user.clone(),
        location: f.location.clone(),
        memory_gb: (f.memory_mb.unwrap_or(8192.0) / 1024.0).round() as u32,
        cpus: f.processors.unwrap_or(4.0).round() as u32,
        disk_gb: f.size_gb.unwrap_or(128.0).round() as u32,
        cards,
        card_index,
        card_note,
        tpm: f.tpm,
        show_native: !drive_mode && (own_vmm.available || native_refused.is_some() || f.native),
        native: f.native,
        native_refused,
        can_change_native: !main.busy() && (own_vmm.available || f.native),
        network: f.network,
        share_folder: f.share_folder.clone(),
        share_read_only: f.share_read_only,
        drives_loading,
        drives_error,
        drive_options,
        plan_lines,
        missing_lines,
        making_lines,
        download_label: dl_label,
        download_pct: dl_pct,
        error,
        creating: main.busy(),
    }
}
