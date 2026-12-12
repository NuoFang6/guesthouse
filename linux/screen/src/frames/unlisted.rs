//! A frame in a format and layout the compositor doesn't list.
//!
//! Since version 4 of `zwp_linux_dmabuf_v1`, asking for a buffer of such a frame is a protocol error, which
//! ends this program, where a listed frame the compositor can't take is only refused. Hyprland on NVIDIA lists
//! the card's tiles and no rows at all, and the daemon's own ring is in rows: the one that carries what a guest
//! puts on the card's output while its display driver isn't up. Seen 2026-12-12: the screen died half a second
//! into a guest's restart.
//!
//! So such a frame is never asked for. It stays unshown for a while, as a ring like that usually gives way to
//! the display driver's within seconds, and only if it stays does the screen fall back to frames it can show.

use std::time::{Duration, Instant};

use guesthouse_frame_socket::Format;

use super::dmabuf_feedback::fourcc_name;
use super::surface_formats::LINEAR;

/// How long unlisted frames may keep coming before the screen falls back. Longer than a guest takes from its
/// first picture on the card's output to its display driver's ring, shorter than anyone waits at a still window.
pub const PATIENCE: Duration = Duration::from_secs(10);

/// What to write in the log, and whether the wait is over.
#[derive(Debug, PartialEq, Eq)]
pub struct Note {
    pub text: String,
    pub gave_up: bool,
    /// The frames were in rows, so asking the daemon for rows next would bring the same again.
    pub rows: bool,
}

#[derive(Debug, Default)]
pub struct Unlisted {
    waiting: Option<(Instant, Format)>,
    said: bool,
}

impl Unlisted {
    /// A frame the compositor lists came, or one that doesn't go through it.
    pub fn listed(&mut self) {
        *self = Self::default();
    }

    /// A frame the compositor doesn't list came.
    pub fn came(&mut self, format: Format, now: Instant) {
        if self.waiting.is_none_or(|(_, waiting)| waiting != format) {
            self.waiting = Some((now, format));
            self.said = false;
        }
    }

    /// Called now and then: what there is to say, once for each thing.
    pub fn settle(&mut self, now: Instant) -> Option<Note> {
        let (since, format) = self.waiting?;
        let rows = format.modifier == LINEAR;
        let what = format!(
            "{} in {}",
            fourcc_name(format.fourcc),
            if rows { "rows".to_owned() } else { format!("layout {:#x}", format.modifier) }
        );
        if now.saturating_duration_since(since) >= PATIENCE {
            self.listed();
            let text = format!("frames: {what} kept coming, which the compositor doesn't list; falling back");
            return Some(Note { text, gave_up: true, rows });
        }
        if self.said {
            return None;
        }
        self.said = true;
        let text = format!("frames: {what} isn't in the compositor's list, so these frames aren't shown yet");
        Some(Note { text, gave_up: false, rows })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ROWS: Format = Format { fourcc: 0x3432_5258, modifier: LINEAR };

    #[test]
    fn a_short_run_of_unlisted_frames_is_said_once_and_forgotten() {
        let start = Instant::now();
        let mut unlisted = Unlisted::default();
        assert_eq!(unlisted.settle(start), None);
        unlisted.came(ROWS, start);
        let note = unlisted.settle(start).expect("said when it starts");
        assert!(!note.gave_up && note.text.contains("XR24 in rows"), "{note:?}");
        unlisted.came(ROWS, start + Duration::from_millis(500));
        assert_eq!(unlisted.settle(start + Duration::from_secs(1)), None, "said once");
        unlisted.listed();
        assert_eq!(unlisted.settle(start + PATIENCE * 2), None, "the display driver's ring took over");
    }

    #[test]
    fn unlisted_frames_that_stay_end_the_wait_and_say_if_they_were_rows() {
        let start = Instant::now();
        let mut unlisted = Unlisted::default();
        unlisted.came(ROWS, start);
        unlisted.settle(start);
        // A still desktop sends one frame and no more: the wait still ends.
        let note = unlisted.settle(start + PATIENCE).expect("the wait is over");
        assert!(note.gave_up && note.rows);
        assert_eq!(unlisted.settle(start + PATIENCE * 2), None, "and starts again only with a new frame");

        let tiles = Format { modifier: 0x0300_0000_0060_6014, ..ROWS };
        unlisted.came(tiles, start);
        let note = unlisted.settle(start + PATIENCE).expect("the wait is over");
        assert!(note.gave_up && !note.rows);
    }

    #[test]
    fn another_format_starts_the_wait_again() {
        let start = Instant::now();
        let mut unlisted = Unlisted::default();
        unlisted.came(ROWS, start);
        unlisted.settle(start);
        let hdr = Format { fourcc: 0x3033_4258, modifier: LINEAR };
        unlisted.came(hdr, start + Duration::from_secs(9));
        let note = unlisted.settle(start + PATIENCE).expect("said for the new one");
        assert!(!note.gave_up && note.text.contains("XB30"), "{note:?}");
    }
}
