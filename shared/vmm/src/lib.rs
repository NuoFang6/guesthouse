// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Native Apple Silicon `Hypervisor.framework` virtual machine monitor (`guesthouse-vmm`).

#![cfg(target_os = "macos")]

pub mod acpi;
pub mod control;
pub mod devices;
pub mod dtb;
pub mod firmware;
pub mod gic;
pub mod isv0;
pub mod layout;
pub mod machine;
pub mod mem;
pub mod mmio;
pub mod pci;
pub mod psci;
pub mod sandbox;
pub mod smbios;
pub mod traits;
pub mod vcpu;
pub mod virtio;

pub use acpi::{AcpiBlobs, AcpiConfig};
pub use control::ControlServer;
pub use devices::{
    ACPI_GED_EVT_PWRBTN, AcpiGed, BuiltinTpm2Backend, FwCfg, Ged, Pl011, Pl031, SwtpmBackend, TpmBackend,
    TpmCrb,
};
pub use dtb::{DtbConfig, FdtBuilder, build_guest_dtb};
pub use firmware::{PFlashNvram, PFlashRom};
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
pub use gic::GicController;
pub use gic::{FakeIrqSink, IrqEvent};
pub use isv0::{
    AddrMode, DecodedInsn, EmulError, FaultContext, Stage1MmuState, VcpuRegAccess, decode_insn, emulate_isv0,
    translate_va_to_ipa,
};
pub use layout::IpaLayout;
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
pub use machine::Machine;
pub use machine::{CLI_USAGE, CliParseOutcome, DiskController, GuestOs, MachineConfig};
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
pub use mem::HvfStage2Mapper;
pub use mem::{FakeStage2Mapper, GuestMemory, GuestPhysReader};
pub use mmio::{MmioRegion, MmioRouter, MmioRouterBuilder, MmioRouterError};
pub use pci::{
    BarDef, BarKind, KosmBusPci, KosmBusPciConfig, MsixState, NvmePci, NvmePciConfig, PciBdf, PciBus,
    PciDevice, PciDummyFunc0, PciHostBridge, PvgFwdConfig, PvgFwdPci, parse_kosm_bus_services,
    parse_service_mask,
};
pub use psci::{ExitReason, PsciAction, PsciCoordinator, VcpuPowerState};
pub use smbios::{SmbiosBlobs, SmbiosConfig};
pub use traits::{
    AccelStats, BlockStats, IrqSink, MmioDevice, Stage2Mapper, VcpuAccelStats, VcpuExitCounts,
    VmControlTarget, VmStatus,
};
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
pub use vcpu::VcpuManager;
pub use vcpu::{GuestPhysMap, VcpuRunConfig, VcpuTelemetry, VmSyncState};
pub use virtio::{
    BlockBackend, BlockFlushMode, FileBlockBackend, HostFwd, NetStack, RamSwapBackend, VirtioBalloonDevice,
    VirtioBlkDevice, VirtioDevice, VirtioNetConfig, VirtioNetDevice, VirtioPciDevice, VirtioRngDevice,
};
