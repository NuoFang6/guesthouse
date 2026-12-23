//! The port on this PC's loopback that a Linux guest's SSH is reached on.

use super::Work;
use crate::machines::Machines;
use guesthouse_host_windows::machine::Guest;
use guesthouse_host_windows::record::Record;
use guesthouse_host_windows::ssh;

/// The port an Ubuntu guest's SSH is reached on, and what to say if it's new. A machine keeps the one it has
/// while it's free to listen on, and is given another when it isn't, which no other machine keeps and none
/// forwards: the lowest from `ssh::PORTS` up. It's kept in the machine's settings. A Windows guest has none.
pub(super) fn keep_port<W: Work>(machines: &Machines, work: &W, name: &str) -> (Option<u16>, Option<String>) {
    let linux = Record::load(&machines.store.disk(name)).unwrap_or_default().guest == Guest::Linux;
    if !linux {
        return (None, None);
    }
    let mut entries = machines.lock();
    let Some(before) = entries.get(name).map(|entry| entry.settings.ssh_port) else { return (None, None) };
    let others: Vec<u16> = entries
        .iter()
        .filter(|(other, _)| other.as_str() != name)
        .filter_map(|(_, entry)| entry.settings.ssh_port)
        .collect();
    let forwarded: Vec<u16> = entries
        .values()
        .flat_map(|entry| entry.settings.forwards.iter().map(|forward| forward.host_port))
        .collect();
    let usable = |port: u16| !others.contains(&port) && work.port_free(port);
    let new = || ssh::ports().find(|port| !forwarded.contains(port) && usable(*port));
    let Some(port) = before.filter(|port| usable(*port)).or_else(new) else {
        return (
            None,
            Some(
                "There is no free port on this PC's loopback for its SSH, so there's none this boot.".into(),
            ),
        );
    };
    if before == Some(port) {
        return (before, None);
    }
    let entry = entries.get_mut(name).expect("found just now");
    entry.settings.ssh_port = Some(port);
    let kept = machines.store.save(name, &entry.settings);
    let mut said = match before {
        Some(busy) => format!("Port {busy} on this PC's loopback was busy, so its SSH is on {port} now."),
        None => format!("Its SSH is on port {port} of this PC's loopback."),
    };
    if let Err(error) = kept {
        said.push_str(&format!(" The port couldn't be kept: {error}"));
    }
    (Some(port), Some(said))
}
