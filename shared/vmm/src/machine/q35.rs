// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! The Q35 machine of an x86-64 guest, as far as it is the same on every host: what is where, the devices,
//! the firmware or the kernel it starts, and its reset. A host adds the hypervisor and its own devices.

use std::fs::{self, OpenOptions};
use std::io::Read;
use std::ops::Range;
use std::path::Path;
use std::sync::{Arc, Mutex};

use crate::acpi as acpi_fw;
#[cfg(windows)]
use crate::arch::x86_64::layout::X86_UEFI_VARS_BASE;
use crate::arch::x86_64::layout::{
    GSI_PCIE_INTA, GSI_PCIE_INTD, PORT_CMOS_BASE, PORT_COM1_BASE, PORT_FW_CFG_BASE, PORT_I8042_COMMAND,
    PORT_PCI_CFG_BASE, PORT_PIT_BASE, PORT_PM_BASE, PORT_SPEAKER, X86_ACPI_GED_BASE, X86_ACPI_GED_SIZE,
    X86_HIGH_RAM_BASE, X86_IOAPIC_BASE, X86_LAPIC_BASE, X86_PCIE_ECAM_BASE, X86_PCIE_ECAM_SIZE,
    X86_PCIE_MMIO32_BASE, X86_PCIE_MMIO32_SIZE, X86_TPM_CRB_BASE, X86_TPM_CRB_SIZE, X86_TPM_PPI_BASE,
    X86_TPM_PPI_SIZE, ovmf_flash_layout, x86_pcie_mmio64_window,
};
use crate::arch::x86_64::{
    ApmSmiPort, CmosRtc, Com1Serial, CpuidEntry, FwCfgPio, Ich9LpcBridge, Ich9PmDevice, PORT_APM_CTRL,
    PciLegacyConfigPio, PitSpeakerPort, Q35HostBridge, SmmCoordinator, TPM_PPI_CONFIG_FILE, TpmPpi,
    X86AcpiConfig, X86PFlash, X86VmbusAcpiConfig, build_fw_cfg_e820, build_x86_acpi_tables, tpm_ppi_config,
    x86_acpi_ged,
};
#[cfg(unix)]
use crate::devices::SwtpmBackend;
#[cfg(windows)]
use crate::devices::TpmProcess;
use crate::devices::fw_cfg::{
    ofw_pci_nvme_path, ofw_pci_sata_path, ofw_pci_usb_storage_path, ofw_pci_virtio_blk_path,
};
use crate::devices::ramfb::{RamFb, RamFbFrameSink};
#[cfg(windows)]
use crate::devices::uefi_vars::{HARDWARE_INFO_FILE, UEFI_VARS_SIZE, UefiVars, hardware_info};
use crate::devices::vmbus::VMBUS_DEFAULT_IRQ;
use crate::devices::{AcpiGed, BuiltinTpm2Backend, FwCfg, TpmBackend, TpmCrb};
use crate::error::VmmError;
use crate::layout::{INTID_PCIE_INTA, INTID_PCIE_INTD, host_page_size};
use crate::machine::{
    BootOrder, DEFAULT_VMBUS_MMIO_BASE, DiskController, MachineConfig, PciSlotPlan, VideoCard,
};
use crate::mem::GuestMemory;
use crate::mmio::MmioRouter;
#[cfg(windows)]
use crate::os::tpm_handles;
use crate::os::{RawObject, open_nofollow};
use crate::pci::{AhciConfig, AhciPci, NvmePci, NvmePciConfig, PciBdf, PciBus, XhciConfig, XhciPci};
use crate::pio::{PioDevice, PioRouter};
use crate::smbios::{self, PcProcessor, SmbiosConfig, SmbiosPlatform};
use crate::storage::open_machine_disk;
use crate::traits::{IrqChip, MmioDevice, MsiMessage, VmClock};
use crate::virtio::{RamSwapBackend, VirtioBalloonDevice, VirtioBlkDevice, VirtioPciDevice, VirtioRngDevice};

mod assemble;
pub(crate) mod boot;
mod devices;
mod flash;
mod high_mmio;
pub(crate) mod reset;

pub(crate) use assemble::{Q35Board, Q35Builder, Q35Host, Q35Plan, build_x86_acpi_config};
pub(crate) use devices::Q35PciIrqs;
use devices::{I8042Reset, OvmfDebugCon};
pub(crate) use flash::load_ovmf_flash;
use flash::read_fw_cfg_file;
#[cfg(all(test, target_os = "linux"))]
pub(crate) use high_mmio::resolve_vmbus_mmio_window;
pub(crate) use high_mmio::{install_ovmf_mmio64, ovmf_gpa_limit, resolve_q35_high_mmio_layout};

/// Maximum combined OVMF flash size (`OVMF_CODE.fd` + optional `OVMF_VARS.fd`, 16 MiB).
pub(crate) const MAX_OVMF_FLASH_BYTES: u64 = 16 * 1024 * 1024;

/// Maximum payload size accepted by `--fw-cfg-file <opt/...=path>` (1 MiB).
const MAX_FW_CFG_FILE_BYTES: usize = 1024 * 1024;

const OVMF_MMIO64_MB: &str = "opt/ovmf/X-PciMmio64Mb";

/// PCI device slot mask reserving `00:1f.0` for the Q35 ICH9 LPC bridge.
pub(crate) const Q35_RESERVED_PCI_SLOTS: u32 = 1u32 << 31;
