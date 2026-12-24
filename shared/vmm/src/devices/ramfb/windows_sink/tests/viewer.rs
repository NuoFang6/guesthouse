// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! A viewer without a window. It goes by the rules of the real one, which are `GuestView`'s, and opens what it
//! gets with Direct3D 11 as that does. Then it looks at the pixels.

use std::ffi::{OsStr, c_void};
use std::fs::File;
use std::io::{BufRead, BufReader, Lines, Read, Write};
use std::mem::transmute;
use std::os::windows::io::AsRawHandle;
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::ptr::{null, null_mut};
use std::thread;
use std::time::{Duration, Instant};

use guesthouse_frames_core::guest_view::{Change, CursorPicture, GuestView};
use guesthouse_frames_core::wire::Reassembly;
use guesthouse_frames_core::{Format, Frame};
use guesthouse_gpupv::late::function;
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE, D3D_DRIVER_TYPE_UNKNOWN, D3D_FEATURE_LEVEL};
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::IDXGIAdapter1;
use windows::Win32::System::Memory::{FILE_MAP_READ, MapViewOfFile};
use windows::core::{HRESULT, Interface, s, w};
use windows_sys::Wdk::Foundation::{NtQueryObject, ObjectBasicInformation};
use windows_sys::Win32::Foundation::GetHandleInformation;
use windows_sys::Win32::System::Pipes::PeekNamedPipe;

use super::super::super::gpu::Direct3D;
use super::super::super::test_card;
use super::memory::Window;
use super::*;
use crate::os::pipe_tests::Client;

pub(crate) const LIMIT: Duration = Duration::from_secs(30);
const PIPE: &str = "GUESTHOUSE_TEST_FRAME_PIPE";
const GONE: &str = "gone";
const NOTHING: &str = "nothing";

/// A picture as a viewer sees it, with its rows one after the other.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct Seen {
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) pixels: Vec<u32>,
}

impl Seen {
    /// What stands for it between two processes.
    pub(crate) fn text(&self) -> String {
        let mut hash = 0xcbf2_9ce4_8422_2325_u64;
        for pixel in &self.pixels {
            hash = (hash ^ u64::from(*pixel)).wrapping_mul(0x0000_0100_0000_01b3).rotate_left(23);
        }
        format!("{}x{} {hash:016x}", self.width, self.height)
    }

    /// As a file that every program for pictures opens.
    pub(crate) fn bitmap(&self) -> Vec<u8> {
        let size = 54 + self.pixels.len() as u32 * 4;
        let mut file = b"BM".to_vec();
        file.extend([size, 0, 54, 40, self.width].iter().flat_map(|n| n.to_le_bytes()));
        // From the top to the bottom, one plane of 32 bits.
        file.extend((-(self.height as i32)).to_le_bytes());
        file.extend([1u16, 32].iter().flat_map(|n| n.to_le_bytes()));
        file.extend([0; 24]);
        file.extend(self.pixels.iter().flat_map(|pixel| pixel.to_le_bytes()));
        file
    }
}

pub(crate) struct Card(ID3D11Device1, ID3D11DeviceContext);

type CreateDevice = unsafe extern "system" fn(
    adapter: *mut c_void,
    kind: D3D_DRIVER_TYPE,
    software: *mut c_void,
    flags: D3D11_CREATE_DEVICE_FLAG,
    levels: *const D3D_FEATURE_LEVEL,
    count: u32,
    sdk: u32,
    device: *mut Option<ID3D11Device>,
    level: *mut D3D_FEATURE_LEVEL,
    context: *mut Option<ID3D11DeviceContext>,
) -> HRESULT;

impl Card {
    /// As in the VMM, Direct3D is only loaded here. The other tests of this program confine themselves, which
    /// one that is linked to it can't do whole.
    pub(crate) fn on(adapter: &IDXGIAdapter1) -> Self {
        test_card::check(adapter).unwrap();
        let (mut device, mut context) = (None, None);
        let (kind, flags) = (D3D_DRIVER_TYPE_UNKNOWN, D3D11_CREATE_DEVICE_BGRA_SUPPORT);
        let (none, sdk) = (null_mut(), D3D11_SDK_VERSION);
        // SAFETY: the function is of this type in Windows' SDK. Places for both, and no memory of ours besides.
        unsafe {
            let create = function(w!("d3d11.dll"), s!("D3D11CreateDevice")).unwrap();
            let create: CreateDevice = transmute(create);
            let to = (&raw mut device, &raw mut context);
            create(adapter.as_raw(), kind, none, flags, null(), 0, sdk, to.0, null_mut(), to.1).unwrap();
        }
        Self(device.unwrap().cast().unwrap(), context.unwrap())
    }

    /// The first of those with the most memory, as the real viewer and the VMM both choose. Windows may name
    /// one card twice, and the two can't open each other's textures.
    fn largest() -> Self {
        Self::on(&Direct3D.list().unwrap()[0].1)
    }

    /// The first other one that can open this, by its name, as the real viewer finds it.
    fn opening(handle: u64) -> Self {
        let cards = Direct3D.list().unwrap();
        let others = cards.iter().filter(|(name, _)| *name != cards[0].0);
        others.map(|(_, card)| Self::on(card)).find(|card| card.try_open(handle).is_ok()).unwrap()
    }

    fn try_open(&self, handle: u64) -> windows::core::Result<ID3D11Texture2D> {
        // SAFETY: Windows checks the handle.
        unsafe { self.0.OpenSharedResource1(HANDLE(handle as _)) }
    }

    pub(crate) fn open(&self, handle: u64) -> ID3D11Texture2D {
        self.try_open(handle).unwrap()
    }

    pub(crate) fn look(&self, texture: &ID3D11Texture2D) -> Seen {
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        let mut copy = None;
        // SAFETY: a copy in memory with these many rows, each `RowPitch` bytes long, until it is unmapped.
        unsafe {
            texture.GetDesc(&mut desc);
            let to = D3D11_TEXTURE2D_DESC {
                Usage: D3D11_USAGE_STAGING,
                BindFlags: 0,
                CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                MiscFlags: 0,
                ..desc
            };
            self.0.CreateTexture2D(&to, None, Some(&mut copy)).unwrap();
            let copy = copy.unwrap();
            self.1.CopyResource(&copy, texture);
            let mut there = D3D11_MAPPED_SUBRESOURCE::default();
            self.1.Map(&copy, 0, D3D11_MAP_READ, 0, Some(&mut there)).unwrap();
            let mut pixels = Vec::new();
            for row in 0..desc.Height as usize {
                let first = there.pData.cast::<u8>().add(row * there.RowPitch as usize).cast::<u32>();
                pixels.extend_from_slice(std::slice::from_raw_parts(first, desc.Width as usize));
            }
            self.1.Unmap(&copy, 0);
            Seen { width: desc.Width, height: desc.Height, pixels }
        }
    }
}

pub(crate) struct Viewer {
    pipe: File,
    incoming: Reassembly,
    pub(crate) view: GuestView,
    /// Once there is something to open.
    card: Option<Card>,
    pub(crate) handles: Vec<u64>,
    textures: Vec<ID3D11Texture2D>,
    /// Where the pictures are if they are no textures.
    pub(crate) memory: Option<Window>,
    /// On its screen, so to say.
    current: Option<Frame>,
    /// What that shows.
    seen: Option<Seen>,
}

impl Viewer {
    pub(crate) fn connect(name: &OsStr) -> Self {
        let formats = [DRM_FORMAT_XRGB8888, DRM_FORMAT_ARGB8888].map(|fourcc| Format { fourcc, modifier: 0 });
        Self::with_formats(name, &formats)
    }

    pub(crate) fn with_formats(name: &OsStr, formats: &[Format]) -> Self {
        let mut viewer = Self {
            pipe: Client::connect(name).pipe,
            incoming: Reassembly::default(),
            view: GuestView::new(formats.to_vec(), 60_000, None),
            card: None,
            handles: Vec::new(),
            textures: Vec::new(),
            memory: None,
            current: None,
            seen: None,
        };
        viewer.answer();
        viewer
    }

    /// One that was given the memory with the pictures.
    pub(crate) fn connect_with(name: &OsStr, memory: Window) -> Self {
        Self { memory: Some(memory), ..Self::connect(name) }
    }

    /// What is on its screen, and where in the memory that is.
    pub(crate) fn shown_from_memory(&self) -> Option<(Seen, u64, Frame)> {
        let frame = self.current?;
        Some((self.seen.clone()?, self.handles[frame.slot as usize], frame))
    }

    pub(crate) fn answer(&mut self) {
        for packet in self.view.outgoing() {
            self.pipe.write_all(&packet.encode()).unwrap();
        }
    }

    /// Take in what there is to read, or say why there is nothing.
    fn read(&mut self, until: Instant) -> Result<(), &'static str> {
        loop {
            let mut there = 0;
            let pipe = self.pipe.as_raw_handle().cast();
            // SAFETY: our own pipe, and a place for the count. Nothing else is asked for.
            if unsafe { PeekNamedPipe(pipe, null_mut(), 0, null_mut(), &raw mut there, null_mut()) } == 0 {
                return Err(GONE);
            }
            if there > 0 {
                let mut bytes = vec![0; there as usize];
                self.pipe.read_exact(&mut bytes).unwrap();
                self.incoming.feed(&bytes);
                return Ok(());
            }
            if Instant::now() >= until {
                return Err(NOTHING);
            }
            thread::sleep(Duration::from_millis(1));
        }
    }

    /// Wait for the next frame, and take in all else that comes before it.
    pub(crate) fn wait(&mut self, limit: Duration) -> Result<Frame, &'static str> {
        let until = Instant::now() + limit;
        loop {
            let Some(packet) = self.incoming.take().unwrap() else {
                self.read(until)?;
                continue;
            };
            match self.view.take(packet).unwrap() {
                Change::Buffers { handles, .. } => {
                    if self.memory.is_none() {
                        let mut card = self.card.take().unwrap_or_else(Card::largest);
                        // It changes its card only while it holds nothing of the last one.
                        if self.current.is_none() && card.try_open(handles[0]).is_err() {
                            card = Card::opening(handles[0]);
                        }
                        self.textures = handles.iter().map(|&handle| card.open(handle)).collect();
                        self.card = Some(card);
                    }
                    self.handles = handles;
                    if let Some(old) = self.current.take() {
                        self.view.shown(old);
                    }
                    self.answer();
                }
                Change::Frame => return Ok(self.view.next_frame().unwrap()),
                change => assert_eq!(change, Change::Nothing),
            }
        }
    }

    /// Wait for the guest's pointer, and let the pictures go by that come before it.
    pub(crate) fn pointer(&mut self, limit: Duration) -> Result<CursorPicture, &'static str> {
        let until = Instant::now() + limit;
        loop {
            let Some(packet) = self.incoming.take().unwrap() else {
                self.read(until)?;
                continue;
            };
            match self.view.take(packet).unwrap() {
                Change::Cursor(pointer) => return Ok(pointer),
                Change::Frame => {
                    let frame = self.view.next_frame().unwrap();
                    self.view.shown(frame);
                    self.answer();
                }
                change => assert_eq!(change, Change::Nothing),
            }
        }
    }

    /// Show the next picture in the place of this one.
    pub(crate) fn show_within(&mut self, limit: Duration) -> Result<&Seen, &'static str> {
        let frame = self.wait(limit)?;
        let slot = frame.slot as usize;
        let seen = match &self.memory {
            Some(memory) => memory.look(self.handles[slot], &frame.descriptor),
            None => self.card.as_ref().unwrap().look(&self.textures[slot]),
        };
        assert_eq!((seen.width, seen.height), (frame.descriptor.width, frame.descriptor.height));
        if let Some(old) = self.current.replace(frame) {
            self.view.shown(old);
        }
        self.answer();
        Ok(self.seen.insert(seen))
    }

    pub(crate) fn show(&mut self) -> Seen {
        self.show_within(LIMIT).unwrap().clone()
    }

    /// The rights that its handles have.
    fn rights(&self) -> Vec<u32> {
        let rights = self.handles.iter().map(|&handle| {
            // `PUBLIC_OBJECT_BASIC_INFORMATION`, which has the rights granted in its second word.
            let mut info = [0u32; 14];
            let size = size_of_val(&info) as u32;
            // SAFETY: `info` is what this class of information is written to, and Windows checks the handle.
            let rc = unsafe {
                let to = (&raw mut info).cast();
                NtQueryObject(handle as _, ObjectBasicInformation, to, size, null_mut())
            };
            assert!(rc >= 0, "{rc:#x}");
            info[1]
        });
        rights.collect()
    }

    /// Whether any of what it was given can be mapped, as RAM can.
    fn has_memory(&self) -> bool {
        self.handles.iter().any(|&handle| {
            // SAFETY: a view of all of it, if it is a section at all, which nothing is done with.
            let view = unsafe { MapViewOfFile(HANDLE(handle as _), FILE_MAP_READ, 0, 0, 0) };
            !view.Value.is_null()
        })
    }
}

/// Not a test of its own: the process that [`OtherProcess`] starts.
#[test]
#[ignore = "a viewer for other tests, which start it"]
fn a_viewer_in_a_process_of_its_own() {
    let Some(name) = std::env::var_os(PIPE) else { return };
    thread::spawn(|| {
        thread::sleep(3 * LIMIT);
        std::process::exit(3);
    });
    let mut viewer = Viewer::connect(&name);
    for line in std::io::stdin().lines() {
        let line = line.unwrap();
        match line.split_once(' ').unwrap_or((&line, "")) {
            ("show", _) => {
                println!("> {}", viewer.show_within(LIMIT).map_or_else(str::to_string, Seen::text))
            }
            // The last picture, once there was no other for so long.
            ("rest", millis) => {
                let limit = Duration::from_millis(millis.parse().unwrap());
                while viewer.show_within(limit).is_ok() {}
                println!("> {}", viewer.seen.as_ref().map_or(NOTHING.to_string(), Seen::text));
            }
            ("keep", path) => {
                std::fs::write(path, viewer.seen.as_ref().unwrap().bitmap()).unwrap();
                println!("> kept");
            }
            ("empty", _) => {
                let seen = viewer.seen.as_ref();
                println!(
                    "> {}",
                    seen.is_none_or(|seen| seen.pixels.iter().all(|pixel| *pixel == seen.pixels[0]))
                );
            }
            ("memory", _) => println!("> {}", viewer.has_memory()),
            ("rights", _) => println!("> {:?}", viewer.rights()),
            // Whether a handle by this number is open.
            ("open", handle) => {
                let mut flags = 0;
                // SAFETY: a place for the answer, and Windows checks the handle.
                let ok =
                    unsafe { GetHandleInformation(handle.parse::<usize>().unwrap() as _, &raw mut flags) };
                println!("> {}", ok != 0);
            }
            other => panic!("{other:?}"),
        }
    }
    for handle in viewer.handles {
        // SAFETY: put here for us, and used no more.
        unsafe { CloseHandle(HANDLE(handle as _)) }.unwrap();
    }
}

/// A viewer that is another process, as the real one is.
pub(crate) struct OtherProcess {
    child: Child,
    say: ChildStdin,
    hear: Lines<BufReader<ChildStdout>>,
}

// The other process is this very program.
#[allow(clippy::disallowed_methods)]
impl OtherProcess {
    pub(crate) fn start(name: &OsStr) -> Self {
        let test = concat!(module_path!(), "::a_viewer_in_a_process_of_its_own");
        let test = test.split_once("::").unwrap().1;
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", test, "--ignored", "--nocapture", "--test-threads=1"])
            .env(PIPE, name)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let (say, hear) = (child.stdin.take().unwrap(), child.stdout.take().unwrap());
        Self { child, say, hear: BufReader::new(hear).lines() }
    }

    pub(crate) fn ask(&mut self, what: &str) -> String {
        writeln!(self.say, "{what}").unwrap();
        loop {
            let line = self.hear.next().expect("the viewer ended").unwrap();
            // The test harness says something of its own too, partly on the same line.
            if let Some((_, answer)) = line.split_once("> ") {
                return answer.to_string();
            }
        }
    }

    /// The picture that stays for `rest`.
    pub(crate) fn last_for(&mut self, rest: Duration) -> String {
        self.ask(&format!("rest {}", rest.as_millis()))
    }

    /// The picture other than `before` that stays for `rest`, however long the guest takes to draw it. An empty
    /// screen is none, as it may be that for long before something is drawn there.
    pub(crate) fn next_for(&mut self, before: &str, rest: Duration) -> String {
        let started = Instant::now();
        loop {
            let seen = self.last_for(rest);
            if seen != before && self.ask("empty") == "false" {
                return seen;
            }
            assert!(started.elapsed() < LIMIT, "nothing but {before}");
        }
    }

    /// Have it show pictures until this one comes. Others are what the guest had drawn of it so far.
    pub(crate) fn wait_for(&mut self, wanted: &Seen) {
        let started = Instant::now();
        let wanted = wanted.text();
        loop {
            let seen = self.ask("show");
            if seen == wanted {
                return;
            }
            assert!(seen != "gone" && started.elapsed() < LIMIT, "{seen} and not {wanted}");
        }
    }
}

/// It doesn't get to say goodbye, like one that crashes.
impl Drop for OtherProcess {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
