// SPDX-License-Identifier: GPL-2.0-or-later
//! Per-vCPU Apple `Hypervisor.framework` execution engine.
//!
//! Spawns one OS thread per vCPU with macOS latency QoS tier 0 + precedence 6, configures
//! `ACTLR_EL1.EnTSO`, unified `vtimer_offset`, clean ID registers (advertising `PMUVer=1`,
//! clearing SVE and AMU while preserving `GIC=1` and clamping `PARange` to 40-bit IPA), and
//! handles all ARM64 VM exits (`WFI`/`WFE`, `HVC64`/`SMC64` PSCI 1.1 with always-on
//! `CPU_SUSPEND` fast path, `MSR`/`MRS` sysreg traps, `ISV=1` and `ISV=0` DataAborts) plus
//! synchronous pause/resume barriers and on-demand per-vCPU acceleration telemetry.

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

use crate::firmware::PFlashRom;
use crate::layout::{DTB_GPA, PFLASH0_BASE};
use crate::mem::{GuestMemory, GuestPhysReader};
use crate::psci::{ExitReason, PsciCoordinator, VcpuPowerState};
use crate::traits::{AccelStats, VcpuAccelStats, VcpuExitCounts, VmStatus};

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
use std::thread::{self, JoinHandle};

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
use guesthouse_hvf_sys::{ACTLR_EL1_ENTSO, HvError, Vcpu, VcpuConfig, VcpuExit, VcpuExitException, Vm, sys};

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
use crate::isv0::{FaultContext, Stage1MmuState, VcpuRegAccess, emulate_isv0, translate_va_to_ipa};
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
use crate::mmio::MmioRouter;
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
use crate::psci::PsciAction;

/// Default reset `CPSR` / `PSTATE`: EL1h (`0b0101`) with D, A, I, F interrupts masked (`0x3c5`).
pub const RESET_CPSR_EL1H: u64 = 0x3c5;
/// Apple Silicon / QEMU boot `SCTLR_EL1` (MMU off, caches off, RES1 bits + `SPAN=1`).
pub const RESET_SCTLR_EL1: u64 = 0x3090_0180;

// ARM64 Exception Classes (`ESR_EL2.EC`, bits [31:26]).
const EC_WFX_TRAP: u8 = 0x01;
const EC_AA64_HVC: u8 = 0x16;
const EC_AA64_SMC: u8 = 0x17;
const EC_SYSTEM_REGISTER_TRAP: u8 = 0x18;
const EC_DATA_ABORT_LOWER_EL: u8 = 0x24;

// `ESR_EL2` sysreg trap field encoding (`SYSREG(op0, op1, crn, crm, op2)`).
const fn encode_esr_sysreg(op0: u32, op1: u32, crn: u32, crm: u32, op2: u32) -> u32 {
    (op0 << 20) | (op2 << 17) | (op1 << 14) | (crn << 10) | (crm << 1)
}

const ESR_SYSREG_MASK: u32 = encode_esr_sysreg(0x3, 0x7, 0xf, 0xf, 0x7);
const ESR_SYSREG_ACTLR_EL1: u32 = encode_esr_sysreg(3, 0, 1, 0, 1);
const ESR_SYSREG_OSLAR_EL1: u32 = encode_esr_sysreg(2, 0, 1, 0, 4);
const ESR_SYSREG_OSLSR_EL1: u32 = encode_esr_sysreg(2, 0, 1, 1, 4);
const ESR_SYSREG_OSDLR_EL1: u32 = encode_esr_sysreg(2, 0, 1, 3, 4);
const ESR_SYSREG_MDCCINT_EL1: u32 = encode_esr_sysreg(2, 0, 0, 2, 0);
const ESR_SYSREG_MDSCR_EL1: u32 = encode_esr_sysreg(2, 0, 0, 2, 2);
const ESR_SYSREG_MDCCSR_EL0: u32 = encode_esr_sysreg(2, 3, 0, 1, 0);
const ESR_SYSREG_CNTV_CTL_EL0: u32 = encode_esr_sysreg(3, 3, 14, 3, 1);
const ESR_SYSREG_CNTV_CVAL_EL0: u32 = encode_esr_sysreg(3, 3, 14, 3, 2);
const ESR_SYSREG_CNTP_TVAL_EL0: u32 = encode_esr_sysreg(3, 3, 14, 2, 0);
const ESR_SYSREG_CNTP_CTL_EL0: u32 = encode_esr_sysreg(3, 3, 14, 2, 1);
const ESR_SYSREG_CNTP_CVAL_EL0: u32 = encode_esr_sysreg(3, 3, 14, 2, 2);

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
}

impl Default for VcpuRunConfig {
    fn default() -> Self {
        Self {
            num_vcpus: 4,
            entry_pc: PFLASH0_BASE,
            boot_x0: DTB_GPA,
            tso: true,
            require_tso: true,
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
            if kr == libc::KERN_SUCCESS && info.denom != 0 {
                (info.numer, info.denom)
            } else {
                (1, 1)
            }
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
    (ts.tv_sec as u64)
        .saturating_mul(1_000_000_000)
        .saturating_add(ts.tv_nsec as u64)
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
        let mut got =
            ThreadLatencyQosPolicyData { thread_latency_qos_tier: LATENCY_QOS_TIER_UNSPECIFIED };
        let mut precedence = ThreadPrecedencePolicyData { importance: 6 };
        let mut count: u32 = 1;
        let mut get_default: i32 = 0;

        // SAFETY: policy structs are single `i32` fields (`count = 1`) matching Mach ABI.
        let mut kr = unsafe {
            thread_policy_set(
                mach_thread,
                THREAD_LATENCY_QOS_POLICY,
                (&raw mut want).cast::<i32>(),
                1,
            )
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
            thread_policy_set(
                mach_thread,
                THREAD_PRECEDENCE_POLICY,
                (&raw mut precedence).cast::<i32>(),
                1,
            )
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

// ---------------------------------------------------------------------------
// Pause/Resume Barrier, Unified vTimer Offset, and Per-vCPU Telemetry
// ---------------------------------------------------------------------------

struct PauseState {
    paused: bool,
    paused_at_ticks: u64,
    parked: Vec<bool>,
    exited: Vec<bool>,
}

/// Per-vCPU lock-free telemetry atomics updated on the owning vCPU thread.
pub struct VcpuTelemetry {
    pub exec_time_ticks: AtomicU64,
    pub wfi_time_ticks: AtomicU64,
    pub thread_cpu_ns: AtomicU64,
    pub tso_enabled: AtomicBool,
    pub cntv_ctl_el0: AtomicU32,
    pub cntp_ctl_el0: AtomicU32,
    pub mmio_isv1: AtomicU64,
    pub mmio_isv0: AtomicU64,
    pub sysreg: AtomicU64,
    pub sysreg_unknown: AtomicU64,
    pub wfi: AtomicU64,
    pub wfe: AtomicU64,
    pub hvc: AtomicU64,
    pub smc: AtomicU64,
    pub vtimer: AtomicU64,
    pub canceled: AtomicU64,
    pub last_unknown_sysreg: AtomicU32,
    sampled_gen: AtomicU64,
}

impl Default for VcpuTelemetry {
    fn default() -> Self {
        Self {
            exec_time_ticks: AtomicU64::new(0),
            wfi_time_ticks: AtomicU64::new(0),
            thread_cpu_ns: AtomicU64::new(0),
            tso_enabled: AtomicBool::new(false),
            cntv_ctl_el0: AtomicU32::new(0),
            cntp_ctl_el0: AtomicU32::new(0),
            mmio_isv1: AtomicU64::new(0),
            mmio_isv0: AtomicU64::new(0),
            sysreg: AtomicU64::new(0),
            sysreg_unknown: AtomicU64::new(0),
            wfi: AtomicU64::new(0),
            wfe: AtomicU64::new(0),
            hvc: AtomicU64::new(0),
            smc: AtomicU64::new(0),
            vtimer: AtomicU64::new(0),
            canceled: AtomicU64::new(0),
            last_unknown_sysreg: AtomicU32::new(0),
            sampled_gen: AtomicU64::new(0),
        }
    }
}

impl VcpuTelemetry {
    /// Store a snapshot of thread-local exit counters with relaxed ordering.
    pub fn store_exit_counts(&self, exits: &VcpuExitCounts) {
        self.mmio_isv1.store(exits.mmio_isv1, Ordering::Relaxed);
        self.mmio_isv0.store(exits.mmio_isv0, Ordering::Relaxed);
        self.sysreg.store(exits.sysreg, Ordering::Relaxed);
        self.sysreg_unknown.store(exits.sysreg_unknown, Ordering::Relaxed);
        self.wfi.store(exits.wfi, Ordering::Relaxed);
        self.wfe.store(exits.wfe, Ordering::Relaxed);
        self.hvc.store(exits.hvc, Ordering::Relaxed);
        self.smc.store(exits.smc, Ordering::Relaxed);
        self.vtimer.store(exits.vtimer, Ordering::Relaxed);
        self.canceled.store(exits.canceled, Ordering::Relaxed);
        self.last_unknown_sysreg.store(exits.last_unknown_sysreg, Ordering::Relaxed);
    }

    /// Read the most recently flushed exit counters.
    pub fn load_exit_counts(&self) -> VcpuExitCounts {
        VcpuExitCounts {
            mmio_isv1: self.mmio_isv1.load(Ordering::Relaxed),
            mmio_isv0: self.mmio_isv0.load(Ordering::Relaxed),
            sysreg: self.sysreg.load(Ordering::Relaxed),
            sysreg_unknown: self.sysreg_unknown.load(Ordering::Relaxed),
            wfi: self.wfi.load(Ordering::Relaxed),
            wfe: self.wfe.load(Ordering::Relaxed),
            hvc: self.hvc.load(Ordering::Relaxed),
            smc: self.smc.load(Ordering::Relaxed),
            vtimer: self.vtimer.load(Ordering::Relaxed),
            canceled: self.canceled.load(Ordering::Relaxed),
            last_unknown_sysreg: self.last_unknown_sysreg.load(Ordering::Relaxed),
        }
    }
}

struct SampleWaiterGuard<'a>(&'a AtomicU32);

impl Drop for SampleWaiterGuard<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Release);
    }
}

/// Coordinates synchronous `stop()`/`cont()` barriers, unified `vtimer_offset` across all
/// vCPUs, active `hv_vcpu_t` handle tracking for `hv_vcpus_exit`, and on-demand telemetry sampling.
pub struct VmSyncState {
    num_vcpus: u32,
    vtimer_offset: AtomicU64,
    pause_requested: AtomicBool,
    sample_gen: AtomicU64,
    sample_waiters: AtomicU32,
    pause: Mutex<PauseState>,
    parked_cvar: Condvar,
    resume_cvar: Condvar,
    sample_cvar: Condvar,
    vcpu_ids: Mutex<Vec<Option<u64>>>,
    telemetry: Vec<VcpuTelemetry>,
}

impl VmSyncState {
    pub fn new(num_vcpus: u32, initial_vtimer_offset: u64) -> Self {
        let n = num_vcpus as usize;
        let mut telemetry = Vec::with_capacity(n);
        for _ in 0..n {
            telemetry.push(VcpuTelemetry::default());
        }
        Self {
            num_vcpus,
            vtimer_offset: AtomicU64::new(initial_vtimer_offset),
            pause_requested: AtomicBool::new(false),
            sample_gen: AtomicU64::new(0),
            sample_waiters: AtomicU32::new(0),
            pause: Mutex::new(PauseState {
                paused: false,
                paused_at_ticks: 0,
                parked: vec![false; n],
                exited: vec![false; n],
            }),
            parked_cvar: Condvar::new(),
            resume_cvar: Condvar::new(),
            sample_cvar: Condvar::new(),
            vcpu_ids: Mutex::new(vec![None; n]),
            telemetry,
        }
    }

    /// Current shared `vtimer_offset` (`CNTVCT_EL0 = mach_absolute_time() - vtimer_offset`).
    #[inline]
    pub fn vtimer_offset(&self) -> u64 {
        self.vtimer_offset.load(Ordering::Acquire)
    }

    /// Whether a host `stop()` pause is currently active.
    #[inline]
    pub fn is_paused(&self) -> bool {
        self.pause_requested.load(Ordering::Acquire)
    }

    /// Register a newly created `hv_vcpu_t` handle for `vcpu_idx`.
    pub fn register_vcpu_id(&self, vcpu_idx: u32, hv_id: u64) {
        if let Some(slot) = self.vcpu_ids.lock().unwrap().get_mut(vcpu_idx as usize) {
            *slot = Some(hv_id);
        }
    }

    /// Clear `hv_vcpu_t` handle on thread exit.
    pub fn unregister_vcpu_id(&self, vcpu_idx: u32) {
        if let Some(slot) = self.vcpu_ids.lock().unwrap().get_mut(vcpu_idx as usize) {
            *slot = None;
        }
    }

    /// Collect all currently live `hv_vcpu_t` handles.
    pub fn active_vcpu_ids(&self) -> Vec<u64> {
        self.vcpu_ids.lock().unwrap().iter().filter_map(|&id| id).collect()
    }

    /// Force immediate exit of all running vCPUs via `hv_vcpus_exit`.
    pub fn kick_all_vcpus(&self) {
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        {
            let ids = self.active_vcpu_ids();
            if !ids.is_empty() {
                let _ = Vm::exit_vcpus(&ids);
            }
        }
    }

    /// Mark `vcpu_idx` as parked (not executing guest instructions), e.g. while `Off`.
    pub fn set_parked(&self, vcpu_idx: u32, parked: bool) {
        let mut st = self.pause.lock().unwrap();
        if let Some(slot) = st.parked.get_mut(vcpu_idx as usize) {
            *slot = parked;
            if parked {
                self.parked_cvar.notify_all();
                self.sample_cvar.notify_all();
            }
        }
    }

    /// Mark `vcpu_idx` as exited so `stop()` and telemetry sampling never wait for terminated threads.
    pub fn mark_exited(&self, vcpu_idx: u32) {
        let mut st = self.pause.lock().unwrap();
        if let Some(slot) = st.exited.get_mut(vcpu_idx as usize) {
            *slot = true;
        }
        if let Some(slot) = st.parked.get_mut(vcpu_idx as usize) {
            *slot = true;
        }
        self.parked_cvar.notify_all();
        self.sample_cvar.notify_all();
    }

    /// If a pause is requested, park `vcpu_idx` until resumed or VM shutdown.
    /// Returns `true` if the vCPU actually waited on a pause (caller should refresh `vtimer_offset`).
    pub fn wait_if_paused(&self, vcpu_idx: u32, psci: &PsciCoordinator) -> bool {
        if !self.pause_requested.load(Ordering::Acquire) {
            return false;
        }
        let mut st = self.pause.lock().unwrap();
        if !st.paused {
            return false;
        }
        psci.mark_paused(vcpu_idx);
        if let Some(slot) = st.parked.get_mut(vcpu_idx as usize) {
            *slot = true;
        }
        self.parked_cvar.notify_all();
        self.sample_cvar.notify_all();
        while st.paused && !psci.is_shutting_down() {
            st = self.resume_cvar.wait(st).unwrap();
        }
        if let Some(slot) = st.parked.get_mut(vcpu_idx as usize) {
            *slot = false;
        }
        psci.mark_resumed(vcpu_idx);
        true
    }

    /// Synchronously pause all vCPUs and anchor the paused timestamp.
    pub fn stop(&self, psci: &PsciCoordinator) -> Result<(), String> {
        {
            let mut st = self.pause.lock().unwrap();
            if st.paused {
                return Ok(());
            }
            st.paused = true;
            st.paused_at_ticks = host_counter_ticks();
            self.pause_requested.store(true, Ordering::Release);
        }

        self.kick_all_vcpus();

        let mut st = self.pause.lock().unwrap();
        while st.paused && !psci.is_shutting_down() {
            let all_parked = (0..self.num_vcpus as usize).all(|i| st.parked[i] || st.exited[i]);
            if all_parked {
                break;
            }
            st = self.parked_cvar.wait(st).unwrap();
        }
        Ok(())
    }

    /// Resume all paused vCPUs, adjusting `vtimer_offset` so guest monotonic time did not jump.
    pub fn cont(&self) -> Result<(), String> {
        let mut st = self.pause.lock().unwrap();
        if !st.paused {
            return Ok(());
        }
        let delta = host_counter_ticks().saturating_sub(st.paused_at_ticks);
        self.vtimer_offset.fetch_add(delta, Ordering::AcqRel);
        st.paused = false;
        self.pause_requested.store(false, Ordering::Release);
        self.resume_cvar.notify_all();
        Ok(())
    }

    /// Wake any paused vCPUs or telemetry samplers when shutdown is requested.
    pub fn wake_for_shutdown(&self) {
        let mut st = self.pause.lock().unwrap();
        st.paused = false;
        self.pause_requested.store(false, Ordering::Release);
        self.resume_cvar.notify_all();
        self.parked_cvar.notify_all();
        self.sample_cvar.notify_all();
    }

    /// Current live telemetry sampling generation (checked with a single load in the vCPU loop).
    #[inline]
    pub fn telemetry_sample_gen(&self) -> u64 {
        self.sample_gen.load(Ordering::Acquire)
    }

    /// Record that `vcpu_idx` has flushed its live telemetry for generation `sample_gen`, waking
    /// any waiting `sample_accel_stats()` caller.
    #[inline]
    pub fn publish_telemetry_sample(&self, vcpu_idx: u32, sample_gen: u64) {
        if let Some(tel) = self.telemetry.get(vcpu_idx as usize) {
            tel.sampled_gen.store(sample_gen, Ordering::Release);
            if self.sample_waiters.load(Ordering::Acquire) > 0 {
                let _g = self.pause.lock().unwrap();
                self.sample_cvar.notify_all();
            }
        }
    }

    /// Access per-vCPU atomic telemetry slot.
    pub fn telemetry(&self, vcpu_idx: u32) -> Option<&VcpuTelemetry> {
        self.telemetry.get(vcpu_idx as usize)
    }

    /// Lock-free check whether TSO is active on online vCPUs without kicking any vCPU.
    pub fn tso_enabled(&self, psci: &PsciCoordinator) -> bool {
        let mut any_tso = false;
        let mut all_online_tso = true;
        for i in 0..self.num_vcpus {
            let online = psci.state(i).is_online();
            let tso = self.telemetry[i as usize].tso_enabled.load(Ordering::Relaxed);
            if tso {
                any_tso = true;
            }
            if online && !tso {
                all_online_tso = false;
            }
        }
        any_tso && all_online_tso
    }

    /// Request a live on-demand telemetry refresh from all currently active (unparked) vCPUs,
    /// kicking them out of `hv_vcpu_run()` so `exec_time_ns`, `wfi_time_ns`, `thread_cpu_ns`,
    /// and exit counters reflect the current instant even when vCPUs stay in native WFI.
    pub fn sample_accel_stats(&self, psci: &PsciCoordinator, timeout: Duration) -> AccelStats {
        self.sample_accel_stats_with_kick(psci, timeout, |_ids| {
            #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
            if !_ids.is_empty() {
                let _ = Vm::exit_vcpus(_ids);
            }
        })
    }

    /// Testable core of [`Self::sample_accel_stats`] with an injectable kick callback.
    pub fn sample_accel_stats_with_kick<F>(
        &self,
        psci: &PsciCoordinator,
        timeout: Duration,
        kick: F,
    ) -> AccelStats
    where
        F: FnOnce(&[u64]),
    {
        self.sample_waiters.fetch_add(1, Ordering::Relaxed);
        let _waiter_guard = SampleWaiterGuard(&self.sample_waiters);
        // `AcqRel` orders `sample_waiters += 1` before any vCPU can observe `target_gen`.
        let target_gen = self.sample_gen.fetch_add(1, Ordering::AcqRel) + 1;

        let ids_snapshot = self.vcpu_ids.lock().unwrap().clone();
        let mut active_indices = Vec::with_capacity(self.num_vcpus as usize);
        let mut kick_ids = Vec::with_capacity(self.num_vcpus as usize);
        {
            let st = self.pause.lock().unwrap();
            for (i, id_opt) in ids_snapshot.iter().enumerate() {
                if let Some(hv_id) = *id_opt
                    && !st.parked[i]
                    && !st.exited[i]
                {
                    active_indices.push(i);
                    kick_ids.push(hv_id);
                }
            }
        }

        if !kick_ids.is_empty() {
            kick(&kick_ids);
            let deadline = Instant::now() + timeout;
            let mut st = self.pause.lock().unwrap();
            while !psci.is_shutting_down() {
                let all_done = active_indices.iter().all(|&i| {
                    st.parked[i]
                        || st.exited[i]
                        || self.telemetry[i].sampled_gen.load(Ordering::Acquire) >= target_gen
                });
                if all_done {
                    break;
                }
                let now = Instant::now();
                if now >= deadline {
                    break;
                }
                let (next_st, wait_res) =
                    self.sample_cvar.wait_timeout(st, deadline.saturating_duration_since(now)).unwrap();
                st = next_st;
                if wait_res.timed_out() {
                    break;
                }
            }
        }

        self.accel_stats(psci)
    }

    /// Build an aggregate [`AccelStats`] snapshot combining HVF telemetry and PSCI state.
    pub fn accel_stats(&self, psci: &PsciCoordinator) -> AccelStats {
        let mut vcpus = Vec::with_capacity(self.num_vcpus as usize);
        let mut total_wfi_ns = 0u64;
        let mut total_suspends = 0u64;
        let mut any_tso = false;
        let mut all_online_tso = true;
        let mut online_vcpus = 0u32;

        for i in 0..self.num_vcpus {
            let st = psci.state(i);
            let online = st.is_online();
            if online {
                online_vcpus += 1;
            }
            let tel = &self.telemetry[i as usize];
            let exec_ns = mach_ticks_to_ns(tel.exec_time_ticks.load(Ordering::Relaxed));
            let wfi_ns = mach_ticks_to_ns(tel.wfi_time_ticks.load(Ordering::Relaxed));
            let thread_cpu_ns = tel.thread_cpu_ns.load(Ordering::Relaxed);
            let suspends = psci.psci_suspend_count(i);
            let tso = tel.tso_enabled.load(Ordering::Relaxed);
            let cntv_ctl_el0 = tel.cntv_ctl_el0.load(Ordering::Relaxed);
            let cntp_ctl_el0 = tel.cntp_ctl_el0.load(Ordering::Relaxed);
            let exits = tel.load_exit_counts();
            if tso {
                any_tso = true;
            }
            if online && !tso {
                all_online_tso = false;
            }
            total_wfi_ns = total_wfi_ns.saturating_add(wfi_ns);
            total_suspends = total_suspends.saturating_add(suspends);
            vcpus.push(VcpuAccelStats {
                vcpu_index: i,
                online,
                exec_time_ns: exec_ns,
                wfi_time_ns: wfi_ns,
                thread_cpu_ns,
                psci_suspend_count: suspends,
                tso_enabled: tso,
                cntv_ctl_el0,
                cntp_ctl_el0,
                exits,
            });
        }

        AccelStats {
            tso_enabled: any_tso && all_online_tso,
            online_vcpus,
            total_vcpus: self.num_vcpus,
            wfi_time_ns: total_wfi_ns,
            psci_suspend_count: total_suspends,
            vcpus,
        }
    }

    /// Build a [`VmStatus`] snapshot.
    pub fn vm_status(&self, psci: &PsciCoordinator) -> VmStatus {
        let paused = self.is_paused();
        let exit_reason = psci.exit_reason();
        let running = !paused && exit_reason.is_none();
        VmStatus {
            running,
            paused,
            online_vcpus: psci.online_count(),
            total_vcpus: self.num_vcpus,
            exit_reason: exit_reason.map(|r| r.as_label()),
        }
    }
}

// ---------------------------------------------------------------------------
// Live macOS ARM64 Hypervisor.framework vCPU Execution Engine
// ---------------------------------------------------------------------------

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
struct HvfRegAdapter<'a> {
    vcpu: &'a mut Vcpu,
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
impl VcpuRegAccess for HvfRegAdapter<'_> {
    fn read_gpr(&self, reg: u8) -> Result<u64, HvError> {
        if reg >= 31 { Ok(0) } else { self.vcpu.reg(sys::HV_REG_X0 + u32::from(reg)) }
    }

    fn write_gpr(&mut self, reg: u8, val: u64) -> Result<(), HvError> {
        if reg >= 31 { Ok(()) } else { self.vcpu.set_reg(sys::HV_REG_X0 + u32::from(reg), val) }
    }

    fn read_base(&self, rn: u8) -> Result<u64, HvError> {
        if rn < 31 {
            self.vcpu.reg(sys::HV_REG_X0 + u32::from(rn))
        } else {
            let cpsr = self.vcpu.reg(sys::HV_REG_CPSR)?;
            let sp_reg = if (cpsr & 1) != 0 { sys::HV_SYS_REG_SP_EL1 } else { sys::HV_SYS_REG_SP_EL0 };
            self.vcpu.sys_reg(sp_reg)
        }
    }

    fn write_base(&mut self, rn: u8, val: u64) -> Result<(), HvError> {
        if rn < 31 {
            self.vcpu.set_reg(sys::HV_REG_X0 + u32::from(rn), val)
        } else {
            let cpsr = self.vcpu.reg(sys::HV_REG_CPSR)?;
            let sp_reg = if (cpsr & 1) != 0 { sys::HV_SYS_REG_SP_EL1 } else { sys::HV_SYS_REG_SP_EL0 };
            self.vcpu.set_sys_reg(sp_reg, val)
        }
    }

    fn read_simd(&self, reg: u8) -> Result<[u8; 16], HvError> {
        self.vcpu.simd_fp_reg(sys::HV_SIMD_FP_REG_Q0 + u32::from(reg))
    }

    fn write_simd(&mut self, reg: u8, val: [u8; 16]) -> Result<(), HvError> {
        self.vcpu.set_simd_fp_reg(sys::HV_SIMD_FP_REG_Q0 + u32::from(reg), val)
    }
}

/// Shadow state for per-vCPU trapped debug/OS-lock registers and zero-cost exit counters.
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[derive(Default)]
struct VcpuLocalShadow {
    oslsr_el1: u64,
    tso_enabled: bool,
    has_wfi_time: bool,
    has_tlbi: bool,
    exits: VcpuExitCounts,
    last_sampled_gen: u64,
}

/// Serializes `hv_vcpu_create()` in strictly ascending `vcpu_idx` order (`0..num_vcpus`)
/// so Apple's in-kernel GICv3 assigns sequential redistributor slots matching `MADT GICC`,
/// and holds all vCPUs until every vCPU has finished creation before entering `hv_vcpu_run()`.
struct StartGate {
    state: Mutex<StartGateState>,
    cvar: Condvar,
}

struct StartGateState {
    next_init_idx: u32,
    ready_count: u32,
    failed: Option<String>,
    go: bool,
}

impl StartGate {
    fn new() -> Self {
        Self {
            state: Mutex::new(StartGateState {
                next_init_idx: 0,
                ready_count: 0,
                failed: None,
                go: false,
            }),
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

    /// Wait until all `num_vcpus` are ready or any vCPU fails, then release all threads.
    fn wait_all_and_release(&self, num_vcpus: u32) -> Option<String> {
        let mut st = self.state.lock().unwrap();
        while st.ready_count < num_vcpus && st.failed.is_none() {
            st = self.cvar.wait(st).unwrap();
        }
        st.go = true;
        self.cvar.notify_all();
        st.failed.clone()
    }
}

/// Manages all OS vCPU threads for a running Hypervisor.framework VM.
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
pub struct VcpuManager {
    sync: Arc<VmSyncState>,
    psci: Arc<PsciCoordinator>,
    handles: Mutex<Vec<JoinHandle<()>>>,
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
impl VcpuManager {
    /// Spawn `cfg.num_vcpus` OS threads, create every `hv_vcpu_t` and set every `MPIDR_EL1`
    /// before allowing vCPU 0 to enter `hv_vcpu_run()` (finalizing GICv3 topology first).
    pub fn spawn(
        vm: Arc<Vm>,
        cfg: VcpuRunConfig,
        phys: Arc<GuestPhysMap>,
        mmio: Arc<MmioRouter>,
    ) -> Result<Self, String> {
        let initial_offset = host_counter_ticks();
        let sync = Arc::new(VmSyncState::new(cfg.num_vcpus, initial_offset));
        Self::spawn_with_sync(vm, cfg, phys, mmio, sync)
    }

    /// Spawn `cfg.num_vcpus` OS threads sharing a pre-constructed [`VmSyncState`] so PCIe
    /// devices (`PvgFwdPci`, `KosmBusPci`) created beforehand read the live `vtimer_offset`.
    pub fn spawn_with_sync(
        vm: Arc<Vm>,
        cfg: VcpuRunConfig,
        phys: Arc<GuestPhysMap>,
        mmio: Arc<MmioRouter>,
        sync: Arc<VmSyncState>,
    ) -> Result<Self, String> {
        if cfg.num_vcpus == 0 {
            return Err("cannot spawn 0 vCPUs".to_string());
        }
        if sync.num_vcpus != cfg.num_vcpus {
            return Err(format!(
                "VmSyncState vCPU count ({}) does not match VcpuRunConfig ({})",
                sync.num_vcpus, cfg.num_vcpus
            ));
        }

        let sync_kick = Arc::clone(&sync);
        let psci = Arc::new(PsciCoordinator::new(
            cfg.num_vcpus,
            Arc::new(move || {
                sync_kick.wake_for_shutdown();
                sync_kick.kick_all_vcpus();
            }),
        ));

        let gate = Arc::new(StartGate::new());

        let mut handles = Vec::with_capacity(cfg.num_vcpus as usize);
        for vcpu_idx in 0..cfg.num_vcpus {
            let vm_t = Arc::clone(&vm);
            let cfg_t = cfg.clone();
            let phys_t = Arc::clone(&phys);
            let mmio_t = Arc::clone(&mmio);
            let sync_t = Arc::clone(&sync);
            let psci_t = Arc::clone(&psci);
            let gate_t = Arc::clone(&gate);

            let handle = thread::Builder::new()
                .name(format!("vcpu-{vcpu_idx}"))
                .spawn(move || {
                    vcpu_thread_main(vcpu_idx, vm_t, cfg_t, phys_t, mmio_t, sync_t, psci_t, gate_t);
                })
                .map_err(|e| format!("failed to spawn vCPU {vcpu_idx} thread: {e}"))?;
            handles.push(handle);
        }

        // Wait until all vCPUs have finished ordered `hv_vcpu_create` and `MPIDR_EL1` / TSO init.
        let init_err = gate.wait_all_and_release(cfg.num_vcpus);

        if let Some(err) = init_err {
            psci.request_shutdown(ExitReason::Fatal(err.clone()));
            for h in handles {
                let _ = h.join();
            }
            return Err(err);
        }

        Ok(Self { sync, psci, handles: Mutex::new(handles) })
    }

    /// Synchronously pause all vCPUs and freeze guest virtual time.
    pub fn stop(&self) -> Result<(), String> {
        self.sync.stop(&self.psci)
    }

    /// Resume all paused vCPUs and advance `vtimer_offset` by the paused interval.
    pub fn cont(&self) -> Result<(), String> {
        self.sync.cont()
    }

    /// Trigger a VM-wide exit (used by `quit`, `reset`, or host signal handlers).
    pub fn request_shutdown(&self, reason: ExitReason) {
        self.psci.request_shutdown(reason);
    }

    /// Wait for all vCPU threads to exit and return the VM's [`ExitReason`].
    pub fn wait(&self) -> ExitReason {
        let handles = std::mem::take(&mut *self.handles.lock().unwrap());
        for h in handles {
            let _ = h.join();
        }
        self.psci.exit_reason().unwrap_or(ExitReason::Quit)
    }

    /// Snapshot of VM status.
    pub fn status(&self) -> VmStatus {
        self.sync.vm_status(&self.psci)
    }

    /// Live on-demand snapshot of HVF acceleration telemetry (kicks active vCPUs briefly
    /// to sample fresh `exec_time`, `wfi_time`, thread CPU time, and exit counters).
    pub fn accel_stats(&self) -> AccelStats {
        self.sync.sample_accel_stats(&self.psci, Duration::from_millis(50))
    }

    /// Lock-free query whether TSO is active on online vCPUs (does not kick vCPUs).
    pub fn tso_enabled(&self) -> bool {
        self.sync.tso_enabled(&self.psci)
    }

    /// Current shared `vtimer_offset` (`CNTVCT_EL0 = mach_absolute_time() - offset`).
    pub fn vtimer_offset(&self) -> u64 {
        self.sync.vtimer_offset()
    }

    /// Shared PSCI coordinator.
    pub fn psci(&self) -> &Arc<PsciCoordinator> {
        &self.psci
    }
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[allow(clippy::too_many_arguments)]
fn vcpu_thread_main(
    vcpu_idx: u32,
    vm: Arc<Vm>,
    cfg: VcpuRunConfig,
    phys: Arc<GuestPhysMap>,
    mmio: Arc<MmioRouter>,
    sync: Arc<VmSyncState>,
    psci: Arc<PsciCoordinator>,
    gate: Arc<StartGate>,
) {
    let _ = apply_vcpu_thread_qos();

    if !gate.wait_turn(vcpu_idx) {
        sync.mark_exited(vcpu_idx);
        return;
    }

    let vcpu_res = init_hvf_vcpu(vcpu_idx, &vm, &cfg, &sync);
    let (mut vcpu, mut shadow) = match vcpu_res {
        Ok(pair) => {
            sync.register_vcpu_id(vcpu_idx, pair.0.id());
            if let Some(tel) = sync.telemetry(vcpu_idx) {
                tel.tso_enabled.store(pair.1.tso_enabled, Ordering::Relaxed);
            }
            // Secondary vCPUs start `Off` (parked) so an immediate `stop()` never deadlocks.
            if vcpu_idx != 0 {
                sync.set_parked(vcpu_idx, true);
            }
            if !gate.finish_ok_and_wait_go() {
                sync.unregister_vcpu_id(vcpu_idx);
                sync.mark_exited(vcpu_idx);
                return;
            }
            pair
        }
        Err(err) => {
            gate.finish_err(err);
            sync.mark_exited(vcpu_idx);
            return;
        }
    };

    // Main vCPU lifecycle loop: handles boot, CPU_OFF -> CPU_ON hotplug, pause/resume, and exits.
    'lifecycle: loop {
        if psci.is_shutting_down() {
            break;
        }

        // If this vCPU is currently `Off` (initial state for secondary vCPUs or after `CPU_OFF`),
        // flush telemetry and park on the PSCI condvar without destroying `vcpu`.
        if psci.state(vcpu_idx) == VcpuPowerState::Off {
            refresh_vcpu_telemetry(
                vcpu_idx,
                &vcpu,
                &mut shadow,
                &sync,
                sync.telemetry_sample_gen(),
            );
            sync.set_parked(vcpu_idx, true);
            let Some((entry, context_id)) = psci.wait_for_cpu_on(vcpu_idx) else {
                break 'lifecycle;
            };
            // Respect an active host `stop()` before entering the guest.
            sync.wait_if_paused(vcpu_idx, &psci);
            if psci.is_shutting_down() {
                break 'lifecycle;
            }
            if let Err(err) = reset_vcpu_for_entry(
                &mut vcpu,
                entry,
                context_id,
                sync.vtimer_offset(),
                cfg.tso,
                cfg.require_tso,
                &mut shadow,
            ) {
                psci.request_shutdown(ExitReason::Fatal(format!("vCPU {vcpu_idx} CPU_ON reset: {err}")));
                break 'lifecycle;
            }
            if let Some(tel) = sync.telemetry(vcpu_idx) {
                tel.tso_enabled.store(shadow.tso_enabled, Ordering::Relaxed);
            }
            sync.set_parked(vcpu_idx, false);
        }

        // Active execution loop while this vCPU is online.
        loop {
            if psci.is_shutting_down() {
                break 'lifecycle;
            }
            if sync.is_paused() {
                refresh_vcpu_telemetry(
                    vcpu_idx,
                    &vcpu,
                    &mut shadow,
                    &sync,
                    sync.telemetry_sample_gen(),
                );
                if sync.wait_if_paused(vcpu_idx, &psci) {
                    if psci.is_shutting_down() {
                        break 'lifecycle;
                    }
                    let _ = vcpu.set_vtimer_offset(sync.vtimer_offset());
                }
            }
            let req_gen = sync.telemetry_sample_gen();
            if req_gen != shadow.last_sampled_gen {
                refresh_vcpu_telemetry(vcpu_idx, &vcpu, &mut shadow, &sync, req_gen);
            }

            let exit = match vcpu.run() {
                Ok(e) => e,
                Err(err) => {
                    psci.request_shutdown(ExitReason::Fatal(format!("vCPU {vcpu_idx} hv_vcpu_run: {err}")));
                    break 'lifecycle;
                }
            };

            match exit {
                VcpuExit::Canceled => {
                    shadow.exits.canceled += 1;
                    // Kicked for pause, shutdown, or on-demand telemetry sample.
                }
                VcpuExit::VtimerActivated => {
                    shadow.exits.vtimer += 1;
                    // With Apple's in-kernel GICv3 (`hv_gic`), PPI 27 is delivered natively
                    // and `Hypervisor.framework` owns vTimer masking. Do not call
                    // `set_vtimer_mask(false)` here, matching QEMU `hvf_handle_vmexit`.
                }
                VcpuExit::Exception(exc) => {
                    match handle_vcpu_exception(
                        vcpu_idx,
                        &mut vcpu,
                        exc,
                        &mut shadow,
                        &phys,
                        &mmio,
                        &psci,
                    ) {
                        Ok(StepOutcome::Continue) => {}
                        Ok(StepOutcome::CpuOff) => {
                            // Transition back to outer loop which flushes telemetry & parks.
                            break;
                        }
                        Ok(StepOutcome::Shutdown) => {
                            break 'lifecycle;
                        }
                        Err(err) => {
                            psci.request_shutdown(ExitReason::Fatal(format!(
                                "vCPU {vcpu_idx} exception handling error: {err}"
                            )));
                            break 'lifecycle;
                        }
                    }
                }
                VcpuExit::Unknown(code) => {
                    psci.request_shutdown(ExitReason::Fatal(format!(
                        "vCPU {vcpu_idx} unknown exit reason 0x{code:x}"
                    )));
                    break 'lifecycle;
                }
            }

            let req_gen = sync.telemetry_sample_gen();
            if req_gen != shadow.last_sampled_gen {
                refresh_vcpu_telemetry(vcpu_idx, &vcpu, &mut shadow, &sync, req_gen);
            }
        }
    }

    refresh_vcpu_telemetry(vcpu_idx, &vcpu, &mut shadow, &sync, sync.telemetry_sample_gen());
    sync.unregister_vcpu_id(vcpu_idx);
    drop(vcpu);
    sync.mark_exited(vcpu_idx);
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
fn refresh_vcpu_telemetry(
    vcpu_idx: u32,
    vcpu: &Vcpu,
    shadow: &mut VcpuLocalShadow,
    sync: &VmSyncState,
    sample_gen: u64,
) {
    let Some(tel) = sync.telemetry(vcpu_idx) else {
        return;
    };
    if let Ok(exec) = vcpu.exec_time() {
        tel.exec_time_ticks.store(exec, Ordering::Relaxed);
    }
    if shadow.has_wfi_time
        && let Ok(wfi) = vcpu.wait_for_interrupt_time()
    {
        tel.wfi_time_ticks.store(wfi, Ordering::Relaxed);
    }
    if let Ok(cntv_ctl) = vcpu.sys_reg(sys::HV_SYS_REG_CNTV_CTL_EL0) {
        tel.cntv_ctl_el0.store(cntv_ctl as u32, Ordering::Relaxed);
    }
    if let Ok(cntp_ctl) = vcpu.sys_reg(sys::HV_SYS_REG_CNTP_CTL_EL0) {
        tel.cntp_ctl_el0.store(cntp_ctl as u32, Ordering::Relaxed);
    }
    tel.thread_cpu_ns.store(current_thread_cpu_ns(), Ordering::Relaxed);
    tel.store_exit_counts(&shadow.exits);
    shadow.last_sampled_gen = sample_gen;
    sync.publish_telemetry_sample(vcpu_idx, sample_gen);
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
fn init_hvf_vcpu(
    vcpu_idx: u32,
    vm: &Vm,
    cfg: &VcpuRunConfig,
    sync: &VmSyncState,
) -> Result<(Vcpu, VcpuLocalShadow), String> {
    let vcpu_cfg = VcpuConfig::new().map_err(|e| format!("VcpuConfig::new: {e}"))?;
    let mut vcpu = vm.create_vcpu(Some(&vcpu_cfg)).map_err(|e| format!("hv_vcpu_create: {e}"))?;

    // Set MPIDR_EL1 affinity (Aff0 = vcpu_idx) preserving framework RES1 bits.
    let base_mpidr = vcpu.sys_reg(sys::HV_SYS_REG_MPIDR_EL1).unwrap_or(0x8000_0000);
    let target_mpidr = (base_mpidr & !crate::psci::MPIDR_AFFINITY_MASK) | u64::from(vcpu_idx);
    if vcpu.set_sys_reg(sys::HV_SYS_REG_MPIDR_EL1, target_mpidr).is_err() {
        vcpu.set_sys_reg(sys::HV_SYS_REG_MPIDR_EL1, u64::from(vcpu_idx))
            .map_err(|e| format!("set MPIDR_EL1({vcpu_idx}): {e}"))?;
    }

    // Advertise ID_AA64DFR0_EL1.PMUVer = 1 (bits [11:8]): with Apple's in-kernel GICv3,
    // macOS HVF enables native cycles-counter (`PMCCNTR_EL0`) emulation required by
    // Windows 11 ARM64 (`bootmgfw.efi` / `ntoskrnl.exe`).
    if let Ok(dfr0) = vcpu.sys_reg(sys::HV_SYS_REG_ID_AA64DFR0_EL1) {
        let with_pmu = (dfr0 & !(0xfu64 << 8)) | (1u64 << 8);
        let _ = vcpu.set_sys_reg(sys::HV_SYS_REG_ID_AA64DFR0_EL1, with_pmu);
    }

    // Clear SVE (bits [35:32]) and AMU (bits [47:44]) in ID_AA64PFR0_EL1 while ensuring GIC=1 ([27:24]).
    if let Ok(pfr0) = vcpu.sys_reg(sys::HV_SYS_REG_ID_AA64PFR0_EL1) {
        let cleaned = (pfr0 & !((0xfu64 << 32) | (0xfu64 << 44) | (0xfu64 << 24))) | (1u64 << 24);
        let _ = vcpu.set_sys_reg(sys::HV_SYS_REG_ID_AA64PFR0_EL1, cleaned);
    }

    // Clamp ID_AA64MMFR0_EL1.PARange (bits [3:0]) to 40-bit IPA (encoding 0b0010).
    if let Ok(mmfr0) = vcpu.sys_reg(sys::HV_SYS_REG_ID_AA64MMFR0_EL1) {
        let parange = (mmfr0 & 0xf).min(2);
        let clamped = (mmfr0 & !0xf) | parange;
        let _ = vcpu.set_sys_reg(sys::HV_SYS_REG_ID_AA64MMFR0_EL1, clamped);
    }

    let mut shadow = VcpuLocalShadow {
        oslsr_el1: 0,
        tso_enabled: false,
        has_wfi_time: sys::has_wfi_time_symbol(),
        has_tlbi: sys::has_invalidate_tlb_symbol(),
        exits: VcpuExitCounts::default(),
        last_sampled_gen: 0,
    };

    let (entry, x0) = if vcpu_idx == 0 { (cfg.entry_pc, cfg.boot_x0) } else { (0, 0) };
    reset_vcpu_for_entry(
        &mut vcpu,
        entry,
        x0,
        sync.vtimer_offset(),
        cfg.tso,
        cfg.require_tso,
        &mut shadow,
    )?;

    Ok((vcpu, shadow))
}

/// Reinitialize all architectural EL1/GP registers, TSO bit, and vTimer state on boot or `CPU_ON`.
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
fn reset_vcpu_for_entry(
    vcpu: &mut Vcpu,
    entry_pc: u64,
    context_id: u64,
    vtimer_offset: u64,
    want_tso: bool,
    require_tso: bool,
    shadow: &mut VcpuLocalShadow,
) -> Result<(), String> {
    // Clear GP registers X1..=X30 and set X0 = context_id, PC = entry_pc, CPSR = EL1h+DAIF.
    vcpu.set_reg(sys::HV_REG_X0, context_id).map_err(|e| format!("set X0: {e}"))?;
    for reg in (sys::HV_REG_X1)..=(sys::HV_REG_X30) {
        vcpu.set_reg(reg, 0).map_err(|e| format!("clear X{reg}: {e}"))?;
    }
    vcpu.set_reg(sys::HV_REG_PC, entry_pc).map_err(|e| format!("set PC: {e}"))?;
    vcpu.set_reg(sys::HV_REG_CPSR, RESET_CPSR_EL1H).map_err(|e| format!("set CPSR: {e}"))?;
    vcpu.set_reg(sys::HV_REG_FPCR, 0).map_err(|e| format!("set FPCR: {e}"))?;
    vcpu.set_reg(sys::HV_REG_FPSR, 0).map_err(|e| format!("set FPSR: {e}"))?;

    // Reset architectural EL1 control & translation registers cleanly.
    let sys_inits: [(sys::hv_sys_reg_t, u64); 19] = [
        (sys::HV_SYS_REG_SCTLR_EL1, RESET_SCTLR_EL1),
        (sys::HV_SYS_REG_TCR_EL1, 0),
        (sys::HV_SYS_REG_TTBR0_EL1, 0),
        (sys::HV_SYS_REG_TTBR1_EL1, 0),
        (sys::HV_SYS_REG_MAIR_EL1, 0),
        (sys::HV_SYS_REG_AMAIR_EL1, 0),
        (sys::HV_SYS_REG_VBAR_EL1, 0),
        (sys::HV_SYS_REG_CPACR_EL1, 0),
        (sys::HV_SYS_REG_SP_EL0, 0),
        (sys::HV_SYS_REG_SP_EL1, 0),
        (sys::HV_SYS_REG_SPSR_EL1, 0),
        (sys::HV_SYS_REG_ELR_EL1, 0),
        (sys::HV_SYS_REG_ESR_EL1, 0),
        (sys::HV_SYS_REG_FAR_EL1, 0),
        (sys::HV_SYS_REG_PAR_EL1, 0),
        (sys::HV_SYS_REG_CONTEXTIDR_EL1, 0),
        (sys::HV_SYS_REG_TPIDR_EL0, 0),
        (sys::HV_SYS_REG_TPIDR_EL1, 0),
        (sys::HV_SYS_REG_TPIDRRO_EL0, 0),
    ];
    for (reg, val) in sys_inits {
        vcpu.set_sys_reg(reg, val).map_err(|e| format!("set sysreg 0x{reg:x}: {e}"))?;
    }
    let _ = vcpu.set_sys_reg(sys::HV_SYS_REG_MDSCR_EL1, 0);
    let _ = vcpu.set_sys_reg(sys::HV_SYS_REG_CNTKCTL_EL1, 0);
    let _ = vcpu.set_sys_reg(sys::HV_SYS_REG_CNTV_CTL_EL0, 0);
    let _ = vcpu.set_sys_reg(sys::HV_SYS_REG_CNTV_CVAL_EL0, 0);
    let _ = vcpu.set_sys_reg(sys::HV_SYS_REG_CNTP_CTL_EL0, 0);
    let _ = vcpu.set_sys_reg(sys::HV_SYS_REG_CNTP_CVAL_EL0, 0);

    // With Apple's in-kernel GICv3 (`hv_gic`), the framework owns vTimer masking and injects
    // PPI 27 directly; never call `hv_vcpu_set_vtimer_mask(false)` (matching QEMU `hvf.c`).
    vcpu.set_vtimer_offset(vtimer_offset).map_err(|e| format!("set vtimer_offset: {e}"))?;

    // Flush any stale guest TLB entries from prior execution before CPU_OFF.
    if shadow.has_tlbi {
        let _ = vcpu.invalidate_tlb(sys::HV_TLBI_OP_VMALLE1IS, 0);
    }

    // Configure ACTLR_EL1.EnTSO and verify readback.
    if want_tso {
        let latched = vcpu.enable_tso().map_err(|e| format!("enable_tso: {e}"))?;
        if !latched && require_tso {
            return Err("host refused ACTLR_EL1.EnTSO while tso=on is required".to_string());
        }
        shadow.tso_enabled = latched;
    } else {
        let _ = vcpu.disable_tso();
        shadow.tso_enabled = false;
    }

    shadow.oslsr_el1 = 0;
    Ok(())
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
enum StepOutcome {
    Continue,
    CpuOff,
    Shutdown,
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
fn handle_vcpu_exception(
    vcpu_idx: u32,
    vcpu: &mut Vcpu,
    exc: VcpuExitException,
    shadow: &mut VcpuLocalShadow,
    phys: &GuestPhysMap,
    mmio: &MmioRouter,
    psci: &PsciCoordinator,
) -> Result<StepOutcome, HvError> {
    let ec = exc.exception_class();
    let iss = exc.iss();
    let mut advance_pc = false;
    let mut outcome = StepOutcome::Continue;

    match ec {
        EC_WFX_TRAP => {
            // Bit 0 of ISS: 1 = WFE, 0 = WFI.
            if (iss & 1) != 0 {
                shadow.exits.wfe += 1;
                thread::yield_now();
            } else {
                shadow.exits.wfi += 1;
            }
            advance_pc = true;
        }
        EC_AA64_HVC | EC_AA64_SMC => {
            // On ARM64, HVC already points PC to the next instruction; trapped SMC points at SMC.
            if ec == EC_AA64_SMC {
                shadow.exits.smc += 1;
                advance_pc = true;
            } else {
                shadow.exits.hvc += 1;
            }
            let x0 = vcpu.reg(sys::HV_REG_X0)?;
            let x1 = vcpu.reg(sys::HV_REG_X1)?;

            // Fast path for PSCI CPU_SUSPEND: always active even when TSO is enabled.
            if let Some(status) = psci.try_fast_cpu_suspend(vcpu_idx, x0, x1) {
                vcpu.set_reg(sys::HV_REG_X0, status)?;
            } else {
                let x2 = vcpu.reg(sys::HV_REG_X2)?;
                let x3 = vcpu.reg(sys::HV_REG_X3)?;
                match psci.handle_call(vcpu_idx, x0, x1, x2, x3) {
                    PsciAction::Return(val) => {
                        vcpu.set_reg(sys::HV_REG_X0, val)?;
                    }
                    PsciAction::CpuOff => {
                        return Ok(StepOutcome::CpuOff);
                    }
                    PsciAction::Shutdown(_) => {
                        return Ok(StepOutcome::Shutdown);
                    }
                }
            }
        }
        EC_SYSTEM_REGISTER_TRAP => {
            shadow.exits.sysreg += 1;
            handle_sysreg_trap(vcpu, iss, shadow)?;
            advance_pc = true;
        }
        EC_DATA_ABORT_LOWER_EL => {
            let cm = (iss & (1 << 8)) != 0;
            if cm {
                // Cache maintenance on MMIO is a harmless no-op.
                advance_pc = true;
            } else {
                let isv = (iss & (1 << 24)) != 0;
                let s1ptw = (iss & (1 << 7)) != 0;
                let is_write = (iss & (1 << 6)) != 0;

                if s1ptw {
                    inject_data_abort_el1(vcpu, exc.virtual_address, is_write)?;
                } else if isv {
                    shadow.exits.mmio_isv1 += 1;
                    let sas = (iss >> 22) & 0x3;
                    let size = 1usize << sas;
                    let sse = (iss & (1 << 21)) != 0;
                    let srt = ((iss >> 16) & 0x1f) as u8;
                    let sf = (iss & (1 << 15)) != 0;
                    let ipa = exc.physical_address;

                    if is_write {
                        let val = if srt >= 31 { 0 } else { vcpu.reg(sys::HV_REG_X0 + u32::from(srt))? };
                        let _ = mmio.write(ipa, size, val);
                    } else {
                        let raw = mmio.read(ipa, size).unwrap_or(0);
                        let val = apply_isv1_extend(raw, size, sse, sf);
                        if srt < 31 {
                            vcpu.set_reg(sys::HV_REG_X0 + u32::from(srt), val)?;
                        }
                    }
                    advance_pc = true;
                } else {
                    shadow.exits.mmio_isv0 += 1;
                    // ISV=0: translate PC VA -> IPA, fetch instruction, and emulate.
                    let handled = handle_isv0_data_abort(vcpu, exc, is_write, phys, mmio)?;
                    if handled {
                        advance_pc = true;
                    } else {
                        inject_data_abort_el1(vcpu, exc.virtual_address, is_write)?;
                    }
                }
            }
        }
        _ => {
            let pc = vcpu.reg(sys::HV_REG_PC).unwrap_or(0);
            eprintln!(
                "guesthouse-vmm: vCPU {vcpu_idx} unhandled exception ec=0x{ec:02x} iss=0x{iss:06x} pc=0x{pc:x}"
            );
            outcome = StepOutcome::Shutdown;
            psci.request_shutdown(ExitReason::Fatal(format!(
                "vCPU {vcpu_idx} unhandled exception ec=0x{ec:02x} at pc=0x{pc:x}"
            )));
        }
    }

    if advance_pc {
        let pc = vcpu.reg(sys::HV_REG_PC)?;
        vcpu.set_reg(sys::HV_REG_PC, pc.wrapping_add(4))?;
    }

    Ok(outcome)
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[inline]
fn apply_isv1_extend(raw: u64, size: usize, sse: bool, sf: bool) -> u64 {
    let bits = (size * 8) as u32;
    let masked = if bits == 64 { raw } else { raw & ((1u64 << bits) - 1) };
    if !sse {
        return masked;
    }
    let shift = 64 - bits;
    let signed = (((masked << shift) as i64) >> shift) as u64;
    if sf { signed } else { signed & 0xFFFF_FFFF }
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
fn handle_isv0_data_abort(
    vcpu: &mut Vcpu,
    exc: VcpuExitException,
    is_write: bool,
    phys: &GuestPhysMap,
    mmio: &MmioRouter,
) -> Result<bool, HvError> {
    let pc_va = vcpu.reg(sys::HV_REG_PC)?;
    let mmu = Stage1MmuState {
        sctlr_el1: vcpu.sys_reg(sys::HV_SYS_REG_SCTLR_EL1)?,
        tcr_el1: vcpu.sys_reg(sys::HV_SYS_REG_TCR_EL1)?,
        ttbr0_el1: vcpu.sys_reg(sys::HV_SYS_REG_TTBR0_EL1)?,
        ttbr1_el1: vcpu.sys_reg(sys::HV_SYS_REG_TTBR1_EL1)?,
    };

    let Some(pc_ipa) = translate_va_to_ipa(&mmu, pc_va, phys) else {
        return Ok(false);
    };
    let mut insn_bytes = [0u8; 4];
    if !phys.read_phys(pc_ipa, &mut insn_bytes) {
        return Ok(false);
    }
    let insn = u32::from_le_bytes(insn_bytes);

    let fault = FaultContext {
        fault_va: exc.virtual_address,
        fault_ipa: exc.physical_address,
        is_write,
    };
    let mut adapter = HvfRegAdapter { vcpu };
    match emulate_isv0(insn, fault, &mut adapter, mmio) {
        Ok(()) => Ok(true),
        Err(crate::isv0::EmulError::Hv(e)) => Err(e),
        Err(_) => Ok(false),
    }
}

/// Inject a Synchronous External Abort (`DFSC = 0x10`, `FnV = 1`) into guest EL1.
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
fn inject_data_abort_el1(vcpu: &mut Vcpu, fault_va: u64, is_write: bool) -> Result<(), HvError> {
    let pc = vcpu.reg(sys::HV_REG_PC)?;
    let cpsr = vcpu.reg(sys::HV_REG_CPSR)?;
    let vbar = vcpu.sys_reg(sys::HV_SYS_REG_VBAR_EL1)?;

    let current_el = (cpsr >> 2) & 0x3;
    let same_el = current_el == 1;
    let sp_sel = (cpsr & 1) != 0;
    let vec_offset = if !same_el {
        0x400u64
    } else if sp_sel {
        0x200u64
    } else {
        0x000u64
    };

    let ec = if same_el { 0x25u64 } else { 0x24u64 };
    let esr = (ec << 26) | (1u64 << 25) | (1u64 << 10) | (u64::from(is_write) << 6) | 0x10;

    vcpu.set_sys_reg(sys::HV_SYS_REG_ELR_EL1, pc)?;
    vcpu.set_sys_reg(sys::HV_SYS_REG_SPSR_EL1, cpsr)?;
    vcpu.set_sys_reg(sys::HV_SYS_REG_ESR_EL1, esr)?;
    vcpu.set_sys_reg(sys::HV_SYS_REG_FAR_EL1, fault_va)?;
    vcpu.set_reg(sys::HV_REG_CPSR, RESET_CPSR_EL1H)?;
    vcpu.set_reg(sys::HV_REG_PC, vbar.wrapping_add(vec_offset))?;
    Ok(())
}

/// Handle trapped `MSR`/`MRS` system register accesses (`EC = 0x18`).
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
fn handle_sysreg_trap(
    vcpu: &mut Vcpu,
    iss: u32,
    shadow: &mut VcpuLocalShadow,
) -> Result<(), HvError> {
    let is_read = (iss & 1) != 0;
    let rt = ((iss >> 5) & 0x1f) as u8;
    let sysreg = iss & ESR_SYSREG_MASK;

    if is_read {
        let val = match sysreg {
            ESR_SYSREG_ACTLR_EL1 => {
                if shadow.tso_enabled { ACTLR_EL1_ENTSO } else { 0 }
            }
            ESR_SYSREG_OSLSR_EL1 => shadow.oslsr_el1,
            ESR_SYSREG_OSDLR_EL1 | ESR_SYSREG_MDCCSR_EL0 => 0,
            ESR_SYSREG_MDCCINT_EL1 => vcpu.sys_reg(sys::HV_SYS_REG_MDCCINT_EL1).unwrap_or(0),
            ESR_SYSREG_MDSCR_EL1 => vcpu.sys_reg(sys::HV_SYS_REG_MDSCR_EL1).unwrap_or(0),
            ESR_SYSREG_CNTV_CTL_EL0 => vcpu.sys_reg(sys::HV_SYS_REG_CNTV_CTL_EL0).unwrap_or(0),
            ESR_SYSREG_CNTV_CVAL_EL0 => vcpu.sys_reg(sys::HV_SYS_REG_CNTV_CVAL_EL0).unwrap_or(0),
            ESR_SYSREG_CNTP_TVAL_EL0 => vcpu.sys_reg(sys::HV_SYS_REG_CNTP_TVAL_EL0).unwrap_or(0),
            ESR_SYSREG_CNTP_CTL_EL0 => vcpu.sys_reg(sys::HV_SYS_REG_CNTP_CTL_EL0).unwrap_or(0),
            ESR_SYSREG_CNTP_CVAL_EL0 => vcpu.sys_reg(sys::HV_SYS_REG_CNTP_CVAL_EL0).unwrap_or(0),
            // PMU, debug, LOR, ID_*, and unknown trapped sysregs: RAZ.
            _ => {
                shadow.exits.sysreg_unknown += 1;
                shadow.exits.last_unknown_sysreg = sysreg;
                0
            }
        };
        if rt < 31 {
            vcpu.set_reg(sys::HV_REG_X0 + u32::from(rt), val)?;
        }
    } else {
        let val = if rt >= 31 { 0 } else { vcpu.reg(sys::HV_REG_X0 + u32::from(rt))? };
        match sysreg {
            ESR_SYSREG_ACTLR_EL1 => {
                // When TSO is enabled, ignore guest writes so EnTSO stays set.
            }
            ESR_SYSREG_OSLAR_EL1 => {
                shadow.oslsr_el1 = (val & 1) << 1;
            }
            ESR_SYSREG_MDCCINT_EL1 => {
                let _ = vcpu.set_sys_reg(sys::HV_SYS_REG_MDCCINT_EL1, val);
            }
            ESR_SYSREG_MDSCR_EL1 => {
                let _ = vcpu.set_sys_reg(sys::HV_SYS_REG_MDSCR_EL1, val);
            }
            ESR_SYSREG_CNTV_CTL_EL0 => {
                let _ = vcpu.set_sys_reg(sys::HV_SYS_REG_CNTV_CTL_EL0, val);
            }
            ESR_SYSREG_CNTV_CVAL_EL0 => {
                let _ = vcpu.set_sys_reg(sys::HV_SYS_REG_CNTV_CVAL_EL0, val);
            }
            ESR_SYSREG_CNTP_TVAL_EL0 => {
                let _ = vcpu.set_sys_reg(sys::HV_SYS_REG_CNTP_TVAL_EL0, val);
            }
            ESR_SYSREG_CNTP_CTL_EL0 => {
                let _ = vcpu.set_sys_reg(sys::HV_SYS_REG_CNTP_CTL_EL0, val);
            }
            ESR_SYSREG_CNTP_CVAL_EL0 => {
                let _ = vcpu.set_sys_reg(sys::HV_SYS_REG_CNTP_CVAL_EL0, val);
            }
            // PMU, OSDLR, LOR, debug, and unknown trapped sysregs: WI.
            _ => {
                shadow.exits.sysreg_unknown += 1;
                shadow.exits.last_unknown_sysreg = sysreg;
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::thread;

    use super::*;
    use crate::psci::PSCI_0_2_FN64_CPU_SUSPEND;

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

        thread::sleep(std::time::Duration::from_millis(5));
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

        let ram = Arc::new(
            GuestMemory::new_shm(crate::layout::RAM_BASE, crate::layout::HOST_PAGE_SIZE).unwrap(),
        );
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
}
