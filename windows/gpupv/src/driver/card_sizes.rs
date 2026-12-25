//! Whether [`Asking`] finds out how long memory is that Direct3D made. A program of a guest gets as much shown as it says.
//!
//! In a usual run of the tests Windows' own renderer has the memory. With `GUESTHOUSE_GPU_CARD=nvidia` it's the PC's own
//! card, `GUESTHOUSE_GPU_STEP` is `sizes`, and `GUESTHOUSE_GPU_LOG` names a file that isn't there yet.
//! Each line is on the disk before what it announces is done. Nothing is drawn, and there is no queue of ours but the
//! one for paging. The driver may have work of its own when it starts, and Windows clears new memory.

use std::fmt::Display;
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::os::windows::io::{FromRawHandle, OwnedHandle};
use std::path::Path;

use guesthouse_messages::address::PAGE_SIZE;
use guesthouse_surface_data_core::nvidia;
use windows::Win32::Foundation::{GENERIC_ALL, LUID as Number};
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_UNKNOWN;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::{
    DXGI_ADAPTER_FLAG_SOFTWARE, DXGI_SHARED_RESOURCE_READ, DXGI_SHARED_RESOURCE_WRITE, IDXGIAdapter1,
    IDXGIFactory4, IDXGIResource1,
};
use windows::core::{Interface, PCWSTR};

use super::software::software;
use super::*;
use crate::picture::alone::warp;
use crate::picture::describe::layout_in_words;
use crate::pipe::Kernel;
use crate::program::sizes::Asking;
use crate::{Vendor, Which, late, process};

const KIB: u64 = 1 << 10;
/// More than any of the pieces has, and it's all that the test asks for at once.
const MOST: u64 = 64 << 20;

/// What Direct3D is asked for. All of it can be shared, as only that can be opened by another device.
#[derive(Debug, Clone, Copy)]
enum Piece {
    /// Direct3D 12, in the card's own memory.
    Buffer(u64),
    Texture(u32, u32),
    /// A texture in memory that another card could use too, which is the PC's. Its rows lie one after the other.
    AcrossTexture(u32, u32),
    /// Direct3D 11, as the guest's desktop has its windows.
    Window(u32, u32),
}

const PIECES: [Piece; 15] = [
    Piece::Buffer(4 * KIB),
    Piece::Buffer(64 * KIB),
    Piece::Buffer(65 * KIB),
    Piece::Buffer(1024 * KIB),
    Piece::Buffer(3 * 1024 * KIB + 1),
    Piece::Buffer(16 * 1024 * KIB),
    Piece::Texture(33, 7),
    Piece::Texture(208, 112),
    Piece::Texture(801, 603),
    Piece::Texture(1920, 1080),
    Piece::AcrossTexture(801, 603),
    Piece::Window(16, 16),
    Piece::Window(33, 7),
    Piece::Window(801, 603),
    Piece::Window(1920, 1080),
];

impl Piece {
    /// The bytes or pixels that somebody wants to use.
    fn wanted(self) -> u64 {
        match self {
            Self::Buffer(bytes) => bytes,
            Self::Texture(width, height)
            | Self::AcrossTexture(width, height)
            | Self::Window(width, height) => u64::from(width) * u64::from(height) * 4,
        }
    }
}

/// What else is known of a piece's length, for a card.
#[derive(Debug, Clone, Copy)]
struct Known {
    wanted: u64,
    /// By the data of the card's driver.
    by_data: Option<u64>,
    /// How much more memory this process had with it, if Windows counted it at once.
    charged: u64,
    /// Direct3D 12's number. It's what to set aside for such a piece, in steps of 64 KiB, and the driver may need less.
    set_aside: Option<u64>,
}

impl Known {
    /// Why it can't have this size.
    fn is_against(&self, size: u64) -> Option<String> {
        let least = self.wanted.max(self.by_data.unwrap_or(0)).next_multiple_of(PAGE_SIZE);
        if size < least {
            return Some(format!("less than {least:#x}"));
        }
        if self.charged != 0 && size != self.charged {
            return Some(format!("and Windows counts {:#x}", self.charged));
        }
        let most = self.set_aside.filter(|&most| size > most)?;
        Some(format!("more than Direct3D's {most:#x}"))
    }
}

/// Memory that Direct3D has, for as long as this is there.
struct Made {
    _by: windows::core::IUnknown,
    handle: OwnedHandle,
    /// At least so many bytes, by Direct3D's own word or by its pixels.
    least: u64,
    /// Whether that's Direct3D's word for all of it.
    is_whole: bool,
}

struct Direct3D {
    twelve: ID3D12Device,
    eleven: ID3D11Device,
}

impl Direct3D {
    /// On this adapter, which has to be the renderer unless a card was asked for.
    fn on(luid: Luid, may_be_a_card: bool) -> Self {
        let mut eleven = None;
        // SAFETY: Windows makes each of these and counts who uses it. The only memory of ours is the place for the device.
        unsafe {
            let factory: IDXGIFactory4 = late::factory().unwrap();
            let number = Number { LowPart: luid.low, HighPart: luid.high };
            let adapter: IDXGIAdapter1 = factory.EnumAdapterByLuid(number).unwrap();
            let flags = adapter.GetDesc1().unwrap().Flags;
            assert!(may_be_a_card || flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 != 0);
            let bgra = D3D11_CREATE_DEVICE_BGRA_SUPPORT;
            let (kind, version) = (D3D_DRIVER_TYPE_UNKNOWN, D3D11_SDK_VERSION);
            let place = Some(&mut eleven as *mut _);
            D3D11CreateDevice(&adapter, kind, Default::default(), bgra, None, version, place, None, None)
                .unwrap();
            Self { twelve: late::device(&adapter).unwrap(), eleven: eleven.unwrap() }
        }
    }

    fn make(&self, piece: Piece) -> Result<Made, String> {
        match piece {
            Piece::Buffer(bytes) => self.with_twelve(&buffer(bytes), D3D12_HEAP_FLAG_SHARED),
            Piece::Texture(width, height) => {
                self.with_twelve(&texture(width, height), D3D12_HEAP_FLAG_SHARED)
            }
            Piece::AcrossTexture(width, height) => {
                let desc = D3D12_RESOURCE_DESC {
                    Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                    Flags: D3D12_RESOURCE_FLAG_ALLOW_CROSS_ADAPTER,
                    ..texture(width, height)
                };
                self.with_twelve(&desc, D3D12_HEAP_FLAG_SHARED | D3D12_HEAP_FLAG_SHARED_CROSS_ADAPTER)
            }
            Piece::Window(width, height) => self.with_eleven(width, height),
        }
    }

    fn with_twelve(&self, desc: &D3D12_RESOURCE_DESC, flags: D3D12_HEAP_FLAGS) -> Result<Made, String> {
        let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
        let state = D3D12_RESOURCE_STATE_COMMON;
        let mut made: Option<ID3D12Resource> = None;
        // SAFETY: Windows reads the descriptions during the calls. The handle is a new one that nothing else owns.
        unsafe {
            let least = self.twelve.GetResourceAllocationInfo(0, &[*desc]).SizeInBytes;
            assert!(least <= MOST, "{least:#x}");
            (|| {
                self.twelve.CreateCommittedResource(&heap, flags, desc, state, None, &mut made)?;
                let made = made.take().unwrap();
                let handle = self.twelve.CreateSharedHandle(&made, None, GENERIC_ALL.0, PCWSTR::null())?;
                let handle = OwnedHandle::from_raw_handle(handle.0);
                Ok(Made { _by: made.cast()?, handle, least, is_whole: true })
            })()
            .map_err(|why: windows::core::Error| why.to_string())
        }
    }

    fn with_eleven(&self, width: u32, height: u32) -> Result<Made, String> {
        let desc = D3D11_TEXTURE2D_DESC {
            Width: width,
            Height: height,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: (D3D11_BIND_RENDER_TARGET | D3D11_BIND_SHADER_RESOURCE).0 as u32,
            CPUAccessFlags: 0,
            MiscFlags: (D3D11_RESOURCE_MISC_SHARED | D3D11_RESOURCE_MISC_SHARED_NTHANDLE).0 as u32,
        };
        let rights = (DXGI_SHARED_RESOURCE_READ | DXGI_SHARED_RESOURCE_WRITE).0;
        let mut made: Option<ID3D11Texture2D> = None;
        // SAFETY: as above.
        unsafe {
            (|| {
                self.eleven.CreateTexture2D(&desc, None, Some(&mut made))?;
                let made = made.take().unwrap();
                let handle = made.cast::<IDXGIResource1>()?.CreateSharedHandle(None, rights, None)?;
                let handle = OwnedHandle::from_raw_handle(handle.0);
                let least = u64::from(width) * u64::from(height) * 4;
                Ok(Made { _by: made.cast()?, handle, least, is_whole: false })
            })()
            .map_err(|why: windows::core::Error| why.to_string())
        }
    }
}

fn buffer(bytes: u64) -> D3D12_RESOURCE_DESC {
    D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: bytes,
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        ..Default::default()
    }
}

fn texture(width: u32, height: u32) -> D3D12_RESOURCE_DESC {
    D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
        Width: width.into(),
        Height: height,
        DepthOrArraySize: 1,
        MipLevels: 1,
        Format: DXGI_FORMAT_B8G8R8A8_UNORM,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        ..Default::default()
    }
}

/// A file, or only what a usual run says.
struct Log {
    file: Option<File>,
    said: Vec<String>,
}

impl Log {
    /// Adds a line, and waits until the disk has it.
    fn note(&mut self, what: impl Display) {
        let line = what.to_string();
        if let Some(file) = &mut self.file {
            writeln!(file, "{line}").unwrap();
            file.sync_all().unwrap();
        }
        println!("{line}");
        self.said.push(line);
    }
}

struct Trial {
    log: Log,
    driver: Driver,
    adapter: u32,
    vendor: Vendor,
    is_card: bool,
    /// What isn't right. A size that is too large is one too.
    wrong: Vec<String>,
}

impl Trial {
    fn note(&mut self, what: impl Display) {
        self.log.note(what);
    }

    fn wrong(&mut self, what: String) {
        self.note(format_args!("  WRONG: {what}"));
        self.wrong.push(what);
    }

    /// How much memory this process has, of the card's and of the PC's for it.
    fn used(&self) -> [u64; 2] {
        [0, 1].map(|group| self.driver.memory_use(self.adapter, group).map_or(0, |memory| memory.used))
    }

    fn take(&mut self, direct3d: &Direct3D) {
        self.note("to do: a device, and a queue for paging");
        let device = self.driver.create_device(self.adapter, 0).unwrap();
        let paging = self.driver.create_paging_queue(device, 0).unwrap();
        for piece in PIECES {
            // What Windows does for memory that two cards share isn't known, and no guest gets any.
            if self.is_card && matches!(piece, Piece::AcrossTexture(..)) {
                continue;
            }
            // After the first thing that isn't answered, nothing more is asked.
            if !self.piece(direct3d, piece, (device, paging.handle, paging.sync_object)) {
                break;
            }
        }
        self.note("to do: take the queue and the device back");
        self.driver.destroy_paging_queue(paging.handle).unwrap();
        self.driver.destroy_device(device).unwrap();
    }

    /// Whether to go on.
    fn piece(&mut self, direct3d: &Direct3D, piece: Piece, (device, queue, fence): (u32, u32, u32)) -> bool {
        self.note(format_args!("to do: {piece:?}"));
        let before = self.used();
        let made = match direct3d.make(piece) {
            Ok(made) => made,
            Err(why) => {
                self.note(format_args!("  Direct3D doesn't make it: {why}"));
                return true;
            }
        };
        let after = self.used();
        let more = [0, 1].map(|group| after[group].saturating_sub(before[group]));
        let whose = if made.is_whole { "Direct3D says it takes" } else { "its pixels are" };
        self.note(format_args!(
            "  {whose} {:#x} bytes. This process has {:#x} more of the card's memory and {:#x} of the PC's",
            made.least, more[0], more[1]
        ));

        self.note("  to do: open it with another device");
        let share = Share { handle: made.handle.try_clone().unwrap(), kind: SharedKind::Resource };
        let opened = match self.driver.open_resource(device, &share, 1) {
            Ok(opened) => opened,
            Err(status) => {
                self.wrong(format!("{piece:?} doesn't open: {:#x}", status.0));
                return true;
            }
        };
        let (allocation, data) = opened.each[0].clone();
        let layout = layout_in_words(self.vendor, &data).unwrap_or_else(|| "no picture that is known".into());
        let known = Known {
            wanted: piece.wanted(),
            by_data: nvidia::allocation::rows(&data).and_then(|rows| rows.bytes(0).ok()),
            charged: more[0] + more[1],
            set_aside: made.is_whole.then_some(made.least),
        };
        self.note(format_args!("  the driver's data has {:#x} bytes: {layout}", data.len()));

        self.note("  to do: ask how long it is");
        let (driver, adapter) = (self.driver.clone(), self.adapter);
        let asking = Asking { driver: &driver, adapter, device, queue, fence };
        let begun = Instant::now();
        // One answer may take seconds, so after the first that doesn't come nothing more is asked.
        let mut found = Vec::new();
        for guess in [0, PAGE_SIZE, made.least, 16 << 20] {
            found.push(asking.size(allocation, guess));
            if found.contains(&None) {
                break;
            }
        }
        self.note(format_args!("  {} times in {} us", found.len(), begun.elapsed().as_micros()));
        let size = found[0].filter(|_| found.iter().all(|&one| one == found[0]));
        let pages = size.unwrap_or(made.least).div_ceil(PAGE_SIZE);
        let mut looked = vec![0, 1, 2, 15, 16, 17, pages.saturating_sub(1), pages, pages + 1, pages + 16];
        looked.sort_unstable();
        looked.dedup();
        if found.contains(&None) {
            looked.clear();
        }
        let mut is_there = Vec::new();
        for page in looked {
            let there = asking.has_page(allocation, page);
            is_there.push((page, there));
            if there.is_none() {
                break;
            }
        }
        let (yes, no): (Vec<_>, Vec<_>) = is_there.iter().partition(|(_, there)| *there == Some(true));
        let words = |these: &[(u64, Option<bool>)]| {
            these.iter().map(|(page, _)| format!("{page:#x} ")).collect::<String>()
        };
        self.note(format_args!("  pages that are there: {}and that aren't: {}", words(&yes), words(&no)));

        match size {
            None => self.wrong(format!("{piece:?} has no size, or not always the same: {found:x?}")),
            Some(size) => {
                self.note(format_args!("  it has {size:#x} bytes"));
                if made.is_whole && size > made.least {
                    self.note(format_args!("  LOOK AT THIS: Direct3D says less, {:#x} bytes", made.least));
                }
                if self.is_card {
                    if let Some(why) = known.is_against(size) {
                        self.wrong(format!("{piece:?} has {size:#x} bytes, {why}"));
                    }
                } else if size < made.least {
                    self.wrong(format!("{piece:?} has {size:#x} bytes, less than {:#x}", made.least));
                }
            }
        }
        let is_answered = size.is_some() && is_there.iter().all(|(_, there)| there.is_some());
        // Windows' renderer lets nobody lock what Direct3D still has.
        drop(made);
        if is_answered {
            self.by_the_processor(piece, device, allocation, size);
        }

        self.note("  to do: give it back");
        self.driver.destroy_allocations(device, opened.resource, &[]).unwrap();
        is_answered
    }

    /// What the processor gets to see of it is another measure, if it gets to see it.
    fn by_the_processor(&mut self, piece: Piece, device: u32, allocation: u32, size: Option<u64>) {
        self.note("  to do: let the processor see it");
        let locked = match self.driver.lock(device, allocation) {
            Ok(locked) => locked,
            Err(status) => return self.note(format_args!("  it can't: {:#x}", status.0)),
        };
        self.driver.unlock(device, allocation).unwrap();
        self.note(format_args!("  it sees {:#x} bytes from there", locked.bytes));
        // More may be seen where Windows has the next thing right behind it, but then it's never less.
        if size.is_some_and(|size| locked.bytes < size || (!self.is_card && locked.bytes != size)) {
            self.wrong(format!("{piece:?}: the processor sees {:#x} bytes, not {size:x?}", locked.bytes));
        }
    }
}

/// Gives what isn't right, and all that was said.
fn run(card: Option<Vendor>, log: Option<&Path>) -> (Vec<String>, Vec<String>) {
    let file = log.map(|log| OpenOptions::new().write(true).create_new(true).open(log).unwrap());
    let mut log = Log { file, said: Vec::new() };
    let (driver, adapter, luid) = if let Some(vendor) = card {
        // Which one is it: there may be only one of this maker's in the PC.
        log.note("to do: open the card");
        let (driver, card) = process::open(Which { kernel: Kernel::Windows, vendor, at: None }).unwrap();
        log.note(format_args!("  {}", process::about(&card)));
        (driver, card.adapter, card.luid)
    } else {
        let (driver, adapter) = software();
        (driver, adapter, warp().unwrap())
    };
    let vendor = card.unwrap_or(Vendor::Nvidia);
    let is_card = card.is_some();
    let mut trial = Trial { log, driver, adapter, vendor, is_card, wrong: Vec::new() };
    trial.note("to do: Direct3D 11 and 12");
    let direct3d = Direct3D::on(luid, is_card);
    trial.take(&direct3d);
    drop(direct3d);
    trial.note("to do: close the card");
    trial.driver.close_adapter(adapter);
    let wrong = std::mem::take(&mut trial.wrong);
    trial.note(format_args!("{} things are wrong", wrong.len()));
    trial.note("this step is done");
    (wrong, trial.log.said)
}

/// With numbers as a card may give them.
#[test]
fn a_size_has_to_fit_to_all_that_is_known_of_it() {
    let buffer =
        Known { wanted: 0x10400, by_data: Some(0x10400), charged: 0x11000, set_aside: Some(0x2_0000) };
    assert_eq!(buffer.is_against(0x11000), None, "Direct3D would set more aside than the driver takes");
    for size in [0x10000, 0x12000, 0x2_0000] {
        assert!(buffer.is_against(size).is_some(), "{size:#x}");
    }
    let uncounted = Known { charged: 0, ..buffer };
    assert_eq!([0x11000, 0x2_0000].map(|size| uncounted.is_against(size)), [None, None]);
    assert!([0x10000, 0x2_1000].iter().all(|&size| uncounted.is_against(size).is_some()));

    // Direct3D 11 names no size, and Windows had counted nothing yet. Its rows are longer than its pixels need.
    let window = Known { wanted: 0x7e_9000, by_data: Some(0x87_0000), charged: 0, set_aside: None };
    assert_eq!(window.is_against(0x87_0000), None);
    assert!(window.is_against(0x86_f000).is_some());
}

#[test]
fn memory_that_direct3d_made_is_found_to_be_as_long_as_it_is() {
    let given = |name: &str| std::env::var(name).ok();
    let (card, log) = match given("GUESTHOUSE_GPU_CARD").as_deref() {
        None => (None, None),
        Some("nvidia") => {
            assert_eq!(given("GUESTHOUSE_GPU_STEP").as_deref(), Some("sizes"));
            let log = given("GUESTHOUSE_GPU_LOG").expect("GUESTHOUSE_GPU_LOG: a file that isn't there yet");
            (Some(Vendor::Nvidia), Some(log))
        }
        // AMD's data says it, and no card of AMD's is asked for pages that may not be there.
        Some(other) => panic!("the sizes aren't asked of {other}"),
    };
    let (wrong, said) = run(card, log.as_deref().map(Path::new));
    assert!(wrong.is_empty(), "{wrong:#?}");
    let sizes = said.iter().filter(|line| line.starts_with("  it has ")).count();
    assert!(sizes >= PIECES.len() / 2, "Direct3D made only {sizes} of them");
}
