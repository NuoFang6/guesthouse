//! Who holds this PC's memory, for the memory card beside a machine's picture: the machine, the other
//! machines, and the system with every other app. The figures are the last look's (`app/refresh.rs`);
//! nothing is read here.

use crate::app::{App, Entry};
use guesthouse_app_core::tasks::State;
use guesthouse_ui::model::MemoryShareVm;

const GIB: u64 = 1 << 30;

/// This PC's memory as the machine finds it: what it holds, or while it is off, what it is set to have.
/// `None` where a figure is missing, as for one that is off and gets its memory by what is free at its
/// start: the card is left out rather than guessed at.
///
/// The figures come from different counters and need not add up. What a machine holds is the surer one,
/// so the system's share gives way. A machine whose own can't be read counts as the system's.
pub fn share(app: &App, entry: &Entry) -> Option<MemoryShareVm> {
    let (total, available) = app.ram?;
    let own = held(entry);
    let machine = if matches!(entry.status.state, State::Off | State::Failed) {
        let machine = &entry.machine;
        (!machine.uses_startup_ram()).then(|| u64::from(machine.ram_gib) * GIB)?
    } else {
        own?.min(total)
    };
    // One that has just stopped may still hold some: it counts with nobody.
    let own = own.unwrap_or(0).min(total);
    let others = app
        .machines
        .iter()
        .filter(|other| other.machine.id != entry.machine.id)
        .filter_map(held)
        .fold(0, u64::saturating_add)
        .min(total - own);
    let used = total.saturating_sub(available);
    Some(MemoryShareVm {
        total: mib(total),
        host: mib(used.saturating_sub(own + others)),
        others: mib(others),
        machine: mib(machine),
    })
}

/// What the machine holds: nothing with no QEMU, and `None` where its QEMU's couldn't be read.
fn held(entry: &Entry) -> Option<u64> {
    match (&entry.taking, entry.status.qemu) {
        (Some(taking), _) => taking.memory_bytes,
        (None, None) => Some(0),
        (None, Some(_)) => None,
    }
}

/// In MiB, to the tenth of a GB the card says, so that the window isn't drawn again for less.
fn mib(bytes: u64) -> u64 {
    let tenths = (bytes / 1024 * 10 + (GIB / 1024) / 2) / (GIB / 1024);
    (tenths * 1024 + 5) / 10
}
