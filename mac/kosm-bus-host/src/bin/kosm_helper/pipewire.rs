// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! The host's sound, through PipeWire's client library.
//!
//! The library is loaded when a machine with sound starts and never linked, so a PC without it only goes
//! without sound. Both streams are made and connected before the jail, as nothing can be opened after it,
//! and then only started and stopped.

use super::pace::{FRAME_BYTES, Pace, RATE, Ring};
use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::path::{Path, PathBuf};
use std::ptr;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

const LIBRARY: &CStr = c"libpipewire-0.3.so.0";
/// As long as PipeWire's own cycles are, so that it doesn't have to go faster for a VM.
const CYCLE: usize = 1024;
const CONNECT_PATIENCE: Duration = Duration::from_secs(3);

// The library's types, as its headers have them. Those that are only pointed to are opaque.
type Loop = c_void;
type Stream = c_void;
type Properties = c_void;

#[repr(C)]
struct Chunk {
    offset: u32,
    size: u32,
    stride: i32,
    flags: i32,
}

#[repr(C)]
struct Data {
    kind: u32,
    flags: u32,
    fd: i64,
    map_offset: u32,
    max_size: u32,
    data: *mut u8,
    chunk: *mut Chunk,
}

#[repr(C)]
struct SpaBuffer {
    metas_count: u32,
    datas_count: u32,
    metas: *mut c_void,
    datas: *mut Data,
}

#[repr(C)]
struct Buffer {
    buffer: *mut SpaBuffer,
    user_data: *mut c_void,
    size: u64,
    requested: u64,
    time: u64,
}

type Unused = Option<unsafe extern "C" fn()>;

#[repr(C)]
struct Events {
    version: u32,
    before_process: [Unused; 7],
    process: Option<unsafe extern "C" fn(*mut c_void)>,
    after_process: [Unused; 3],
}

const _: () = {
    use std::mem::offset_of;
    assert!(size_of::<Chunk>() == 16 && size_of::<Data>() == 40 && size_of::<SpaBuffer>() == 24);
    assert!(
        offset_of!(Data, max_size) == 20 && offset_of!(Data, data) == 24 && offset_of!(Data, chunk) == 32
    );
    assert!(offset_of!(Buffer, requested) == 24 && size_of::<Buffer>() == 40);
    assert!(offset_of!(Events, process) == 64 && size_of::<Events>() == 96);
};

const EVENTS_VERSION: u32 = 2;
const INPUT: c_int = 0;
const OUTPUT: c_int = 1;
const ANY_NODE: u32 = u32::MAX;
/// Connected by the session, not yet started, with its buffers mapped, and served on the real-time thread.
const FLAGS: c_int = 1 | 1 << 1 | 1 << 2 | 1 << 4;
const PAUSED: c_int = 2;
const FAILED: c_int = -1;

macro_rules! library {
    ($($name:ident: $symbol:literal, fn($($argument:ty),*) $(-> $result:ty)?;)*) => {
        struct Library { $($name: unsafe extern "C" fn($($argument),*) $(-> $result)?,)* }

        impl Library {
            fn load() -> Result<Self, String> {
                // SAFETY: the name is a string that ends in a zero. The library is never unloaded.
                let library = unsafe { libc::dlopen(LIBRARY.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL) };
                if library.is_null() {
                    return Err("PipeWire's client library is not installed".to_owned());
                }
                Ok(Self { $($name: {
                    // SAFETY: the library is loaded, and the name ends in a zero.
                    let found = unsafe { libc::dlsym(library, $symbol.as_ptr()) };
                    if found.is_null() {
                        return Err(format!("PipeWire's client library has no {:?}", $symbol));
                    }
                    // SAFETY: the signature is the one the library's headers give this function.
                    unsafe { std::mem::transmute::<*mut c_void, unsafe extern "C" fn($($argument),*) $(-> $result)?>(found) }
                },)* })
            }
        }
    };
}

library! {
    init: c"pw_init", fn(*mut c_int, *mut *mut *mut c_char);
    loop_new: c"pw_thread_loop_new", fn(*const c_char, *const c_void) -> *mut Loop;
    loop_inner: c"pw_thread_loop_get_loop", fn(*mut Loop) -> *mut c_void;
    loop_start: c"pw_thread_loop_start", fn(*mut Loop) -> c_int;
    lock: c"pw_thread_loop_lock", fn(*mut Loop);
    unlock: c"pw_thread_loop_unlock", fn(*mut Loop);
    properties: c"pw_properties_new_string", fn(*const c_char) -> *mut Properties;
    stream_new: c"pw_stream_new_simple", fn(*mut c_void, *const c_char, *mut Properties, *const Events, *mut c_void) -> *mut Stream;
    connect: c"pw_stream_connect", fn(*mut Stream, c_int, u32, c_int, *mut *const c_void, u32) -> c_int;
    state: c"pw_stream_get_state", fn(*mut Stream, *mut *const c_char) -> c_int;
    set_active: c"pw_stream_set_active", fn(*mut Stream, bool) -> c_int;
    dequeue: c"pw_stream_dequeue_buffer", fn(*mut Stream) -> *mut Buffer;
    queue: c"pw_stream_queue_buffer", fn(*mut Stream, *mut Buffer) -> c_int;
}

/// What PipeWire's thread needs of a stream. It lives as long as the process.
struct Flow {
    library: Arc<Library>,
    stream: std::sync::atomic::AtomicPtr<Stream>,
    ring: Ring,
    pace: Pace,
    is_playback: bool,
}

unsafe extern "C" fn process(flow: *mut c_void) {
    // SAFETY: the pointer is the leaked `Flow` the stream was made with.
    let flow = unsafe { &*flow.cast::<Flow>() };
    let stream = flow.stream.load(Ordering::Acquire);
    if stream.is_null() {
        return;
    }
    // SAFETY: PipeWire calls this for its own live stream, and a buffer it hands out is whole and ours until
    // it is queued again. Its one block of data is mapped, as asked for when connecting.
    unsafe {
        let buffer = (flow.library.dequeue)(stream);
        if buffer.is_null() {
            return;
        }
        let inner = &*(*buffer).buffer;
        if inner.datas_count != 0 && !(*inner.datas).data.is_null() {
            let data = &*inner.datas;
            let (chunk, room) = (&mut *data.chunk, data.max_size as usize / FRAME_BYTES);
            if flow.is_playback {
                let asked = usize::try_from((*buffer).requested).unwrap_or(0);
                let frames = if asked == 0 { room } else { room.min(asked) };
                let samples = std::slice::from_raw_parts_mut(data.data, frames * FRAME_BYTES);
                flow.pace.fill(&flow.ring, samples);
                (chunk.offset, chunk.stride) = (0, FRAME_BYTES as i32);
                chunk.size = (frames * FRAME_BYTES) as u32;
            } else {
                let start = (chunk.offset as usize).min(data.max_size as usize);
                let size = (chunk.size as usize).min(data.max_size as usize - start);
                flow.ring.write(std::slice::from_raw_parts(data.data.add(start), size));
            }
        }
        (flow.library.queue)(stream, buffer);
    }
}

static EVENTS: Events = Events {
    version: EVENTS_VERSION,
    before_process: [None; 7],
    process: Some(process),
    after_process: [None; 3],
};

/// 16-bit stereo at 48 kHz as PipeWire's own notation has it: an object of keys, each with a value that is
/// its size, its type and itself, filled up to eight bytes.
fn format() -> Vec<u32> {
    const ID: u32 = 3;
    const INT: u32 = 4;
    const ARRAY: u32 = 13;
    const OBJECT: u32 = 15;
    let mut words = vec![0, OBJECT, 0x4_0003, 3];
    let of_one =
        [(1, ID, 1), (2, ID, 1), (0x1_0001, ID, 0x103), (0x1_0003, INT, RATE as u32), (0x1_0004, INT, 2)];
    for (key, kind, value) in of_one {
        words.extend([key, 0, 4, kind, value, 0]);
    }
    // Front left and front right.
    words.extend([0x1_0005, 0, 16, ARRAY, 4, ID, 3, 4]);
    words[0] = (words.len() as u32 - 2) * 4;
    words
}

/// A machine's name in PipeWire's notation, which has its own quotes.
fn quoted(name: &str) -> String {
    name.chars().filter(|letter| !letter.is_control() && !matches!(letter, '"' | '\\')).collect()
}

/// One stream, stopped until it is needed.
pub(super) struct Line {
    flow: &'static Flow,
    main_loop: *mut Loop,
    is_active: bool,
}

// SAFETY: the loop's pointer is only used with the loop's own lock held, which PipeWire has for this.
unsafe impl Send for Line {}

impl Line {
    pub(super) fn ring(&self) -> &Ring {
        &self.flow.ring
    }

    pub(super) fn is_active(&self) -> bool {
        self.is_active
    }

    pub(super) fn set_active(&mut self, is_active: bool) {
        if self.is_active == is_active {
            return;
        }
        self.is_active = is_active;
        let library = &self.flow.library;
        // SAFETY: the loop and the stream live as long as the process, and the loop's lock is held.
        unsafe {
            (library.lock)(self.main_loop);
            (library.set_active)(self.flow.stream.load(Ordering::Acquire), is_active);
            if !is_active {
                self.flow.ring.skip(self.flow.ring.waiting());
            }
            (library.unlock)(self.main_loop);
        }
    }
}

pub(super) struct Lines {
    pub(super) speaker: Line,
    pub(super) microphone: Option<Line>,
}

/// Where its client looks for the user's PipeWire, the first of these that is set.
const FOLDER_VARIABLES: [&str; 2] = ["PIPEWIRE_RUNTIME_DIR", "XDG_RUNTIME_DIR"];
const SOCKET: &str = "pipewire-0";

/// The user's PipeWire, if there is one.
pub(super) fn socket() -> Option<PathBuf> {
    let set = |name| std::env::var_os(name).filter(|folder| !folder.is_empty());
    let folder = FOLDER_VARIABLES.into_iter().find_map(set)?;
    Some(Path::new(&folder).join(SOCKET)).filter(|socket| socket.exists())
}

/// Connects to the user's PipeWire. Only for a process that has no other thread yet. `sink` is a device to play on in place of the default one.
pub(super) fn connect(name: &str, sink: Option<&str>, has_microphone: bool) -> Result<Lines, String> {
    // SAFETY: no other thread is there to read the environment. The client then takes its settings from
    // where it is installed, and not from the user's folders, which the jail doesn't open to it.
    unsafe { std::env::set_var("PIPEWIRE_NO_CONFIG", "true") };
    let library = Arc::new(Library::load()?);
    // SAFETY: the library allows no arguments, and the loop's name ends in a zero.
    let main_loop = unsafe {
        (library.init)(ptr::null_mut(), ptr::null_mut());
        (library.loop_new)(c"guesthouse-sound".as_ptr(), ptr::null())
    };
    // SAFETY: the loop is checked first.
    if main_loop.is_null() || unsafe { (library.loop_start)(main_loop) } < 0 {
        return Err("PipeWire's loop did not start".to_owned());
    }
    let speaker = line(&library, main_loop, name, sink, true)?;
    let microphone = if has_microphone { Some(line(&library, main_loop, name, None, false)?) } else { None };
    Ok(Lines { speaker, microphone })
}

fn line(
    library: &Arc<Library>,
    main_loop: *mut Loop,
    name: &str,
    device: Option<&str>,
    is_playback: bool,
) -> Result<Line, String> {
    let name = quoted(name);
    let category = if is_playback { "Playback" } else { "Capture" };
    let target = device.map(|device| format!(" target.object = \"{}\"", quoted(device))).unwrap_or_default();
    let properties = format!(
        "{{ media.type = Audio media.category = {category} media.role = Game media.name = \"{name}\" \
         application.name = Guesthouse application.icon-name = guesthouse node.name = \"Guesthouse {name}\" \
         node.latency = {CYCLE}/{RATE}{target} }}"
    );
    let text = |text: String| CString::new(text).map_err(|_| "a name with a zero in it".to_owned());
    let (properties, title) = (text(properties)?, text(format!("Guesthouse {name}"))?);
    let flow: &'static Flow = Box::leak(Box::new(Flow {
        library: Arc::clone(library),
        stream: Default::default(),
        ring: Ring::new(),
        pace: Pace::default(),
        is_playback,
    }));
    let format = format();
    let mut formats = [format.as_ptr().cast::<c_void>()];
    // SAFETY: the loop's lock is held for all of it. The strings and the format outlive the calls, which copy
    // them, and the events and the flow live as long as the process.
    let connected = unsafe {
        (library.lock)(main_loop);
        let properties = (library.properties)(properties.as_ptr());
        let data = ptr::from_ref(flow).cast_mut().cast();
        let inner = (library.loop_inner)(main_loop);
        let stream = (library.stream_new)(inner, title.as_ptr(), properties, &raw const EVENTS, data);
        flow.stream.store(stream, Ordering::Release);
        let direction = if is_playback { OUTPUT } else { INPUT };
        let connected = !stream.is_null()
            && (library.connect)(stream, direction, ANY_NODE, FLAGS, formats.as_mut_ptr(), 1) >= 0;
        (library.unlock)(main_loop);
        connected
    };
    let until = Instant::now() + CONNECT_PATIENCE;
    while connected && Instant::now() < until {
        // SAFETY: the stream is there, and the loop's lock is held.
        let state = unsafe {
            (library.lock)(main_loop);
            let state = (library.state)(flow.stream.load(Ordering::Acquire), ptr::null_mut());
            (library.unlock)(main_loop);
            state
        };
        match state {
            FAILED => break,
            PAUSED.. => return Ok(Line { flow, main_loop, is_active: false }),
            _ => std::thread::sleep(Duration::from_millis(5)),
        }
    }
    Err("PipeWire can't be reached".to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_can_not_end_its_quotes() {
        assert_eq!(quoted("Office \"PC\"\\\n target = x"), "Office PC target = x");
    }
}
