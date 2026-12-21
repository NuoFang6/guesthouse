// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.0
//! New Machine modal actions: Install Windows/Linux (`Op::Install`), Custom Linux ISO / Use Disk (`create`), Import (`carry`).

use std::path::{Path, PathBuf};
use std::thread;

use guesthouse_core::install::plan::Guest;
use guesthouse_core::install::steps::firmware_dirs_of;
use guesthouse_core::install::ubuntu::Desktop;
use guesthouse_core::install::{machine, password, windows};
use guesthouse_core::protocol::{Op, Secret as WireSecret};
use guesthouse_core::tools::{self, Tool};
use guesthouse_core::{carry, create, lab};
use guesthouse_ui::areas::new_machine::{NewMachineAction, NewMachineField};
use guesthouse_ui::{FileFilter, PathKind, PathRequest};

use crate::app::App;
use crate::app::message::AppMsg;
use crate::shell::prefs::keychain_service;
use crate::view_model::devices::host_limits;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MacNewKind {
    Windows,
    Linux,
    LinuxIso,
    Disk,
    Import,
}

impl MacNewKind {
    pub const ALL: [Self; 5] = [Self::Windows, Self::Linux, Self::LinuxIso, Self::Disk, Self::Import];

    pub fn title(self) -> &'static str {
        match self {
            Self::Windows => "Install Windows",
            Self::Linux => "Express Linux Install",
            Self::LinuxIso => "Custom Linux ISO",
            Self::Disk => "Use an Existing Disk",
            Self::Import => "Import .guesthouse Machine",
        }
    }

    pub fn note(self) -> &'static str {
        match self {
            Self::Windows => "Windows 11 Pro ARM64 Express with Kosmodrom and Guesthouse Tools",
            Self::Linux => "Ubuntu, Debian or Fedora ARM64 with automatic setup and a graphics driver",
            Self::LinuxIso => {
                "Use the installer on an ARM64 UEFI ISO. Driver support varies by distribution."
            }
            Self::Disk => "Create a VM from an existing .img / .raw / .qcow2 disk image",
            Self::Import => "Import an exported .guesthouse bundle",
        }
    }
}

/// What Install Linux installs: one of the core's Linux guests (`Guest::LINUX`) and one of the
/// desktops the core takes for it (`Guest::desktops`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LinuxChoice {
    pub guest: Guest,
    pub desktop: Desktop,
}

impl Default for LinuxChoice {
    /// Ubuntu with GNOME, what the sheet installed before it offered a choice.
    fn default() -> Self {
        Self { guest: Guest::LINUX[0], desktop: Desktop::Gnome }
    }
}

mod windows_iso;
pub use windows_iso::WindowsDisc;

#[derive(Default)]
pub struct NewMachineState {
    pub open: bool,
    pub kind: Option<MacNewKind>,
    pub linux: LinuxChoice,
    pub name: String,
    pub source_path: String,
    pub windows_disc: WindowsDisc,
    pub microsoft: Option<&'static str>,
    pub place: String,
    pub cores: u32,
    pub ram_gb: u32,
    pub disk_gb: u32,
    pub user: String,
    pub password: String,
    pub show_password: bool,
    pub remote_desktop: bool,
    pub ssh: bool,
    pub lean: bool,
    pub creating: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PathFor {
    Disc,
    Place,
    ImportBundle,
}

impl NewMachineState {
    pub fn close(&mut self) {
        self.open = false;
        self.windows_disc = WindowsDisc::Empty;
        self.microsoft = None;
        self.password = String::new();
        self.show_password = false;
    }

    pub fn linux_account_problems(&self) -> (Option<String>, Option<String>) {
        (
            password::check_account(self.linux.guest, self.user.trim()).err(),
            password::check(&self.password).err(),
        )
    }

    pub fn linux_size_problem(&self, (cores, memory): (u32, u64)) -> Option<String> {
        if !matches!(self.kind, Some(MacNewKind::Linux | MacNewKind::LinuxIso)) {
            return None;
        }
        create::hardware_problems(self.cores, u64::from(self.ram_gb) * 1024, cores, memory).into_iter().next()
    }

    pub fn windows_ready(&self, (cores, memory): (u32, u64)) -> bool {
        matches!(self.windows_disc, WindowsDisc::Ready(..))
            && !self.source_path.is_empty()
            && (2..=cores).contains(&self.cores)
            && (4..=memory.saturating_sub(2048) / 1024).contains(&u64::from(self.ram_gb))
            && (64..=1024).contains(&self.disk_gb)
    }
}

pub fn open(app: &mut App) {
    if app.areas.new_machine.creating {
        app.areas.new_machine.open = true;
        return;
    }
    app.areas.new_machine = NewMachineState {
        open: true,
        kind: None,
        linux: LinuxChoice::default(),
        name: "Windows 11".into(),
        source_path: String::new(),
        windows_disc: WindowsDisc::Empty,
        microsoft: None,
        place: String::new(),
        cores: 4,
        ram_gb: 8,
        disk_gb: 64,
        user: String::new(),
        password: String::new(),
        show_password: false,
        remote_desktop: false,
        ssh: false,
        lean: false,
        creating: false,
    };
}

pub fn act(app: &mut App, action: NewMachineAction) {
    // The sheet stays as it is while it creates, as its greyed buttons say.
    if app.areas.new_machine.creating {
        return;
    }
    let (host_cores, host_mem_mb) = host_limits(app);
    let max_ram = ((host_mem_mb / 1024).saturating_sub(2) as u32).max(2);

    let windows = app.areas.new_machine.kind == Some(MacNewKind::Windows);
    match action {
        NewMachineAction::Pick(idx) => {
            if let Some(&kind) = MacNewKind::ALL.get(idx) {
                if kind == MacNewKind::Import {
                    app.areas.new_machine.close();
                    app.choose_paths(
                        PathRequest {
                            title: Some("Import Machine (.guesthouse)".into()),
                            filters: vec![FileFilter {
                                name: "Guesthouse Machine".into(),
                                suffixes: vec!["guesthouse".into()],
                            }],
                            ..PathRequest::new(
                                0,
                                PathKind::Open {
                                    folders: false,
                                    multiple: false,
                                    accept: Some("Import".into()),
                                },
                            )
                        },
                        super::PathFor::NewMachine(PathFor::ImportBundle),
                    );
                    return;
                }
                let st = &mut app.areas.new_machine;
                st.source_path.clear();
                st.windows_disc = WindowsDisc::Empty;
                st.microsoft = None;
                st.kind = Some(kind);
                st.remote_desktop = false;
                st.ssh = false;
                st.lean = false;
                if matches!(kind, MacNewKind::Linux | MacNewKind::LinuxIso) {
                    (st.cores, st.ram_gb, st.disk_gb) = machine::linux_sizes(host_cores, host_mem_mb);
                }
                if kind == MacNewKind::Linux && st.user.is_empty() && st.password.is_empty() {
                    let name = windows::mac_user().to_ascii_lowercase();
                    st.user = if password::check_account(st.linux.guest, &name).is_ok() {
                        name
                    } else {
                        "user".into()
                    };
                    st.password = password::generate();
                }
                if kind == MacNewKind::Windows {
                    st.user.clear();
                    st.password.clear();
                    let (cores, ram, disk) = machine::windows_sizes(host_cores, host_mem_mb);
                    st.cores = cores;
                    st.ram_gb = ram;
                    st.disk_gb = disk;
                }
                app.areas.new_machine.name = match kind {
                    MacNewKind::Windows => "Windows 11".into(),
                    MacNewKind::Linux => app.areas.new_machine.linux.guest.title().into(),
                    MacNewKind::LinuxIso => "Linux".into(),
                    MacNewKind::Disk => "Custom VM".into(),
                    MacNewKind::Import => unreachable!(),
                };
            }
        }
        NewMachineAction::ChooseSystem(n) => choose_system(&mut app.areas.new_machine, n),
        NewMachineAction::ChooseDesktop(n) => {
            let st = &mut app.areas.new_machine;
            if st.kind == Some(MacNewKind::Linux)
                && !st.creating
                && let Some(&desktop) = st.linux.guest.desktops().get(n)
            {
                st.linux.desktop = desktop;
            }
        }
        // Linux is downloaded when no file is chosen: Download goes back to that.
        NewMachineAction::DownloadDisc if app.areas.new_machine.kind == Some(MacNewKind::Linux) => {
            app.areas.new_machine.source_path.clear();
        }
        NewMachineAction::DownloadDisc
        | NewMachineAction::PasteWindowsLink(_)
        | NewMachineAction::TrustWindowsIso
            if windows =>
        {
            windows_iso::act(app, action)
        }
        NewMachineAction::Back => {
            let st = &mut app.areas.new_machine;
            st.kind = None;
            st.windows_disc = WindowsDisc::Empty;
            st.microsoft = None;
            st.password = String::new();
            st.user.clear();
            st.show_password = false;
        }
        NewMachineAction::Cancel => app.areas.new_machine.close(),
        NewMachineAction::ChooseDisc => {
            let mut request = PathRequest::new(
                0,
                PathKind::Open { folders: false, multiple: false, accept: Some("Choose".into()) },
            );
            let st = &app.areas.new_machine;
            if windows {
                request.title = Some("Choose a Windows 11 ARM64 ISO".into());
                request.filters =
                    vec![FileFilter { name: "Windows installer".into(), suffixes: vec!["iso".into()] }];
            } else {
                let title = match st.kind {
                    Some(MacNewKind::LinuxIso) => Some("Choose a bootable ARM64 UEFI Linux ISO"),
                    Some(MacNewKind::Linux) if st.linux.guest == Guest::Ubuntu => {
                        Some("Choose an Ubuntu ARM64 live server ISO")
                    }
                    _ => None,
                };
                if let Some(title) = title {
                    request.title = Some(title.into());
                    request.filters.push(FileFilter::new("Disc images", "iso"));
                }
            }
            app.choose_paths(request, super::PathFor::NewMachine(PathFor::Disc));
        }
        NewMachineAction::ChoosePlace => {
            app.choose_paths(
                PathRequest::new(
                    0,
                    PathKind::Open { folders: true, multiple: false, accept: Some("Choose Folder".into()) },
                ),
                super::PathFor::NewMachine(PathFor::Place),
            );
        }
        NewMachineAction::KeepPlace => app.areas.new_machine.place.clear(),
        NewMachineAction::Cores(delta) => {
            let st = &mut app.areas.new_machine;
            st.cores =
                st.cores.saturating_add_signed(delta).clamp(if windows { 2 } else { 1 }, host_cores.max(2));
        }
        NewMachineAction::Ram(delta) => {
            let st = &mut app.areas.new_machine;
            let min_ram = if windows { 4 } else { 2 };
            st.ram_gb = st.ram_gb.saturating_add_signed(delta).clamp(min_ram, max_ram.max(min_ram));
        }
        NewMachineAction::Disk(delta) => {
            let st = &mut app.areas.new_machine;
            st.disk_gb = st.disk_gb.saturating_add_signed(delta).clamp(if windows { 64 } else { 16 }, 1024);
        }
        NewMachineAction::ToggleRemoteDesktop if windows => {
            app.areas.new_machine.remote_desktop = !app.areas.new_machine.remote_desktop;
        }
        NewMachineAction::ToggleSsh if windows => {
            app.areas.new_machine.ssh = !app.areas.new_machine.ssh;
        }
        NewMachineAction::TogglePassword => {
            app.areas.new_machine.show_password = !app.areas.new_machine.show_password;
        }
        NewMachineAction::ToggleLean if windows => {
            app.areas.new_machine.lean = !app.areas.new_machine.lean;
        }
        NewMachineAction::Create => submit_create(app),
        _ => {}
    }
}

/// Install Linux's system: the name follows it until the person typed one of their own, a file
/// chosen for another system is let go, and a desktop the new one does not take becomes its first.
fn choose_system(st: &mut NewMachineState, n: usize) {
    let Some(&guest) = Guest::LINUX.get(n) else { return };
    if st.kind != Some(MacNewKind::Linux) || st.creating || guest == st.linux.guest {
        return;
    }
    if st.name.trim() == st.linux.guest.title() {
        st.name = guest.title().into();
    }
    st.source_path.clear();
    st.linux.guest = guest;
    let desktops = guest.desktops();
    if !desktops.contains(&st.linux.desktop) {
        st.linux.desktop = desktops[0];
    }
}

fn submit_create(app: &mut App) {
    let dir = app.machines_dir();
    let st = &app.areas.new_machine;
    let Some(kind) = st.kind else { return };
    if kind == MacNewKind::Windows && !st.windows_ready(host_limits(app)) {
        app.set_toast("Check the Windows ISO and the machine sizes before continuing.", true);
        return;
    }
    if let Some(problem) = st.linux_size_problem(host_limits(app)) {
        app.set_toast(problem, true);
        return;
    }
    if let Some(err) = create::name_problem(&dir, None, st.name.trim()) {
        app.set_toast(err, true);
        return;
    }

    match kind {
        MacNewKind::Windows | MacNewKind::Linux => {
            let express = kind == MacNewKind::Windows;
            if !express {
                let (user, password) = st.linux_account_problems();
                if let Some(problem) = user.or(password) {
                    app.set_toast(problem, true);
                    return;
                }
            }
            let keychain_id = if express {
                None
            } else {
                let mut id = [0u8; 16];
                // SAFETY: the buffer is writable for exactly id.len() bytes.
                unsafe { libc::arc4random_buf(id.as_mut_ptr().cast(), id.len()) };
                if !app.shell.keychain_save(
                    &keychain_service(app.custom_support_dir, Some(id)),
                    st.user.trim(),
                    &format!("Guesthouse — {}", st.name.trim()),
                    &st.password,
                ) {
                    app.set_toast(
                        "Could not save the password. Unlock your Mac keychain and try again.",
                        true,
                    );
                    return;
                }
                Some(id)
            };
            let file = (!st.source_path.is_empty()).then(|| st.source_path.clone());
            let disk_folder = (!st.place.is_empty()).then(|| st.place.clone());
            let guest = if kind == MacNewKind::Windows { Guest::Windows } else { st.linux.guest };
            let qemu =
                app.resolved_tool(guesthouse_core::tools::Tool::PvgQemu).or_else(|| app.resolved_qemu());
            let pvg_host = app.resolved_tool(guesthouse_core::tools::Tool::PvgHost);
            app.agent.send(Op::Install {
                name: st.name.trim().to_string(),
                guest: guest.name().into(),
                file,
                qemu,
                pvg_host,
                driver_dir: None,
                cores: Some(st.cores),
                memory_mb: Some(u64::from(st.ram_gb) * 1024),
                disk_gb: Some(u64::from(st.disk_gb)),
                desktop: (kind == MacNewKind::Linux).then(|| st.linux.desktop.word().into()),
                windows_express: express,
                keep_windows_auto_logon: false,
                windows_sha256: st.windows_disc.approved(),
                account: (!express).then(|| st.user.trim().to_string()),
                keychain_id,
                password: (!express).then(|| WireSecret(st.password.clone())),
                remote_desktop: Some(express && st.remote_desktop),
                ssh: Some(express && st.ssh),
                disk_folder,
                lean: Some(express && st.lean),
            });
            app.areas.new_machine.close();
            app.set_toast("Starting installation…", false);
        }
        MacNewKind::Disk | MacNewKind::LinuxIso => {
            if st.source_path.is_empty() {
                return;
            }
            let disk_gb = u64::from(st.disk_gb);
            let (host_cores, host_mem_mb) = host_limits(app);
            let firmware = firmware_dirs_for(app);
            let mut req = create::NewMachine {
                name: st.name.trim().to_string(),
                cores: st.cores,
                memory_mb: u64::from(st.ram_gb) * 1024,
                disk: PathBuf::from(&st.source_path),
                firmware_code: PathBuf::new(),
                firmware_vars: PathBuf::new(),
                disk_folder: (!st.place.is_empty()).then(|| PathBuf::from(&st.place)),
                host_memory_mb: host_mem_mb,
                host_cores,
            };
            // A clone on the same APFS volume; from another volume a full copy of the disk, at
            // 2.4 to 2.9 GB/s on this Mac's SSD and slower from an external one.
            let started = super::work::run(
                app,
                super::work::Key::NewMachine,
                super::work::Kind::Create,
                move || {
                    (req.firmware_code, req.firmware_vars) =
                        find_firmware_files(&firmware).map_err(|why| vec![why])?;
                    if kind == MacNewKind::LinuxIso {
                        create::create_linux_iso(&dir, &req, disk_gb)
                    } else {
                        create::create(&dir, &req)
                    }
                },
                move |app, res| {
                    app.areas.new_machine.creating = false;
                    match res {
                        Ok(id) => {
                            app.areas.new_machine.close();
                            app.selected = Some(id.clone());
                            app.reload_machines();
                            if kind == MacNewKind::LinuxIso {
                                app.start_machine(&id);
                                app.open_screen(&id);
                            } else {
                                app.set_toast("Created machine", false);
                            }
                        }
                        Err(errs) => app.set_toast(errs.join("; "), true),
                    }
                },
            );
            app.areas.new_machine.creating = started;
        }
        MacNewKind::Import => {}
    }
}

/// Homebrew's QEMU keeps its firmware here; the last place looked in.
pub const HOMEBREW_FIRMWARE: &str = "/opt/homebrew/share/qemu";

/// Where QEMU's firmware for ARM is looked for, in order, as the agent's install looks for it:
/// beside the QEMU the app starts (`firmware_dirs_of`: its prefix's `share/qemu`, `pc-bios`, and
/// for the app's own QEMU the bundle's `Contents/Resources/qemu`), the app bundle's own
/// `Resources/qemu`, `GUESTHOUSE_FIRMWARE_DIR` for a build that is not signed (`env_dir`), the
/// lab's folder, and Homebrew's last.
pub fn firmware_dirs(
    qemu: Option<&Path>,
    exe: Option<&Path>,
    env_dir: Option<PathBuf>,
    home: Option<&Path>,
) -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = qemu.map(firmware_dirs_of).unwrap_or_default();
    dirs.extend(
        exe.and_then(tools::helpers_beside)
            .and_then(|helpers| helpers.parent().map(|contents| contents.join("Resources/qemu"))),
    );
    dirs.extend(env_dir);
    dirs.extend(home.and_then(lab::firmware_dir));
    dirs.push(PathBuf::from(HOMEBREW_FIRMWARE));
    let mut seen = std::collections::HashSet::new();
    dirs.retain(|dir| seen.insert(dir.clone()));
    dirs
}

/// `firmware_dirs` for this app: the QEMU a start would take, its own program, the environment.
pub fn firmware_dirs_for(app: &App) -> Vec<PathBuf> {
    let qemu = app.resolved_tool(Tool::PvgQemu).or_else(|| app.resolved_tool(Tool::Qemu)).map(PathBuf::from);
    let exe = std::env::current_exe().and_then(std::fs::canonicalize).ok();
    let env_dir = (!app.shell.is_signed_build())
        .then(|| guesthouse_core::environment::development("GUESTHOUSE_FIRMWARE_DIR"))
        .flatten()
        .filter(|dir| !dir.is_empty())
        .map(PathBuf::from);
    let home = std::env::var_os("HOME").map(PathBuf::from);
    firmware_dirs(qemu.as_deref(), exe.as_deref(), env_dir, home.as_deref())
}

/// The code and variables files from the first folder in `dirs` that has both: the variables as
/// `edk2-aarch64-vars.fd` (the app bundle's name) or `edk2-arm-vars.fd` (QEMU's and Homebrew's).
/// The error names the files and every folder looked in.
pub fn find_firmware_files(dirs: &[PathBuf]) -> Result<(PathBuf, PathBuf), String> {
    for dir in dirs {
        let code = dir.join("edk2-aarch64-code.fd");
        let vars = ["edk2-aarch64-vars.fd", "edk2-arm-vars.fd"]
            .map(|name| dir.join(name))
            .into_iter()
            .find(|p| p.is_file());
        if let (true, Some(vars)) = (code.is_file(), vars) {
            return Ok((code, vars));
        }
    }
    let looked: Vec<String> = dirs.iter().map(|dir| dir.display().to_string()).collect();
    Err(format!(
        "QEMU's firmware for ARM was not found: edk2-aarch64-code.fd with edk2-aarch64-vars.fd or edk2-arm-vars.fd. Looked in {}.",
        looked.join(", ")
    ))
}

pub fn set_field(app: &mut App, field: NewMachineField, value: String) {
    match field {
        NewMachineField::Name => app.areas.new_machine.name = value,
        NewMachineField::User => app.areas.new_machine.user = value,
        NewMachineField::Password => app.areas.new_machine.password = value,
    }
}

pub fn chosen_path(app: &mut App, target: PathFor, paths: Vec<PathBuf>) {
    let Some(first) = paths.into_iter().next() else {
        return;
    };
    match target {
        PathFor::Disc if app.areas.new_machine.kind == Some(MacNewKind::Windows) => {
            windows_iso::choose(app, first);
        }
        PathFor::Disc => {
            app.areas.new_machine.source_path = first.to_string_lossy().into_owned();
        }
        PathFor::Place => {
            app.areas.new_machine.place = first.to_string_lossy().into_owned();
        }
        PathFor::ImportBundle => {
            let dir = app.machines_dir();
            let tx = app.tx.clone();
            thread::Builder::new()
                .name("import-bundle".into())
                .spawn(move || {
                    let res = carry::import(&dir, &first, None, None)
                        .map(|new_id| Some(format!("Imported '{new_id}'")));
                    let _ = tx.send(AppMsg::JobFinished {
                        label: "Import".into(),
                        machine: None,
                        install_info: None,
                        result: res,
                    });
                })
                .ok();
        }
    }
}
