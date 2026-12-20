//! Where everything lives. Nothing here is relative to a project folder, so an install can go anywhere.
//!
//! The data store is the only large thing, and `~/.config/guesthouse/store` can move it to another
//! disk. A VM's sockets go in the runtime folder, the log in the state folder, and QEMU and the
//! guest's files in the program folder.

use crate::firmware::Firmware;
use crate::linux::layout::{SOURCES_FOLDER, SOURCES_MARK};
use guesthouse_daemon::slot::Slot;
use rustix::process::getuid;
use std::collections::HashMap;
use std::env;
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

const STORE_VARIABLE: &str = "GUESTHOUSE_STORE";
const MACHINES_VARIABLE: &str = "GUESTHOUSE_MACHINES";
const PROGRAM_VARIABLE: &str = "GUESTHOUSE_PROGRAM";
const SHARED_MEMORY_VARIABLE: &str = "GUESTHOUSE_SHARED_MEMORY";
/// Keeps a second copy of the app clear of the first, whose VM it must not disturb.
const RUN_VARIABLE: &str = "RUN_DIR";
const QEMU_VARIABLE: &str = "QEMU";

const APP_FOLDER: &str = "guesthouse";
const STORE_POINTER: &str = "store";
const PARTS_FOLDER: &str = "parts";
const INSTALLED_PROGRAM: &str = "/usr/libexec/guesthouse";
const USER_PROGRAM: &str = ".local/lib/guesthouse/current";
/// What the program folder holds besides the binaries, which tells it from any other folder.
const PROGRAM_MARK: &str = "guest";
/// Where the program folder keeps a build of the display driver. A build from source has none.
const DISPLAY_DRIVER_FOLDER: &str = "display-driver";
/// Where the program folder keeps Microsoft's installer of OpenSSH for Windows, which a release brings
/// for a guest's SSH. A build from source may have none.
const OPENSSH_INSTALLER: &str = "openssh/OpenSSH-Win64.msi";
/// Where the program folder keeps virtio-win's serial driver, which a release brings for the agent's
/// own port in a Windows guest. A build from source may have none.
const SERIAL_DRIVER_FOLDER: &str = "windows-serial-driver";
/// Where it keeps virtio-win's network and disk drivers, which a release brings for a Windows guest's
/// virtio card and disk. A build from source may have none.
const VIRTIO_DRIVER_FOLDER: &str = "windows-virtio-drivers";
/// A file that tells the repo's guest folder from any other folder of that name.
const REPO_GUEST_MARK: &str = "setup.ps1";
/// Where the repo keeps the files that go into a Windows guest, which a program folder keeps as
/// `guest`.
const REPO_GUEST_FOLDER: &str = "guest/windows";
/// Where the repo keeps the sources of a Linux guest, which a program folder keeps as `linux`.
const REPO_SOURCES_FOLDER: &str = "guest/linux";
/// The recipes that come with the app, and the file that tells the repo's folder of them from another.
const RECIPES_FOLDER: &str = "recipes";
const RECIPES_MARK: &str = "README.md";
/// The user's own recipes, in the app's config folder.
const YOUR_RECIPES_FOLDER: &str = "recipes";
/// The plugins that come with the app, and the file that tells the repo's folder of them from another.
const PLUGINS_FOLDER: &str = "plugins";
const PLUGINS_MARK: &str = "README.md";
/// The user's own plugins, a folder for each, in the app's config folder.
const YOUR_PLUGINS_FOLDER: &str = "plugins";
/// The logs of plugins' programs, a folder for each machine, in the state folder: a machine's folder
/// is exported and copied, and a slot's notes go with the slot.
const PLUGIN_LOGS_FOLDER: &str = "plugin-logs";
/// The USB stream relay's output, in a machine's folder of logs.
const USB_STREAM_LOG: &str = "usb-stream.log";
/// The folders plugins' programs keep their own files in, one for each plugin, in the state folder, as
/// a plugin's own folder is what the user agreed to and must not change.
const PLUGIN_DATA_FOLDER: &str = "plugin-data";
const SHARED_MEMORY: &str = "/dev/shm";
/// Where the system makes each user's runtime folder, named by user id.
const USER_RUN_FOLDERS: &str = "/run/user";
const QEMU_PROGRAM: &str = "qemu/build/qemu-system-x86_64";
const SYSTEM_QEMU: &str = "qemu-system-x86_64";

/// The environment, as a value, so that a test can say what it holds.
#[derive(Debug, Clone, Default)]
pub struct Variables {
    set: HashMap<String, String>,
    /// Where the folders named by user id are. A test points it at a scratch folder.
    user_runs: PathBuf,
}

impl Variables {
    pub fn from_process() -> Self {
        Self { set: env::vars().collect(), user_runs: USER_RUN_FOLDERS.into() }
    }

    /// With no user folders, so that what a test says is all there is.
    pub fn of(pairs: &[(&str, &str)]) -> Self {
        let set = pairs.iter().map(|(name, value)| ((*name).to_owned(), (*value).to_owned())).collect();
        Self { set, user_runs: PathBuf::new() }
    }

    pub fn with_user_runs(self, folder: &Path) -> Self {
        Self { user_runs: folder.to_owned(), ..self }
    }

    fn get(&self, name: &str) -> Option<&str> {
        self.set.get(name).map(String::as_str).filter(|value| !value.is_empty())
    }

    fn folder(&self, name: &str) -> Option<PathBuf> {
        self.get(name).map(PathBuf::from)
    }

    /// `$NAME`, or `~/fallback` as the XDG rules say when it is unset.
    fn xdg(&self, name: &str, fallback: &str) -> PathBuf {
        self.folder(name).unwrap_or_else(|| self.home().join(fallback))
    }

    fn home(&self) -> PathBuf {
        self.folder("HOME").unwrap_or_default()
    }

    /// `$XDG_RUNTIME_DIR`, or else this user's folder under `/run/user` if the system made one, which a
    /// login over ssh may not say. Without either, the state folder is the next private place.
    fn runtime(&self) -> Option<PathBuf> {
        let own = self.user_runs.join(getuid().as_raw().to_string());
        let ours = fs::metadata(&own).is_ok_and(|found| found.is_dir() && found.uid() == getuid().as_raw());
        self.folder("XDG_RUNTIME_DIR").or_else(|| ours.then_some(own))
    }
}

/// Every folder and program the app uses.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Paths {
    /// The data store: machines, setup's files and the driver.
    pub store: PathBuf,
    pub machines: PathBuf,
    pub config: PathBuf,
    /// Where the log goes.
    pub state: PathBuf,
    /// The folder that holds each slot's run folder, and what the daemon is given as its base.
    pub runtime: PathBuf,
    /// The files that go into a Windows guest. See [`shipped_folder`].
    guest: PathBuf,
    /// The sources of a Linux guest. See [`shipped_folder`].
    linux: PathBuf,
    /// The recipes that come with the app. See [`shipped_folder`].
    recipes: PathBuf,
    /// The plugins that come with the app. See [`shipped_folder`].
    plugins: PathBuf,
    pub home: PathBuf,
    /// `$XDG_DATA_HOME`, where the desktop's launcher entries and icons go. It is not the app's own folder.
    pub data_home: PathBuf,
    /// The program folder: QEMU and the guest's files. It isn't in this repo, and the app runs plain
    /// VMs without it.
    pub program: PathBuf,
    /// What the app fetches for itself, each part in a folder of its own name. It's outside the
    /// program folder, which an update replaces.
    pub parts: PathBuf,
    /// Where this app's own programs are, which is beside the running one if it can say.
    pub binaries: PathBuf,
    pub shared_memory: PathBuf,
    pub qemu: PathBuf,
    /// A run folder given by hand, which marks this as a second instance. See [`Paths::second_instance`].
    pub own_run: Option<PathBuf>,
    pub firmware: Firmware,
}

/// What a slot's notes folder is called after its run folder's name.
const NOTES_SUFFIX: &str = "-notes";

/// Beside a slot's run folder, the app's own notes of what runs there: the pids it may signal, with
/// their start times, and the task's record. No jail is given this folder, so QEMU and the daemon,
/// which may write anything in the run folder, can't write a pid here for the app to signal.
pub fn notes_beside(run_folder: &Path) -> PathBuf {
    let name = run_folder.file_name().unwrap_or_default().to_string_lossy();
    run_folder.with_file_name(format!("{name}{NOTES_SUFFIX}"))
}

impl Paths {
    pub fn from_process() -> Self {
        let helpers = env::current_exe().ok().and_then(|path| Some(path.parent()?.to_owned()));
        Self::new(&Variables::from_process(), helpers.as_deref())
    }

    /// `running_from` is the folder of the running program, which an unpacked release runs from.
    pub fn new(variables: &Variables, running_from: Option<&Path>) -> Self {
        let config = variables.xdg("XDG_CONFIG_HOME", ".config").join(APP_FOLDER);
        let data_home = variables.xdg("XDG_DATA_HOME", ".local/share");
        let data = data_home.join(APP_FOLDER);
        let state = variables.xdg("XDG_STATE_HOME", ".local/state").join(APP_FOLDER);
        let parts = data.join(PARTS_FOLDER);
        let store = variables
            .folder(STORE_VARIABLE)
            .or_else(|| store_pointer(&config.join(STORE_POINTER), &variables.home()))
            .unwrap_or(data);
        let machines = variables.folder(MACHINES_VARIABLE).unwrap_or_else(|| store.join("machines"));
        // Sockets need a short path.
        let runtime =
            variables.runtime().map_or_else(|| state.join("runtime"), |folder| folder.join(APP_FOLDER));
        let program = program_folder(variables, running_from);
        Self {
            guest: shipped_folder(&program, running_from, PROGRAM_MARK, REPO_GUEST_FOLDER, REPO_GUEST_MARK),
            linux: shipped_folder(&program, running_from, SOURCES_FOLDER, REPO_SOURCES_FOLDER, SOURCES_MARK),
            recipes: shipped_folder(&program, running_from, RECIPES_FOLDER, RECIPES_FOLDER, RECIPES_MARK),
            plugins: shipped_folder(&program, running_from, PLUGINS_FOLDER, PLUGINS_FOLDER, PLUGINS_MARK),
            home: variables.home(),
            data_home,
            qemu: variables.folder(QEMU_VARIABLE).unwrap_or_else(|| qemu_program(variables, &program)),
            // When running out of the user's install, keep the stable `current` symlink path
            // instead of `/proc/self/exe`'s canonicalized version folder, so `.desktop` launchers
            // survive updates.
            binaries: match running_from {
                Some(here) if !same_folder(here, &program) => here.to_owned(),
                _ => program.clone(),
            },
            store,
            machines,
            config,
            state,
            runtime,
            program,
            parts,
            shared_memory: variables
                .folder(SHARED_MEMORY_VARIABLE)
                .unwrap_or_else(|| PathBuf::from(SHARED_MEMORY)),
            own_run: variables.folder(RUN_VARIABLE),
            firmware: Firmware::default(),
        }
    }

    /// A second instance runs beside a VM that is not its own, with its own run folder. It runs
    /// machines with no GPU and Windows installs up to their last shutdown. The GPU's steps find VMs
    /// by program, not by run folder, so it never takes them: they would stop the other VM.
    pub fn second_instance(&self) -> bool {
        self.own_run.is_some()
    }

    /// Where the desktop looks for launcher entries of this user.
    pub fn applications(&self) -> PathBuf {
        self.data_home.join("applications")
    }

    /// Where this user's icons are, in the size the helper gives.
    pub fn icons(&self) -> PathBuf {
        self.data_home.join("icons/hicolor/48x48/apps")
    }

    pub fn run_folder(&self, slot: Slot) -> PathBuf {
        self.own_run.clone().unwrap_or_else(|| slot.run_folder(&self.runtime))
    }

    /// The app's own notes for a slot: see [`notes_beside`].
    pub fn notes_folder(&self, slot: Slot) -> PathBuf {
        notes_beside(&self.run_folder(slot))
    }

    /// A file in shared memory, like `ram`, `iomem` or `display`.
    pub fn shared_file(&self, name: &str, slot: Slot) -> PathBuf {
        let path = slot.shared_file(name);
        self.shared_memory.join(path.file_name().unwrap_or_default())
    }

    pub fn log_file(&self) -> PathBuf {
        self.state.join("guesthouse.log")
    }

    pub fn setup_folder(&self) -> PathBuf {
        self.store.join("setup")
    }

    pub fn setup_file(&self) -> PathBuf {
        self.setup_folder().join("setup.json")
    }

    pub fn prefs_file(&self) -> PathBuf {
        self.config.join("app.json")
    }

    /// The files that go into a Windows guest.
    pub fn guest_files(&self) -> PathBuf {
        self.guest.clone()
    }

    /// The built display driver, if this program folder has one.
    pub fn display_driver(&self) -> PathBuf {
        self.program.join(DISPLAY_DRIVER_FOLDER)
    }

    /// OpenSSH's installer for a Windows guest, if this program folder has it.
    pub fn openssh_installer(&self) -> PathBuf {
        self.program.join(OPENSSH_INSTALLER)
    }

    /// virtio-win's serial driver for a Windows guest, if this program folder has it.
    pub fn serial_driver(&self) -> PathBuf {
        self.program.join(SERIAL_DRIVER_FOLDER)
    }

    /// virtio-win's network and disk drivers for a Windows guest, if this program folder has them.
    pub fn virtio_drivers(&self) -> PathBuf {
        self.program.join(VIRTIO_DRIVER_FOLDER)
    }

    /// The recipes that come with the app, which may not be there.
    pub fn shipped_recipes(&self) -> PathBuf {
        self.recipes.clone()
    }

    /// The user's own recipes, a file for each. The folder is theirs to make.
    pub fn your_recipes(&self) -> PathBuf {
        self.config.join(YOUR_RECIPES_FOLDER)
    }

    /// The plugins that come with the app, which may not be there.
    pub fn shipped_plugins(&self) -> PathBuf {
        self.plugins.clone()
    }

    /// The user's own plugins, a folder for each. The folder is made when the first is added.
    pub fn your_plugins(&self) -> PathBuf {
        self.config.join(YOUR_PLUGINS_FOLDER)
    }

    /// Where a machine's plugins' programs write, by the machine's id.
    pub fn plugin_logs(&self, machine: &str) -> PathBuf {
        self.state.join(PLUGIN_LOGS_FOLDER).join(machine)
    }

    /// What the USB stream relay wrote on this machine, the newest run's, beside the plugins' logs.
    pub fn usb_stream_log(&self, machine: &str) -> PathBuf {
        self.plugin_logs(machine).join(USB_STREAM_LOG)
    }

    /// Where a plugin's program keeps its own files, by the plugin's id.
    pub fn plugin_data(&self, plugin: &str) -> PathBuf {
        self.state.join(PLUGIN_DATA_FOLDER).join(plugin)
    }

    /// The values of plugins' settings that are the app's, not a machine's.
    pub fn plugin_settings(&self) -> PathBuf {
        self.config.join(guesthouse_plugins_core::APP_FILE)
    }

    /// The sources of a Linux guest.
    pub fn linux_sources(&self) -> PathBuf {
        self.linux.clone()
    }

    /// Whether the program folder brought the guest's files, rather than a build of the repo. A
    /// program folder comes with the rest of what a GPU needs, and the repo doesn't.
    pub fn guest_files_in_program(&self) -> bool {
        self.guest == self.program.join(PROGRAM_MARK) && self.guest.is_dir()
    }

    /// A file in the program folder.
    pub fn helper(&self, name: &str) -> PathBuf {
        self.program.join(name)
    }

    /// One of this app's own programs.
    pub fn binary(&self, name: &str) -> PathBuf {
        self.binaries.join(name)
    }
}

/// The first line of the pointer file, which can start with `~/`.
fn store_pointer(pointer: &Path, home: &Path) -> Option<PathBuf> {
    let text = fs::read_to_string(pointer).ok()?;
    let line = text.lines().next()?.trim();
    match line {
        "" => None,
        _ => Some(line.strip_prefix("~/").map_or_else(|| line.into(), |rest| home.join(rest))),
    }
}

/// The QEMU that comes with the program folder, or else the system's, which runs plain VMs.
fn qemu_program(variables: &Variables, program: &Path) -> PathBuf {
    let own = program.join(QEMU_PROGRAM);
    if own.exists() {
        return own;
    }
    let path = variables.get("PATH").unwrap_or_default();
    let system = env::split_paths(&path).map(|folder| folder.join(SYSTEM_QEMU)).find(|file| file.exists());
    system.unwrap_or(own)
}

/// The program folder's `name`, or else the repo's if this is a build of it, which is found by going
/// up from the running program. `mark` is a file that says it's the repo's folder of that name.
/// `name` is the folder's name in a program folder, `in_repo` its path in a checkout of the repo.
fn shipped_folder(
    program: &Path,
    running_from: Option<&Path>,
    name: &str,
    in_repo: &str,
    mark: &str,
) -> PathBuf {
    let own = program.join(name);
    if own.is_dir() {
        return own;
    }
    let is_repo = |folder: &&Path| folder.join(in_repo).join(mark).is_file();
    let repo = running_from.and_then(|start| start.ancestors().find(is_repo));
    repo.map_or(own, |folder| folder.join(in_repo))
}

fn program_folder(variables: &Variables, running_from: Option<&Path>) -> PathBuf {
    if let Some(folder) = variables.folder(PROGRAM_VARIABLE) {
        return folder;
    }
    let here = running_from.filter(|folder| folder.join(PROGRAM_MARK).is_dir());
    let user = variables.home().join(USER_PROGRAM);
    // The app's menu entry names the install by its link, and a VM it starts is known by that
    // path. A tool run from a terminal out of the same install has to name it the same way.
    if here.is_some_and(|here| same_folder(here, &user)) {
        return user;
    }
    here.map(Path::to_owned)
        .or_else(|| user.join(PROGRAM_MARK).is_dir().then_some(user))
        .unwrap_or_else(|| PathBuf::from(INSTALLED_PROGRAM))
}

/// Whether two paths lead to one folder, as a link and what it points at do.
fn same_folder(one: &Path, other: &Path) -> bool {
    match (one.canonicalize(), other.canonicalize()) {
        (Ok(one), Ok(other)) => one == other,
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::Scratch;

    fn slot(number: &str) -> Slot {
        Slot::parse(Some(number)).unwrap()
    }

    #[test]
    fn with_no_qemu_of_its_own_the_systems_is_used() {
        let folder = env::temp_dir().join(format!("gh-paths-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("qemu-system-x86_64"), "").unwrap();
        let path = folder.to_string_lossy().into_owned();
        let paths = Paths::new(&Variables::of(&[("HOME", "/h"), ("PATH", &path)]), None);
        assert_eq!(paths.qemu, folder.join("qemu-system-x86_64"));
        std::fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn everything_follows_the_xdg_folders() {
        let variables = Variables::of(&[
            ("HOME", "/h"),
            ("XDG_DATA_HOME", "/data"),
            ("XDG_STATE_HOME", "/state"),
            ("XDG_CONFIG_HOME", "/config"),
            ("XDG_RUNTIME_DIR", "/run/user/1"),
        ]);
        let paths = Paths::new(&variables, None);
        assert_eq!(paths.store, Path::new("/data/guesthouse"));
        assert_eq!(paths.machines, Path::new("/data/guesthouse/machines"));
        assert_eq!(paths.log_file(), Path::new("/state/guesthouse/guesthouse.log"));
        assert_eq!(paths.prefs_file(), Path::new("/config/guesthouse/app.json"));
        assert_eq!(paths.run_folder(slot("0")), Path::new("/run/user/1/guesthouse/run"));
        assert_eq!(paths.run_folder(slot("2")), Path::new("/run/user/1/guesthouse/run-2"));
    }

    #[test]
    fn unset_folders_fall_back_under_home() {
        let paths = Paths::new(&Variables::of(&[("HOME", "/h")]), None);
        assert_eq!(paths.store, Path::new("/h/.local/share/guesthouse"));
        assert_eq!(paths.state, Path::new("/h/.local/state/guesthouse"));
        assert_eq!(paths.config, Path::new("/h/.config/guesthouse"));
        assert_eq!(paths.runtime, Path::new("/h/.local/state/guesthouse/runtime"));
    }

    #[test]
    fn with_no_runtime_variable_the_users_own_folder_is_used() {
        let scratch = Scratch::new();
        let users = scratch.path("users");
        let own = users.join(getuid().as_raw().to_string());
        let paths = |variables: Variables| Paths::new(&variables.with_user_runs(&users), None).runtime;
        let plain = || Variables::of(&[("HOME", "/h")]);
        assert_eq!(paths(plain()), Path::new("/h/.local/state/guesthouse/runtime"), "no folder yet");
        fs::create_dir_all(&own).unwrap();
        assert_eq!(paths(plain()), own.join("guesthouse"));
        let named = Variables::of(&[("HOME", "/h"), ("XDG_RUNTIME_DIR", "/run/named")]);
        assert_eq!(paths(named), Path::new("/run/named/guesthouse"), "the variable still comes first");
    }

    #[test]
    fn a_users_folder_that_is_a_file_is_not_used() {
        let scratch = Scratch::new();
        scratch.write(&format!("users/{}", getuid().as_raw()), "");
        let variables = Variables::of(&[("HOME", "/h")]).with_user_runs(&scratch.path("users"));
        assert_eq!(Paths::new(&variables, None).runtime, Path::new("/h/.local/state/guesthouse/runtime"));
    }

    #[test]
    fn the_pointer_moves_the_store() {
        let scratch = Scratch::new();
        let config = scratch.path("config");
        fs::create_dir_all(config.join(APP_FOLDER)).unwrap();
        fs::write(config.join("guesthouse/store"), "~/big/disk\nanything else\n").unwrap();
        let variables = Variables::of(&[("HOME", "/h"), ("XDG_CONFIG_HOME", config.to_str().unwrap())]);
        assert_eq!(Paths::new(&variables, None).store, Path::new("/h/big/disk"));
        fs::write(config.join("guesthouse/store"), "/mnt/disk\n").unwrap();
        assert_eq!(Paths::new(&variables, None).store, Path::new("/mnt/disk"));
        fs::write(config.join("guesthouse/store"), "\n").unwrap();
        assert_eq!(Paths::new(&variables, None).store, Path::new("/h/.local/share/guesthouse"));
    }

    #[test]
    fn the_variable_beats_the_pointer() {
        let variables = Variables::of(&[("HOME", "/h"), ("GUESTHOUSE_STORE", "/s")]);
        assert_eq!(Paths::new(&variables, None).store, Path::new("/s"));
    }

    #[test]
    fn a_build_of_the_repo_finds_its_guest_files() {
        let scratch = Scratch::new();
        let release = scratch.path("repo/target/release");
        fs::create_dir_all(&release).unwrap();
        scratch.write("repo/guest/windows/setup.ps1", "set up");
        let variables = Variables::of(&[("HOME", "/h")]);
        let paths = Paths::new(&variables, Some(&release));
        assert_eq!(paths.guest_files(), scratch.path("repo/guest/windows"));
        assert!(!paths.guest_files_in_program());
    }

    #[test]
    fn a_build_of_the_repo_finds_its_linux_sources() {
        let scratch = Scratch::new();
        let release = scratch.path("repo/target/release");
        fs::create_dir_all(&release).unwrap();
        scratch.write("repo/guest/linux/allow.txt", "ioctl 1 NAME\n");
        let paths = Paths::new(&Variables::of(&[("HOME", "/h")]), Some(&release));
        assert_eq!(paths.linux_sources(), scratch.path("repo/guest/linux"));
    }

    #[test]
    fn a_folder_called_linux_that_isnt_ours_doesnt_count() {
        let scratch = Scratch::new();
        let release = scratch.path("repo/target/release");
        fs::create_dir_all(&release).unwrap();
        fs::create_dir_all(scratch.path("repo/guest/linux")).unwrap();
        let paths = Paths::new(&Variables::of(&[("HOME", "/h")]), Some(&release));
        assert!(!paths.linux_sources().starts_with(scratch.path("repo")));
    }

    #[test]
    fn a_program_folders_sources_win_over_the_repos() {
        let scratch = Scratch::new();
        let release = scratch.path("repo/target/release");
        fs::create_dir_all(&release).unwrap();
        scratch.write("repo/guest/linux/allow.txt", "ioctl 1 NAME\n");
        scratch.write("program/linux/allow.txt", "ioctl 2 NAME\n");
        let program = scratch.path("program").display().to_string();
        let variables = Variables::of(&[("HOME", "/h"), ("GUESTHOUSE_PROGRAM", &program)]);
        let paths = Paths::new(&variables, Some(&release));
        assert_eq!(paths.linux_sources(), scratch.path("program/linux"));
    }

    #[test]
    fn the_program_folder_wins_over_the_repo() {
        let scratch = Scratch::new();
        let release = scratch.path("repo/target/release");
        fs::create_dir_all(release.join("guest")).unwrap();
        scratch.write("repo/guest/windows/setup.ps1", "set up");
        let paths = Paths::new(&Variables::of(&[("HOME", "/h")]), Some(&release));
        assert_eq!(paths.guest_files(), release.join("guest"));
        assert!(paths.guest_files_in_program());
    }

    #[test]
    fn a_tool_run_out_of_the_users_install_names_it_by_its_link_as_the_app_does() {
        let scratch = Scratch::new();
        let version = scratch.path("home/.local/lib/guesthouse/0.6.2");
        fs::create_dir_all(version.join("guest")).unwrap();
        let link = scratch.path("home/.local/lib/guesthouse/current");
        std::os::unix::fs::symlink(&version, &link).unwrap();
        let home = scratch.path("home").display().to_string();
        let variables = Variables::of(&[("HOME", &home)]);
        assert_eq!(program_folder(&variables, Some(&version)), link);
        let paths = Paths::new(&variables, Some(&version));
        assert_eq!(paths.binary("guesthouse"), link.join("guesthouse"));
        let elsewhere = scratch.path("unpacked");
        fs::create_dir_all(elsewhere.join("guest")).unwrap();
        assert_eq!(program_folder(&variables, Some(&elsewhere)), elsewhere, "another copy is itself");
        assert_eq!(
            Paths::new(&variables, Some(&elsewhere)).binary("guesthouse"),
            elsewhere.join("guesthouse")
        );
    }

    #[test]
    fn the_program_folder_is_found_from_the_running_program() {
        let scratch = Scratch::new();
        let release = scratch.path("release");
        fs::create_dir_all(release.join("guest")).unwrap();
        let variables = Variables::of(&[("HOME", "/h")]);
        let paths = Paths::new(&variables, Some(&release));
        assert_eq!(paths.program, release);
        assert_eq!(paths.qemu, release.join("qemu/build/qemu-system-x86_64"));
        let elsewhere = Paths::new(&variables, Some(&scratch.path("elsewhere")));
        assert_eq!(elsewhere.program, Path::new("/usr/libexec/guesthouse"));
    }

    #[test]
    fn a_run_folder_given_by_hand_makes_a_second_instance() {
        let plain = Paths::new(&Variables::of(&[("HOME", "/h")]), None);
        assert!(!plain.second_instance());
        let second = Paths::new(&Variables::of(&[("HOME", "/h"), ("RUN_DIR", "/r")]), None);
        assert!(second.second_instance());
        assert_eq!(second.run_folder(slot("3")), Path::new("/r"));
    }

    #[test]
    fn shared_files_keep_the_daemons_names() {
        let paths = Paths::new(&Variables::of(&[("HOME", "/h"), ("GUESTHOUSE_SHARED_MEMORY", "/shm")]), None);
        assert_eq!(paths.shared_file("ram", slot("0")), Path::new("/shm/gpupv-ram"));
        assert_eq!(paths.shared_file("iomem", slot("2")), Path::new("/shm/gpupv-iomem-2"));
    }
}
