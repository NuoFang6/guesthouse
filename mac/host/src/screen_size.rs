// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! The size a machine's screen should be, as the app works it out from the machine's window.
//!
//! This is the app's half of "the screen follows the window". When a resize of the window ends
//! the app says how many points the window is, how many pixels the screen should have and the
//! scaling to set (200 for Sharp, 100 for Standard). The last answer for each machine is
//! recorded. For a running machine it is also sent to the graphics process as the first of its
//! display modes (`modes WxH@R,...` on the control socket, `store::modes_for_window`), which
//! offers them to the guest; a guest whose driver follows the device's modes takes it. At most one
//! a second for each machine, the last one winning. The scaling is not sent: a Linux guest is
//! given its scale when it starts (`launch::SCALE_FILE`). A mode the graphics process took is
//! kept in the machine's folder (`tell`), and the machine starts in it next time.

use guesthouse_basics::capped_line::read_capped_line;
use std::collections::HashMap;
use std::fs::{File, OpenOptions, TryLockError};
use std::io::{BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

/// The default refresh rate when none is named or 0 is passed.
pub const DEFAULT_REFRESH_HZ: u16 = 60;
/// The highest refresh rate offered to a guest.
pub use guesthouse_helper_mac::modes::MAX_REFRESH_HZ;

/// What the app asks the machine's screen to be.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Wanted {
    pub width_px: u32,
    pub height_px: u32,
    pub scaling_percent: u32,
    pub refresh_hz: u16,
}

/// Clamps a requested refresh rate into `1..=MAX_REFRESH_HZ`, defaulting `0` to `DEFAULT_REFRESH_HZ`.
pub fn clamp_refresh_hz(hz: u32) -> u16 {
    if hz == 0 { DEFAULT_REFRESH_HZ } else { hz.clamp(1, u32::from(MAX_REFRESH_HZ)) as u16 }
}

/// The scalings that mean something to a guest.
pub const SCALINGS: [u32; 2] = [100, 200];

fn recorded() -> &'static Mutex<HashMap<String, Wanted>> {
    static RECORDED: OnceLock<Mutex<HashMap<String, Wanted>>> = OnceLock::new();
    RECORDED.get_or_init(Default::default)
}

/// Records what machine `id`'s screen should be, if it is something a screen can be.
pub fn record(id: &str, wanted: Wanted) -> Result<(), String> {
    if wanted.width_px == 0 || wanted.height_px == 0 {
        return Err("A screen needs a width and a height.".into());
    }
    if !SCALINGS.contains(&wanted.scaling_percent) {
        return Err(format!("{}% is not a scaling a guest takes (100 or 200).", wanted.scaling_percent));
    }
    recorded().lock().unwrap_or_else(|e| e.into_inner()).insert(id.to_string(), wanted);
    Ok(())
}

/// The last size recorded for machine `id`.
pub fn last(id: &str) -> Option<Wanted> {
    recorded().lock().unwrap_or_else(|e| e.into_inner()).get(id).copied()
}

/// The least time between two sizes sent to one machine.
pub const PACE: Duration = Duration::from_secs(1);

/// The largest screen sent to a graphics process: the largest its own window offers a guest.
pub use guesthouse_helper_mac::modes::MOST_PIXELS;

/// How long the graphics process gets to answer `modes`: it answers once the device has the
/// new list, which is quick, but it serves its guest first.
const ANSWER_WAIT: Duration = Duration::from_secs(5);

/// What became of a size sent to a machine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Told {
    /// The graphics process said `ok` to this mode.
    Applied(String),
    /// A newer size came before this one's turn, and is sent in its place.
    Overtaken,
    /// Not sent, and why.
    NotSent(String),
}

/// The display mode sent for `wanted`: the width down to a multiple of 8, as the graphics
/// process's own window offers, and no larger than `MOST_PIXELS`.
pub fn mode_for(wanted: Wanted) -> String {
    let width = wanted.width_px.min(MOST_PIXELS.0) & !7;
    let height = wanted.height_px.min(MOST_PIXELS.1);
    let hz = clamp_refresh_hz(u32::from(wanted.refresh_hz));
    format!("{width}x{height}@{hz}")
}

/// For each machine: when a size was last sent, and the number of the newest one asked for.
#[derive(Default)]
struct Pace {
    sent: Option<Instant>,
    newest: u64,
}

fn paces() -> &'static Mutex<HashMap<String, Pace>> {
    static PACES: OnceLock<Mutex<HashMap<String, Pace>>> = OnceLock::new();
    PACES.get_or_init(Default::default)
}

/// Sends `modes`, the size wanted first, to machine `id`'s graphics process on its `control`
/// socket, once their turn comes: a second after the last ones sent, unless a newer size has come
/// by then. Waits for that and for the answer, so the app calls it off its main thread.
pub fn send(id: &str, control: &Path, modes: &[String]) -> Result<Told, String> {
    let mode = modes.first().ok_or("no display mode to send")?;
    let ticket = {
        let mut paces = paces().lock().unwrap_or_else(|e| e.into_inner());
        let pace = paces.entry(id.to_string()).or_default();
        pace.newest += 1;
        pace.newest
    };
    loop {
        let wait = {
            let mut paces = paces().lock().unwrap_or_else(|e| e.into_inner());
            let pace = paces.entry(id.to_string()).or_default();
            if pace.newest != ticket {
                return Ok(Told::Overtaken);
            }
            let now = Instant::now();
            let wait = pace.sent.map_or(Duration::ZERO, |sent| (sent + PACE).saturating_duration_since(now));
            if wait.is_zero() {
                pace.sent = Some(now);
            }
            wait
        };
        if wait.is_zero() {
            break;
        }
        thread::sleep(wait);
    }
    let Ok(stream) = UnixStream::connect(control) else {
        return Ok(Told::NotSent("the machine's graphics process is not running".into()));
    };
    let answer = ask(&stream, &format!("modes {}", modes.join(",")))
        .map_err(|error| format!("the graphics process did not answer: {error}"))?;
    if answer == "ok" || answer.starts_with("ok ") {
        Ok(Told::Applied(mode.clone()))
    } else {
        Err(format!("the graphics process said: {answer}"))
    }
}

/// Sends `wanted` to `machine`'s graphics process, before the smaller modes that go with it
/// (`store::modes_for_window`), and, once it took them, keeps it as the first mode of the machine's
/// next start (`store::remember_screen_mode`). The screen's window calls this, in its own process;
/// the file it writes is the machine's `screen-mode`, which the agent only reads when it starts the
/// machine, never `machine.json`.
pub fn tell(machine: &crate::store::Machine, wanted: Wanted) -> Result<Told, String> {
    let Some(launch) = &machine.launch else {
        return Ok(Told::NotSent("the machine is not started by the app, so nothing is sent".into()));
    };
    let folder = Path::new(&machine.folder);
    let modes = crate::store::modes_for_window(folder, &mode_for(wanted));
    let told = send(&machine.id, &launch.host_control, &modes)?;
    if let Told::Applied(mode) = &told {
        // A folder that cannot be written to only loses that: the size was applied all the same.
        let _ = crate::store::remember_screen_mode(folder, &machine.kind, mode);
    }
    Ok(told)
}

/// The mode Osmose gives a guest: the largest one, at the refresh rate the screen has.
fn roomy_mode(modes: &[String]) -> String {
    let hz = modes.first().and_then(|mode| guesthouse_helper_mac::modes::parse(mode));
    let hz = hz.map_or(DEFAULT_REFRESH_HZ, |(_, _, hz)| hz);
    format!("{}x{}@{hz}", MOST_PIXELS.0, MOST_PIXELS.1)
}

/// Osmose's screen size for one machine, held by whoever changes it: the viewer while it has the
/// guest's large screen, or the agent while it gives the former size back. A file lock, so it ends
/// with its process however that ends, and nobody shrinks the screen under another viewer.
#[derive(Debug)]
pub struct Room {
    left: PathBuf,
    _lock: File,
}

/// In a machine's run folder while its guest has Osmose's screen size. Without a `Room` held too,
/// the viewer went without giving the size back.
pub(crate) const LEFT_FILE: &str = "osmose-size";
/// What `Room` locks. It stays, as a lock on a file that was replaced holds nobody off.
const LOCK_FILE: &str = "osmose-size.lock";

impl Room {
    /// Takes the machine's `Room`, waiting up to `wait` for another process to be done with it.
    /// `None` when that one still has it then.
    pub fn take(run_dir: &Path, wait: Duration) -> std::io::Result<Option<Room>> {
        let lock = OpenOptions::new().create(true).append(true).open(run_dir.join(LOCK_FILE))?;
        let until = Instant::now() + wait;
        loop {
            match lock.try_lock() {
                Ok(()) => return Ok(Some(Room { left: run_dir.join(LEFT_FILE), _lock: lock })),
                Err(TryLockError::WouldBlock) if Instant::now() < until => {
                    thread::sleep(Duration::from_millis(20));
                }
                Err(TryLockError::WouldBlock) => return Ok(None),
                Err(TryLockError::Error(error)) => return Err(error),
            }
        }
    }

    /// Whether the guest still has the large screen.
    pub fn is_large(&self) -> bool {
        self.left.exists()
    }

    /// Gives the running guest the largest screen. Osmose shows every window from this one screen,
    /// side by side, and squeezes them when it is small. Not kept for the next start.
    pub fn make_large(&self, machine: &crate::store::Machine) -> Result<Told, String> {
        let Some(launch) = &machine.launch else {
            return Ok(Told::NotSent("the machine is not started by the app, so nothing is sent".into()));
        };
        let mode = roomy_mode(&launch.modes);
        let modes = crate::store::modes_for_window(Path::new(&machine.folder), &mode);
        // First, so that a viewer that ends anywhere after this leaves word of it.
        std::fs::write(&self.left, b"").map_err(|error| format!("could not note the size: {error}"))?;
        send(&machine.id, &launch.host_control, &modes)
    }

    /// Gives the guest back the size its screen's window had last, also when the machine names its
    /// modes. `machine` has to be read anew: that size may have changed since the viewer began.
    pub fn put_back(&self, machine: &crate::store::Machine) -> Result<Told, String> {
        let Some(launch) = &machine.launch else {
            return Ok(Told::NotSent("the machine is not started by the app, so nothing is sent".into()));
        };
        let folder = Path::new(&machine.folder);
        loop {
            let last = crate::store::last_screen_mode(folder);
            let modes = match &last {
                Some(mode) => crate::store::modes_for_window(folder, mode),
                None => launch.modes.clone(),
            };
            let told = send(&machine.id, &launch.host_control, &modes)?;
            if !matches!(told, Told::Applied(_)) {
                return Ok(told);
            }
            // The screen's window, open again meanwhile, may have been given another size.
            if crate::store::last_screen_mode(folder) == last {
                let _ = std::fs::remove_file(&self.left);
                return Ok(told);
            }
        }
    }
}

/// Whether the guest has Osmose's screen size, or was left with it.
pub fn is_large(run_dir: &Path) -> bool {
    run_dir.join(LEFT_FILE).exists()
}

/// The longest answer taken from the graphics process. Its answers are a few numbers.
const LONGEST_ANSWER: usize = 64 * 1024;

/// One line to the graphics process and its one line back.
fn ask(mut stream: &UnixStream, line: &str) -> std::io::Result<String> {
    stream.set_read_timeout(Some(ANSWER_WAIT))?;
    stream.set_write_timeout(Some(ANSWER_WAIT))?;
    writeln!(stream, "{line}")?;
    let answer = read_capped_line(&mut BufReader::new(stream), LONGEST_ANSWER)?.unwrap_or_default();
    Ok(answer.trim().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::BufRead;

    #[test]
    fn the_last_size_asked_for_is_the_one_kept() {
        let first = Wanted { width_px: 2360, height_px: 1392, scaling_percent: 200, refresh_hz: 60 };
        let second = Wanted { width_px: 1180, height_px: 696, scaling_percent: 100, refresh_hz: 240 };
        assert_eq!(last("screen-size-test"), None);
        record("screen-size-test", first).unwrap();
        record("screen-size-test", second).unwrap();
        assert_eq!(last("screen-size-test"), Some(second));
    }

    #[test]
    fn osmose_gets_the_largest_screen_at_the_rate_the_guest_has() {
        assert_eq!(roomy_mode(&["1920x1080@120".into(), "640x480@60".into()]), "5120x2880@120");
        assert_eq!(roomy_mode(&["nonsense".into()]), "5120x2880@60");
        assert_eq!(roomy_mode(&[]), "5120x2880@60");
    }

    #[test]
    fn the_mode_sent_is_a_multiple_of_8_wide_and_no_larger_than_the_window_offers() {
        let wanted = |width_px, height_px, refresh_hz| Wanted {
            width_px,
            height_px,
            scaling_percent: 200,
            refresh_hz,
        };
        assert_eq!(mode_for(wanted(2560, 1440, 60)), "2560x1440@60");
        assert_eq!(mode_for(wanted(2362, 1392, 120)), "2360x1392@120");
        assert_eq!(mode_for(wanted(7680, 4320, 240)), "5120x2880@240");
        assert_eq!(mode_for(wanted(1920, 1080, 0)), "1920x1080@60");
        assert_eq!(mode_for(wanted(1920, 1080, 500)), "1920x1080@240");
    }

    /// A stand-in graphics process on a socket of its own: answers every line it is given with
    /// `answer` and writes the line down.
    fn graphics(name: &str, answer: &'static str) -> (std::path::PathBuf, std::sync::mpsc::Receiver<String>) {
        let path = std::env::temp_dir().join(format!("gh-size-{name}-{}", std::process::id()));
        let heard = graphics_at(&path, answer);
        (path, heard)
    }

    /// The stand-in graphics process on the socket at `path`.
    fn graphics_at(path: &Path, answer: &'static str) -> std::sync::mpsc::Receiver<String> {
        let _ = std::fs::remove_file(path);
        let listener = std::os::unix::net::UnixListener::bind(path).unwrap();
        let (heard, lines) = std::sync::mpsc::channel();
        thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let mut line = String::new();
                BufReader::new(&stream).read_line(&mut line).unwrap();
                let _ = heard.send(line.trim().to_string());
                writeln!(&stream, "{answer}").unwrap();
            }
        });
        lines
    }

    fn sized(width_px: u32) -> Wanted {
        Wanted { width_px, height_px: 800, scaling_percent: 100, refresh_hz: 60 }
    }

    fn alone(width_px: u32) -> [String; 1] {
        [mode_for(sized(width_px))]
    }

    #[test]
    fn a_size_is_applied_only_when_the_graphics_process_says_ok() {
        let (good, heard) = graphics("ok", "ok 1 modes");
        assert_eq!(send("size-ok", &good, &alone(1280)), Ok(Told::Applied("1280x800@60".into())));
        assert_eq!(heard.recv().unwrap(), "modes 1280x800@60");
        let (bad, _) = graphics("bad", "error the device refused the modes");
        assert!(send("size-bad", &bad, &alone(1280)).unwrap_err().contains("refused"));
        let nobody = std::env::temp_dir().join("gh-size-nobody");
        assert!(matches!(send("size-none", &nobody, &alone(1280)), Ok(Told::NotSent(_))));
        let _ = (std::fs::remove_file(good), std::fs::remove_file(bad));
    }

    #[test]
    fn at_most_one_size_a_second_goes_and_the_last_one_wins() {
        let (path, heard) = graphics("pace", "ok 1 modes");
        let started = Instant::now();
        assert!(matches!(send("size-pace", &path, &alone(1024)), Ok(Told::Applied(_))));
        // Three more at once: only the last is sent, a second after the first.
        let later: Vec<_> = [1280u32, 1440, 1600]
            .into_iter()
            .map(|width| {
                let path = path.clone();
                let told = thread::spawn(move || send("size-pace", &path, &alone(width)));
                thread::sleep(Duration::from_millis(50));
                told
            })
            .collect();
        let told: Vec<_> = later.into_iter().map(|t| t.join().unwrap().unwrap()).collect();
        assert_eq!(told, [Told::Overtaken, Told::Overtaken, Told::Applied("1600x800@60".into())]);
        assert!(started.elapsed() >= PACE);
        let lines: Vec<String> = heard.try_iter().collect();
        assert_eq!(lines, ["modes 1024x800@60", "modes 1600x800@60"]);
        let _ = std::fs::remove_file(path);
    }

    /// A machine the app starts, in a machines folder of its own, with `name` as its name and id:
    /// sizes are paced by id, so each test has its own.
    fn a_machine(name: &str) -> (std::path::PathBuf, std::path::PathBuf) {
        let root = std::env::temp_dir().join(format!("gh-tell-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let machines = root.join("Machines");
        std::fs::create_dir_all(&machines).unwrap();
        let source = |file: &str| {
            let path = root.join(file);
            std::fs::write(&path, file).unwrap();
            path
        };
        let request = crate::create::NewMachine {
            name: name.into(),
            cores: 2,
            memory_mb: 4096,
            disk: source("disk"),
            firmware_code: source("code"),
            firmware_vars: source("vars"),
            disk_folder: None,
            host_memory_mb: 16384,
            host_cores: 8,
        };
        crate::create::create(&machines, &request).unwrap();
        (root, machines)
    }

    #[test]
    fn a_size_the_graphics_process_took_is_the_one_the_machine_starts_in_next() {
        use crate::store;
        let (root, machines) = a_machine("took");
        let machine = store::find(&machines, "took").unwrap();
        let first_before = machine.modes[0].clone();
        let control = machine.launch.as_ref().unwrap().host_control.clone();
        std::fs::create_dir_all(control.parent().unwrap()).unwrap();
        let heard = graphics_at(&control, "ok 1 modes");
        assert_eq!(tell(&machine, sized(1440)), Ok(Told::Applied("1440x800@60".into())));
        assert_eq!(heard.recv().unwrap(), "modes 1440x800@60,1280x800@60,1024x768@60,640x480@60");
        let folder = Path::new(&machine.folder);
        assert_eq!(std::fs::read_to_string(folder.join(store::SCREEN_MODE_FILE)).unwrap(), "1440x800@60\n");
        let next = store::find(&machines, "took").unwrap();
        assert_ne!(first_before, "1440x800@60");
        assert_eq!(next.modes[0], "1440x800@60", "the next start offers it first");
        assert_eq!(next.launch.unwrap().modes[0], "1440x800@60");
        assert!(!folder.join(format!("{}.new", store::SCREEN_MODE_FILE)).exists());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn a_size_the_graphics_process_refused_or_never_got_is_not_kept() {
        use crate::store;
        let (root, machines) = a_machine("refused");
        let machine = store::find(&machines, "refused").unwrap();
        let file = Path::new(&machine.folder).join(store::SCREEN_MODE_FILE);
        // No graphics process: not sent, nothing kept.
        assert!(matches!(tell(&machine, sized(1440)), Ok(Told::NotSent(_))));
        assert!(!file.exists());
        let control = machine.launch.as_ref().unwrap().host_control.clone();
        std::fs::create_dir_all(control.parent().unwrap()).unwrap();
        let _heard = graphics_at(&control, "error the device refused the modes");
        assert!(tell(&machine, sized(1440)).is_err());
        assert!(!file.exists(), "a refused size is not the next start's");
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn the_large_screen_belongs_to_one_viewer_until_it_gives_it_back_or_ends() {
        use crate::store;
        let (root, machines) = a_machine("room");
        let machine = store::find(&machines, "room").unwrap();
        let launch = machine.launch.as_ref().unwrap();
        let run = &launch.run_dir;
        std::fs::create_dir_all(run).unwrap();
        std::fs::create_dir_all(launch.host_control.parent().unwrap()).unwrap();
        store::remember_screen_mode(Path::new(&machine.folder), &machine.kind, "1440x800@60").unwrap();
        let heard = graphics_at(&launch.host_control, "ok 1 modes");

        let first = Room::take(run, Duration::ZERO).unwrap().unwrap();
        assert!(!is_large(run));
        assert!(
            matches!(first.make_large(&machine), Ok(Told::Applied(mode)) if mode.starts_with("5120x2880@"))
        );
        assert!(heard.recv().unwrap().starts_with("modes 5120x2880@"));
        assert!(is_large(run));
        assert!(Room::take(run, Duration::from_millis(60)).unwrap().is_none(), "one viewer has it");

        // It ends without a word: the next one gets the lock and sees what was left.
        drop(first);
        let next = Room::take(run, Duration::ZERO).unwrap().unwrap();
        assert!(next.is_large());
        assert_eq!(next.put_back(&machine), Ok(Told::Applied("1440x800@60".into())));
        assert!(heard.recv().unwrap().starts_with("modes 1440x800@60"));
        assert!(!is_large(run));
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn a_size_nobody_took_back_is_still_noted() {
        use crate::store;
        let (root, machines) = a_machine("nobody");
        let machine = store::find(&machines, "nobody").unwrap();
        let launch = machine.launch.as_ref().unwrap();
        std::fs::create_dir_all(&launch.run_dir).unwrap();
        std::fs::create_dir_all(launch.host_control.parent().unwrap()).unwrap();
        std::fs::write(launch.run_dir.join(LEFT_FILE), b"").unwrap();
        let room = Room::take(&launch.run_dir, Duration::ZERO).unwrap().unwrap();
        // No graphics process, then one that refuses.
        assert!(matches!(room.put_back(&machine), Ok(Told::NotSent(_))));
        assert!(room.is_large());
        let _heard = graphics_at(&launch.host_control, "error the device refused the modes");
        assert!(room.put_back(&machine).is_err());
        assert!(room.is_large());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn nothing_that_is_not_a_screen_is_kept() {
        let empty = Wanted { width_px: 0, height_px: 10, scaling_percent: 100, refresh_hz: 60 };
        assert!(record("screen-size-bad", empty).is_err());
        let odd = Wanted { width_px: 10, height_px: 10, scaling_percent: 150, refresh_hz: 60 };
        assert!(record("screen-size-bad", odd).unwrap_err().contains("150%"));
        assert_eq!(last("screen-size-bad"), None);
    }

    #[test]
    fn an_answer_with_no_end_is_refused() {
        let (ours, mut theirs) = std::os::unix::net::UnixStream::pair().unwrap();
        thread::spawn(move || {
            let chunk = [b'a'; 4096];
            for _ in 0..(LONGEST_ANSWER / chunk.len() + 2) {
                if theirs.write_all(&chunk).is_err() {
                    return;
                }
            }
        });
        let error = ask(&ours, "size").unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::InvalidData);
    }
}
