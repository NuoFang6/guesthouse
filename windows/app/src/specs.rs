//! What a machine is made of, each in a word or two, for the card beside its picture. It has nothing
//! of Windows in it, so its tests run on any system.
//!
//! Each comes from what the service last said of the machine. One the service doesn't say is left
//! empty, and the card has no row for it.

use guesthouse_basics::words::memory_as_given;
use guesthouse_control::{Card, Machine, NetworkMode};
use guesthouse_ui::model::SpecsVm;

/// The machine's facts as its settings are kept, not as a change that isn't saved yet has them.
pub fn of(machine: &Machine) -> SpecsVm {
    SpecsVm {
        graphics: graphics(machine),
        processor: match machine.processors {
            0 => String::new(),
            1 => "1 core".to_owned(),
            count => format!("{count} cores"),
        },
        memory: if machine.memory_mb == 0 { String::new() } else { memory_as_given(machine.memory_mb) },
        disk: disk(machine),
        network: network(machine),
    }
}

fn graphics(machine: &Machine) -> String {
    match (&machine.chosen_card, &machine.card) {
        (Card::None, _) => "No GPU".to_owned(),
        (_, Some(card)) => short_card(card),
        (Card::Named(card), None) => short_card(card),
        // The service names the card the default is, where this PC has one.
        (Card::Default, None) => "Default GPU".to_owned(),
    }
}

/// A card's name without the words that don't tell it from another, so that what does isn't what's
/// cut off at the row's end: `RTX 5090`, `RX 7900 XTX`, `UHD 770`. Hardware has the whole name.
fn short_card(name: &str) -> String {
    let plain = name.replace("(R)", "").replace("(TM)", "").replace(['\u{ae}', '\u{2122}'], "");
    let mut words: Vec<&str> = plain.split_whitespace().collect();
    // A name that is its maker's alone stays.
    if words.len() > 1 && ["NVIDIA", "AMD", "Intel"].contains(&words[0]) {
        words.remove(0);
    }
    // Its line says whose it is, where it has one: `GeForce 210` and `Radeon Pro` stay.
    let lines: &[&str] = match words.first() {
        Some(&"GeForce") => &["RTX", "GT", "MX"],
        Some(&"Radeon") => &["RX"],
        _ => &[],
    };
    if words.get(1).is_some_and(|word| lines.iter().any(|line| word.starts_with(line))) {
        words.remove(0);
    }
    // With a model number, these words say nothing more. `Radeon Graphics` has none, and stays.
    if words.iter().any(|word| word.contains(|c: char| c.is_ascii_digit())) {
        words.retain(|word| !matches!(*word, "Graphics" | "GPU"));
    }
    words.join(" ")
}

/// The most its disk may grow to, as the service doesn't say how full it is.
fn disk(machine: &Machine) -> String {
    match (&machine.drive, machine.size_gb) {
        (Some(_), _) => "Physical drive".to_owned(),
        (None, Some(gb)) => format!("Up to {gb} GB"),
        (None, None) => String::new(),
    }
}

fn network(machine: &Machine) -> String {
    match &machine.network_mode {
        _ if !machine.network => "Off".to_owned(),
        NetworkMode::Bridged { .. } => "Bridged".to_owned(),
        // The service keeps back how a machine with no owner is reached, and says Shared for it.
        NetworkMode::Shared if machine.needs_owner => String::new(),
        NetworkMode::Shared => "Shared".to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use guesthouse_control::{DriveSource, State, System, VmmBackend};
    use std::path::PathBuf;

    fn machine() -> Machine {
        Machine {
            name: "win".to_owned(),
            system: System::Windows,
            desktop: None,
            state: State::Off,
            set_up: true,
            memory_mb: 16384,
            processors: 8,
            card: Some("NVIDIA GeForce RTX 5090".to_owned()),
            chosen_card: Card::Default,
            nvapi_wrapper: true,
            tpm: true,
            network: true,
            shares: Vec::new(),
            network_mode: NetworkMode::Shared,
            forwards: Vec::new(),
            nested_virtualization: false,
            camera: false,
            vmm_backend: VmmBackend::HyperV,
            ssh_port: None,
            size_gb: Some(128),
            folder: PathBuf::new(),
            problem: None,
            snapshots: Vec::new(),
            working: None,
            address: None,
            remote_view: false,
            remote_port: None,
            checked_address: None,
            console_pipe: None,
            drive: None,
            needs_owner: false,
            allow_mcp: false,
        }
    }

    #[test]
    fn each_fact_is_a_word_or_two() {
        let specs = of(&machine());
        assert_eq!(specs.graphics, "RTX 5090");
        assert_eq!(specs.processor, "8 cores");
        assert_eq!(specs.memory, "16 GB");
        assert_eq!(specs.disk, "Up to 128 GB");
        assert_eq!(specs.network, "Shared");
        let small = Machine { processors: 1, memory_mb: 2500, ..machine() };
        assert_eq!((of(&small).processor, of(&small).memory), ("1 core".into(), "2500 MB".into()));
    }

    #[test]
    fn a_card_is_named_by_what_tells_it_from_another() {
        for (name, short) in [
            ("NVIDIA GeForce RTX 5090", "RTX 5090"),
            ("NVIDIA GeForce RTX 4070 Ti SUPER", "RTX 4070 Ti SUPER"),
            ("NVIDIA GeForce RTX 3060 Laptop GPU", "RTX 3060 Laptop"),
            ("NVIDIA GeForce GTX 1080", "GTX 1080"),
            ("NVIDIA GeForce MX450", "MX450"),
            ("NVIDIA GeForce 210", "GeForce 210"),
            ("AMD Radeon RX 7900 XTX", "RX 7900 XTX"),
            ("AMD Radeon Pro W7900", "Radeon Pro W7900"),
            ("AMD Radeon(TM) 780M", "Radeon 780M"),
            ("AMD Radeon(TM) Graphics", "Radeon Graphics"),
            ("Intel(R) UHD Graphics 770", "UHD 770"),
            ("Intel(R) Arc(TM) A770 Graphics", "Arc A770"),
            ("Intel(R) Iris(R) Xe Graphics", "Iris Xe Graphics"),
            ("Radeon Graphics", "Radeon Graphics"),
            ("NVIDIA", "NVIDIA"),
        ] {
            assert_eq!(short_card(name), short);
        }
        let named = Machine { chosen_card: Card::Named("AMD Radeon Pro".into()), card: None, ..machine() };
        assert_eq!(of(&named).graphics, "Radeon Pro");
        let default = Machine { card: None, ..machine() };
        assert_eq!(of(&default).graphics, "Default GPU");
        // A machine set to have none has none, whatever else is said.
        assert_eq!(of(&Machine { chosen_card: Card::None, ..machine() }).graphics, "No GPU");
    }

    #[test]
    fn what_the_service_does_not_say_is_left_out() {
        let unsaid = Machine { memory_mb: 0, processors: 0, size_gb: None, ..machine() };
        let specs = of(&unsaid);
        assert_eq!((specs.processor.as_str(), specs.memory.as_str(), specs.disk.as_str()), ("", "", ""));
        // A machine with no owner has its network kept back, but not whether it has one.
        let unowned = Machine { needs_owner: true, ..machine() };
        assert_eq!(of(&unowned).network, "");
        assert_eq!(of(&Machine { network: false, ..unowned }).network, "Off");
    }

    #[test]
    fn a_drives_disk_and_a_bridged_network_say_so() {
        let drive = DriveSource::numbered(1, &[1, 2]);
        let own = Machine { drive: Some(drive), size_gb: None, ..machine() };
        assert_eq!(of(&own).disk, "Physical drive");
        let bridged = NetworkMode::Bridged { adapter: "Ethernet".to_owned() };
        assert_eq!(of(&Machine { network_mode: bridged, ..machine() }).network, "Bridged");
    }
}
