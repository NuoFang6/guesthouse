// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.0
//! Modern VirtIO 1.0 PCI transport and high-performance devices:
//! multi-queue `virtio-blk`, `ram-swap` (`pv-hswap`), `virtio-rng`, and `smoltcp` `virtio-net`.

pub mod balloon;
pub mod blk;
pub mod net;
pub mod pci;
pub mod queue;
pub mod ram_swap;
pub mod rng;

pub use balloon::VirtioBalloonDevice;
pub use blk::{BlockBackend, BlockFlushMode, FileBlockBackend, VirtioBlkDevice};
pub use net::{HostFwd, NetStack, VirtioNetConfig, VirtioNetDevice};
pub use pci::{VirtioActivateContext, VirtioDevice, VirtioInterrupt, VirtioPciDevice};
pub use queue::{Descriptor, DescriptorChain, Virtqueue};
pub use ram_swap::RamSwapBackend;
pub use rng::VirtioRngDevice;

/// VirtIO 1.0 common transport feature bits.
pub const VIRTIO_RING_F_INDIRECT_DESC: u64 = 1 << 28;
pub const VIRTIO_RING_F_EVENT_IDX: u64 = 1 << 29;
pub const VIRTIO_F_VERSION_1: u64 = 1 << 32;
pub const VIRTIO_F_ACCESS_PLATFORM: u64 = 1 << 33;

/// Common modern VirtIO 1.0 transport features advertised by all devices.
pub const VIRTIO_COMMON_FEATURES: u64 =
    VIRTIO_F_VERSION_1 | VIRTIO_RING_F_INDIRECT_DESC | VIRTIO_RING_F_EVENT_IDX;
