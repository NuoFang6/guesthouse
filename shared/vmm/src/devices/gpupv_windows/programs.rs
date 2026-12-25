// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! The guest's programs. Finds out whom a message is from and passes it on to that program's process. The few
//! that are about the programs themselves, or about what they share, are answered here.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use guesthouse_gpupv::ProgramId;
use guesthouse_gpupv::program::refusal;
use guesthouse_gpupv::starter::MOST_PROGRAMS;
use guesthouse_messages::adapter::SetIoSpace;
use guesthouse_messages::allocation::{OpenResource, SetGuestPageList};
use guesthouse_messages::sync::{SignalFence, SignalSharedFence, first_handle, opened_sync_object};
use guesthouse_messages::{Command, MessageHeader, Status, strip_extended_header};

use super::channel::{Listener, Reply};
use super::program::{Common, Message, Program};
use super::starts::MOST_WAITING;
use crate::hypervisor::whp::LostMemory;

/// The number of the guest's first program, and how far apart they are.
const FIRST: u32 = 0x4000_0100;
const STEP: u32 = 0x40;
/// Programs that the guest's kernel says are there. Most never use the card.
const MOST_KNOWN: usize = 4096;

#[derive(Default)]
struct Table {
    /// How many there ever were.
    count: u32,
    /// Those that run, by their number.
    known: BTreeMap<ProgramId, Known>,
    /// Those that are on their way out.
    leaving: Vec<Arc<Program>>,
}

/// One that runs in the guest.
#[derive(Default)]
struct Known {
    is_32_bit: bool,
    /// Its process here, if it has used the card.
    program: Option<Arc<Program>>,
}

/// Whether the guest says that a new program is a 32-bit one. It decides which of the driver's files it's told of, and
/// nothing else.
fn is_32_bit(message: &[u8]) -> bool {
    const FLAGS: usize = 0x232;
    const IS_32_BIT: u8 = 4;
    message.get(FLAGS).is_some_and(|flags| flags & IS_32_BIT != 0)
}

pub struct Programs {
    common: Arc<Common>,
    /// What the guest wrote on the card says whether it's Linux.
    is_linux: Box<dyn Fn() -> bool + Send + Sync>,
    table: Mutex<Table>,
}

impl Programs {
    pub fn new(common: Arc<Common>, is_linux: Box<dyn Fn() -> bool + Send + Sync>) -> Self {
        Self { common, is_linux, table: Mutex::default() }
    }

    fn table(&self) -> MutexGuard<'_, Table> {
        self.table.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// A number for a new program, or 0.
    fn create(&self, is_32_bit: bool) -> u32 {
        let mut table = self.table();
        if self.common.brake.is_on() {
            return 0;
        }
        let number = table.count.checked_mul(STEP).and_then(|after| FIRST.checked_add(after));
        let Some(number) = number.filter(|_| table.known.len() < MOST_KNOWN) else { return 0 };
        table.count += 1;
        table.known.insert(ProgramId(number), Known { is_32_bit, program: None });
        number
    }

    /// The program's process, which is started if it has none.
    fn process_of(&self, id: ProgramId) -> Result<Arc<Program>, Status> {
        let mut table = self.table();
        // Asked with the table locked, so that whoever ends all programs finds each one that got past here.
        if self.common.brake.is_on() {
            return Err(Status::UNSUCCESSFUL);
        }
        table.leaving.retain(|program| !program.has_ended());
        // The guest's kernel is there without saying so.
        if id == ProgramId::KERNEL {
            table.known.entry(id).or_default();
        }
        let &Known { is_32_bit, ref program } = table.known.get(&id).ok_or(Status::INVALID_PARAMETER)?;
        if let Some(program) = program {
            return Ok(Arc::clone(program));
        }
        if table.known.values().filter(|known| known.program.is_some()).count() + table.leaving.len()
            >= MOST_PROGRAMS as usize
        {
            return Err(Status::NO_MEMORY);
        }
        let Some(place) = self.common.starts.place() else {
            self.common
                .log
                .say(id, format_args!("it isn't started, as {MOST_WAITING} programs wait for that already"));
            return Err(Status::NO_MEMORY);
        };
        // One with the same number, and all of an earlier kernel of the guest's: numbers of what is shared begin anew
        // with this one, and nothing of the last may be left then.
        let is_before = |program: &&Arc<Program>| program.id() == id || program.is_forgotten();
        let before = table.leaving.iter().filter(is_before).cloned().collect();
        let program =
            Program::start(Arc::clone(&self.common), id, is_32_bit, before, place).map_err(|e| {
                self.common.log.say(id, format_args!("it can't have a thread: {e}"));
                Status::NO_MEMORY
            })?;
        table.known.insert(id, Known { is_32_bit, program: Some(Arc::clone(&program)) });
        Ok(program)
    }

    fn destroy(&self, id: ProgramId, message: Message) {
        let mut table = self.table();
        // The guest's kernel ends only with the channel.
        let known = if id == ProgramId::KERNEL { None } else { table.known.remove(&id) };
        let Some(program) = known.and_then(|known| known.program) else {
            if id != ProgramId::KERNEL {
                // It has lost the card before.
                self.common.window.hide_all_of(id);
                table
                    .leaving
                    .iter()
                    .filter(|program| program.id() == id)
                    .for_each(|program| program.give_up_places());
            }
            return message.reply.send(status(Status::SUCCESS));
        };
        table.leaving.push(Arc::clone(&program));
        drop(table);
        program.end(message);
    }

    /// Whether any program uses the card.
    pub fn has_any(&self) -> bool {
        self.table().known.values().any(|known| known.program.is_some())
    }

    /// The message with the numbers of the pages in it that the guest's list has. The list may have come over either
    /// of the card's channels, and no other device's is looked at.
    fn with_pages(&self, message: &[u8], reply: &Reply) -> Option<Vec<u8>> {
        let list = SetGuestPageList::parse(message).ok()?.list;
        let pages = reply.lent_pages(list).or_else(|| self.common.notices.lent_pages(list))?;
        SetGuestPageList::with_pages(message, &pages).ok()
    }

    /// For a message of the guest's kernel that is there now.
    #[cfg(test)]
    pub fn reply_to_the_kernel(&self) -> Reply {
        Reply::over(&self.common.notices)
    }

    /// Ends all programs, and doesn't wait for that.
    pub fn end_all(&self) {
        let mut table = self.table();
        let running = std::mem::take(&mut table.known).into_values().filter_map(|known| known.program);
        table.leaving.extend(running);
        // Those that the guest has ended too. They may be waiting for something of the guest's.
        table.leaving.iter().for_each(|program| program.stop());
    }

    /// Ends all programs of a guest's kernel that is gone, or has lost the card, with the names of what they share.
    pub fn end_with_names(&self) {
        self.end_all();
        self.table().leaving.iter().for_each(|program| program.forget());
        self.common.shares.end_names(None);
    }

    /// Ends all programs and waits until nothing of them is left. An error says that one is still there, and may
    /// still use what the guest gave it.
    pub fn wait_at_rest(&self, until: Instant) -> Result<(), String> {
        self.end_all();
        let leaving = self.table().leaving.clone();
        let left = leaving.iter().filter(|program| !program.wait(Some(until))).count();
        if left > 0 {
            return Err(format!("{left} of the guest's programs can't be taken off the graphics card"));
        }
        if !self.common.window.give_up_lost() {
            return Err("memory where the guest's programs had theirs can't be taken from the guest".into());
        }
        self.table().leaving.retain(|program| !program.has_ended());
        self.common.shares.clear();
        Ok(())
    }

    /// Windows' number of a program's process, for a test to end it by.
    #[cfg(test)]
    pub fn process_number(&self, id: ProgramId) -> Option<u32> {
        let number = self.table().known.get(&id)?.program.as_ref()?.process();
        (number != 0).then_some(number)
    }

    pub fn common(&self) -> &Common {
        &self.common
    }

    #[cfg(test)]
    pub fn shared(&self) -> Arc<Common> {
        Arc::clone(&self.common)
    }
}

fn status(status: Status) -> Vec<u8> {
    status.0.to_le_bytes().to_vec()
}

/// The number of something shared that a message names. If it makes no sense, the program's process says so.
fn named(command: Command, message: &[u8]) -> Option<u32> {
    match command {
        Command::OpenResource => OpenResource::parse(message).ok().map(|ask| ask.shared),
        Command::OpenSyncObject => opened_sync_object(message).ok(),
        Command::SignalSharedFence => SignalSharedFence::parse(message).ok().map(|ask| ask.handle),
        Command::SignalFence => SignalFence::parse(message).ok().map(|ask| ask.handle),
        _ => None,
    }
}

impl Listener for Programs {
    fn message(&self, bytes: Vec<u8>, reply: Reply) {
        let bytes = strip_extended_header(&bytes).to_vec();
        let Some(header) = MessageHeader::parse(&bytes) else {
            return reply.send(status(Status::NOT_SUPPORTED));
        };
        let (id, command) = (ProgramId(header.process), header.command);
        let bytes = if command == Command::SetGuestPageList {
            let Some(whole) = self.with_pages(&bytes, &reply) else {
                self.common.log.say(id, "a list of the guest's pages that it hasn't lent the card");
                return reply.send(status(Status::INVALID_PARAMETER));
            };
            whole
        } else {
            bytes
        };
        match command {
            Command::SetIoSpace => {
                // The kernel may be gone since this was read. Its place would then be taken for good, as what frees it
                // comes with the end of that kernel, and is over.
                let place = |space: SetIoSpace| {
                    let place = || self.common.window.place(space.start, space.length);
                    reply.while_open(&self.common.notices, place).unwrap_or(false)
                };
                let placed = SetIoSpace::parse(&bytes).is_ok_and(place);
                if !placed {
                    self.common.log.say(id, "the guest's place for graphics memory can't be used");
                }
                reply.send(status(if placed { Status::SUCCESS } else { Status::INVALID_PARAMETER }));
            }
            // The number alone. Nothing is no number.
            Command::CreateProcess => reply.send(self.create(is_32_bit(&bytes)).to_le_bytes().to_vec()),
            Command::DestroyProcess => {
                self.destroy(id, Message { command, bytes, linux: false, names: None, reply });
            }
            Command::DestroySharedObject => {
                if let Ok(number) = first_handle(&bytes) {
                    self.common.shares.end_name(number);
                }
                reply.send(status(Status::SUCCESS));
            }
            _ => match self.process_of(id) {
                Ok(program) => {
                    let names = named(command, &bytes);
                    program.ask(Message { command, bytes, linux: (self.is_linux)(), names, reply });
                }
                Err(why) => reply.send(refusal(command, &bytes, why)),
            },
        }
    }

    fn closed(&self) {
        self.end_with_names();
        // First those that have still to lose their places, and then all that is lost already.
        self.table().leaving.iter().for_each(|program| program.give_up_places());
        self.common.window.give_up_lost();
    }
}

impl LostMemory for Programs {
    fn fill_in(&self, at: u64) -> bool {
        self.common.window.fill_in(at)
    }

    fn replace(&self, at: u64) -> Option<Duration> {
        self.common.window.replace(at, Instant::now())
    }
}
