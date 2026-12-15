//! Looking at a Linux guest: this account's processes in `/proc` (their mapped libraries say how
//! they draw), the processors and the memory, and the drivers' records in
//! `$XDG_RUNTIME_DIR/kosmodrom`. Nothing is started and nothing needs root.

use super::collect::{Backend, Raw, RawFeed, RawProgram, RawSystem};
use super::feed::{self, HEAD, SIZE};
use super::gpu::{self, linux::DevicePage};
use super::model::{Api, Driver, Layer, Machine, Renderer};
use crate::guest::{self, Kosmodrom};
use std::collections::BTreeSet;
use std::fs::{self, File};
use std::os::unix::fs::{FileExt, MetadataExt};
use std::path::{Path, PathBuf};
use std::time::Instant;

/// Linux counts processor time in hundredths of a second for everyone who reads `/proc`.
const TICKS_A_SECOND: f64 = 100.0;

/// What a process's mapped files say about how it draws.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Mapped {
    pub apis: Vec<Api>,
    pub layers: Vec<Layer>,
    pub kosmodrom: bool,
    pub software: bool,
    pub wine: bool,
}

impl Mapped {
    /// Reads `/proc/PID/maps`: the sixth column of a line is the mapped file.
    pub fn of(maps: &str) -> Mapped {
        let mut apis = BTreeSet::new();
        let mut layers = Vec::new();
        let mut seen = Mapped::default();
        let mut gallium = false;
        let mut layer = |layer: Layer| {
            if !layers.contains(&layer) {
                layers.push(layer);
            }
        };
        let files: BTreeSet<&str> = maps
            .lines()
            .filter_map(|line| line.splitn(6, ' ').nth(5))
            .map(str::trim_start)
            .filter(|path| path.starts_with('/'))
            .collect();
        for path in files {
            let lower = path.to_ascii_lowercase();
            let name = lower.rsplit('/').next().unwrap_or_default();
            if name.starts_with("libvulkan_kosmickrisp") {
                seen.kosmodrom = true;
                apis.insert(Api::Vulkan);
            } else if name.starts_with("libvulkan_lvp") {
                seen.software = true;
                apis.insert(Api::Vulkan);
            } else if name.starts_with("libgallium") || name.ends_with("_dri.so") {
                gallium = true;
                apis.insert(Api::OpenGl);
            } else if name == "ntdll.so" || name == "ntdll.dll" {
                seen.wine = true;
            } else if lower.contains("vkd3d") && (name == "d3d12.dll" || name == "d3d12core.dll") {
                layer(Layer::Vkd3d);
                apis.insert(Api::Direct3D12);
            } else if lower.contains("dxvk") {
                let api = match name {
                    "d3d9.dll" | "d3d8.dll" => Api::Direct3D9,
                    "d3d11.dll" | "d3d10core.dll" => Api::Direct3D11,
                    _ => continue,
                };
                layer(Layer::Dxvk);
                apis.insert(api);
            } else if name == "wined3d.so" || name == "wined3d.dll" {
                layer(Layer::WineD3d);
            }
        }
        if gallium && seen.kosmodrom {
            // Mesa's OpenGL with Kosmodrom's Vulkan driver beside it is Zink.
            layer(Layer::Zink);
        } else if gallium && !seen.kosmodrom {
            seen.software = true;
        }
        seen.apis = apis.into_iter().collect();
        seen.layers = layers;
        seen
    }

    fn draws(&self) -> bool {
        !self.apis.is_empty()
    }

    fn renderer(&self) -> Renderer {
        if self.kosmodrom {
            Renderer::Kosmodrom
        } else if self.software {
            Renderer::Software
        } else {
            Renderer::Unknown
        }
    }
}

fn base(path: &str) -> &str {
    path.rsplit(['/', '\\']).next().unwrap_or(path)
}

/// The program's file name and what runs it, from its `exe` link's target and its arguments: an
/// x86-64 program under FEX and a Windows program under Wine are named by themselves, not by what
/// runs them. Only the file name is kept, never the folder or the arguments.
pub fn named(exe: &str, args: &[&str], wine: bool) -> (String, Option<&'static str>) {
    let exe_name = base(exe.trim_end_matches(" (deleted)"));
    let fex = exe_name.starts_with("FEX");
    let windows = args.iter().map(|arg| base(arg)).find(|arg| arg.to_ascii_lowercase().ends_with(".exe"));
    let under = match (wine || exe_name.starts_with("wine"), fex) {
        (true, true) => Some("Wine on FEX"),
        (true, false) => Some("Wine"),
        (false, true) => Some("FEX"),
        (false, false) => None,
    };
    let name = match (under, windows) {
        (Some("Wine" | "Wine on FEX"), Some(program)) => program,
        // FEX's first argument that is no switch is the program.
        (Some("FEX"), _) => {
            args.iter().skip(1).find(|arg| !arg.starts_with('-')).map_or(exe_name, |arg| base(arg))
        }
        _ => exe_name,
    };
    (name.to_owned(), under)
}

/// The desktop's own programs, which draw all the time and are nobody's game.
pub fn is_desktop(name: &str) -> bool {
    const EXACT: [&str; 12] = [
        "plasmashell",
        "Xwayland",
        "gnome-shell",
        "mutter",
        "ksmserver",
        "krunner",
        "ksplashqml",
        "kscreenlocker_greet",
        "sway",
        "weston",
        "labwc",
        "cosmic-comp",
    ];
    EXACT.contains(&name)
        || ["kwin_", "xdg-desktop-portal", "sddm-greeter", "guesthouse-", "gnome-session", "kded"]
            .iter()
            .any(|start| name.starts_with(start))
}

/// Processor time used, in seconds, from `/proc/PID/stat`, and the time the process started at (in
/// ticks since boot), which tells a process from a later one with its number.
pub fn stat_times(stat: &str) -> Option<(f64, u64)> {
    // The name, in brackets, may hold spaces and brackets: the fields are counted after its last one.
    let rest = &stat[stat.rfind(')')? + 1..];
    let fields: Vec<&str> = rest.split_ascii_whitespace().collect();
    // After the name: state is field 3, utime 14, stime 15, starttime 22.
    let number = |field: usize| fields.get(field - 3)?.parse::<u64>().ok();
    Some(((number(14)? + number(15)?) as f64 / TICKS_A_SECOND, number(22)?))
}

/// A line "Name:   123 kB" of `/proc/meminfo` or `/proc/PID/status`, in bytes.
pub fn kilobytes(text: &str, name: &str) -> Option<u64> {
    let rest = text.lines().find_map(|line| line.strip_prefix(name)?.strip_prefix(':'))?;
    Some(rest.split_ascii_whitespace().next()?.parse::<u64>().ok()? * 1024)
}

/// The processors' time from `/proc/stat`: (working, all, processors).
pub fn stat_cpu(stat: &str) -> Option<(f64, f64, u32)> {
    let all = stat.lines().find_map(|line| line.strip_prefix("cpu "))?;
    let times: Vec<f64> = all.split_ascii_whitespace().filter_map(|t| t.parse().ok()).collect();
    let total: f64 = times.iter().take(8).sum();
    // The fourth and fifth are idle and waiting for a disk.
    let idle = times.get(3)? + times.get(4).copied().unwrap_or(0.0);
    let processors = stat
        .lines()
        .filter(|line| {
            line.strip_prefix("cpu").is_some_and(|rest| rest.starts_with(|c: char| c.is_ascii_digit()))
        })
        .count();
    Some((total - idle, total, processors as u32))
}

struct Known {
    pid: u32,
    started: u64,
    name: String,
    runs_under: Option<&'static str>,
    mapped: Mapped,
    machine: Machine,
    desktop: bool,
}

pub struct Linux {
    proc: PathBuf,
    feeds: Option<PathBuf>,
    uid: u32,
    known: Vec<Known>,
    /// The Kosmodrom device page, once it was looked for: `Some(None)` when there is none to map.
    device: Option<Option<DevicePage>>,
    gpu: gpu::Follower,
}

impl Linux {
    pub fn new() -> Self {
        let feeds = std::env::var_os("XDG_RUNTIME_DIR")
            .map(PathBuf::from)
            .filter(|dir| dir.is_absolute())
            .map(|dir| dir.join("kosmodrom"));
        Self::at(PathBuf::from("/proc"), feeds)
    }

    /// With another `/proc` and records folder: the tests'.
    pub fn at(proc: PathBuf, feeds: Option<PathBuf>) -> Self {
        let uid =
            fs::metadata(proc.join("self")).or_else(|_| fs::metadata(&proc)).map_or(u32::MAX, |m| m.uid());
        Self { proc, feeds, uid, known: Vec::new(), device: None, gpu: gpu::Follower::default() }
    }

    fn read(&self, pid: u32, file: &str) -> Option<String> {
        Some(
            String::from_utf8_lossy(&fs::read(self.proc.join(pid.to_string()).join(file)).ok()?).into_owned(),
        )
    }

    /// The record files there are: (pid, API number, path).
    fn feed_files(&self) -> Vec<(u32, u32, PathBuf)> {
        let Some(dir) = &self.feeds else { return Vec::new() };
        let mut found: Vec<(u32, u32, PathBuf)> = fs::read_dir(dir)
            .into_iter()
            .flatten()
            .filter_map(|entry| {
                let path = entry.ok()?.path();
                let (pid, api) = path.file_name()?.to_str()?.strip_prefix("feed-")?.split_once('-')?;
                let api: u32 = api.parse().ok()?;
                (1..=feed::API_LAST).contains(&api).then_some(())?;
                Some((pid.parse().ok()?, api, path))
            })
            .collect();
        found.sort();
        found
    }

    /// Looks for this account's drawing programs anew.
    fn find(&mut self, feed_files: &[(u32, u32, PathBuf)]) {
        let own = std::process::id();
        let mut pids: Vec<u32> = fs::read_dir(&self.proc)
            .into_iter()
            .flatten()
            .filter_map(|entry| {
                let entry = entry.ok()?;
                let pid: u32 = entry.file_name().to_str()?.parse().ok()?;
                (pid != own && entry.metadata().ok()?.uid() == self.uid).then_some(pid)
            })
            .collect();
        pids.sort_unstable();
        let own_exe = fs::read_link("/proc/self/exe")
            .map(|path| path.to_string_lossy().into_owned())
            .unwrap_or_default();
        let mut known = Vec::new();
        for pid in pids {
            let Some((_, started)) = self.read(pid, "stat").as_deref().and_then(stat_times) else { continue };
            // A process looked at before, and still the same one, keeps what was found.
            if let Some(at) = self.known.iter().position(|k| k.pid == pid && k.started == started) {
                known.push(self.known.swap_remove(at));
                continue;
            }
            let mapped = self.read(pid, "maps").map(|maps| Mapped::of(&maps)).unwrap_or_default();
            if !mapped.draws() && !feed_files.iter().any(|(feed_pid, ..)| *feed_pid == pid) {
                continue;
            }
            let exe = fs::read_link(self.proc.join(pid.to_string()).join("exe"))
                .map(|path| path.to_string_lossy().into_owned())
                .unwrap_or_default();
            // Exclude both the Kosmodrom window and the in-game overlay publisher.
            if !exe.is_empty() && exe == own_exe {
                continue;
            }
            let cmdline = self.read(pid, "cmdline").unwrap_or_default();
            let args: Vec<&str> = cmdline.split('\0').filter(|arg| !arg.is_empty()).collect();
            let (mut name, runs_under) = named(&exe, &args, mapped.wine);
            if name.is_empty() {
                name = self.read(pid, "comm").unwrap_or_default().trim().to_owned();
            }
            let machine = match runs_under {
                Some("FEX" | "Wine on FEX") => Machine::X86_64,
                _ => Machine::Native,
            };
            let desktop = is_desktop(&name);
            known.push(Known { pid, started, name, runs_under, mapped, machine, desktop });
        }
        self.known = known;
        // A record whose process is gone is nobody's: this account's own file, in its own folder.
        for (pid, _, path) in feed_files {
            if !self.proc.join(pid.to_string()).exists() {
                let _ = fs::remove_file(path);
            }
        }
    }

    fn system(&self) -> RawSystem {
        let stat = fs::read_to_string(self.proc.join("stat")).unwrap_or_default();
        let (cpu_busy, cpu_total, processors) = stat_cpu(&stat).unwrap_or_default();
        let meminfo = fs::read_to_string(self.proc.join("meminfo")).unwrap_or_default();
        let memory_total = kilobytes(&meminfo, "MemTotal").unwrap_or(0);
        let available = kilobytes(&meminfo, "MemAvailable").unwrap_or(0);
        RawSystem {
            cpu_busy,
            cpu_total,
            processors,
            memory_total,
            memory_used: memory_total.saturating_sub(available),
        }
    }
}

/// A record's bytes, with its count of pictures just before and just after they were read.
fn read_feed(path: &Path) -> Option<RawFeed> {
    let file = File::open(path).ok()?;
    let mut head = [0u8; HEAD];
    file.read_exact_at(&mut head, 0).ok()?;
    let before = feed::frames_of(&head)?;
    let mut bytes = vec![0u8; SIZE];
    file.read_exact_at(&mut bytes, 0).ok()?;
    file.read_exact_at(&mut head, 0).ok()?;
    Some(RawFeed { before, bytes, after: feed::frames_of(&head)? })
}

impl Backend for Linux {
    fn look(&mut self, find: bool) -> Raw {
        let feed_files = self.feed_files();
        // A record of a program not known yet is a reason to look at once.
        let unknown = feed_files.iter().any(|(pid, ..)| !self.known.iter().any(|k| k.pid == *pid));
        if find || unknown {
            self.find(&feed_files);
        }
        let mut programs = Vec::new();
        for known in &self.known {
            // Gone, or another process with its number: out until the next search.
            let Some((cpu_seconds, started)) = self.read(known.pid, "stat").as_deref().and_then(stat_times)
            else {
                continue;
            };
            if started != known.started {
                continue;
            }
            let status = self.read(known.pid, "status").unwrap_or_default();
            programs.push(RawProgram {
                pid: known.pid,
                name: known.name.clone(),
                apis: known.mapped.apis.clone(),
                layers: known.mapped.layers.clone(),
                renderer: known.mapped.renderer(),
                machine: known.machine,
                runs_under: known.runs_under,
                desktop: known.desktop,
                // A Wayland desktop does not say whose window has the keys.
                foreground: false,
                cpu_seconds: Some(cpu_seconds),
                memory_bytes: kilobytes(&status, "VmRSS"),
                feeds: feed_files
                    .iter()
                    .filter(|(pid, ..)| *pid == known.pid)
                    .filter_map(|(.., path)| read_feed(path))
                    .collect(),
            });
        }
        // With no Kosmodrom device to map there is nothing to say about the Mac's GPU.
        let page = self.device.get_or_insert_with(DevicePage::open).as_ref().map(DevicePage::read);
        let gpu = page.map(|page| self.gpu.take(&page, Instant::now()));
        Raw { system: self.system(), programs, gpu }
    }

    fn driver(&mut self) -> Driver {
        let seen = guest::look();
        Driver {
            version: seen.version.map(|version| format!("kosm-mesa {version}")),
            state: seen.kosmodrom.words().0.to_owned(),
            ready: seen.kosmodrom == Kosmodrom::Up,
        }
    }

    fn guest_facts(&mut self) -> Vec<(&'static str, String)> {
        let os_release = fs::read_to_string("/etc/os-release").unwrap_or_default();
        let system = os_release
            .lines()
            .find_map(|line| line.strip_prefix("PRETTY_NAME="))
            .map_or("Linux".to_owned(), |name| name.trim_matches('"').to_owned());
        let kernel = fs::read_to_string(self.proc.join("sys/kernel/osrelease")).unwrap_or_default();
        let var = |name: &str| std::env::var(name).unwrap_or_default();
        vec![
            ("system", system),
            ("kernel", kernel.trim().to_owned()),
            ("machine", std::env::consts::ARCH.to_owned()),
            ("desktop", var("XDG_CURRENT_DESKTOP")),
            ("session", var("XDG_SESSION_TYPE")),
        ]
    }
}

#[cfg(test)]
mod tests {
    use super::super::feed::record_bytes;
    use super::*;

    const KOSM: &str = "\
aaaac0000000-aaaac0010000 r-xp 00000000 fd:00 123    /usr/bin/vkcube
ffff80000000-ffff80200000 r-xp 00000000 fd:00 456    /opt/kosm-mesa/lib/libvulkan_kosmickrisp.so
ffff81000000-ffff81001000 rw-p 00000000 00:00 0      [heap]
ffff82000000-ffff82001000 r--p 00000000 fd:00 789    /usr/lib64/libvulkan.so.1.4.341
";

    #[test]
    fn mapped_files_say_how_a_program_draws() {
        let kosm = Mapped::of(KOSM);
        assert_eq!((kosm.apis.as_slice(), kosm.renderer()), (&[Api::Vulkan][..], Renderer::Kosmodrom));
        let zink = Mapped::of(&format!("{KOSM}1-2 r-xp 0 fd:00 1 /usr/lib64/libgallium-26.0.0.so\n"));
        assert_eq!(zink.apis, vec![Api::Vulkan, Api::OpenGl]);
        assert_eq!(zink.layers, vec![Layer::Zink]);
        let soft = Mapped::of("1-2 r-xp 0 fd:00 1 /usr/lib64/dri/swrast_dri.so\n");
        assert_eq!((soft.apis.as_slice(), soft.renderer()), (&[Api::OpenGl][..], Renderer::Software));
        let proton = Mapped::of(&format!(
            "{KOSM}1-2 r--p 0 fd:00 1 /home/a/Proton/files/lib/wine/dxvk/x86_64-windows/d3d11.dll\n\
             1-2 r--p 0 fd:00 2 /home/a/Proton/files/lib/wine/x86_64-unix/ntdll.so\n"
        ));
        assert_eq!(proton.apis, vec![Api::Direct3D11, Api::Vulkan]);
        assert_eq!(proton.layers, vec![Layer::Dxvk]);
        assert!(proton.wine);
        let plain = Mapped::of("1-2 r-xp 0 fd:00 1 /usr/lib64/libc.so.6\n1-2 rw-p 0 00:00 0\n");
        assert!(!plain.draws());
        assert_eq!(plain.renderer(), Renderer::Unknown);
    }

    #[test]
    fn a_program_is_named_by_itself() {
        assert_eq!(named("/usr/bin/vkcube", &["vkcube", "--wsi", "wayland"], false), ("vkcube".into(), None));
        assert_eq!(
            named(
                "/usr/bin/FEXInterpreter",
                &["/usr/bin/FEXInterpreter", "/home/a/games/cs2", "-vulkan"],
                false
            ),
            ("cs2".into(), Some("FEX"))
        );
        assert_eq!(
            named("/usr/bin/wine64-preloader", &["C:\\Games\\Demo\\Demo.exe", "-windowed"], true),
            ("Demo.exe".into(), Some("Wine"))
        );
        assert_eq!(
            named("/usr/bin/FEXInterpreter", &["Z:\\steam\\game.EXE"], true),
            ("game.EXE".into(), Some("Wine on FEX"))
        );
        assert_eq!(named("/usr/bin/tool (deleted)", &[], false), ("tool".into(), None));
        assert!(is_desktop("kwin_wayland") && is_desktop("plasmashell") && !is_desktop("vkcube"));
    }

    #[test]
    fn counters_parse() {
        let stat = "42 (a b) c) S 1 42 42 0 -1 4194560 1 0 0 0 150 50 0 0 20 0 3 0 9000 1 2 3";
        assert_eq!(stat_times(stat), Some((2.0, 9000)));
        assert_eq!(kilobytes("MemTotal:  2048 kB\nMemAvailable: 1024 kB\n", "MemAvailable"), Some(1 << 20));
        assert_eq!(kilobytes("VmRSSx: 1 kB\n", "VmRSS"), None);
        let cpu = "cpu  100 0 50 800 50 0 0 0 0 0\ncpu0 1 2 3\ncpu1 1 2 3\nintr 5\n";
        assert_eq!(stat_cpu(cpu), Some((150.0, 1000.0, 2)));
    }

    /// A `/proc` of two processes and a records folder, in a folder of the test's own.
    #[test]
    fn a_look_finds_the_drawing_program_and_its_record() {
        let root = std::env::temp_dir().join(format!("kosm-monitor-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let (proc, feeds) = (root.join("proc"), root.join("run/kosmodrom"));
        fs::create_dir_all(&feeds).unwrap();
        let process = |pid: u32, maps: &str, cmdline: &str| {
            let dir = proc.join(pid.to_string());
            fs::create_dir_all(&dir).unwrap();
            fs::write(dir.join("maps"), maps).unwrap();
            fs::write(dir.join("cmdline"), cmdline).unwrap();
            fs::write(dir.join("comm"), "comm\n").unwrap();
            fs::write(dir.join("status"), "Name:\tx\nVmRSS:\t  2048 kB\n").unwrap();
            fs::write(
                dir.join("stat"),
                format!("{pid} (x) S 1 1 1 0 -1 0 0 0 0 0 30 20 0 0 20 0 1 0 77 0 0"),
            )
            .unwrap();
        };
        process(900_001, KOSM, "vkcube\0--wsi\0wayland\0");
        process(900_002, "1-2 r-xp 0 fd:00 1 /usr/lib64/libc.so.6\n", "bash\0");
        fs::write(proc.join("stat"), "cpu  10 0 10 80 0 0 0 0\ncpu0 1\n").unwrap();
        fs::write(proc.join("meminfo"), "MemTotal: 4096 kB\nMemAvailable: 1024 kB\n").unwrap();
        fs::write(feeds.join("feed-900001-1"), record_bytes(900_001, 1, &[1, 2, 3])).unwrap();
        // A record a process left behind goes at the next search.
        fs::write(feeds.join("feed-900009-1"), record_bytes(900_009, 1, &[1])).unwrap();
        fs::write(feeds.join("notes.txt"), "not a record").unwrap();

        let mut linux = Linux::at(proc.clone(), Some(feeds.clone()));
        let raw = linux.look(true);
        assert_eq!(raw.system.memory_used, 3072 * 1024);
        assert_eq!((raw.system.cpu_busy, raw.system.cpu_total, raw.system.processors), (20.0, 100.0, 1));
        assert_eq!(raw.programs.len(), 1);
        let program = &raw.programs[0];
        // With no `exe` link here the name is the process's own short one.
        assert_eq!((program.pid, program.name.as_str()), (900_001, "comm"));
        assert_eq!(program.renderer, Renderer::Kosmodrom);
        assert_eq!(program.cpu_seconds, Some(0.5));
        assert_eq!(program.memory_bytes, Some(2048 * 1024));
        assert_eq!(program.feeds.len(), 1);
        assert_eq!((program.feeds[0].before, program.feeds[0].after), (3, 3));
        assert!(!feeds.join("feed-900009-1").exists());
        assert!(feeds.join("notes.txt").exists());
        // The process ends: the next quick look has it no more.
        fs::remove_dir_all(proc.join("900001")).unwrap();
        assert!(linux.look(false).programs.is_empty());
        fs::remove_dir_all(&root).unwrap();
    }
}
