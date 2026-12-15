//! The diagnostics package: what the monitor measured for one program, as one JSON file someone can
//! send to whoever looks after the driver. It is made in memory first, so that the page can show
//! what is in it before anything is written, and it is only ever written to a file here in the
//! guest: nothing is sent anywhere. It holds no window contents, no arguments and no folders: a
//! program is in it by its file name.

use super::model::{Driver, FrameStats, Gpu, Program, Snapshot, Usage};
use super::report;
use serde_json::{Map, Value, json};
use std::collections::VecDeque;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

pub const FORMAT: &str = "kosmodrom-diagnostics";
pub const FORMAT_VERSION: u32 = 1;
/// Frame times in a package at most: the newest.
const FRAMES_MOST: usize = 2000;

/// A part of the package, with what it is in a line for the preview.
#[derive(Clone, Debug)]
pub struct Section {
    pub key: &'static str,
    pub title: &'static str,
    pub what: String,
    pub value: Value,
}

impl Section {
    /// The part's size in the file, about.
    pub fn bytes(&self) -> usize {
        self.value.to_string().len()
    }
}

#[derive(Clone, Debug)]
pub struct Package {
    /// Seconds since 1970, UTC.
    pub written: u64,
    pub sections: Vec<Section>,
}

/// What a package is made of.
pub struct Input<'a> {
    pub now_unix: u64,
    pub panel_version: &'a str,
    pub guest: &'a [(&'static str, String)],
    pub driver: &'a Driver,
    pub snapshot: &'a Snapshot,
    pub program: Option<&'a Program>,
    pub history: &'a VecDeque<Usage>,
}

/// Two places after the point are enough for a reader, and keep the file small.
fn round2(value: f32) -> Value {
    json!((f64::from(value) * 100.0).round() / 100.0)
}

fn optional(value: Option<f32>) -> Value {
    value.map_or(Value::Null, round2)
}

fn program_value(program: &Program) -> Value {
    json!({
        "name": program.name,
        "pid": program.pid,
        "apis": program.apis.iter().map(|api| api.label()).collect::<Vec<_>>(),
        "layers": program.layers.iter().map(|layer| layer.label()).collect::<Vec<_>>(),
        "renderer": program.renderer.label(),
        "machine": program.machine.label(),
        "runs_under": program.runs_under,
        "draws": program.api_line(),
        "driver_records": program.feeds.iter().map(|feed| json!({
            "api": feed.api.label(),
            "driver": feed.driver,
            "detail": feed.detail,
            "width": feed.width,
            "height": feed.height,
            "frames": feed.frames,
        })).collect::<Vec<_>>(),
    })
}

impl Package {
    pub fn build(input: &Input<'_>) -> Package {
        let mut sections = Vec::new();
        let snapshot = input.snapshot;

        let mut guest = Map::new();
        for (name, value) in input.guest {
            guest.insert((*name).to_owned(), json!(value));
        }
        guest.insert("processors".into(), json!(snapshot.system.processors));
        guest.insert("memory_bytes".into(), json!(snapshot.system.memory_total));
        guest.insert("panel".into(), json!(input.panel_version));
        let system = input.guest.iter().find(|(name, _)| *name == "system").map_or("", |(_, v)| v.as_str());
        sections.push(Section {
            key: "guest",
            title: "This machine",
            what: format!(
                "{system}, {} processors, {} of memory",
                snapshot.system.processors,
                super::model::bytes_text(snapshot.system.memory_total)
            ),
            value: Value::Object(guest),
        });

        sections.push(Section {
            key: "driver",
            title: "Driver",
            what: format!(
                "{}, Kosmodrom {}",
                input.driver.version.as_deref().unwrap_or("no driver package found"),
                input.driver.state
            ),
            value: json!({
                "version": input.driver.version,
                "state": input.driver.state,
                "ready": input.driver.ready,
            }),
        });

        match input.program {
            Some(program) => {
                sections.push(Section {
                    key: "program",
                    title: "Program",
                    what: format!("{} (its file name only), {}", program.name, program.api_line()),
                    value: program_value(program),
                });
                let findings = report::of(program, Some(input.driver), &snapshot.system, snapshot.at_s);
                sections.push(Section {
                    key: "report",
                    title: "Compatibility report",
                    what: format!("{}: {} findings", report::verdict(&findings).1, findings.len()),
                    value: json!({
                        "verdict": report::verdict(&findings).1,
                        "findings": findings.iter().map(|finding| json!({
                            "level": finding.level.word(),
                            "title": finding.title,
                            "detail": finding.detail,
                        })).collect::<Vec<_>>(),
                    }),
                });
                let times = program.frames.last(FRAMES_MOST);
                let stats = FrameStats::of(&times);
                sections.push(Section {
                    key: "frames",
                    title: "Frame times",
                    what: match &stats {
                        Some(stats) => format!(
                            "{} frame times, {:.0} a second on average, slowest {:.1} ms",
                            stats.count, stats.fps, stats.max_ms
                        ),
                        None => "none: the driver in this program reports no frames".to_owned(),
                    },
                    value: json!({
                        "summary": stats.map(|stats| json!({
                            "count": stats.count,
                            "fps": round2(stats.fps),
                            "mean_ms": round2(stats.mean_ms),
                            "median_ms": round2(stats.median_ms),
                            "p95_ms": round2(stats.p95_ms),
                            "p99_ms": round2(stats.p99_ms),
                            "max_ms": round2(stats.max_ms),
                            "low1_fps": round2(stats.low1_fps),
                        })),
                        "not_timed": program.frames.missed,
                        "times_ms": times.iter().map(|time| round2(*time)).collect::<Vec<_>>(),
                    }),
                });
                let notes: Vec<Value> = program
                    .feeds
                    .iter()
                    .flat_map(|feed| {
                        feed.notes.iter().map(move |note| {
                            json!({
                                "api": feed.api.label(),
                                "kind": note.kind.word(),
                                "name": note.name,
                                "count": note.count,
                            })
                        })
                    })
                    .collect();
                sections.push(Section {
                    key: "missing",
                    title: "Missing graphics features",
                    what: match notes.len() {
                        0 => "none reported by the driver".to_owned(),
                        n => format!("{n} the driver reported for this program"),
                    },
                    value: Value::Array(notes),
                });
            }
            None => sections.push(Section {
                key: "program",
                title: "Program",
                what: "none: no drawing program was found".to_owned(),
                value: Value::Null,
            }),
        }

        let usage: Vec<Value> = input
            .history
            .iter()
            .map(|point| {
                json!({
                    "at_s": round2(point.at_s as f32),
                    "system_cpu_percent": optional(point.system_cpu),
                    "memory_used_bytes": point.memory_used,
                    "program_cpu_percent": optional(point.program_cpu),
                    "program_memory_bytes": point.program_memory,
                    "fps": optional(point.fps),
                    "gpu_busy_percent": optional(point.gpu_busy),
                })
            })
            .collect();
        sections.push(Section {
            key: "usage",
            title: "Processor and memory",
            what: format!("{} points, one a second", usage.len()),
            value: json!({
                "gpu": match &snapshot.gpu {
                    Some(Gpu::Busy(percent)) => json!({ "busy_percent": round2(*percent) }),
                    Some(Gpu::Unreported(why)) => json!({ "unreported": why }),
                    None => Value::Null,
                },
                "points": usage,
            }),
        });

        let others: Vec<&Program> =
            snapshot.programs.iter().filter(|p| Some(p.pid) != input.program.map(|p| p.pid)).collect();
        sections.push(Section {
            key: "other_programs",
            title: "Other drawing programs",
            what: match others.len() {
                0 => "none".to_owned(),
                _ => others.iter().map(|p| p.name.as_str()).collect::<Vec<_>>().join(", "),
            },
            value: others.iter().map(|p| program_value(p)).collect(),
        });
        Package { written: input.now_unix, sections }
    }

    /// The file's text.
    pub fn text(&self) -> String {
        let mut file = Map::new();
        file.insert("format".into(), json!(FORMAT));
        file.insert("version".into(), json!(FORMAT_VERSION));
        file.insert("written_utc".into(), json!(utc(self.written)));
        for section in &self.sections {
            file.insert(section.key.to_owned(), section.value.clone());
        }
        let mut text = serde_json::to_string_pretty(&Value::Object(file)).unwrap_or_default();
        text.push('\n');
        text
    }

    pub fn file_name(&self) -> String {
        let stamp: String = utc(self.written).chars().filter(char::is_ascii_digit).collect();
        format!("kosmodrom-diagnostics-{}-{}.json", &stamp[..8], &stamp[8..])
    }

    /// Writes the file into `folder`, which is made if it is not there. A file of that name is
    /// never written over.
    pub fn write(&self, folder: &Path) -> Result<PathBuf, String> {
        fs::create_dir_all(folder).map_err(|why| format!("{}: {why}", folder.display()))?;
        let path = folder.join(self.file_name());
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
            .map_err(|why| format!("{}: {why}", path.display()))?;
        file.write_all(self.text().as_bytes()).map_err(|why| format!("{}: {why}", path.display()))?;
        Ok(path)
    }
}

/// Where packages go: `Kosmodrom` in the account's Documents folder, or in its home where there is
/// no such folder. `None` when the account has no home.
pub fn folder() -> Option<PathBuf> {
    let home = PathBuf::from(std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })?);
    let documents = home.join("Documents");
    Some(if documents.is_dir() { documents } else { home }.join("Kosmodrom"))
}

/// Seconds since 1970 as "2026-12-15T10:15:00Z".
pub fn utc(unix: u64) -> String {
    let (days, rest) = (unix / 86400, unix % 86400);
    // Days to a date, after Howard Hinnant's civil_from_days.
    let z = days as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let day_of_era = z.rem_euclid(146_097);
    let year_of_era = (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let shifted_month = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * shifted_month + 2) / 5 + 1;
    let month = if shifted_month < 10 { shifted_month + 3 } else { shifted_month - 9 };
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    format!("{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z", rest / 3600, rest / 60 % 60, rest % 60)
}

#[cfg(test)]
mod tests {
    use super::super::model::{Api, FeedFacts, Frames, Machine, Note, NoteKind, Renderer, System};
    use super::*;

    fn program() -> Program {
        let mut frames = Frames::default();
        for n in 0..100 {
            frames.push(if n == 50 { 40.0 } else { 10.0 }, f64::from(n) * 0.01);
        }
        Program {
            pid: 4321,
            name: "Demo.exe".into(),
            apis: vec![Api::Direct3D12],
            layers: Vec::new(),
            renderer: Renderer::Kosmodrom,
            machine: Machine::X86_64,
            runs_under: None,
            desktop: false,
            foreground: true,
            cpu_percent: Some(120.0),
            memory_bytes: Some(1 << 30),
            feeds: vec![FeedFacts {
                api: Api::Direct3D12,
                driver: "ruxnumd 0.3.242".into(),
                detail: "feature level 12_1".into(),
                machine: Machine::Arm64Ec,
                width: 1920,
                height: 1080,
                frames: 5000,
                notes: vec![Note { kind: NoteKind::Refused, name: "SamplerFeedback".into(), count: 3 }],
            }],
            frames,
        }
    }

    fn package(with_program: bool) -> Package {
        let program = program();
        let snapshot = Snapshot {
            at_s: 1.0,
            system: System {
                cpu_percent: Some(40.0),
                processors: 4,
                memory_total: 8 << 30,
                memory_used: 3 << 30,
            },
            programs: vec![program.clone()],
            gpu: None,
        };
        let history: VecDeque<Usage> = [Usage {
            at_s: 11.0,
            system_cpu: Some(40.0),
            memory_used: 3 << 30,
            program_cpu: Some(120.0),
            program_memory: Some(1 << 30),
            fps: Some(98.5),
            gpu_busy: None,
        }]
        .into();
        let driver =
            Driver { version: Some("ruxnwddm 0.3.242.0".into()), state: "Ready".into(), ready: true };
        Package::build(&Input {
            now_unix: 1_797_329_700,
            panel_version: "0.20.1",
            guest: &[("system", "Windows 11".to_owned())],
            driver: &driver,
            snapshot: &snapshot,
            program: with_program.then_some(&program),
            history: &history,
        })
    }

    fn file_of(package: &Package) -> Value {
        serde_json::from_str(&package.text()).unwrap()
    }

    #[test]
    fn dates_are_right() {
        assert_eq!(utc(0), "1970-01-01T00:00:00Z");
        assert_eq!(utc(951_782_400), "2000-02-29T00:00:00Z");
        assert_eq!(utc(1_797_329_700), "2026-12-15T10:15:00Z");
    }

    #[test]
    fn a_package_holds_what_its_preview_says() {
        let package = package(true);
        assert_eq!(package.file_name(), "kosmodrom-diagnostics-20261215-101500.json");
        let keys: Vec<&str> = package.sections.iter().map(|s| s.key).collect();
        assert_eq!(
            keys,
            ["guest", "driver", "program", "report", "frames", "missing", "usage", "other_programs"]
        );
        let report = &file_of(&package)["report"];
        assert_eq!(report["verdict"], "Runs, with notes");
        let titles: Vec<&str> =
            report["findings"].as_array().unwrap().iter().filter_map(|f| f["title"].as_str()).collect();
        assert_eq!(titles, ["Features the driver refused", "Draws on Kosmodrom", "Even frame times"]);
        let file: Value = serde_json::from_str(&package.text()).unwrap();
        assert_eq!(file["format"], FORMAT);
        assert_eq!(file["written_utc"], "2026-12-15T10:15:00Z");
        assert_eq!(file["program"]["name"], "Demo.exe");
        assert_eq!(file["program"]["draws"], "Direct3D 12 on Kosmodrom");
        assert_eq!(file["frames"]["summary"]["count"], 100);
        assert_eq!(file["frames"]["summary"]["max_ms"], 40.0);
        assert_eq!(file["frames"]["times_ms"].as_array().unwrap().len(), 100);
        assert_eq!(file["missing"][0]["name"], "SamplerFeedback");
        assert_eq!(file["usage"]["points"][0]["fps"], 98.5);
        // Every part of the file is a part the preview names.
        let named: Vec<&str> = file.as_object().unwrap().keys().map(String::as_str).collect();
        assert!(
            named.iter().all(|key| keys.contains(key) || ["format", "version", "written_utc"].contains(key))
        );
        assert!(package.sections.iter().all(|s| !s.what.is_empty() && s.bytes() > 0));
    }

    #[test]
    fn a_package_without_a_program_says_so() {
        let package = package(false);
        let file: Value = serde_json::from_str(&package.text()).unwrap();
        assert!(file["program"].is_null());
        assert!(file.get("frames").is_none());
        assert_eq!(file["other_programs"][0]["name"], "Demo.exe");
    }

    #[test]
    fn a_file_is_never_written_over() {
        let folder = std::env::temp_dir().join(format!("kosm-bundle-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&folder);
        let package = package(true);
        let path = package.write(&folder).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), package.text());
        assert!(package.write(&folder).is_err());
        fs::remove_dir_all(&folder).unwrap();
    }
}
