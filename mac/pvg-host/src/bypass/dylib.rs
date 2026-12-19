// SPDX-License-Identifier: GPL-2.0-or-later
//! Kosmodrom's real consumer: `libkosm_host.dylib`, built from Mesa's
//! `src/kosmickrisp/bridge/remote/host/` (its C interface is `kosm_host.h` there, ABI 2, with the
//! display's `show` and `kosm_host_shown`, since protocol 1.8 `display` and `kosm_host_modes`, and
//! since 1.9 `kosm_host_own_surface_texture` for surfaces the dylib keeps itself, where the dylib
//! has them). A
//! `libkosm_host.dylib` beside this program (an app's `Contents/Helpers/`) is taken, since the
//! app's agent starts this program with launchd's environment, where no variable of ours can be
//! put for one machine; its pipeline archive is then `kosm/kosm-pipelines.mtl4archive` in the app's
//! support folder. `GUESTHOUSE_KOSM_HOST` names another path, and set but empty turns it off. It is
//! loaded with `dlopen` and its interface checked before READY ([`check`]), so a dylib that does not
//! fit is never offered to the guest.
//!
//! This side hands the dylib what it cannot get itself: the device page and the kernel block as
//! places in this process, the doorbell's file, a way from guest addresses to places
//! ([`memory::host_pointer`]) and one to raise vector 2. The dylib runs its own threads (one ring
//! thread, one encode thread a context queue) until [`Running`] is dropped.

use super::memory;
use super::transport::Setup;
use super::{Raise, Taken};
use crate::display::{Glyph, Mode, ShownSurface};
use crate::export::{Show, ShowTold, Shown};
use crate::guest_memory::GuestMemory;
use crate::guest_ram::HostMem;
use crate::own;
use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::os::fd::{AsRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::ptr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// The environment variable that names the dylib.
pub const ENV: &str = "GUESTHOUSE_KOSM_HOST";
/// The pipeline archive's path for the dylib (empty: none); unset: the dylib's default.
pub const ENV_ARCHIVE: &str = "GUESTHOUSE_KOSM_ARCHIVE";
/// Milliseconds between two lines of the dylib's counters on stderr (only while they move);
/// unset or 0: none.
pub const ENV_STATS_MS: &str = "GUESTHOUSE_KOSM_STATS_MS";

const ABI: u32 = 2;
const KOSM_HOST_OWNED_SCANOUT_LINEAR_FP16: u64 = 1 << 0;
const KOSM_HOST_OWNED_SCANOUT_ZERO_COPY: u64 = 1 << 2;
const HOST_PAGE: u64 = 16384;
const REGION_GUEST: u32 = 1;
const REGION_WINDOW: u32 = 2;

type MapFn = unsafe extern "C" fn(*mut c_void, u32, u32, u32, u64, u64) -> *mut c_void;
type UnmapFn = unsafe extern "C" fn(*mut c_void, u32, u32, *mut c_void, u64);
type IrqFn = unsafe extern "C" fn(*mut c_void);
type LogFn = unsafe extern "C" fn(*mut c_void, c_int, *const c_char);
type ShowFn = unsafe extern "C" fn(*mut c_void, u32, u32, u32, u32, u32, u64);
type ShowWaitFn = unsafe extern "C" fn(*mut c_void, u32, u32, u32, u32, u32, u64, *mut c_void, u64);
type DisplayFn = unsafe extern "C" fn(*mut c_void, *const DisplayEvent);

/// `struct kosm_host_display_event` of kosm_host.h: what the guest's kernel says of the display
/// besides its frames (protocol 1.8).
#[repr(C)]
struct DisplayEvent {
    kind: u32,
    flags: u32,
    x: i32,
    y: i32,
    width: u32,
    height: u32,
    hot_x: u32,
    hot_y: u32,
    mapping_id: u32,
    pad: u32,
    glyph: *const u8,
}

const DISPLAY_TAKE: u32 = 1;
const DISPLAY_CURSOR: u32 = 2;
const DISPLAY_UNSHOW: u32 = 3;
const CURSOR_SHOWN: u32 = 1;
const CURSOR_GLYPH: u32 = 2;
/// `KOSM_CURSOR_MOST_SIDE` and `KOSM_MODES_MOST` of kosm_protocol.h.
const CURSOR_MOST_SIDE: u32 = 256;
const MODES_MOST: usize = 12;

/// `struct kosm_host_config` of kosm_host.h, field for field.
#[repr(C)]
struct Config {
    struct_size: u32,
    abi: u32,
    device_page: *mut c_void,
    kernel_block: *mut c_void,
    kernel_block_size: u64,
    doorbell_fd: i32,
    helper_epoch: u32,
    counter_offset: i64,
    user: *mut c_void,
    map: Option<MapFn>,
    unmap: Option<UnmapFn>,
    raise_irq: Option<IrqFn>,
    log: Option<LogFn>,
    log_level: i32,
    spin_us: u32,
    nap_us: u32,
    naps: u32,
    pad0: u32,
    archive_path: *const c_char,
    retain_surface: Option<unsafe extern "C" fn(*mut c_void, u32) -> *mut c_void>,
    /// The display (protocol 1.7). A dylib from before it reads the structure up to here.
    show: Option<ShowFn>,
    /// The rest of the display (protocol 1.8), for a dylib that has `kosm_host_modes`.
    display: Option<DisplayFn>,
    /// Host exporter formats for owned surfaces. Older dylibs read only their known prefix.
    owned_scanout_flags: u64,
    /// Optional K_SHOW callback carrying a retained `MTLSharedEvent` to wait on before reading the
    /// surface (`KOSM_FEATURE_SHOW_WAIT`). Older dylibs ignore fields past `owned_scanout_flags`.
    show_wait: Option<ShowWaitFn>,
    /// Size in bytes of BAR 2 shared hostmem (`0` if disabled). Older dylibs ignore fields past
    /// `show_wait`.
    pub hostmem_bytes: u64,
}

/// `struct kosm_host_stats` of kosm_host.h.
#[repr(C)]
#[derive(Default, Debug, Clone, Copy)]
pub struct Stats {
    pub passes: u64,
    pub sleeps: u64,
    pub doorbells: u64,
    pub records: u64,
    pub kernel_records: u64,
    pub stream_records: u64,
    pub commits: u64,
    pub completed: u64,
    pub irqs: u64,
    pub refused: u64,
    pub refusals: u64,
    pub contexts: u64,
    pub ring_cpu_ns: u64,
    pub encode_cpu_ns: u64,
    pub threads_cpu_ns: u64,
}

type AbiFn = unsafe extern "C" fn() -> u32;
type StartFn = unsafe extern "C" fn(*const Config) -> *mut c_void;
type StopFn = unsafe extern "C" fn(*mut c_void);
type StatsFn = unsafe extern "C" fn(*mut c_void, *mut Stats);
type GpuBusyFn = unsafe extern "C" fn(*const c_void) -> f64;
type ShownFn = unsafe extern "C" fn(*mut c_void, u64, c_int);
type ModesFn = unsafe extern "C" fn(*mut c_void, *const u64, u32);
type OwnTextureFn = unsafe extern "C" fn(*mut c_void, u32, u32, u32, u32) -> *mut c_void;
type OwnIoSurfaceFn = unsafe extern "C" fn(*mut c_void, u32, u32, u32, u32) -> *mut c_void;
type SetClockFn = unsafe extern "C" fn(*mut c_void, i64);
type VdecBindFn = unsafe extern "C" fn(*mut c_void, u32, *mut c_void, u32, u32, u32, u64) -> c_int;
type VdecUnbindFn = unsafe extern "C" fn(*mut c_void, u32) -> c_int;

struct OpenGate {
    told: ShownFn,
    texture: Option<OwnTextureFn>,
    iosurface: Option<OwnIoSurfaceFn>,
    host: Handle,
}

/// The way an answer to a shown surface takes to the dylib (`kosm_host_shown`), open while the
/// dylib runs. The export's thread answers through it, and may still hold it when the dylib has
/// been stopped: the answer then goes nowhere.
#[derive(Default)]
struct Gate(Mutex<Option<OpenGate>>);

impl Gate {
    fn tell(&self, seq: u64, shown: bool) {
        let open = self.0.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(gate) = &*open {
            // SAFETY: the host is live while the gate holds it: `Running` shuts the gate, under
            // this lock, before it stops the dylib.
            unsafe { (gate.told)(gate.host.0, seq, c_int::from(shown)) };
        }
    }

    /// The dylib's texture over a surface it keeps itself (protocol 1.9), if it keeps one under
    /// this id with these words; the dylib has checked them against the surface.
    fn texture(&self, surface: ShownSurface) -> Option<own::Texture> {
        let open = self.0.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let gate = open.as_ref()?;
        let texture = gate.texture?;
        // SAFETY: the host is live while the gate holds it, and the call hands back a hold of the
        // caller's own or null.
        unsafe {
            own::Texture::from_retained(texture(
                gate.host.0,
                surface.mapping,
                surface.width,
                surface.height,
                surface.pitch,
            ))
        }
    }

    /// The dylib's helper-owned `IOSurfaceRef` backing a zero-copy scanout surface, if active.
    fn iosurface(&self, surface: ShownSurface) -> Option<own::IoSurface> {
        let open = self.0.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let gate = open.as_ref()?;
        let iosurf = gate.iosurface?;
        // SAFETY: the host is live while the gate holds it, and the call returns a retained
        // `IOSurfaceRef` (+1) or null.
        unsafe {
            own::IoSurface::from_retained(iosurf(
                gate.host.0,
                surface.mapping,
                surface.width,
                surface.height,
                surface.pitch,
            ))
        }
    }
}

/// What the callbacks reach: kept in a box whose address the dylib holds until it stopped.
struct Shared {
    memory: GuestMemory,
    hostmem: Option<HostMem>,
    raise: Raise,
    /// The frame export's thread, which shows a surface, and the way back for its answer.
    export: Option<Mutex<Sender<Shown>>>,
    gate: Arc<Gate>,
    /// Whether the guest has made Kosmodrom all of its display (protocol 1.8).
    taken: Arc<Taken>,
}

/// The dylib running; dropping it stops the dylib's threads first.
pub struct Running {
    host: *mut c_void,
    stop: StopFn,
    gpu_busy: Option<GpuBusyFn>,
    /// `kosm_host_modes`, if the dylib has it and the display is offered whole.
    modes: Option<ModesFn>,
    /// `kosm_host_set_clock`, optional for live clock updates after SETUP.
    set_clock: Option<SetClockFn>,
    _shared: Box<Shared>,
    _doorbell: Option<OwnedFd>,
    _archive: Option<CString>,
    reporter: Option<(Arc<AtomicBool>, std::thread::JoinHandle<()>)>,
    gate: Arc<Gate>,
}

/// The host handle for another thread: the reporter's, joined before the dylib stops, and the
/// gate's, shut before it does.
struct Handle(*mut c_void);
// SAFETY: kosm_host_stats and kosm_host_shown may be called from any thread while the host runs.
unsafe impl Send for Handle {}

/// One line of the counters every `every` while they move, until `stop`.
fn report(
    host: Handle,
    stats: StatsFn,
    every: Duration,
    stop: Arc<AtomicBool>,
) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        #[cfg(target_os = "macos")]
        // SAFETY: sets QoS class of this debug telemetry thread only; no invariants affected.
        unsafe {
            let _ = libc::pthread_set_qos_class_self_np(libc::qos_class_t::QOS_CLASS_UTILITY, 0);
        }
        let host = host;
        let mut last = Stats::default();
        while !stop.load(Ordering::Relaxed) {
            std::thread::sleep(every);
            let mut now = Stats::default();
            // SAFETY: `host` is live until the reporter is joined (Drop).
            unsafe { stats(host.0, &mut now) };
            if now.passes == last.passes && now.commits == last.commits {
                continue;
            }
            eprintln!(
                "pvg-host: kosm stats unix={:.3} passes {} sleeps {} doorbells {} records {} kernel {} stream {} \
                 commits {} completed {} irqs {} refused {} refusals {} contexts {} ring_cpu_ns {} \
                 encode_cpu_ns {} threads_cpu_ns {}",
                SystemTime::now().duration_since(UNIX_EPOCH).map_or(0.0, |since| since.as_secs_f64()),
                now.passes,
                now.sleeps,
                now.doorbells,
                now.records,
                now.kernel_records,
                now.stream_records,
                now.commits,
                now.completed,
                now.irqs,
                now.refused,
                now.refusals,
                now.contexts,
                now.ring_cpu_ns,
                now.encode_cpu_ns,
                now.threads_cpu_ns
            );
            last = now;
        }
    })
}

// SAFETY: the dylib's handle may be used from any thread (kosm_host.h); the rest is owned.
unsafe impl Send for Running {}

impl Running {
    pub fn gpu_busy_percent(&self) -> Option<f64> {
        let measure = self.gpu_busy?;
        // SAFETY: this is the live host returned by this dylib's kosm_host_start.
        let percent = unsafe { measure(self.host) };
        (0.0..=100.0).contains(&percent).then_some(percent)
    }

    /// Writes the display's mode list where a guest that took the display reads it (the kernel
    /// block), the first mode the window's size. `false` if this dylib has no such display.
    pub fn modes(&self, list: &[Mode]) -> bool {
        let Some(modes) = self.modes else { return false };
        let words: Vec<u64> = list
            .iter()
            .take(MODES_MOST)
            .map(|mode| u64::from(mode.width) | u64::from(mode.height) << 16 | u64::from(mode.hertz) << 32)
            .collect();
        // SAFETY: the host is live until `self` drops, the words are as many as the count says,
        // and this is the one thread that calls it (the device's own).
        unsafe { modes(self.host, words.as_ptr(), words.len() as u32) };
        true
    }

    /// Updates the running dylib's clock calibration when a CLOCK message arrives after SETUP.
    /// Returns `true` if the dylib exports `kosm_host_set_clock` and was updated.
    pub fn set_clock(&self, counter_offset: u64) -> bool {
        let Some(set_clock) = self.set_clock else { return false };
        // SAFETY: the host is live until `self` drops; `kosm_host_set_clock` is thread-safe.
        unsafe { set_clock(self.host, counter_offset as i64) };
        true
    }

    #[cfg(test)]
    pub(super) fn for_clock_test(memory: GuestMemory, stop: StopFn, set_clock: Option<SetClockFn>) -> Self {
        let gate = Arc::new(Gate::default());
        let shared = Box::new(Shared {
            memory,
            hostmem: None,
            raise: Arc::new(|| {}),
            export: None,
            gate: Arc::clone(&gate),
            taken: Arc::new(Taken::new()),
        });
        Self {
            host: ptr::dangling_mut(),
            stop,
            gpu_busy: None,
            modes: None,
            set_clock,
            _shared: shared,
            _doorbell: None,
            _archive: None,
            reporter: None,
            gate,
        }
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        if let Some((stop, thread)) = self.reporter.take() {
            stop.store(true, Ordering::Relaxed);
            let _ = thread.join();
        }
        // No answer reaches the dylib from here on.
        *self.gate.0.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
        // SAFETY: `host` came from kosm_host_start and is stopped once; after it returns the
        // dylib calls none of the callbacks, so `_shared` may go.
        unsafe { (self.stop)(self.host) }
    }
}

unsafe extern "C" fn map(
    user: *mut c_void,
    _ctx: u32,
    _region: u32,
    kind: u32,
    at: u64,
    size: u64,
) -> *mut c_void {
    // SAFETY: `user` is the `Shared` box `Running` holds while the dylib runs.
    let shared = unsafe { &*(user as *const Shared) };
    if size == 0 {
        return ptr::null_mut();
    }
    match kind {
        REGION_GUEST => memory::host_pointer(&shared.memory, at, size)
            .or_else(|| shared.hostmem.as_ref().and_then(|hm| hm.guest_pointer(at, size)))
            .map_or(ptr::null_mut(), |place| place.cast()),
        REGION_WINDOW => shared
            .hostmem
            .as_ref()
            .and_then(|hm| hm.window_pointer(at, size))
            .map_or(ptr::null_mut(), |place| place.cast()),
        _ => ptr::null_mut(),
    }
}

unsafe extern "C" fn raise_irq(user: *mut c_void) {
    // SAFETY: as in `map`.
    let shared = unsafe { &*(user as *const Shared) };
    (shared.raise)();
}

/// Maps a known Metal format to its matching export slot. RGhA carries linear scRGB.
fn show_format(mtl_format: u32) -> Option<u32> {
    const MTL_PIXEL_FORMAT_BGRA8_UNORM: u32 = 80;
    const MTL_PIXEL_FORMAT_RGBA16_FLOAT: u32 = 115;
    // The negotiated host callback tags packed RGB/BGR with the wire transfer.
    const RGB10_PQ: u32 = 90 | (1 << 31);
    const BGR10_PQ: u32 = 94 | (1 << 31);
    match mtl_format {
        RGB10_PQ | BGR10_PQ => Some(crate::export::FORMAT_L10R),
        MTL_PIXEL_FORMAT_BGRA8_UNORM | 90 | 94 => Some(crate::export::FORMAT_BGRA),
        MTL_PIXEL_FORMAT_RGBA16_FLOAT => Some(crate::export::FORMAT_RGHA),
        _ => None,
    }
}

#[allow(clippy::too_many_arguments)]
fn show_inner(
    shared: &Shared,
    mapping: u32,
    width: u32,
    height: u32,
    pitch: u32,
    format: u32,
    seq: u64,
    wait: Option<(own::WaitEvent, u64)>,
) {
    let gate = Arc::clone(&shared.gate);
    let Some(format) = show_format(format) else {
        gate.tell(seq, false);
        return;
    };
    let surface = ShownSurface { mapping, width, height, pitch };
    // One the dylib keeps itself comes with the dylib's texture over it; without that texture
    // there is nothing to show it from. When zero-copy scanout is active, it may also carry a
    // retained `IOSurfaceRef` for direct blit-free publish.
    let texture = (mapping & own::OWN != 0).then(|| gate.texture(surface).map(Arc::new));
    let iosurface = (mapping & own::OWN != 0 && crate::export::zero_copy_scanout_enabled())
        .then(|| gate.iosurface(surface).map(Arc::new))
        .flatten();
    let told: ShowTold = Arc::new(move |seq, shown| gate.tell(seq, shown));
    let sent = !matches!(texture, Some(None))
        && shared.export.as_ref().is_some_and(|export| {
            let export = export.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            let show = Show {
                surface,
                format,
                seq,
                told: Arc::clone(&told),
                texture: texture.flatten(),
                iosurface,
                wait,
            };
            export.send(Shown::Surface(show)).is_ok()
        });
    if !sent {
        told(seq, false);
    }
}

/// `kosm_host_show_fn`: the guest's kernel says the display shows this surface from now on. The
/// words are the guest's; the export's thread checks them against the library's texture before it reads
/// anything, and answers through the gate. With no export thread left the answer is "not shown".
unsafe extern "C" fn show(
    user: *mut c_void,
    mapping: u32,
    width: u32,
    height: u32,
    pitch: u32,
    format: u32,
    seq: u64,
) {
    // SAFETY: as in `map`.
    let shared = unsafe { &*(user as *const Shared) };
    show_inner(shared, mapping, width, height, pitch, format, seq, None);
}

/// `kosm_host_show_wait_fn`: like `show`, plus an optional retained `MTLSharedEvent` and value
/// that the export queue waits on before reading the surface.
unsafe extern "C" fn show_wait(
    user: *mut c_void,
    mapping: u32,
    width: u32,
    height: u32,
    pitch: u32,
    format: u32,
    seq: u64,
    wait_event: *mut c_void,
    wait_value: u64,
) {
    // SAFETY: as in `map`; `wait_event`, if non-null, is retained once for us by the dylib.
    let wait = unsafe { own::WaitEvent::from_retained(wait_event) }
        .filter(|_| wait_value > 0)
        .map(|event| (event, wait_value));
    let shared = unsafe { &*(user as *const Shared) };
    show_inner(shared, mapping, width, height, pitch, format, seq, wait);
}

/// `kosm_host_display_fn`: the guest's kernel says whose the display is, where its cursor is, or
/// that it gives a surface up. The dylib has checked the record's own words; the glyph is its copy
/// and lives for the call.
unsafe extern "C" fn display(user: *mut c_void, event: *const DisplayEvent) {
    // SAFETY: as in `map`; the event is the dylib's for the call.
    let (shared, event) = unsafe { (&*(user as *const Shared), &*event) };
    let tell = |word: Shown| {
        if let Some(export) = &shared.export {
            let _ = export.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).send(word);
        }
    };
    match event.kind {
        DISPLAY_TAKE => shared.taken.set(event.flags == 1),
        DISPLAY_CURSOR => {
            let sides = 1..=CURSOR_MOST_SIDE;
            if event.flags & CURSOR_GLYPH != 0
                && !event.glyph.is_null()
                && sides.contains(&event.width)
                && sides.contains(&event.height)
            {
                let bytes = event.width as usize * event.height as usize * 4;
                // SAFETY: the dylib's copy is width * height * 4 bytes (kosm_host.h).
                let pixels = unsafe { std::slice::from_raw_parts(event.glyph, bytes) }.to_vec();
                tell(Shown::CursorGlyph(Glyph {
                    width: event.width,
                    height: event.height,
                    hot_x: event.hot_x,
                    hot_y: event.hot_y,
                    pixels,
                }));
            }
            tell(Shown::Cursor { x: event.x, y: event.y, shown: event.flags & CURSOR_SHOWN != 0 });
        }
        DISPLAY_UNSHOW => tell(Shown::Forget(event.mapping_id)),
        _ => {}
    }
}

unsafe extern "C" fn log(_user: *mut c_void, level: c_int, line: *const c_char) {
    // SAFETY: the dylib passes a NUL-terminated line that lives for the call.
    let line = unsafe { CStr::from_ptr(line) };
    eprintln!("pvg-host: kosm[{level}]: {}", line.to_string_lossy());
}

fn symbol<T: Copy>(handle: *mut c_void, name: &CStr) -> Result<T, String> {
    // SAFETY: `handle` is a live dlopen handle; the name is NUL-terminated.
    let found = unsafe { libc::dlsym(handle, name.as_ptr()) };
    if found.is_null() {
        return Err(format!("the dylib has no {}", name.to_string_lossy()));
    }
    // SAFETY: T is the function pointer type kosm_host.h gives that symbol.
    Ok(unsafe { std::mem::transmute_copy::<*mut c_void, T>(&found) })
}

/// A tuning number of kosm_host_config from the environment (the ring thread's spin and naps);
/// unset or not a number: 0, the dylib's default.
fn tuning(name: &str) -> u32 {
    guesthouse_helper_mac::environment::text(name).and_then(|value| value.parse().ok()).unwrap_or(0)
}

/// The file name of the dylib when it comes beside this program.
pub const BUNDLED: &str = "libkosm_host.dylib";

/// The dylib's path: the environment's if it names one (set but empty: none), else the one beside
/// this program if it is there.
pub fn wanted() -> Option<std::ffi::OsString> {
    choose(guesthouse_helper_mac::environment::development(ENV), bundled)
}

/// The variable's value if it is set (empty: none), else what `beside` finds.
fn choose(
    variable: Option<std::ffi::OsString>,
    beside: impl FnOnce() -> Option<std::path::PathBuf>,
) -> Option<std::ffi::OsString> {
    match variable {
        Some(path) => Some(path).filter(|path| !path.is_empty()),
        None => beside().map(std::path::PathBuf::into_os_string),
    }
}

/// `libkosm_host.dylib` beside this program, if it is a file there.
fn bundled() -> Option<std::path::PathBuf> {
    let path = std::env::current_exe().ok()?.parent()?.join(BUNDLED);
    path.is_file().then_some(path)
}

/// The pipeline archive's path: the environment's; for the dylib beside this program with no
/// variable, `kosm/kosm-pipelines.mtl4archive` in the app's support folder (`GUESTHOUSE_SUPPORT_DIR`,
/// else `~/Library/Application Support/Guesthouse`), its folder made if need be; else none here
/// (the dylib's own default). The dylib keeps its archives in the folder of that name without the
/// extension (`kosm/kosm-pipelines/`), capped and cleaned by itself.
fn archive(path: &std::ffi::OsStr) -> Option<CString> {
    if let Some(value) = guesthouse_helper_mac::environment::development(ENV_ARCHIVE) {
        return CString::new(value.as_bytes()).ok();
    }
    if guesthouse_helper_mac::environment::development(ENV).is_some()
        || bundled().is_none_or(|beside| beside.as_os_str() != path)
    {
        return None;
    }
    let support = match guesthouse_helper_mac::environment::development("GUESTHOUSE_SUPPORT_DIR")
        .filter(|dir| !dir.is_empty())
    {
        Some(dir) => std::path::PathBuf::from(dir),
        None => {
            std::path::PathBuf::from(std::env::var_os("HOME")?).join("Library/Application Support/Guesthouse")
        }
    };
    let folder = support.join("kosm");
    if let Err(why) = std::fs::create_dir_all(&folder) {
        eprintln!("pvg-host: kosm: no folder {} for the pipeline archive: {why}", folder.display());
    }
    CString::new(folder.join("kosm-pipelines.mtl4archive").as_os_str().as_bytes()).ok()
}

/// The dylib's functions, once it is loaded and of this helper's interface.
struct Symbols {
    start: StartFn,
    stop: StopFn,
    gpu_busy: Option<GpuBusyFn>,
    stats: StatsFn,
    /// `kosm_host_shown`, which a dylib has since protocol 1.7: without it there is no display.
    shown: Option<ShownFn>,
    /// `kosm_host_modes`, which a dylib has since protocol 1.8: without it the display is not
    /// offered whole.
    modes: Option<ModesFn>,
    /// `kosm_host_own_surface_texture`, which a dylib has since protocol 1.9: without it a surface
    /// the dylib keeps itself cannot be shown.
    own_texture: Option<OwnTextureFn>,
    /// `kosm_host_own_surface_iosurface`, optional for zero-copy direct IOSurface scanout.
    own_iosurface: Option<OwnIoSurfaceFn>,
    /// `kosm_host_set_clock`, optional for live clock updates on a running dylib.
    set_clock: Option<SetClockFn>,
    /// Optional zero-copy video decode IOSurface binding hooks (`KOSM_FEATURE_VDEC_IOSURFACE`).
    vdec_bind: Option<VdecBindFn>,
    vdec_unbind: Option<VdecUnbindFn>,
}

/// Loads the dylib at `path` (again: the loader hands back the same one) and checks its interface.
fn load(path: &std::ffi::OsStr) -> Result<Symbols, String> {
    let path = CString::new(path.as_bytes()).map_err(|_| "a dylib path with a NUL")?;
    // SAFETY: a NUL-terminated path; the handle is never closed (the dylib's threads and Metal's
    // stay with the process).
    let handle = unsafe { libc::dlopen(path.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL) };
    if handle.is_null() {
        // SAFETY: dlerror's string is valid until the next dl call on this thread.
        let why = unsafe { CStr::from_ptr(libc::dlerror()) }.to_string_lossy().into_owned();
        return Err(format!("dlopen {}: {why}", path.to_string_lossy()));
    }
    let abi: AbiFn = symbol(handle, c"kosm_host_abi")?;
    // SAFETY: kosm_host_abi takes nothing.
    let found = unsafe { abi() };
    if found != ABI {
        return Err(format!("{} speaks interface {found}, this helper {ABI}", path.to_string_lossy()));
    }
    Ok(Symbols {
        start: symbol(handle, c"kosm_host_start")?,
        stop: symbol(handle, c"kosm_host_stop")?,
        stats: symbol(handle, c"kosm_host_stats")?,
        gpu_busy: symbol(handle, c"kosm_host_gpu_busy_percent").ok(),
        shown: symbol(handle, c"kosm_host_shown").ok(),
        modes: symbol(handle, c"kosm_host_modes").ok(),
        own_texture: symbol(handle, c"kosm_host_own_surface_texture").ok(),
        own_iosurface: symbol(handle, c"kosm_host_own_surface_iosurface").ok(),
        set_clock: symbol(handle, c"kosm_host_set_clock").ok(),
        vdec_bind: symbol(handle, c"kosm_host_vdec_bind_iosurface").ok(),
        vdec_unbind: symbol(handle, c"kosm_host_vdec_unbind_iosurface").ok(),
    })
}

/// Returns the dylib's zero-copy vdec IOSurface bind/unbind hooks, if exported.
pub fn vdec_hooks(path: &std::ffi::OsStr) -> Option<crate::vdec_import::KosmVdecHooks> {
    let syms = load(path).ok()?;
    Some(crate::vdec_import::KosmVdecHooks { bind: syms.vdec_bind?, unbind: syms.vdec_unbind? })
}

/// Whether the dylib at `path` loads and speaks this helper's interface. Asked before READY; a
/// dylib that does not is not offered.
pub fn check(path: &std::ffi::OsStr) -> Result<(), String> {
    load(path).map(|_| ())
}

/// Loads the dylib at `path` and starts it on the guest's kosm memory from SETUP. With
/// `export`, the frame export's thread, and a dylib that has it, the guest is offered Kosmodrom's
/// display.
#[allow(clippy::too_many_arguments)]
pub fn start(
    path: &std::ffi::OsStr,
    memory: &GuestMemory,
    hostmem: Option<HostMem>,
    setup: Setup,
    doorbell: Option<OwnedFd>,
    raise: Raise,
    counter_offset: u64,
    helper_epoch: u32,
    export: Option<Sender<Shown>>,
    taken: Arc<Taken>,
) -> Result<Running, String> {
    if setup.kernel_block_bytes < HOST_PAGE || setup.kernel_block_bytes > 1 << 20 {
        return Err(format!("a kernel block of {:#x} bytes", setup.kernel_block_bytes));
    }
    let device_page = memory::host_pointer(memory, setup.device_page, HOST_PAGE)
        .ok_or("the device page is no guest memory")?;
    let kernel_block = memory::host_pointer(memory, setup.kernel_block, setup.kernel_block_bytes)
        .ok_or("the kernel block is no guest memory")?;

    let Symbols {
        start,
        stop,
        stats,
        gpu_busy,
        shown,
        modes,
        own_texture,
        own_iosurface,
        set_clock,
        ..
    } = load(path)?;
    let gate = Arc::new(Gate::default());
    // Only with both ends: someone to show a surface, and a dylib that takes the answer.
    let export = export.filter(|_| shown.is_some()).map(Mutex::new);
    let shows = export.is_some();
    // The whole display only where frames are shown, the dylib takes a mode list and the device's
    // thread can hear that the guest took it.
    let modes = modes.filter(|_| shows && taken.heard());
    let hostmem_bytes = hostmem.as_ref().map_or(0, HostMem::len);
    let shared =
        Box::new(Shared { memory: memory.clone(), hostmem, raise, export, gate: Arc::clone(&gate), taken });
    let archive = archive(path);
    let config = Config {
        struct_size: std::mem::size_of::<Config>() as u32,
        abi: ABI,
        device_page: device_page.cast(),
        kernel_block: kernel_block.cast(),
        kernel_block_size: setup.kernel_block_bytes,
        doorbell_fd: doorbell.as_ref().map_or(-1, |file| file.as_raw_fd()),
        helper_epoch,
        counter_offset: counter_offset as i64,
        user: &*shared as *const Shared as *mut c_void,
        map: Some(map),
        unmap: None,
        raise_irq: Some(raise_irq),
        log: Some(log),
        log_level: 2,
        spin_us: tuning("GUESTHOUSE_KOSM_SPIN_US"),
        nap_us: tuning("GUESTHOUSE_KOSM_NAP_US"),
        naps: tuning("GUESTHOUSE_KOSM_NAPS"),
        pad0: 0,
        archive_path: archive.as_ref().map_or(ptr::null(), |path| path.as_ptr()),
        // The dylib keeps the guest's surfaces itself.
        retain_surface: None,
        show: shows.then_some(show as ShowFn),
        display: modes.map(|_| display as DisplayFn),
        // The exporter owns its slots.
        owned_scanout_flags: if shows && own_texture.is_some() {
            let hdr10 =
                guesthouse_helper_mac::environment::text("GUESTHOUSE_KOSM_HDR10").as_deref() == Some("1");
            let zero_copy = own_iosurface.is_some() && crate::export::zero_copy_scanout_enabled();
            KOSM_HOST_OWNED_SCANOUT_LINEAR_FP16
                | (u64::from(hdr10) << 1)
                | if zero_copy { KOSM_HOST_OWNED_SCANOUT_ZERO_COPY } else { 0 }
        } else {
            0
        },
        show_wait: shows.then_some(show_wait as ShowWaitFn),
        hostmem_bytes,
    };
    // SAFETY: `config` and everything it points to live through the call; the pages stay mapped
    // by `shared.memory`, the doorbell by `Running`, until stop.
    let host = unsafe { start(&config) };
    if host.is_null() {
        return Err("kosm_host_start refused (its log says why)".into());
    }
    if let Some(shown) = shown.filter(|_| shows) {
        *gate.0.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(OpenGate {
            told: shown,
            texture: own_texture,
            iosurface: own_iosurface,
            host: Handle(host),
        });
        let whole = if modes.is_some() { ", whole (frames, cursor, modes)" } else { "" };
        eprintln!("pvg-host: kosm: the display is offered{whole}");
    }
    let every = guesthouse_helper_mac::environment::text(ENV_STATS_MS)
        .and_then(|value| value.parse::<u64>().ok())
        .unwrap_or(0);
    let reporter = (every > 0).then(|| {
        let flag = Arc::new(AtomicBool::new(false));
        let thread = report(Handle(host), stats, Duration::from_millis(every), Arc::clone(&flag));
        (flag, thread)
    });
    Ok(Running {
        host,
        stop,
        gpu_busy,
        modes,
        set_clock,
        _shared: shared,
        _doorbell: doorbell,
        _archive: archive,
        reporter,
        gate,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_variable_wins_over_the_dylib_beside_and_empty_turns_kosmodrom_off() {
        let beside = || Some(std::path::PathBuf::from("/App/Contents/Helpers/libkosm_host.dylib"));
        assert_eq!(
            choose(Some("/x/libkosm_host.dylib".into()), beside),
            Some("/x/libkosm_host.dylib".into())
        );
        assert_eq!(choose(Some("".into()), beside), None);
        assert_eq!(choose(None, beside), Some("/App/Contents/Helpers/libkosm_host.dylib".into()));
        assert_eq!(choose(None, || None), None);
    }

    #[test]
    fn a_dylib_that_does_not_load_is_not_offered() {
        let why = check(std::ffi::OsStr::new("/nowhere/libkosm_host.dylib")).unwrap_err();
        assert!(why.starts_with("dlopen /nowhere/libkosm_host.dylib"), "{why}");
    }

    #[test]
    fn k_show_routes_storage_and_transfer_to_matching_slots() {
        assert_eq!(show_format(115), Some(u32::from_be_bytes(*b"RGhA")));
        assert_eq!(show_format(80), Some(u32::from_be_bytes(*b"BGRA")));
        assert_eq!(show_format(0), None);
        for fmt in [90, 94] {
            assert_eq!(show_format(fmt), Some(crate::export::FORMAT_BGRA));
            assert_eq!(show_format(fmt | (1 << 31)), Some(crate::export::FORMAT_L10R));
        }
        assert_eq!(show_format(80 | (1 << 31)), None);
    }

    #[test]
    fn config_is_kosm_host_config() {
        // kosm_host.h (ABI 2) on aarch64 and x86_64 macOS: retain_surface at 120 ends what every
        // dylib reads (128 bytes), show at 128 is the display's, display at 136 the rest of it,
        // owned_scanout_flags at 144, show_wait at 152, and hostmem_bytes at 160.
        assert_eq!(std::mem::size_of::<Config>(), 168);
        assert_eq!(std::mem::offset_of!(Config, hostmem_bytes), 160);
        assert_eq!(std::mem::offset_of!(Config, show_wait), 152);
        assert_eq!(std::mem::offset_of!(Config, owned_scanout_flags), 144);
        assert_eq!(std::mem::offset_of!(Config, display), 136);
        assert_eq!(std::mem::size_of::<DisplayEvent>(), 48);
        assert_eq!(std::mem::offset_of!(DisplayEvent, glyph), 40);
        assert_eq!(std::mem::offset_of!(Config, archive_path), 112);
        assert_eq!(std::mem::offset_of!(Config, retain_surface), 120);
        assert_eq!(std::mem::offset_of!(Config, show), 128);
        assert_eq!(std::mem::offset_of!(Config, user), 48);
        assert_eq!(std::mem::size_of::<Stats>(), 15 * 8);
    }

    #[test]
    fn map_callback_handles_region_window_and_region_guest_hostmem_fallback() {
        let memory = guesthouse_helper_mac::ram::for_test(0x1_0000_0000, 2 * HOST_PAGE);
        let hostmem = HostMem::for_test(4 * HOST_PAGE);
        let shared = Box::new(Shared {
            memory: memory.clone(),
            hostmem: Some(hostmem.clone()),
            raise: Arc::new(|| {}),
            export: None,
            gate: Arc::new(Gate::default()),
            taken: Arc::new(Taken::new()),
        });
        let user = &*shared as *const Shared as *mut c_void;

        // REGION_WINDOW maps 16 KiB-aligned slices inside hostmem.
        // SAFETY: `user` points to `shared` for the duration of the calls.
        unsafe {
            let p0 = map(user, 0, 0, REGION_WINDOW, 0, HOST_PAGE);
            let p2 = map(user, 0, 0, REGION_WINDOW, 2 * HOST_PAGE, 2 * HOST_PAGE);
            assert!(!p0.is_null());
            assert!(!p2.is_null());
            assert_eq!(p2 as usize - p0 as usize, (2 * HOST_PAGE) as usize);

            // Reject unaligned, zero-size, out-of-bounds, and overflow REGION_WINDOW requests.
            assert!(map(user, 0, 0, REGION_WINDOW, 0, 0).is_null());
            assert!(map(user, 0, 0, REGION_WINDOW, 4096, HOST_PAGE).is_null());
            assert!(map(user, 0, 0, REGION_WINDOW, 0, 4096).is_null());
            assert!(map(user, 0, 0, REGION_WINDOW, 3 * HOST_PAGE, 2 * HOST_PAGE).is_null());
            assert!(map(user, 0, 0, REGION_WINDOW, u64::MAX - HOST_PAGE + 1, HOST_PAGE).is_null());
            assert!(map(user, 0, 0, 99, 0, HOST_PAGE).is_null());

            // REGION_GUEST resolves guest RAM first, and falls back to hostmem when GPA is set.
            let ram = map(user, 0, 0, REGION_GUEST, 0x1_0000_0000, HOST_PAGE);
            assert!(!ram.is_null());
            assert_ne!(ram, p0);

            let bar_gpa = 0x80_0000_0000;
            assert!(map(user, 0, 0, REGION_GUEST, bar_gpa, HOST_PAGE).is_null());
            hostmem.set_gpa(bar_gpa);
            let via_gpa = map(user, 0, 0, REGION_GUEST, bar_gpa + HOST_PAGE, HOST_PAGE);
            assert_eq!(via_gpa as usize - p0 as usize, HOST_PAGE as usize);
            assert!(map(user, 0, 0, REGION_GUEST, bar_gpa + 3 * HOST_PAGE, 2 * HOST_PAGE).is_null());

            // Unmapping BAR 2 GPA (0) immediately disables the GPA fallback.
            hostmem.set_gpa(0);
            assert!(map(user, 0, 0, REGION_GUEST, bar_gpa, HOST_PAGE).is_null());
        }

        // Without hostmem, REGION_WINDOW returns null.
        let without = Box::new(Shared {
            memory,
            hostmem: None,
            raise: Arc::new(|| {}),
            export: None,
            gate: Arc::new(Gate::default()),
            taken: Arc::new(Taken::new()),
        });
        let user_without = &*without as *const Shared as *mut c_void;
        // SAFETY: `user_without` points to `without` for the duration of the call.
        assert!(unsafe { map(user_without, 0, 0, REGION_WINDOW, 0, HOST_PAGE) }.is_null());
    }

    #[test]
    fn running_set_clock_calls_optional_symbol_and_handles_absence() {
        use std::sync::atomic::{AtomicI64, AtomicUsize};

        static STOPPED: AtomicUsize = AtomicUsize::new(0);
        static LAST_OFFSET: AtomicI64 = AtomicI64::new(0);

        unsafe extern "C" fn fake_stop(_host: *mut c_void) {
            STOPPED.fetch_add(1, Ordering::SeqCst);
        }
        unsafe extern "C" fn fake_set_clock(_host: *mut c_void, offset: i64) {
            LAST_OFFSET.store(offset, Ordering::SeqCst);
        }

        let memory = guesthouse_helper_mac::ram::for_test(0x1_0000_0000, 32768);
        let make_running = |set_clock: Option<SetClockFn>| {
            let gate = Arc::new(Gate::default());
            let shared = Box::new(Shared {
                memory: memory.clone(),
                hostmem: None,
                raise: Arc::new(|| {}),
                export: None,
                gate: Arc::clone(&gate),
                taken: Arc::new(Taken::new()),
            });
            Running {
                host: ptr::dangling_mut(),
                stop: fake_stop,
                gpu_busy: None,
                modes: None,
                set_clock,
                _shared: shared,
                _doorbell: None,
                _archive: None,
                reporter: None,
                gate,
            }
        };

        let with_sym = make_running(Some(fake_set_clock));
        assert!(with_sym.set_clock(0x55aa_1234_5678_9abc));
        assert_eq!(LAST_OFFSET.load(Ordering::SeqCst), 0x55aa_1234_5678_9abcu64 as i64);
        drop(with_sym);

        let without_sym = make_running(None);
        assert!(!without_sym.set_clock(0x1111_2222_3333_4444));
        assert_eq!(LAST_OFFSET.load(Ordering::SeqCst), 0x55aa_1234_5678_9abcu64 as i64);
        drop(without_sym);

        assert_eq!(STOPPED.load(Ordering::SeqCst), 2);
    }
}
