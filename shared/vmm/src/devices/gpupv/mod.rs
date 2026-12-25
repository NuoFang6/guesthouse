// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Windows GPU-PV VMBus channels (`gpupv-global` and `gpupv-vgpu`) and 64 GiB DMA-BUF IOMEM window.

mod channel;
mod window;
mod wire;

#[cfg(test)]
mod tests;

use std::path::PathBuf;
use std::time::Duration;

use crate::devices::vmbus::VmbusGuid;

pub use super::gpupv_ids::*;
pub use channel::GpupvChannelDevice;
pub use window::GpupvIomemWindow;

/// Default guest physical base address for the 64 GiB GPU-PV VMBus MMIO window (1 TiB).
pub const GPUPV_VMBUS_WINDOW_BASE: u64 = 0x100_0000_0000;
/// Default size of the GPU-PV VMBus MMIO window (64 GiB).
pub const GPUPV_VMBUS_WINDOW_SIZE: u64 = 0x10_0000_0000;
/// Wire header size shared with `guesthouse-daemon` via `guesthouse-transport`.
pub const GPUPV_FRAME_HEADER_SIZE: usize = guesthouse_transport::HEADER_SIZE;

/// Which of the two `guesthouse-daemon` GPU-PV channels a [`GpupvChannelDevice`] serves.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GpupvRole {
    Global,
    Vgpu,
}

/// Configuration for one GPU-PV VMBus channel device (`gpupv-global` or `gpupv-vgpu`).
#[derive(Clone, Debug)]
pub struct GpupvChannelConfig {
    pub role: GpupvRole,
    pub socket_path: PathBuf,
    pub instance_guid: VmbusGuid,
    pub connect_timeout: Duration,
}

impl GpupvChannelConfig {
    pub fn global(socket_path: PathBuf) -> Self {
        Self {
            role: GpupvRole::Global,
            socket_path,
            instance_guid: GPUPV_GLOBAL_INSTANCE_GUID,
            connect_timeout: Duration::from_secs(5),
        }
    }

    pub fn vgpu(socket_path: PathBuf) -> Self {
        Self {
            role: GpupvRole::Vgpu,
            socket_path,
            instance_guid: GPUPV_VGPU_INSTANCE_GUID,
            connect_timeout: Duration::from_secs(5),
        }
    }
}
