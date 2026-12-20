// SPDX-License-Identifier: GPL-2.0-or-later

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::Duration;

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
use super::exit::apply_isv1_extend;
use super::*;
use crate::psci::{PSCI_0_2_FN64_CPU_SUSPEND, PsciCoordinator, VcpuPowerState};
use crate::traits::VcpuExitCounts;

#[test]
fn pause_resume_barrier_advances_vtimer_offset_and_handles_off_vcpus() {
    let initial_offset = 10_000u64;
    let sync = Arc::new(VmSyncState::new(2, initial_offset));
    let psci = Arc::new(PsciCoordinator::new(2, Arc::new(|| {})));

    // vCPU 1 is `Off` and parked; vCPU 0 is running in a mock loop.
    sync.set_parked(1, true);

    let sync_t0 = Arc::clone(&sync);
    let psci_t0 = Arc::clone(&psci);
    let entered_pause = Arc::new(AtomicBool::new(false));
    let entered_clone = Arc::clone(&entered_pause);

    let t0 = thread::spawn(move || {
        while !psci_t0.is_shutting_down() {
            if sync_t0.wait_if_paused(0, &psci_t0) {
                entered_clone.store(true, Ordering::Release);
                break;
            }
            thread::yield_now();
        }
    });

    // Pause must return cleanly even though vCPU 1 is `Off`.
    sync.stop(&psci).unwrap();
    assert!(sync.is_paused());
    assert_eq!(psci.state(0), VcpuPowerState::Paused);
    assert_eq!(psci.state(1), VcpuPowerState::Off);

    let status = sync.vm_status(&psci);
    assert!(!status.running);
    assert!(status.paused);
    assert_eq!(status.online_vcpus, 1);
    assert_eq!(status.total_vcpus, 2);

    thread::sleep(Duration::from_millis(5));
    sync.cont().unwrap();
    assert!(!sync.is_paused());
    t0.join().unwrap();

    assert!(entered_pause.load(Ordering::Acquire));
    #[cfg(target_os = "macos")]
    assert!(sync.vtimer_offset() > initial_offset);
    assert_eq!(psci.state(0), VcpuPowerState::Running);
    assert_eq!(psci.state(1), VcpuPowerState::Off);
}

#[test]
fn accel_stats_aggregates_tso_wfi_and_psci_suspends() {
    let sync = VmSyncState::new(2, 0);
    let psci = PsciCoordinator::new(2, Arc::new(|| {}));

    sync.telemetry(0).unwrap().tso_enabled.store(true, Ordering::Relaxed);
    sync.telemetry(0).unwrap().wfi_time_ticks.store(1_000_000, Ordering::Relaxed);
    sync.telemetry(0).unwrap().exec_time_ticks.store(2_000_000, Ordering::Relaxed);
    assert_eq!(psci.try_fast_cpu_suspend(0, u64::from(PSCI_0_2_FN64_CPU_SUSPEND), 0), Some(0));

    let stats = sync.accel_stats(&psci);
    assert!(stats.tso_enabled);
    assert_eq!(stats.online_vcpus, 1);
    assert_eq!(stats.total_vcpus, 2);
    assert_eq!(stats.psci_suspend_count, 1);
    assert!(stats.wfi_time_ns > 0);
    assert_eq!(stats.vcpus.len(), 2);
    assert!(stats.vcpus[0].online);
    assert!(!stats.vcpus[1].online);
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[test]
fn isv1_sign_extension_respects_sf_bit() {
    assert_eq!(apply_isv1_extend(0x80, 1, false, false), 0x80);
    assert_eq!(apply_isv1_extend(0x80, 1, true, false), 0xffff_ff80);
    assert_eq!(apply_isv1_extend(0x80, 1, true, true), 0xffff_ffff_ffff_ff80);
    assert_eq!(apply_isv1_extend(0x8000, 2, true, false), 0xffff_8000);
    assert_eq!(apply_isv1_extend(0x8000, 2, true, true), 0xffff_ffff_ffff_8000);
    assert_eq!(apply_isv1_extend(0x8000_0000, 4, true, true), 0xffff_ffff_8000_0000);
}

#[test]
fn default_run_config_enables_tso_and_boots_pflash0_with_dtb() {
    let cfg = VcpuRunConfig::default();
    assert!(cfg.tso);
    assert!(cfg.require_tso);
    assert_eq!(cfg.entry_pc, PFLASH0_BASE);
    assert_eq!(cfg.boot_x0, DTB_GPA);

    let ram = Arc::new(GuestMemory::new_shm(crate::layout::RAM_BASE, crate::layout::HOST_PAGE_SIZE).unwrap());
    ram.write_u32_le(crate::layout::RAM_BASE + 0x10, 0xd503_201f).unwrap();
    let rom = Arc::new(PFlashRom::from_bytes(&0x1400_0001u32.to_le_bytes()).unwrap());
    let phys = GuestPhysMap::new(ram, Some(rom));
    let mut buf = [0u8; 4];
    assert!(phys.read_phys(PFLASH0_BASE, &mut buf));
    assert_eq!(u32::from_le_bytes(buf), 0x1400_0001);
    assert!(phys.read_phys(crate::layout::RAM_BASE + 0x10, &mut buf));
    assert_eq!(u32::from_le_bytes(buf), 0xd503_201f);
    assert!(!phys.read_phys(0x0900_0000, &mut buf));
}

#[test]
fn start_gate_serializes_vcpu_init_in_ascending_index_order() {
    let gate = Arc::new(StartGate::new());
    let order = Arc::new(Mutex::new(Vec::new()));
    let n = 8u32;

    // Spawn in reverse order with small jitter so threads race hard on the gate.
    let mut handles = Vec::new();
    for idx in (0..n).rev() {
        let g = Arc::clone(&gate);
        let o = Arc::clone(&order);
        handles.push(thread::spawn(move || {
            if idx % 2 == 0 {
                thread::sleep(Duration::from_millis(1));
            }
            assert!(g.wait_turn(idx));
            o.lock().unwrap().push(idx);
            assert!(g.finish_ok_and_wait_go());
        }));
    }

    assert_eq!(gate.wait_all_and_release(n), None);
    for h in handles {
        h.join().unwrap();
    }
    assert_eq!(*order.lock().unwrap(), vec![0, 1, 2, 3, 4, 5, 6, 7]);
}

#[test]
fn start_gate_propagates_failure_without_deadlock() {
    let gate = Arc::new(StartGate::new());
    let inited = Arc::new(Mutex::new(Vec::new()));
    let n = 6u32;

    let mut handles = Vec::new();
    for idx in (0..n).rev() {
        let g = Arc::clone(&gate);
        let ran = Arc::clone(&inited);
        handles.push(thread::spawn(move || {
            if !g.wait_turn(idx) {
                return;
            }
            ran.lock().unwrap().push(idx);
            if idx == 2 {
                g.finish_err("vcpu 2 failed".to_string());
                return;
            }
            assert!(!g.finish_ok_and_wait_go());
        }));
    }

    assert_eq!(gate.wait_all_and_release(n).as_deref(), Some("vcpu 2 failed"));
    for h in handles {
        h.join().unwrap();
    }
    assert_eq!(*inited.lock().unwrap(), vec![0, 1, 2]);
}

#[test]
fn sample_accel_stats_triggers_live_vcpu_refresh_and_skips_off_vcpus() {
    let sync = Arc::new(VmSyncState::new(2, 0));
    let psci = Arc::new(PsciCoordinator::new(2, Arc::new(|| {})));

    sync.register_vcpu_id(0, 100);
    sync.register_vcpu_id(1, 101);
    sync.telemetry(0).unwrap().tso_enabled.store(true, Ordering::Relaxed);
    sync.telemetry(1).unwrap().tso_enabled.store(true, Ordering::Relaxed);
    // vCPU 1 is Off/parked and must NOT be kicked.
    sync.set_parked(1, true);

    assert!(sync.tso_enabled(&psci));

    let wake = Arc::new((Mutex::new(false), Condvar::new()));
    let sync_t = Arc::clone(&sync);
    let wake_t = Arc::clone(&wake);
    let worker = thread::spawn(move || {
        let (mu, cv) = &*wake_t;
        let mut g = mu.lock().unwrap();
        while !*g {
            g = cv.wait(g).unwrap();
        }
        let req_gen = sync_t.telemetry_sample_gen();
        let tel = sync_t.telemetry(0).unwrap();
        tel.exec_time_ticks.store(4_000_000, Ordering::Relaxed);
        tel.wfi_time_ticks.store(3_000_000, Ordering::Relaxed);
        tel.thread_cpu_ns.store(123_456, Ordering::Relaxed);
        tel.store_exit_counts(&VcpuExitCounts {
            mmio_isv1: 42,
            sysreg: 7,
            sysreg_unknown: 1,
            last_unknown_sysreg: 0x1234,
            canceled: 1,
            ..VcpuExitCounts::default()
        });
        sync_t.publish_telemetry_sample(0, req_gen);
    });

    let mut kicked = Vec::new();
    let wake_kick = Arc::clone(&wake);
    let stats = sync.sample_accel_stats_with_kick(&psci, Duration::from_millis(500), |ids| {
        kicked.extend_from_slice(ids);
        let (mu, cv) = &*wake_kick;
        *mu.lock().unwrap() = true;
        cv.notify_all();
    });
    worker.join().unwrap();

    assert_eq!(kicked, vec![100], "only active unparked vCPU 0 should be kicked");
    assert!(stats.tso_enabled);
    assert!(stats.vcpus[0].wfi_time_ns > 0);
    assert_eq!(stats.vcpus[0].thread_cpu_ns, 123_456);
    assert_eq!(stats.vcpus[0].exits.mmio_isv1, 42);
    assert_eq!(stats.vcpus[0].exits.sysreg_unknown, 1);
    assert_eq!(stats.vcpus[0].exits.last_unknown_sysreg, 0x1234);
    assert_eq!(stats.vcpus[1].wfi_time_ns, 0);
}
