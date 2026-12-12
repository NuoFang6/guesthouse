//! Key repeat for a held key. A Wayland compositor sends one press and one release and leaves
//! the repeating to the client (`wl_keyboard.repeat_info`), and the keyboard QEMU gives a guest
//! doesn't repeat by itself, so the screen presses the held key again at the compositor's rate.

use std::time::{Duration, Instant};

/// What a compositor that never says uses: 25 a second after 600 ms.
const DEFAULT_RATE: u32 = 25;
const DEFAULT_DELAY: Duration = Duration::from_millis(600);

/// The key being repeated, and when its next press is due.
pub struct KeyRepeat {
    /// Presses a second. Zero means the compositor asked for no repeat.
    rate: u32,
    delay: Duration,
    held: Option<(u32, Instant)>,
}

impl KeyRepeat {
    pub fn new() -> Self {
        Self { rate: DEFAULT_RATE, delay: DEFAULT_DELAY, held: None }
    }

    /// `wl_keyboard.repeat_info`. A rate of zero or less turns repeat off.
    pub fn set_info(&mut self, rate: i32, delay_ms: i32) {
        self.rate = u32::try_from(rate).unwrap_or(0);
        self.delay = Duration::from_millis(u64::try_from(delay_ms).unwrap_or(0));
        if self.rate == 0 {
            self.held = None;
        }
    }

    /// A key that went to the guest went down. The newest key that repeats is the one repeated;
    /// one that doesn't (a modifier) leaves the key already repeating alone.
    pub fn pressed(&mut self, key: u32, repeats: bool, now: Instant) {
        if repeats && self.rate > 0 {
            self.held = Some((key, now + self.delay));
        }
    }

    pub fn released(&mut self, key: u32) {
        if self.held.is_some_and(|(held, _)| held == key) {
            self.held = None;
        }
    }

    /// Focus left, or the keys were let go for another reason.
    pub fn clear(&mut self) {
        self.held = None;
    }

    /// How long the loop may sleep before the next press is due.
    pub fn wait(&self, now: Instant) -> Option<Duration> {
        self.held.map(|(_, due)| due.saturating_duration_since(now))
    }

    /// The key to press again, when its time has come. One press a call: a loop that fell behind
    /// goes on from now, without a burst to catch up.
    pub fn due(&mut self, now: Instant) -> Option<u32> {
        let (key, due) = self.held?;
        if now < due {
            return None;
        }
        self.held = Some((key, now + Duration::from_secs(1) / self.rate));
        Some(key)
    }
}

impl Default for KeyRepeat {
    fn default() -> Self {
        Self::new()
    }
}

/// Whether a key repeats when there is no keymap to ask: all but the modifiers and locks.
pub fn repeats_without_keymap(evdev: u32) -> bool {
    // Ctrl, Shift, Alt, Super on both sides, then Caps, Num and Scroll Lock.
    !matches!(evdev, 29 | 42 | 54 | 56 | 97 | 100 | 125 | 126 | 58 | 69 | 70)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    #[test]
    fn a_held_key_repeats_after_the_delay_and_then_at_the_rate() {
        let mut repeat = KeyRepeat::new();
        repeat.set_info(20, 500);
        let t0 = Instant::now();
        repeat.pressed(30, true, t0);
        assert_eq!(repeat.wait(t0), Some(ms(500)));
        assert_eq!(repeat.due(t0 + ms(499)), None);
        assert_eq!(repeat.due(t0 + ms(500)), Some(30));
        assert_eq!(repeat.due(t0 + ms(549)), None);
        assert_eq!(repeat.due(t0 + ms(550)), Some(30));
    }

    #[test]
    fn a_release_stops_it_and_another_keys_release_does_not() {
        let mut repeat = KeyRepeat::new();
        let t0 = Instant::now();
        repeat.pressed(30, true, t0);
        repeat.released(31);
        assert_eq!(repeat.due(t0 + ms(5000)), Some(30));
        repeat.released(30);
        assert_eq!(repeat.due(t0 + ms(9000)), None);
        assert_eq!(repeat.wait(t0), None);
    }

    #[test]
    fn the_newest_key_takes_over_and_a_modifier_does_not() {
        let mut repeat = KeyRepeat::new();
        let t0 = Instant::now();
        repeat.pressed(30, true, t0);
        repeat.pressed(42, false, t0 + ms(100));
        assert_eq!(repeat.due(t0 + ms(600)), Some(30));
        repeat.pressed(31, true, t0 + ms(700));
        assert_eq!(repeat.due(t0 + ms(800)), None, "the new key starts its own delay");
        assert_eq!(repeat.due(t0 + ms(1300)), Some(31));
    }

    #[test]
    fn a_late_loop_presses_once_and_goes_on_from_now() {
        let mut repeat = KeyRepeat::new();
        repeat.set_info(25, 600);
        let t0 = Instant::now();
        repeat.pressed(30, true, t0);
        let late = t0 + ms(5000);
        assert_eq!(repeat.due(late), Some(30));
        assert_eq!(repeat.due(late), None);
        assert_eq!(repeat.wait(late), Some(ms(40)));
    }

    #[test]
    fn a_rate_of_zero_turns_repeat_off() {
        let mut repeat = KeyRepeat::new();
        let t0 = Instant::now();
        repeat.pressed(30, true, t0);
        repeat.set_info(0, 600);
        assert_eq!(repeat.due(t0 + ms(5000)), None);
        repeat.pressed(30, true, t0);
        assert_eq!(repeat.wait(t0), None);
    }

    #[test]
    fn clearing_forgets_the_key() {
        let mut repeat = KeyRepeat::new();
        let t0 = Instant::now();
        repeat.pressed(30, true, t0);
        repeat.clear();
        assert_eq!(repeat.due(t0 + ms(5000)), None);
    }

    #[test]
    fn modifiers_and_locks_do_not_repeat_without_a_keymap() {
        assert!(repeats_without_keymap(30));
        assert!(repeats_without_keymap(105));
        assert!(!repeats_without_keymap(42));
        assert!(!repeats_without_keymap(58));
    }
}
