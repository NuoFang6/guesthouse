//! The way to the screen helper in a Windows guest on Guesthouse's own VMM, for the clipboard that an MCP client sets.
//! The service calls the guest, and this viewer has a pipe to it for the texts and one on which it says what became of
//! them ([`HelperSays`]).

use std::fs::File;
use std::io::{Read, Write};
use std::os::windows::io::{FromRawHandle, OwnedHandle};
use std::sync::mpsc::{Receiver, RecvTimeoutError, channel};
use std::thread;
use std::time::{Duration, Instant};

use guesthouse_frames_core::wire::Packet;
use guesthouse_hcs::hvsock::handoff::HelperSays;

/// How long a text waits for the helper, which the service calls as this viewer starts, and then for its answer.
const PATIENCE: Duration = Duration::from_secs(5);

pub struct ToHelper {
    texts: File,
    says: Receiver<HelperSays>,
    is_there: bool,
    /// The last text has no answer yet. The service reads the next one only after that.
    waits: bool,
    /// The last text that there was an answer for went to the guest.
    is_passed: bool,
}

impl ToHelper {
    /// Takes the two handles that the service put into this process.
    ///
    /// # Safety
    /// They have to be this process's for nothing but this, and may be taken only once.
    pub unsafe fn from_handles(handles: [u64; 2]) -> std::io::Result<Self> {
        // SAFETY: as the caller says.
        let [mut says, texts] =
            handles.map(|handle| File::from(unsafe { OwnedHandle::from_raw_handle(handle as _) }));
        let (sender, heard) = channel();
        // It ends with the service's end of the pipe, which goes soon after this one's other pipe.
        thread::Builder::new().name("helper answers".into()).spawn(move || {
            let mut said = [0];
            while says.read_exact(&mut said).is_ok() {
                let Some(said) = HelperSays::of(said[0]) else { return };
                if sender.send(said).is_err() {
                    return;
                }
            }
        })?;
        Ok(Self { texts, says: heard, is_there: false, waits: false, is_passed: false })
    }

    /// Takes in what the service has said, and waits until `end` for `what` it's to say.
    fn hears(&mut self, end: Instant, what: impl Fn(&Self) -> bool) -> Result<bool, String> {
        while !what(self) {
            match self.says.recv_timeout(end.saturating_duration_since(Instant::now())) {
                Ok(HelperSays::There) => self.is_there = true,
                Ok(HelperSays::Gone) => self.is_there = false,
                Ok(HelperSays::Passed) => (self.waits, self.is_passed) = (false, true),
                Ok(HelperSays::NotPassed) => (self.waits, self.is_passed) = (false, false),
                Err(RecvTimeoutError::Timeout) => return Ok(false),
                Err(RecvTimeoutError::Disconnected) => {
                    return Err("Guesthouse's service has ended the way to the guest".into());
                }
            }
        }
        Ok(true)
    }

    /// Whether the helper answers, by what the service has said until now.
    pub fn is_there(&mut self) -> bool {
        let _ = self.hears(Instant::now(), |_| false);
        self.is_there
    }

    /// Sends `text` to the helper, which puts it on the guest's clipboard. Neither says whether it did, only the
    /// service whether it was sent.
    pub fn set_clipboard(&mut self, text: String) -> Result<(), String> {
        let _ = self.is_there();
        let end = Instant::now() + PATIENCE;
        if !self.hears(end, |way| !way.waits)? {
            return Err("the guest hasn't taken the last text yet".into());
        }
        if !self.hears(end, |way| way.is_there)? {
            return Err(
                "Guesthouse's screen helper in the guest doesn't answer. It's there once Windows has \
                        started"
                    .into(),
            );
        }
        let failed = |error: std::io::Error| format!("the way to the guest: {error}");
        self.texts.write_all(&Packet::Clipboard(text).encode()).map_err(failed)?;
        self.waits = true;
        if !self.hears(Instant::now() + PATIENCE, |way| !way.waits)? {
            return Err("the guest hasn't taken the text yet. It may still get it".into());
        }
        if self.is_passed {
            Ok(())
        } else {
            Err("the guest's screen helper went before it had the text".into())
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use guesthouse_frames_core::wire::Reassembly;
    use std::io::{PipeReader, PipeWriter, pipe};
    use std::os::windows::io::IntoRawHandle;

    /// The viewer's side, and the service's ends of the pipes.
    pub(crate) fn made() -> (ToHelper, PipeWriter, PipeReader) {
        let ((says, tells), (texts, writes)) = (pipe().unwrap(), pipe().unwrap());
        let handles = [says.into_raw_handle() as u64, writes.into_raw_handle() as u64];
        // SAFETY: nothing else has them any more.
        (unsafe { ToHelper::from_handles(handles) }.unwrap(), tells, texts)
    }

    fn next(texts: &mut PipeReader) -> Packet {
        let (mut incoming, mut bytes) = (Reassembly::default(), [0; 4096]);
        loop {
            if let Some(packet) = incoming.take().unwrap() {
                return packet;
            }
            let read = texts.read(&mut bytes).unwrap();
            assert_ne!(read, 0);
            incoming.feed(&bytes[..read]);
        }
    }

    #[test]
    fn a_text_is_set_once_it_is_passed_on_and_not_before() {
        let (mut way, mut tells, mut texts) = made();
        assert!(!way.is_there());
        let service = thread::spawn(move || {
            tells.write_all(&[HelperSays::There as u8]).unwrap();
            for answers in [[HelperSays::Passed].as_slice(), &[HelperSays::Gone, HelperSays::NotPassed]] {
                assert_eq!(next(&mut texts), Packet::Clipboard("zażółć".repeat(20_000)));
                tells.write_all(&answers.iter().map(|said| *said as u8).collect::<Vec<_>>()).unwrap();
            }
        });
        assert_eq!(way.set_clipboard("zażółć".repeat(20_000)), Ok(()));
        assert!(way.is_there());
        assert!(way.set_clipboard("zażółć".repeat(20_000)).is_err());
        assert!(!way.is_there());
        service.join().unwrap();
        assert!(way.set_clipboard("nobody is there".into()).unwrap_err().contains("service"));
    }

    #[test]
    fn a_guest_that_does_not_answer_is_waited_for_only_so_long() {
        let (mut way, mut tells, mut texts) = made();
        assert!(way.set_clipboard("early".into()).unwrap_err().contains("doesn't answer"));
        tells.write_all(&[HelperSays::There as u8]).unwrap();
        assert!(way.set_clipboard("first".into()).unwrap_err().contains("hasn't taken the text"));
        // The service still has that one to pass on, so no other is written.
        assert!(way.set_clipboard("second".into()).unwrap_err().contains("last text"));
        assert_eq!(next(&mut texts), Packet::Clipboard("first".into()));
        tells.write_all(&[HelperSays::Passed as u8]).unwrap();
        drop(tells);
        assert!(way.set_clipboard("third".into()).unwrap_err().contains("service"));
    }
}
