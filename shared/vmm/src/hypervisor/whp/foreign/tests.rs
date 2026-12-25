// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Checks that a guest's view of a graphics card's memory follows it when Windows moves it.
//!
//! In a usual run Windows' own renderer in software is the card. With `GUESTHOUSE_GPU_CARD=amd` it's the PC's own
//! card, and `GUESTHOUSE_GPU_LOG` names a file that isn't there yet. All memory in here is the test's own, and
//! the guest writes to it only after its view was seen to follow. The log says so if Windows moved nothing.

mod gone;
mod many;
mod read_only;

use std::fs::{File, OpenOptions};
use std::io::Write;
use std::mem::transmute;
use std::sync::atomic::{AtomicUsize, Ordering, fence};
use std::time::{Duration, Instant};

use guesthouse_gpupv::late::function;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_UNKNOWN, DXGI_SAMPLE_DESC};
use windows::Win32::Graphics::Dxgi::*;
use windows::core::{Interface, s, w};
use windows_sys::Wdk::Graphics::Direct3D as d3d;
use windows_sys::Win32::System::Threading::GetCurrentProcess;

use super::super::tests::{Guest, guest};
use super::*;
use crate::devices::ramfb::gpu::{new_device, new_factory};

const PAGE: usize = 0x1000;
/// Where the guest sees the memory, and how many pages of it.
const AT: u64 = 0x4_0000;
const PAGES: usize = 64;
const PIECE: usize = 64 << 20;
/// All others together. It has to stay under half of what the card has free.
const MOST_OF_OTHERS: usize = 512 << 20;
/// The guest writes this to each page if it isn't zero.
const TO_WRITE: u64 = 0x2000;

/// Reads the first number of each page and says it at a port, over and over. Writes one before that if it's told
/// to.
#[rustfmt::skip]
const CODE: [u8; 40] = [
    0x2e, 0x66, 0xa1, 0x00, 0x20, // next: mov eax, cs:[0x2000]
    0x66, 0x09, 0xc0,             // or eax, eax
    0x74, 0x04,                   // jz read
    0x66, 0xa3, 0x00, 0x00,       // mov [0], eax
    0x66, 0xa1, 0x00, 0x00,       // read: mov eax, [0]
    0x66, 0xe7, 0x10,             // out 0x10, eax
    0x8c, 0xd8,                   // mov ax, ds
    0x05, 0x00, 0x01,             // add ax, 0x100
    0x8e, 0xd8,                   // mov ds, ax
    0x3d, 0x00, 0x80,             // cmp ax, 0x8000
    0x75, 0xdf,                   // jne next
    0xb8, 0x00, 0x40,             // mov ax, 0x4000
    0x8e, 0xd8,                   // mov ds, ax
    0xeb, 0xd8,                   // jmp next
];

/// Memory of the card that the processor reaches.
struct Memory {
    resource: ID3D12Resource,
    start: *mut u8,
}

impl Memory {
    fn write(&self, value: impl Fn(u32) -> u32) {
        for page in 0..PIECE / PAGE {
            // SAFETY: mapped for as long as this lives, and only the guest reads it beside this thread.
            unsafe { self.start.add(page * PAGE).cast::<u32>().write_volatile(value(page as u32)) };
        }
        fence(Ordering::SeqCst);
    }

    fn read(&self) -> Vec<u32> {
        fence(Ordering::SeqCst);
        // SAFETY: as above.
        let read = |page| unsafe { self.start.add(page * PAGE).cast::<u32>().read_volatile() };
        (0..PAGES).map(read).collect()
    }
}

struct Card {
    adapter: IDXGIAdapter3,
    device: ID3D12Device3,
}

impl Card {
    fn open(amd: bool) -> std::io::Result<Self> {
        const AMD: u32 = 0x1002;
        // SAFETY: Windows makes each of these and counts who uses it.
        unsafe {
            let factory: IDXGIFactory4 = new_factory()?.cast()?;
            let adapter: IDXGIAdapter3 = if amd {
                let all = (0..).map_while(|index| factory.EnumAdapters1(index).ok());
                let is_amd = |card: &IDXGIAdapter1| card.GetDesc1().is_ok_and(|desc| desc.VendorId == AMD);
                all.into_iter().find(is_amd).expect("an AMD card").cast()?
            } else {
                factory.EnumWarpAdapter()?
            };
            let device = new_device(&adapter.cast()?)?;
            Ok(Self { adapter, device })
        }
    }

    /// Memory of the kind that the guest's programs lock, by the way that Direct3D has for it.
    fn memory(&self) -> windows::core::Result<Memory> {
        let heap = D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_CUSTOM,
            CPUPageProperty: D3D12_CPU_PAGE_PROPERTY_WRITE_COMBINE,
            MemoryPoolPreference: D3D12_MEMORY_POOL_L0,
            ..Default::default()
        };
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: PIECE as u64,
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: DXGI_FORMAT_UNKNOWN,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            ..Default::default()
        };
        let mut resource: Option<ID3D12Resource> = None;
        let mut start = std::ptr::null_mut();
        // SAFETY: Windows writes the two results, and the memory stays mapped until the resource goes.
        unsafe {
            let state = D3D12_RESOURCE_STATE_COMMON;
            let flags = D3D12_HEAP_FLAG_NONE;
            self.device.CreateCommittedResource(&heap, flags, &desc, state, None, &mut resource)?;
            let resource = resource.expect("a resource");
            resource.Map(0, None, Some(&mut start))?;
            Ok(Memory { resource, start: start.cast() })
        }
    }

    /// Asks Windows for one of its statistics about the card, with this process in it.
    fn statistics(&self, kind: i32, segment: u32) -> Option<d3d::D3DKMT_QUERYSTATISTICS_RESULT> {
        type Ask = unsafe extern "system" fn(*const d3d::D3DKMT_QUERYSTATISTICS) -> i32;
        let mut block = d3d::D3DKMT_QUERYSTATISTICS { Type: kind, ..Default::default() };
        block.Anonymous.QuerySegment.SegmentId = segment;
        // SAFETY: Windows writes what it returns, and the block, which has no pointers. The other is this
        // process' own name for itself.
        unsafe {
            let luid = self.adapter.GetDesc1().ok()?.AdapterLuid;
            (block.AdapterLuid.LowPart, block.AdapterLuid.HighPart) = (luid.LowPart, luid.HighPart);
            block.hProcess = GetCurrentProcess();
            let ask: Ask = transmute(function(w!("gdi32.dll"), s!("D3DKMTQueryStatistics")).ok()?);
            (ask(&block) >= 0).then_some(block.QueryResult)
        }
    }

    /// How much Windows has moved out of all parts so far, in bytes. Memory of other programs counts too.
    fn evicted(&self) -> u64 {
        let Some(all) = self.statistics(d3d::D3DKMT_QUERYSTATISTICS_ADAPTER, 0) else { return 0 };
        // SAFETY: the answers to these questions, and numbers however they are read.
        unsafe {
            let parts = 0..all.AdapterInformation.NbSegments;
            let parts = parts.filter_map(|part| self.statistics(d3d::D3DKMT_QUERYSTATISTICS_SEGMENT, part));
            parts.map(|part| part.SegmentInformation.Memory.TotalBytesEvicted).sum()
        }
    }

    /// Where memory is, in MiB: this process' share and that of all, for each part of the card's memory and of the
    /// PC's. Then how much was moved between the two since the PC started.
    fn whereabouts(&self) -> String {
        const MIB: u64 = 1 << 20;
        let Some(all) = self.statistics(d3d::D3DKMT_QUERYSTATISTICS_ADAPTER, 0) else {
            return "not known".into();
        };
        // SAFETY: the answers to these questions, and numbers however they are read.
        unsafe {
            let all = all.AdapterInformation;
            let mut said = String::new();
            for segment in 0..all.NbSegments {
                let ours = self.statistics(d3d::D3DKMT_QUERYSTATISTICS_PROCESS_SEGMENT, segment);
                let ours = ours.map_or(0, |ours| ours.ProcessSegmentInformation.BytesCommitted);
                let whole = self.statistics(d3d::D3DKMT_QUERYSTATISTICS_SEGMENT, segment);
                if let Some(whole) = whole.map(|whole| whole.SegmentInformation) {
                    let kind = if whole.Aperture == 0 { "card" } else { "PC" };
                    let evicted = whole.Memory.TotalBytesEvicted / MIB;
                    let resident = whole.BytesResident / MIB;
                    said += &format!("{kind} {} of {resident}, {evicted} evicted; ", ours / MIB);
                }
            }
            let paged = all.PagingTransfer;
            let out = paged.BytesTransferredFromMemoryToMdl + paged.BytesTransferredFromMemoryToAperture;
            let back = paged.BytesTransferredFromMdlToMemory + paged.BytesTransferredFromApertureToMemory;
            format!("{said}moved out {}, in {}", out / MIB, back / MIB)
        }
    }
}

/// Counts how often a processor finds nothing where the memory should be all the time.
#[derive(Default)]
struct Missed(AtomicUsize);

impl LostMemory for Missed {
    fn fill_in(&self, _at: u64) -> bool {
        self.0.fetch_add(1, Ordering::Relaxed);
        false
    }

    fn replace(&self, _at: u64) -> Option<Duration> {
        None
    }
}

struct Step {
    log: Option<File>,
    guest: Guest,
    card: Card,
    /// Windows did move the memory at least once.
    moved: bool,
}

impl Step {
    /// The line is on the disk before what it announces is done.
    fn note(&mut self, what: &str) {
        let line = format!("{what} ({})", self.card.whereabouts());
        eprintln!("{line}");
        if let Some(log) = &mut self.log {
            writeln!(log, "{line}").unwrap();
            log.sync_all().unwrap();
        }
    }

    /// The first number of each page, as the guest's processor finds it.
    fn seen(&mut self) -> Vec<u32> {
        let before = self.guest.ports.seen().len();
        self.guest.run_until_port_writes(before + PAGES);
        self.guest.ports.seen()[before..].iter().map(|&(_, _, value)| value as u32).collect()
    }

    /// Whether the guest and this process both see what was written last.
    fn compare(&mut self, memory: &Memory, wanted: impl Fn(u32) -> u32) -> bool {
        let wanted: Vec<u32> = (0..PAGES as u32).map(wanted).collect();
        let (guest, host) = (self.seen(), memory.read());
        let wrong = |seen: &[u32]| seen.iter().zip(&wanted).filter(|(seen, wanted)| seen != wanted).count();
        let first = guest.iter().zip(&wanted).find(|(seen, wanted)| seen != wanted);
        let first = first.map_or(String::new(), |(seen, wanted)| format!(", {seen:#x} for {wanted:#x}"));
        self.note(&format!(
            "  of {PAGES} pages the guest sees {} wrong{first}, and this process {}",
            wrong(&guest),
            wrong(&host)
        ));
        guest == wanted && host == wanted
    }

    /// Says whether the guest saw the right memory all the time.
    fn moves(&mut self) -> bool {
        const OURS: u32 = 0xA000_0000;
        self.note("to do: make memory and show it to the guest");
        let memory = self.card.memory().unwrap();
        memory.write(|page| OURS | page);
        let view = WhpForeignMemory::new(std::sync::Arc::clone(&self.guest.partition)).unwrap();
        // SAFETY: the name that this process has for itself, which is always good.
        let this = unsafe { BorrowedHandle::borrow_raw(GetCurrentProcess()) };
        view.map(this, memory.start.expose_provenance() as u64, AT, (PAGES * PAGE) as u64, true).unwrap();
        let mut right = self.compare(&memory, |page| OURS | page);
        let pageable: ID3D12Pageable = memory.resource.cast().unwrap();
        for round in 1..=3u32 {
            if !right {
                break;
            }
            self.note(&format!("to do: round {round}, move the memory out of the card"));
            let before = self.card.evicted();
            // SAFETY: the card has no work with it, and never had.
            unsafe { self.card.device.Evict(&[Some(pageable.clone())]) }.unwrap();
            std::thread::sleep(Duration::from_millis(500));
            right &= self.compare(&memory, |page| OURS | page | (round - 1) << 20);

            self.note("to do: put others in its place");
            let mut others = Vec::new();
            while others.len() * PIECE < MOST_OF_OTHERS {
                let Ok(other) = self.card.memory() else { break };
                other.write(|page| 0xB000_0000 | (others.len() as u32) << 20 | page);
                others.push(other);
            }
            self.note(&format!("  there are {} of 64 MiB", others.len()));
            self.moved |= self.card.evicted() - before >= PIECE as u64;
            right &= self.compare(&memory, |page| OURS | page | (round - 1) << 20);

            self.note("to do: this process writes to it");
            memory.write(|page| OURS | page | round << 20);
            right &= self.compare(&memory, |page| OURS | page | round << 20);
            if !right {
                break;
            }
            // Its view follows, so this is the test's own memory.
            self.note("to do: the guest writes to it");
            self.guest.mem.write_bytes(TO_WRITE, &0xC0DE_0001u32.to_le_bytes()).unwrap();
            self.seen();
            self.guest.mem.write_bytes(TO_WRITE, &[0; 4]).unwrap();
            right &= self.compare(&memory, |_| 0xC0DE_0001);

            self.note("to do: move it back into the card");
            memory.write(|page| OURS | page | round << 20);
            // SAFETY: only names it.
            unsafe { self.card.device.MakeResident(&[Some(pageable.clone())]) }.unwrap();
            right &= self.compare(&memory, |page| OURS | page | round << 20);
            drop(others);
            right &= self.compare(&memory, |page| OURS | page | round << 20);
        }
        self.note("to do: take it out of the guest and give it back");
        view.unmap(AT, (PAGES * PAGE) as u64).unwrap();
        right
    }
}

#[test]
fn a_guests_view_follows_memory_that_windows_moves() {
    let given = |name: &str| std::env::var(name).ok();
    let amd = match given("GUESTHOUSE_GPU_CARD").as_deref() {
        None => false,
        Some("amd") => true,
        Some(other) => panic!("no card is called {other}"),
    };
    let Some(guest) = guest(&CODE, AT) else { return };
    let log = given("GUESTHOUSE_GPU_LOG").filter(|_| amd);
    let log = log.map(|log| OpenOptions::new().write(true).create_new(true).open(log).unwrap());
    assert_eq!(log.is_some(), amd, "GUESTHOUSE_GPU_LOG: a file that isn't there yet");
    let begun = Instant::now();
    let missed = Arc::new(Missed::default());
    let to_tell = Arc::downgrade(&missed);
    guest.partition.set_lost_memory(to_tell);
    let mut step = Step { log, guest, card: Card::open(amd).unwrap(), moved: false };
    let right = step.moves();
    step.note(&format!(
        "the guest's view {}, after {} ms",
        match (right, step.moved) {
            (false, _) => "DID NOT FOLLOW",
            (true, true) => "followed each time",
            (true, false) => "was right each time, but Windows moved nothing, so this is no answer",
        },
        begun.elapsed().as_millis()
    ));
    let missed = missed.0.load(Ordering::Relaxed);
    step.note(&format!("the guest's processor found nothing there {missed} times"));
    step.note("this step is done");
    assert!(right);
}
