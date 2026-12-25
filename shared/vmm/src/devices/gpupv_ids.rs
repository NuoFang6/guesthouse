// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! The names of the two VMBus channels of a guest's graphics card, on every host.

use crate::devices::vmbus::VmbusGuid;

/// GPU-PV Global channel class GUID (`dde9cbc0-5060-4436-9448-ea1254a5d177`).
pub const GPUPV_GLOBAL_CLASS_GUID: VmbusGuid =
    VmbusGuid::from_fields(0xdde9_cbc0, 0x5060, 0x4436, [0x94, 0x48, 0xea, 0x12, 0x54, 0xa5, 0xd1, 0x77]);
/// Default GPU-PV Global channel instance GUID (`711dad3a-73ce-468b-90a9-ede6906841b2`).
pub const GPUPV_GLOBAL_INSTANCE_GUID: VmbusGuid =
    VmbusGuid::from_fields(0x711d_ad3a, 0x73ce, 0x468b, [0x90, 0xa9, 0xed, 0xe6, 0x90, 0x68, 0x41, 0xb2]);
/// Default MMIO aperture advertised on the Global channel offer (8 GiB, in MiB).
pub const GPUPV_GLOBAL_MMIO_MB: u16 = 8192;

/// GPU-PV vGPU channel class GUID (`6e382d18-3336-4f4b-acc4-2b7703d4df4a`).
pub const GPUPV_VGPU_CLASS_GUID: VmbusGuid =
    VmbusGuid::from_fields(0x6e38_2d18, 0x3336, 0x4f4b, [0xac, 0xc4, 0x2b, 0x77, 0x03, 0xd4, 0xdf, 0x4a]);
/// Default GPU-PV vGPU channel instance GUID (`7a1e2f30-4c55-4d6e-9f10-0123456789ab`).
pub const GPUPV_VGPU_INSTANCE_GUID: VmbusGuid =
    VmbusGuid::from_fields(0x7a1e_2f30, 0x4c55, 0x4d6e, [0x9f, 0x10, 0x01, 0x23, 0x45, 0x67, 0x89, 0xab]);
