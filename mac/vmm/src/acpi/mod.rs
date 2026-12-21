// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.0
//! ARM64 ACPI 6.4+ table generator, AML bytecode encoder, and QEMU
//! `bios-linker-loader` emitter for `guesthouse-vmm`.
//!
//! Exposes `etc/acpi/tables`, `etc/acpi/rsdp`, and `etc/table-loader` through
//! [`crate::devices::FwCfg`] so EDK2 `ArmVirtQemu` `AcpiPlatformDxe` installs
//! the full hardware-reduced ACPI table set for both Linux ARM64 (`acpi=force`
//! / UEFI ACPI) and Windows 11 ARM64 guests.

pub mod aml;
pub mod loader;
pub mod tables;

#[cfg(test)]
mod tests;

use crate::acpi::loader::{ACPI_LOADER_FILE, ACPI_RSDP_FILE, ACPI_TABLES_FILE};

/// Guest hardware configuration used to generate ACPI tables.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AcpiConfig {
    /// Number of guest vCPUs (`1..=256`).
    pub num_cpus: u32,
    /// Guest RAM size in bytes.
    pub ram_size: u64,
    /// Whether to expose the TPM 2.0 CRB ACPI table (`TPM2`) and DSDT device (`TPM0` / `MSFT0101`).
    pub tpm_enabled: bool,
    /// Host-selected IPA memory map (`IPA36` or `IPA40`).
    pub ipa_layout: crate::layout::IpaLayout,
}

/// Generated `fw_cfg` blobs for EDK2 `AcpiPlatformDxe` / QEMU `bios-linker-loader`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AcpiBlobs {
    /// Payload for `fw_cfg` file `"etc/acpi/tables"`.
    pub tables: Vec<u8>,
    /// Payload for `fw_cfg` file `"etc/acpi/rsdp"`.
    pub rsdp: Vec<u8>,
    /// Payload for `fw_cfg` file `"etc/table-loader"`.
    pub loader: Vec<u8>,
}

/// Build the complete ARM64 ACPI 6.4+ table blob, RSDP, and `bios-linker-loader` script.
pub fn build_acpi_tables(cfg: &AcpiConfig) -> AcpiBlobs {
    tables::build_all(cfg)
}

/// Register `"etc/acpi/tables"`, `"etc/acpi/rsdp"`, and `"etc/table-loader"` in `fw_cfg`.
pub fn install_fw_cfg(fw_cfg: &crate::devices::FwCfg, blobs: &AcpiBlobs) {
    fw_cfg.add_file(ACPI_TABLES_FILE, blobs.tables.clone());
    fw_cfg.add_file(ACPI_RSDP_FILE, blobs.rsdp.clone());
    fw_cfg.add_file(ACPI_LOADER_FILE, blobs.loader.clone());
}
