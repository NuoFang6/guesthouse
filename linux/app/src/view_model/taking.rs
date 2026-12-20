//! Overview's lines for what a running machine takes of this PC: its processor, memory and storage as
//! the kernel counts them for its QEMU, and its part of its card as the share panel reads it. A
//! figure with no reading is said as one, and a line with nothing to say is left out.

use crate::app::{App, Entry};
use guesthouse_app_core::card_share::look::CardShare;
use guesthouse_app_core::card_share::words::{memory_words, time_words};
use guesthouse_app_core::machine_use::Use;
use guesthouse_app_core::tasks::State;
use guesthouse_ui::UseRowVm;

const BYTES_PER_GIB: f64 = (1u64 << 30) as f64;
const BYTES_PER_MB: f64 = 1e6;
const NOT_YET: &str = "Reading";

fn share(part: f64, whole: f64) -> Option<u8> {
    (whole > 0.0).then(|| (part / whole * 100.0).round().clamp(0.0, 100.0) as u8)
}

fn processor(taking: &Use, cores: u32) -> UseRowVm {
    let cores = if cores == 1 { "Of its 1 core".to_owned() } else { format!("Of its {cores} cores") };
    UseRowVm {
        label: "Processor".to_owned(),
        value: taking.cpu_percent.map_or_else(|| NOT_YET.to_owned(), |percent| format!("{percent}%")),
        note: cores,
        percent: taking.cpu_percent.map(|percent| percent.min(100) as u8),
    }
}

fn memory(bytes: u64, ram_gib: Option<u32>) -> UseRowVm {
    let held = bytes as f64 / BYTES_PER_GIB;
    UseRowVm {
        label: "Memory".to_owned(),
        value: ram_gib.map_or_else(|| format!("{held:.1} GiB"), |gib| format!("{held:.1} of {gib} GiB")),
        note: "What it holds of this PC's".to_owned(),
        percent: ram_gib.and_then(|gib| share(held, f64::from(gib))),
    }
}

fn rate(bytes: u64) -> String {
    format!("{:.1} MB/s", bytes as f64 / BYTES_PER_MB)
}

/// Left out where the kernel gives no count of it.
fn storage(taking: &Use) -> Option<UseRowVm> {
    let (read, written) = (taking.read_per_second?, taking.written_per_second?);
    let value = match (read, written) {
        (0, 0) => "Idle".to_owned(),
        _ => format!("Reading {}, writing {}", rate(read), rate(written)),
    };
    Some(UseRowVm {
        label: "Storage".to_owned(),
        value,
        note: "Its disks and discs".to_owned(),
        percent: None,
    })
}

/// The machine's part of its card, once the card has been looked at.
fn card(cards: &[CardShare], name: &str) -> Vec<UseRowVm> {
    let found = cards.iter().find_map(|card| {
        let part = card.machines.iter().find(|part| part.name == name)?;
        Some((card, part))
    });
    let Some((card, part)) = found else { return Vec::new() };
    let cap = part.video.as_ref().and_then(|video| Some((video.video_bytes, video.cap_bytes?)));
    vec![
        UseRowVm {
            label: "Graphics card".to_owned(),
            value: time_words(part),
            note: card.name.clone(),
            percent: None,
        },
        UseRowVm {
            label: "Video memory".to_owned(),
            value: memory_words(part),
            note: "On that card".to_owned(),
            percent: cap.and_then(|(used, cap)| share(used as f64, cap as f64)),
        },
    ]
}

pub fn rows(app: &App, entry: &Entry) -> Vec<UseRowVm> {
    let Some(taking) = entry.taking.filter(|_| entry.status.state == State::Running) else {
        return Vec::new();
    };
    let machine = &entry.machine;
    let mut rows = vec![processor(&taking, machine.cores)];
    rows.extend(
        taking
            .memory_bytes
            .map(|bytes| memory(bytes, (!machine.uses_startup_ram()).then_some(machine.ram_gib))),
    );
    rows.extend(storage(&taking));
    rows.extend(card(&app.areas.network.cards, &machine.name));
    rows
}
