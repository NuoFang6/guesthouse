//! Which machines may be put on Guesthouse's own VMM. What a machine's settings have that the VMM has nothing for is
//! refused where it's chosen, and not only by the machine's next start.

use super::*;
use guesthouse_host_windows::native_vmm::lacks_for;

/// Why Guesthouse's own VMM runs no machine here, in the service's words or its own.
pub(super) fn not_ready(native: NativeVmm) -> String {
    native.reason.unwrap_or_else(|| "Guesthouse's own VMM isn't ready to run machines yet.".into())
}

/// What a start would give the machine on `disk` of what the VMM may have nothing for. A new one has no disk yet.
fn as_started(settings: &Settings, disk: PathBuf) -> BootSettings {
    let shares = settings.shares.iter().enumerate().map(|(slot, share)| host_settings::Share {
        folder: share.folder.clone(),
        read_only: share.read_only,
        slot,
    });
    BootSettings {
        processors: settings.processors,
        gpu: gpu_choice(&settings.card),
        tpm: settings.tpm,
        nested_virtualization: settings.nested_virtualization,
        shares: shares.collect(),
        bridge: match &settings.network_mode {
            NetworkMode::Shared => None,
            NetworkMode::Bridged { adapter } => Some(adapter.clone()),
        },
        drive: settings.drive.clone(),
        ..BootSettings::new("", disk)
    }
}

fn refused_for(lacks: &[String]) -> Result<(), String> {
    if lacks.is_empty() {
        return Ok(());
    }
    Err(format!(
        "Guesthouse's own VMM can't run this machine yet: {}. Change that, or have Hyper-V run it.",
        lacks.join("; ")
    ))
}

impl<W: Work> Service<W> {
    /// Why a new machine can't be made for the own VMM, if it's for that one and can't.
    pub(super) fn new_on_the_own_vmm(&self, machine: &NewMachine) -> Result<(), String> {
        if machine.vmm_backend != VmmBackend::Native {
            return Ok(());
        }
        let native = self.native_vmm();
        if !native.available {
            return Err(not_ready(native));
        }
        let settings = Settings {
            shares: machine.shares.clone(),
            drive: machine.drive.clone(),
            ..Settings::basic(machine.memory_mb, machine.processors, machine.given_card())
        };
        // Which system an image holds is only known once it's read, so what Windows alone needs is said later.
        let has_devices = self.work.has_hyper_vs_devices();
        refused_for(&lacks_for(
            &as_started(&settings, PathBuf::new()),
            Guest::Linux,
            has_devices,
            false,
            None,
        ))
    }

    /// Why machine `name` can't have what is `wanted` on the own VMM, if it's for that one and can't. One that is on it
    /// already may keep what it has, as its other settings can change all the same and its start says the rest.
    pub(super) fn changed_on_the_own_vmm(&self, name: &str, wanted: &MachineSettings) -> Result<(), String> {
        if wanted.vmm_backend != VmmBackend::Native {
            return Ok(());
        }
        // One that was deleted meanwhile is answered for further on.
        let Some(before) = self.machines.lock().get(name).map(|entry| entry.settings.clone()) else {
            return Ok(());
        };
        let disk = self.machines.store.disk(name);
        let guest = Record::load(&disk).unwrap_or_default().guest;
        let lacks = |settings: &Settings| {
            let settings = as_started(settings, disk.clone());
            lacks_for(
                &settings,
                guest,
                self.work.has_hyper_vs_devices(),
                self.work.can_bridge(),
                self.work.no_nesting(),
            )
        };
        let had = if before.vmm_backend == VmmBackend::Native { lacks(&before) } else { Vec::new() };
        let after = Settings {
            processors: wanted.processors,
            card: wanted.card.clone(),
            tpm: wanted.tpm,
            nested_virtualization: wanted.nested_virtualization,
            shares: wanted.shares.clone(),
            network_mode: wanted.network_mode.clone(),
            ..before
        };
        let new: Vec<String> = lacks(&after).into_iter().filter(|lack| !had.contains(lack)).collect();
        refused_for(&new)
    }
}
