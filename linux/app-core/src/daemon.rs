//! How the daemon is started and recognised. Its start-up is changing, so this is the one place that
//! knows it: `guesthouse-daemon BASE`, with the slot in `GUESTHOUSE_SLOT`, serves `BASE/run[-N]`.

use crate::context::{Context, SLOT_VARIABLE};
use crate::failure::Result;
use crate::gpu_identity::PciIdentity;
use crate::gpu_maker::GpuMaker;
use crate::guest_memory::GuestMemory;
use guesthouse_backend_intel::stage::{DESKTOP_VARIABLE, Desktop};
use guesthouse_daemon::environment::MIRROR_VARIABLE;
use guesthouse_daemon::memory_files::{MemoryFiles, RAM_VARIABLE, WINDOW_VARIABLE};
use guesthouse_daemon::slot::Slot;
use guesthouse_daemon::{card_choice, jail};
use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};

pub const DAEMON_PROGRAM: &str = "guesthouse-daemon";
/// The sockets QEMU connects to, which the daemon makes once it's ready.
pub const SOCKETS: [&str; 2] = ["vgpu.sock", "global.sock"];
pub const OUTPUT_FILE: &str = "daemon.out";
/// Any value makes the daemon say every ten seconds where the guest's work spends its time, at a
/// clock read a stage. `GUESTHOUSE_VERBOSE`, which logs everything, is left to the environment the
/// app was started in.
const TIMING_VARIABLE: &str = "GUESTHOUSE_TIMING";

/// What it takes to start the daemon for one VM.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DaemonStart {
    pub program: PathBuf,
    pub base: PathBuf,
    pub environment: BTreeMap<String, String>,
}

impl DaemonStart {
    /// `ram` and `vram` are the daemon's words for the guest's memory, as `16G`.
    pub fn new(context: &Context, slot: Slot, ram: &str, vram: Option<&str>) -> Self {
        let mut environment = BTreeMap::from([
            (SLOT_VARIABLE.to_owned(), slot.number().to_string()),
            ("GUESTHOUSE_RAM".to_owned(), ram.to_owned()),
        ]);
        if let Some(vram) = vram {
            environment.insert("GUESTHOUSE_VRAM".into(), vram.to_owned());
        }
        Self {
            program: context.paths.binary(DAEMON_PROGRAM),
            base: context.paths.runtime.clone(),
            environment,
        }
    }

    /// For a guest on the card at `pci`, which is `maker`'s. An NVIDIA card with no address is the one
    /// setup chose, which the daemon opens when it's told no other.
    pub fn on_card(self, maker: GpuMaker, pci: &str) -> Result<Self> {
        match maker {
            GpuMaker::Nvidia if pci.is_empty() => Ok(self),
            GpuMaker::Nvidia => Ok(self.on_nvidia_card(pci)),
            GpuMaker::Amd => Ok(self.on_amd_card(pci)),
            GpuMaker::Intel => Ok(self.on_intel_card(pci)),
        }
    }

    /// For a guest given an NVIDIA card by its address, which the daemon then opens instead of setup's.
    fn on_nvidia_card(mut self, pci: &str) -> Self {
        self.environment.insert(card_choice::NVIDIA_CARD_VARIABLE.to_owned(), pci.to_owned());
        self
    }

    /// For a guest on an AMD card, which the daemon then opens instead of the NVIDIA card.
    fn on_amd_card(mut self, pci: &str) -> Self {
        self.environment.insert(card_choice::AMD_CARD_VARIABLE.to_owned(), pci.to_owned());
        self
    }

    /// For a guest on an Intel card, which the daemon then opens instead of the NVIDIA card.
    fn on_intel_card(mut self, pci: &str) -> Self {
        self.environment.insert(card_choice::INTEL_CARD_VARIABLE.to_owned(), pci.to_owned());
        self.with_intel_test_log()
    }

    /// Intel's support is experimental, so a report of a run should say where the time goes. The
    /// daemon is told to say it every ten seconds, which costs a clock read a stage. It isn't told to
    /// log everything: that writes a line for each of the guest's messages on the thread that answers
    /// them, at hundreds of kilobytes a second, and a game waits for it. The log's warnings, summaries
    /// and the names of the guest's programs are enough to follow a run, and a cut keeps them.
    fn with_intel_test_log(mut self) -> Self {
        self.environment.insert(TIMING_VARIABLE.to_owned(), "1".to_owned());
        self
    }

    /// Where an Intel guest's desktop is drawn, as the app chose for this start: see
    /// [`crate::intel_desktop`]. The daemon follows the app's choice rather than its own environment.
    pub fn with_intel_desktop(mut self, desktop: Desktop) -> Self {
        self.environment.insert(DESKTOP_VARIABLE.to_owned(), desktop.value().to_owned());
        self
    }

    /// The vendor and device numbers the guest's bus shows for its render device this start, which
    /// AMD's daemon gives in its adapter header so DXGI and AMD's driver agree on the card (FSR 4's
    /// GPU check compares them).
    pub fn with_render_identity(mut self, identity: PciIdentity) -> Self {
        let value = format!("{:04x}:{:04x}", identity.vendor, identity.device);
        self.environment.insert(card_choice::RENDER_ID_VARIABLE.to_owned(), value);
        self
    }

    /// For a machine with a screen grant the daemon serves a mirror, a second viewer that only
    /// watches, for a program of the user's that shows the guest's screen itself. A machine with it
    /// off says nothing, so `GUESTHOUSE_MIRROR=1` in the app's own environment, which is passed on,
    /// still turns it on for every machine the app starts.
    pub fn with_mirror(mut self) -> Self {
        self.environment.insert(MIRROR_VARIABLE.to_owned(), "1".to_owned());
        self
    }

    /// For a machine allowed to start with no jail, on a PC that can't give it one.
    pub fn without_jail(mut self) -> Self {
        self.environment.insert(jail::VARIABLE.to_owned(), jail::OFF.to_owned());
        self
    }

    /// For a daemon that is not started with the memory open, but told the two files to make and
    /// hold: see [`MemoryFiles`].
    pub fn with_memory_files(mut self, files: &MemoryFiles) -> Self {
        self.environment.insert(RAM_VARIABLE.to_owned(), files.ram.display().to_string());
        self.environment.insert(WINDOW_VARIABLE.to_owned(), files.window.display().to_string());
        self
    }

    /// The program with its words and environment. It starts from a clean environment with only
    /// what [`passed_on`] keeps of the app's, and what this start sets.
    fn command(&self) -> Command {
        let mut command = Command::new(&self.program);
        command.arg(&self.base).env_clear().envs(passed_on(std::env::vars_os())).envs(&self.environment);
        command
    }

    /// Starts it with the guest's memory open, where it looks for it.
    pub fn spawn(&self, run_folder: &Path, memory: &GuestMemory) -> Result<Child> {
        // Readable too, as the daemon keeps its log under a limit and reads the newest part back.
        let output = File::options()
            .read(true)
            .write(true)
            .create(true)
            .truncate(true)
            .open(run_folder.join(OUTPUT_FILE))?;
        let mut command = self.command();
        memory.hand_to(&mut command);
        let spawned =
            detached(&mut command).stdin(Stdio::null()).stdout(output.try_clone()?).stderr(output).spawn()?;
        Ok(spawned)
    }
}

/// What the daemon keeps of the app's environment: the system's few, and Guesthouse's own settings
/// for it, as a user sets them in a shell. Not the memory files, as a variable left in someone's
/// shell would put the daemon on files while QEMU is on the descriptors, and not the jail's switch,
/// which only a start that allows no jail sets.
const PASSED_ON: [&str; 11] = [
    "PATH",
    "HOME",
    "USER",
    "LOGNAME",
    "LANG",
    "LC_ALL",
    "TZ",
    "XDG_RUNTIME_DIR",
    "LD_LIBRARY_PATH",
    "RUST_LOG",
    "RUST_BACKTRACE",
];
const OWN_PREFIX: &str = "GUESTHOUSE_";

fn passed_on(
    environment: impl Iterator<Item = (std::ffi::OsString, std::ffi::OsString)>,
) -> Vec<(std::ffi::OsString, std::ffi::OsString)> {
    let left_out = [RAM_VARIABLE, WINDOW_VARIABLE, jail::VARIABLE];
    environment
        .filter(|(name, _)| {
            let Some(name) = name.to_str() else { return false };
            (PASSED_ON.contains(&name) || name.starts_with(OWN_PREFIX)) && !left_out.contains(&name)
        })
        .collect()
}

/// A process group of its own, so that what it starts outlives the task, and the app can close at any
/// moment. A task can then also be stopped with everything it started.
pub fn detached(command: &mut Command) -> &mut Command {
    use std::os::unix::process::CommandExt;
    command.process_group(0)
}

fn words_of(file: &Path) -> Vec<Vec<u8>> {
    let data = fs::read(file).unwrap_or_default();
    data.split(|byte| *byte == 0).filter(|word| !word.is_empty()).map(<[u8]>::to_vec).collect()
}

/// Whether this process is this install's daemon for this slot. Its slot isn't in its arguments, so
/// that comes from its environment.
pub fn is_own_daemon(context: &Context, pid: &str, slot: Slot) -> bool {
    let folder = context.processes.join(pid);
    let words = words_of(&folder.join("cmdline"));
    let [program, base, ..] = &words[..] else { return false };
    let is_daemon = Path::new(OsStr::new(&*String::from_utf8_lossy(program))).ends_with(DAEMON_PROGRAM);
    let wanted = format!("{SLOT_VARIABLE}={}", slot.number());
    let names_slot = words_of(&folder.join("environ")).iter().any(|word| word == wanted.as_bytes());
    is_daemon && *base == context.paths.runtime.as_os_str().as_encoded_bytes() && names_slot
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::slots;
    use crate::testing::{Scratch, scratch_context};

    #[test]
    fn the_daemon_gets_the_guests_memory_and_its_slot() {
        let scratch = Scratch::new();
        let context = scratch_context(&scratch);
        let start = DaemonStart::new(&context, slots::number(2), "16G", Some("8G"));
        assert_eq!(start.environment["GUESTHOUSE_SLOT"], "2");
        assert_eq!(
            (start.environment["GUESTHOUSE_RAM"].as_str(), start.environment["GUESTHOUSE_VRAM"].as_str()),
            ("16G", "8G")
        );
        assert_eq!(start.base, context.paths.runtime);
        assert_eq!(context.paths.run_folder(slots::number(2)), start.base.join("run-2"));
    }

    #[test]
    fn a_guest_on_an_amd_card_names_it_and_one_on_nvidia_names_none() {
        let scratch = Scratch::new();
        let context = scratch_context(&scratch);
        let start = DaemonStart::new(&context, slots::first(), "16G", None);
        assert!(!start.environment.contains_key("GUESTHOUSE_AMD_CARD"));
        let start = start.on_card(GpuMaker::Amd, "0000:7c:00.0").unwrap();
        assert_eq!(start.environment["GUESTHOUSE_AMD_CARD"], "0000:7c:00.0");
    }

    #[test]
    fn the_render_identity_is_given_as_two_hex_numbers() {
        let scratch = Scratch::new();
        let context = scratch_context(&scratch);
        let start = DaemonStart::new(&context, slots::first(), "16G", None)
            .with_render_identity(crate::gpu_identity::AMD_RENDER);
        assert_eq!(start.environment["GUESTHOUSE_RENDER_ID"], "1002:7ffe");
    }

    #[test]
    fn the_apps_start_clears_memory_files_left_in_the_environment() {
        let scratch = Scratch::new();
        let context = scratch_context(&scratch);
        let envs = |start: &DaemonStart| {
            let command = start.command();
            command
                .get_envs()
                .map(|(name, value)| (name.to_owned(), value.map(OsStr::to_owned)))
                .collect::<Vec<_>>()
        };
        let start = DaemonStart::new(&context, slots::first(), "16G", None);
        let found = envs(&start);
        assert!(!found.iter().any(|(name, _)| name == RAM_VARIABLE || name == WINDOW_VARIABLE));
        let files = MemoryFiles { ram: "/dev/shm/ram".into(), window: "/dev/shm/window".into() };
        let found = envs(&start.with_memory_files(&files));
        let set = |name: &str, value: &str| (OsStr::new(name).to_owned(), Some(OsStr::new(value).to_owned()));
        assert!(found.contains(&set(RAM_VARIABLE, "/dev/shm/ram")));
        assert!(found.contains(&set(WINDOW_VARIABLE, "/dev/shm/window")));
    }

    #[test]
    fn the_daemon_gets_only_the_systems_variables_and_its_own() {
        let given = [
            ("PATH", "/usr/bin"),
            ("GH_TOKEN", "a secret"),
            ("SSH_AUTH_SOCK", "/run/user/1000/ssh"),
            ("GUESTHOUSE_VERBOSE", "1"),
            ("GUESTHOUSE_JAIL", "off"),
            (RAM_VARIABLE, "/dev/shm/ram"),
        ];
        let given = given.iter().map(|(name, value)| ((*name).into(), (*value).into()));
        let kept: Vec<String> =
            passed_on(given).into_iter().map(|(name, _)| name.to_string_lossy().into_owned()).collect();
        assert_eq!(kept, ["PATH", "GUESTHOUSE_VERBOSE"]);
        let scratch = Scratch::new();
        let context = scratch_context(&scratch);
        let start = DaemonStart::new(&context, slots::first(), "16G", None).without_jail();
        let command = start.command();
        let jail_off = command
            .get_envs()
            .any(|(name, value)| name == "GUESTHOUSE_JAIL" && value == Some(OsStr::new("off")));
        assert!(jail_off, "a start that allows no jail still says so");
    }

    #[test]
    fn a_guest_on_nvidia_names_no_card_and_one_on_intel_names_its_card_and_asks_for_timings() {
        let scratch = Scratch::new();
        let context = scratch_context(&scratch);
        let start = DaemonStart::new(&context, slots::first(), "16G", None);
        let on_nvidia = start.clone().on_card(GpuMaker::Nvidia, "").unwrap();
        assert_eq!(on_nvidia, start);
        let on_intel = start.clone().on_card(GpuMaker::Intel, "0000:00:02.0").unwrap();
        assert_eq!(on_intel.environment["GUESTHOUSE_INTEL_CARD"], "0000:00:02.0");
        assert_eq!(on_intel.environment["GUESTHOUSE_TIMING"], "1");
        assert!(!on_intel.environment.contains_key("GUESTHOUSE_VERBOSE"), "the whole log costs a game time");
        assert!(!on_intel.environment.contains_key("GUESTHOUSE_AMD_CARD"));
        let on_amd = start.on_card(GpuMaker::Amd, "0000:7c:00.0").unwrap();
        assert!(!on_amd.environment.contains_key("GUESTHOUSE_TIMING"), "only Intel's starts are timed");
    }

    #[test]
    fn a_guest_given_another_nvidia_card_names_it_and_nothing_else() {
        let scratch = Scratch::new();
        let context = scratch_context(&scratch);
        let start = DaemonStart::new(&context, slots::first(), "16G", None);
        let on_second = start.clone().on_card(GpuMaker::Nvidia, "0000:02:00.0").unwrap();
        assert_eq!(on_second.environment["GUESTHOUSE_NVIDIA_CARD"], "0000:02:00.0");
        let mut named = on_second.environment.clone();
        named.remove("GUESTHOUSE_NVIDIA_CARD");
        assert_eq!(named, start.environment, "no other maker's card and no timings");
    }

    #[test]
    fn a_mirror_is_served_when_the_machine_allows_it_or_the_apps_environment_asks() {
        let scratch = Scratch::new();
        let context = scratch_context(&scratch);
        let start = DaemonStart::new(&context, slots::first(), "16G", None);
        assert!(!start.environment.contains_key(MIRROR_VARIABLE), "off unless asked for");
        assert_eq!(start.clone().with_mirror().environment[MIRROR_VARIABLE], "1");
        let given = [(MIRROR_VARIABLE.into(), "1".into())].into_iter();
        let kept: Vec<_> = passed_on(given).into_iter().map(|(name, _)| name).collect();
        assert_eq!(kept, [MIRROR_VARIABLE], "the app's own environment still reaches the daemon");
    }

    #[test]
    fn with_no_cap_the_daemon_is_told_none() {
        let scratch = Scratch::new();
        let context = scratch_context(&scratch);
        let start = DaemonStart::new(&context, slots::first(), "16G", None);
        assert!(!start.environment.contains_key("GUESTHOUSE_VRAM"));
    }
}
