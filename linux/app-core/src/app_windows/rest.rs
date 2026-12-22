//! A machine that came up only because one of its programs was opened goes back to rest when the last
//! of their windows has closed: it is paused, so it costs no processor time, and the next click on a
//! program has it back at once. The viewer sees the windows go (`guesthouse-screen --app-windows`);
//! this is what it asks here: whether this machine is one to rest, and the lock that keeps a pause
//! out of the middle of an opening.
//!
//! - [`NOTE_FILE`] in the slot's notes says the machine was started or continued for a program. The
//!   opening writes it once the machine runs. A start or a continue of the user's own takes it away,
//!   and so does its screen being opened: such a machine is theirs, and stays as they left it.
//! - The setting for closing a screen (`on-close`) counts here too when it isn't left at its default:
//!   `keep` never rests a machine, and `pause` and `shutdown` do their part whoever started it.
//! - An opening holds [`LOCK_FILE`] shared for as long as it takes, and its time is on the file. The
//!   viewer takes it alone before it pauses, so an opening either finds the machine running and keeps
//!   it so, or waits for the pause to be done and continues it.

use crate::context::{Context, make_private_folder};
use crate::machine::Machine;
use crate::pause::{OnClose, read_settings, refusal};
use guesthouse_daemon::slot::Slot;
use rustix::fs::{FlockOperation, flock};
use std::fs::{self, File, OpenOptions};
use std::io;
use std::os::unix::fs::OpenOptionsExt;
use std::path::PathBuf;
use std::time::{Duration, Instant, SystemTime};

/// Holds the machine's id, as a slot is any machine's.
pub const NOTE_FILE: &str = "guesthouse-for-apps";
const LOCK_FILE: &str = "app-opening.lock";
const PRIVATE: u32 = 0o600;
/// How long an opening waits for a pause that is being made. A pause takes a third of a second.
const PAUSE_WAIT: Duration = Duration::from_secs(30);
const LOOK: Duration = Duration::from_millis(50);

/// What becomes of the machine once its last app window has closed and it is quiet.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum After {
    /// It runs on.
    Nothing,
    Pause,
    Shutdown,
}

fn note_file(context: &Context, slot: Option<Slot>) -> PathBuf {
    context.notes_folder(slot).join(NOTE_FILE)
}

/// Notes that the machine in this slot runs because a program of it was opened.
pub fn note(context: &Context, machine: &Machine, slot: Slot) -> io::Result<()> {
    make_private_folder(&context.notes_folder(Some(slot)))?;
    fs::write(note_file(context, Some(slot)), &machine.id)
}

/// Whether the machine in this slot runs because a program of it was opened.
pub fn noted(context: &Context, machine: &Machine, slot: Slot) -> bool {
    fs::read_to_string(note_file(context, Some(slot))).is_ok_and(|noted| noted.trim() == machine.id)
}

/// Takes the note away from this slot, or from this process's own: the machine is the user's to end.
pub fn forget(context: &Context, slot: Option<Slot>) {
    let _ = fs::remove_file(note_file(context, slot));
}

/// What closing the last app window means for this machine.
pub fn after_last_window(context: &Context, machine: &Machine, slot: Slot) -> After {
    if machine.installing {
        return After::Nothing;
    }
    let wanted = match read_settings(context, machine).on_close {
        OnClose::Keep => After::Nothing,
        OnClose::Pause => After::Pause,
        OnClose::Shutdown => After::Shutdown,
        OnClose::Default if noted(context, machine, slot) => After::Pause,
        OnClose::Default => After::Nothing,
    };
    // A machine that can't be paused runs on, as it always has.
    if wanted == After::Pause && refusal(context, machine).is_some() { After::Nothing } else { wanted }
}

/// Held for as long as a program is being opened, or a machine is being put to rest.
#[derive(Debug)]
pub struct Held(File);

impl Held {
    /// Puts the time on the file: the last a program was opened.
    fn stamp(&self) {
        let _ = self.0.set_modified(SystemTime::now());
    }
}

impl Drop for Held {
    /// The end of an opening counts too: a program's window comes a moment after it.
    fn drop(&mut self) {
        self.stamp();
        let_go(&self.0);
    }
}

/// Closing the file is not enough: a program that another thread starts at that moment has a copy of it
/// until it has begun, and would hold the lock that long.
fn let_go(file: &File) {
    let _ = flock(file, FlockOperation::Unlock);
}

fn open_lock(context: &Context, slot: Slot) -> io::Result<File> {
    let folder = context.notes_folder(Some(slot));
    make_private_folder(&folder)?;
    OpenOptions::new().create(true).truncate(false).write(true).mode(PRIVATE).open(folder.join(LOCK_FILE))
}

/// Taken by an opening. It waits for a pause that is being made to be done, and then keeps the next
/// one out. `None` when there is no lock to be had, which stops no opening.
pub fn hold_for_opening(context: &Context, slot: Slot) -> Option<Held> {
    let file = open_lock(context, slot).ok()?;
    let until = Instant::now() + PAUSE_WAIT;
    while flock(&file, FlockOperation::NonBlockingLockShared).is_err() {
        if Instant::now() >= until {
            return None;
        }
        context.clock.sleep(LOOK);
    }
    let held = Held(file);
    held.stamp();
    Some(held)
}

/// How long ago a program was last opened in this slot's machine. `None` when none has been.
pub fn since_opening(context: &Context, slot: Slot) -> Option<Duration> {
    let at = fs::metadata(context.notes_folder(Some(slot)).join(LOCK_FILE)).ok()?.modified().ok()?;
    Some(SystemTime::now().duration_since(at).unwrap_or_default())
}

/// Held while a machine is put to rest, so that no opening finds it half way there.
#[derive(Debug)]
pub struct Resting(File);

impl Drop for Resting {
    fn drop(&mut self) {
        let_go(&self.0);
    }
}

/// Taken before a machine is put to rest: `None` while a program is being opened.
pub fn hold_for_rest(context: &Context, slot: Slot) -> Option<Resting> {
    let file = open_lock(context, slot).ok()?;
    flock(&file, FlockOperation::NonBlockingLockExclusive).ok()?;
    Some(Resting(file))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pause::{PauseSettings, write_settings};
    use crate::slots;
    use crate::testing::{Scratch, scratch_context};

    fn set(context: &Context, machine: &Machine, on_close: OnClose) {
        write_settings(context, machine, &PauseSettings { on_close, ..PauseSettings::default() }).unwrap();
    }

    fn plain(context: &Context) -> Machine {
        let mut machine = Machine::new("work", "Office PC", "/d", "/v");
        machine.kind = crate::machine::Kind::Plain;
        fs::create_dir_all(machine.folder(context)).unwrap();
        machine
    }

    #[test]
    fn only_a_machine_that_came_up_for_a_program_rests_by_itself() {
        let scratch = Scratch::new();
        let context = scratch_context(&scratch);
        let (machine, slot) = (plain(&context), slots::first());
        assert_eq!(after_last_window(&context, &machine, slot), After::Nothing, "the user started it");
        note(&context, &machine, slot).unwrap();
        assert_eq!(after_last_window(&context, &machine, slot), After::Pause);
        let other = Machine::new("other", "Other", "/d", "/v");
        assert_eq!(after_last_window(&context, &other, slot), After::Nothing, "the note is another's");
        forget(&context, Some(slot));
        assert_eq!(after_last_window(&context, &machine, slot), After::Nothing);
    }

    #[test]
    fn the_setting_for_closing_counts_whoever_started_the_machine() {
        let scratch = Scratch::new();
        let context = scratch_context(&scratch);
        let (machine, slot) = (plain(&context), slots::first());
        set(&context, &machine, OnClose::Pause);
        assert_eq!(after_last_window(&context, &machine, slot), After::Pause);
        set(&context, &machine, OnClose::Shutdown);
        assert_eq!(after_last_window(&context, &machine, slot), After::Shutdown);
        note(&context, &machine, slot).unwrap();
        set(&context, &machine, OnClose::Keep);
        assert_eq!(after_last_window(&context, &machine, slot), After::Nothing);
    }

    #[test]
    fn a_machine_that_cannot_be_paused_runs_on() {
        let scratch = Scratch::new();
        let context = scratch_context(&scratch);
        let (mut machine, slot) = (plain(&context), slots::first());
        note(&context, &machine, slot).unwrap();
        machine.installing = true;
        assert_eq!(after_last_window(&context, &machine, slot), After::Nothing);
    }

    #[test]
    fn an_opening_keeps_a_rest_out_and_leaves_its_time() {
        let scratch = Scratch::new();
        let context = scratch_context(&scratch);
        let slot = slots::first();
        assert_eq!(since_opening(&context, slot), None);
        let one = hold_for_opening(&context, slot).expect("nothing holds it");
        let two = hold_for_opening(&context, slot).expect("two programs can be opened at once");
        assert!(hold_for_rest(&context, slot).is_none());
        drop(one);
        assert!(hold_for_rest(&context, slot).is_none(), "one is still being opened");
        drop(two);
        assert!(hold_for_rest(&context, slot).is_some());
        assert!(since_opening(&context, slot).unwrap() < Duration::from_secs(5));
    }

    #[test]
    fn an_opening_waits_for_a_rest_that_is_being_made() {
        let scratch = Scratch::new();
        let context = scratch_context(&scratch);
        let slot = slots::first();
        let resting = hold_for_rest(&context, slot).unwrap();
        let waiting = {
            let context = context.clone();
            std::thread::spawn(move || hold_for_opening(&context, slot).is_some())
        };
        std::thread::sleep(Duration::from_millis(120));
        assert!(!waiting.is_finished(), "the pause is not done yet");
        drop(resting);
        assert!(waiting.join().unwrap());
    }
}
