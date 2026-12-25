// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! What one of a guest's programs shares, another opens by the handle that it's given. Windows has no number for it,
//! also if the guest asked for one.
//!
//! All of this is on Windows' own renderer, which works in software, and never on a card. This test program is each of
//! the two programs, in the jail that a guest's have.

use std::ffi::c_void;
use std::io::{BufRead, BufReader, PipeReader, PipeWriter, Write};
use std::mem::transmute;
use std::os::windows::io::IntoRawHandle;

use guesthouse_gpupv::driver::{Driver, NewAllocation, NewAllocations, Share, SharedKind};
use guesthouse_gpupv::kernel::Windows as Kernels;
use guesthouse_gpupv::late;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::{DXGI_ADAPTER_FLAG_SOFTWARE, IDXGIAdapter1, IDXGIFactory4};
use windows::core::{PCSTR, s, w};
use windows_sys::Wdk::Graphics::Direct3D as d3d;
use windows_sys::Win32::Foundation::{GENERIC_ALL, LUID};

use super::*;
use crate::devices::gpupv_windows::starter::Process;

/// What this test program is as one of the two. It hears first what the renderer's number is and which it is to be.
pub const PROGRAM: &str = "numbers-program";
const SHARES: &str = "shares";
const LOOKS: &str = "looks";

/// The flags of a new resource that a guest wants to share by a number.
const BY_NUMBER: u32 = 0x3;
/// The first bytes of what one program shares by a handle, and of what the other shares by a number.
const OURS: u64 = 0x6F75_7273_6F75_7273;
const BY_ITS_NUMBER: u64 = 0x7573_6572_7573_6572;

/// One of the graphics kernel's calls that ours never make.
///
/// # Safety
/// `name` is the call that takes such a block, and the block's pointers are good for what it says beside them.
unsafe fn call<T>(name: PCSTR, block: &mut T) -> bool {
    type Call = unsafe extern "system" fn(*mut c_void) -> i32;
    // Linked to these, this test program could give up the window system in no other test.
    // SAFETY: as the caller says. The names are literals.
    unsafe {
        let call: Call = transmute(late::function(w!("gdi32.dll"), name).unwrap());
        call(std::ptr::from_mut(block).cast()) >= 0
    }
}

/// A device on the card with this number.
fn device_on(luid: LUID) -> (Driver, u32) {
    let driver = Driver::new(Arc::new(Kernels::load().unwrap()));
    let mut block = d3d::D3DKMT_OPENADAPTERFROMLUID { AdapterLuid: luid, hAdapter: 0 };
    // SAFETY: a block without pointers.
    assert!(unsafe { call(s!("D3DKMTOpenAdapterFromLuid"), &mut block) });
    let device = driver.create_device(block.hAdapter, 0).unwrap();
    (driver, device)
}

/// Windows' own renderer, and something that a program shares there by a handle.
fn on_the_renderer() -> (LUID, OwnedHandle) {
    // SAFETY: Windows makes each object and counts who uses it, and the handle is nobody else's.
    unsafe {
        let adapter: IDXGIAdapter1 = late::factory::<IDXGIFactory4>().unwrap().EnumWarpAdapter().unwrap();
        let about = adapter.GetDesc1().unwrap();
        assert_ne!(about.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32, 0, "that is a card");
        let device: ID3D12Device = late::device(&adapter).unwrap();
        let heap = D3D12_HEAP_DESC {
            SizeInBytes: 1 << 16,
            Properties: D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() },
            Flags: D3D12_HEAP_FLAG_SHARED,
            ..Default::default()
        };
        let mut memory: Option<ID3D12Heap> = None;
        device.CreateHeap(&heap, &mut memory).unwrap();
        let access = windows::Win32::Foundation::GENERIC_ALL.0;
        assert_eq!(access, GENERIC_ALL);
        let handle = device.CreateSharedHandle(&memory.unwrap(), None, access, None).unwrap();
        let luid = LUID { LowPart: about.AdapterLuid.LowPart, HighPart: about.AdapterLuid.HighPart };
        (luid, OwnedHandle::from_raw_handle(handle.0))
    }
}

/// Memory that this process sees.
fn first_bytes(driver: &Driver, device: u32, allocation: u32) -> *mut u64 {
    std::ptr::with_exposed_provenance_mut(driver.lock(device, allocation).unwrap().address)
}

/// What the renderer's driver wants to hear of a resource, for the resource and for its one allocation.
struct Data {
    runtime: Vec<u8>,
    resource: Vec<u8>,
    each: Vec<u8>,
}

/// Shares the older way, which ours don't.
fn share_by_a_number(driver: &Driver, device: u32, data: &Data) -> u32 {
    let mut each = data.each.clone();
    let mut info = d3d::D3DDDI_ALLOCATIONINFO2 {
        pPrivateDriverData: each.as_mut_ptr().cast(),
        PrivateDriverDataSize: each.len() as u32,
        ..Default::default()
    };
    let mut block = d3d::D3DKMT_CREATEALLOCATION {
        hDevice: device,
        pPrivateRuntimeData: data.runtime.as_ptr().cast(),
        PrivateRuntimeDataSize: data.runtime.len() as u32,
        PrivateDriverDataSize: data.resource.len() as u32,
        NumAllocations: 1,
        ..Default::default()
    };
    block.Anonymous1.pPrivateDriverData = data.resource.as_ptr().cast();
    block.Anonymous2.pAllocationInfo2 = &mut info;
    block.Flags._bitfield = BY_NUMBER;
    // SAFETY: each pointer is good for the size beside it, and the memory is there until the device goes.
    unsafe {
        assert!(call(s!("D3DKMTCreateAllocation2"), &mut block));
        first_bytes(driver, device, info.hAllocation).write_volatile(BY_ITS_NUMBER);
    }
    block.hGlobalShare
}

/// The first bytes of what somebody shares by this number, if somebody does.
fn by_number(driver: &Driver, device: u32, number: u32) -> Option<u64> {
    let mut about =
        d3d::D3DKMT_QUERYRESOURCEINFO { hDevice: device, hGlobalShare: number, ..Default::default() };
    // SAFETY: with no room for the runtime's data, Windows only says how much there is.
    let is_there = unsafe { call(s!("D3DKMTQueryResourceInfo"), &mut about) };
    if !is_there || about.NumAllocations != 1 {
        return None;
    }
    let room = |bytes: u32| vec![0u8; bytes as usize];
    let mut runtime = room(about.PrivateRuntimeDataSize);
    let mut resource = room(about.ResourcePrivateDriverDataSize);
    let mut each = room(about.TotalPrivateDriverDataSize);
    let mut info = d3d::D3DDDI_OPENALLOCATIONINFO2::default();
    let mut block = d3d::D3DKMT_OPENRESOURCE {
        hDevice: device,
        hGlobalShare: number,
        NumAllocations: 1,
        pPrivateRuntimeData: runtime.as_mut_ptr().cast(),
        PrivateRuntimeDataSize: about.PrivateRuntimeDataSize,
        pResourcePrivateDriverData: resource.as_mut_ptr().cast(),
        ResourcePrivateDriverDataSize: about.ResourcePrivateDriverDataSize,
        pTotalPrivateDriverDataBuffer: each.as_mut_ptr().cast(),
        TotalPrivateDriverDataBufferSize: about.TotalPrivateDriverDataSize,
        ..Default::default()
    };
    block.Anonymous.pOpenAllocationInfo2 = &mut info;
    // SAFETY: each buffer is as long as the size beside it says.
    if !unsafe { call(s!("D3DKMTOpenResource2"), &mut block) } {
        return None;
    }
    let locked = driver.lock(device, info.hAllocation).ok()?;
    // SAFETY: locked, and so at least a page of memory. Whoever shares it may write there, hence volatile.
    Some(unsafe { std::ptr::with_exposed_provenance::<u64>(locked.address).read_volatile() })
}

/// All numbers to try.
fn all_numbers() -> impl Iterator<Item = u32> {
    (0..4u32).flat_map(|high| (0..1u32 << 16).map(move |place| high << 30 | place << 6 | 2))
}

/// The next line, or none at the end.
// Both ends are this test program, which writes short ones.
#[allow(clippy::disallowed_methods)]
fn next_line(from: &mut impl BufRead) -> Option<String> {
    let mut line = String::new();
    (from.read_line(&mut line).unwrap() != 0).then(|| line.trim_end().into())
}

impl Data {
    fn read(from: &mut impl BufRead) -> Self {
        let [runtime, resource, each] = [(); 3].map(|()| {
            let hex = next_line(from).unwrap();
            let bytes = (0..hex.len() / 2).map(|at| u8::from_str_radix(&hex[2 * at..][..2], 16).unwrap());
            bytes.collect::<Vec<u8>>()
        });
        Self { runtime, resource, each }
    }
}

/// Is one of the two programs.
pub fn run() {
    let mut input = BufReader::new(std::io::stdin());
    let mut next = || next_line(&mut input).unwrap();
    let luid = LUID { LowPart: next().parse().unwrap(), HighPart: next().parse().unwrap() };
    let what = next();
    let (driver, device) = device_on(luid);
    let data = Data::read(&mut input);
    if what == SHARES {
        let made = driver
            .create_allocations(NewAllocations {
                device,
                resource: 0,
                flags: BY_NUMBER,
                runtime_data: &data.runtime,
                resource_data: &data.resource,
                each: vec![NewAllocation { flags: 0, private_data: data.each }],
            })
            .unwrap();
        // SAFETY: locked for as long as the device is there.
        unsafe { first_bytes(&driver, device, made.each[0].0).write_volatile(OURS) };
        let handle = driver.share(made.resource).map(|handle| handle.into_raw_handle().expose_provenance());
        println!("{MARK}{}", handle.unwrap_or(0));
        // It stays until the other has looked.
        next_line(&mut input);
        return;
    }
    // It finds one of its own, so the search works.
    share_by_a_number(&driver, device, &data);
    let found: Vec<u64> = all_numbers().filter_map(|number| by_number(&driver, device, number)).collect();
    println!("{MARK}{} {}", found.contains(&BY_ITS_NUMBER), found.contains(&OURS));
    // One that is given the handle can open it.
    let handle: usize = next_line(&mut input).unwrap().parse().unwrap();
    // SAFETY: the test has put it here for this.
    let handle = unsafe { OwnedHandle::from_raw_handle(std::ptr::with_exposed_provenance_mut(handle)) };
    let opened = driver.open_resource(device, &Share { handle, kind: SharedKind::Resource }, 1).unwrap();
    // SAFETY: locked, as above.
    println!("{MARK}{}", unsafe { first_bytes(&driver, device, opened.each[0].0).read_volatile() });
}

/// Before what they say, as the harness writes there too.
const MARK: &str = "numbers: ";

struct Program {
    process: Process,
    to: PipeWriter,
    from: BufReader<PipeReader>,
}

impl Program {
    fn start(starter: &Starter, id: u32, luid: LUID, what: &str) -> Self {
        let Started { process, to, from, errors } = starter.start(ProgramId(id)).unwrap();
        // What went wrong there is in the log of this test.
        thread::spawn(move || std::io::copy(&mut { errors }, &mut std::io::stderr()));
        let mut program = Self { process, to, from: BufReader::new(from) };
        for line in [&luid.LowPart.to_string(), &luid.HighPart.to_string(), what] {
            program.hears(line);
        }
        program
    }

    fn hears(&mut self, line: &str) {
        writeln!(self.to, "{line}").unwrap();
    }

    /// What it says next.
    fn says(&mut self) -> String {
        let mut all = String::new();
        loop {
            let Some(line) = next_line(&mut self.from) else { panic!("it ended after: {all}") };
            if let Some(said) = line.strip_prefix(MARK) {
                return said.into();
            }
            all += &line;
        }
    }
}

#[test]
fn what_a_program_shares_is_opened_by_its_handle_and_has_no_number() {
    let (luid, handle) = on_the_renderer();
    let (driver, device) = device_on(luid);
    let opened = driver.open_resource(device, &Share { handle, kind: SharedKind::Resource }, 1).unwrap();
    let [(_, each)] = &opened.each[..] else { panic!("it is one piece of memory") };
    let data = Data { runtime: opened.runtime_data, resource: opened.resource_data, each: each.clone() };
    let starter = starter_of(PROGRAM);
    let start = |id, what| {
        let mut program = Program::start(&starter, id, luid, what);
        for part in [&data.runtime, &data.resource, &data.each] {
            program.hears(&part.iter().map(|byte| format!("{byte:02x}")).collect::<String>());
        }
        program
    };
    let mut one = start(1, SHARES);
    let shared: u64 = one.says().parse().unwrap();
    let mut two = start(2, LOOKS);
    assert_eq!(two.says(), "true false", "whether it found its own, and the other program's");

    // As the VMM hands it on.
    let ours = one.process.take(shared).unwrap();
    let there = two.process.give(ours.as_handle(), None).unwrap();
    two.hears(&there.to_string());
    assert_eq!(two.says(), OURS.to_string());
    one.hears("");
    for program in [one, two] {
        assert!(program.process.ends_within(PATIENCE));
        assert_eq!(program.process.code().unwrap(), 0);
    }
}
