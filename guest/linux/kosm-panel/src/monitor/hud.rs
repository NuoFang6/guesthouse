//! The windowless overlay publisher can outlive the Monitor page. It holds
//! `overlay.lock` while running and exits when it sees `overlay.stop`.

use std::fs::{self, File, OpenOptions, TryLockError};
use std::path::{Path, PathBuf};

const LOCK: &str = "overlay.lock";
const STOP: &str = "overlay.stop";

/// The screen's corner the overlay sits in.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Corner {
    #[default]
    TopLeft,
    TopRight,
    BottomLeft,
    BottomRight,
}

impl Corner {
    pub const ALL: [Corner; 4] = [Corner::TopLeft, Corner::TopRight, Corner::BottomLeft, Corner::BottomRight];

    /// The corner as the command line has it.
    pub fn word(self) -> &'static str {
        match self {
            Corner::TopLeft => "top-left",
            Corner::TopRight => "top-right",
            Corner::BottomLeft => "bottom-left",
            Corner::BottomRight => "bottom-right",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Corner::TopLeft => "Top left",
            Corner::TopRight => "Top right",
            Corner::BottomLeft => "Bottom left",
            Corner::BottomRight => "Bottom right",
        }
    }

    pub fn of(word: &str) -> Option<Corner> {
        Corner::ALL.into_iter().find(|corner| corner.word().eq_ignore_ascii_case(word))
    }

    pub fn bits(self) -> u32 {
        match self {
            Self::TopLeft => 0,
            Self::TopRight => 1,
            Self::BottomLeft => 2,
            Self::BottomRight => 3,
        }
    }
}

/// The optional corner of the in-game overlay command or its older spelling.
pub fn asked(args: &[String]) -> Option<Corner> {
    let at =
        args.iter().position(|arg| matches!(arg.as_str(), "--overlay" | "--in-game" | "--toggle-overlay"))?;
    Some(args.get(at + 1).and_then(|word| Corner::of(word)).unwrap_or_default())
}

/// The folder of the two files: beside the drivers' records in a Linux guest, in the account's
/// local application data in a Windows one. `None` where the account has neither.
pub fn dir() -> Option<PathBuf> {
    let (variable, folder) =
        if cfg!(windows) { ("LOCALAPPDATA", "Kosmodrom") } else { ("XDG_RUNTIME_DIR", "kosmodrom") };
    let base = PathBuf::from(std::env::var_os(variable)?);
    base.is_absolute().then(|| base.join(folder))
}

/// The running overlay's hold on its lock.
pub struct Claim {
    _lock: File,
    stop: PathBuf,
}

/// Takes the overlay's place. `None` when an overlay runs already, or the folder cannot be written.
pub fn claim(dir: &Path) -> Option<Claim> {
    fs::create_dir_all(dir).ok()?;
    let lock = OpenOptions::new().create(true).truncate(false).write(true).open(dir.join(LOCK)).ok()?;
    lock.try_lock().ok()?;
    // A wish left over from an overlay that is gone is no wish for this one.
    let stop = dir.join(STOP);
    let _ = fs::remove_file(&stop);
    Some(Claim { _lock: lock, stop })
}

impl Claim {
    /// Someone asked the overlay to go.
    pub fn asked_to_go(&self) -> bool {
        self.stop.exists()
    }
}

impl Drop for Claim {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.stop);
    }
}

/// An overlay runs: its lock is held.
pub fn runs(dir: &Path) -> bool {
    let Ok(lock) = File::open(dir.join(LOCK)) else { return false };
    matches!(lock.try_lock_shared(), Err(TryLockError::WouldBlock))
}

/// Asks the running overlay to go; it looks a few times a second.
pub fn ask_to_go(dir: &Path) -> std::io::Result<()> {
    fs::write(dir.join(STOP), b"")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_command_line_names_a_corner() {
        let args = |words: &[&str]| words.iter().map(|w| (*w).to_owned()).collect::<Vec<_>>();
        assert_eq!(asked(&args(&["--page", "monitor"])), None);
        assert_eq!(asked(&args(&["--overlay"])), Some(Corner::TopLeft));
        assert_eq!(asked(&args(&["--in-game", "top-right"])), Some(Corner::TopRight));
        assert_eq!(asked(&args(&["--toggle-overlay", "bottom-left"])), Some(Corner::BottomLeft));
        assert_eq!(Corner::ALL.map(Corner::bits), [0, 1, 2, 3]);
        assert_eq!(asked(&args(&["--overlay", "Bottom-Right"])), Some(Corner::BottomRight));
        assert_eq!(asked(&args(&["--overlay", "middle"])), Some(Corner::TopLeft));
        assert!(Corner::ALL.into_iter().all(|corner| Corner::of(corner.word()) == Some(corner)));
    }

    #[test]
    fn one_overlay_runs_until_it_is_asked_to_go() {
        let dir = std::env::temp_dir().join(format!("kosm-hud-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        assert!(!runs(&dir));
        let first = claim(&dir).unwrap();
        assert!(runs(&dir));
        assert!(claim(&dir).is_none());
        assert!(!first.asked_to_go());
        ask_to_go(&dir).unwrap();
        assert!(first.asked_to_go());
        drop(first);
        assert!(!runs(&dir));
        // The wish went with the overlay it was for.
        assert!(!claim(&dir).unwrap().asked_to_go());
        fs::remove_dir_all(&dir).unwrap();
    }
}
