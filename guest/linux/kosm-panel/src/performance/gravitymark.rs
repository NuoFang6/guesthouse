//! GravityMark discovery, arguments and log parsing: locates an installed copy without shipping or
//! modifying it, builds the command line for a run, and turns its log and frame-times stats into a
//! `Measured` result. Process lifetime and times-file streaming live in `gravitymark_run.rs`.

#[path = "gravitymark_run.rs"]
mod run;

#[cfg(any(windows, target_os = "linux"))]
pub use run::{Run, shutdown_runs};

use super::model::{BenchResult, Guest, Preset};
use super::times::TimesStats;
use crate::monitor::model::Api;
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};

#[cfg(any(not(windows), test))]
const LINUX_BINARY: &str = "GravityMark.arm64";
#[cfg(any(windows, test))]
const WINDOWS_BINARY: &str = "GravityMark.exe";
const DATA_ARCHIVE: &str = "data.zip";
/// Windows NTSTATUS crash codes (such as 0xC0000005) have bit 31 set.
const NTSTATUS_MIN: u32 = 0x8000_0000;
#[cfg(any(not(windows), test))]
const FOLDER_PREFIX: &str = "gravitymark";

#[cfg(windows)]
const SUPPORTED_APIS: &[Api] = &[Api::Direct3D12, Api::Direct3D11, Api::Vulkan];
#[cfg(not(windows))]
const SUPPORTED_APIS: &[Api] = &[Api::Vulkan, Api::OpenGl];

/// A user-installed copy of GravityMark.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Install {
    /// The executable itself (`bin/GravityMark.arm64` or `bin\GravityMark.exe`).
    pub program: PathBuf,
}

/// What a finished GravityMark run measured on its own, before chip, driver and timestamp are
/// attached.
#[derive(Clone, Debug, PartialEq)]
pub struct Measured {
    pub guest: Guest,
    pub api: Api,
    pub preset: Preset,
    pub program_version: String,
    pub score: Option<u32>,
    pub fps: f32,
    pub median_fps: Option<f32>,
    pub low_fps: Option<f32>,
}

impl Measured {
    /// Combines the run's measurements with the host chip, driver version and timestamp.
    pub fn into_result(self, chip: Option<String>, driver: Option<String>, unix: u64) -> BenchResult {
        BenchResult {
            chip,
            guest: self.guest,
            api: self.api,
            preset: self.preset,
            program_version: self.program_version,
            driver,
            score: self.score,
            fps: self.fps,
            median_fps: self.median_fps,
            low_fps: self.low_fps,
            unix,
            note: None,
        }
    }
}

/// How the benchmark process ended, for error messages when it never finished.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Exit {
    Code(i32),
    #[cfg(any(unix, test))]
    Signal(i32),
    Unknown,
}

/// Graphics APIs GravityMark can run on this guest.
pub fn apis() -> &'static [Api] {
    SUPPORTED_APIS
}

/// Looks for an installed copy of GravityMark in the usual locations for this system.
pub fn find() -> Option<Install> {
    #[cfg(windows)]
    {
        let mut folders: Vec<PathBuf> = ["ProgramFiles", "ProgramFiles(x86)"]
            .into_iter()
            .filter_map(env_path)
            .map(|root| root.join("GravityMark"))
            .collect();
        if let Some(local) = env_path("LOCALAPPDATA") {
            folders.push(local.join("Programs").join("GravityMark"));
        }
        find_in_windows(&folders)
    }
    #[cfg(not(windows))]
    {
        let mut roots = Vec::new();
        if let Some(home) = env_path("HOME") {
            roots.extend([home.clone(), home.join("Applications"), home.join("Downloads")]);
        }
        roots.push(PathBuf::from("/opt"));
        find_in_unix(&roots)
    }
}

fn env_path(variable: &str) -> Option<PathBuf> {
    std::env::var_os(variable).filter(|v| !v.is_empty()).map(PathBuf::from)
}

fn is_file(path: &Path) -> bool {
    fs::metadata(path).is_ok_and(|meta| meta.is_file())
}

fn check_binary(program: PathBuf) -> Option<Install> {
    is_file(&program).then_some(())?;
    let bin_dir = program.parent()?;
    let folder = if bin_dir.as_os_str().is_empty() {
        PathBuf::from("..")
    } else {
        match bin_dir.parent()? {
            parent if !parent.as_os_str().is_empty() => parent.to_path_buf(),
            _ => PathBuf::from("."),
        }
    };
    is_file(&folder.join(DATA_ARCHIVE)).then_some(Install { program })
}

#[cfg(any(windows, test))]
fn find_in_windows(folders: &[PathBuf]) -> Option<Install> {
    folders.iter().find_map(|folder| check_binary(folder.join("bin").join(WINDOWS_BINARY)))
}

#[cfg(any(not(windows), test))]
fn find_in_unix(roots: &[PathBuf]) -> Option<Install> {
    let mut best: Option<(String, Install)> = None;
    for root in roots {
        let Ok(entries) = fs::read_dir(root) else { continue };
        let mut found: Vec<(String, PathBuf)> = entries
            .filter_map(|entry| {
                let entry = entry.ok()?;
                let lower = entry.file_name().into_string().ok()?.to_ascii_lowercase();
                lower.starts_with(FOLDER_PREFIX).then(|| (lower, entry.path()))
            })
            .collect();
        // Sort so ties within one root are deterministic regardless of filesystem order.
        found.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
        for (lower, folder) in found {
            if let Some(install) = check_binary(folder.join("bin").join(LINUX_BINARY))
                && best.as_ref().is_none_or(|(name, _)| lower > *name)
            {
                best = Some((lower, install));
            }
        }
    }
    best.map(|(_, install)| install)
}

pub(crate) fn api_flag(api: Api) -> Option<&'static str> {
    match api {
        Api::Vulkan => Some("-vulkan"),
        Api::OpenGl => Some("-opengl"),
        Api::Direct3D12 => Some("-direct3d12"),
        Api::Direct3D11 => Some("-direct3d11"),
        Api::Direct3D9 => None,
    }
}

/// Command-line arguments for a GravityMark run, matching the reference runs.
///
/// `fullscreen` is for a window that would not fit: see `needs_fullscreen`.
pub fn arguments(api: Api, preset: Preset, fullscreen: bool, times_file: &Path) -> Vec<OsString> {
    let mut args = Vec::with_capacity(25);
    if let Some(flag) = api_flag(api) {
        args.push(flag.into());
    }
    let temporal = if preset.temporal { "1" } else { "0" };
    let (w, h, ast) = (preset.width.to_string(), preset.height.to_string(), preset.asteroids.to_string());
    args.extend(["-temporal", temporal, "-width", &w, "-height", &h].map(OsString::from));
    let whole_screen = if fullscreen { "1" } else { "0" };
    args.extend(["-fullscreen", whole_screen, "-vsync", "0"].map(OsString::from));
    args.extend(["-asteroids", &ast].map(OsString::from));
    args.extend("-fps 1 -info 1 -sensors 0 -benchmark 1 -close 1 -times".split(' ').map(OsString::from));
    args.push(times_file.as_os_str().to_owned());
    args
}

fn strip_controls(text: &str) -> String {
    text.chars()
        .filter_map(|ch| if ch == '\t' { Some(' ') } else { (!ch.is_control()).then_some(ch) })
        .collect()
}

fn is_timestamp(prefix: &str) -> bool {
    let t = prefix.trim();
    !t.is_empty()
        && t.chars().any(|c| c.is_ascii_digit())
        && t.chars().all(|c| c.is_ascii_digit() || matches!(c, '.' | ':' | ' ' | 'm' | 's' | 'u' | 'n'))
}

/// Splits a GravityMark log line (`M:  2:48.300: ...` or `E:   4.712 s: ...`) into its level byte
/// and message payload.
fn split_log_line(line: &str) -> Option<(u8, &str)> {
    let trimmed = line.trim_start();
    let bytes = trimmed.as_bytes();
    if bytes.len() < 2 || !bytes[0].is_ascii_uppercase() || bytes[1] != b':' {
        return None;
    }
    let rest = &trimmed[2..];
    // Colons inside timestamps (`2:48.300`) precede digits; the delimiter before the message is `": "`.
    let message = match rest.find(": ") {
        Some(at) if is_timestamp(&rest[..at]) => &rest[at + 2..],
        _ => rest,
    };
    Some((bytes[0], message.trim()))
}

fn parse_log_api(text: &str) -> Option<Api> {
    let norm: String =
        text.chars().filter(|c| !c.is_ascii_whitespace()).map(|c| c.to_ascii_lowercase()).collect();
    match norm.as_str() {
        "vulkan" => Some(Api::Vulkan),
        "opengl" => Some(Api::OpenGl),
        "direct3d12" | "d3d12" => Some(Api::Direct3D12),
        "direct3d11" | "d3d11" => Some(Api::Direct3D11),
        _ => None,
    }
}

fn parse_grouped_u32(text: &str) -> Option<u32> {
    let t = text.trim();
    (!t.is_empty() && t.chars().all(|c| c.is_ascii_digit() || c == ','))
        .then(|| t.chars().filter(|&c| c != ',').collect::<String>().parse().ok())
        .flatten()
}

fn parse_resolution(text: &str) -> Option<(u32, u32)> {
    let (w, h) = text.trim().split_once(['x', 'X'])?;
    let (width, height) = (w.trim().parse().ok()?, h.trim().parse().ok()?);
    (width > 0 && height > 0).then_some((width, height))
}

fn parse_positive_f32(text: &str) -> Option<f32> {
    let t = text.trim();
    let value: f64 = (!t.starts_with('-')).then(|| t.parse().ok()).flatten()?;
    let narrow = value as f32;
    (value.is_finite() && value > 0.0 && narrow.is_finite() && narrow > 0.0).then_some(narrow)
}

fn stderr_canceled(stderr: &str) -> bool {
    stderr.lines().any(|raw| strip_controls(raw).contains("Benchmark Canceled"))
}

/// Whether a window of the preset's size is cut on a screen of `width` x `height`. Windows keeps a
/// window with its title bar within the screen. A Direct3D picture keeps its size in the smaller
/// window; a Vulkan one takes the window's, and GravityMark then cancels its benchmark.
#[cfg(any(windows, test))]
fn needs_fullscreen(api: Api, preset: Preset, width: u32, height: u32) -> bool {
    /// More than a title bar takes, also at a large scale.
    const TITLE_BAR: u32 = 120;
    api == Api::Vulkan
        && width >= preset.width
        && height >= preset.height
        && height < preset.height + TITLE_BAR
}

/// The size GravityMark last gave its picture, by its log.
fn last_resize(stdout: &str) -> Option<(u32, u32)> {
    stdout
        .lines()
        .filter_map(|raw| {
            let cleaned = strip_controls(raw);
            let (b'M', message) = split_log_line(&cleaned)? else { return None };
            parse_resolution(message.strip_prefix("Resizing ")?.strip_suffix(" frame")?)
        })
        .next_back()
}

/// Why a run that cancelled its benchmark and then stayed open was stopped: its window got another
/// size, or the error in front of the cancellation, where there is one.
fn gave_up_reason(stdout: &str, stderr: &str, asked: Api, preset: Preset) -> String {
    if let Some((width, height)) = last_resize(stdout)
        && (width, height) != (preset.width, preset.height)
    {
        return format!(
            "GravityMark gave up with {}: its window became {width} × {height} instead of {} × {}. A larger \
             display for this machine helps.",
            asked.label(),
            preset.width,
            preset.height
        );
    }
    let before: String = stderr
        .lines()
        .take_while(|raw| !raw.contains("Benchmark Canceled"))
        .flat_map(|raw| [raw, "\n"])
        .collect();
    match last_stderr_error(&before) {
        Some(error) => format!("GravityMark gave up with {}: {error}", asked.label()),
        None => format!("GravityMark gave up with {}.", asked.label()),
    }
}

fn unfinished_reason(stderr: &str, asked: Api, exit: Option<Exit>) -> String {
    match exit {
        #[cfg(any(unix, test))]
        Some(Exit::Signal(sig)) => {
            return format!("GravityMark crashed with {} (signal {sig}).", asked.label());
        }
        Some(Exit::Code(code)) if (code as u32) >= NTSTATUS_MIN => {
            return format!("GravityMark crashed with {} (0x{:08x}).", asked.label(), code as u32);
        }
        _ => {}
    }
    if stderr_canceled(stderr) {
        return "GravityMark was closed before it was done.".to_owned();
    }
    if let Some(error) = last_stderr_error(stderr) {
        return format!("GravityMark did not finish: {error}");
    }
    match exit {
        Some(Exit::Code(0)) => "GravityMark was closed before it was done.".to_owned(),
        Some(Exit::Code(code)) => format!("GravityMark did not finish (exit code {code})"),
        _ => "GravityMark did not finish".to_owned(),
    }
}

fn last_stderr_error(stderr: &str) -> Option<String> {
    stderr
        .lines()
        .filter_map(|raw| {
            let cleaned = strip_controls(raw);
            let (b'E', msg) = split_log_line(&cleaned)? else { return None };
            (!msg.is_empty()).then(|| msg.to_owned())
        })
        .next_back()
}

/// Parses GravityMark's stdout and stderr together with optional stats computed from its times
/// file. Only lines after `Benchmark Finished` count as the result.
pub(crate) fn parse_output(
    stdout: &str,
    stderr: &str,
    asked: Api,
    times: Option<TimesStats>,
    exit: Option<Exit>,
) -> Result<Measured, String> {
    let (mut build_version, mut done_version) = (None, None);
    let mut finished = false;
    let (mut reported_api, mut guest, mut resolution) = (None, None, None);
    let (mut temporal, mut asteroids, mut score, mut score_invalid, mut printed_fps) =
        (false, None, None, false, None);

    for raw in stdout.lines() {
        let cleaned = strip_controls(raw);
        let Some((b'M', message)) = split_log_line(&cleaned) else { continue };
        if !finished {
            if let Some(ver) = message.strip_prefix("Build Version:").map(str::trim) {
                if !ver.is_empty() {
                    build_version = Some(ver.to_owned());
                }
            } else if message == "Benchmark Finished" {
                finished = true;
            }
            continue;
        }
        if let Some((key, value)) = message.split_once(':') {
            let value = value.trim();
            match key.trim() {
                "API" => reported_api = Some(value.to_owned()),
                "Platform" if value.eq_ignore_ascii_case("linux") => guest = Some(Guest::Linux),
                "Platform" if value.eq_ignore_ascii_case("windows") => guest = Some(Guest::Windows),
                "Resolution" => resolution = parse_resolution(value),
                "Antialiasing" => temporal = value.eq_ignore_ascii_case("temporal"),
                "Asteroids" => asteroids = parse_grouped_u32(value).filter(|&n| n > 0),
                "Score" => match parse_grouped_u32(value) {
                    Some(parsed) => (score, score_invalid) = (Some(parsed), false),
                    None => score_invalid = true,
                },
                "FPS" => printed_fps = parse_positive_f32(value),
                _ => {}
            }
        } else if let Some(ver) =
            message.strip_prefix("GravityMark ").and_then(|s| s.strip_suffix(" Done")).map(str::trim)
            && !ver.is_empty()
        {
            done_version = Some(ver.to_owned());
        }
    }

    if !finished {
        return Err(unfinished_reason(stderr, asked, exit));
    }

    let api_text = reported_api.ok_or("GravityMark did not report which API it used")?;
    let api = match parse_log_api(&api_text) {
        Some(api) if api == asked => api,
        Some(other) => {
            return Err(format!("GravityMark ran with {} instead of {}", other.label(), asked.label()));
        }
        None => return Err(format!("GravityMark ran with {api_text} instead of {}", asked.label())),
    };
    let (width, height) = resolution.ok_or("GravityMark did not report a valid resolution")?;
    let asteroids = asteroids.ok_or("GravityMark did not report an asteroid count")?;
    if score_invalid {
        return Err("GravityMark reported an invalid score".to_owned());
    }
    let program_version = done_version.or(build_version).ok_or("GravityMark did not report its version")?;
    let (fps, median_fps, low_fps) = match times {
        Some(stats) => (stats.fps, Some(stats.median_fps), Some(stats.low_fps)),
        None => (printed_fps.ok_or("GravityMark did not report a valid FPS")?, None, None),
    };
    Ok(Measured {
        guest: guest.unwrap_or(Guest::HERE),
        api,
        preset: Preset { width, height, asteroids, temporal },
        program_version,
        score,
        fps,
        median_fps,
        low_fps,
    })
}

#[cfg(test)]
#[path = "gravitymark_tests.rs"]
pub(crate) mod tests;
