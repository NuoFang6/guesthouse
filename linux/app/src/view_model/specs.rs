//! What a machine is made of, a word or two each, for the card beside its screen on Overview. All of it
//! is as set, and as last read of its disk; what is not known is left empty, and has no row.

use super::library::{graphics, network};
use crate::app::{App, Entry};
use guesthouse_app_core::machine::Machine;
use guesthouse_ui::model::SpecsVm;

/// The size of a machine's disk as Storage last read it; nothing before that, or where it couldn't.
fn disk(app: &App, machine: &Machine) -> Option<String> {
    let read = app.areas.storage.reads.get(&machine.id)?;
    gigabytes(*read.disk.as_ref()?.as_ref().ok()?)
}

/// "64 GB", or "59.6 GB" for a size that isn't whole. A size of nothing is one qemu-img didn't say.
fn gigabytes(size: f64) -> Option<String> {
    let tenths = (size * 10.0).round();
    (tenths > 0.0).then(|| format!("{} GB", tenths / 10.0))
}

fn processor(machine: &Machine) -> String {
    match machine.cores {
        // The count saved is not what it gets: it is counted anew at each start.
        _ if machine.entire_cpu() => "Entire CPU".to_owned(),
        1 => "1 core".to_owned(),
        cores => format!("{cores} cores"),
    }
}

fn memory(machine: &Machine) -> String {
    if machine.uses_startup_ram() { "Automatic".to_owned() } else { format!("{} GB", machine.ram_gib) }
}

pub fn specs(app: &App, entry: &Entry) -> SpecsVm {
    let machine = &entry.machine;
    SpecsVm {
        graphics: graphics(machine),
        processor: processor(machine),
        memory: memory(machine),
        disk: disk(app, machine).unwrap_or_default(),
        network: network(machine).to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::gigabytes;

    #[test]
    fn a_disk_s_size_is_short() {
        assert_eq!(gigabytes(64.0).as_deref(), Some("64 GB"));
        assert_eq!(gigabytes(59.604_644_775).as_deref(), Some("59.6 GB"));
        assert_eq!(gigabytes(0.0), None);
    }
}
