//! The collector: a `Backend` looks at the guest (one for Linux, one for Windows), and the
//! `Collector` makes of two looks what a single one cannot say: shares of the processors, the frame
//! times since the last look, and which program the page is about.

use super::feed::{Reader, Record};
use super::model::{Api, Driver, Frames, Gpu, Layer, Machine, Program, Renderer, Snapshot, System, Usage};
use std::collections::{HashMap, VecDeque};
use std::time::Instant;

/// A driver's record as a backend read it: the bytes, and the record's count of pictures read just
/// before and just after them.
#[derive(Clone, Debug, Default)]
pub struct RawFeed {
    pub before: u64,
    pub bytes: Vec<u8>,
    pub after: u64,
}

/// A drawing program as a backend found it.
#[derive(Clone, Debug)]
pub struct RawProgram {
    pub pid: u32,
    pub name: String,
    pub apis: Vec<Api>,
    pub layers: Vec<Layer>,
    pub renderer: Renderer,
    pub machine: Machine,
    pub runs_under: Option<&'static str>,
    pub desktop: bool,
    pub foreground: bool,
    /// Processor time the program has used so far, in seconds.
    pub cpu_seconds: Option<f64>,
    pub memory_bytes: Option<u64>,
    pub feeds: Vec<RawFeed>,
}

/// The guest's counters as a backend read them.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct RawSystem {
    /// Processor time spent working and in all, since boot, in any one unit.
    pub cpu_busy: f64,
    pub cpu_total: f64,
    pub processors: u32,
    pub memory_total: u64,
    pub memory_used: u64,
}

#[derive(Clone, Debug, Default)]
pub struct Raw {
    pub system: RawSystem,
    pub programs: Vec<RawProgram>,
    pub gpu: Option<Gpu>,
}

/// A guest system's way of looking.
pub trait Backend: Send {
    /// One look. With `find` the backend looks for drawing programs anew, which is the slow part;
    /// without, only at those it found before.
    fn look(&mut self, find: bool) -> Raw;
    /// The installed driver. Asked seldom, and it may take a moment.
    fn driver(&mut self) -> Driver;
    /// What the guest is, for the diagnostics package: (name, value) pairs.
    fn guest_facts(&mut self) -> Vec<(&'static str, String)>;
}

/// Looks between two searches for programs: at four looks a second, a search every two seconds.
const FIND_EVERY: u64 = 8;
/// Looks between two points of the usage history: one a second.
const USAGE_EVERY: u64 = 4;
const USAGE_KEPT: usize = 600;
/// A program shows pictures while one came in this many seconds.
pub const ALIVE_S: f64 = 2.0;

#[derive(Default)]
struct Tracked {
    cpu_seconds: Option<f64>,
    readers: HashMap<Api, Reader>,
    frames: Frames,
}

pub struct Collector {
    backend: Box<dyn Backend>,
    started: Instant,
    looks: u64,
    last: Option<(f64, RawSystem)>,
    tracked: HashMap<u32, Tracked>,
    /// The program the page is about, until it stops showing pictures or another is chosen.
    current: Option<u32>,
    /// The program someone chose in the list.
    pub pinned: Option<u32>,
    pub history: VecDeque<Usage>,
}

impl Collector {
    pub fn new(backend: Box<dyn Backend>) -> Self {
        Self {
            backend,
            started: Instant::now(),
            looks: 0,
            last: None,
            tracked: HashMap::new(),
            current: None,
            pinned: None,
            history: VecDeque::new(),
        }
    }

    pub fn driver(&mut self) -> Driver {
        self.backend.driver()
    }

    pub fn guest_facts(&mut self) -> Vec<(&'static str, String)> {
        self.backend.guest_facts()
    }

    /// One look, at the time the clock says.
    pub fn look(&mut self) -> Snapshot {
        let find = self.looks.is_multiple_of(FIND_EVERY);
        let raw = self.backend.look(find);
        let now = self.started.elapsed().as_secs_f64();
        self.take(raw, now)
    }

    /// Makes a snapshot of a look taken at `now` seconds.
    pub fn take(&mut self, raw: Raw, now: f64) -> Snapshot {
        let elapsed = self.last.map(|(at, _)| now - at).filter(|s| *s > 0.0);
        let cpu_percent = self.last.and_then(|(_, before)| {
            let total = raw.system.cpu_total - before.cpu_total;
            let busy = raw.system.cpu_busy - before.cpu_busy;
            (total > 0.0).then(|| (busy / total * 100.0).clamp(0.0, 100.0) as f32)
        });
        let system = System {
            cpu_percent,
            processors: raw.system.processors,
            memory_total: raw.system.memory_total,
            memory_used: raw.system.memory_used,
        };
        self.tracked.retain(|pid, _| raw.programs.iter().any(|p| p.pid == *pid));
        let programs: Vec<Program> =
            raw.programs.into_iter().map(|p| self.program(p, now, elapsed)).collect();
        self.last = Some((now, raw.system));
        let snapshot = Snapshot { at_s: now, system, programs, gpu: raw.gpu };
        self.current = pick(&snapshot, self.pinned, self.current);
        if self.looks.is_multiple_of(USAGE_EVERY) {
            self.remember(&snapshot);
        }
        self.looks += 1;
        snapshot
    }

    fn program(&mut self, raw: RawProgram, now: f64, elapsed: Option<f64>) -> Program {
        let tracked = self.tracked.entry(raw.pid).or_default();
        let cpu_percent = match (tracked.cpu_seconds, raw.cpu_seconds, elapsed) {
            (Some(before), Some(after), Some(elapsed)) if after >= before => {
                Some(((after - before) / elapsed * 100.0) as f32)
            }
            _ => None,
        };
        tracked.cpu_seconds = raw.cpu_seconds;
        let records: Vec<(Record, u64, u64)> = raw
            .feeds
            .iter()
            .filter_map(|feed| Some((Record::parse(&feed.bytes)?, feed.before, feed.after)))
            .filter(|(record, ..)| record.pid == raw.pid)
            .collect();
        // The frame times are those of the API that has shown the most pictures.
        let most = records.iter().map(|(record, ..)| record.facts.frames).max();
        for (record, before, after) in &records {
            let fresh = tracked.readers.entry(record.facts.api).or_default().take(record, *before, *after);
            if Some(record.facts.frames) != most {
                continue;
            }
            tracked.frames.missed += fresh.missed;
            for (time_ms, ago_ms) in fresh.times_ms {
                tracked.frames.push(time_ms, now - f64::from(ago_ms) / 1000.0);
            }
        }
        Program {
            pid: raw.pid,
            name: raw.name,
            apis: raw.apis,
            layers: raw.layers,
            renderer: raw.renderer,
            machine: raw.machine,
            runs_under: raw.runs_under,
            desktop: raw.desktop,
            foreground: raw.foreground,
            cpu_percent,
            memory_bytes: raw.memory_bytes,
            feeds: records.into_iter().map(|(record, ..)| record.facts).collect(),
            frames: tracked.frames.clone(),
        }
    }

    /// The program the page is about, in a snapshot of this collector's.
    pub fn current<'a>(&self, snapshot: &'a Snapshot) -> Option<&'a Program> {
        let pid = self.current?;
        snapshot.programs.iter().find(|p| p.pid == pid)
    }

    fn remember(&mut self, snapshot: &Snapshot) {
        let program = self.current(snapshot);
        let fps = program.and_then(|p| {
            let recent = p.frames.recent(snapshot.at_s, 1.0);
            (!recent.is_empty()).then(|| super::model::FrameStats::of(&recent).map(|s| s.fps)).flatten()
        });
        if self.history.len() == USAGE_KEPT {
            self.history.pop_front();
        }
        self.history.push_back(Usage {
            at_s: snapshot.at_s,
            system_cpu: snapshot.system.cpu_percent,
            memory_used: snapshot.system.memory_used,
            program_cpu: program.and_then(|p| p.cpu_percent),
            program_memory: program.and_then(|p| p.memory_bytes),
            fps,
            gpu_busy: match snapshot.gpu {
                Some(Gpu::Busy(percent)) => Some(percent),
                _ => None,
            },
        });
    }
}

/// Which program the page is about: the chosen one while it runs; else the one it was about while
/// that still shows pictures; else the program in front if it shows pictures; else the one that
/// shows the most; else, with no pictures anywhere, the one on Kosmodrom that works hardest. The
/// desktop's own programs are never picked by themselves.
fn pick(snapshot: &Snapshot, pinned: Option<u32>, current: Option<u32>) -> Option<u32> {
    let alive = |p: &Program| !p.frames.recent(snapshot.at_s, ALIVE_S).is_empty();
    let by_pid = |pid: u32| snapshot.programs.iter().find(|p| p.pid == pid);
    if let Some(program) = pinned.and_then(by_pid) {
        return Some(program.pid);
    }
    let own: Vec<&Program> = snapshot.programs.iter().filter(|p| !p.desktop).collect();
    let showing: Vec<&Program> = own.iter().copied().filter(|p| alive(p)).collect();
    if let Some(program) = current.and_then(by_pid)
        && (alive(program) || showing.is_empty())
    {
        return Some(program.pid);
    }
    if let Some(program) = showing.iter().find(|p| p.foreground) {
        return Some(program.pid);
    }
    let count = |p: &Program| p.frames.recent(snapshot.at_s, ALIVE_S).len();
    if let Some(program) = showing.iter().max_by_key(|p| count(p)) {
        return Some(program.pid);
    }
    own.iter()
        .filter(|p| p.renderer == Renderer::Kosmodrom)
        .max_by(|a, b| a.cpu_percent.unwrap_or(0.0).total_cmp(&b.cpu_percent.unwrap_or(0.0)))
        .or(own.first())
        .map(|p| p.pid)
}

#[cfg(test)]
mod tests {
    use super::super::feed::record_bytes;
    use super::*;

    const MS: u64 = 1_000_000;

    fn raw_program(pid: u32, name: &str, shown: Option<&[u64]>) -> RawProgram {
        RawProgram {
            pid,
            name: name.into(),
            apis: vec![Api::Vulkan],
            layers: Vec::new(),
            renderer: Renderer::Kosmodrom,
            machine: Machine::Native,
            runs_under: None,
            desktop: false,
            foreground: false,
            cpu_seconds: Some(0.0),
            memory_bytes: Some(1 << 20),
            feeds: shown
                .map(|shown| RawFeed {
                    before: shown.len() as u64,
                    bytes: record_bytes(pid, 1, shown),
                    after: shown.len() as u64,
                })
                .into_iter()
                .collect(),
        }
    }

    struct Nothing;
    impl Backend for Nothing {
        fn look(&mut self, _find: bool) -> Raw {
            Raw::default()
        }
        fn driver(&mut self) -> Driver {
            Driver::default()
        }
        fn guest_facts(&mut self) -> Vec<(&'static str, String)> {
            Vec::new()
        }
    }

    fn raw(busy: f64, total: f64, programs: Vec<RawProgram>) -> Raw {
        let system =
            RawSystem { cpu_busy: busy, cpu_total: total, processors: 4, memory_total: 100, memory_used: 40 };
        Raw { system, programs, gpu: None }
    }

    #[test]
    fn shares_come_from_two_looks() {
        let mut collector = Collector::new(Box::new(Nothing));
        let mut game = raw_program(10, "game", None);
        let first = collector.take(raw(100.0, 400.0, vec![game.clone()]), 0.0);
        assert_eq!(first.system.cpu_percent, None);
        assert_eq!(first.programs[0].cpu_percent, None);
        game.cpu_seconds = Some(0.75);
        let second = collector.take(raw(150.0, 500.0, vec![game]), 0.5);
        assert_eq!(second.system.cpu_percent, Some(50.0));
        // 0.75 s of processor time in half a second: one and a half cores.
        assert_eq!(second.programs[0].cpu_percent, Some(150.0));
    }

    #[test]
    fn frame_times_reach_the_program_and_it_is_picked() {
        let mut collector = Collector::new(Box::new(Nothing));
        let mut shown: Vec<u64> = (0..10).map(|n| n * 10 * MS).collect();
        let idle = raw_program(5, "tool", None);
        collector.take(raw(0.0, 0.0, vec![idle.clone(), raw_program(10, "game", Some(&shown))]), 0.0);
        shown.extend((10..30).map(|n| n * 10 * MS));
        let snapshot =
            collector.take(raw(0.0, 0.0, vec![idle.clone(), raw_program(10, "game", Some(&shown))]), 0.25);
        let game = collector.current(&snapshot).unwrap();
        assert_eq!(game.name, "game");
        assert_eq!(game.frames.times_ms.len(), 20);
        assert!(game.frames.times_ms.iter().all(|t| *t == 10.0));
        assert_eq!(game.drawing().unwrap().api, Api::Vulkan);
        // The newest picture ended now, the one before it 10 ms earlier.
        assert!((game.frames.ends_s[19] - 0.25).abs() < 1e-9);
        assert!((game.frames.ends_s[18] - 0.24).abs() < 1e-6);
        // A chosen program stays, whatever shows pictures.
        collector.pinned = Some(5);
        let snapshot = collector.take(raw(0.0, 0.0, vec![idle, raw_program(10, "game", Some(&shown))]), 0.5);
        assert_eq!(collector.current(&snapshot).unwrap().name, "tool");
    }

    #[test]
    fn the_desktop_is_not_picked_by_itself() {
        let mut collector = Collector::new(Box::new(Nothing));
        let shown: Vec<u64> = (0..10).map(|n| n * 10 * MS).collect();
        let mut desktop = raw_program(2, "kwin_wayland", Some(&shown));
        desktop.desktop = true;
        collector.take(raw(0.0, 0.0, vec![desktop.clone()]), 0.0);
        let more: Vec<u64> = (0..20).map(|n| n * 10 * MS).collect();
        let mut desktop = raw_program(2, "kwin_wayland", Some(&more));
        desktop.desktop = true;
        let snapshot = collector.take(raw(0.0, 0.0, vec![desktop]), 0.25);
        assert!(collector.current(&snapshot).is_none());
        assert_eq!(snapshot.programs[0].frames.times_ms.len(), 10);
    }

    #[test]
    fn a_record_of_another_process_is_left_out() {
        let mut collector = Collector::new(Box::new(Nothing));
        let shown: Vec<u64> = (0..10).map(|n| n * 10 * MS).collect();
        let mut program = raw_program(10, "game", Some(&shown));
        program.feeds[0].bytes = record_bytes(11, 1, &shown);
        let snapshot = collector.take(raw(0.0, 0.0, vec![program]), 0.0);
        assert!(snapshot.programs[0].feeds.is_empty());
    }
}
