//! The steps of installing and of uninstalling, run on a thread of their own (the pages hear
//! of each through events) or, silently, on the main one. The system's own steps are
//! setup.ps1's (windows/installer/setup.ps1): this only stops what is running, puts the
//! files in place, runs setup.ps1, and keeps Settings > Apps and the Start shortcut in order.
//!
//! Every change to the system goes through `Ctx::dry_run`: in a dry run it is written to the
//! log as what would be done, and the files go into a folder in %TEMP% instead of Program Files.
//! What is only read (is the service running, is there an earlier install) is read for real.

use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crate::archive::{self, Archive};
use crate::log;
use crate::product;
use crate::system::{self, ServiceState};

/// How long the service is given to stop. It asks each running machine to shut down first, which
/// takes up to 85 seconds, and a machine that is still shutting down must not be cut off.
const SERVICE_STOP_WAIT: Duration = Duration::from_secs(90);

/// How long the own VMM's programs may take to be gone once the service is. Those that it started end with it. One
/// that something else started can be at its last writes, which take up to 15 seconds.
const PROGRAMS_WAIT: Duration = Duration::from_secs(16);

/// How often the programs that still run are ended, before new ones are let be.
const END_ROUNDS: usize = 5;

/// How long a service that didn't stop in its time may still take, before it isn't started again.
const STILL_STOPPING_WAIT: Duration = Duration::from_secs(30);

/// The first build of Windows 11.
const FIRST_WINDOWS_11: u32 = 22000;

/// What setup.ps1 exits with when it worked but Windows has to restart before machines can run
/// (Windows' own ERROR_SUCCESS_REBOOT_REQUIRED).
const EXIT_RESTART_NEEDED: i32 = 3010;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Install,
    Uninstall,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StepId {
    // Installing.
    Stop,
    Register,
    Files,
    Setup,
    App,
    // Uninstalling (Stop too, then:).
    Unsetup,
    Delete,
    Entries,
}

impl StepId {
    /// Its name for `--fail-at`.
    pub fn key(self) -> &'static str {
        match self {
            StepId::Stop => "stop",
            StepId::Files | StepId::Delete => "files",
            StepId::Register => "register",
            StepId::Setup | StepId::Unsetup => "setup",
            StepId::App => "app",
            StepId::Entries => "entries",
        }
    }
}

/// How this run goes.
#[derive(Clone, Debug, PartialEq)]
pub struct Ctx {
    pub mode: Mode,
    pub dry_run: bool,
    /// A step that fails on purpose (dry runs only).
    pub fail_at: Option<String>,
    /// The setup file the files to install are read from.
    pub source: PathBuf,
    /// `C:\Program Files\Guesthouse`.
    pub real_dir: PathBuf,
    /// Where the files go: `real_dir`, or in a dry run a folder in %TEMP%.
    pub dir: PathBuf,
    /// Uninstalling: also delete the machines in `C:\ProgramData\Guesthouse` (the checkbox on the
    /// first page, or `--delete-machines`). Off, they stay: they are large and the person's.
    pub delete_machines: bool,
}

impl Ctx {
    pub fn new(args: &crate::Args, source: PathBuf) -> Ctx {
        let real_dir = system::install_dir();
        let dir = if args.dry_run { dry_run_dir() } else { real_dir.clone() };
        Ctx {
            mode: if args.uninstall { Mode::Uninstall } else { Mode::Install },
            dry_run: args.dry_run,
            fail_at: if args.dry_run { args.fail_at.clone() } else { None },
            source,
            real_dir,
            dir,
            delete_machines: args.delete_machines,
        }
    }

    fn real(&self, path: &Path) -> String {
        path.display().to_string()
    }
}

/// Where a dry run puts the files.
pub fn dry_run_dir() -> PathBuf {
    std::env::temp_dir().join("guesthouse-setup-dry-run").join("Guesthouse")
}

/// What is there before anything is done.
#[derive(Clone, Debug, PartialEq)]
pub struct Facts {
    /// The version this setup installs.
    pub version: String,
    /// The files to install have the app.
    pub has_app: bool,
    /// The files to install have remoteman, for a Windows guest's screen (`screen\` and `viewer\`).
    pub has_screen: bool,
    pub installed: Option<Installed>,
    /// The Guesthouse app is installed now.
    pub app_installed: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Installed {
    pub version: String,
}

pub fn facts(ctx: &Ctx, archive: Option<&Archive>) -> Facts {
    let installed = match system::open_key(system::UNINSTALL_KEY, system::VIEW64) {
        Some(key) => Some(Installed { version: key.get_str("DisplayVersion").unwrap_or_default() }),
        None if ctx.dir.join("setup.ps1").exists() => Some(Installed { version: String::new() }),
        None => None,
    };
    Facts {
        version: archive.map(|a| a.index.version.clone()).unwrap_or_default(),
        has_app: archive.is_some_and(|a| a.has_app()),
        has_screen: archive.is_some_and(|a| a.has_screen()),
        installed,
        app_installed: ctx.dir.join(APP_EXE).exists(),
    }
}

pub use crate::product::APP_EXE;

#[derive(Clone, Debug, PartialEq)]
pub struct StepInfo {
    pub id: StepId,
    pub title: String,
    pub caption: String,
}

pub fn plan(ctx: &Ctx, facts: &Facts) -> Vec<StepInfo> {
    let step = |id, title: &str, caption: &str| StepInfo { id, title: title.into(), caption: caption.into() };
    let dir = ctx.real(&ctx.real_dir);
    match ctx.mode {
        Mode::Install => {
            let mut steps = vec![
                step(StepId::Stop, product::STOP_TITLE, product::stop_caption(false, facts.app_installed)),
                step(
                    StepId::Register,
                    "Settings > Apps",
                    "An entry to remove it again: first, so that whatever happens next can be undone",
                ),
                step(
                    StepId::Files,
                    "Files",
                    &if facts.has_screen {
                        format!("Into {dir}, with remoteman for a Windows machine's screen")
                    } else {
                        format!("Into {dir}")
                    },
                ),
                step(StepId::Setup, product::SETUP_TITLE, product::SETUP_CAPTION),
            ];
            if facts.has_app {
                steps.push(step(StepId::App, product::APP_TITLE, "A shortcut in Start"));
            } else if facts.app_installed {
                steps.push(step(
                    StepId::App,
                    product::APP_TITLE,
                    "The earlier one's shortcut in Start, taken away",
                ));
            }
            steps
        }
        Mode::Uninstall => vec![
            step(StepId::Stop, product::STOP_TITLE, product::stop_caption(true, facts.app_installed)),
            step(StepId::Unsetup, product::UNSETUP_TITLE, product::unsetup_caption(ctx.delete_machines)),
            step(StepId::Delete, "Files", &format!("{dir}, deleted")),
            step(StepId::Entries, "Settings > Apps", "The entry and the shortcut in Start, removed"),
        ],
    }
}

/// What the pages hear.
#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    Started(StepId),
    /// A line about the step while it runs (setup.ps1's latest, the file being written).
    Detail(StepId, String),
    /// Done: a word for it ("Installed") and a line about it.
    Done(StepId, String, Option<String>),
    Failed(StepId, String),
    Finished(Outcome),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Outcome {
    pub ok: bool,
    pub failed: Option<(StepId, String)>,
    /// The log a failure points at.
    pub log: PathBuf,
    /// Files that go when Windows restarts.
    pub at_restart: usize,
    /// Virtual Machine Platform was turned on: Windows has to restart before machines can run.
    pub restart_needed: bool,
}

struct Run<'a> {
    ctx: &'a Ctx,
    facts: &'a Facts,
    emit: &'a mut dyn FnMut(Event),
    at_restart: usize,
    restart_needed: bool,
    /// This run writes to setup.log in the install folder too.
    setup_log: bool,
    /// This run has stopped the service, or tried to.
    stops_service: bool,
}

type StepResult = Result<(String, Option<String>), String>;

/// Runs every step of `plan`, stopping at the first that fails.
pub fn run(ctx: &Ctx, facts: &Facts, emit: &mut dyn FnMut(Event)) -> Outcome {
    let steps = plan(ctx, facts);
    log::say(&format!(
        "{} {} {}{} ({})",
        if ctx.mode == Mode::Install { "installing" } else { "uninstalling" },
        product::NAME,
        facts.version,
        if ctx.dry_run { ", DRY RUN: nothing is changed" } else { "" },
        ctx.dir.display()
    ));
    if !ctx.dry_run {
        system::enable_debug_privilege();
    }
    let mut run = Run {
        ctx,
        facts,
        emit,
        at_restart: 0,
        restart_needed: false,
        setup_log: false,
        stops_service: false,
    };
    if ctx.mode == Mode::Uninstall && ctx.dir.exists() {
        log::also(Some(ctx.dir.join("setup.log")));
        run.setup_log = true;
    }
    let mut failed = None;
    for step in &steps {
        (run.emit)(Event::Started(step.id));
        log::say(&format!("step: {} ({})", step.title, step.id.key()));
        let started = Instant::now();
        let result = if ctx.fail_at.as_deref() == Some(step.id.key())
            && step.id != StepId::Setup
            && step.id != StepId::Unsetup
        {
            std::thread::sleep(Duration::from_millis(600));
            Err(format!("this step was made to fail (--fail-at {})", step.id.key()))
        } else {
            run.step(step.id)
        };
        // A dry run's steps are quick; each is given a moment, so that the pages can be seen
        // walking through them.
        if ctx.dry_run && started.elapsed() < Duration::from_millis(900) {
            std::thread::sleep(Duration::from_millis(900) - started.elapsed());
        }
        match result {
            Ok((word, detail)) => {
                log::say(&format!(
                    "  {word}{} ({:.1} s)",
                    detail.as_deref().map(|d| format!(": {d}")).unwrap_or_default(),
                    started.elapsed().as_secs_f64()
                ));
                (run.emit)(Event::Done(step.id, word, detail));
            }
            Err(reason) => {
                log::say(&format!("  FAILED: {reason}"));
                run.start_service_again(step.id);
                (run.emit)(Event::Failed(step.id, reason.clone()));
                failed = Some((step.id, reason));
                break;
            }
        }
    }
    let setup_log = ctx.dir.join("setup.log");
    let outcome = Outcome {
        ok: failed.is_none(),
        failed,
        log: if run.setup_log && setup_log.exists() { setup_log } else { log::path() },
        at_restart: run.at_restart,
        restart_needed: run.restart_needed,
    };
    log::say(if outcome.ok { "finished" } else { "stopped at the failure" });
    log::also(None);
    (run.emit)(Event::Finished(outcome.clone()));
    outcome
}

impl Run<'_> {
    fn step(&mut self, id: StepId) -> StepResult {
        match id {
            StepId::Stop => self.stop(),
            StepId::Files => self.files(),
            StepId::Register => self.register(),
            StepId::Setup => self.setup("install", id),
            StepId::App => self.app(),
            StepId::Unsetup => self.setup("uninstall", id),
            StepId::Delete => self.delete(),
            StepId::Entries => self.entries(),
        }
    }

    fn would(&self, what: &str) {
        log::say(&format!("  would {what}"));
    }

    fn detail(&mut self, id: StepId, line: impl Into<String>) {
        (self.emit)(Event::Detail(id, line.into()));
    }

    /// Ends the processes running `exe`; how many there were.
    fn end(&mut self, exe: &Path) -> Result<usize, String> {
        let pids = system::processes_of(exe);
        for &pid in &pids {
            if self.ctx.dry_run {
                self.would(&format!("end {} (pid {pid})", exe.display()));
            } else {
                system::end_process(pid, exe)
                    .map_err(|e| format!("{} (pid {pid}) couldn't be stopped: {e}", exe.display()))?;
                log::say(&format!("  ended {} (pid {pid})", exe.display()));
            }
        }
        Ok(pids.len())
    }

    /// After a step has failed: whoever has machines here needs the service, whether this worked or not.
    fn start_service_again(&mut self, id: StepId) {
        let Some(service) = product::SERVICE.filter(|_| self.stops_service) else { return };
        self.detail(id, "Starting the service again");
        let state = || system::service_state(service);
        match start_again(state, || system::start_service(service), STILL_STOPPING_WAIT) {
            Some(Ok(())) => log::say("  the service was started again"),
            Some(Err(reason)) => log::say(&format!("  the service couldn't be started again: {reason}")),
            None => {}
        }
    }

    // ---- Installing, and uninstalling ----

    /// The service stopped before its files are replaced or removed, and the app, which holds
    /// its own files. The service is never ended by force: that would cut off machines that are
    /// still shutting down, so one that won't stop fails the step, and the person is told.
    fn stop(&mut self) -> StepResult {
        // Windows 10 is refused here, before anything is changed, where the product needs 11.
        // setup.ps1 checks again.
        if self.ctx.mode == Mode::Install
            && product::NEEDS_WINDOWS_11
            && !self.ctx.dry_run
            && let Some(build) = system::windows_build()
            && build < FIRST_WINDOWS_11
        {
            return Err(format!(
                "{} needs Windows 11 (this is build {build}; Windows 11 starts at {FIRST_WINDOWS_11}). Nothing was changed",
                product::NAME
            ));
        }
        let dir = self.ctx.real_dir.clone();
        let mut stopped = Vec::new();
        if let Some(service) = product::SERVICE {
            match system::service_state(service) {
                ServiceState::Missing | ServiceState::Stopped => {}
                _ => {
                    if self.ctx.dry_run {
                        self.would(&format!("stop the service \"{service}\" (it is running)"));
                    } else {
                        self.detail(StepId::Stop, product::STOP_WAIT);
                        self.stops_service = true;
                        system::stop_service(service, SERVICE_STOP_WAIT)
                            .map_err(|e| format!("{e}. {}", product::STOP_REFUSED))?;
                    }
                    stopped.push("the service");
                }
            }
        }
        // One that can't be ended could only be set aside, and would go on beside files of another version.
        if !self.ctx.dry_run {
            let left = end_left(&dir, product::OWN_PROGRAMS, PROGRAMS_WAIT);
            if !left.is_empty() {
                let left: Vec<String> =
                    left.iter().map(|(name, pid)| format!("{name} (process {pid})")).collect();
                return Err(format!(
                    "{} still runs from {}. End it, or restart Windows, and try again. No file was changed",
                    left.join(" and "),
                    dir.display()
                ));
            }
        }
        if self.end(&dir.join(APP_EXE))? > 0 {
            stopped.push(product::APP_NAME);
        }
        for (exe, name) in product::ALSO_ENDED {
            if self.end(&dir.join(exe))? > 0 {
                stopped.push(name);
            }
        }
        Ok(match stopped.as_slice() {
            [] => ("Not running".into(), None),
            list => ("Stopped".into(), Some(list.join(", "))),
        })
    }

    /// The files to install, over what is there.
    fn files(&mut self) -> StepResult {
        let archive = Archive::open(&self.ctx.source).map_err(|e| e.to_string())?;
        let dir = self.ctx.dir.clone();
        if self.ctx.dry_run {
            self.would(&format!(
                "copy the files into {} (they are unpacked into {} instead)",
                self.ctx.real_dir.display(),
                dir.display()
            ));
        }
        std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        // From here on the files can be of two versions, until the last of them is there.
        let whole = product::WHOLE.map(|name| dir.join(name));
        if let Some(whole) = whole.as_ref().filter(|whole| whole.exists()) {
            remove(whole)?;
        }
        // Programs an earlier run set aside, as something ran them, once nothing does.
        let aside = archive::remove_set_aside(&dir);
        if aside > 0 {
            log::say(&format!("  {aside} files an earlier install set aside deleted"));
        }

        // The app's, the viewer's and the screen's folders hold only this version's files: what an
        // earlier one had and this one doesn't is deleted, and a folder left empty with it (the
        // rest of the install folder is left).
        let keep: std::collections::HashSet<String> =
            archive.index.payload.iter().map(|e| e.path.to_lowercase()).collect();
        for folder in product::OWN_FOLDERS {
            let own = dir.join(folder);
            if !own.exists() {
                continue;
            }
            let mut stale = 0;
            for file in walk(&own) {
                let rel = file.strip_prefix(&dir).unwrap().to_string_lossy().to_lowercase();
                if !keep.contains(&rel) {
                    remove(&file)?;
                    stale += 1;
                }
            }
            remove_empty(&own);
            if stale > 0 {
                log::say(&format!("  {stale} files of the earlier install's {folder}\\ deleted"));
            }
        }
        for program in product::OWN_PROGRAMS {
            let file = dir.join(program);
            if !keep.contains(&program.to_lowercase()) && file.exists() {
                match remove(&file) {
                    Ok(()) => log::say(&format!("  the earlier install's {program} deleted")),
                    // One that runs can't be deleted, but renamed. A later install deletes it.
                    Err(reason) => {
                        archive::set_aside(&file).map_err(|_| reason)?;
                        log::say(&format!("  the earlier install's {program} set aside"));
                    }
                }
            }
        }

        let mut last = Instant::now() - Duration::from_secs(1);
        let emit = &mut self.emit;
        let unpacked = archive
            .unpack(&archive.index.payload, &dir, &mut |path| {
                if last.elapsed() > Duration::from_millis(100) {
                    last = Instant::now();
                    emit(Event::Detail(StepId::Files, path.to_string()));
                }
            })
            .map_err(|e| e.to_string())?;
        // Read back: every file there, its size and SHA-256 those of the index.
        self.detail(StepId::Files, "Checking each file");
        let mut bytes = 0u64;
        for file in &unpacked {
            let (size, sha) =
                archive::hash_file(&file.path).map_err(|e| format!("{}: {e}", file.path.display()))?;
            if size != file.size || sha != file.sha256 {
                return Err(format!("{} isn't what was written", file.path.display()));
            }
            bytes += size;
        }
        if let Some(whole) = &whole {
            // Each of them is on the disk by now.
            write_through(whole, &self.facts.version)?;
        }
        let line = format!("{} files, {:.1} MB, each checked", unpacked.len(), bytes as f64 / 1_048_576.0);
        log::say(&format!("  {line}"));
        Ok(("Copied".into(), Some(line)))
    }

    /// The first change: the install folder, the uninstaller in it and the Settings > Apps
    /// entry, so that whatever fails after this, what is there can be taken away again.
    fn register(&mut self) -> StepResult {
        let archive = Archive::open(&self.ctx.source).map_err(|e| e.to_string())?;
        let dir = self.ctx.dir.clone();
        if self.ctx.dry_run {
            // A dry run starts from an empty folder of its own.
            let _ = std::fs::remove_dir_all(&dir);
        }
        std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        log::also(Some(dir.join("setup.log")));
        self.setup_log = true;
        log::say(&format!("{} setup {} into {}", product::NAME, archive.index.version, dir.display()));
        let written = dir.join("uninstall.exe");
        archive.write_uninstaller(&written).map_err(|e| format!("{}: {e}", written.display()))?;
        let check = Archive::open(&written).map_err(|e| format!("the uninstaller: {e}"))?;
        if check.index.ui.len() != archive.index.ui.len() {
            return Err("the uninstaller is incomplete".into());
        }

        let real = &self.ctx.real_dir;
        let sizes: std::collections::HashMap<&str, u64> = archive
            .index
            .streams
            .iter()
            .flat_map(|s| &s.blobs)
            .map(|b| (b.sha256.as_str(), b.size))
            .collect();
        let payload: u64 = archive.index.payload.iter().filter_map(|e| sizes.get(e.sha256.as_str())).sum();
        let size_kb = (payload + std::fs::metadata(&written).map(|m| m.len()).unwrap_or(0)) / 1024;
        let uninstaller = real.join("uninstall.exe");
        let strings = [
            ("DisplayName", product::NAME.to_string()),
            ("DisplayVersion", self.facts.version.clone()),
            ("Publisher", "RUXN LLC".to_string()),
            ("DisplayIcon", format!("{},0", uninstaller.display())),
            ("InstallLocation", real.display().to_string()),
            ("UninstallString", format!("\"{}\" --uninstall", uninstaller.display())),
            ("QuietUninstallString", format!("\"{}\" --uninstall --silent", uninstaller.display())),
            ("InstallDate", log::stamp()[..10].replace('-', "")),
        ];
        let dwords = [("EstimatedSize", size_kb as u32), ("NoModify", 1), ("NoRepair", 1)];
        if self.ctx.dry_run {
            for (name, value) in &strings {
                self.would(&format!(r"set HKLM\{}: {name} = {value}", system::UNINSTALL_KEY));
            }
            for (name, value) in &dwords {
                self.would(&format!(r"set HKLM\{}: {name} = {value} (DWORD)", system::UNINSTALL_KEY));
            }
        } else {
            let key = system::create_key(system::UNINSTALL_KEY).map_err(|e| e.to_string())?;
            for (name, value) in &strings {
                key.set_str(name, value).map_err(|e| e.to_string())?;
            }
            for (name, value) in &dwords {
                key.set_dword(name, *value).map_err(|e| e.to_string())?;
            }
        }
        Ok(("Added".into(), Some("uninstall.exe and the entry".to_string())))
    }

    /// setup.ps1 install or uninstall: hidden PowerShell, `-ExecutionPolicy Bypass`, exit code
    /// 0, or 3010 for done but a restart is needed, or 1 with the reason as the last line of
    /// setup.log. setup.log's new lines are shown as they come.
    fn setup(&mut self, verb: &str, id: StepId) -> StepResult {
        let script = self.ctx.dir.join("setup.ps1");
        let setup_log = self.ctx.dir.join("setup.log");
        let ps = system::powershell();
        let mut args = vec![
            "-NoProfile".to_string(),
            "-ExecutionPolicy".into(),
            "Bypass".into(),
            "-File".into(),
            script.to_string_lossy().into_owned(),
            verb.to_string(),
        ];
        let delete_machines = product::KEEPS_MACHINES && verb == "uninstall" && self.ctx.delete_machines;
        if delete_machines {
            args.push("-DeleteMachines".into());
        }
        if self.ctx.dry_run {
            self.would(&format!(
                "run {} {} (hidden, in {})",
                ps.display(),
                args.join(" "),
                self.ctx.real_dir.display()
            ));
            if delete_machines {
                self.would(&format!("delete {}, the machines", system::data_dir().display()));
            }
            // What setup.ps1 would write, so that the page shows lines as it does.
            if self.ctx.dir.exists() {
                let lines = if verb == "install" {
                    ["(dry run) setup.ps1 would run here", product::DRY_INSTALL]
                } else {
                    ["(dry run) setup.ps1 would run here", product::DRY_UNINSTALL]
                };
                for line in lines {
                    std::thread::sleep(Duration::from_millis(700));
                    append(&setup_log, line);
                    self.detail(id, line);
                }
                if self.ctx.fail_at.as_deref() == Some(id.key()) {
                    let this_run = std::fs::metadata(&setup_log).map(|m| m.len()).unwrap_or(0);
                    append(
                        &setup_log,
                        &format!("FAILED: a failure made with --fail-at {} (dry run)", id.key()),
                    );
                    return Err(last_reason(&setup_log, this_run).unwrap_or_default());
                }
            } else {
                std::thread::sleep(Duration::from_millis(1000));
                if self.ctx.fail_at.as_deref() == Some(id.key()) {
                    return Err(format!("a failure made with --fail-at {} (dry run)", id.key()));
                }
            }
            return Ok((if verb == "install" { "Installed" } else { "Removed" }.into(), None));
        }
        if !script.exists() {
            if verb == "uninstall" {
                log::say("  setup.ps1 isn't there: nothing it made is known");
                return Ok((
                    "Skipped".into(),
                    Some("setup.ps1 isn't there, so nothing it made is known".into()),
                ));
            }
            return Err(format!("{} is missing", script.display()));
        }
        // Where setup.log ends now: what this run of setup.ps1 writes comes after it (an earlier
        // install's lines, and its reasons, are before).
        let mut from = std::fs::metadata(&setup_log).map(|m| m.len()).unwrap_or(0);
        let this_run = from;
        let mut child = std::process::Command::new(&ps);
        {
            use std::os::windows::process::CommandExt;
            child
                .args(&args)
                .current_dir(&self.ctx.dir)
                .creation_flags(windows::Win32::System::Threading::CREATE_NO_WINDOW.0)
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped());
        }
        let mut child = child.spawn().map_err(|e| format!("PowerShell couldn't be started: {e}"))?;
        let mut output = String::new();
        let (out, err) = (child.stdout.take(), child.stderr.take());
        let readers = [
            out.map(|o| Box::new(o) as Box<dyn Read + Send>),
            err.map(|e| Box::new(e) as Box<dyn Read + Send>),
        ]
        .map(|r| {
            std::thread::spawn(move || {
                let mut text = String::new();
                if let Some(mut r) = r {
                    let _ = r.read_to_string(&mut text);
                }
                text
            })
        });
        let started = Instant::now();
        let code = loop {
            let ended = child.try_wait();
            // Its lines so far (after it ended: its last ones too).
            for line in new_lines(&setup_log, &mut from).into_iter().filter(|l| !ours(l)) {
                self.detail(id, strip_stamp(&line));
            }
            if let Ok(Some(status)) = ended {
                break status.code().unwrap_or(1);
            }
            // Turning on a Windows feature can take minutes, and the service's stop up to 90 s.
            if started.elapsed() > Duration::from_secs(15 * 60) {
                let _ = child.kill();
                return Err("setup.ps1 didn't finish within 15 minutes".into());
            }
            std::thread::sleep(Duration::from_millis(250));
        };
        for r in readers {
            output.push_str(&r.join().unwrap_or_default());
        }
        // setup.ps1's FAILED line from this run, read before this program writes to setup.log
        // again (its own lines there are passed over in any case).
        let reason = last_reason(&setup_log, this_run);
        let output = output.trim();
        if !output.is_empty() {
            log::say(&format!("  PowerShell said: {output}"));
        }
        let word = if verb == "install" { "Installed" } else { "Removed" };
        if code == 0 {
            return Ok((word.into(), None));
        }
        if code == EXIT_RESTART_NEEDED && verb == "install" {
            self.restart_needed = true;
            return Ok((word.into(), Some(product::RESTART_DETAIL.into())));
        }
        // Without one (PowerShell couldn't run the script at all: blocked, or not valid), what
        // PowerShell said.
        let reason = match reason {
            Some(r) if !r.is_empty() => r,
            _ if !output.is_empty() => {
                format!("PowerShell couldn't run setup.ps1: {}", powershell_reason(output))
            }
            _ => format!("setup.ps1 ended with {code}"),
        };
        Err(reason)
    }

    /// The shortcut in Start for the app, or, when this install has no app, the earlier one's
    /// taken away.
    fn app(&mut self) -> StepResult {
        let exe = self.ctx.real_dir.join(APP_EXE);
        let link = system::common_programs().map(|p| p.join(system::SHORTCUT));
        if self.facts.has_app {
            if self.ctx.dry_run {
                if let Some(link) = &link {
                    self.would(&format!("make the shortcut {} to {}", link.display(), exe.display()));
                }
            } else if let Some(link) = &link {
                system::make_shortcut(link, &exe, product::SHORTCUT_ABOUT)
                    .map_err(|e| format!("{}: {e}", link.display()))?;
            }
            Ok(("Added".into(), None))
        } else {
            self.remove_shortcut()?;
            Ok(("Removed".into(), None))
        }
    }

    fn remove_shortcut(&mut self) -> Result<(), String> {
        let link = system::common_programs().map(|p| p.join(system::SHORTCUT));
        if let Some(link) = link.filter(|l| l.exists()) {
            if self.ctx.dry_run {
                self.would(&format!("delete {}", link.display()));
            } else {
                std::fs::remove_file(&link).map_err(|e| format!("{}: {e}", link.display()))?;
            }
        }
        Ok(())
    }

    // ---- Uninstalling ----

    fn delete(&mut self) -> StepResult {
        let dir = self.ctx.dir.clone();
        // setup.log goes with the folder: its lines are kept in the installer's own log first.
        let setup_log = dir.join("setup.log");
        log::also(None);
        self.setup_log = false;
        log::keep(&setup_log);
        if self.ctx.dry_run {
            self.would(&format!(
                "delete {} (here: {}, which is deleted)",
                self.ctx.real_dir.display(),
                dir.display()
            ));
        }
        // Files in use go to a folder on the same drive (Windows' Temp; the user's in a dry run)
        // and when Windows restarts.
        let trash = system::private_dir(!self.ctx.dry_run).ok();
        let removed = system::remove_dir(&dir, trash.as_deref()).map_err(|e| e.to_string());
        if let Some(trash) = &trash
            && std::fs::remove_dir(trash).is_err()
        {
            let _ = system::delete_at_restart(trash);
        }
        let removed = removed?;
        self.at_restart = removed.at_restart.len();
        for p in &removed.at_restart {
            log::say(&format!("  deleted when Windows restarts: {}", p.display()));
        }
        Ok((
            "Deleted".into(),
            Some(match removed.at_restart.len() {
                0 => format!("{} files", removed.files),
                n => format!("{} files; {n} more when Windows restarts", removed.files),
            }),
        ))
    }

    fn entries(&mut self) -> StepResult {
        self.remove_shortcut()?;
        if system::open_key(system::UNINSTALL_KEY, system::VIEW64).is_some() {
            if self.ctx.dry_run {
                self.would(&format!(r"delete HKLM\{}", system::UNINSTALL_KEY));
            } else {
                system::delete_key(system::UNINSTALL_KEY, system::VIEW64).map_err(|e| e.to_string())?;
            }
        }
        Ok(("Removed".into(), None))
    }
}

/// Starts the service again by `start` if it has stopped, and says how that went. One that is still stopping is
/// waited for, up to `patience`. Nothing is done with one that runs, or that isn't there any more.
fn start_again(
    state: impl Fn() -> ServiceState,
    start: impl FnOnce() -> std::io::Result<()>,
    patience: Duration,
) -> Option<Result<(), String>> {
    let started = Instant::now();
    loop {
        match state() {
            ServiceState::Stopped => return Some(start().map_err(|e| e.to_string())),
            ServiceState::Missing | ServiceState::Running => return None,
            ServiceState::Other if started.elapsed() >= patience => {
                return Some(Err("it is still stopping".into()));
            }
            ServiceState::Other => std::thread::sleep(Duration::from_millis(250)),
        }
    }
}

/// Waits up to `patience` for `programs` in `dir` to end by themselves, as those do that the service had, and ends the
/// ones that are left, whoever started them. Which couldn't be ended, with the numbers of their processes. One that is
/// started again each time is let be in the end: the service has stopped, so it has no machine of the service's, and
/// its file is replaced, deleted or set aside all the same.
fn end_left<'a>(dir: &Path, programs: &[&'a str], patience: Duration) -> Vec<(&'a str, u32)> {
    let mut tried = Vec::new();
    let mut left = still_running(dir, programs, patience);
    for _ in 0..END_ROUNDS {
        if left.iter().all(|one| tried.contains(one)) {
            break;
        }
        for &(name, pid) in &left {
            match system::end_process(pid, &dir.join(name)) {
                Ok(()) => log::say(&format!("  ended {name} (pid {pid}), which still ran")),
                // It may have ended by itself, which the next look tells.
                Err(e) => log::say(&format!("  {name} (pid {pid}) couldn't be ended: {e}")),
            }
        }
        tried.append(&mut left);
        left = still_running(dir, programs, Duration::ZERO);
    }
    let (held, new): (Vec<_>, Vec<_>) = left.into_iter().partition(|one| tried.contains(one));
    for (name, pid) in new {
        log::say(&format!("  {name} was started again (pid {pid}) and is let be"));
    }
    held
}

/// Which of `programs` in `dir` still run after `patience`, with the numbers of their processes.
fn still_running<'a>(dir: &Path, programs: &[&'a str], patience: Duration) -> Vec<(&'a str, u32)> {
    let started = Instant::now();
    loop {
        let left: Vec<(&str, u32)> = programs
            .iter()
            .flat_map(|&name| system::processes_of(&dir.join(name)).into_iter().map(move |pid| (name, pid)))
            .collect();
        if left.is_empty() || started.elapsed() >= patience {
            return left;
        }
        std::thread::sleep(Duration::from_millis(250));
    }
}

fn remove(file: &Path) -> Result<(), String> {
    archive::retry(|| std::fs::remove_file(file), file).map_err(|e| e.to_string())
}

/// Writes `text` to `file`, and is back once it's on the disk.
fn write_through(file: &Path, text: &str) -> Result<(), String> {
    use std::io::Write;
    let written = || {
        let mut to = std::fs::File::create(file)?;
        to.write_all(text.as_bytes())?;
        to.sync_all()
    };
    archive::retry(written, file).map_err(|e| e.to_string())
}

/// Every file under `dir`.
fn walk(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&d) else { continue };
        for entry in entries.flatten() {
            match entry.file_type() {
                Ok(t) if t.is_dir() => stack.push(entry.path()),
                Ok(_) => out.push(entry.path()),
                Err(_) => {}
            }
        }
    }
    out
}

/// Removes the empty folders under `dir`, and `dir` if that leaves it empty.
fn remove_empty(dir: &Path) {
    if let Ok(entries) = std::fs::read_dir(dir) {
        for entry in entries.flatten() {
            if entry.file_type().is_ok_and(|t| t.is_dir()) {
                remove_empty(&entry.path());
            }
        }
    }
    // Only an empty folder goes.
    let _ = std::fs::remove_dir(dir);
}

fn append(file: &Path, line: &str) {
    use std::io::Write;
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(file) {
        let _ = write!(f, "{} {line}\r\n", log::stamp());
    }
}

/// The lines added to `file` since `from` (which moves on).
fn new_lines(file: &Path, from: &mut u64) -> Vec<String> {
    let Ok(mut f) = std::fs::File::open(file) else { return Vec::new() };
    let len = f.metadata().map(|m| m.len()).unwrap_or(0);
    if len <= *from {
        return Vec::new();
    }
    let mut bytes = Vec::new();
    if f.seek(SeekFrom::Start(*from)).is_err() || f.read_to_end(&mut bytes).is_err() {
        return Vec::new();
    }
    // Whole lines only; a part line waits for the rest.
    let Some(end) = bytes.iter().rposition(|&b| b == b'\n') else { return Vec::new() };
    *from += end as u64 + 1;
    String::from_utf8_lossy(&bytes[..end])
        .lines()
        .map(|l| l.trim().to_string())
        .filter(|l| !l.is_empty())
        .collect()
}

/// `2026-11-19T18:35:02 the rest` without its time.
fn strip_stamp(line: &str) -> String {
    let rest = match line.split_once(' ') {
        Some((stamp, rest)) if stamp.len() == 19 && stamp.as_bytes().get(10) == Some(&b'T') => rest,
        _ => line,
    };
    rest.strip_prefix("setup.exe: ").unwrap_or(rest).to_string()
}

/// A line this program wrote to setup.log (log.rs marks them), not setup.ps1.
fn ours(line: &str) -> bool {
    line.split_once(' ').is_some_and(|(_, rest)| rest.starts_with("setup.exe: "))
}

/// setup.ps1's reason for failing: its last line in setup.log after `from` (this run's part),
/// if that is its "FAILED:" line, without its time and "FAILED:".
fn last_reason(file: &Path, from: u64) -> Option<String> {
    let text = std::fs::read(file).ok()?;
    let text = String::from_utf8_lossy(text.get(from as usize..)?);
    let last = text.lines().map(str::trim).rev().find(|l| !l.is_empty() && !ours(l))?;
    strip_stamp(last).strip_prefix("FAILED: ").map(str::to_string)
}

/// The line that says what went wrong in PowerShell's own error (not "At ...:2 char:7", not
/// the "+ " lines under it).
fn powershell_reason(output: &str) -> String {
    let lines: Vec<&str> = output.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
    lines
        .iter()
        .find(|l| !l.starts_with("At ") && !l.starts_with('+') && !l.starts_with("WARNING:"))
        .or(lines.first())
        .map(|l| l.to_string())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests;
