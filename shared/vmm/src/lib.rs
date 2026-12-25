// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Native Rust virtual machine monitor (`guesthouse-vmm`: Apple `Hypervisor.framework` on macOS,
//! Linux KVM on Linux, the Hypervisor Platform on Windows).
// What only the machines of the other hosts use so far.
#![cfg_attr(windows, allow(dead_code))]

pub mod acpi;
pub mod arch;
pub mod control;
pub mod devices;
pub mod dtb;
pub mod error;
pub mod firmware;
pub mod gic;
pub mod hypervisor;
pub mod isv0;
pub mod layout;
pub mod machine;
pub mod mem;
pub mod mmio;
pub mod os;
pub mod pci;
pub mod pio;
pub mod probe;
pub mod psci;
#[cfg(all(test, any(target_os = "linux", windows)))]
mod random;
pub mod sandbox;
#[cfg(all(test, any(windows, all(target_os = "linux", target_arch = "x86_64"))))]
mod skipped;
pub mod smbios;
pub mod storage;
pub mod traits;
pub mod vcpu;
pub mod virtio;

pub use acpi::{AcpiBlobs, AcpiCacheGeometry, AcpiConfig, AcpiGicMsiMode, Arm64HypervAcpiConfig};
pub use control::ControlServer;
#[cfg(unix)]
pub use devices::SwtpmBackend;
pub use devices::{
    ACPI_GED_EVT_PWRBTN, AcpiGed, BuiltinTpm2Backend, FwCfg, Ged, Pl011, Pl031, TpmBackend, TpmCrb,
    make_full_tpm_state,
};
pub use dtb::{DtbConfig, FdtBuilder, build_guest_dtb};
pub use error::VmmError;
pub use firmware::{PFlashNvram, PFlashRom};
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
pub use gic::GicController;
pub use gic::{FakeIrqSink, IrqEvent};
pub use isv0::{
    AddrMode, DecodedInsn, EmulError, FaultContext, Stage1MmuState, VcpuRegAccess, decode_insn, emulate_isv0,
    translate_va_to_ipa,
};
pub use layout::IpaLayout;
#[cfg(any(
    all(target_os = "macos", target_arch = "aarch64"),
    all(target_os = "linux", target_arch = "x86_64"),
    all(target_os = "linux", target_arch = "aarch64"),
    all(windows, target_arch = "x86_64")
))]
pub use machine::Machine;
pub use machine::{
    CLI_USAGE, CliParseOutcome, DiskController, DiskCowMode, GpuCardChoice, GuestOs, MachineConfig,
};
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
pub use mem::HvfStage2Mapper;
pub use mem::{FakeStage2Mapper, GuestMemory, GuestPhysReader, GuestRamSpan};
pub use mmio::{MmioRegion, MmioRouter, MmioRouterBuilder, MmioRouterError};
pub use pci::{
    BarDef, BarKind, KosmBusPci, MsixState, NvmePci, NvmePciConfig, PciBdf, PciBus, PciDevice, PciDummyFunc0,
    PciHostBridge, parse_kosm_bus_services, parse_service_mask,
};
#[cfg(unix)]
pub use pci::{KosmBusPciConfig, PvgFwdConfig, PvgFwdPci};
pub use pio::{PioDevice, PioRegion, PioRouter, PioRouterBuilder, PioRouterError};
pub use psci::{ExitReason, PsciAction, PsciCoordinator, VcpuPowerState};
pub use smbios::{PcProcessor, SmbiosBlobs, SmbiosConfig, SmbiosPlatform};
pub use traits::{
    AccelStats, BlockStats, FakeIoeventEntry, FakeIoeventRegistry, IoeventAddr, IoeventDataMatch,
    IoeventRegistry, IrqChip, IrqSink, MmioDevice, MsiMessage, NoopIoeventRegistry, Stage2Mapper,
    VcpuAccelStats, VcpuExitCounts, VmClock, VmControlTarget, VmStatus,
};
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
pub use vcpu::VcpuManager;
pub use vcpu::{GuestPhysMap, VcpuRunConfig, VcpuTelemetry, VmSyncState};
pub use virtio::{
    BlockBackend, BlockFlushMode, FileBlockBackend, HostFwd, RamSwapBackend, VirtioBalloonDevice,
    VirtioBlkDevice, VirtioDevice, VirtioPciDevice, VirtioRngDevice,
};
#[cfg(target_os = "macos")]
pub use virtio::{NetStack, VirtioNetConfig, VirtioNetDevice};
