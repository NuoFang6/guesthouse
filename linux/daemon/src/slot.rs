//! What one running VM owns on this PC, so that several can run side by side.
//!
//! Slot 0, which is also what an unset variable means, has the names a single VM always had. Each
//! other slot adds its number. QEMU and the scripts name things the same way.

use std::fmt;
use std::path::{Path, PathBuf};

/// The environment variable that names the slot.
pub const VARIABLE: &str = "GUESTHOUSE_SLOT";
/// How many VMs one PC can run.
pub const SLOTS: u8 = 4;

/// The socket in the control folder the app parks and unparks the daemon through: see
/// [`crate::park`].
pub const CONTROL_SOCKET: &str = "control.sock";
/// The note in the control folder that is there while the daemon is parked: see [`crate::park`].
pub const PARKED_NOTE: &str = "parked";
/// What a slot's control folder is called after its run folder's name.
const CONTROL_SUFFIX: &str = "-control";

const SHARED_MEMORY: &str = "/dev/shm";
const RUN_FOLDER: &str = "run";
const SHARED_FILE_PREFIX: &str = "gpupv";
const DEBUG_PORT: u16 = 1234;
const VNC_DISPLAY: u16 = 77;

/// Beside a run folder, the daemon's control folder, which holds [`CONTROL_SOCKET`] and
/// [`PARKED_NOTE`]. The run folder is QEMU's to write in as well, so a guest that took QEMU over could
/// park the daemon, unpark it, or forge its note there. Only the daemon's jail is given this folder.
pub fn control_beside(run_folder: &Path) -> PathBuf {
    let name = run_folder.file_name().unwrap_or_default().to_string_lossy();
    run_folder.with_file_name(format!("{name}{CONTROL_SUFFIX}"))
}

/// A slot number that cannot be used. It stops the daemon, as guessing could reach another VM's files.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BadSlot(String);

impl fmt::Display for BadSlot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{VARIABLE} must be a number below {SLOTS}, not {:?}", self.0)
    }
}

impl std::error::Error for BadSlot {}

/// A VM's place on this PC.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Slot(u8);

impl Slot {
    /// Reads the slot from the variable's value, which is `None` when unset.
    pub fn parse(value: Option<&str>) -> Result<Self, BadSlot> {
        let Some(text) = value else { return Ok(Self(0)) };
        match text.parse() {
            Ok(number) if number < SLOTS && text.bytes().all(|byte| byte.is_ascii_digit()) => {
                Ok(Self(number))
            }
            _ => Err(BadSlot(text.to_owned())),
        }
    }

    pub fn from_environment() -> Result<Self, BadSlot> {
        Self::parse(std::env::var(VARIABLE).ok().as_deref())
    }

    pub fn number(self) -> u8 {
        self.0
    }

    fn suffix(self) -> String {
        if self.0 == 0 { String::new() } else { format!("-{}", self.0) }
    }

    /// The folder of sockets and switches, inside a project folder.
    pub fn run_folder(self, project: &Path) -> PathBuf {
        project.join(format!("{RUN_FOLDER}{}", self.suffix()))
    }

    /// The daemon's control folder, inside a project folder: see [`control_beside`].
    pub fn control_folder(self, project: &Path) -> PathBuf {
        control_beside(&self.run_folder(project))
    }

    /// The daemon's control socket, inside a project folder.
    pub fn control_socket(self, project: &Path) -> PathBuf {
        self.control_folder(project).join(CONTROL_SOCKET)
    }

    /// The name of this slot's part of the guest's memory, like `ram` or `iomem`.
    pub fn memory_name(self, word: &str) -> String {
        format!("{SHARED_FILE_PREFIX}-{word}{}", self.suffix())
    }

    /// Where versions before the memfds kept that part, as a file in shared memory. Only the app
    /// still looks there, for what one of them left behind.
    pub fn shared_file(self, word: &str) -> PathBuf {
        Path::new(SHARED_MEMORY).join(self.memory_name(word))
    }

    pub fn debug_port(self) -> u16 {
        DEBUG_PORT + u16::from(self.0)
    }

    pub fn vnc_display(self) -> u16 {
        VNC_DISPLAY + u16::from(self.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_variable_is_slot_zero() {
        assert_eq!(Slot::parse(None).unwrap().number(), 0);
    }

    #[test]
    fn slot_zero_has_the_plain_names() {
        let slot = Slot::parse(Some("0")).unwrap();
        assert_eq!(slot.run_folder(Path::new("/project")), Path::new("/project/run"));
        assert_eq!(slot.shared_file("ram"), Path::new("/dev/shm/gpupv-ram"));
    }

    #[test]
    fn other_slots_add_their_number() {
        let slot = Slot::parse(Some("2")).unwrap();
        assert_eq!(slot.run_folder(Path::new("/project")), Path::new("/project/run-2"));
        assert_eq!(slot.control_folder(Path::new("/project")), Path::new("/project/run-2-control"));
        let socket = slot.control_socket(Path::new("/project"));
        assert_eq!(socket, Path::new("/project/run-2-control/control.sock"));
        assert_eq!(slot.shared_file("iomem"), Path::new("/dev/shm/gpupv-iomem-2"));
        assert_eq!(slot.debug_port(), 1236);
        assert_eq!(slot.vnc_display(), 79);
    }

    #[test]
    fn anything_else_is_refused() {
        for text in ["4", "-1", "+1", "x", "", "1 ", "256"] {
            let error = Slot::parse(Some(text)).unwrap_err();
            assert!(error.to_string().contains("below 4"), "{text}");
        }
    }
}
