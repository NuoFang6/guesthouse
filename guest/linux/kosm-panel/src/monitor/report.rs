//! The compatibility report: what the monitor's measurements say about how a program runs on
//! Kosmodrom, as a few findings a person can read and the diagnostics package carries. Every
//! finding states something measured or read; where nothing was measured it says that.

use super::collect::ALIVE_S;
use super::model::{Driver, FrameStats, NoteKind, Program, Renderer, System, bytes_text};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Level {
    Good,
    Note,
    Problem,
}

impl Level {
    pub fn word(self) -> &'static str {
        match self {
            Level::Good => "good",
            Level::Note => "note",
            Level::Problem => "problem",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Finding {
    pub level: Level,
    pub title: String,
    pub detail: String,
}

/// The findings for a program at `now_s`, the most serious first.
pub fn of(program: &Program, driver: Option<&Driver>, system: &System, now_s: f64) -> Vec<Finding> {
    let mut findings = Vec::new();
    let mut say = |level, title: &str, detail: String| {
        findings.push(Finding { level, title: title.to_owned(), detail });
    };

    match program.renderer {
        Renderer::Kosmodrom => say(Level::Good, "Draws on Kosmodrom", program.api_line()),
        Renderer::Software => say(
            Level::Problem,
            "Draws on the processors",
            "The program has a software driver loaded and none of Kosmodrom's: it got no GPU.".to_owned(),
        ),
        Renderer::Unknown => say(
            Level::Note,
            "The driver that draws is not known",
            "A graphics library is loaded, and neither Kosmodrom's driver nor a software one was seen."
                .to_owned(),
        ),
    }
    if let Some(driver) = driver.filter(|driver| !driver.ready) {
        say(Level::Problem, "Kosmodrom is not ready", format!("The guest's driver says: {}.", driver.state));
    }

    let recent = FrameStats::of(&program.frames.recent(now_s, 10.0));
    match (program.feeds.is_empty(), recent) {
        (true, _) => say(
            Level::Note,
            "No frame times",
            "The driver in this program does not report its pictures, so nothing here is about their rate."
                .to_owned(),
        ),
        (false, None) => say(
            Level::Note,
            "No picture in the last ten seconds",
            "The program showed none: it waits, loads, or has stopped drawing.".to_owned(),
        ),
        (false, Some(stats)) => {
            let rate = format!("{:.0} pictures a second over the last ten seconds", stats.fps);
            if program.frames.recent(now_s, ALIVE_S).is_empty() {
                say(Level::Note, "No picture in the last two seconds", format!("{rate} before that."));
            } else if stats.count >= 100 && stats.p99_ms > 3.0 * stats.median_ms {
                say(
                    Level::Note,
                    "Uneven frame times",
                    format!(
                        "{rate}; one picture in a hundred takes over {:.1} ms, the usual one {:.1} ms.",
                        stats.p99_ms, stats.median_ms
                    ),
                );
            } else {
                say(
                    Level::Good,
                    "Even frame times",
                    format!("{rate}, 99 of 100 under {:.1} ms.", stats.p99_ms),
                );
            }
        }
    }

    for (kind, level, title) in [
        (NoteKind::Unimplemented, Level::Problem, "Calls the driver has no code for"),
        (NoteKind::Refused, Level::Note, "Features the driver refused"),
        (NoteKind::Fallback, Level::Note, "Done another way than asked"),
    ] {
        let names: Vec<&str> = program
            .feeds
            .iter()
            .flat_map(|feed| &feed.notes)
            .filter(|note| note.kind == kind)
            .map(|note| note.name.as_str())
            .collect();
        if let Some((first, more)) = names.split_first() {
            let detail = match more.len() {
                0 => (*first).to_owned(),
                n => format!("{first} and {n} more"),
            };
            say(level, title, detail);
        }
    }

    if system.memory_total > 0 && system.memory_used as f64 > 0.9 * system.memory_total as f64 {
        say(
            Level::Problem,
            "The machine's memory is nearly full",
            format!(
                "{} of {} are in use. A machine that runs out of memory stutters.",
                bytes_text(system.memory_used),
                bytes_text(system.memory_total)
            ),
        );
    }
    if let Some(under) = program.runs_under {
        say(
            Level::Note,
            "Not this machine's own kind of program",
            format!("It runs under {under}: its processor time includes the translation."),
        );
    }
    findings.sort_by_key(|finding| std::cmp::Reverse(finding.level));
    findings
}

/// The report in a word or two: its most serious finding's level.
pub fn verdict(findings: &[Finding]) -> (Level, &'static str) {
    match findings.iter().map(|finding| finding.level).max() {
        Some(Level::Problem) => (Level::Problem, "Problems found"),
        Some(Level::Note) => (Level::Note, "Runs, with notes"),
        Some(Level::Good) => (Level::Good, "Runs well"),
        None => (Level::Note, "Nothing measured"),
    }
}

#[cfg(test)]
mod tests {
    use super::super::model::{Api, FeedFacts, Frames, Machine, Note};
    use super::*;

    fn program(renderer: Renderer, times: &[f32], notes: Vec<Note>) -> Program {
        let mut frames = Frames::default();
        for (n, time) in times.iter().enumerate() {
            frames.push(*time, 10.0 - (times.len() - n) as f64 * 0.005);
        }
        Program {
            pid: 1,
            name: "GoKart.exe".into(),
            apis: vec![Api::Direct3D12],
            layers: Vec::new(),
            renderer,
            machine: Machine::Native,
            runs_under: None,
            desktop: false,
            foreground: true,
            cpu_percent: Some(50.0),
            memory_bytes: Some(1 << 30),
            feeds: vec![FeedFacts {
                api: Api::Direct3D12,
                driver: "ruxnumd 0.3.242.0".into(),
                detail: String::new(),
                machine: Machine::Native,
                width: 1280,
                height: 720,
                frames: times.len() as u64,
                notes,
            }],
            frames,
        }
    }

    const ROOMY: System =
        System { cpu_percent: Some(20.0), processors: 4, memory_total: 100, memory_used: 40 };

    #[test]
    fn a_program_that_runs_well_is_said_to() {
        let findings = of(&program(Renderer::Kosmodrom, &[5.0; 400], Vec::new()), None, &ROOMY, 10.0);
        let titles: Vec<&str> = findings.iter().map(|f| f.title.as_str()).collect();
        assert_eq!(titles, ["Draws on Kosmodrom", "Even frame times"]);
        assert_eq!(verdict(&findings), (Level::Good, "Runs well"));
        assert!(findings[1].detail.starts_with("200 pictures a second"));
    }

    #[test]
    fn problems_come_first() {
        let mut times = vec![5.0f32; 390];
        times.extend([40.0; 10]);
        let notes = vec![
            Note { kind: NoteKind::Unimplemented, name: "pfnCreateSamplerFeedback".into(), count: 1 },
            Note { kind: NoteKind::Unimplemented, name: "pfnResolveQueryData".into(), count: 1 },
            Note { kind: NoteKind::Refused, name: "OPTIONS7".into(), count: 4 },
        ];
        let full = System { memory_used: 95, ..ROOMY };
        let driver = Driver { version: None, state: "gone".into(), ready: false };
        let findings = of(&program(Renderer::Software, &times, notes), Some(&driver), &full, 10.0);
        let problems: Vec<&str> =
            findings.iter().filter(|f| f.level == Level::Problem).map(|f| f.title.as_str()).collect();
        assert_eq!(
            problems,
            [
                "Draws on the processors",
                "Kosmodrom is not ready",
                "Calls the driver has no code for",
                "The machine's memory is nearly full"
            ]
        );
        assert_eq!(findings[0].level, Level::Problem);
        assert_eq!(verdict(&findings).1, "Problems found");
        let by_title = |title: &str| findings.iter().find(|f| f.title == title).unwrap();
        assert_eq!(
            by_title("Calls the driver has no code for").detail,
            "pfnCreateSamplerFeedback and 1 more"
        );
        assert_eq!(by_title("Features the driver refused").detail, "OPTIONS7");
        assert!(by_title("Uneven frame times").detail.contains("over 40.0 ms"));
    }

    #[test]
    fn without_a_record_nothing_is_said_about_the_rate() {
        let mut program = program(Renderer::Kosmodrom, &[], Vec::new());
        program.feeds.clear();
        program.name = "tool".into();
        let findings = of(&program, None, &ROOMY, 10.0);
        assert_eq!(findings[0].title, "No frame times");
        assert_eq!(verdict(&findings), (Level::Note, "Runs, with notes"));
    }
}
