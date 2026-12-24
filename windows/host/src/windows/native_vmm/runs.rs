//! One run of a machine, however many VMMs it takes, for a window that stays through all of them.

use super::{Reach, Running, Vmm};
use std::sync::{Arc, Weak};

/// How it is with a run of a machine.
#[derive(Debug, Clone)]
pub enum Now {
    Runs(Box<Reach>),
    /// It's about to have a VMM: it starts, or its guest restarts and needs a new one.
    Waits,
    /// It's over.
    Gone,
}

/// One run of a machine, from its start until it stops, with however many VMMs its guest's restarts take. The next
/// start of the machine is another one.
#[derive(Clone)]
pub struct Run {
    name: String,
    vmm: Weak<Vmm>,
}

impl Running {
    /// The run that the machine called `name` is in, if it runs here now.
    pub fn run(&self, name: &str) -> Option<Run> {
        self.all().get(name).map(|vmm| Run { name: name.to_owned(), vmm: Arc::downgrade(vmm) })
    }

    /// How it is with `run`. It's gone once it's over, whatever runs under its name then.
    pub fn now(&self, run: &Run) -> Now {
        match self.all().get(&run.name) {
            Some(vmm) if Weak::ptr_eq(&run.vmm, &Arc::downgrade(vmm)) => {
                vmm.reach().clone().map_or(Now::Waits, |reach| Now::Runs(Box::new(reach)))
            }
            _ => Now::Gone,
        }
    }
}
