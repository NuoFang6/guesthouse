//! What the monitor knows, the same in a Linux and a Windows guest: the programs that draw, how each
//! draws, its pictures' times, what it takes of the processors and the memory, and the driver. A
//! number that was not measured is `None`, and the page then says so; nothing here is a guess.

use std::collections::VecDeque;

/// How a program draws, as its loaded libraries or the driver's record say.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Api {
    Direct3D9,
    Direct3D11,
    Direct3D12,
    Vulkan,
    OpenGl,
}

impl Api {
    pub fn label(self) -> &'static str {
        match self {
            Api::Direct3D9 => "Direct3D 9",
            Api::Direct3D11 => "Direct3D 11",
            Api::Direct3D12 => "Direct3D 12",
            Api::Vulkan => "Vulkan",
            Api::OpenGl => "OpenGL",
        }
    }
}

/// Who does the drawing for a program.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Renderer {
    /// Kosmodrom's driver is loaded in the program.
    Kosmodrom,
    /// A driver that draws on the processors (llvmpipe, lavapipe, WARP).
    Software,
    /// A graphics library is loaded, and neither of the two above was seen.
    Unknown,
}

impl Renderer {
    pub fn label(self) -> &'static str {
        match self {
            Renderer::Kosmodrom => "Kosmodrom",
            Renderer::Software => "Software",
            Renderer::Unknown => "Unknown driver",
        }
    }
}

/// What the program was built for, where that is not this machine's own.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Machine {
    Native,
    X86_64,
    X86,
    /// Windows' ARM64EC: an x64 program's driver half.
    Arm64Ec,
}

impl Machine {
    pub fn label(self) -> Option<&'static str> {
        match self {
            Machine::Native => None,
            Machine::X86_64 => Some("x86-64"),
            Machine::X86 => Some("32-bit x86"),
            Machine::Arm64Ec => Some("x86-64 (ARM64EC driver)"),
        }
    }
}

/// A drawing layer between the program and the driver, seen among its libraries. Only a Linux
/// guest's programs have them.
#[cfg_attr(windows, allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Layer {
    Dxvk,
    Vkd3d,
    WineD3d,
    Zink,
}

impl Layer {
    pub fn label(self) -> &'static str {
        match self {
            Layer::Dxvk => "DXVK",
            Layer::Vkd3d => "vkd3d",
            Layer::WineD3d => "WineD3D",
            Layer::Zink => "Zink",
        }
    }
}

/// What a note of the driver's record is about.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NoteKind {
    Unimplemented,
    Refused,
    Fallback,
}

impl NoteKind {
    pub fn label(self) -> &'static str {
        match self {
            NoteKind::Unimplemented => "not implemented",
            NoteKind::Refused => "refused",
            NoteKind::Fallback => "done another way",
        }
    }

    pub fn word(self) -> &'static str {
        match self {
            NoteKind::Unimplemented => "unimplemented",
            NoteKind::Refused => "refused",
            NoteKind::Fallback => "fallback",
        }
    }
}

/// Something a program asked of the driver that the driver does not do.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Note {
    pub kind: NoteKind,
    pub name: String,
    pub count: u32,
}

/// What the driver's record of one API in a program said at the last look.
#[derive(Clone, Debug, PartialEq)]
pub struct FeedFacts {
    pub api: Api,
    /// The driver's name and version, as it calls itself.
    pub driver: String,
    pub detail: String,
    pub machine: Machine,
    pub width: u32,
    pub height: u32,
    /// Pictures shown since the record was made.
    pub frames: u64,
    pub notes: Vec<Note>,
}

/// The most frame times kept for a program: enough for the graph and the package.
pub const FRAMES_KEPT: usize = 2000;

/// The times between a program's pictures, the newest last, and when the last came.
#[derive(Clone, Debug, Default)]
pub struct Frames {
    /// Milliseconds between two pictures.
    pub times_ms: VecDeque<f32>,
    /// Seconds on the monitor's own clock at which each of `times_ms` ended.
    pub ends_s: VecDeque<f64>,
    /// Pictures the monitor could not time: the driver's ring went round between two looks.
    pub missed: u64,
}

impl Frames {
    pub fn push(&mut self, time_ms: f32, end_s: f64) {
        if self.times_ms.len() == FRAMES_KEPT {
            self.times_ms.pop_front();
            self.ends_s.pop_front();
        }
        self.times_ms.push_back(time_ms);
        self.ends_s.push_back(end_s);
    }

    /// The times of the pictures that ended in the last `seconds` before `now_s`.
    pub fn recent(&self, now_s: f64, seconds: f64) -> Vec<f32> {
        let from = now_s - seconds;
        let skip = self.ends_s.partition_point(|end| *end < from);
        self.times_ms.iter().skip(skip).copied().collect()
    }

    /// The last `most` times, oldest first.
    pub fn last(&self, most: usize) -> Vec<f32> {
        let skip = self.times_ms.len().saturating_sub(most);
        self.times_ms.iter().skip(skip).copied().collect()
    }
}

/// What a stretch of frame times comes to.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FrameStats {
    pub count: usize,
    /// Pictures a second: the count over the sum of the times.
    pub fps: f32,
    pub mean_ms: f32,
    pub median_ms: f32,
    pub p95_ms: f32,
    pub p99_ms: f32,
    pub max_ms: f32,
    /// The rate of the slowest hundredth of the pictures ("1 % low").
    pub low1_fps: f32,
}

impl FrameStats {
    /// `None` for no times at all.
    pub fn of(times_ms: &[f32]) -> Option<FrameStats> {
        if times_ms.is_empty() {
            return None;
        }
        let mut sorted = times_ms.to_vec();
        sorted.sort_by(f32::total_cmp);
        let sum: f64 = sorted.iter().map(|t| f64::from(*t)).sum();
        let count = sorted.len();
        // The nearest-rank percentile: the smallest time with at least that share at or under it.
        let at = |share: f64| {
            let rank = (share * count as f64).ceil() as usize;
            sorted[rank.clamp(1, count) - 1]
        };
        let mean_ms = (sum / count as f64) as f32;
        let p99_ms = at(0.99);
        let slow = &sorted[(count - count.div_ceil(100))..];
        let slow_mean = slow.iter().map(|t| f64::from(*t)).sum::<f64>() / slow.len() as f64;
        Some(FrameStats {
            count,
            fps: if sum > 0.0 { (count as f64 * 1000.0 / sum) as f32 } else { 0.0 },
            mean_ms,
            median_ms: at(0.5),
            p95_ms: at(0.95),
            p99_ms,
            max_ms: sorted[count - 1],
            low1_fps: if slow_mean > 0.0 { (1000.0 / slow_mean) as f32 } else { 0.0 },
        })
    }
}

/// A program that draws, at the last look.
#[derive(Clone, Debug)]
pub struct Program {
    pub pid: u32,
    /// The program's file name, without its folder.
    pub name: String,
    /// APIs by the program's loaded libraries.
    pub apis: Vec<Api>,
    pub layers: Vec<Layer>,
    pub renderer: Renderer,
    pub machine: Machine,
    /// How the program runs, where it is not this system's own kind: "FEX", "Wine".
    pub runs_under: Option<&'static str>,
    /// The desktop's own programs (the compositor, the shell): shown, never picked by themselves.
    pub desktop: bool,
    /// The program whose window has the keys, where the system says.
    pub foreground: bool,
    /// Share of one processor, 100 for one full core; `None` at the first look.
    pub cpu_percent: Option<f32>,
    pub memory_bytes: Option<u64>,
    /// The driver's records, one an API that draws.
    pub feeds: Vec<FeedFacts>,
    pub frames: Frames,
}

impl Program {
    /// The record with the most pictures: the API the program really draws with.
    pub fn drawing(&self) -> Option<&FeedFacts> {
        self.feeds.iter().filter(|feed| feed.frames > 0).max_by_key(|feed| feed.frames)
    }

    /// How the program draws, in a line: "Direct3D 11 through DXVK, Vulkan on Kosmodrom".
    pub fn api_line(&self) -> String {
        let drawing = self.drawing().map(|feed| feed.api);
        let through = self.layers.first().map(|layer| layer.label());
        // Through a layer the driver sees Vulkan, and the program's own API is the other one.
        let lower = drawing
            .or_else(|| (through.is_some() && self.apis.contains(&Api::Vulkan)).then_some(Api::Vulkan));
        let own = through.and_then(|layer| {
            let api = self.apis.iter().find(|api| Some(**api) != lower)?;
            Some(format!("{} through {layer}", api.label()))
        });
        let driver = match lower {
            Some(api) => Some(api.label().to_owned()),
            None if own.is_none() && !self.apis.is_empty() => {
                Some(self.apis.iter().map(|api| api.label()).collect::<Vec<_>>().join(", "))
            }
            None => None,
        };
        let on = match self.renderer {
            Renderer::Kosmodrom => " on Kosmodrom",
            Renderer::Software => " on a software driver",
            Renderer::Unknown => "",
        };
        match (own, driver) {
            (Some(own), Some(driver)) => format!("{own}, {driver}{on}"),
            (None, Some(driver)) => format!("{driver}{on}"),
            (Some(own), None) => own,
            (None, None) => "No graphics library seen".to_owned(),
        }
    }
}

/// The whole guest's processors and memory.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct System {
    /// Share of all processors, 0 to 100; `None` at the first look.
    pub cpu_percent: Option<f32>,
    pub processors: u32,
    pub memory_total: u64,
    pub memory_used: u64,
}

/// The Mac's GPU as the Kosmodrom device reports it for this machine.
#[derive(Clone, Debug, PartialEq)]
pub enum Gpu {
    /// Share of the last second in which the Mac's GPU worked for this machine, 0 to 100.
    Busy(f32),
    /// Why there is no number.
    Unreported(String),
}

/// The driver, as the guest has it installed.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Driver {
    /// "kosm-mesa 0.1.18", "ruxnwddm 0.3.242.0".
    pub version: Option<String>,
    /// Kosmodrom's state in a word: "up", "Ready".
    pub state: String,
    /// The state is the good one.
    pub ready: bool,
}

/// One look at the guest: what the page shows.
#[derive(Clone, Debug, Default)]
pub struct Snapshot {
    /// Seconds since the monitor began.
    pub at_s: f64,
    pub system: System,
    pub programs: Vec<Program>,
    pub gpu: Option<Gpu>,
}

/// A point of the usage history, for the package.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Usage {
    pub at_s: f64,
    pub system_cpu: Option<f32>,
    pub memory_used: u64,
    pub program_cpu: Option<f32>,
    pub program_memory: Option<u64>,
    pub fps: Option<f32>,
    pub gpu_busy: Option<f32>,
}

/// Bytes as a person reads them: "1.5 GB", "512 MB".
pub fn bytes_text(bytes: u64) -> String {
    const MB: f64 = 1024.0 * 1024.0;
    let mb = bytes as f64 / MB;
    if mb >= 1024.0 { format!("{:.1} GB", mb / 1024.0) } else { format!("{mb:.0} MB") }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stats_of_even_frames() {
        let stats = FrameStats::of(&[10.0; 200]).unwrap();
        assert_eq!(stats.count, 200);
        assert!((stats.fps - 100.0).abs() < 0.01);
        assert_eq!(stats.median_ms, 10.0);
        assert_eq!(stats.p99_ms, 10.0);
        assert!((stats.low1_fps - 100.0).abs() < 0.01);
        assert!(FrameStats::of(&[]).is_none());
    }

    #[test]
    fn stats_show_the_slow_frames() {
        // 99 frames of 10 ms and one of 110 ms: a second in all.
        let mut times = vec![10.0f32; 99];
        times.push(110.0);
        let stats = FrameStats::of(&times).unwrap();
        assert!((stats.fps - 100.0 * 1000.0 / 1100.0).abs() < 0.01);
        assert_eq!(stats.median_ms, 10.0);
        assert_eq!(stats.p99_ms, 10.0);
        assert_eq!(stats.max_ms, 110.0);
        assert!((stats.low1_fps - 1000.0 / 110.0).abs() < 0.01);
    }

    #[test]
    fn frames_keep_the_newest() {
        let mut frames = Frames::default();
        for n in 0..(FRAMES_KEPT + 10) {
            frames.push(n as f32, n as f64);
        }
        assert_eq!(frames.times_ms.len(), FRAMES_KEPT);
        assert_eq!(frames.last(2), vec![(FRAMES_KEPT + 8) as f32, (FRAMES_KEPT + 9) as f32]);
        let now = (FRAMES_KEPT + 9) as f64;
        assert_eq!(frames.recent(now, 1.5).len(), 2);
    }

    fn program(apis: &[Api], layers: &[Layer], renderer: Renderer, feed: Option<Api>) -> Program {
        Program {
            pid: 1,
            name: "game".into(),
            apis: apis.to_vec(),
            layers: layers.to_vec(),
            renderer,
            machine: Machine::Native,
            runs_under: None,
            desktop: false,
            foreground: false,
            cpu_percent: None,
            memory_bytes: None,
            feeds: feed
                .map(|api| FeedFacts {
                    api,
                    driver: String::new(),
                    detail: String::new(),
                    machine: Machine::Native,
                    width: 0,
                    height: 0,
                    frames: 5,
                    notes: Vec::new(),
                })
                .into_iter()
                .collect(),
            frames: Frames::default(),
        }
    }

    #[test]
    fn api_lines() {
        let line =
            |apis: &[Api], layers: &[Layer], renderer, feed| program(apis, layers, renderer, feed).api_line();
        assert_eq!(
            line(&[Api::Direct3D12], &[], Renderer::Kosmodrom, Some(Api::Direct3D12)),
            "Direct3D 12 on Kosmodrom"
        );
        assert_eq!(
            line(&[Api::Direct3D11, Api::Vulkan], &[Layer::Dxvk], Renderer::Kosmodrom, Some(Api::Vulkan)),
            "Direct3D 11 through DXVK, Vulkan on Kosmodrom"
        );
        assert_eq!(
            line(&[Api::Direct3D11, Api::Direct3D12], &[], Renderer::Kosmodrom, None),
            "Direct3D 11, Direct3D 12 on Kosmodrom"
        );
        assert_eq!(line(&[Api::Vulkan], &[], Renderer::Software, None), "Vulkan on a software driver");
        assert_eq!(line(&[], &[], Renderer::Unknown, None), "No graphics library seen");
    }

    #[test]
    fn bytes_read_well() {
        assert_eq!(bytes_text(512 * 1024 * 1024), "512 MB");
        assert_eq!(bytes_text(3 * 1024 * 1024 * 1024 / 2), "1.5 GB");
    }
}
