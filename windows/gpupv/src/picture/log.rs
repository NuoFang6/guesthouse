//! Lines for the VMM's log.

use std::collections::BTreeSet;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

use super::Gpu;
use super::wire::FromProgram;

/// The most lines in the life of a process.
pub const MOST_NOTES: usize = 40;
/// So many times it's told how a context stood that a copy waited for.
pub const MOST_STANDS: u32 = 5;

/// Says each thing once.
pub struct Log {
    gpu: Arc<dyn Gpu>,
    said: Mutex<BTreeSet<String>>,
    stands: AtomicU32,
}

impl Log {
    pub fn new(gpu: Arc<dyn Gpu>) -> Self {
        Self { gpu, said: Mutex::default(), stands: AtomicU32::new(0) }
    }

    /// How this queue stands, as a copy for it doesn't come.
    pub fn stands(&self, queue: u32) {
        if self.stands.load(Ordering::Relaxed) >= MOST_STANDS {
            return;
        }
        if let Some(stand) = self.gpu.stand_of(queue) {
            self.stands.fetch_add(1, Ordering::Relaxed);
            let text = format!("a copy stands still: {}", stand.text);
            self.gpu.tell(&FromProgram::Stands { fence: stand.fence, text: &text }.encode());
        }
    }

    pub fn note(&self, text: String) {
        self.note_of(text.clone(), &text);
    }

    /// A line with numbers in it that may be others each time, of which the first is enough.
    pub fn note_of(&self, what: String, text: &str) {
        let mut said = self.said.lock().unwrap_or_else(|e| e.into_inner());
        if said.len() < MOST_NOTES && said.insert(what) {
            self.gpu.tell(&FromProgram::Note(text).encode());
        }
    }
}
