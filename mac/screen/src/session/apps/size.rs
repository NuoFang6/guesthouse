// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
use super::*;

/// How long the agent may take to give an ended viewer's size back before this one has its turn.
pub(super) const SIZE_TURN: Duration = Duration::from_secs(8);

#[derive(Clone, Copy)]
pub(super) enum SizeChange {
    Large,
    Back,
}

// The graphics process may take seconds to answer, so not on the controller's thread. One thread
// for all changes: the one asked for last has to be the one that stays. Without an answer the
// windows share the desktop there is.
pub(super) struct DesktopSize(mpsc::Sender<(SizeChange, mpsc::Sender<()>)>);

impl DesktopSize {
    pub(super) fn new(id: String, run: PathBuf) -> Self {
        let (tx, rx) = mpsc::channel::<(SizeChange, mpsc::Sender<()>)>();
        thread::spawn(move || {
            let mut room = None;
            while let Ok((change, done)) = rx.recv() {
                let machine = store::default_folder()
                    .ok_or_else(|| "no machines folder".to_owned())
                    .and_then(|machines| store::find(&machines, &id));
                if let Err(e) = change_size(machine, &run, change, &mut room) {
                    eprintln!("guesthouse-screen: Osmose could not change the desktop's size: {e}");
                }
                let _ = done.send(());
            }
        });
        Self(tx)
    }

    pub(super) fn set(&self, change: SizeChange) -> mpsc::Receiver<()> {
        let (done, applied) = mpsc::channel();
        let _ = self.0.send((change, done));
        applied
    }
}

/// `room` is held while Windows has the large screen. Without an answer to `Back` it is let go
/// all the same, and the agent tries on.
pub(super) fn change_size(
    machine: Result<store::Machine, String>,
    run: &Path,
    change: SizeChange,
    room: &mut Option<Room>,
) -> Result<(), String> {
    match change {
        SizeChange::Large => {
            if room.is_none() {
                *room = Room::take(run, SIZE_TURN).map_err(|e| e.to_string())?;
            }
            let Some(room) = room else { return Err("another process has it".into()) };
            room.make_large(&machine?).map(drop)
        }
        SizeChange::Back => room.take().map_or(Ok(()), |room| room.put_back(&machine?).map(drop)),
    }
}
