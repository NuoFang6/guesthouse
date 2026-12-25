//! The calls as Windows itself answers them, on Microsoft's software renderer and never on a card of this PC's.

use std::os::windows::io::{AsHandle, AsRawHandle};

use guesthouse_messages::sync::KIND_MONITORED_FENCE;
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, DXGI_ADAPTER_FLAG_SOFTWARE, IDXGIAdapter1, IDXGIFactory4,
};
use windows_sys::Win32::Foundation::{LUID, WAIT_OBJECT_0};
use windows_sys::Win32::System::Threading::WaitForSingleObject;

use super::*;
use crate::kernel::Windows;
use crate::picture::alone::{Drawing, warp};
use crate::program::sizes::Asking;
use crate::program::sync::flags_for_the_host;
use crate::waits::Event;

const SHARED_BY_HANDLE: u32 = 0x3;
const NO_GPU_ACCESS: u32 = 0x80;

/// The renderer's adapter, opened by its own number. Listing the adapters would open the others too.
pub(crate) fn software() -> (Driver, u32) {
    // SAFETY: no memory of ours is given.
    let desc = unsafe {
        let factory: IDXGIFactory4 = CreateDXGIFactory1().unwrap();
        let adapter: IDXGIAdapter1 = factory.EnumWarpAdapter().unwrap();
        adapter.GetDesc1().unwrap()
    };
    assert_ne!(desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32, 0);
    assert_eq!((desc.VendorId, desc.DeviceId), (0x1414, 0x8c), "Microsoft's renderer");
    let mut block = d3d::D3DKMT_OPENADAPTERFROMLUID {
        AdapterLuid: LUID { LowPart: desc.AdapterLuid.LowPart, HighPart: desc.AdapterLuid.HighPart },
        hAdapter: 0,
    };
    // SAFETY: a block without pointers.
    let opened = unsafe { d3d::D3DKMTOpenAdapterFromLuid(&mut block) };
    assert!(opened >= 0, "{opened:#x}");
    (Driver::new(Arc::new(Windows::load().unwrap())), block.hAdapter)
}

/// The points in `program/points.rs` are made so. With the renderer this shows only that Windows takes the flag, as it
/// gives no fence an address on the card.
#[test]
fn a_context_raises_a_fence_that_the_card_has_no_address_for() {
    let (driver, adapter) = software();
    let device = driver.create_device(adapter, 0).unwrap();
    let new = NewContext { device, node: 0, engines: 0, flags: 0, client: 0, private_data: Vec::new() };
    let (context, _) = driver.create_context(new).unwrap();
    let made =
        driver.create_sync_object(device, KIND_MONITORED_FENCE, SHARED_BY_HANDLE | NO_GPU_ACCESS, 0).unwrap();
    let fence = made.fence.unwrap();
    assert_eq!(fence.gpu_address, 0);
    driver.share(made.handle).expect("others can still have it");

    let through = Event::new().unwrap();
    driver.signal_from_gpu(&[context], &[made.handle], Until::Each(&[7]), 0).unwrap();
    driver.wait_on_cpu(device, &[made.handle], &[7], false, through.as_handle()).unwrap();
    // SAFETY: an event of ours.
    let waited = unsafe { WaitForSingleObject(through.as_handle().as_raw_handle(), 20_000) };
    assert_eq!(waited, WAIT_OBJECT_0);
    // SAFETY: Windows gave this address with the fence, which is destroyed below.
    let value = unsafe { std::ptr::with_exposed_provenance::<u64>(fence.address).read_volatile() };
    assert_eq!(value, 7);

    // In the order that the objects use, nothing fails.
    driver.destroy_context(context).unwrap();
    driver.destroy_sync_object(made.handle).unwrap();
    driver.destroy_device(device).unwrap();
    driver.close_adapter(adapter);
}

/// A window's fence, with the flags that are left of what Direct3D asks for. Another device opens it if it says the same
/// about the card's access. When the waits end may differ. That's why `program/shared.rs` tries more than one where a message
/// doesn't say them.
#[test]
fn windows_shares_a_windows_fence_by_the_flags_that_are_left() {
    let (driver, adapter) = software();
    let [one, two] = [0; 2].map(|_| driver.create_device(adapter, 0).unwrap());
    let left = [0x8000_0083, 0x487, 0x87, 0x8000_0087].map(|flags| flags_for_the_host(flags, true).unwrap());
    assert_eq!(left, [0x83, 0x483, 0x83, 0x83]);
    let all = [0x3, 0x83, 0x403, 0x483];
    for (flags, by) in all.into_iter().flat_map(|flags| all.map(|by| (flags, by))) {
        let made = driver.create_sync_object(one, KIND_MONITORED_FENCE, flags, 4).unwrap();
        let share = Share { handle: driver.share(made.handle).unwrap(), kind: SharedKind::MonitoredFence };
        let opened = driver.open_sync_object(two, &share, by);
        assert_eq!(opened.is_ok(), (flags ^ by) & NO_GPU_ACCESS == 0, "{flags:#x} by {by:#x}");
        let Ok(opened) = opened else {
            driver.destroy_sync_object(made.handle).unwrap();
            continue;
        };
        driver.signal_from_cpu(one, &[made.handle], &[5], 0).unwrap();
        // SAFETY: Windows gave this address with the opened fence, which is destroyed below.
        let value = unsafe {
            std::ptr::with_exposed_provenance::<u64>(opened.fence.unwrap().address).read_volatile()
        };
        assert_eq!(value, 5, "{flags:#x} by {by:#x}");
        driver.destroy_sync_object(opened.handle).unwrap();
        driver.destroy_sync_object(made.handle).unwrap();
    }
    for device in [one, two] {
        driver.destroy_device(device).unwrap();
    }
    driver.close_adapter(adapter);
}

/// How a program's allocations get their length if their data doesn't say it.
#[test]
fn windows_itself_knows_how_long_an_allocation_is() {
    let (driver, adapter) = software();
    let device = driver.create_device(adapter, 0).unwrap();
    let paging = driver.create_paging_queue(device, 0).unwrap();
    let (queue, fence) = (paging.handle, paging.sync_object);
    let asking = Asking { driver: &driver, adapter, device, queue, fence };
    for size in [(64, 64), (208, 112), (800, 600)] {
        // Direct3D has it open no more, as Windows' renderer locks none that it has.
        let handle = Drawing::on(warp().unwrap(), size).unwrap().handle;
        let share = Share { handle, kind: SharedKind::Resource };
        let opened = driver.open_resource(device, &share, 1).unwrap();
        let allocation = opened.each[0].0;
        // With this renderer the region is of that allocation alone.
        let locked = driver.lock(device, allocation).unwrap();
        for guess in [0, 0x1000, locked.bytes, 0x100_0000] {
            assert_eq!(asking.size(allocation, guess), Some(locked.bytes), "{size:?} from {guess:#x}");
        }
        driver.unlock(device, allocation).unwrap();
        driver.destroy_allocations(device, opened.resource, &[]).unwrap();
    }
    driver.destroy_paging_queue(paging.handle).unwrap();
    driver.destroy_device(device).unwrap();
    driver.close_adapter(adapter);
}
