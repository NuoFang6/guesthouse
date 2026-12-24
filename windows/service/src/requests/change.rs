//! Changing a stopped machine's settings: kept to the service's rules, its shares checked as the
//! user asking, and given to it from its next start.

use super::own_vmm::not_ready;
use super::*;
use guesthouse_host_windows::firmware_state::{refusal_on_hyper_v, refusal_on_the_own};

/// Why Linux machine `name` can't have a card other than the one that there is room for, which it was `made_for`.
fn other_card_refusal(name: &str, made_for: &Card, from_drive: bool) -> String {
    let had = match made_for {
        Card::None => {
            let why = if from_drive {
                "one that starts from a drive gets its card's driver as it's set up"
            } else {
                "its files disk has no room for a card's driver"
            };
            return format!(
                "{name} was made without a card, and {why}, so it can't be given one yet. Its memory and processors \
                 can change."
            );
        }
        Card::Default => "Auto",
        Card::Named(card) => card,
    };
    let why = if from_drive {
        format!("Guesthouse's setup puts one card's driver into the system on {name}'s drive")
    } else {
        format!("{name}'s files disk was made for the driver of one card")
    };
    format!("{why}, so its card can only be {had} or None for now. Its memory and processors can change.")
}

impl<W: Work> Service<W> {
    /// Gives a stopped machine what `wanted` says from its next start. A Windows guest's disk
    /// isn't touched: each boot puts the driver of the card it's given on it, and picks the screen's
    /// encoder for that card. A Linux guest's files disk was made only as large as its card's driver
    /// needed, so its card can't change to another, but only to none and back.
    pub(super) fn change(
        &self,
        asked: &str,
        wanted: MachineSettings,
        connection: &mut dyn Connection,
    ) -> Answer {
        let Some(name) = self.machines.find(asked) else { return no_machine(asked) };
        if let Some(reason) = Self::size_refusal(wanted.memory_mb, wanted.processors) {
            return Answer::Refused { reason };
        }
        if let Some(reason) = forwards_refusal(&wanted.forwards) {
            return Answer::Refused { reason };
        }
        if let Some(reason) = shares_refusal(&wanted.shares) {
            return Answer::Refused { reason };
        }
        let (before, made_for, shared_before, mode_before, backend_before, starts_from_a_drive) = {
            let entries = self.machines.lock();
            let Some(entry) = entries.get(&name) else { return no_machine(asked) };
            let settings = &entry.settings;
            let (card, shares) = (settings.card.clone(), settings.shares.clone());
            let made_for = settings.made_for_card().clone();
            // Either VMM runs one that does, whichever ran it before.
            let starts_from_a_drive = settings.drive.is_some();
            let mode = settings.network_mode.clone();
            (card, made_for, shares, mode, settings.vmm_backend, starts_from_a_drive)
        };
        // Asked only when it's turned on, so a machine that has it on a PC that can't run it any more
        // still takes other changes.
        if wanted.vmm_backend == VmmBackend::Native && backend_before != VmmBackend::Native {
            let native = self.native_vmm();
            if !native.available {
                return Answer::Refused { reason: not_ready(native) };
            }
            if !starts_from_a_drive && let Err(reason) = refusal_on_the_own(&self.machines.store.disk(&name))
            {
                return Answer::Refused { reason };
            }
        }
        if let Err(reason) = self.changed_on_the_own_vmm(&name, &wanted) {
            return Answer::Refused { reason };
        }
        // A mode is checked only when it changes, as a card is: an adapter that's gone since needn't
        // stop a change of memory.
        if wanted.network_mode != mode_before
            && let NetworkMode::Bridged { adapter } = &wanted.network_mode
        {
            let bridging = self.bridging();
            if !bridging.available {
                return Answer::Refused {
                    reason: bridging.reason.unwrap_or_else(|| "This PC can't bridge a machine.".into()),
                };
            }
            if !bridging.adapters.iter().any(|known| known.name == *adapter) {
                return Answer::Refused {
                    reason: format!(
                        "This PC has no Ethernet or Wi-Fi adapter called {adapter} that's up to bridge onto."
                    ),
                };
            }
        }
        // A share is checked only when it's new, or read-only before and writable now: the user
        // who shared one that's kept may not be the one asking, and needn't be for its memory to
        // change. A share can always go.
        for share in wanted.shares.iter().filter(|share| !shared_before.contains(share)) {
            if let Err(reason) = share_refusal(share, connection) {
                return Answer::Refused { reason };
            }
        }
        if wanted.card != before {
            // Asked before the machines are held, as the cards can take a moment to read.
            let cards = self.cards();
            if let Card::Named(card) = &wanted.card
                && !cards.iter().any(|known| known.name == *card)
            {
                return Answer::Refused { reason: format!("This PC has no card called {card} to share.") };
            }
            let record = Record::load(&self.machines.store.disk(&name)).unwrap_or_default();
            // Without a card its files disk only has room to spare: a start leaves the last driver on it.
            if record.guest == Guest::Linux
                && wanted.card != Card::None
                && (made_for == Card::None || resolved(&wanted.card, &cards) != resolved(&made_for, &cards))
            {
                return Answer::Refused { reason: other_card_refusal(&name, &made_for, starts_from_a_drive) };
            }
        }
        let saved = {
            let mut entries = self.machines.lock();
            // This PC's ports are the machines' together: one is one machine's forward or SSH port only.
            // A forward from before that was so may stay, and its machine's next start says that it isn't made.
            // The checks above take a while, and the machine may have been deleted meanwhile.
            let Some(own) = entries.get(&name).map(|entry| &entry.settings) else { return no_machine(asked) };
            let kept = &own.forwards;
            let new = |port: u16| {
                wanted.forwards.iter().any(|forward| forward.host_port == port && !kept.contains(forward))
            };
            if let Some(port) = own.ssh_port.filter(|port| new(*port)) {
                return Answer::Refused {
                    reason: format!("This PC's port {port} is {name}'s own SSH port. Forward another one."),
                };
            }
            let asker = connection.asker();
            for (other, entry) in entries.iter().filter(|(other, _)| **other != name) {
                let other = if asker.may_use(entry) { other.as_str() } else { "another machine" };
                if let Some(taken) = wanted.forwards.iter().find(|forward| {
                    entry.settings.forwards.iter().any(|kept| kept.host_port == forward.host_port)
                }) {
                    return Answer::Refused {
                        reason: format!(
                            "This PC's port {} is forwarded to {other} already.",
                            taken.host_port
                        ),
                    };
                }
                if let Some(port) = entry.settings.ssh_port.filter(|port| new(*port)) {
                    return Answer::Refused {
                        reason: format!("This PC's port {port} is {other}'s SSH port. Forward another one."),
                    };
                }
            }
            let entry = entries.get_mut(&name).expect("found above");
            if !entry.idle() {
                return Answer::Refused {
                    reason: format!("{name} is {}. Its settings change while it's off.", busy_words(entry)),
                };
            }
            // The card was looked at before the machines were held, so it has to be the same one still.
            if wanted.card != before && *entry.settings.made_for_card() != made_for {
                return Answer::Refused {
                    reason: format!("{name}'s card was changed meanwhile. Look at its settings again."),
                };
            }
            let mut changed = Settings {
                memory_mb: wanted.memory_mb,
                processors: wanted.processors,
                nvapi_wrapper: wanted.nvapi_wrapper,
                tpm: wanted.tpm,
                network: wanted.network,
                shares: wanted.shares,
                // With no network, or on another one, the guest's last address leads nowhere.
                address: entry
                    .settings
                    .address
                    .clone()
                    .filter(|_| wanted.network && wanted.network_mode == mode_before),
                network_mode: wanted.network_mode,
                forwards: wanted.forwards,
                nested_virtualization: wanted.nested_virtualization,
                camera: wanted.camera,
                vmm_backend: wanted.vmm_backend,
                ..entry.settings.clone()
            };
            changed.give_card(wanted.card);
            if changed == entry.settings {
                return Answer::Ok;
            }
            // Kept on disk first, so what the service says is what the next start of the service
            // reads.
            if let Err(error) = self.machines.store.save(&name, &changed) {
                return Answer::Refused { reason: format!("The change couldn't be kept: {error}") };
            }
            entry.settings = changed.clone();
            changed
        };
        let card = match &saved.card {
            Card::Default => "the default card".to_owned(),
            Card::Named(card) => card.clone(),
            Card::None => "no card".to_owned(),
        };
        let mut words = format!(
            "Changed: from its next start it has {} MB of memory, {} processors and {card}",
            saved.memory_mb, saved.processors
        );
        if !saved.nvapi_wrapper {
            words.push_str(", NVIDIA's own NVAPI in place of the wrapper DLSS needs");
        }
        if !saved.tpm {
            words.push_str(", no TPM");
        }
        if !saved.network {
            words.push_str(", no network");
        } else if let NetworkMode::Bridged { adapter } = &saved.network_mode {
            words.push_str(&format!(", a place on this PC's network through {adapter}"));
        }
        if !saved.forwards.is_empty() {
            let ports: Vec<String> = saved
                .forwards
                .iter()
                .map(|forward| format!("{} to {}", forward.host_port, forward.guest_port))
                .collect();
            words.push_str(&format!(", ports forwarded ({})", ports.join(", ")));
        }
        if saved.nested_virtualization {
            words.push_str(", nested virtualization");
        }
        if saved.vmm_backend == VmmBackend::Native {
            words.push_str(", Guesthouse's own VMM in place of Hyper-V");
            if saved.camera {
                words.push_str(", this PC's camera while a program in it films");
            }
        }
        if saved.shares.is_empty() {
            words.push_str(", and no shared folder.");
        } else {
            let shared: Vec<String> = saved
                .shares
                .iter()
                .map(|share| {
                    let how = if share.read_only { "read-only" } else { "to read and write" };
                    format!("{} shared {how}", share.folder.display())
                })
                .collect();
            words.push_str(&format!(", and {}.", shared.join(", ")));
        }
        self.machines.tell(&name, Event::Note(words));
        // It can always be taken off the own VMM, but Hyper-V won't start it if that one has run it. That is said
        // now, and not only then.
        if saved.vmm_backend == VmmBackend::HyperV
            && backend_before == VmmBackend::Native
            && !starts_from_a_drive
            && let Err(reason) = refusal_on_hyper_v(&self.machines.store.disk(&name))
        {
            self.machines.tell(&name, Event::Problem(reason));
        }
        Answer::Ok
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_refusal_names_the_card_and_says_what_holds_for_where_the_machine_starts_from() {
        let named = Card::Named("Radeon Graphics".into());
        for (made_for, from_drive, starts, back) in [
            (&named, false, "u's files disk was made for", "can only be Radeon Graphics or None"),
            (&Card::Default, false, "u's files disk was made for", "can only be Auto or None"),
            (
                &named,
                true,
                "Guesthouse's setup puts one card's driver into the system on u's drive, so",
                "can only be Radeon Graphics or None",
            ),
            (&Card::None, false, "u was made without a card, and its files disk", "can't be given one yet."),
            (
                &Card::None,
                true,
                "u was made without a card, and one that starts from a drive",
                "given one yet.",
            ),
        ] {
            let said = other_card_refusal("u", made_for, from_drive);
            assert!(said.starts_with(starts) && said.contains(back), "{said}");
            assert_eq!(from_drive, !said.contains("files disk"), "{said}");
        }
    }
}
