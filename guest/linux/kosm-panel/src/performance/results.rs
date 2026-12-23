//! Saved benchmark results for this account in one JSON file (`benchmarks.json`). Reads are
//! capped, unknown fields are ignored, broken entries are skipped, and order in the file decides
//! what is newest and what is dropped past 200. Unreadable and newer-format files are never
//! touched; only files read as foreign are moved aside to `benchmarks.json.old` (`.old.1` .. `.old.9`).

use super::model::{BenchResult, Guest, Preset};
use crate::monitor::model::Api;
use serde_json::{Map, Number, Value, json};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

pub(crate) const FORMAT: &str = "kosmodrom-benchmarks";
pub(crate) const FORMAT_VERSION: u64 = 1;
const FILE_NAME: &str = "benchmarks.json";
const BACKUP_NAME: &str = "benchmarks.json.old";
const MAX_BACKUP_INDEX: u32 = 9;
/// Largest file read from disk (1 MiB); 200 results take well under 100 KiB.
const MAX_BYTES: usize = 1024 * 1024;
const MAX_ENTRIES: usize = 200;

/// The account's folder for `benchmarks.json`, or `None` if the account has no suitable home.
#[cfg(windows)]
pub fn dir() -> Option<PathBuf> {
    let base = PathBuf::from(std::env::var_os("LOCALAPPDATA")?);
    base.is_absolute().then(|| base.join("Kosmodrom"))
}

/// The account's folder for `benchmarks.json`, or `None` if the account has no suitable home.
#[cfg(not(windows))]
pub fn dir() -> Option<PathBuf> {
    if let Some(xdg) = std::env::var_os("XDG_STATE_HOME") {
        let base = PathBuf::from(xdg);
        if base.is_absolute() {
            return Some(base.join("kosmodrom"));
        }
    }
    let home = PathBuf::from(std::env::var_os("HOME")?);
    home.is_absolute().then(|| home.join(".local/state/kosmodrom"))
}

/// Loads this account's saved results from `dir/benchmarks.json`. Missing, foreign, unreadable or
/// newer-version files return an empty list without touching the file.
pub fn load(dir: &Path) -> Vec<BenchResult> {
    match inspect(&dir.join(FILE_NAME)) {
        FileState::Ours(results) => results,
        FileState::Missing | FileState::Foreign | FileState::Unreadable(_) | FileState::Newer(_) => {
            Vec::new()
        }
    }
}

/// Appends `result` to an in-memory session list, keeping at most the newest 200 entries by order.
#[cfg(any(windows, target_os = "linux", test))]
pub fn append_session(entries: &mut Vec<BenchResult>, result: BenchResult) {
    entries.push(result);
    trim_to_newest(entries);
}

/// Appends `result` to `dir/benchmarks.json`, keeping at most the last 200 entries in file order.
/// Unreadable and newer-format files return an error without touching anything; only foreign files
/// are moved aside first.
pub fn add(dir: &Path, result: &BenchResult) -> Result<(), String> {
    validate_result(result)?;
    fs::create_dir_all(dir).map_err(|why| format!("could not create the folder for {FILE_NAME}: {why}"))?;
    let path = dir.join(FILE_NAME);
    let mut entries = match inspect(&path) {
        FileState::Missing => Vec::new(),
        FileState::Ours(entries) => entries,
        FileState::Unreadable(why) => return Err(why),
        FileState::Newer(version) => return Err(newer_file_error(version)),
        FileState::Foreign => {
            move_foreign_aside(dir, &path)?;
            Vec::new()
        }
    };
    entries.push(result.clone());
    trim_to_newest(&mut entries);
    write_atomic(&path, &entries)
}

/// Removes `dir/benchmarks.json` when it is ours. Missing or foreign files are left alone;
/// unreadable and newer-format files return an error without touching anything.
pub fn forget(dir: &Path) -> Result<(), String> {
    let path = dir.join(FILE_NAME);
    match inspect(&path) {
        FileState::Missing | FileState::Foreign => Ok(()),
        FileState::Unreadable(why) => Err(why),
        FileState::Newer(version) => Err(newer_file_error(version)),
        FileState::Ours(_) => {
            fs::remove_file(&path).map_err(|why| format!("could not remove {FILE_NAME}: {why}"))
        }
    }
}

enum FileState {
    Missing,
    Ours(Vec<BenchResult>),
    Foreign,
    Unreadable(String),
    Newer(u64),
}

fn newer_file_error(version: u64) -> String {
    format!(
        "{FILE_NAME} was written by a newer version of Kosmodrom (version {version}) and was left as it is"
    )
}

fn inspect(path: &Path) -> FileState {
    let meta = match fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(why) if why.kind() == io::ErrorKind::NotFound => return FileState::Missing,
        Err(why) => return FileState::Unreadable(format!("could not read {FILE_NAME}: {why}")),
    };
    if !meta.file_type().is_file() {
        return FileState::Unreadable(format!("{FILE_NAME} is not a regular file"));
    }
    let file = match File::open(path) {
        Ok(file) => file,
        Err(why) => return FileState::Unreadable(format!("could not open {FILE_NAME}: {why}")),
    };
    let mut bytes = Vec::new();
    if let Err(why) = file.take(MAX_BYTES as u64 + 1).read_to_end(&mut bytes) {
        return FileState::Unreadable(format!("could not read {FILE_NAME}: {why}"));
    }
    if bytes.len() > MAX_BYTES {
        return FileState::Foreign;
    }
    let Ok(root) = serde_json::from_slice::<Value>(&bytes) else { return FileState::Foreign };
    let Some(obj) = root.as_object() else { return FileState::Foreign };
    if obj.get("format").and_then(Value::as_str) != Some(FORMAT) {
        return FileState::Foreign;
    }
    match obj.get("version").and_then(Value::as_u64) {
        Some(FORMAT_VERSION) => {}
        Some(version) if version > FORMAT_VERSION => return FileState::Newer(version),
        _ => return FileState::Foreign,
    }
    let Some(items) = obj.get("results").and_then(Value::as_array) else { return FileState::Foreign };
    let mut results: Vec<BenchResult> = items.iter().filter_map(|item| parse_entry(item).ok()).collect();
    trim_to_newest(&mut results);
    FileState::Ours(results)
}

fn backup_name(index: u32) -> String {
    if index == 0 { BACKUP_NAME.to_owned() } else { format!("{BACKUP_NAME}.{index}") }
}

fn move_foreign_aside(dir: &Path, path: &Path) -> Result<(), String> {
    for index in 0..=MAX_BACKUP_INDEX {
        let name = backup_name(index);
        let backup = dir.join(&name);
        match fs::symlink_metadata(&backup) {
            Err(why) if why.kind() == io::ErrorKind::NotFound => {
                return fs::rename(path, &backup)
                    .map_err(|why| format!("could not move {FILE_NAME} to {name}: {why}"));
            }
            Ok(_) => continue,
            Err(why) => return Err(format!("could not check {name}: {why}")),
        }
    }
    Err(format!(
        "could not move {FILE_NAME} aside: {BACKUP_NAME} through {BACKUP_NAME}.{MAX_BACKUP_INDEX} already exist"
    ))
}

fn trim_to_newest(entries: &mut Vec<BenchResult>) {
    if entries.len() > MAX_ENTRIES {
        let drop_count = entries.len() - MAX_ENTRIES;
        entries.drain(..drop_count);
    }
}

fn validate_result(result: &BenchResult) -> Result<(), String> {
    if !result.fps.is_finite() || result.fps <= 0.0 {
        return Err("cannot save a benchmark result with an invalid FPS".to_owned());
    }
    if result.median_fps.is_some_and(|median| !median.is_finite() || median <= 0.0) {
        return Err("cannot save a benchmark result with an invalid median FPS".to_owned());
    }
    if result.low_fps.is_some_and(|low| !low.is_finite() || low <= 0.0) {
        return Err("cannot save a benchmark result with an invalid low FPS".to_owned());
    }
    if result.preset.width == 0 || result.preset.height == 0 || result.preset.asteroids == 0 {
        return Err("cannot save a benchmark result with an empty preset".to_owned());
    }
    if result.program_version.trim().is_empty() {
        return Err("cannot save a benchmark result without a program version".to_owned());
    }
    Ok(())
}

fn write_atomic(path: &Path, entries: &[BenchResult]) -> Result<(), String> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let doc = json!({
        "format": FORMAT,
        "version": FORMAT_VERSION,
        "results": entries.iter().map(entry_to_value).collect::<Vec<_>>(),
    });
    let mut text =
        serde_json::to_string_pretty(&doc).map_err(|why| format!("could not format {FILE_NAME}: {why}"))?;
    text.push('\n');

    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    let pid = std::process::id();
    let mut last_err = None;
    for _ in 0..32 {
        let seq = NEXT.fetch_add(1, Ordering::Relaxed);
        let temp = parent.join(format!("{FILE_NAME}.new.{pid}.{seq}"));
        match OpenOptions::new().write(true).create_new(true).open(&temp) {
            Ok(mut file) => {
                if let Err(why) = file.write_all(text.as_bytes()).and_then(|()| file.flush()) {
                    drop(file);
                    let _ = fs::remove_file(&temp);
                    return Err(format!("could not write {FILE_NAME}: {why}"));
                }
                drop(file);
                if let Err(why) = fs::rename(&temp, path) {
                    let _ = fs::remove_file(&temp);
                    return Err(format!("could not save {FILE_NAME}: {why}"));
                }
                return Ok(());
            }
            Err(why) if why.kind() == io::ErrorKind::AlreadyExists => {
                last_err = Some(why);
            }
            Err(why) => return Err(format!("could not create a temporary file for {FILE_NAME}: {why}")),
        }
    }
    Err(format!(
        "could not create a temporary file for {FILE_NAME}: {}",
        last_err.map_or_else(|| "file exists".to_owned(), |e| e.to_string())
    ))
}

pub(crate) fn api_word(api: Api) -> &'static str {
    match api {
        Api::Direct3D9 => "direct3d9",
        Api::Direct3D11 => "direct3d11",
        Api::Direct3D12 => "direct3d12",
        Api::Vulkan => "vulkan",
        Api::OpenGl => "opengl",
    }
}

pub(crate) fn parse_api_word(word: &str) -> Option<Api> {
    match word {
        "direct3d9" => Some(Api::Direct3D9),
        "direct3d11" => Some(Api::Direct3D11),
        "direct3d12" => Some(Api::Direct3D12),
        "vulkan" => Some(Api::Vulkan),
        "opengl" => Some(Api::OpenGl),
        _ => None,
    }
}

pub(crate) fn parse_guest_word(word: &str) -> Option<Guest> {
    match word {
        "linux" => Some(Guest::Linux),
        "windows" => Some(Guest::Windows),
        _ => None,
    }
}

fn clean_text(text: &str) -> String {
    text.chars().filter(|ch| !ch.is_control()).collect::<String>().trim().to_owned()
}

fn f32_to_value(value: f32) -> Value {
    // Rust's shortest f32 formatting avoids f64 noise and round-trips bit-for-bit back to f32.
    value.to_string().parse::<Number>().map(Value::Number).unwrap_or_else(|_| json!(f64::from(value)))
}

fn entry_to_value(entry: &BenchResult) -> Value {
    let mut map = Map::new();
    map.insert("chip".into(), json!(entry.chip));
    map.insert("guest".into(), json!(entry.guest.word()));
    map.insert("api".into(), json!(api_word(entry.api)));
    map.insert(
        "preset".into(),
        json!({
            "width": entry.preset.width,
            "height": entry.preset.height,
            "asteroids": entry.preset.asteroids,
            "temporal": entry.preset.temporal,
        }),
    );
    map.insert("program_version".into(), json!(entry.program_version));
    map.insert("driver".into(), json!(entry.driver));
    map.insert("score".into(), json!(entry.score));
    map.insert("fps".into(), f32_to_value(entry.fps));
    map.insert("median_fps".into(), entry.median_fps.map_or(Value::Null, f32_to_value));
    map.insert("low_fps".into(), entry.low_fps.map_or(Value::Null, f32_to_value));
    map.insert("unix".into(), json!(entry.unix));
    map.insert("note".into(), json!(entry.note));
    Value::Object(map)
}

fn opt_string(obj: &Map<String, Value>, key: &str) -> Result<Option<String>, String> {
    match obj.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(raw)) => {
            let cleaned = clean_text(raw);
            Ok((!cleaned.is_empty()).then_some(cleaned))
        }
        Some(_) => Err(format!("field {key} is not a string")),
    }
}

fn req_u32(obj: &Map<String, Value>, key: &str) -> Result<u32, String> {
    let value = obj.get(key).and_then(Value::as_u64).ok_or_else(|| format!("missing or invalid {key}"))?;
    u32::try_from(value).map_err(|_| format!("field {key} out of range"))
}

fn opt_u32(obj: &Map<String, Value>, key: &str) -> Result<Option<u32>, String> {
    match obj.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(value) => {
            let num = value.as_u64().ok_or_else(|| format!("field {key} is not an integer"))?;
            u32::try_from(num).map(Some).map_err(|_| format!("field {key} out of range"))
        }
    }
}

fn parse_pos_f32(value: &Value, key: &str) -> Result<f32, String> {
    let raw = value.as_f64().ok_or_else(|| format!("field {key} is not a number"))?;
    if !raw.is_finite() || raw <= 0.0 {
        return Err(format!("field {key} must be finite and positive"));
    }
    let narrow = raw as f32;
    if !narrow.is_finite() || narrow <= 0.0 {
        return Err(format!("field {key} out of range"));
    }
    Ok(narrow)
}

/// Parses one JSON entry into a `BenchResult`. Unknown fields are ignored.
pub(crate) fn parse_entry(value: &Value) -> Result<BenchResult, String> {
    let obj = value.as_object().ok_or_else(|| "result entry is not an object".to_owned())?;
    let guest_word = obj.get("guest").and_then(Value::as_str).ok_or_else(|| "missing guest".to_owned())?;
    let guest = parse_guest_word(guest_word).ok_or_else(|| format!("unknown guest {guest_word}"))?;
    let api_word = obj.get("api").and_then(Value::as_str).ok_or_else(|| "missing api".to_owned())?;
    let api = parse_api_word(api_word).ok_or_else(|| format!("unknown api {api_word}"))?;

    let preset_obj =
        obj.get("preset").and_then(Value::as_object).ok_or_else(|| "missing preset".to_owned())?;
    let width = req_u32(preset_obj, "width")?;
    let height = req_u32(preset_obj, "height")?;
    let asteroids = req_u32(preset_obj, "asteroids")?;
    if width == 0 || height == 0 || asteroids == 0 {
        return Err("preset dimensions and asteroids must be positive".to_owned());
    }
    let temporal = preset_obj
        .get("temporal")
        .and_then(Value::as_bool)
        .ok_or_else(|| "missing preset.temporal".to_owned())?;

    let raw_ver = obj
        .get("program_version")
        .and_then(Value::as_str)
        .ok_or_else(|| "missing program_version".to_owned())?;
    let program_version = clean_text(raw_ver);
    if program_version.is_empty() {
        return Err("program_version is empty".to_owned());
    }

    let fps_val = obj.get("fps").ok_or_else(|| "missing fps".to_owned())?;
    let fps = parse_pos_f32(fps_val, "fps")?;
    let median_fps = match obj.get("median_fps") {
        None | Some(Value::Null) => None,
        Some(val) => Some(parse_pos_f32(val, "median_fps")?),
    };
    let low_fps = match obj.get("low_fps") {
        None | Some(Value::Null) => None,
        Some(val) => Some(parse_pos_f32(val, "low_fps")?),
    };
    let unix = obj.get("unix").and_then(Value::as_u64).ok_or_else(|| "missing unix".to_owned())?;

    Ok(BenchResult {
        chip: opt_string(obj, "chip")?,
        guest,
        api,
        preset: Preset { width, height, asteroids, temporal },
        program_version,
        driver: opt_string(obj, "driver")?,
        score: opt_u32(obj, "score")?,
        fps,
        median_fps,
        low_fps,
        unix,
        note: opt_string(obj, "note")?,
    })
}

#[cfg(test)]
#[path = "results_tests.rs"]
mod tests;
