//! The helper's constants, the cell, probe, pending and link types, and its fields.

use super::native::{Hwnd, Rect};
use crate::viewer::control_queue::ControlQueue;
use crate::viewer::package_id::IdentityState;
use std::collections::{HashMap, VecDeque};
use std::io::Write;
use std::net::{Ipv4Addr, Shutdown, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicIsize, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::Instant;

// ================================================================ Wire, files and timings
pub const PORT: u16 = 8769;
// The host's end of QEMU's private network. Only it is let in, as with the agent's and the files helper's ports: a program in the guest is not.
pub const HOST_ADDRESS: Ipv4Addr = Ipv4Addr::new(10, 0, 2, 2);
// connections still showing they have the key; a new one over this is closed
pub const UNAUTHENTICATED_MAX: i32 = 8;
pub const PROOF_WAIT_MS: u64 = 5000;
pub const PROOF_MAX_BYTES: usize = 256;
pub const LINE_MAX_BYTES: usize = 1 << 20;
pub const WRITE_TIMEOUT_MS: u64 = 5000;
// written by the stop script, so the layered style is undone first
pub const QUIT_FILE: &str = r"C:\ProgramData\Guesthouse\app-windows.quit";
pub const PROTOCOL_VERSION: i32 = 1;

// quit file, input desktop, dormant expiry; not a layout poll
pub const HEARTBEAT_MS: i64 = 250;
// the smallest window picture that gets a cell
pub const MIN_CELL_SIDE: i32 = 8;
// Clear pixels to the right of and below every cell. On a monitor whose scale is not a whole number the host's window can be
// a pixel larger than a cell whose size the guest chose (a menu, a dialog of a fixed size), and shows the pixel beyond it.
pub const CELL_GAP: i32 = 2;
pub const ALPHA_FOR_CURE: u8 = 254;
pub const SRCCOPY: u32 = 0x00CC_0020;
pub const CAPTUREBLT: u32 = 0x4000_0000;
pub const SHADOW_MAX_LUM: i32 = 90;
pub const STEP_LUM: i32 = 12;
pub const INSET_MAX: usize = 40;
// a popup whose picture over the overlay's dark is at least this bright is a light one (Back)
pub const LIGHT_MIN_LUM: i64 = 110;
pub const INSET_FIRST_MS: i64 = 60;
pub const INSET_RETRY_MS: i64 = 100;
pub const INSET_TRIES_MAX: i32 = 10;
// How long the host is not told of the windows after its link came up, a scale was set or a mode came (Held), and how long
// a program's start waits for the first of those (Launch).
pub const GREET_HOLD_MS: i64 = 400;
pub const GREET_MOST_MS: i64 = 3000;
pub const SCALE_SETTLE_MS: i64 = 500;
pub const SCALE_WATCH_MS: i64 = 2000;
pub const LAUNCH_WAIT_MS: i64 = 3500;
// how often a popup with nothing in it is looked at again (MeasureInsets)
pub const CLEAR_RETRY_MS: i64 = 250;
pub const CLEAR_RETRY_MAX_MS: i64 = 2000;
// how long a new connection of the host's is looked at before it takes the old one's place (Listen)
pub const GHOST_WAIT_MS: u64 = 100;
// how long a popup's second picture stays once its first has moved over its window (Preview)
pub const PREVIEW_HOLD_MS: i64 = 150;
pub const DEBOUNCE_MS: i64 = 30;
pub const TITLE_MS: i64 = 500;
pub const SCAN_MS: i64 = 1000;
pub const GRACE_MS: i64 = 2000;
pub const POPUP_GRACE_MS: i64 = 300;
pub const SETTLE_MS: i64 = 400;
pub const PENDING_STEP_MS: u32 = 40;
pub const RESTORE_RETRY_MS: i64 = 60;
pub const FOCUS_RETRY_MS: i64 = 100;
pub const FOCUS_SETTLE_MS: i64 = 80;
pub const MINIMIZE_WAIT_MS: i64 = 1500;
pub const RESTORE_WAIT_MS: i64 = 3000;
pub const FOCUS_WAIT_MS: i64 = 800;
pub const RESIZE_WAIT_MS: i64 = 1000;
// A window that is put back more often than this in a row, and keeps leaving, is left alone for a while.
pub const PARK_TRIES_MAX: i32 = 6;
pub const PARK_BACKOFF_MS: i64 = 3000;
pub const PARK_SETTLE_MS: i64 = 120;
pub const SIDE_LINKS_MAX: i32 = 4;

// Windows that are never app windows. Exact class names.
pub const ALWAYS_SKIP: [&str; 13] = [
    "Progman",
    "WorkerW",
    "Shell_TrayWnd",
    "Shell_SecondaryTrayWnd",
    "SysShadow",
    "PseudoConsoleWindow",
    "DummyDWMListenerWindow",
    "MSCTFIME UI",
    "IME",
    "Default IME",
    "NotifyIconOverflowWindow",
    "TopLevelWindowForOverflowXamlIsland",
    "XamlExplorerHostIslandWindow",
];

// Menus, tips and drop-downs. Matched as substrings, since WinForms adds suffixes (WindowsForms10.tooltips_class32.app.0.xxx).
pub const POPUP_CLASS_PARTS: [&str; 6] = [
    "#32768",
    "tooltips_class32",
    "ComboLBox",
    "Xaml_WindowedPopupClass",
    "PopupWindowSiteBridge",
    "DropDown",
];

/// Milliseconds since the helper started.
pub fn now() -> i64 {
    static CLOCK: OnceLock<Instant> = OnceLock::new();
    CLOCK.get_or_init(Instant::now).elapsed().as_millis() as i64
}

// ================================================================ State
#[derive(Default, Clone, Debug)]
pub struct Cell {
    pub src: Hwnd,
    pub thumb: isize,
    // where the window was before the helper first moved it
    pub has_orig: bool,
    pub orig_l: i32,
    pub orig_t: i32,
    // creation order, never changes; placement order and tie-break
    pub order: i32,
    // starts as Order; a focus raises it, to break ties in the stacking order
    pub stamp: i32,
    pub pid: u32,
    pub exe: String,
    pub cls: String,
    pub title: String,
    // which program the window is of (see Identify)
    pub app: String,
    pub name: String,
    pub exe_path: String,
    // the process that is the program: the frame host's CoreWindow's for a Store app
    pub app_pid: u32,
    pub id_tries: i32,
    pub id_settled: bool,
    pub id_state: IdentityState,
    pub style: i64,
    pub ex_style: i64,
    // direct owner window (0 = none)
    pub owner: Hwnd,
    pub popup: bool,
    pub full_screen: bool,
    // an unowned tool window taken as a popup: only a window of its own program takes it
    pub stray: bool,
    // for popups: nearest owner, else the window it sits over (0 = none)
    pub parent: Hwnd,
    // for windows: the nearest owner that is an app window here (a dialog's program window)
    pub owner_cell: Hwnd,
    // popup frame origin minus parent frame origin
    pub has_rel: bool,
    pub rel_x: i32,
    pub rel_y: i32,
    // qualifies right now (has a thumbnail)
    pub active: bool,
    pub dormant_at: i64,
    pub iconic: bool,
    pub cloaked: bool,
    pub fg: bool,
    // 1 = top of the z-order
    pub z: i32,
    // size of the window's picture (what DWM thumbnails)
    pub src_w: i32,
    pub src_h: i32,
    // size of the cell as shown (never more than the source)
    pub cell_w: i32,
    pub cell_h: i32,
    // top-left of the cell inside the overlay
    pub x: i32,
    pub y: i32,
    // Hidden: an overflow cell lies over it
    pub placed: bool,
    pub overflow: bool,
    pub hidden: bool,
    // a popup shown where it really is, over its parked window, as no free spot was left
    pub on_site: bool,
    // for one on site: how far that window's cell lies from the window
    pub site_dx: i32,
    pub site_dy: i32,
    // and which window that is
    pub site_under: Hwnd,
    // when to move a cell that outgrew its slot (0 = not pending)
    pub move_at: i64,
    // last known real rectangles (screen coordinates)
    pub frame: Rect,
    pub win: Rect,
    pub cured: bool,
    pub cure_tries: i32,
    // when the helper first saw it, and whether it has had a place since
    pub born_at: i64,
    pub ever_placed: bool,
    // Its first layout, and the size it is watched at until then (Still).
    pub told_at: Option<i64>,
    pub still_w: i32,
    pub still_h: i32,
    pub still_at: i64,
    // its outer size before the screen changed, owed back to it (NoteSizes); 0 when none is
    pub away_w: i32,
    pub away_h: i32,
    // until when it is waited for (PutSizesBack)
    pub away_until: i64,
    // Windows' scale when it had that size
    pub away_percent: i32,
    // the screen it was seen to cover and when, and whether it grew along with the screen (FollowsScreen)
    pub cover_w: i32,
    pub cover_h: i32,
    pub cover_at: i64,
    pub follows: bool,
    // how often it was maximized in the guest and handed to the host for that (Unzoom)
    pub maximized: i32,
    // HeldZoomed: maximized at a cell's size (HoldZoomed); WasZoomed: maximized when the helper took it out of that, to be put back at the end
    pub was_zoomed: bool,
    pub held_zoomed: bool,
    pub unzoom_tries: i32,
    pub unzoom_at: i64,
    pub name_dirty: bool,
    pub loc_dirty: bool,
    pub thumb_dirty: bool,
    pub title_at: i64,
    // what Windows says of the title bar; 0 when it cannot be known
    pub caption_h: i32,
    pub buttons_w: i32,
    pub park_tries: i32,
    // Earliest time to check a posted move or retry after a refusal.
    pub park_after: i64,
    // A popup's window has an invisible margin around the menu for its shadow, which DWM thumbnails as a dark band.
    // The insets say how much of each side is shadow; the cell and the frame we report are the menu alone.
    pub in_l: i32,
    pub in_t: i32,
    pub in_r: i32,
    pub in_b: i32,
    pub in_done: bool,
    pub in_at: i64,
    pub in_tries: i32,
    pub clear_wait: i64,
    // the margins read last time, to be read again before they count
    pub have_cand: bool,
    pub cand_l: i32,
    pub cand_t: i32,
    pub cand_r: i32,
    pub cand_b: i32,
    // a popup's second picture, over its window, while its margins are measured in a spot of its own, and until when it stays after
    pub pre: isize,
    pub pre_until: i64,
    // a popup that reads light, and what the overlay has painted white beneath it (Back)
    pub light: bool,
    pub backed: Rect,
    // its corners were asked to be square (Square)
    pub squared: bool,
}

impl Cell {
    pub fn shown(&self) -> bool {
        self.active && self.placed && !self.iconic && !self.hidden
    }

    pub fn picture_size(&self) -> (i32, i32) {
        (
            self.cell_w.min(self.src_w - self.in_l - self.in_r),
            self.cell_h.min(self.src_h - self.in_t - self.in_b),
        )
    }
}

pub struct Probe {
    pub h: Hwnd,
    pub owner: Hwnd,
    pub pid: u32,
    pub cls: String,
    pub style: i64,
    pub ex: i64,
    pub popup: bool,
    pub full_screen: bool,
    pub stray: bool,
    pub iconic: bool,
    pub frame: Rect,
}

/// The cells by window, enumerated in the order .NET's Dictionary enumerates them: in the order they
/// came, with the place of a removed one taken by the next to come (the last removed first). Several
/// passes take the first of equals in that order, so it is kept.
#[derive(Default)]
pub struct Cells {
    slots: Vec<Option<Cell>>,
    free: Vec<usize>,
    index: HashMap<Hwnd, usize>,
}

impl Cells {
    pub fn get(&self, h: Hwnd) -> Option<&Cell> {
        self.index.get(&h).and_then(|&at| self.slots[at].as_ref())
    }

    pub fn get_mut(&mut self, h: Hwnd) -> Option<&mut Cell> {
        self.index.get(&h).and_then(|&at| self.slots[at].as_mut())
    }

    pub fn contains(&self, h: Hwnd) -> bool {
        self.index.contains_key(&h)
    }

    pub fn insert(&mut self, cell: Cell) {
        let h = cell.src;
        if let Some(&at) = self.index.get(&h) {
            self.slots[at] = Some(cell);
            return;
        }
        let at = match self.free.pop() {
            Some(at) => {
                self.slots[at] = Some(cell);
                at
            }
            None => {
                self.slots.push(Some(cell));
                self.slots.len() - 1
            }
        };
        self.index.insert(h, at);
    }

    pub fn remove(&mut self, h: Hwnd) -> Option<Cell> {
        let at = self.index.remove(&h)?;
        self.free.push(at);
        self.slots[at].take()
    }

    pub fn values(&self) -> impl Iterator<Item = &Cell> {
        self.slots.iter().flatten()
    }

    pub fn values_mut(&mut self) -> impl Iterator<Item = &mut Cell> {
        self.slots.iter_mut().flatten()
    }

    /// The windows in enumeration order, for a pass that changes cells as it goes.
    pub fn keys(&self) -> Vec<Hwnd> {
        self.values().map(|cell| cell.src).collect()
    }
}

impl std::ops::Index<Hwnd> for Cells {
    type Output = Cell;
    fn index(&self, h: Hwnd) -> &Cell {
        self.get(h).expect("a cell of the helper's")
    }
}

impl std::ops::IndexMut<Hwnd> for Cells {
    fn index_mut(&mut self, h: Hwnd) -> &mut Cell {
        self.get_mut(h).expect("a cell of the helper's")
    }
}

#[derive(Default)]
struct Outbox {
    lines: VecDeque<String>,
    // only the newest layout matters, the ones it replaced are not sent
    latest_layout: Option<String>,
    closed: bool,
}

pub enum Output {
    Tcp(TcpStream),
    Serial(super::serial::Port),
}

// The host's connection. The UI thread only puts lines in; the writer thread sends them, so a host that stops reading cannot stop the parking.
pub struct Link {
    stream: Output,
    gate: Mutex<Outbox>,
    wake: Condvar,
    // a short look or job beside the host's driving connection: never the current link
    pub side: bool,
    // it has been told hello: nothing is sent on it before (Greet)
    greeted: AtomicBool,
}

impl Link {
    pub fn new(stream: Output, side: bool) -> Link {
        Link {
            stream,
            gate: Mutex::new(Outbox::default()),
            wake: Condvar::new(),
            side,
            greeted: AtomicBool::new(false),
        }
    }

    fn outbox(&self) -> MutexGuard<'_, Outbox> {
        self.gate.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn send(&self, line: String) {
        self.outbox().lines.push_back(line);
        self.wake.notify_all();
    }

    pub fn send_layout(&self, line: String) {
        self.outbox().latest_layout = Some(line);
        self.wake.notify_all();
    }

    pub fn greeted(&self) -> bool {
        self.greeted.load(Ordering::SeqCst)
    }

    pub fn set_greeted(&self) {
        self.greeted.store(true, Ordering::SeqCst);
    }

    pub fn is_closed(&self) -> bool {
        self.outbox().closed
    }

    pub fn close(&self) {
        self.outbox().closed = true;
        self.wake.notify_all();
        match &self.stream {
            Output::Tcp(stream) => {
                let _ = stream.shutdown(Shutdown::Both);
            }
            Output::Serial(port) => port.cancel(),
        }
    }

    pub fn write_loop(&self) {
        loop {
            let next = {
                let mut outbox = self.outbox();
                while !outbox.closed && outbox.lines.is_empty() && outbox.latest_layout.is_none() {
                    outbox = self.wake.wait(outbox).unwrap_or_else(PoisonError::into_inner);
                }
                if outbox.closed {
                    return;
                }
                match outbox.lines.pop_front() {
                    Some(line) => line,
                    None => outbox.latest_layout.take().unwrap_or_default(),
                }
            };
            let result = match &self.stream {
                Output::Tcp(stream) => {
                    let mut writer = stream;
                    writer.write_all(format!("{next}\n").as_bytes())
                }
                Output::Serial(port) => port.line(&next),
            };
            if result.is_err() {
                self.close();
                return;
            }
        }
    }
}

/// What the connection threads and the UI thread share: the current link and how many side links
/// there are (the C#'s linkGate), and what a thread hands the UI thread to do.
pub struct Shared {
    pub key: String,
    pub links: Mutex<Links>,
    // from the host's "can": it maximizes its own window when one is maximized here (Unzoom)
    pub host_maximizes: AtomicBool,
    pub unauthenticated: AtomicI32,
    // the overlay, to which work for the UI thread is posted
    pub window: AtomicIsize,
    pub jobs: Mutex<Option<Sender<Job>>>,
}

#[derive(Default)]
pub struct Links {
    // the host's connection; a newer one replaces it
    pub current: Option<Arc<Link>>,
    pub side_links: i32,
}

impl Shared {
    pub fn links(&self) -> MutexGuard<'_, Links> {
        self.links.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Work a thread hands the UI thread (BeginInvoke).
pub type Job = Box<dyn FnOnce(&mut Helper) + Send>;

/// A program's start that waits for the host's scale (Launch).
pub struct LaunchJob {
    pub link: Arc<Link>,
    pub n: i64,
    pub path: String,
    pub args: String,
}

/// The helper: what the C# class AppWindows held, the overlay's handle in place of the form.
pub struct Helper {
    pub hwnd: Hwnd,
    pub shared: Arc<Shared>,
    pub cells: Cells,
    pub hooks: Vec<isize>,
    pub work_enabled: bool,
    pub pending_enabled: bool,
    pub my_pid: u32,
    pub exe_names: HashMap<u32, String>,
    pub exe_names_at: i64,
    pub pending: ControlQueue<Arc<Link>>,
    pub session: String,
    // The TCP host can grow the desktop to fit a new window.
    pub screen_grows: bool,
    // virtual screen origin and size = overlay
    pub vx: i32,
    pub vy: i32,
    pub ov_w: i32,
    pub ov_h: i32,
    // where cells are packed, inside the overlay: the screen less the taskbar
    pub pack_l: i32,
    pub pack_t: i32,
    pub pack_r: i32,
    pub pack_b: i32,
    pub order_counter: i32,
    pub seq: i32,
    pub work_due: i64,
    pub last_top: i64,
    pub last_scan: i64,
    pub scan_due: bool,
    pub shut_down: bool,
    pub quitting: bool,
    pub last_core: String,
    pub last_layout: String,
    // see Held, and Launch
    pub hold_until: i64,
    pub greet_at: i64,
    pub scale_watch_until: i64,
    pub launch_by: i64,
    pub greeting: bool,
    pub held_back: bool,
    pub scale_settled: bool,
    pub waiting_launches: Vec<LaunchJob>,
    pub desktop_kind: &'static str,
    pub session_locked: bool,
    // see PackAgain
    pub packed_again_for: String,
    // the display's: see display.rs
    pub screen_monitor: Option<String>,
    pub away_since: i64,
    pub taken_shape: Option<String>,
    pub read_percent: i32,
    pub sizes_wait_since: i64,
    pub sizes_guard_until: i64,
    pub seen_w: i32,
    pub seen_h: i32,
    pub seen_work: Rect,
    pub original_percent: i32,
    pub original_steps: HashMap<String, i32>,
    pub scale_taken: bool,
    pub wanted_percent: i32,
    pub floor_w: i32,
    pub floor_h: i32,
    pub ceil_w: i32,
    pub ceil_h: i32,
    pub last_display: String,
    pub strayed_at: i64,
    // the apps': see apps.rs
    pub program_names: HashMap<String, String>,
}

impl Helper {
    pub fn new(shared: Arc<Shared>, session: String, my_pid: u32) -> Helper {
        Helper {
            hwnd: 0,
            shared,
            cells: Cells::default(),
            hooks: Vec::new(),
            work_enabled: false,
            pending_enabled: false,
            my_pid,
            exe_names: HashMap::new(),
            exe_names_at: 0,
            pending: ControlQueue::default(),
            session,
            screen_grows: true,
            vx: 0,
            vy: 0,
            ov_w: 0,
            ov_h: 0,
            pack_l: 0,
            pack_t: 0,
            pack_r: 0,
            pack_b: 0,
            order_counter: 0,
            seq: 0,
            work_due: 0,
            last_top: 0,
            last_scan: 0,
            scan_due: true,
            shut_down: false,
            quitting: false,
            last_core: String::new(),
            last_layout: String::new(),
            hold_until: 0,
            greet_at: 0,
            scale_watch_until: 0,
            launch_by: 0,
            greeting: false,
            held_back: false,
            scale_settled: false,
            waiting_launches: Vec::new(),
            desktop_kind: "normal",
            session_locked: false,
            packed_again_for: String::new(),
            screen_monitor: None,
            away_since: -1,
            taken_shape: None,
            read_percent: 0,
            sizes_wait_since: -1,
            sizes_guard_until: 0,
            seen_w: 0,
            seen_h: 0,
            seen_work: Rect::default(),
            original_percent: 0,
            original_steps: HashMap::new(),
            scale_taken: false,
            wanted_percent: 0,
            floor_w: 0,
            floor_h: 0,
            ceil_w: 0,
            ceil_h: 0,
            last_display: String::new(),
            strayed_at: -1,
            program_names: HashMap::new(),
        }
    }

    pub fn current(&self) -> Option<Arc<Link>> {
        self.shared.links().current.clone()
    }

    pub fn host_maximizes(&self) -> bool {
        self.shared.host_maximizes.load(Ordering::SeqCst)
    }
}
