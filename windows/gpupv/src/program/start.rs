//! What the guest's kernel asks as it starts the card, for the log.
//!
//! If the guest gives the card up there, its Windows says that something was wrong and not what. So the log has each
//! question with its size and with what Windows says here, also if all went well. It has nothing of the contents but
//! what Windows says of an engine, which is numbers.

use std::collections::BTreeSet;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

use guesthouse_messages::adapter::CapsQuery;
use guesthouse_messages::wire::u32_at;
use guesthouse_messages::{Command, HEADER_SIZE};

use crate::ProgramId;
use crate::objects::lock;

/// A card with many engines needs about sixty.
const MOST_LINES: usize = 150;

pub(super) struct Start {
    /// It's another program than the guest's kernel, or there is a device, and the rest shows elsewhere in the log.
    over: AtomicBool,
    said: Mutex<BTreeSet<String>>,
}

impl Start {
    pub fn of(program: ProgramId) -> Self {
        Self { over: (program.0 != 0).into(), said: Mutex::default() }
    }

    pub fn is_over(&self) {
        self.over.store(true, Ordering::Relaxed);
    }

    /// The beginning of a line for a message that comes during the start.
    pub fn asks(&self, command: Command, message: &[u8]) -> Option<String> {
        if self.over.load(Ordering::Relaxed) {
            return None;
        }
        let number = |at| u32_at(message, HEADER_SIZE + at).unwrap_or(0);
        let what = match command {
            Command::QueryAdapter => format!(", question {}", number(0)),
            Command::QueryDriverCaps => match CapsQuery::parse(message) {
                Ok(ask) => format!(", capabilities {} in {} bytes", ask.kind, ask.out_size),
                Err(_) => ", capabilities".into(),
            },
            Command::DescribeNode => format!(", engine {}", number(0)),
            Command::IsFeatureEnabled | Command::IsFeatureEnabledGlobal => {
                format!(", feature {:#x}", number(0))
            }
            _ => String::new(),
        };
        Some(format!("message {}{what}: {} bytes", command.to_wire(), message.len()))
    }

    /// What Windows says of an engine, and not what the guest is told.
    pub fn note_engine(&self, node: u32, engine: Option<&[u8]>) {
        let Some(engine) = engine else {
            return self.note(format!("engine {node}: Windows has none"));
        };
        let [kind, flags] = [0, 68].map(|at| u32_at(engine, at).unwrap_or(0));
        let [card, pc] = [72, 73].map(|at| engine.get(at).copied().unwrap_or(0));
        self.note(format!(
            "engine {node}: kind {kind}, flags {flags:#x}, page tables of the card's {card} and of the PC's {pc}"
        ));
    }

    /// Each line once.
    pub fn note(&self, line: String) {
        if self.over.load(Ordering::Relaxed) {
            return;
        }
        let mut said = lock(&self.said);
        if said.len() < MOST_LINES && !said.contains(&line) {
            eprintln!("guesthouse-gpu-program: 0x0: start: {line}");
            said.insert(line);
        }
    }

    #[cfg(test)]
    pub fn said(&self) -> Vec<String> {
        lock(&self.said).iter().cloned().collect()
    }
}
