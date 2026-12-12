// SPDX-License-Identifier: GPL-2.0-or-later
//! The steps themselves: getting the installer, making the machine's disk, running the guest's
//! installer with the answers we wrote, putting our driver in, and the first start.
//!
//! What touches the system outside this file is behind two traits: `Transport` (the network) and
//! `MachineControl` (making a disc, starting the machine, reading its serial port, the clock). The
//! tests give them stand-ins, so the whole sequence runs with no network and no guest. What cannot
//! be proved this way is a real guest's side of it, which has not been run.

use super::fetch::{self, FetchError, Outcome, Request, Transport};
use super::plan::{Guest, Step, space_needed_after_installer_gb};
use super::remote_access::RemoteAccess;
use super::runner::{Ended, Progress, Report, StepError, Steps};
use super::state::{InstallInfo, Source, StepStatus};
use super::{debian, driver, fedora, password, ubuntu, virtio_win, windows};
use crate::driver_update::{self, windows_task};
use crate::store::MACHINE_FILE;
use guesthouse_basics::json_file::write_json;
use std::fs::{self, File};
use std::path::{Path, PathBuf};

/// What the steps ask of the Mac that is not the network.
pub trait MachineControl {
    /// A disc image of `folder`'s files, with this volume label.
    fn make_disc(&mut self, folder: &Path, label: &str, out: &Path) -> Result<(), String>;
    /// A small FAT disk image holding `files`, for the guest to read.
    fn make_stick(&mut self, image: &Path, files: &[PathBuf]) -> Result<(), String>;
    /// Files of a disc image, by their paths on it, into `folder` under the same paths.
    fn extract(&mut self, image: &Path, names: &[&str], folder: &Path) -> Result<(), String>;
    /// The file `name` of a packed archive (`.tar.xz`) written to `out` as a sparse file, its
    /// runs of zeros left as holes: a disk image that is mostly empty takes only what it holds.
    fn unpack_disk(&mut self, archive: &Path, name: &str, out: &Path) -> Result<(), String>;
    /// A qcow2 image copied into the raw disk `out` by QEMU, its zeros left as holes.
    fn convert_disk(&mut self, image: &Path, out: &Path) -> Result<(), String>;
    /// One file of a Windows installer disc, by its path on it. Those discs are UDF, which
    /// `extract`'s tar does not read.
    fn read_windows_disc(&mut self, image: &Path, name: &str) -> Result<Vec<u8>, String>;
    /// Starts the machine as its file says.
    fn start(&mut self, id: &str) -> Result<(), String>;
    /// Where the machine stands (`running`, `stopped`, `failed`, ...) and why, if it failed.
    fn machine_state(&mut self, id: &str) -> (String, Option<String>);
    /// What the guest has said on its serial port: all of it, or at least the last few MiB.
    fn serial(&mut self, id: &str) -> String;
    /// Presses the key `qcode` names (`spc`) in the guest, as a person at its keyboard would.
    fn press_key(&mut self, id: &str, qcode: &str) -> Result<(), String>;
    /// The bytes the machine's disk has written since it started, when the machine can say.
    fn disk_written(&mut self, id: &str) -> Option<u64>;
    /// The bytes the machine has read from its installer disc since it started, when the machine
    /// can say.
    fn disc_read(&mut self, id: &str) -> Option<u64>;
    fn now_ms(&mut self) -> u64;
    fn sleep_ms(&mut self, ms: u64);
}

/// What one install is made with.
pub struct Setup {
    pub machines: PathBuf,
    pub id: String,
    pub guest: Guest,
    pub disk_gb: u64,
    /// The Mac user's short name, for the guest's account.
    pub mac_user: String,
    /// Optional custom account name; when `None`, derived from `mac_user`.
    pub account: Option<String>,
    /// Where downloads are kept.
    pub downloads: PathBuf,
    /// A folder of the driver's files to use instead of the published package (the lab's). It
    /// counts only for the guest whose files it holds (`lab_folder`): one setting names a
    /// folder for every guest, so a Linux package in it is not a Windows install's.
    pub driver_dir: Option<PathBuf>,
    /// The guest account's password, which only the answer files get.
    pub password: Option<String>,
    /// Whether to check the Mac has room for the whole install first; the stand-ins make nothing
    /// big, so they say no.
    pub check_space: bool,
    /// Folders to look for QEMU's firmware in.
    pub firmware_dirs: Vec<PathBuf>,
    /// The desktop a Linux machine gets.
    pub desktop: crate::install::ubuntu::Desktop,
    /// Remote Desktop / SSH options to enable during install.
    pub remote_access: RemoteAccess,
    /// Whether to install Lean Windows (debloated apps & policies).
    pub lean: bool,
}

mod linux;
mod windows_boot;

/// How often the serial port is read while waiting for the guest, and how long each wait may last.
const POLL_MS: u64 = 5_000;
const SYSTEM_INSTALL_MAX_MS: u64 = 3 * 3_600_000;
/// How long Ubuntu has to power off after saying it has finished.
const POWER_OFF_MAX_MS: u64 = 10 * 60_000;
const DRIVER_MAX_MS: u64 = 30 * 60_000;
const FIRST_START_MAX_MS: u64 = 20 * 60_000;
/// How long an Ubuntu machine must stay up after its first start to count as having come up.
const UBUNTU_UP_MS: u64 = 30_000;
/// Share of the usual time a wait is shown as done at most, so the bar never says finished early.
const GUESS_CEILING: f64 = 0.95;
/// What Ubuntu's own installer and the driver's step usually take on a Mac (2026-11-27: the
/// installer three and a half to four minutes, the driver half a minute), for the bar's guess.
/// The limits above stay as they are: these only say how fast the bar moves.
const UBUNTU_INSTALL_USUAL_MS: u64 = 5 * 60_000;
const UBUNTU_DRIVER_USUAL_MS: u64 = 2 * 60_000;
/// Debian's first start (the kernel of backports and a restart's worth of packages) and its driver
/// step, which brings the whole desktop as well, as Ubuntu's does.
const DEBIAN_INSTALL_USUAL_MS: u64 = 4 * 60_000;
const DEBIAN_DRIVER_USUAL_MS: u64 = 8 * 60_000;
/// The key of `machine.json` that names a Debian machine's packed image until its disk is made.
/// Not `installer`, which a start puts in the machine as a disc to boot from.
const DISK_IMAGE_KEY: &str = "disk_image";
const WINDOWS_COMPUTER_NAME: &str = "GUESTHOUSE";
const WINDOWS_EDITION: &str = "Windows 11 Pro";

pub struct RealSteps<'a> {
    pub setup: Setup,
    pub transport: &'a mut dyn Transport,
    pub control: &'a mut dyn MachineControl,
}

fn from_fetch(error: FetchError) -> StepError {
    StepError { code: error.code, message: error.message }
}

/// Sets and removes keys in the machine's `machine.json`, keeping every other.
pub fn set_keys(folder: &Path, changes: &[(&str, Option<&str>)]) -> Result<(), StepError> {
    let path = folder.join(MACHINE_FILE);
    let text =
        fs::read_to_string(&path).map_err(|e| StepError::new(format!("Cannot read {MACHINE_FILE}: {e}")))?;
    let mut settings: serde_json::Value = serde_json::from_str(&text)
        .map_err(|e| StepError::new(format!("{MACHINE_FILE} is not valid: {e}")))?;
    for (key, value) in changes {
        match value {
            Some(value) => settings[*key] = (*value).into(),
            None => {
                settings.as_object_mut().map(|object| object.remove(*key));
            }
        }
    }
    write_json(&path, &settings).map_err(|e| StepError::new(format!("Cannot write {MACHINE_FILE}: {e}")))
}

/// The installer the fetch named in the machine's file.
fn installer_of(folder: &Path) -> Option<PathBuf> {
    path_key(folder, "installer")
}

/// A path the machine's file holds under `key`.
fn path_key(folder: &Path, key: &str) -> Option<PathBuf> {
    let text = fs::read_to_string(folder.join(MACHINE_FILE)).ok()?;
    let settings: serde_json::Value = serde_json::from_str(&text).ok()?;
    settings[key].as_str().map(PathBuf::from)
}

/// Reads a firmware file, which QEMU's own folder may keep compressed.
fn read_firmware(path: &Path) -> Option<Vec<u8>> {
    if path.is_file() {
        return fs::read(path).ok();
    }
    let compressed = PathBuf::from(format!("{}.bz2", path.display()));
    let output = std::process::Command::new("bunzip2").arg("-c").arg(&compressed).output().ok()?;
    (compressed.is_file() && output.status.success()).then_some(output.stdout)
}

/// The folders a QEMU's firmware may be in: `share/qemu` of the prefix it is installed in, then
/// `pc-bios` beside it, where a QEMU run from its own build folder keeps it, and, for a QEMU in an
/// app bundle (`Contents/Helpers`), the bundle's own `Contents/Resources/qemu`.
pub fn firmware_dirs_of(qemu: &Path) -> Vec<PathBuf> {
    let Some(folder) = qemu.parent() else {
        return Vec::new();
    };
    let mut dirs: Vec<PathBuf> = folder.parent().map(|p| p.join("share/qemu")).into_iter().collect();
    dirs.push(folder.join("pc-bios"));
    dirs.extend(folder.parent().map(|p| p.join("Resources/qemu")));
    dirs
}

/// QEMU's firmware for ARM: the code and the empty variables, from the first folder that has them.
pub fn find_firmware(dirs: &[PathBuf]) -> Result<(Vec<u8>, Vec<u8>), StepError> {
    for dir in dirs {
        let code = read_firmware(&dir.join("edk2-aarch64-code.fd"));
        let vars = read_firmware(&dir.join("edk2-aarch64-vars.fd"))
            .or_else(|| read_firmware(&dir.join("edk2-arm-vars.fd")));
        if let (Some(code), Some(vars)) = (code, vars) {
            return Ok((code, vars));
        }
    }
    Err(StepError::coded("no_firmware", "QEMU's firmware for ARM (edk2) was not found next to QEMU."))
}

impl RealSteps<'_> {
    /// The lab's driver folder, when it holds `script`, the one file that says whose package a
    /// folder is (`guesthouse-guest-setup.exe` for Windows, `install.sh` for Linux).
    pub(super) fn lab_folder(&self, script: &str) -> Option<PathBuf> {
        self.setup.driver_dir.clone().filter(|dir| dir.join(script).is_file())
    }

    fn folder(&self) -> PathBuf {
        self.setup.machines.join(&self.setup.id)
    }

    /// A published image into the downloads' `folder`, checked against `checksum`, with its
    /// progress shown. None when the person stopped it.
    fn download(
        &mut self,
        folder: &str,
        url: &str,
        name: &str,
        checksum: &str,
        progress: Progress,
    ) -> Result<Option<PathBuf>, StepError> {
        let folder = self.setup.downloads.join(folder);
        let request = Request { url, folder: &folder, name, checksum, size: None };
        let outcome = fetch::download(self.transport, &request, &mut |done, total| {
            progress(Report::Bytes(done, Some(total)))
        })
        .map_err(from_fetch)?;
        Ok(match outcome {
            Outcome::Done(path) => Some(path),
            Outcome::Stopped => None,
        })
    }

    fn fetch(&mut self, info: &InstallInfo, progress: Progress) -> Result<Ended, StepError> {
        let installer = match (self.setup.guest, &info.source) {
            (Guest::Windows, Source::File { path }) => {
                windows::check_installer(Path::new(path)).map_err(|m| StepError::coded("bad_installer", m))?
            }
            (Guest::Windows, Source::Download) => {
                return Err(StepError::coded(
                    "choose_installer",
                    "Windows needs an installer you choose. Save the Windows 11 installer for ARM from Microsoft's page, then choose it here.",
                ));
            }
            (Guest::Ubuntu | Guest::Debian | Guest::Fedora, Source::File { path }) => {
                let path = PathBuf::from(path);
                if !path.is_file() {
                    return Err(StepError::coded(
                        "bad_installer",
                        format!("{} is not there.", path.display()),
                    ));
                }
                path
            }
            (Guest::Ubuntu, Source::Download) => {
                let sums = self
                    .transport
                    .text(&format!("{}{}", ubuntu::RELEASE_URL, ubuntu::SUMS_FILE))
                    .map_err(from_fetch)?;
                let image = ubuntu::pick_image(&sums).map_err(StepError::new)?;
                match self.download("ubuntu", &image.url, &image.name, &image.sha256, progress)? {
                    Some(path) => path,
                    None => return Ok(Ended::Stopped),
                }
            }
            (Guest::Debian, Source::Download) => {
                let sums = self
                    .transport
                    .text(&format!("{}{}", debian::RELEASE_URL, debian::SUMS_FILE))
                    .map_err(from_fetch)?;
                let image = debian::pick_image(&sums).map_err(StepError::new)?;
                match self.download("debian", &image.url, &image.name, &image.sha512, progress)? {
                    Some(path) => path,
                    None => return Ok(Ended::Stopped),
                }
            }
            (Guest::Fedora, Source::Download) => {
                // The checksum file is named for the compose, which the folder's listing says.
                let listing = self.transport.text(fedora::RELEASE_URL).map_err(from_fetch)?;
                let sums_name = fedora::sums_name(&listing).map_err(StepError::new)?;
                let sums = self
                    .transport
                    .text(&format!("{}{sums_name}", fedora::RELEASE_URL))
                    .map_err(from_fetch)?;
                let image = fedora::pick_image(&sums).map_err(StepError::new)?;
                match self.download("fedora", &image.url, &image.name, &image.sha256, progress)? {
                    Some(path) => path,
                    None => return Ok(Ended::Stopped),
                }
            }
        };
        // A cloud image becomes the machine's disk; it is no disc to start from.
        let cloud = matches!(self.setup.guest, Guest::Debian | Guest::Fedora);
        let key = if cloud { DISK_IMAGE_KEY } else { "installer" };
        set_keys(&self.folder(), &[(key, Some(&installer.display().to_string()))])?;
        // The driver comes with the installer, so a missing package stops the install here and
        // not an hour in. A folder named by the lab takes its place.
        if self.setup.guest == Guest::Windows && self.lab_folder(driver::SETUP).is_none() {
            driver::fetch_package(self.transport, &self.setup.downloads).map_err(from_fetch)?;
        }
        // Best-effort fetch of the WHQL-signed VirtIO drivers for Windows 11 ARM64: without the
        // network's the guest has no network, without the serial ports' no clipboard.
        if self.setup.guest == Guest::Windows {
            for virtio in virtio_win::DRIVERS {
                if let Err(err) = virtio.fetch(self.transport, &self.setup.downloads) {
                    eprintln!(
                        "guesthouse-install: windows {} driver skipped: {}",
                        virtio.purpose, err.message
                    );
                }
            }
        }
        // A Linux guest can be opened without it, so a package that is not there is said at the
        // driver step, where that is offered.
        if let Some(package) = linux::package_of(self.setup.guest)
            && self.lab_folder(driver::LINUX_SCRIPT).is_none()
        {
            let _ = driver::fetch_package_of(package, self.transport, &self.setup.downloads);
        }
        Ok(Ended::Done)
    }

    fn disk_path(&self) -> PathBuf {
        let folder = self.folder();
        fs::read_to_string(folder.join(MACHINE_FILE))
            .ok()
            .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok())
            .and_then(|json| json["disk"].as_str().map(|d| folder.join(d)))
            .unwrap_or_else(|| folder.join("disk.img"))
    }

    fn make_disk(&mut self) -> Result<Ended, StepError> {
        let folder = self.folder();
        fs::create_dir_all(&folder)
            .map_err(|e| StepError::new(format!("Cannot make {}: {e}", folder.display())))?;
        let disk = self.disk_path();
        let disk_parent = disk.parent().unwrap_or(&folder);
        fs::create_dir_all(disk_parent)
            .map_err(|e| StepError::new(format!("Cannot make {}: {e}", disk_parent.display())))?;
        let need = space_needed_after_installer_gb(self.setup.guest, self.setup.disk_gb);
        if let Some(free) = fetch::free_bytes(disk_parent).filter(|_| self.setup.check_space) {
            room_for(need, free)?;
        }
        if !disk.exists() {
            File::create(&disk)
                .and_then(|file| file.set_len(self.setup.disk_gb * 1024 * 1024 * 1024))
                .map_err(|e| StepError::new(format!("Cannot make the disk: {e}")))?;
        }
        if !folder.join("code.fd").exists() || !folder.join("vars.fd").exists() {
            let (code, vars) = find_firmware(&self.setup.firmware_dirs)?;
            fs::write(folder.join("code.fd"), code)
                .and_then(|()| fs::write(folder.join("vars.fd"), vars))
                .map_err(|e| StepError::new(format!("Cannot write the firmware: {e}")))?;
        }
        Ok(Ended::Done)
    }

    /// The answers on a disc, and for Windows the driver on a stick, then the machine started.
    fn start_installer(&mut self) -> Result<(), StepError> {
        let folder = self.folder();
        let answers = folder.join("answers");
        let _ = fs::remove_dir_all(&answers);
        fs::create_dir_all(&answers).map_err(|e| StepError::new(e.to_string()))?;
        let account = self
            .setup
            .account
            .clone()
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| windows::account_name(&self.setup.mac_user));
        let secret = self.setup.password.clone().ok_or_else(|| {
            StepError::coded(
                "password_missing",
                "Guesthouse no longer has the password it was to give this machine's account. Try again from the app, which has it.",
            )
        })?;
        password::check(&secret).map_err(|m| StepError::coded("password_invalid", m))?;
        // Setup's language, from the disc's own list: with none named Setup asks for it and
        // for the keyboard, and naming one the disc does not carry stops it.
        let ui_language = match self.setup.guest {
            Guest::Windows => installer_of(&folder)
                .and_then(|disc| self.control.read_windows_disc(&disc, windows::LANGUAGES_FILE).ok())
                .and_then(|text| windows::disc_ui_language(&text)),
            Guest::Ubuntu | Guest::Debian | Guest::Fedora => None,
        };
        let label = match self.setup.guest {
            Guest::Windows => {
                let text = windows::autounattend(&windows::Answers {
                    account: &account,
                    password: &secret,
                    computer_name: WINDOWS_COMPUTER_NAME,
                    edition: WINDOWS_EDITION,
                    ui_language: ui_language.as_deref(),
                    time_zone: Some(windows::host_time_zone()),
                    lean: self.setup.lean,
                });
                fs::write(answers.join("autounattend.xml"), text)
                    .map_err(|e| StepError::new(e.to_string()))?;
                if self.setup.lean {
                    fs::write(answers.join(crate::lean::SCRIPT), crate::lean::LEAN_SCRIPT)
                        .and_then(|()| {
                            fs::write(answers.join(crate::lean::DATA_ON_DISC), crate::lean::guest_data())
                        })
                        .map_err(|e| StepError::new(e.to_string()))?;
                    crate::lean::write_lean(&folder, true).map_err(|e| StepError::new(e.to_string()))?;
                }
                let dir = self
                    .lab_folder(driver::SETUP)
                    .or_else(|| driver::kept_package(&self.setup.downloads))
                    .ok_or_else(|| {
                        StepError::coded(
                            "no_driver",
                            "The driver's files were not found. Download them again.",
                        )
                    })?;
                let mut files = driver::package_files(&dir).map_err(|m| StepError::coded("no_driver", m))?;
                for virtio in virtio_win::DRIVERS {
                    files.extend(virtio.kept_files(&self.setup.downloads).unwrap_or_default());
                }
                // The first logon's script, the first start's display/ready script, the
                // start-time task's script and the pre-allocated status file go on the stick
                // beside the driver's files.
                let first_logon = folder.join(windows::FIRST_LOGON_FILE);
                let first_start = folder.join(windows::FIRST_START_FILE);
                let start_task = folder.join(windows_task::START_TASK_FILE);
                let status_file = folder.join(windows::STATUS_FILE);
                fs::write(&first_logon, windows::first_logon_script_with(self.setup.remote_access))
                    .map_err(|e| StepError::new(format!("Cannot write the first logon's script: {e}")))?;
                fs::write(&first_start, windows::first_start_script())
                    .map_err(|e| StepError::new(format!("Cannot write the first start's script: {e}")))?;
                fs::write(&start_task, windows_task::start_task_script())
                    .map_err(|e| StepError::new(format!("Cannot write the start-time task's script: {e}")))?;
                fs::write(&status_file, vec![0u8; windows::STATUS_BYTES])
                    .map_err(|e| StepError::new(format!("Cannot write the status file: {e}")))?;
                files.push(first_logon.clone());
                files.push(first_start.clone());
                files.push(start_task.clone());
                files.push(status_file.clone());
                // The clipboard's helper and its entries, plus the guest agent scripts, which first logon runs from the stick.
                let mut helper = Vec::new();
                for (name, text) in windows::clipboard_files() {
                    let path = folder.join(name);
                    fs::write(&path, text)
                        .map_err(|e| StepError::new(format!("Cannot write the clipboard's helper: {e}")))?;
                    helper.push(path);
                }
                for (name, text) in [
                    (
                        crate::guest_channel::scripts::WIN_AGENT_FILE,
                        crate::guest_channel::scripts::WIN_AGENT_SCRIPT,
                    ),
                    (
                        crate::guest_channel::scripts::WIN_INSTALL_FILE,
                        crate::guest_channel::scripts::WIN_INSTALL_SCRIPT,
                    ),
                ] {
                    let path = folder.join(name);
                    fs::write(&path, text)
                        .map_err(|e| StepError::new(format!("Cannot write the guest agent helper: {e}")))?;
                    helper.push(path);
                }
                files.extend(helper.iter().cloned());
                let made = self.control.make_stick(&folder.join("stick.img"), &files);
                for written in
                    [&first_logon, &first_start, &start_task, &status_file].into_iter().chain(&helper)
                {
                    let _ = fs::remove_file(written);
                }
                made.map_err(|m| StepError::coded("stick", m))?;
                set_keys(&folder, &[("stick", Some("stick.img"))])?;
                "GPUPV_SETUP"
            }
            Guest::Ubuntu => {
                self.ubuntu_answers(&answers, &account, &secret)?;
                // Its kernel from the installer the fetch named; a machine whose file names
                // none starts as its file says.
                if let Some(installer) = installer_of(&folder) {
                    self.ubuntu_installer_boot(&installer)?;
                }
                "CIDATA"
            }
            Guest::Debian | Guest::Fedora => {
                self.cloud_answers(&answers, &account, &secret)?;
                "CIDATA"
            }
        };
        if self.setup.remote_access.remote_desktop || self.setup.remote_access.ssh {
            let state = crate::guest_manage::RemoteAccessState {
                remote_desktop: (self.setup.guest == Guest::Windows)
                    .then_some(self.setup.remote_access.remote_desktop),
                ssh: Some(self.setup.remote_access.ssh),
            };
            crate::guest_manage::write_remote_access(&folder, &state).map_err(StepError::new)?;
        }
        self.control
            .make_disc(&answers, label, &folder.join("answers.iso"))
            .map_err(|m| StepError::coded("disc", m))?;
        set_keys(&folder, &[("answer_disc", Some("answers.iso"))])?;
        let _ = fs::remove_dir_all(&answers);
        self.control.start(&self.setup.id).map_err(StepError::new)
    }

    /// Waits for a line the guest says, or the machine to go wrong. `done` reads the serial text.
    /// The bar shows the time gone of `usual_ms`, at most `GUESS_CEILING`; `max_ms` is the limit.
    fn wait_for<T>(
        &mut self,
        max_ms: u64,
        usual_ms: u64,
        from: usize,
        progress: Progress,
        done: impl FnMut(&str) -> Option<Result<T, StepError>>,
    ) -> Result<Option<T>, StepError> {
        self.wait_for_watching(max_ms, usual_ms, from, progress, false, done)
    }

    /// As `wait_for`; with `watch_disk` it also tells the progress when the guest's disk has
    /// written nothing for a while (`Report::Quiet`), so a stuck install and a working one differ.
    fn wait_for_watching<T>(
        &mut self,
        max_ms: u64,
        usual_ms: u64,
        from: usize,
        progress: Progress,
        watch_disk: bool,
        mut done: impl FnMut(&str) -> Option<Result<T, StepError>>,
    ) -> Result<Option<T>, StepError> {
        let began = self.control.now_ms();
        let mut last_write = None;
        loop {
            let serial = self.control.serial(&self.setup.id);
            let heard = serial.get(from..).unwrap_or("");
            if let Some(answer) = done(heard) {
                return answer.map(Some);
            }
            let (state, why) = self.control.machine_state(&self.setup.id);
            if state == "failed" {
                return Err(StepError::new(
                    why.unwrap_or_else(|| "The machine stopped with an error.".into()),
                ));
            }
            let elapsed = self.control.now_ms() - began;
            if elapsed >= max_ms {
                return Err(StepError::coded(
                    "timeout",
                    format!("The guest did not finish in {} minutes.", max_ms / 60_000),
                ));
            }
            if watch_disk {
                let quiet = self.quiet_minutes(&mut last_write);
                progress(Report::Quiet(quiet));
            }
            if !progress(Report::Fraction((elapsed as f64 / usual_ms.max(1) as f64).min(GUESS_CEILING))) {
                return Ok(None);
            }
            self.control.sleep_ms(POLL_MS);
        }
    }

    /// The system installed from the installer and the answers disc. However the step ends, the
    /// disc is gone afterwards: the answers hold the account's password, nothing after this step
    /// reads them, and doing the step again makes a new disc.
    fn install_system(&mut self, progress: Progress) -> Result<Ended, StepError> {
        let ended = self.install_system_from_answers(progress);
        self.forget_answers()?;
        ended
    }

    /// An empty disk and firmware variables, each time the system is installed: after an install
    /// that stopped, Windows Setup found its own half-done copy on the disk and asked whether this
    /// was an upgrade, and the variables still named the old boot manager. Nothing on a disk being
    /// installed is worth keeping. A guest set up from a cloud image has no installer to fill an
    /// empty disk: its fresh disk is the image, which its first start then sets up.
    fn fresh_disk(&mut self) -> Result<(), StepError> {
        let folder = self.folder();
        let disk = self.disk_path();
        let size = self.setup.disk_gb * 1024 * 1024 * 1024;
        if matches!(self.setup.guest, Guest::Debian | Guest::Fedora) {
            self.image_disk(&folder, &disk, size)?;
        } else {
            File::create(&disk)
                .and_then(|file| file.set_len(size))
                .map_err(|e| StepError::new(format!("Cannot make the disk: {e}")))?;
        }
        let (_, vars) = find_firmware(&self.setup.firmware_dirs)?;
        fs::write(folder.join("vars.fd"), vars)
            .map_err(|e| StepError::new(format!("Cannot write the firmware: {e}")))
    }

    /// Takes the answers disc out of the machine's file, and its file off the Mac.
    fn forget_answers(&self) -> Result<(), StepError> {
        let folder = self.folder();
        set_keys(&folder, &[("answer_disc", None)])?;
        let _ = fs::remove_file(folder.join("answers.iso"));
        Ok(())
    }

    fn install_system_from_answers(&mut self, progress: Progress) -> Result<Ended, StepError> {
        self.fresh_disk()?;
        self.start_installer()?;
        let guest = self.setup.guest;
        let id = self.setup.id.clone();
        let usual = match guest {
            Guest::Windows => SYSTEM_INSTALL_MAX_MS,
            Guest::Ubuntu => UBUNTU_INSTALL_USUAL_MS,
            Guest::Debian | Guest::Fedora => DEBIAN_INSTALL_USUAL_MS,
        };
        if guest == Guest::Windows {
            self.pass_boot_prompt()?;
        }
        let heard = self.wait_for_watching(
            SYSTEM_INSTALL_MAX_MS,
            usual,
            0,
            progress,
            guest == Guest::Windows,
            |text| match guest {
                Guest::Windows => text.contains(windows::marker::SYSTEM_INSTALLED).then_some(Ok(())),
                Guest::Ubuntu if text.contains(ubuntu::FAILED) => Some(Err(StepError::coded(
                    "autoinstall",
                    "Ubuntu's installer reported an error. Its log is in the machine's serial.log.",
                ))),
                Guest::Debian | Guest::Fedora if text.contains(ubuntu::FAILED) => {
                    Some(Err(StepError::coded(
                        "autoinstall",
                        format!(
                            "{}'s first start reported an error. Its log is in the machine's serial.log.",
                            guest.title()
                        ),
                    )))
                }
                Guest::Ubuntu | Guest::Debian | Guest::Fedora => {
                    text.contains(ubuntu::FINISHED).then_some(Ok(()))
                }
            },
        )?;
        if heard.is_none() {
            return Ok(Ended::Stopped);
        }
        // A Linux guest powers itself off when it has finished; wait for that, so the next start is
        // its own.
        if guest.is_linux() {
            let began = self.control.now_ms();
            while self.control.machine_state(&id).0 != "off" {
                if self.control.now_ms() - began >= POWER_OFF_MAX_MS {
                    return Err(StepError::coded(
                        "timeout",
                        format!("{} did not turn itself off when it had finished.", guest.title()),
                    ));
                }
                self.control.sleep_ms(POLL_MS);
            }
        }
        Ok(Ended::Done)
    }

    fn install_driver(&mut self, progress: Progress) -> Result<Ended, StepError> {
        if self.setup.guest.is_linux() {
            return self.linux_driver(progress);
        }
        let heard = self.wait_for(DRIVER_MAX_MS, DRIVER_MAX_MS, 0, progress, |text| {
            if let Some(line) = text.lines().find(|l| l.contains(windows::marker::DRIVER_FAILED)) {
                let code = line.rsplit(' ').next().unwrap_or("").trim().to_string();
                return Some(Err(StepError {
                    message: format!("Windows turned the driver away with error {code}."),
                    code: Some(code),
                }));
            }
            text.contains(windows::marker::DRIVER_INSTALLED).then_some(Ok(()))
        })?;
        Ok(if heard.is_some() { Ended::Done } else { Ended::Stopped })
    }

    fn first_start(&mut self, info: &InstallInfo, progress: Progress) -> Result<Ended, StepError> {
        let folder = self.folder();
        set_keys(&folder, &[("installer", None), (DISK_IMAGE_KEY, None)])?;
        self.forget_answers()?;
        match self.setup.guest {
            Guest::Windows => {
                if info.status_of(Step::InstallDriver) == StepStatus::Skipped {
                    set_keys(&folder, &[("stick", None)])?;
                    let _ = fs::remove_file(folder.join("stick.img"));
                    return Ok(Ended::Done);
                }
                // On Try Again the stick still has the preceding failure. Wait for the next
                // sign-in's result, but accept a verified success even if it is already there.
                let previous = self.control.serial(&self.setup.id);
                let seen = display_failures(&previous).count();
                let heard = self
                    .wait_for(FIRST_START_MAX_MS, FIRST_START_MAX_MS, 0, progress, |text| {
                        if text.lines().any(|line| line.trim() == windows::marker::FIRST_START) {
                            return Some(Ok(text.to_owned()));
                        }
                        display_failures(text).nth(seen).map(|why| Err(display_error(why)))
                    })
                    .map_err(|error| {
                        if error.code.as_deref() == Some("timeout") {
                            display_failures(&previous).next_back().map(display_error).unwrap_or(error)
                        } else {
                            error
                        }
                    })?;
                if let Some(said) = heard {
                    // Its driver's version and its start-time task, as it reported them.
                    driver_update::note_install(&folder, &said);
                    set_keys(&folder, &[("stick", None)])?;
                    let _ = fs::remove_file(folder.join("stick.img"));
                    Ok(Ended::Done)
                } else {
                    Ok(Ended::Stopped)
                }
            }
            Guest::Ubuntu | Guest::Debian | Guest::Fedora => {
                let with_driver = info.status_of(Step::InstallDriver) == StepStatus::Done;
                set_keys(&folder, &[("stick", None)])?;
                self.linux_first_start(with_driver, progress)
            }
        }
    }
}

impl Steps for RealSteps<'_> {
    fn run(&mut self, step: Step, info: &InstallInfo, progress: Progress) -> Result<Ended, StepError> {
        match step {
            Step::Fetch => self.fetch(info, progress),
            Step::MakeDisk => self.make_disk(),
            Step::InstallSystem => self.install_system(progress),
            Step::InstallDriver => self.install_driver(progress),
            Step::FirstStart => self.first_start(info, progress),
        }
    }
}

fn display_failures(text: &str) -> impl DoubleEndedIterator<Item = &str> {
    text.lines().filter_map(|line| line.strip_prefix(windows::marker::DISPLAY_FAILED).map(str::trim))
}

fn display_error(why: &str) -> StepError {
    StepError::coded(
        "display_setup",
        format!("Windows could not set the Guesthouse display: {why}. Sign in to Windows again, then retry."),
    )
}

/// An error saying how much to free, when `free` bytes are fewer than `need` gigabytes.
fn room_for(need: u64, free: u64) -> Result<(), StepError> {
    if free / 1_000_000_000 >= need {
        return Ok(());
    }
    let more = need - free / 1_000_000_000;
    Err(StepError::coded(
        "no_space",
        format!(
            "Not enough room. This install needs {need} GB and this Mac has {} free: free {more} GB and try again.",
            fetch::gigabytes(free)
        ),
    ))
}

#[cfg(test)]
mod tests;
