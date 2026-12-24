// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! One serial handshake per connection. Never replay a launch after a helper restart.
use super::{GuestMessage, cells, layout};
use std::io;
use std::time::{Duration, Instant};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Phase {
    Waiting,
    Starting,
    Running,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Notice {
    Waiting,
    SignIn,
    Starting,
    Connected,
    Silent,
    Paused,
}

impl Notice {
    pub fn text(self) -> Option<&'static str> {
        match self {
            Self::Waiting => Some("Waiting for Windows. Choose Show Screen if you need to sign in."),
            Self::SignIn => Some(
                "No reply yet. Choose Show Screen, sign in to Windows and open GuesthouseOsmose.exe. You can copy it from Osmose in Guesthouse.",
            ),
            Self::Starting => Some("The Osmose helper is connected. Waiting for the Windows session…"),
            Self::Connected => None,
            Self::Silent => Some(
                "The Osmose helper stopped responding. Input is paused until it replies. Choose Show Screen to return to Windows.",
            ),
            Self::Paused => Some(
                "Windows is paused. Open a program in Guesthouse or the Dock menu to continue, or choose Show Screen.",
            ),
        }
    }

    pub fn suspended(self) -> bool {
        matches!(self, Self::Paused | Self::Silent)
    }
}

pub(super) struct Connection {
    pub phase: Phase,
    pub notice: Notice,
    last_reply: Instant,
    last_ping: Instant,
}

impl Connection {
    pub fn new(now: Instant) -> Self {
        Self { phase: Phase::Waiting, notice: Notice::Waiting, last_reply: now, last_ping: now }
    }

    // None means the helper is ready for "begin".
    pub fn receive(&mut self, line: &str, now: Instant) -> io::Result<Option<GuestMessage>> {
        if line == "ready" {
            if self.phase != Phase::Waiting {
                return Err(io::ErrorKind::ConnectionReset.into());
            }
            self.phase = Phase::Starting;
            self.last_reply = now;
            return Ok(None);
        }
        let msg =
            cells::parse_guest_line(line, cells::MOST_LINE_BYTES).map_err(|_| io::ErrorKind::InvalidData)?;
        match (&msg, self.phase) {
            (GuestMessage::Hello(h), Phase::Starting)
                if layout::screen(h.screen) && !h.session.is_empty() && h.session.len() <= 128 =>
            {
                self.phase = Phase::Running;
                self.last_ping = now;
            }
            (GuestMessage::Hello(_), Phase::Running) => return Err(io::ErrorKind::ConnectionReset.into()),
            (GuestMessage::Other(kind), Phase::Running) if kind != "pong" => return Ok(Some(msg)),
            (_, Phase::Running) => {}
            _ => return Err(io::ErrorKind::InvalidData.into()),
        }
        self.last_reply = now;
        Ok(Some(msg))
    }

    pub fn tick(&mut self, now: Instant, paused: bool) -> io::Result<Option<Notice>> {
        if paused || self.notice == Notice::Paused {
            // The serial device and the helper both stop with the VM.
            self.last_reply = now;
        }
        let elapsed = now.saturating_duration_since(self.last_reply).as_secs();
        let limit = if self.phase == Phase::Waiting { 75 } else { 12 };
        if elapsed >= limit {
            return Err(io::ErrorKind::TimedOut.into());
        }
        let notice = match self.phase {
            _ if paused => Notice::Paused,
            Phase::Waiting if elapsed >= 5 => Notice::SignIn,
            Phase::Waiting => Notice::Waiting,
            Phase::Starting => Notice::Starting,
            Phase::Running if elapsed >= 5 => Notice::Silent,
            Phase::Running => Notice::Connected,
        };
        if notice == self.notice {
            return Ok(None);
        }
        self.notice = notice;
        Ok(Some(notice))
    }

    pub fn ping_due(&mut self, now: Instant) -> bool {
        if self.phase == Phase::Running
            && self.notice != Notice::Paused
            && now.saturating_duration_since(self.last_ping) >= Duration::from_secs(2)
        {
            self.last_ping = now;
            return true;
        }
        false
    }

    pub fn failure(&self, kind: io::ErrorKind) -> &'static str {
        match kind {
            io::ErrorKind::InvalidData => {
                "Osmose could not display these windows. Close unused windows and try opening the program again."
            }
            io::ErrorKind::TimedOut if self.phase == Phase::Waiting => {
                "No Osmose helper answered. Sign in to Windows and open GuesthouseOsmose.exe, then open the program again in Guesthouse."
            }
            io::ErrorKind::TimedOut => {
                "The Osmose helper stopped responding. Check Windows and reopen the program in Guesthouse."
            }
            io::ErrorKind::QuotaExceeded => {
                "Windows opened and closed windows faster than Osmose can show them. Choose Show Screen to check Windows."
            }
            io::ErrorKind::WouldBlock => {
                "Windows has too many requests waiting. Check the Windows desktop before trying again."
            }
            _ => {
                "The Osmose helper disconnected. Check that one copy of GuesthouseOsmose.exe is running in Windows, then reopen the program."
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const HELLO: &str = r#"{"t":"hello","v":1,"session":"one","screen":{"w":1920,"h":1080},"scale":150}"#;
    const PONG: &str = r#"{"t":"pong"}"#;
    fn running(now: Instant) -> Connection {
        let mut c = Connection::new(now);
        assert!(c.receive("ready", now).unwrap().is_none());
        assert_eq!(c.tick(now, false).unwrap(), Some(Notice::Starting));
        assert!(matches!(c.receive(HELLO, now), Ok(Some(GuestMessage::Hello(_)))));
        assert_eq!(c.tick(now, false).unwrap(), Some(Notice::Connected));
        c
    }

    #[test]
    fn app_windows_waiting_for_sign_in_is_distinct_from_a_silent_helper() {
        let t = Instant::now();
        let mut c = Connection::new(t);
        assert_eq!(c.tick(t + Duration::from_secs(5), false).unwrap(), Some(Notice::SignIn));
        assert!(c.tick(t + Duration::from_secs(74), false).unwrap().is_none());
        assert!(c.tick(t + Duration::from_secs(75), false).is_err());
        let mut c = running(t);
        let late = t + Duration::from_secs(5);
        assert_eq!(c.tick(late, false).unwrap(), Some(Notice::Silent));
        c.receive(PONG, late).unwrap();
        assert_eq!(c.tick(late, false).unwrap(), Some(Notice::Connected));
        c.receive(r#"{"t":"unknown"}"#, late + Duration::from_secs(10)).unwrap();
        assert!(c.tick(late + Duration::from_secs(12), false).is_err());
    }

    #[test]
    fn app_windows_pause_suspends_pings_and_resume_gives_a_new_reply_deadline() {
        let t = Instant::now();
        let mut c = running(t);
        assert_eq!(c.tick(t, true).unwrap(), Some(Notice::Paused));
        let later = t + Duration::from_secs(90);
        assert!(!c.ping_due(later));
        assert_eq!(c.tick(later, false).unwrap(), Some(Notice::Connected));
        assert!(c.ping_due(later));
        assert!(!c.ping_due(later));
        assert!(c.tick(later + Duration::from_secs(12), false).is_err());
    }

    #[test]
    fn app_windows_requires_one_greeting_per_connection() {
        let t = Instant::now();
        assert!(Connection::new(t).receive(HELLO, t).is_err());
        let mut c = Connection::new(t);
        c.receive("ready", t).unwrap();
        assert!(c.receive(PONG, t).is_err());
        assert!(c.tick(t + Duration::from_secs(12), false).is_err());
        for line in ["ready", HELLO] {
            assert!(
                matches!(running(t).receive(line,t), Err(e) if e.kind() == io::ErrorKind::ConnectionReset)
            );
        }
    }
}
