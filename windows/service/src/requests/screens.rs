//! A machine's screen: Guesthouse's own viewer (`View`), and remoteman's for a Windows guest
//! (`Screen`), and where Remote Desktop reaches one.

use super::*;

impl<W: Work> Service<W> {
    /// The GPU name assigned to `name` (`Card::Named` or the host's default card for `Card::Default`),
    /// so `guesthouse-viewer.exe` opens on the machine's own adapter on multi-GPU PCs.
    pub(super) fn viewer_card(&self, name: &str) -> Option<String> {
        let chosen = self.machines.lock().get(name)?.settings.card.clone();
        match chosen {
            Card::Named(card) => Some(card),
            Card::Default => self.cards().into_iter().find(|c| c.default).map(|c| c.name),
            Card::None => None,
        }
    }

    /// Whether Guesthouse's own VMM runs it. That one has a network of its own for each guest, and shows the screen
    /// itself from its start.
    pub(super) fn is_on_own_vmm(&self, name: &str) -> bool {
        self.machines.lock().get(name).is_some_and(|entry| entry.settings.vmm_backend == VmmBackend::Native)
    }

    pub(super) fn view(&self, asked: &str) -> Answer {
        let Some(name) = self.machines.find(asked) else { return no_machine(asked) };
        let running = self.machines.lock().get(&name).map(|entry| entry.stop.is_some());
        let Some(running) = running else { return no_machine(asked) };
        if !running {
            return Answer::Refused { reason: format!("{name} isn't running.") };
        }
        // The viewer opens at once and waits for a guest still starting; only a Windows guest has a
        // session helper to wait for as well.
        let record = Record::load(&self.machines.store.disk(&name)).unwrap_or_default();
        let linux = record.guest == Guest::Linux;
        // On Hyper-V a Windows guest's first boot has no card, and without it nothing can be shown from it.
        if !linux && !record.installed && !self.is_on_own_vmm(&name) {
            return Answer::Refused {
                reason: format!(
                    "{name} is still setting Windows up, which takes a few minutes. It restarts once that's \
                     done, and its screen opens then."
                ),
            };
        }
        let card = self.viewer_card(&name);
        match self.work.open_viewer(&vm_id(&name), &name, linux, card.as_deref()) {
            Ok(()) => Answer::Ok,
            Err(reason) => Answer::Refused { reason },
        }
    }

    /// Where Remote Desktop reaches the guest, by the address that it said in this run.
    pub(super) fn remote_desktop(&self, asked: &str) -> Answer {
        let Some(name) = self.machines.find(asked) else { return no_machine(asked) };
        let (running, said, settings, made) = match self.machines.lock().get(&name) {
            Some(entry) => (
                entry.stop.is_some(),
                entry.run_address.clone(),
                entry.settings.clone(),
                entry.run_forwards.clone(),
            ),
            None => return no_machine(asked),
        };
        let native = settings.vmm_backend == VmmBackend::Native;
        if !running {
            return Answer::Refused { reason: format!("{name} isn't running.") };
        }
        if native && !settings.network {
            return Answer::Refused { reason: format!("{name} has no network, which Remote Desktop needs.") };
        }
        let Some(said) = said else {
            return Answer::Refused { reason: format!("{name} hasn't said its address yet.") };
        };
        if native {
            if let Some(port) = desktop_forward(&made) {
                return Answer::RemoteDesktop { address: "127.0.0.1".into(), port };
            }
            let reason = match desktop_forward(&settings.forwards) {
                Some(port) => format!(
                    "This PC's port {port} isn't forwarded to {name} now. Its log says why. Another port can be set on its Network page."
                ),
                None => format!(
                    "{name} needs a port forward to {DESKTOP_PORT} for Remote Desktop, on its Network page."
                ),
            };
            return Answer::Refused { reason };
        }
        match self.guest_address_now(&name, &said) {
            Ok(address) => Answer::RemoteDesktop { address: address.to_string(), port: DESKTOP_PORT },
            Err(reason) => {
                Answer::Refused { reason: format!("Remote Desktop can't reach {name}: {reason}.") }
            }
        }
    }

    pub(super) fn screen(&self, asked: &str) -> Answer {
        let Some(name) = self.machines.find(asked) else { return no_machine(asked) };
        if let Some(refused) = self.unusable(&name) {
            return refused;
        }
        let disk = self.machines.store.disk(&name);
        let record = Record::load(&disk).unwrap_or_default();
        let Some(host_fingerprint) = record.screen else {
            return Answer::Refused {
                reason: format!(
                    "{name} has no screen yet. A Windows guest gets one at a boot after remoteman's host's files are beside the service."
                ),
            };
        };
        let address = self.machines.lock().get(&name).map(|entry| {
            // What it said last run is no address of this one's.
            entry.run_address.clone().filter(|_| entry.stop.is_some())
        });
        let Some(address) = address else { return no_machine(asked) };
        let Some(address) = address else {
            return Answer::Refused { reason: format!("{name} hasn't said its address yet.") };
        };
        if self.is_on_own_vmm(&name) {
            return Answer::Refused {
                reason: format!(
                    "{name} runs on Guesthouse's own VMM, where only Guesthouse's viewer reaches its screen."
                ),
            };
        }
        let address = match self.guest_address_now(&name, &address) {
            Ok(address) => address.to_string(),
            Err(reason) => {
                return Answer::Refused { reason: format!("{name}'s screen can't be reached: {reason}.") };
            }
        };
        let client = guesthouse_host_windows::screen::state_beside(&disk).join("client");
        let read =
            |file: &str| fs::read(client.join(file)).map(|bytes| guesthouse_control::screen::hex(&bytes));
        match (read("cert.der"), read("key.der")) {
            (Ok(viewer_certificate), Ok(viewer_key)) => Answer::Screen {
                address,
                port: guesthouse_host_windows::screen::PORT,
                host_fingerprint,
                viewer_certificate,
                viewer_key,
            },
            _ => Answer::Refused {
                reason: format!("{name}'s viewer identity is missing from {}.", client.display()),
            },
        }
    }
}
