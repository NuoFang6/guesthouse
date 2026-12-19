// SPDX-License-Identifier: GPL-2.0-or-later
//! ARM64 platform peripherals for `guesthouse-vmm`: PL011 UART, PL031 RTC,
//! QEMU-compatible `fw_cfg` MMIO+DMA, and PL061 GPIO / GED graceful powerdown.

pub mod fw_cfg;
pub mod ged;
pub mod pl011;
pub mod pl031;

pub use fw_cfg::FwCfg;
pub use ged::Ged;
pub use pl011::Pl011;
pub use pl031::Pl031;
