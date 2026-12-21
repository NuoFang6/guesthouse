//! The end-to-end proof as a test, run only where an AMD render node is present.
//!
//! It opens the card, allocates and maps a buffer, writes a tiny SDMA command buffer that stores a
//! known word to it, submits, waits on an eventfd, and checks the word came back. Without an AMD
//! card it returns early, so the test is green on any machine and real only on one with the card.

#![cfg(target_os = "linux")]

use guesthouse_backend::Backend;
use guesthouse_backend::{GpuRange, MapRequest, MemoryKind};
use guesthouse_backend_amd::{
    AmdBackend, Context, CpuAccess, DOMAIN_GTT, Device, HW_IP_DMA, HW_IP_GFX, Ib, MapFlags, MemoryType,
    Stamp, Syncobj,
};

const MAGIC: u32 = 0x5EED_1234;
const PAGE: u64 = 4096;

fn card() -> Option<Device> {
    Device::open(None).ok()
}

#[test]
fn a_submission_writes_and_completes_on_an_eventfd() {
    let Some(device) = card() else {
        eprintln!("no AMD render node; skipping the hardware proof");
        return;
    };
    let info = device.info().clone();
    assert!(info.engines.dma, "the skeleton's write packet needs an SDMA ring");

    let align = info.va_alignment.max(PAGE);
    let ib =
        guesthouse_backend_amd::create_buffer(&device, PAGE, align, DOMAIN_GTT, CpuAccess::Required).unwrap();
    let result =
        guesthouse_backend_amd::create_buffer(&device, PAGE, align, DOMAIN_GTT, CpuAccess::Required).unwrap();

    let result_va = info.va_start + 0x100_000;
    let ib_va = info.va_start + 0x200_000;
    let rwx =
        MapFlags { readable: true, writable: true, executable: true, memory_type: MemoryType::Uncached };
    guesthouse_backend_amd::map_buffer(&device, ib, ib_va, 0, PAGE, rwx).unwrap();
    guesthouse_backend_amd::map_buffer(&device, result, result_va, 0, PAGE, rwx).unwrap();

    let mut ib_cpu = device.map_cpu(ib, PAGE as usize).unwrap();
    let mut result_cpu = device.map_cpu(result, PAGE as usize).unwrap();
    let packet = guesthouse_backend_amd::sdma_write_ib(result_va, &[MAGIC]);
    ib_cpu.write_dwords(&packet);
    result_cpu.write_u32(0, 0);

    let context = Context::create(&device).unwrap();
    let syncobj = Syncobj::create(&device).unwrap();
    guesthouse_backend_amd::submit(&device, &context, HW_IP_DMA, ib_va, (packet.len() * 4) as u32, &syncobj)
        .unwrap();
    let event = syncobj.arm_eventfd(&device).unwrap();
    assert!(guesthouse_backend_amd::wait_eventfd(&event, 2000).unwrap(), "did not complete");
    assert_eq!(result_cpu.read_u32(0), MAGIC, "the GPU did not write the expected word");

    syncobj.destroy(&device);
    guesthouse_backend_amd::unmap_buffer(&device, ib, ib_va, PAGE).unwrap();
    guesthouse_backend_amd::unmap_buffer(&device, result, result_va, PAGE).unwrap();
    guesthouse_backend_amd::close_buffer(&device, ib);
    guesthouse_backend_amd::close_buffer(&device, result);
    context.destroy(&device);
}

/// What a guest's run ends with: the card itself stores the queue's new fence value, all 64 bits.
#[test]
fn the_card_writes_a_fence_from_each_engine_that_has_a_writer() {
    const FENCE_AT: usize = 8;
    const VALUE: u64 = 0x0000_0001_0000_0002;
    let Some(device) = card() else {
        eprintln!("no AMD render node; skipping the fence proof");
        return;
    };
    let info = device.info().clone();
    let align = info.va_alignment.max(PAGE);
    let rwx =
        MapFlags { readable: true, writable: true, executable: true, memory_type: MemoryType::Uncached };
    for (engine, ip_type) in [(0, HW_IP_GFX), (1, HW_IP_DMA)] {
        let Some(writer) = guesthouse_backend_amd::fence_writer_for(ip_type, info.details.gfx_version.0)
        else {
            eprintln!("no fence writer for engine family {ip_type} on this card; skipping it");
            continue;
        };
        let make =
            || guesthouse_backend_amd::create_buffer(&device, PAGE, align, DOMAIN_GTT, CpuAccess::Required);
        let (ib, fence) = (make().unwrap(), make().unwrap());
        let ib_va = info.va_start + 0x300_000 + engine * 0x200_000;
        let fence_va = ib_va + 0x100_000;
        guesthouse_backend_amd::map_buffer(&device, ib, ib_va, 0, PAGE, rwx).unwrap();
        guesthouse_backend_amd::map_buffer(&device, fence, fence_va, 0, PAGE, rwx).unwrap();
        let mut ib_cpu = device.map_cpu(ib, PAGE as usize).unwrap();
        let mut fence_cpu = device.map_cpu(fence, PAGE as usize).unwrap();
        let words = guesthouse_backend_amd::fence_words(writer, fence_va + FENCE_AT as u64, VALUE);
        ib_cpu.write_dwords(&words);
        fence_cpu.write_dwords(&[0; 4]);

        let context = Context::create(&device).unwrap();
        let syncobj = Syncobj::create(&device).unwrap();
        guesthouse_backend_amd::submit(&device, &context, ip_type, ib_va, (words.len() * 4) as u32, &syncobj)
            .unwrap();
        let event = syncobj.arm_eventfd(&device).unwrap();
        assert!(guesthouse_backend_amd::wait_eventfd(&event, 2000).unwrap(), "did not complete");
        assert!(syncobj.signalled(&device).unwrap(), "a retired run's sync object is signalled");
        let wrote = [fence_cpu.read_u32(FENCE_AT), fence_cpu.read_u32(FENCE_AT + 4)];
        assert_eq!(wrote, [VALUE as u32, (VALUE >> 32) as u32], "engine family {ip_type}");
        assert_eq!([fence_cpu.read_u32(0), fence_cpu.read_u32(FENCE_AT + 8)], [0, 0], "and nothing else");

        syncobj.destroy(&device);
        for (buffer, va) in [(ib, ib_va), (fence, fence_va)] {
            guesthouse_backend_amd::unmap_buffer(&device, buffer, va, PAGE).unwrap();
            guesthouse_backend_amd::close_buffer(&device, buffer);
        }
        context.destroy(&device);
    }
}

#[test]
fn the_backend_trait_opens_allocates_maps_and_exports() {
    if card().is_none() {
        eprintln!("no AMD render node; skipping the trait proof");
        return;
    }
    let mut backend = AmdBackend::open_card(None).unwrap();
    assert_eq!(backend.facts().card.vendor, guesthouse_backend_amd::AMD_VENDOR);
    assert!(backend.facts().node_count >= 1);

    let va = backend.device_info().va_start + 0x400_000;
    let space = backend.create_address_space(&[GpuRange { start: va, end: va + 0x1_000_000 }]).unwrap();
    let (memory, size) = backend.allocate_video_memory(0x10_000, MemoryKind::PLAIN).unwrap();
    let request = MapRequest {
        space,
        memory,
        offset: 0,
        length: size,
        address: va,
        small_pages: false,
        gpu_cached: false,
        readable: true,
        writable: true,
        executable: false,
        memory_type: guesthouse_backend::MapMemoryType::Default,
        driver_protection: 0,
    };
    backend.map(&request).unwrap();
    let _fd = backend.export_memory(memory, size).unwrap();
    assert!(backend.gpu_clock().unwrap() > 0);
    backend.release_memory(memory);
    backend.destroy_address_space(space);
}

#[test]
fn the_adapter_block_matches_what_amdgpu_reports() {
    use guesthouse_backend_amd::protocol::adapter_info::{self, KeyFields};
    let Some(device) = card() else {
        eprintln!("no AMD render node; skipping the adapter block check");
        return;
    };
    let info = device.info();
    let key = KeyFields::read(&adapter_info::build(info)).unwrap();
    assert!(key.checksum_holds);
    assert!(key.in_virtual_machine);
    assert_eq!(key.chip_id, u32::from(info.device_id));
    let folder = device.device_folder().unwrap();
    let sysfs = |name: &str| std::fs::read_to_string(folder.join(name)).ok()?.trim().parse::<u64>().ok();
    if let Some(vram) = sysfs("mem_info_vram_total") {
        assert_eq!(key.visible_heap + key.invisible_heap, vram);
    }
    if let Some(major) = sysfs("ip_discovery/die/0/11/0/major") {
        assert_eq!(u64::from(info.details.gfx_version.0), major);
    }
}

#[test]
fn a_tiled_surface_buffer_keeps_its_swizzle_mode() {
    use guesthouse_backend_amd::protocol::tiling;
    use guesthouse_backend_amd::{buffer_tiling, close_buffer, create_buffer, set_buffer_tiling};
    /// addrlib's 64 KiB render layout with XOR, the usual one for a frame on RDNA 1 to 3.
    const SW_64KB_R_X: u32 = 27;
    /// GFX12 numbers its modes anew, and has one 64 KiB layout for a flat surface.
    const GFX12_64KB_2D: u32 = 3;
    let Some(device) = card() else {
        eprintln!("no AMD render node; skipping the tiling check");
        return;
    };
    let gfx = device.info().details.gfx_version;
    // The number a guest on this card would send: SW_MODE up to GFX11, Addr3SwizzleMode from GFX12,
    // whose tiling field has no room for the older number.
    let mode = if gfx.0 >= 12 { GFX12_64KB_2D } else { SW_64KB_R_X };
    eprintln!("the card is GFX {}.{}, so the mode is {mode}", gfx.0, gfx.1);
    let buffer = tiling::host_buffer(mode, gfx);
    assert_ne!(buffer.tiling_info, 0, "a mode this card's tiling field can't hold proves nothing");
    let handle = create_buffer(&device, 0x10_0000, 0x1_0000, buffer.domain, buffer.cpu_access).unwrap();
    set_buffer_tiling(&device, handle, buffer.tiling_info).unwrap();
    assert_eq!(buffer_tiling(&device, handle).unwrap(), buffer.tiling_info);
    close_buffer(&device, handle);
    let config = device.info().details.gb_addr_config.unwrap_or(0);
    assert!(tiling::modifier(mode, gfx, config, Some(4)).is_some());
}

/// The clock notes a guest's run gets on each side, on each engine with a fence writer: both times
/// are written, in order, in the clock amdgpu reports. Runs sent together by one client also land
/// close together, well under the gap that `share` takes for someone else's work.
#[test]
fn each_engine_notes_its_clock_at_both_ends_of_a_run() {
    const RUNS: usize = 32;
    const HW_IP_COMPUTE: u32 = 1;
    let Some(device) = card() else {
        eprintln!("no AMD render node; skipping the clock proof");
        return;
    };
    let info = device.info().clone();
    let align = info.va_alignment.max(PAGE);
    let rwx =
        MapFlags { readable: true, writable: true, executable: true, memory_type: MemoryType::Uncached };
    let ticks = |ticks: u64| (u128::from(ticks) * 1_000_000 / u128::from(info.counter_freq_khz)) as u64;
    for (engine, ip_type) in [(0, HW_IP_GFX), (1, HW_IP_COMPUTE), (2, HW_IP_DMA)] {
        let Some(writer) = guesthouse_backend_amd::fence_writer_for(ip_type, info.details.gfx_version.0)
        else {
            continue;
        };
        let make =
            || guesthouse_backend_amd::create_buffer(&device, PAGE, align, DOMAIN_GTT, CpuAccess::Required);
        let (ib, times) = (make().unwrap(), make().unwrap());
        let ib_va = info.va_start + 0x900_000 + engine * 0x200_000;
        let times_va = ib_va + 0x100_000;
        guesthouse_backend_amd::map_buffer(&device, ib, ib_va, 0, PAGE, rwx).unwrap();
        guesthouse_backend_amd::map_buffer(&device, times, times_va, 0, PAGE, rwx).unwrap();
        let mut ib_cpu = device.map_cpu(ib, PAGE as usize).unwrap();
        let mut times_cpu = device.map_cpu(times, PAGE as usize).unwrap();
        times_cpu.write_dwords(&[0; RUNS * 4]);
        for run in 0..RUNS {
            for (half, stamp) in [(0, Stamp::Start), (1, Stamp::End)] {
                let at = times_va + (run * 16 + half * 8) as u64;
                let words = guesthouse_backend_amd::stamp_words(writer, stamp, at);
                for (index, word) in words.iter().enumerate() {
                    ib_cpu.write_u32((run * 2 + half) * 32 + index * 4, *word);
                }
            }
        }
        let context = Context::create(&device).unwrap();
        let before = device.gpu_clock().unwrap();
        let mut done = Vec::new();
        for run in 0..RUNS {
            let ibs = [0, 1].map(|half| Ib { address: ib_va + ((run * 2 + half) * 32) as u64, bytes: 32 });
            let syncobj = Syncobj::create(&device).unwrap();
            guesthouse_backend_amd::submit_all(
                &device,
                &context,
                ip_type,
                &ibs,
                &[ib, times],
                None,
                &syncobj,
            )
            .unwrap();
            done.push(syncobj);
        }
        for syncobj in &done {
            let event = syncobj.arm_eventfd(&device).unwrap();
            assert!(guesthouse_backend_amd::wait_eventfd(&event, 2000).unwrap(), "did not complete");
            syncobj.destroy(&device);
        }
        let after = device.gpu_clock().unwrap();
        let read =
            |at: usize| u64::from(times_cpu.read_u32(at)) | u64::from(times_cpu.read_u32(at + 4)) << 32;
        let mut gaps = Vec::new();
        let mut last_end = 0;
        for run in 0..RUNS {
            let (started, ended) = (ticks(read(run * 16)), ticks(read(run * 16 + 8)));
            assert!(started > 0 && ended > 0, "engine family {ip_type}, run {run}: both times written");
            assert!(
                before <= started && started <= ended && ended <= after,
                "engine family {ip_type}, run {run}: {before} {started} {ended} {after}"
            );
            if run > 0 {
                gaps.push(started.saturating_sub(last_end));
            }
            last_end = ended;
        }
        gaps.sort_unstable();
        let (middle, most) = (gaps[gaps.len() / 2], gaps[gaps.len() - 1]);
        eprintln!("engine family {ip_type}: one client's runs {middle} ns apart, at most {most} ns");
        assert!(most < 50_000, "engine family {ip_type}: runs sent together land {most} ns apart");
        context.destroy(&device);
        for (buffer, va) in [(ib, ib_va), (times, times_va)] {
            guesthouse_backend_amd::unmap_buffer(&device, buffer, va, PAGE).unwrap();
            guesthouse_backend_amd::close_buffer(&device, buffer);
        }
    }
}
