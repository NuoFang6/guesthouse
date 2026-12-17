//! Has the guest's screen take the size of the viewer's window while a screen is open (zero GTK).

use guesthouse_app_core::agent::{Sized, size_guest_screen, start_guest_window_size, stop_guest_window_size};
use guesthouse_app_core::context::Context;
use guesthouse_app_core::display::machine_modes;
use guesthouse_app_core::driver_modes::DriverModes;
use guesthouse_app_core::log::write_log;
use guesthouse_app_core::machine::Machine;
use guesthouse_app_core::tasks::{State, Status};
use guesthouse_daemon::slot::Slot;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::thread;
use std::time::Duration;

const STILL_LOOKS: u32 = 2;
const BETWEEN_STARTS: Duration = Duration::from_secs(5);
const BETWEEN_HELD_ASKS: Duration = Duration::from_secs(3);
const SMALLEST: Size = (800, 600);
const LARGEST: Size = (7680, 4320);

pub type Size = (u32, u32);
pub const SCREEN_STEP: u32 = 320;
const SCRIPTS_OWN_MODES: usize = 2;
const LADDER_HEIGHTS: usize = 2;
const LADDER_OWN: usize = 6;

pub fn stepped_width(width: u32, floor: u32, most: u32) -> u32 {
    match width <= floor {
        true => width,
        false => (width.div_ceil(SCREEN_STEP) * SCREEN_STEP).min(most.max(floor)),
    }
}

pub fn device_pixels(logical: i32, scale: f64) -> i32 {
    ((f64::from(logical) * scale / 2.0).round() * 2.0) as i32
}

pub fn largest_at(refresh_hz: u32, floor_width: u32, need_height: u32) -> Size {
    let pixels = u64::from(u32::MAX) / u64::from(refresh_hz.max(1));
    let side = |other: u32| (pixels / (u64::from(other) + 4)).saturating_sub(4);
    let height = (side(floor_width).min(u64::from(LARGEST.1)) as u32) & !1;
    let width = side(need_height.clamp(1, height.max(1))).min(u64::from(LARGEST.0)) as u32;
    ((width / SCREEN_STEP * SCREEN_STEP).max(floor_width), height)
}

fn steps_of(height: u32) -> impl Iterator<Item = Size> {
    (SMALLEST.0.div_ceil(SCREEN_STEP)..=LARGEST.0 / SCREEN_STEP).map(move |step| (step * SCREEN_STEP, height))
}

#[derive(Debug, Default)]
struct Ladder {
    heights: Vec<u32>,
    own: Vec<Size>,
}

impl Ladder {
    fn note(&mut self, (width, height): Size) {
        self.heights.retain(|known| *known != height);
        self.heights.insert(0, height);
        self.heights.truncate(LADDER_HEIGHTS);
        if width % SCREEN_STEP != 0 {
            self.own.retain(|known| *known != (width, height));
            self.own.insert(0, (width, height));
            self.own.truncate(LADDER_OWN);
        }
    }

    fn sizes(&self) -> impl Iterator<Item = Size> + '_ {
        self.own.iter().copied().chain(self.heights.iter().flat_map(|height| steps_of(*height)))
    }
}

fn fit((width, height): Size) -> Size {
    let even = |length: u32, least: u32, most: u32| length.clamp(least, most) & !1;
    (even(width, SMALLEST.0, LARGEST.0), even(height, SMALLEST.1, LARGEST.1))
}

#[derive(Default)]
struct Watch {
    seen: Option<Size>,
    still: u32,
    sent: Option<Size>,
    held: bool,
}

impl Watch {
    fn hold(&mut self, held: bool) {
        if self.held && !held {
            self.sent = None;
            self.still = 0;
        }
        self.held = held;
    }

    fn look(&mut self, picture: Option<Size>, frame: Option<Size>) -> Option<Size> {
        let size = picture.map(fit);
        if size != self.seen {
            self.seen = size;
            self.still = 0;
            return None;
        }
        self.still = self.still.saturating_add(1);
        if self.held {
            return None;
        }
        let size = size.filter(|size| self.still == STILL_LOOKS && self.sent != Some(*size))?;
        self.sent = Some(size);
        (frame != Some(size)).then_some(size)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Said {
    Set,
    Not(Size),
    Held(Size),
    NoHelper,
}

fn run(
    context: &Context,
    machine: &Machine,
    slot: Option<Slot>,
    modes: &DriverModes,
    stepped: bool,
    wake: &Receiver<Size>,
) {
    let mut ladder = Ladder::default();
    let mut started = false;
    let mut wanted: Option<Size> = None;
    let mut said: Option<Said> = None;
    while let Some(size) = wanted.or_else(|| wake.recv().ok()) {
        let (width, height) = wake.try_iter().last().unwrap_or(size);
        if !started {
            started = start_guest_window_size(context, machine, slot).unwrap_or(false);
        }
        let mode = (width, height, machine.refresh_hz);
        ladder.note((width, height));
        let listed = match stepped {
            true => &modes.with_sizes(ladder.sizes(), machine.refresh_hz, SCRIPTS_OWN_MODES),
            false => modes,
        };
        let outcome = match started {
            true => size_guest_screen(context, machine, mode, listed, slot).unwrap_or(Sized::NoHelper),
            false => Sized::NoHelper,
        };
        wanted = None;
        let say = |what: Said, said: &mut Option<Said>, text: String| {
            if *said != Some(what) {
                let _ = write_log(context, &text);
            }
            *said = Some(what);
        };
        let wait = match outcome {
            Sized::Set => {
                let _ = write_log(context, &format!("window size: {width}x{height} set"));
                said = Some(Said::Set);
                continue;
            }
            Sized::Not(why) => {
                say(
                    Said::Not((width, height)),
                    &mut said,
                    format!("window size: {width}x{height} not set: {why}"),
                );
                continue;
            }
            Sized::Held => {
                let text = format!("window size: {width}x{height} waits, as an app in Windows is fullscreen");
                say(Said::Held((width, height)), &mut said, text);
                BETWEEN_HELD_ASKS
            }
            Sized::NoHelper => {
                let text =
                    "window size: the helper in Windows didn't answer, so it's started again".to_owned();
                say(Said::NoHelper, &mut said, text);
                started = false;
                BETWEEN_STARTS
            }
        };
        match wake.recv_timeout(wait) {
            Ok(newer) => wanted = Some(newer),
            Err(RecvTimeoutError::Timeout) => wanted = Some((width, height)),
            Err(RecvTimeoutError::Disconnected) => break,
        }
    }
    if started {
        stop_guest_window_size(context, machine, slot);
    }
}

pub struct GuestSizer {
    sizes: Sender<Size>,
}

impl GuestSizer {
    pub fn start(context: Arc<Context>, machine: Machine, slot: Option<Slot>) -> Option<Self> {
        let modes = machine_modes(&context, &machine)?;
        let (sizes, wake) = channel();
        thread::spawn(move || run(&context, &machine, slot, &modes, true, &wake));
        Some(Self { sizes })
    }

    pub fn ask(&self, size: Size) -> Size {
        let size = fit(size);
        let _ = self.sizes.send(size);
        size
    }
}

pub struct WindowSize {
    watch: Watch,
    sizes: Sender<Size>,
}

impl WindowSize {
    pub fn new(context: Arc<Context>, machine: Machine, slot: Option<Slot>) -> Option<Self> {
        let modes = machine_modes(&context, &machine)?;
        let (sizes, wake) = channel();
        thread::spawn(move || run(&context, &machine, slot, &modes, false, &wake));
        let mut watch = Watch::default();
        watch.hold(true);
        Some(Self { watch, sizes })
    }

    /// Held while a task sets the screen, and while the machine is paused, as its guest takes no size.
    pub fn follow_tasks(&mut self, status: &Status) {
        self.watch.hold(status.sets_screen || status.state == State::Paused);
    }

    pub fn tick(&mut self, picture: Option<Size>, frame: Option<Size>) {
        if let Some(size) = self.watch.look(picture, frame) {
            let _ = self.sizes.send(size);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_size_is_made_even_and_kept_within_what_windows_takes() {
        assert_eq!(fit((1283, 733)), (1282, 732));
        assert_eq!(fit((300, 200)), SMALLEST);
        assert_eq!(fit((9000, 5001)), (7680, 4320));
    }

    #[test]
    fn a_screen_for_app_windows_is_the_monitors_or_a_step_past_it() {
        assert_eq!(stepped_width(1920, 1920, 7680), 1920);
        assert_eq!(stepped_width(3440, 3440, 7680), 3440);
        assert_eq!(stepped_width(1936, 1920, 7680), 2240);
        assert_eq!(stepped_width(2240, 1920, 7680), 2240);
        assert_eq!(stepped_width(2242, 1920, 7680), 2560);
        assert_eq!(stepped_width(7600, 1920, 7680), 7680);
        assert_eq!(stepped_width(7000, 3440, 6880), 6880);
    }

    #[test]
    fn the_largest_screen_is_what_the_driver_can_set_at_the_refresh_rate() {
        assert_eq!(largest_at(60, 1920, 1140), (7680, 4320));
        assert_eq!(largest_at(240, 3840, 2220), (7680, 4320));
        assert_eq!(largest_at(240, 5120, 2976), (5760, 3488));
        assert_eq!(largest_at(240, 7680, 4320), (7680, 2324));
        assert_eq!(largest_at(0, 1920, 1140), (7680, 4320));
    }

    #[test]
    fn a_monitors_own_size_is_even_whatever_the_desktop_rounded() {
        assert_eq!(device_pixels(1920, 1.0), 1920);
        assert_eq!(device_pixels(1966, 1.75), 3440);
        assert_eq!(device_pixels(1662, 1.3), 2160);
        assert_eq!(device_pixels(1463, 1.75), 2560);
        assert_eq!(device_pixels(1921, 1.0), 1922);
    }

    #[test]
    fn the_driver_is_to_list_the_steps_and_the_sizes_asked_for() {
        let mut ladder = Ladder::default();
        ladder.note((3440, 1440));
        let sizes: Vec<Size> = ladder.sizes().collect();
        assert_eq!(sizes[0], (3440, 1440));
        assert!(
            sizes.contains(&(960, 1440)) && sizes.contains(&(3520, 1440)) && sizes.contains(&(7680, 1440))
        );
        assert_eq!(sizes.len(), 1 + 22);
        ladder.note((3520, 1440));
        assert_eq!(ladder.sizes().count(), 1 + 22);
        ladder.note((3840, 1500));
        ladder.note((3840, 1560));
        let sizes: Vec<Size> = ladder.sizes().collect();
        assert_eq!(sizes[1], (960, 1560));
        assert!(!sizes.iter().any(|size| size.1 == 1440 && size.0 != 3440));
        let shipped = DriverModes::read(
            "<resolution><width>1920</width><height>1080</height></resolution><g_refresh_rate>60</g_refresh_rate>",
        );
        let listed = shipped.with_sizes(ladder.sizes(), 60, SCRIPTS_OWN_MODES);
        assert_eq!(listed.len(), 1 + 1 + 44);
    }

    #[test]
    fn a_size_is_sent_once_the_window_is_still() {
        let mut watch = Watch::default();
        let frame = Some((1920, 1080));
        assert_eq!(watch.look(Some((1500, 844)), frame), None);
        assert_eq!(watch.look(Some((1600, 900)), frame), None);
        assert_eq!(watch.look(Some((1600, 900)), frame), None);
        assert_eq!(watch.look(Some((1600, 900)), frame), Some((1600, 900)));
        assert_eq!(watch.look(Some((1600, 900)), frame), None);
        assert_eq!(watch.look(Some((1600, 900)), Some((1024, 768))), None);
    }

    #[test]
    fn nothing_is_sent_while_a_task_sets_the_screen() {
        let mut watch = Watch::default();
        watch.hold(true);
        let send = |w: &mut Watch, p: Size, f: Size| (0..=STILL_LOOKS).find_map(|_| w.look(Some(p), Some(f)));
        assert_eq!(send(&mut watch, (3518, 1794), (2560, 1440)), None);
        watch.hold(false);
        assert_eq!(send(&mut watch, (3518, 1794), (2560, 1440)), Some((3518, 1794)));
        assert_eq!(send(&mut watch, (3518, 1794), (2560, 1440)), None);
    }
}
