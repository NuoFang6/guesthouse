// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.0
//! Per-vCPU Apple `Hypervisor.framework` execution engine.
//!
//! Spawns one OS thread per vCPU with macOS latency QoS tier 0 + precedence 6, configures
//! `ACTLR_EL1.EnTSO`, unified `vtimer_offset`, clean ID registers (advertising `PMUVer=1`,
//! clearing SVE and AMU while preserving `GIC=1` and clamping `PARange` to 40-bit IPA), and
//! handles all ARM64 VM exits (`WFI`/`WFE`, `HVC64`/`SMC64` PSCI 1.1 with always-on
//! `CPU_SUSPEND` fast path, `MSR`/`MRS` sysreg traps, `ISV=1` and `ISV=0` DataAborts) plus
//! synchronous pause/resume barriers and on-demand per-vCPU acceleration telemetry.

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
mod exit;
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
mod run;
mod sync;
#[cfg(test)]
mod tests;

use std::sync::Arc;
#[cfg(target_os = "macos")]
use std::sync::OnceLock;
#[cfg(target_os = "macos")]
use std::sync::atomic::{AtomicBool, Ordering};
#[cfg(any(test, all(target_os = "macos", target_arch = "aarch64")))]
use std::sync::{Condvar, Mutex};

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
pub use run::{VcpuManager, VcpuStartGuard};
pub use sync::{DEFAULT_STOP_TIMEOUT, VcpuTelemetry, VmSyncState};

use crate::firmware::PFlashRom;
use crate::layout::{DTB_GPA, PFLASH0_BASE};
use crate::mem::{GuestMemory, GuestPhysReader};
use crate::psci::{ExitReason, PsciCoordinator, VcpuPowerState};

/// Default reset `CPSR` / `PSTATE`: EL1h (`0b0101`) with D, A, I, F interrupts masked (`0x3c5`).
pub const RESET_CPSR_EL1H: u64 = 0x3c5;
/// Apple Silicon / QEMU boot `SCTLR_EL1` (MMU off, caches off, RES1 bits + `SPAN=1`).
pub const RESET_SCTLR_EL1: u64 = 0x3090_0180;

/// Configuration parameters for launching the vCPU thread pool.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VcpuRunConfig {
    /// Number of vCPUs (`1..=64`).
    pub num_vcpus: u32,
    /// Boot entry PC for vCPU 0 (default [`PFLASH0_BASE`] = `0x0000_0000` for EDK2).
    pub entry_pc: u64,
    /// Initial `X0` value for vCPU 0 (default [`DTB_GPA`] = `0x4000_0000`).
    pub boot_x0: u64,
    /// Request Apple Silicon `ACTLR_EL1.EnTSO` memory ordering on every vCPU (default `true`).
    pub tso: bool,
    /// Fail VM startup if `tso == true` and the host refuses `ACTLR_EL1.EnTSO` (default `true`).
    pub require_tso: bool,
    /// `ID_AA64MMFR0_EL1.PARange` upper clamp (`1` = 36-bit IPA, `2` = 40-bit IPA).
    pub parange_encoding: u64,
}

impl Default for VcpuRunConfig {
    fn default() -> Self {
        Self {
            num_vcpus: 4,
            entry_pc: PFLASH0_BASE,
            boot_x0: DTB_GPA,
            tso: true,
            require_tso: true,
            parange_encoding: crate::layout::IpaLayout::IPA40.parange_encoding,
        }
    }
}

/// Composite guest physical reader combining main RAM and optional read-only `pflash0` ROM
/// for Stage-1 page-table walks and `ISV=0` instruction fetches.
pub struct GuestPhysMap {
    ram: Arc<GuestMemory>,
    pflash0: Option<Arc<PFlashRom>>,
}

impl GuestPhysMap {
    pub fn new(ram: Arc<GuestMemory>, pflash0: Option<Arc<PFlashRom>>) -> Self {
        Self { ram, pflash0 }
    }
}

impl GuestPhysReader for GuestPhysMap {
    fn read_phys(&self, ipa: u64, buf: &mut [u8]) -> bool {
        if self.ram.read_phys(ipa, buf) {
            return true;
        }
        if let Some(ref rom) = self.pflash0 {
            return rom.read_phys(ipa, buf);
        }
        false
    }
}

// ---------------------------------------------------------------------------
// macOS Mach timebase & vCPU thread QoS tier 0 (matching QEMU patch 0011)
// ---------------------------------------------------------------------------

#[cfg(target_os = "macos")]
#[repr(C)]
struct MachTimebaseInfo {
    numer: u32,
    denom: u32,
}

#[cfg(target_os = "macos")]
#[repr(C)]
struct ThreadLatencyQosPolicyData {
    thread_latency_qos_tier: i32,
}

#[cfg(target_os = "macos")]
#[repr(C)]
struct ThreadPrecedencePolicyData {
    importance: i32,
}

#[cfg(target_os = "macos")]
const THREAD_PRECEDENCE_POLICY: u32 = 3;
#[cfg(target_os = "macos")]
const THREAD_LATENCY_QOS_POLICY: u32 = 7;
#[cfg(target_os = "macos")]
const LATENCY_QOS_TIER_0: i32 = (0xFF << 16) | 1;
#[cfg(target_os = "macos")]
const LATENCY_QOS_TIER_UNSPECIFIED: i32 = 0;

#[cfg(target_os = "macos")]
unsafe extern "C" {
    fn mach_absolute_time() -> u64;
    fn mach_timebase_info(info: *mut MachTimebaseInfo) -> libc::kern_return_t;
    fn pthread_mach_thread_np(thread: libc::pthread_t) -> libc::mach_port_t;
    fn thread_policy_set(
        thread: libc::mach_port_t,
        flavor: u32,
        policy_info: *mut i32,
        policy_info_cnt: u32,
    ) -> libc::kern_return_t;
    fn thread_policy_get(
        thread: libc::mach_port_t,
        flavor: u32,
        policy_info: *mut i32,
        policy_info_cnt: *mut u32,
        get_default: *mut i32,
    ) -> libc::kern_return_t;
}

/// Current host monotonic counter in `mach_absolute_time()` ticks.
#[inline]
pub fn host_counter_ticks() -> u64 {
    #[cfg(target_os = "macos")]
    {
        // SAFETY: `mach_absolute_time` takes no pointers and is thread-safe.
        unsafe { mach_absolute_time() }
    }
    #[cfg(not(target_os = "macos"))]
    {
        0
    }
}

/// Convert `mach_absolute_time()` ticks into nanoseconds without u64 overflow.
pub fn mach_ticks_to_ns(ticks: u64) -> u64 {
    #[cfg(target_os = "macos")]
    {
        static TIMEBASE: OnceLock<(u32, u32)> = OnceLock::new();
        let &(numer, denom) = TIMEBASE.get_or_init(|| {
            let mut info = MachTimebaseInfo { numer: 1, denom: 1 };
            // SAFETY: `info` is a valid writable local.
            let kr = unsafe { mach_timebase_info(&mut info) };
            if kr == libc::KERN_SUCCESS && info.denom != 0 { (info.numer, info.denom) } else { (1, 1) }
        });
        ((u128::from(ticks) * u128::from(numer)) / u128::from(denom)) as u64
    }
    #[cfg(not(target_os = "macos"))]
    {
        ticks
    }
}

/// Per-thread CPU time consumed by the calling OS thread in nanoseconds (`CLOCK_THREAD_CPUTIME_ID`).
#[inline]
pub fn current_thread_cpu_ns() -> u64 {
    let mut ts = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    // SAFETY: `ts` is a valid writable POSIX `timespec`.
    let rc = unsafe { libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &mut ts) };
    if rc != 0 || ts.tv_sec < 0 || ts.tv_nsec < 0 {
        return 0;
    }
    (ts.tv_sec as u64).saturating_mul(1_000_000_000).saturating_add(ts.tv_nsec as u64)
}

/// Apply `THREAD_LATENCY_QOS_POLICY` (`LATENCY_QOS_TIER_0`) and `THREAD_PRECEDENCE_POLICY`
/// (`importance = 6`) to the calling vCPU thread so macOS does not coalesce guest timer wakes.
pub fn apply_vcpu_thread_qos() -> bool {
    #[cfg(target_os = "macos")]
    {
        static WARNED: AtomicBool = AtomicBool::new(false);
        // SAFETY: `pthread_self` and `pthread_mach_thread_np` query the current thread's port.
        let mach_thread = unsafe { pthread_mach_thread_np(libc::pthread_self()) };

        let mut want = ThreadLatencyQosPolicyData { thread_latency_qos_tier: LATENCY_QOS_TIER_0 };
        let mut got = ThreadLatencyQosPolicyData { thread_latency_qos_tier: LATENCY_QOS_TIER_UNSPECIFIED };
        let mut precedence = ThreadPrecedencePolicyData { importance: 6 };
        let mut count: u32 = 1;
        let mut get_default: i32 = 0;

        // SAFETY: policy structs are single `i32` fields (`count = 1`) matching Mach ABI.
        let mut kr = unsafe {
            thread_policy_set(mach_thread, THREAD_LATENCY_QOS_POLICY, (&raw mut want).cast::<i32>(), 1)
        };
        if kr == libc::KERN_SUCCESS {
            // SAFETY: valid writable locals.
            kr = unsafe {
                thread_policy_get(
                    mach_thread,
                    THREAD_LATENCY_QOS_POLICY,
                    (&raw mut got).cast::<i32>(),
                    &mut count,
                    &mut get_default,
                )
            };
        }
        // SAFETY: valid policy struct (`count = 1`).
        let kp = unsafe {
            thread_policy_set(mach_thread, THREAD_PRECEDENCE_POLICY, (&raw mut precedence).cast::<i32>(), 1)
        };

        let ok = kr == libc::KERN_SUCCESS
            && got.thread_latency_qos_tier == LATENCY_QOS_TIER_0
            && kp == libc::KERN_SUCCESS;
        if !ok && !WARNED.swap(true, Ordering::Relaxed) {
            eprintln!(
                "guesthouse-vmm: vCPU latency QoS tier 0 not taken (kr={kr}, tier=0x{:x}, prec_kr={kp})",
                got.thread_latency_qos_tier
            );
        }
        ok
    }
    #[cfg(not(target_os = "macos"))]
    {
        true
    }
}

/// Serializes `hv_vcpu_create()` in strictly ascending `vcpu_idx` order (`0..num_vcpus`)
/// so Apple's in-kernel GICv3 assigns sequential redistributor slots matching `MADT GICC`,
/// and holds all vCPUs until every vCPU has finished creation before entering `hv_vcpu_run()`.
#[cfg(any(test, all(target_os = "macos", target_arch = "aarch64")))]
struct StartGate {
    state: Mutex<StartGateState>,
    cvar: Condvar,
}

#[cfg(any(test, all(target_os = "macos", target_arch = "aarch64")))]
struct StartGateState {
    next_init_idx: u32,
    ready_count: u32,
    failed: Option<String>,
    go: bool,
}

#[cfg(any(test, all(target_os = "macos", target_arch = "aarch64")))]
impl StartGate {
    fn new() -> Self {
        Self {
            state: Mutex::new(StartGateState { next_init_idx: 0, ready_count: 0, failed: None, go: false }),
            cvar: Condvar::new(),
        }
    }

    /// Wait until all lower-indexed vCPUs have finished init. Returns `false` if an earlier
    /// vCPU already failed so this thread can abort immediately.
    fn wait_turn(&self, vcpu_idx: u32) -> bool {
        let mut st = self.state.lock().unwrap();
        while st.next_init_idx != vcpu_idx && st.failed.is_none() {
            st = self.cvar.wait(st).unwrap();
        }
        st.failed.is_none()
    }

    /// Signal that this vCPU finished init successfully, release the next vCPU's turn, and
    /// wait for the main thread's release signal. Returns `false` if any vCPU failed.
    fn finish_ok_and_wait_go(&self) -> bool {
        let mut st = self.state.lock().unwrap();
        st.ready_count += 1;
        st.next_init_idx += 1;
        self.cvar.notify_all();
        while !st.go {
            st = self.cvar.wait(st).unwrap();
        }
        st.failed.is_none()
    }

    /// Record an initialization error and wake all waiting vCPUs and the spawning thread.
    fn finish_err(&self, err: String) {
        let mut st = self.state.lock().unwrap();
        if st.failed.is_none() {
            st.failed = Some(err);
        }
        st.next_init_idx += 1;
        self.cvar.notify_all();
    }

    /// Abort startup (e.g. if spawning a later vCPU thread failed) so all already-spawned
    /// threads exit immediately instead of waiting forever on the gate.
    #[cfg(any(test, all(target_os = "macos", target_arch = "aarch64")))]
    fn abort(&self, err: String) {
        let mut st = self.state.lock().unwrap();
        if st.failed.is_none() {
            st.failed = Some(err);
        }
        st.go = true;
        self.cvar.notify_all();
    }

    /// Wait until all `num_vcpus` are ready or any vCPU fails, leaving threads parked at the
    /// gate on success until [`Self::release`] is called. On failure, wakes all threads immediately.
    fn wait_all_ready(&self, num_vcpus: u32) -> Option<String> {
        let mut st = self.state.lock().unwrap();
        while st.ready_count < num_vcpus && st.failed.is_none() {
            st = self.cvar.wait(st).unwrap();
        }
        if st.failed.is_some() {
            st.go = true;
            self.cvar.notify_all();
        }
        st.failed.clone()
    }

    /// Release all parked vCPU threads so guest execution begins.
    fn release(&self) {
        let mut st = self.state.lock().unwrap();
        st.go = true;
        self.cvar.notify_all();
    }

    /// Wait until all `num_vcpus` are ready or any vCPU fails, then release all threads.
    #[cfg(test)]
    fn wait_all_and_release(&self, num_vcpus: u32) -> Option<String> {
        let err = self.wait_all_ready(num_vcpus);
        if err.is_none() {
            self.release();
        }
        err
    }
}

/// Returns `true` when the vCPU thread must park / consume a pending `PSCI CPU_ON`
/// transition and run `reset_vcpu_for_entry` before entering the active execution loop.
///
/// Checking both `after_cpu_off` and `VcpuPowerState::Starting` closes the SMP race where
/// another vCPU calls `CPU_ON` immediately after `CPU_OFF` before the target returns to the
/// outer lifecycle loop.
#[inline]
pub(crate) fn should_wait_and_reset_for_cpu_on(
    psci: &PsciCoordinator,
    vcpu_idx: u32,
    after_cpu_off: bool,
) -> bool {
    after_cpu_off || matches!(psci.state(vcpu_idx), VcpuPowerState::Off | VcpuPowerState::Starting { .. })
}

/// Join all vCPU thread handles, propagating any thread panic or unexpected exit without an
/// explicit shutdown reason as [`ExitReason::Fatal`] (never silently returning `Quit`).
pub(crate) fn join_vcpu_handles(
    handles: Vec<(u32, std::thread::JoinHandle<()>)>,
    psci: &PsciCoordinator,
) -> ExitReason {
    let mut fatal_err: Option<String> = None;
    for (vcpu_idx, h) in handles {
        if let Err(payload) = h.join() {
            let detail = payload
                .downcast_ref::<&str>()
                .copied()
                .or_else(|| payload.downcast_ref::<String>().map(String::as_str))
                .unwrap_or("thread panicked");
            let msg = format!("vCPU {vcpu_idx} thread panicked: {detail}");
            psci.request_shutdown(ExitReason::Fatal(msg.clone()));
            if fatal_err.is_none() {
                fatal_err = Some(msg);
            }
        }
    }
    if let Some(msg) = fatal_err {
        return ExitReason::Fatal(msg);
    }
    psci.exit_reason().unwrap_or_else(|| {
        ExitReason::Fatal("vCPU threads exited unexpectedly without shutdown reason".into())
    })
}
