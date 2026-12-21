// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.0
//! Single-source-of-truth Kosm-Bus v1.0 wire ABI for the Profil B paravirtual
//! PCIe hub (`00:06.1`, PCI `1af4:10f2`, sibling to Kosmodrom GPU `1af4:10f1`
//! at `00:06.0`).
//!
//! All constants, register offsets, BAR layouts, and `#[repr(C)]` structures
//! mirror `include/kosm_bus_proto.h` and `include/kosm_bus_proto_services.h`
//! byte-for-byte.

#![no_std]

#[cfg(test)]
extern crate std;

mod constants;
mod ring;
mod services;
mod stream;
mod types;

#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_abi;

pub use constants::*;
pub use ring::*;
pub use services::*;
pub use stream::*;
pub use types::*;
