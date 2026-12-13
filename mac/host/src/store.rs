// SPDX-License-Identifier: GPL-2.0-or-later
//! The machine store: one folder per machine under the machines folder, each holding a
//! `machine.json` with the machine's settings. The store lists what is there and works out what
//! starting a machine needs from it.

use crate::launch::{DEFAULT_MODES, DEFAULT_SCALE, InstallerBoot, Launch};
use guesthouse_state_core::common::State;
use serde::{Deserialize, Serialize};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

/// The file in each machine's folder that holds its settings.
pub const MACHINE_FILE: &str = "machine.json";

/// Where the app keeps its things, under the user's home folder.
const SUPPORT_UNDER_HOME: &str = "Library/Application Support/Guesthouse";

/// Set to move everything the app keeps (machines, run folders, the agent's socket) somewhere
/// else, for trying the app without touching the real folder.
pub const SUPPORT_ENV: &str = "GUESTHOUSE_SUPPORT_DIR";

/// `~/Library/Application Support/Guesthouse`, or `None` without a home folder.
pub fn support_folder() -> Option<PathBuf> {
    if let Some(folder) = std::env::var_os(SUPPORT_ENV) {
        return Some(PathBuf::from(folder));
    }
    let home = std::env::var_os("HOME")?;
    Some(Path::new(&home).join(SUPPORT_UNDER_HOME))
}

/// The machines folder, `Machines` in the support folder.
pub fn default_folder() -> Option<PathBuf> {
    Some(support_folder()?.join("Machines"))
}

/// The run folder of machine `id`, beside the machines folder: the sockets, log and pid file of
/// a running machine. Kept short, since sockets live in it.
pub fn run_folder(machines: &Path, id: &str) -> PathBuf {
    machines.with_file_name("Run").join(id)
}

/// The mode of a machine's run folder and of the `Run` folder above it: this user only.
pub const RUN_FOLDER_MODE: u32 = 0o700;

/// Makes a machine's run folder (and the `Run` folder above it) readable by this user only. The
/// graphics process and QEMU make their sockets there under the process's umask, which leaves them
/// open to every user of the Mac, so the folder is what keeps them private. Done at every start, so
/// a folder an older version made with the default mode is closed too.
pub fn make_run_folder_private(run_dir: &Path) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    fs::create_dir_all(run_dir)?;
    for folder in [run_dir.parent(), Some(run_dir)].into_iter().flatten() {
        fs::set_permissions(folder, fs::Permissions::from_mode(RUN_FOLDER_MODE))?;
    }
    Ok(())
}

/// What a machine's `machine.json` holds.
#[derive(Deserialize)]
struct Settings {
    name: String,
    kind: String,
    cores: u32,
    memory_mb: u64,
    disk: String,
    #[serde(default)]
    frames: Option<String>,
    #[serde(default)]
    qmp: Option<String>,
    // What starting needs. A machine with no firmware files is one that something else runs.
    #[serde(default)]
    firmware_code: Option<String>,
    #[serde(default)]
    firmware_vars: Option<String>,
    #[serde(default)]
    stick: Option<String>,
    /// Set only while a machine is being installed.
    #[serde(default)]
    installer: Option<String>,
    #[serde(default)]
    answer_disc: Option<String>,
    /// The installer's kernel and initrd, taken from its disc, and its kernel line: set only
    /// while an installer that needs them runs.
    #[serde(default)]
    installer_kernel: Option<String>,
    #[serde(default)]
    installer_initrd: Option<String>,
    #[serde(default)]
    installer_command_line: Option<String>,
    #[serde(default)]
    modes: Option<Vec<String>>,
    /// Off unless the person turned it on: nothing listens for other devices by default.
    #[serde(default)]
    allow_remote_view: bool,
    /// A privacy choice, so off unless the person turned it on, as on the Linux host: no text
    /// crosses between the Mac's clipboard and a machine's.
    #[serde(default)]
    clipboard: bool,
    /// Sound for a machine, on unless the person turned it off, as on the Linux host. Off,
    /// the guest's sound card plays into nothing.
    #[serde(default = "default_on")]
    sound: bool,
    /// Whether the machine starts when Guesthouse opens at login.
    #[serde(default)]
    start_with_pc: bool,
    #[serde(default)]
    remote_port: Option<u16>,
    /// A Linux machine's processors in x86's memory ordering (`launch::ACCEL_TSO`), which FEX's
    /// x86 programs then run without ordering of their own. Off without the key; the app's
    /// Processor & Memory card sets it (`set_tso`).
    #[serde(default)]
    tso: bool,
    /// A Linux machine gives the memory its guest has free back to the Mac
    /// (`launch::BALLOON_DEVICE`). Off without the key; the app's Processor & Memory card sets it
    /// (`set_memory_give_back`).
    #[serde(default)]
    memory_give_back: bool,
    /// Host folder shared with this machine, or absent for none.
    #[serde(default)]
    shared_folder: Option<String>,
    /// Whether the guest can only read the shared folder.
    #[serde(default)]
    shared_folder_read_only: bool,
    /// Whether each start runs on disposable APFS clones without keeping changes.
    #[serde(default)]
    throwaway: bool,
    /// Whether an automatic snapshot is taken before risky changes.
    #[serde(default)]
    auto_snapshot: bool,
    /// Optional custom directory where the main disk image was stored.
    #[serde(default)]
    disk_folder: Option<String>,
    /// Extra virtual NVMe disks attached to this machine.
    #[serde(default)]
    extra_disks: Vec<crate::extra_disks::ExtraDisk>,
    /// Networking mode, port forwards, and optional custom MAC.
    #[serde(default)]
    network: crate::network::NetworkSettings,
    /// Virtual TPM 2.0 (`swtpm`) enabled for this machine.
    #[serde(default)]
    tpm: bool,
    /// Secure Boot firmware enabled for this machine.
    #[serde(default)]
    secure_boot: bool,
    /// Allows `ruxn-mcp` to list and control this machine (`guesthouse-vm mcp-screen`).
    #[serde(default)]
    allow_mcp: bool,
}

#[derive(Serialize, Debug, PartialEq, Eq)]
pub struct Machine {
    /// The machine's folder name, which names it to the agent and in its run folder.
    pub id: String,
    pub name: String,
    pub kind: String,
    pub cores: u32,
    pub memory_mb: u64,
    pub disk: String,
    /// The bootstrap name the machine's screen is published under, if it has one.
    pub frames: Option<String>,
    /// The QMP socket that takes the machine's input, if it has one.
    pub qmp: Option<String>,
    /// The socket of a Linux or Windows machine's clipboard port, if the agent starts it.
    pub clipboard: Option<String>,
    /// The socket of a Linux or Windows machine's guest agent port, if the agent starts it.
    pub guest_agent: Option<String>,
    /// Where it stands as the store knows it (always off); the agent knows better once it runs.
    pub state: State,
    /// The machine's own folder.
    pub folder: String,
    /// Whether the agent can start it: it names its firmware files.
    pub startable: bool,
    /// The display modes the device offers, as `WIDTHxHEIGHT@HZ`, the first being the one it
    /// starts in. Empty for a machine the app does not start, whose modes it cannot know.
    pub modes: Vec<String>,
    /// Whether the person allowed other devices to view this machine's screen.
    pub remote_view: bool,
    /// Whether the person turned on sharing copied text with this machine (`clipboard`).
    pub clipboard_shared: bool,
    /// Whether the machine's sound plays on the Mac (`sound`, on unless turned off).
    pub sound: bool,
    /// Whether the machine starts when Guesthouse opens at login (`start_with_pc`, off unless turned on).
    pub start_with_pc: bool,
    /// Whether a Linux machine gives its guest's free memory back to the Mac (`memory_give_back`):
    /// its start then needs less memory free than its whole size.
    pub memory_give_back: bool,
    /// Whether a Linux machine's processors run in x86's memory ordering from its next start (`tso`).
    pub tso: bool,
    /// The port the screen is shared on, once one has been chosen for this machine.
    pub remote_port: Option<u16>,
    /// Host folder shared with this machine, if set.
    pub shared_folder: Option<String>,
    /// Whether the shared folder is read-only to the guest.
    pub shared_folder_read_only: bool,
    /// WebDAV URL inside Windows (`http://10.0.2.4/<key>/`) when sharing is set up.
    pub share_address: Option<String>,
    /// Whether each start runs on disposable clones so disk/NVRAM changes are discarded on stop.
    pub throwaway: bool,
    /// Whether this throwaway copy deletes itself once a run finishes and stops.
    pub delete_when_stopped: bool,
    /// Whether an automatic snapshot is taken before risky changes.
    pub auto_snapshot: bool,
    /// Optional custom directory where the main disk image was stored.
    pub disk_folder: Option<String>,
    /// Extra virtual NVMe disks attached to this machine (paths resolved).
    pub extra_disks: Vec<crate::extra_disks::ExtraDisk>,
    /// Networking mode, port forwards, and optional custom MAC.
    pub network: crate::network::NetworkSettings,
    /// Saved Remote Desktop enabled flag (`remote-access.json`) for Windows guests.
    pub remote_desktop: Option<bool>,
    /// Saved SSH enabled flag (`remote-access.json`) for Windows or Linux guests.
    pub ssh: Option<bool>,
    /// Virtual TPM 2.0 enabled for this machine.
    pub tpm: bool,
    /// Secure Boot firmware enabled for this machine.
    pub secure_boot: bool,
    /// Whether `ruxn-mcp` is allowed to list and control this machine.
    pub allow_mcp: bool,
    #[serde(skip)]
    pub launch: Option<Launch>,
}

/// A folder that looked like a machine but could not be read, and why.
#[derive(Serialize, Debug, PartialEq, Eq)]
pub struct Skipped {
    pub folder: String,
    pub reason: String,
}

#[derive(Serialize, Debug, Default, PartialEq, Eq)]
pub struct Listing {
    pub machines: Vec<Machine>,
    pub skipped: Vec<Skipped>,
}

/// Lists the machines in `folder`, sorted by name. A missing folder means no machines yet.
/// Plain files are ignored; a folder whose `machine.json` is missing or broken is skipped and
/// reported, so one bad machine never hides the others.
pub fn list(folder: &Path) -> io::Result<Listing> {
    let entries = match fs::read_dir(folder) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Listing::default()),
        Err(error) => return Err(error),
    };

    let mut listing = Listing::default();
    for entry in entries {
        let path = entry?.path();
        if !path.is_dir() {
            continue;
        }
        match read_machine(&path) {
            Ok(machine) => listing.machines.push(machine),
            Err(reason) => listing.skipped.push(Skipped { folder: path.display().to_string(), reason }),
        }
    }
    listing.machines.sort_by(|a, b| a.name.cmp(&b.name));
    listing.skipped.sort_by(|a, b| a.folder.cmp(&b.folder));
    Ok(listing)
}

fn read_machine(folder: &Path) -> Result<Machine, String> {
    let text = fs::read_to_string(folder.join(MACHINE_FILE))
        .map_err(|error| format!("cannot read {MACHINE_FILE}: {error}"))?;
    let settings: Settings =
        serde_json::from_str(&text).map_err(|error| format!("{MACHINE_FILE} is not valid: {error}"))?;
    let id = folder.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
    let launch = launch_for(folder, &id, &settings);
    // A machine the agent starts gets its screen and input names made up; one run by hand
    // keeps what its file says.
    let (frames, qmp) = match &launch {
        Some(launch) => (
            settings.frames.or(Some(launch.frame_name.clone())),
            settings.qmp.or(Some(launch.input_socket.display().to_string())),
        ),
        None => (settings.frames, settings.qmp),
    };
    let memory_give_back = settings.kind == crate::launch::LINUX && settings.memory_give_back;
    let tso = settings.kind == crate::launch::LINUX && settings.tso;
    let shared_folder = settings.shared_folder.filter(|path| !path.is_empty());
    let share_address = if shared_folder.is_some() && settings.kind == crate::launch::WINDOWS {
        crate::share::existing_share_key(folder).map(|key| guesthouse_share_core::share_address(&key))
    } else {
        None
    };
    let delete_when_stopped = folder.join(crate::throwaway::DELETE_WHEN_STOPPED).exists();
    let disk_folder = settings.disk_folder.filter(|p| !p.trim().is_empty());
    let extra_disks = settings
        .extra_disks
        .into_iter()
        .map(|d| crate::extra_disks::ExtraDisk {
            path: resolve(folder, &d.path).display().to_string(),
            label: d.label,
            read_only: d.read_only,
        })
        .collect();
    let remote_access = crate::guest_manage::read_remote_access(folder);
    Ok(Machine {
        id,
        name: settings.name,
        kind: settings.kind,
        cores: settings.cores,
        memory_mb: settings.memory_mb,
        disk: resolve(folder, &settings.disk).display().to_string(),
        frames,
        qmp,
        clipboard: launch
            .as_ref()
            .filter(|launch| crate::launch::has_clipboard_port(&launch.kind))
            .map(|launch| launch.clipboard_socket.display().to_string()),
        guest_agent: launch
            .as_ref()
            .filter(|launch| crate::launch::has_clipboard_port(&launch.kind))
            .map(|launch| launch.guest_agent_socket.display().to_string()),
        state: State::Off,
        folder: folder.display().to_string(),
        startable: launch.is_some(),
        modes: launch.as_ref().map(|l| l.modes.clone()).unwrap_or_default(),
        remote_view: settings.allow_remote_view,
        clipboard_shared: settings.clipboard,
        sound: settings.sound,
        start_with_pc: settings.start_with_pc,
        memory_give_back,
        tso,
        remote_port: settings.remote_port,
        shared_folder,
        shared_folder_read_only: settings.shared_folder_read_only,
        share_address,
        throwaway: settings.throwaway,
        delete_when_stopped,
        auto_snapshot: settings.auto_snapshot,
        disk_folder,
        extra_disks,
        network: settings.network,
        remote_desktop: remote_access.remote_desktop,
        ssh: remote_access.ssh,
        tpm: settings.tpm,
        secure_boot: settings.secure_boot,
        allow_mcp: settings.allow_mcp,
        launch,
    })
}

/// Reads machine `id`'s `machine.json`, lets `edit` mutate it, and writes it back atomically.
pub(crate) fn update_settings_json(
    machines: &Path,
    id: &str,
    edit: impl FnOnce(&mut serde_json::Value) -> Result<(), String>,
) -> Result<(), String> {
    let machine = find(machines, id)?;
    let file = Path::new(&machine.folder).join(MACHINE_FILE);
    let text = fs::read_to_string(&file).map_err(|e| format!("Cannot read {MACHINE_FILE}: {e}"))?;
    let mut settings: serde_json::Value =
        serde_json::from_str(&text).map_err(|e| format!("{MACHINE_FILE} is not valid: {e}"))?;
    edit(&mut settings)?;
    guesthouse_basics::json_file::write_json(&file, &settings)
        .map_err(|e| format!("Cannot write {MACHINE_FILE}: {e}"))
}

/// Allows or forbids `ruxn-mcp` from listing and controlling machine `id`.
pub fn set_allow_mcp(machines: &Path, id: &str, on: bool) -> Result<(), String> {
    update_settings_json(machines, id, |settings| {
        settings["allow_mcp"] = on.into();
        Ok(())
    })
}

mod linux_switches;
pub use linux_switches::{set_memory_give_back, set_tso};

/// Updates machine `id`'s shared folder and read-only flag in `machine.json`. On Windows machines,
/// ensures `share.key` exists so the in-guest WebDAV address is known immediately.
pub fn set_shared_folder(
    machines: &Path,
    id: &str,
    folder: Option<&str>,
    read_only: bool,
) -> Result<(), String> {
    let machine = find(machines, id)?;
    let clean = folder.map(str::trim).filter(|path| !path.is_empty());
    if let Some(folder) = clean {
        let all = list(machines).map(|listing| listing.machines).unwrap_or_default();
        if let Some(problem) = crate::share::share_problem(machines.parent(), &all, folder) {
            return Err(problem);
        }
    }
    let file = Path::new(&machine.folder).join(MACHINE_FILE);
    let text = fs::read_to_string(&file).map_err(|e| format!("Cannot read {MACHINE_FILE}: {e}"))?;
    let mut settings: serde_json::Value =
        serde_json::from_str(&text).map_err(|e| format!("{MACHINE_FILE} is not valid: {e}"))?;
    match clean {
        Some(folder) => settings["shared_folder"] = folder.into(),
        None => settings["shared_folder"] = serde_json::Value::Null,
    }
    settings["shared_folder_read_only"] = read_only.into();
    guesthouse_basics::json_file::write_json(&file, &settings)
        .map_err(|e| format!("Cannot write {MACHINE_FILE}: {e}"))?;
    if clean.is_some() && machine.kind == crate::launch::WINDOWS {
        crate::share::share_key(Path::new(&machine.folder))
            .map_err(|e| format!("Cannot create share key: {e}"))?;
    }
    Ok(())
}

/// Whether the `machine.json` at `file` has the clipboard on. Off when the key is absent, or the
/// file is missing or not valid.
pub fn clipboard_enabled(file: &Path) -> bool {
    fs::read_to_string(file)
        .ok()
        .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok())
        .and_then(|settings| settings["clipboard"].as_bool())
        .unwrap_or(false)
}

fn default_on() -> bool {
    true
}

/// A path from `machine.json`: as it is when absolute, else inside the machine's own folder.
fn resolve(folder: &Path, path: &str) -> PathBuf {
    folder.join(path)
}

/// The installer's kernel for the firmware, when the machine names both its files.
fn installer_boot(folder: &Path, settings: &Settings) -> Option<InstallerBoot> {
    Some(InstallerBoot {
        kernel: resolve(folder, settings.installer_kernel.as_deref()?),
        initrd: resolve(folder, settings.installer_initrd.as_deref()?),
        command_line: settings.installer_command_line.clone().unwrap_or_default(),
    })
}

/// The file in a machine's folder that keeps the last mode its screen window had, which the
/// graphics process took.
pub const SCREEN_MODE_FILE: &str = "screen-mode";

/// The modes of a machine whose file names none. Both Linux and Windows guests start at the
/// size their screen window last had, with only the modes no larger behind it: a guest's driver
/// or compositor may take the largest whatever the order, as pvg-host's own window knows. With
/// no size kept, run.sh's largest comes first (`1920x1080@60`), so the guest starts at a size
/// worth showing before the window, if any, gives its own.
fn default_modes(folder: &Path) -> Vec<String> {
    let mut modes: Vec<String> = DEFAULT_MODES.iter().map(|mode| mode.to_string()).collect();
    modes.reverse();
    let last = fs::read_to_string(folder.join(SCREEN_MODE_FILE)).unwrap_or_default();
    let last = last.trim();
    if let Some((width, height)) = mode_size(last) {
        modes.retain(|mode| {
            mode_size(mode).is_some_and(|(w, h)| w <= width && h <= height)
                && mode_size(mode) != Some((width, height))
        });
        modes.insert(0, last.to_string());
    }
    modes
}

/// The width and height of `text` when it is a mode a guest can be given.
fn mode_size(text: &str) -> Option<(u32, u32)> {
    is_mode(text).then(|| {
        let (size, _) = text.split_once('@').unwrap_or_default();
        let (width, height) = size.split_once('x').unwrap_or_default();
        (width.parse().unwrap_or(0), height.parse().unwrap_or(0))
    })
}

/// Whether `text` is a mode a guest can be given: `WxH@R`, at least 320 by 200 and at most what
/// the graphics process offers (`screen_size::MOST_PIXELS`).
fn is_mode(text: &str) -> bool {
    let number = |text: &str| -> Option<u32> {
        (!text.is_empty() && text.len() <= 5 && text.bytes().all(|b| b.is_ascii_digit()))
            .then(|| text.parse().ok())
            .flatten()
    };
    let Some((size, hertz)) = text.split_once('@') else {
        return false;
    };
    let Some((width, height)) = size.split_once('x') else {
        return false;
    };
    let (most_width, most_height) = crate::screen_size::MOST_PIXELS;
    matches!(
        (number(width), number(height), number(hertz)),
        (Some(w), Some(h), Some(r)) if (320..=most_width).contains(&w)
            && (200..=most_height).contains(&h)
            && (1..=240).contains(&r)
    )
}

/// Keeps `mode`, which the graphics process of the machine in `folder` took for its screen
/// window, as the first mode of its next start. Nothing for a mode that is not one.
pub fn remember_screen_mode(folder: &Path, _kind: &str, mode: &str) -> io::Result<()> {
    if !is_mode(mode) {
        return Ok(());
    }
    // Through a file beside it renamed over it, so an agent starting the machine meanwhile reads
    // the old mode or the new one, never half of one.
    let next = folder.join(format!("{SCREEN_MODE_FILE}.new"));
    fs::write(&next, format!("{mode}\n"))?;
    fs::rename(&next, folder.join(SCREEN_MODE_FILE))
}

/// What starting needs, when the machine names its firmware files.
fn launch_for(folder: &Path, id: &str, settings: &Settings) -> Option<Launch> {
    let code = settings.firmware_code.as_deref()?;
    let vars = settings.firmware_vars.as_deref()?;
    let run_dir = run_folder(folder.parent()?, id);
    let modes = settings.modes.clone().unwrap_or_else(|| default_modes(folder));
    Some(Launch {
        kind: settings.kind.clone(),
        // The app says Sharp or Standard when it starts the machine.
        scale: DEFAULT_SCALE,
        // The Mac's, when the machine starts (agent).
        keyboard: None,
        // The QEMU's, when the machine starts (agent).
        sound: false,
        sound_on: settings.sound,
        // Asked for here; the agent leaves it off when its QEMU does not know it.
        tso: settings.kind == crate::launch::LINUX && settings.tso,
        memory_give_back: settings.kind == crate::launch::LINUX && settings.memory_give_back,
        kosm_rom: Some(folder.join(crate::launch::KOSM_ROM_FILE)).filter(|rom| rom.is_file()),
        host_socket: run_dir.join("host.sock"),
        host_control: run_dir.join("control.sock"),
        cores: settings.cores,
        memory_mb: settings.memory_mb,
        disk: resolve(folder, &settings.disk),
        firmware_code: resolve(folder, code),
        firmware_vars: resolve(folder, vars),
        stick: settings.stick.as_deref().map(|path| resolve(folder, path)),
        installer: settings.installer.as_deref().map(|path| resolve(folder, path)),
        answer_disc: settings.answer_disc.as_deref().map(|path| resolve(folder, path)),
        installer_boot: installer_boot(folder, settings),
        modes,
        frame_name: format!("guesthouse.{id}"),
        control_socket: run_dir.join("qmp.sock"),
        input_socket: run_dir.join("input.sock"),
        remote_socket: run_dir.join("remote.sock"),
        clipboard_socket: run_dir.join("clip.sock"),
        guest_agent_socket: run_dir.join("agent.sock"),
        shared_folder: None,
        extra_disks: settings
            .extra_disks
            .iter()
            .map(|d| crate::launch::ExtraDiskLaunch {
                path: resolve(folder, &d.path),
                read_only: d.read_only,
            })
            .collect(),
        network: settings.network.clone(),
        tpm_state: settings.tpm.then(|| folder.join(crate::security::TPM_DIR)),
        tpm_socket: settings.tpm.then(|| run_dir.join(crate::security::TPM_SOCKET)),
        secure_boot: settings.secure_boot,
        run_dir,
    })
}

/// A machine's folder, by its id.
pub fn default_folder_of(machines: &Path, id: &str) -> PathBuf {
    machines.join(id)
}

/// Reads one machine by its folder name, for the agent.
pub fn find(machines: &Path, id: &str) -> Result<Machine, String> {
    if id.is_empty() || id.contains('/') || id.starts_with('.') {
        return Err(format!("no machine called {id}"));
    }
    let folder = machines.join(id);
    if !folder.is_dir() {
        return Err(format!("no machine called {id}"));
    }
    read_machine(&folder)
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_run_folder_and_the_one_above_it_are_this_users_only() {
        use std::os::unix::fs::PermissionsExt;
        let base = std::env::temp_dir().join(format!("gh-run-mode-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let run = base.join("Run").join("win");
        // As an older version left them: open to everyone.
        fs::create_dir_all(&run).unwrap();
        fs::set_permissions(base.join("Run"), fs::Permissions::from_mode(0o755)).unwrap();
        fs::set_permissions(&run, fs::Permissions::from_mode(0o755)).unwrap();
        make_run_folder_private(&run).unwrap();
        let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&run), RUN_FOLDER_MODE);
        assert_eq!(mode(&base.join("Run")), RUN_FOLDER_MODE);
        let _ = fs::remove_dir_all(base);
    }

    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};

    /// A fresh empty folder for one test, under the system's temporary folder, removed when the
    /// test ends.
    struct Scratch(PathBuf);

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    impl std::ops::Deref for Scratch {
        type Target = Path;
        fn deref(&self) -> &Path {
            &self.0
        }
    }

    fn scratch() -> Scratch {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let name =
            format!("guesthouse-store-test-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed));
        let path = std::env::temp_dir().join(name);
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).unwrap();
        Scratch(path)
    }

    fn add_machine(store: &Path, folder: &str, json: &str) {
        let path = store.join(folder);
        fs::create_dir_all(&path).unwrap();
        fs::write(path.join(MACHINE_FILE), json).unwrap();
    }

    fn settings(name: &str) -> String {
        format!(
            r#"{{"name": "{name}", "kind": "windows", "cores": 4, "memory_mb": 8192, "disk": "/disks/{name}.img"}}"#
        )
    }

    #[test]
    fn missing_folder_is_empty() {
        let store = scratch();
        assert_eq!(list(&store.join("not-there")).unwrap(), Listing::default());
    }

    #[test]
    fn reads_a_machine_as_stopped() {
        let store = scratch();
        add_machine(&store, "win", &settings("Windows 11"));
        let listing = list(&store).unwrap();
        assert!(listing.skipped.is_empty());
        let machine = &listing.machines[0];
        assert_eq!(machine.name, "Windows 11");
        assert_eq!(machine.kind, "windows");
        assert_eq!(machine.cores, 4);
        assert_eq!(machine.memory_mb, 8192);
        assert_eq!(machine.disk, "/disks/Windows 11.img");
        assert_eq!(machine.state, State::Off);
        assert_eq!(machine.frames, None);
        assert_eq!(machine.qmp, None);
        assert_eq!(machine.clipboard, None, "a machine the agent does not start has no port");
        assert_eq!(machine.folder, store.join("win").display().to_string());
    }

    #[test]
    fn reads_screen_and_input() {
        let store = scratch();
        add_machine(
            &store,
            "win",
            r#"{"name": "W", "kind": "windows", "cores": 4, "memory_mb": 8192, "disk": "/d.img",
                "frames": "rmhost.frames", "qmp": "/run/rmhost-qmp.sock"}"#,
        );
        let listing = list(&store).unwrap();
        let machine = &listing.machines[0];
        assert_eq!(machine.frames.as_deref(), Some("rmhost.frames"));
        assert_eq!(machine.qmp.as_deref(), Some("/run/rmhost-qmp.sock"));
        let json = serde_json::to_value(&listing).unwrap();
        assert_eq!(json["machines"][0]["frames"], "rmhost.frames");
        assert_eq!(json["machines"][0]["qmp"], "/run/rmhost-qmp.sock");
    }

    #[test]
    fn missing_screen_and_input_cross_as_null() {
        let store = scratch();
        add_machine(&store, "win", &settings("Win"));
        let json = serde_json::to_value(list(&store).unwrap()).unwrap();
        assert!(json["machines"][0]["frames"].is_null());
        assert!(json["machines"][0]["qmp"].is_null());
    }

    #[test]
    fn sorts_by_name() {
        let store = scratch();
        add_machine(&store, "a", &settings("Zed"));
        add_machine(&store, "b", &settings("Alpha"));
        let names: Vec<_> = list(&store).unwrap().machines.into_iter().map(|m| m.name).collect();
        assert_eq!(names, ["Alpha", "Zed"]);
    }

    #[test]
    fn skips_broken_and_empty_folders_but_keeps_the_rest() {
        let store = scratch();
        add_machine(&store, "good", &settings("Good"));
        add_machine(&store, "broken", "{ not json");
        add_machine(&store, "short", r#"{"name": "Short"}"#);
        fs::create_dir_all(store.join("empty")).unwrap();
        let listing = list(&store).unwrap();
        assert_eq!(listing.machines.len(), 1);
        assert_eq!(listing.machines[0].name, "Good");
        let skipped: Vec<_> = listing.skipped.iter().map(|s| s.folder.clone()).collect();
        let expected: Vec<_> =
            ["broken", "empty", "short"].iter().map(|f| store.join(f).display().to_string()).collect();
        assert_eq!(skipped, expected);
        assert!(listing.skipped[1].reason.starts_with("cannot read"));
    }

    #[test]
    fn ignores_plain_files() {
        let store = scratch();
        fs::write(store.join(".DS_Store"), b"").unwrap();
        assert_eq!(list(&store).unwrap(), Listing::default());
    }

    #[test]
    fn listing_serialises_with_state_in_lowercase() {
        let store = scratch();
        add_machine(&store, "win", &settings("Win"));
        let json = serde_json::to_value(list(&store).unwrap()).unwrap();
        assert_eq!(json["machines"][0]["state"], "off");
        assert_eq!(json["skipped"], serde_json::json!([]));
    }

    #[test]
    fn an_installer_kernel_is_read_only_with_both_its_files() {
        let store = scratch();
        let machines = store.join("Machines");
        let file = |extra: &str| {
            format!(
                r#"{{"name": "U", "kind": "linux", "cores": 4, "memory_mb": 3072, "disk": "disk.img",
                    "firmware_code": "code.fd", "firmware_vars": "vars.fd"{extra}}}"#
            )
        };
        add_machine(
            &machines,
            "u",
            &file(
                r#", "installer_kernel": "boot/vmlinuz", "installer_initrd": "boot/initrd",
                    "installer_command_line": "autoinstall ---""#,
            ),
        );
        add_machine(&machines, "v", &file(r#", "installer_kernel": "boot/vmlinuz""#));
        let listing = list(&machines).unwrap().machines;
        let boot = listing[0].launch.as_ref().unwrap().installer_boot.clone();
        assert_eq!(
            boot,
            Some(InstallerBoot {
                kernel: machines.join("u/boot/vmlinuz"),
                initrd: machines.join("u/boot/initrd"),
                command_line: "autoinstall ---".into(),
            })
        );
        assert_eq!(listing[1].launch.as_ref().unwrap().installer_boot, None);
    }

    #[test]
    fn a_machine_with_firmware_files_can_be_started_and_gets_its_screen_and_input_names() {
        let store = scratch();
        add_machine(
            &store.join("Machines"),
            "win",
            r#"{"name": "W", "kind": "windows", "cores": 4, "memory_mb": 6144, "disk": "win.img",
                "firmware_code": "code.fd", "firmware_vars": "/abs/vars.fd",
                "stick": "stick.img", "option_rom": "pvgfb.rom", "modes": ["1024x768@60"]}"#,
        );
        let machines = store.join("Machines");
        let machine = list(&machines).unwrap().machines.remove(0);
        assert!(machine.startable);
        assert_eq!(machine.id, "win");
        let run = store.join("Run/win");
        assert_eq!(machine.frames.as_deref(), Some("guesthouse.win"));
        assert_eq!(machine.qmp, Some(run.join("input.sock").display().to_string()));
        assert_eq!(machine.modes, ["1024x768@60"]);
        // The app gives a Windows machine the clipboard's port, as it does a Linux one.
        assert_eq!(machine.clipboard, Some(run.join("clip.sock").display().to_string()));
        let launch = machine.launch.unwrap();
        // Relative names are inside the machine's folder, absolute ones stay as they are.
        assert_eq!(launch.disk, machines.join("win/win.img"));
        assert_eq!(launch.firmware_code, machines.join("win/code.fd"));
        assert_eq!(launch.firmware_vars, PathBuf::from("/abs/vars.fd"));
        assert_eq!(launch.stick, Some(machines.join("win/stick.img")));
        // An older version's option ROM is not used; Kosmodrom's is, when the folder has it.
        assert_eq!(launch.kosm_rom, None);
        fs::write(machines.join("win").join(crate::launch::KOSM_ROM_FILE), b"").unwrap();
        let launch = list(&machines).unwrap().machines.remove(0).launch.unwrap();
        assert_eq!(launch.kosm_rom, Some(machines.join("win").join(crate::launch::KOSM_ROM_FILE)));
        assert_eq!(launch.modes, ["1024x768@60"]);
        assert_eq!(launch.control_socket, run.join("qmp.sock"));
        assert_eq!(launch.cores, 4);
    }

    #[test]
    fn modes_default_to_run_sh_s_list_and_written_screen_names_win() {
        let store = scratch();
        let machines = store.join("Machines");
        add_machine(
            &machines,
            "win",
            r#"{"name": "W", "kind": "windows", "cores": 1, "memory_mb": 1, "disk": "d",
                "firmware_code": "c", "firmware_vars": "v", "frames": "mine.frames"}"#,
        );
        let machine = list(&machines).unwrap().machines.remove(0);
        assert_eq!(machine.frames.as_deref(), Some("mine.frames"));
        let modes = machine.launch.unwrap().modes;
        assert_eq!(modes, ["1920x1080@60", "1280x800@60", "1024x768@60", "640x480@60"]);
    }

    #[test]
    fn a_linux_machine_starts_largest_first_and_then_at_its_window_s_last_mode() {
        let store = scratch();
        let machines = store.join("Machines");
        add_machine(
            &machines,
            "deb",
            r#"{"name": "D", "kind": "linux", "cores": 1, "memory_mb": 1, "disk": "d",
                "firmware_code": "c", "firmware_vars": "v"}"#,
        );
        let modes = |machines: &Path| list(machines).unwrap().machines.remove(0).launch.unwrap().modes;
        assert_eq!(modes(&machines), ["1920x1080@60", "1280x800@60", "1024x768@60", "640x480@60"]);
        let folder = machines.join("deb");
        remember_screen_mode(&folder, "linux", "2560x1416@60").unwrap();
        assert_eq!(
            modes(&machines),
            ["2560x1416@60", "1920x1080@60", "1280x800@60", "1024x768@60", "640x480@60"]
        );
        // Behind a smaller one only what is no larger, once: the guest may take the largest.
        remember_screen_mode(&folder, "linux", "1280x800@60").unwrap();
        assert_eq!(modes(&machines), ["1280x800@60", "1024x768@60", "640x480@60"]);
        remember_screen_mode(&folder, "linux", "1600x700@60").unwrap();
        assert_eq!(modes(&machines), ["1600x700@60", "640x480@60"]);
        // What is no mode is neither written nor read.
        remember_screen_mode(&folder, "linux", "banana").unwrap();
        assert_eq!(modes(&machines)[0], "1600x700@60");
        fs::write(folder.join(SCREEN_MODE_FILE), "99999x1@60\n").unwrap();
        assert_eq!(modes(&machines)[0], "1920x1080@60");
    }

    #[test]
    fn only_a_linux_machine_whose_file_says_tso_true_asks_for_x86_ordering() {
        let store = scratch();
        let machines = store.join("Machines");
        for (id, kind, tso) in [
            ("on", "linux", r#", "tso": true"#),
            ("off", "linux", r#", "tso": false"#),
            ("none", "linux", ""),
            ("win", "windows", r#", "tso": true"#),
        ] {
            add_machine(
                &machines,
                id,
                &format!(
                    r#"{{"name": "{id}", "kind": "{kind}", "cores": 1, "memory_mb": 1, "disk": "d",
                        "firmware_code": "c", "firmware_vars": "v"{tso}}}"#
                ),
            );
        }
        let tso = |id: &str| find(&machines, id).unwrap().launch.unwrap().tso;
        assert!(tso("on"));
        assert!(!tso("off"));
        assert!(!tso("none"));
        assert!(!tso("win"));
    }

    #[test]
    fn only_a_linux_machine_whose_file_says_memory_give_back_true_gets_the_balloon() {
        let store = scratch();
        let machines = store.join("Machines");
        for (id, kind, key) in [
            ("on", "linux", r#", "memory_give_back": true"#),
            ("off", "linux", r#", "memory_give_back": false"#),
            ("none", "linux", ""),
            ("win", "windows", r#", "memory_give_back": true"#),
        ] {
            add_machine(
                &machines,
                id,
                &format!(
                    r#"{{"name": "{id}", "kind": "{kind}", "cores": 1, "memory_mb": 1, "disk": "d",
                        "firmware_code": "c", "firmware_vars": "v"{key}}}"#
                ),
            );
        }
        let both = |id: &str| {
            let machine = find(&machines, id).unwrap();
            (machine.memory_give_back, machine.launch.unwrap().memory_give_back)
        };
        assert_eq!(both("on"), (true, true));
        assert_eq!(both("off"), (false, false));
        assert_eq!(both("none"), (false, false));
        assert_eq!(both("win"), (false, false));
    }

    #[test]
    fn the_two_linux_switches_are_written_read_back_and_refused_for_windows() {
        let store = scratch();
        let machines = store.join("Machines");
        for (id, kind) in [("lin", "linux"), ("win", "windows")] {
            add_machine(
                &machines,
                id,
                &format!(
                    r#"{{"name": "{id}", "kind": "{kind}", "cores": 1, "memory_mb": 1, "disk": "d",
                        "firmware_code": "c", "firmware_vars": "v", "sound": false}}"#
                ),
            );
        }
        let both = |id: &str| {
            let machine = find(&machines, id).unwrap();
            let launch = machine.launch.unwrap();
            ((machine.tso, launch.tso), (machine.memory_give_back, launch.memory_give_back))
        };
        assert_eq!(both("lin"), ((false, false), (false, false)), "off without the keys");
        set_tso(&machines, "lin", true).unwrap();
        assert_eq!(both("lin"), ((true, true), (false, false)));
        set_memory_give_back(&machines, "lin", true).unwrap();
        assert_eq!(both("lin"), ((true, true), (true, true)));
        set_tso(&machines, "lin", false).unwrap();
        assert_eq!(both("lin"), ((false, false), (true, true)));
        let file: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(machines.join("lin").join(MACHINE_FILE)).unwrap())
                .unwrap();
        assert_eq!((file["tso"].as_bool(), file["memory_give_back"].as_bool()), (Some(false), Some(true)));
        assert_eq!(file["sound"], false, "every other setting stays");
        assert!(set_tso(&machines, "win", true).unwrap_err().contains("Linux"));
        assert!(set_memory_give_back(&machines, "win", true).is_err());
        let win = fs::read_to_string(machines.join("win").join(MACHINE_FILE)).unwrap();
        assert!(!win.contains("tso") && !win.contains("memory_give_back"), "nothing written for Windows");
        assert!(set_tso(&machines, "nobody", true).is_err());
    }

    #[test]
    fn a_windows_machine_starts_largest_first_and_remembers_screen_mode_without_duplicate_size() {
        let store = scratch();
        let folder = store.join("win");
        fs::create_dir_all(&folder).unwrap();
        assert_eq!(default_modes(&folder), ["1920x1080@60", "1280x800@60", "1024x768@60", "640x480@60"]);
        remember_screen_mode(&folder, "windows", "1920x1080@240").unwrap();
        assert!(folder.join(SCREEN_MODE_FILE).exists());
        assert_eq!(default_modes(&folder), ["1920x1080@240", "1280x800@60", "1024x768@60", "640x480@60"]);
        remember_screen_mode(&folder, "windows", "2560x1416@240").unwrap();
        assert_eq!(
            default_modes(&folder),
            ["2560x1416@240", "1920x1080@60", "1280x800@60", "1024x768@60", "640x480@60"]
        );
    }

    #[test]
    fn a_machine_with_only_one_firmware_file_is_not_startable() {
        let store = scratch();
        add_machine(
            &store,
            "half",
            r#"{"name": "H", "kind": "windows", "cores": 1, "memory_mb": 1, "disk": "d", "firmware_code": "c"}"#,
        );
        let machine = list(&store).unwrap().machines.remove(0);
        assert!(!machine.startable && machine.launch.is_none() && machine.frames.is_none());
    }

    #[test]
    fn find_takes_a_folder_name_and_nothing_that_climbs_out() {
        let store = scratch();
        add_machine(&store, "win", &settings("Win"));
        assert_eq!(find(&store, "win").unwrap().name, "Win");
        assert!(find(&store, "nobody").is_err());
        assert!(find(&store, "../win").is_err());
        assert!(find(&store, "").is_err());
        assert!(find(&store, ".hidden").is_err());
    }

    #[test]
    fn shared_folder_round_trips_and_creates_key_for_windows() {
        let root = scratch();
        let machines = root.join("Support/Machines");
        let shared = root.join("Shared");
        fs::create_dir_all(&shared).unwrap();
        add_machine(&machines, "win", &settings("Win"));
        set_shared_folder(&machines, "win", Some(&shared.display().to_string()), true).unwrap();
        let updated = find(&machines, "win").unwrap();
        assert_eq!(updated.shared_folder.as_deref(), Some(shared.to_string_lossy().as_ref()));
        assert!(updated.shared_folder_read_only);
        assert!(updated.share_address.as_deref().is_some_and(|a| a.starts_with("http://10.0.2.4/")));

        set_shared_folder(&machines, "win", None, false).unwrap();
        let cleared = find(&machines, "win").unwrap();
        assert_eq!(cleared.shared_folder, None);
        assert!(!cleared.shared_folder_read_only);
        assert_eq!(cleared.share_address, None);
    }
}
