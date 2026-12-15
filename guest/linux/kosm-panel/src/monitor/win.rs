//! Looking at a Windows guest: the programs with a window and their loaded graphics modules, the
//! processors and the memory, and the drivers' records in the session's sections
//! `Local\KosmodromFeed-PID-API`. Nothing is started and nothing needs an administrator.

use super::collect::{Backend, Raw, RawFeed, RawProgram, RawSystem};
use super::feed::{self, HEAD, SIZE};
use super::gpu;
use super::model::{Driver, Gpu, Machine};
use super::win_gpu::DevicePage;
use super::win_names::{Loaded, base, feed_section, is_desktop, machine_of, windows_name};
use std::ptr::null_mut;
use std::sync::atomic::{Ordering, fence};
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_BAD_LENGTH, ERROR_SUCCESS, FILETIME, GetLastError, HANDLE, HWND, INVALID_HANDLE_VALUE,
    LPARAM, WAIT_OBJECT_0,
};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, MODULEENTRY32W, Module32FirstW, Module32NextW, TH32CS_SNAPMODULE,
    TH32CS_SNAPMODULE32,
};
use windows_sys::Win32::System::Memory::{
    FILE_MAP_READ, MEMORY_MAPPED_VIEW_ADDRESS, MapViewOfFile, OpenFileMappingW, UnmapViewOfFile,
};
use windows_sys::Win32::System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
use windows_sys::Win32::System::Registry::{
    HKEY_LOCAL_MACHINE, RRF_RT_REG_DWORD, RRF_RT_REG_SZ, RegGetValueW,
};
use windows_sys::Win32::System::RemoteDesktop::ProcessIdToSessionId;
use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
use windows_sys::Win32::System::Threading::{
    ALL_PROCESSOR_GROUPS, GetActiveProcessorCount, GetCurrentProcess, GetProcessInformation, GetProcessTimes,
    GetSystemTimes, IsWow64Process2, OpenProcess, PROCESS_MACHINE_INFORMATION, PROCESS_NAME_WIN32,
    PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE, ProcessMachineTypeInfo,
    QueryFullProcessImageNameW, WaitForSingleObject,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetForegroundWindow, GetWindowThreadProcessId, IsWindowVisible,
};

/// Windows counts times in hundreds of nanoseconds.
const TICKS_A_SECOND: f64 = 10_000_000.0;
/// Times to ask again for a module list that changed while Windows made it.
const SNAPSHOT_TRIES: usize = 4;
/// How long to wait before opening the Kosmodrom device page again: opening makes a context on
/// the Mac, which a look four times a second should not do each time.
const DEVICE_RETRY: Duration = Duration::from_secs(5);

fn ticks(time: FILETIME) -> u64 {
    u64::from(time.dwHighDateTime) << 32 | u64::from(time.dwLowDateTime)
}

/// A kernel handle of this process's, closed when dropped.
struct Handle(HANDLE);

// SAFETY: a kernel handle belongs to the process, not to the thread that opened it.
unsafe impl Send for Handle {}

impl Handle {
    fn of(raw: HANDLE) -> Option<Handle> {
        (!raw.is_null() && raw != INVALID_HANDLE_VALUE).then_some(Handle(raw))
    }
}

impl Drop for Handle {
    fn drop(&mut self) {
        // SAFETY: the handle is this value's own and closed once.
        unsafe { CloseHandle(self.0) };
    }
}

/// A process held open to read its times and memory. While the handle is held the process's number
/// is not given to another process, so a number found again is the same process until this one ended.
struct Process(Handle);

impl Process {
    fn open(pid: u32) -> Option<Process> {
        // SAFETY: plain call; a failure is a null handle.
        let raw = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE, 0, pid) };
        Handle::of(raw).map(Process)
    }

    fn ended(&self) -> bool {
        // SAFETY: the handle is open with SYNCHRONIZE; a wait of 0 ms only asks.
        unsafe { WaitForSingleObject(self.0.0, 0) == WAIT_OBJECT_0 }
    }

    /// Processor time used so far, in seconds.
    fn cpu_seconds(&self) -> Option<f64> {
        let (mut created, mut exited, mut kernel, mut user) = Default::default();
        // SAFETY: the handle is open with PROCESS_QUERY_LIMITED_INFORMATION; four FILETIMEs to fill.
        let ok = unsafe { GetProcessTimes(self.0.0, &mut created, &mut exited, &mut kernel, &mut user) };
        (ok != 0).then(|| (ticks(kernel) + ticks(user)) as f64 / TICKS_A_SECOND)
    }

    fn working_set(&self) -> Option<u64> {
        let mut counters =
            PROCESS_MEMORY_COUNTERS { cb: size_of::<PROCESS_MEMORY_COUNTERS>() as u32, ..Default::default() };
        // SAFETY: the structure's size is passed in `cb` and as the length.
        let ok = unsafe { K32GetProcessMemoryInfo(self.0.0, &mut counters, counters.cb) };
        (ok != 0).then_some(counters.WorkingSetSize as u64)
    }

    /// The program's file name, never its folder.
    fn name(&self) -> Option<String> {
        let mut path = [0u16; 1024];
        let mut len = path.len() as u32;
        // SAFETY: `len` is the buffer's length in characters and comes back as the length written.
        let ok =
            unsafe { QueryFullProcessImageNameW(self.0.0, PROCESS_NAME_WIN32, path.as_mut_ptr(), &mut len) };
        (ok != 0).then(|| base(&String::from_utf16_lossy(&path[..len as usize])).to_owned())
    }

    /// The machine the program's image was built for (`IMAGE_FILE_MACHINE_*`).
    fn machine(&self) -> u16 {
        let mut info = PROCESS_MACHINE_INFORMATION::default();
        // SAFETY: the class's structure and its size, for a handle with limited query rights.
        let ok = unsafe {
            GetProcessInformation(
                self.0.0,
                ProcessMachineTypeInfo,
                (&raw mut info).cast(),
                size_of::<PROCESS_MACHINE_INFORMATION>() as u32,
            )
        };
        if ok != 0 {
            return info.ProcessMachine;
        }
        // Before Windows 11 only a WOW64 program says what it is; any other is native.
        let (mut process, mut native) = (0, 0);
        // SAFETY: two words to fill, for a handle with limited query rights.
        unsafe { IsWow64Process2(self.0.0, &mut process, &mut native) };
        process
    }
}

/// The system's own machine (`IMAGE_FILE_MACHINE_*`), 0 if Windows does not say.
fn native_machine() -> u16 {
    let (mut process, mut native) = (0, 0);
    // SAFETY: the pseudo handle of this process needs no closing; two words to fill.
    let ok = unsafe { IsWow64Process2(GetCurrentProcess(), &mut process, &mut native) };
    if ok != 0 { native } else { 0 }
}

/// A driver's record, mapped for reading as long as the program is known.
struct View(MEMORY_MAPPED_VIEW_ADDRESS);

// SAFETY: the view is mapped into the process, not the thread, and only read.
unsafe impl Send for View {}

impl View {
    /// The record of `pid`'s `api`, if its driver made one. The section is the driver's; the view
    /// keeps it while it is mapped, so the section's handle is closed at once.
    fn open(pid: u32, api: u32) -> Option<View> {
        let name: Vec<u16> = feed_section(pid, api).encode_utf16().chain([0]).collect();
        // SAFETY: a name ending with a 0; read rights only; a failure is a null handle.
        let section = Handle::of(unsafe { OpenFileMappingW(FILE_MAP_READ, 0, name.as_ptr()) })?;
        // SAFETY: the section is open with read rights; a section smaller than a record fails here.
        let address = unsafe { MapViewOfFile(section.0, FILE_MAP_READ, 0, 0, SIZE) };
        (!address.Value.is_null()).then_some(View(address))
    }

    /// Copies the record's first `into.len()` bytes, eight at a time: the driver writes it meanwhile,
    /// so every read is one the compiler keeps and keeps in order.
    fn copy(&self, into: &mut [u8]) {
        let from = self.0.Value.cast::<u64>();
        for (n, word) in into.as_chunks_mut::<8>().0.iter_mut().enumerate() {
            // SAFETY: the view is SIZE bytes and page aligned, and `into` is at most SIZE bytes.
            *word = unsafe { from.add(n).read_volatile() }.to_ne_bytes();
        }
    }

    /// The record's bytes, with its count of pictures just before and just after they were read.
    fn read(&self) -> Option<RawFeed> {
        let mut head = [0u8; HEAD];
        self.copy(&mut head);
        let before = feed::frames_of(&head)?;
        fence(Ordering::Acquire);
        let mut bytes = vec![0u8; SIZE];
        self.copy(&mut bytes);
        fence(Ordering::Acquire);
        self.copy(&mut head);
        Some(RawFeed { before, bytes, after: feed::frames_of(&head)? })
    }
}

impl Drop for View {
    fn drop(&mut self) {
        // SAFETY: the view is this value's own and unmapped once.
        unsafe { UnmapViewOfFile(self.0) };
    }
}

/// The records a process's drivers made: one an API that draws.
fn open_feeds(pid: u32, views: &mut Vec<(u32, View)>) {
    for api in 1..=feed::API_LAST {
        if !views.iter().any(|(open, _)| *open == api)
            && let Some(view) = View::open(pid, api)
        {
            views.push((api, view));
        }
    }
}

/// The file names of a process's loaded modules, 64-bit and 32-bit; `None` if Windows does not let
/// this account read them.
fn modules(pid: u32) -> Option<Vec<String>> {
    let mut snapshot = None;
    for _ in 0..SNAPSHOT_TRIES {
        // SAFETY: plain call; a failure is INVALID_HANDLE_VALUE and its reason in GetLastError.
        let raw = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPMODULE | TH32CS_SNAPMODULE32, pid) };
        snapshot = Handle::of(raw);
        // SAFETY: plain call, right after the one that failed.
        if snapshot.is_some() || unsafe { GetLastError() } != ERROR_BAD_LENGTH {
            break;
        }
    }
    let snapshot = snapshot?;
    let mut entry = MODULEENTRY32W { dwSize: size_of::<MODULEENTRY32W>() as u32, ..Default::default() };
    let mut names = Vec::new();
    // SAFETY: an open snapshot and an entry whose `dwSize` is its size.
    let mut more = unsafe { Module32FirstW(snapshot.0, &mut entry) } != 0;
    while more {
        let len = entry.szModule.iter().position(|c| *c == 0).unwrap_or(entry.szModule.len());
        names.push(String::from_utf16_lossy(&entry.szModule[..len]));
        // SAFETY: as above.
        more = unsafe { Module32NextW(snapshot.0, &mut entry) } != 0;
    }
    Some(names)
}

/// The processes with a visible window of the top level, in this desktop.
fn window_pids() -> Vec<u32> {
    unsafe extern "system" fn each(window: HWND, pids: LPARAM) -> i32 {
        // SAFETY: `pids` is the vector passed to EnumWindows below, alive for the whole call.
        let pids = unsafe { &mut *(pids as *mut Vec<u32>) };
        let mut pid = 0;
        // SAFETY: a window Windows handed over, and a word to fill.
        if unsafe { IsWindowVisible(window) } != 0
            && unsafe { GetWindowThreadProcessId(window, &mut pid) } != 0
        {
            pids.push(pid);
        }
        1
    }
    let mut pids: Vec<u32> = Vec::new();
    // SAFETY: the callback only touches the vector, which outlives the call.
    unsafe { EnumWindows(Some(each), (&raw mut pids) as LPARAM) };
    pids.sort_unstable();
    pids.dedup();
    pids
}

fn session_of(pid: u32) -> Option<u32> {
    let mut session = 0;
    // SAFETY: a word to fill.
    (unsafe { ProcessIdToSessionId(pid, &mut session) } != 0).then_some(session)
}

fn foreground_pid() -> Option<u32> {
    // SAFETY: plain call; no window in front is a null one.
    let window = unsafe { GetForegroundWindow() };
    let mut pid = 0;
    // SAFETY: a window or null, and a word to fill.
    (!window.is_null() && unsafe { GetWindowThreadProcessId(window, &mut pid) } != 0).then_some(pid)
}

fn system() -> RawSystem {
    let (mut idle, mut kernel, mut user) = Default::default();
    // SAFETY: three FILETIMEs to fill.
    let ok = unsafe { GetSystemTimes(&mut idle, &mut kernel, &mut user) } != 0;
    // The kernel's time holds the idle time.
    let (cpu_busy, cpu_total) = if ok {
        let all = ticks(kernel) + ticks(user);
        (all.saturating_sub(ticks(idle)) as f64, all as f64)
    } else {
        (0.0, 0.0)
    };
    let mut memory = MEMORYSTATUSEX { dwLength: size_of::<MEMORYSTATUSEX>() as u32, ..Default::default() };
    // SAFETY: a structure whose `dwLength` is its size.
    let (memory_total, available) = if unsafe { GlobalMemoryStatusEx(&mut memory) } != 0 {
        (memory.ullTotalPhys, memory.ullAvailPhys)
    } else {
        (0, 0)
    };
    RawSystem {
        cpu_busy,
        cpu_total,
        // SAFETY: plain call.
        processors: unsafe { GetActiveProcessorCount(ALL_PROCESSOR_GROUPS) },
        memory_total,
        memory_used: memory_total.saturating_sub(available),
    }
}

const CURRENT_VERSION: &str = r"SOFTWARE\Microsoft\Windows NT\CurrentVersion";

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

/// A text value of `CurrentVersion`.
fn registry_text(value: &str) -> Option<String> {
    let mut data = [0u16; 256];
    let mut bytes = (data.len() * 2) as u32;
    // SAFETY: names ending with a 0; `bytes` is the buffer's size in bytes and comes back as written.
    let status = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            wide(CURRENT_VERSION).as_ptr(),
            wide(value).as_ptr(),
            RRF_RT_REG_SZ,
            null_mut(),
            data.as_mut_ptr().cast(),
            &mut bytes,
        )
    };
    let len = (bytes as usize / 2).min(data.len());
    let text = &data[..len];
    let end = text.iter().position(|c| *c == 0).unwrap_or(len);
    (status == ERROR_SUCCESS).then(|| String::from_utf16_lossy(&text[..end]))
}

fn registry_number(value: &str) -> Option<u32> {
    let mut number = 0u32;
    let mut bytes = size_of::<u32>() as u32;
    // SAFETY: names ending with a 0; a word to fill, its size in `bytes`.
    let status = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            wide(CURRENT_VERSION).as_ptr(),
            wide(value).as_ptr(),
            RRF_RT_REG_DWORD,
            null_mut(),
            (&raw mut number).cast(),
            &mut bytes,
        )
    };
    (status == ERROR_SUCCESS).then_some(number)
}

struct Known {
    pid: u32,
    process: Process,
    name: String,
    loaded: Loaded,
    machine: Machine,
    desktop: bool,
    /// The records open, by API number.
    views: Vec<(u32, View)>,
}

pub struct Windows {
    own: u32,
    session: Option<u32>,
    native: u16,
    known: Vec<Known>,
    /// The Kosmodrom device page while it is open.
    device: Option<DevicePage>,
    /// While it is not: why (`None` when no adapter is Kosmodrom's), and when to try again.
    device_closed: (Option<&'static str>, Instant),
    gpu: gpu::Follower,
}

impl Windows {
    pub fn new() -> Self {
        let own = std::process::id();
        Self {
            own,
            session: session_of(own),
            native: native_machine(),
            known: Vec::new(),
            device: None,
            device_closed: (None, Instant::now()),
            gpu: gpu::Follower::default(),
        }
    }

    /// The Mac's GPU for this machine, from the device page; `None` with no Kosmodrom adapter.
    fn gpu(&mut self, now: Instant) -> Option<Gpu> {
        if self.device.is_none() && now >= self.device_closed.1 {
            match DevicePage::open() {
                Some(Ok(page)) => {
                    self.device = Some(page);
                    self.gpu = gpu::Follower::default();
                }
                Some(Err(why)) => self.device_closed = (Some(why), now + DEVICE_RETRY),
                None => self.device_closed = (None, now + DEVICE_RETRY),
            }
        }
        if let Some(page) = &self.device {
            if let Some(copy) = page.read() {
                return Some(self.gpu.take(&copy, now));
            }
            // The adapter stopped or the driver took the page back: close, and open anew later.
            self.device = None;
            self.device_closed = (Some("the Kosmodrom device is not up"), now + DEVICE_RETRY);
        }
        self.device_closed.0.map(|why| Gpu::Unreported(why.to_owned()))
    }

    /// Looks for the session's drawing programs anew. A program's modules are read again each time:
    /// almost every program with a window has Direct3D 11 loaded for its window alone, and a game's
    /// own API often comes after its first window.
    fn find(&mut self) {
        let own_name = std::env::current_exe()
            .ok()
            .and_then(|path| Some(path.file_name()?.to_string_lossy().into_owned()));
        let mut known = Vec::new();
        for pid in window_pids() {
            if pid == self.own || session_of(pid) != self.session {
                continue;
            }
            let found = match self.known.iter().position(|k| k.pid == pid) {
                // Still the same process: the handle held keeps its number from any other.
                Some(at) if !self.known[at].process.ended() => Some(self.known.swap_remove(at)),
                _ => None,
            };
            let mut program = match found {
                Some(program) => program,
                None => {
                    let Some(process) = Process::open(pid) else { continue };
                    let Some(name) = process.name().filter(|name| !name.is_empty()) else { continue };
                    // Exclude both the Kosmodrom window and the in-game overlay publisher.
                    if own_name.as_deref().is_some_and(|own| own.eq_ignore_ascii_case(&name)) {
                        continue;
                    }
                    Known {
                        pid,
                        machine: machine_of(process.machine(), self.native),
                        desktop: is_desktop(&name),
                        name,
                        process,
                        loaded: Loaded::default(),
                        views: Vec::new(),
                    }
                }
            };
            // A program whose modules this account may not read is known by its records alone.
            program.loaded =
                modules(pid).map(|names| Loaded::of(names.iter().map(String::as_str))).unwrap_or_default();
            open_feeds(pid, &mut program.views);
            if program.loaded.draws() || !program.views.is_empty() {
                known.push(program);
            }
        }
        // What is left of `self.known` is closed here: its handles and views go.
        self.known = known;
    }
}

impl Backend for Windows {
    fn look(&mut self, find: bool) -> Raw {
        if find {
            self.find();
        }
        // An ended process goes at once, and with it its handle and records.
        self.known.retain(|known| !known.process.ended());
        let foreground = foreground_pid();
        let programs = self
            .known
            .iter()
            .map(|known| RawProgram {
                pid: known.pid,
                name: known.name.clone(),
                apis: known.loaded.apis.clone(),
                layers: Vec::new(),
                renderer: known.loaded.renderer,
                machine: known.machine,
                runs_under: None,
                desktop: known.desktop,
                foreground: foreground == Some(known.pid),
                cpu_seconds: known.process.cpu_seconds(),
                memory_bytes: known.process.working_set(),
                feeds: known.views.iter().filter_map(|(_, view)| view.read()).collect(),
            })
            .collect();
        Raw { system: system(), programs, gpu: self.gpu(Instant::now()) }
    }

    fn driver(&mut self) -> Driver {
        let (version, state, ready) = crate::windows::driver_summary();
        Driver { version, state, ready }
    }

    fn guest_facts(&mut self) -> Vec<(&'static str, String)> {
        let system = windows_name(
            registry_text("ProductName").as_deref(),
            registry_text("DisplayVersion").as_deref(),
            registry_text("CurrentBuild").as_deref(),
            registry_number("UBR"),
        );
        vec![("system", system), ("machine", std::env::consts::ARCH.to_owned())]
    }
}

// The copy goes eight bytes at a time.
const _: () = assert!(SIZE.is_multiple_of(8) && HEAD.is_multiple_of(8));
