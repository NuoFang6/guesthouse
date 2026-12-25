//! The numbers of the adapter query that each host needs: how long the answer's parts are, and where in the
//! block a few fields lie. The Linux host builds the answer itself, in `linux/backend-amd`.

/// The adapter query type that asks for the block, DXGKQAITYPE_UMDRIVERPRIVATE.
pub const QUERY_TYPE: u32 = 0;

/// The header's size, which is also the shortest buffer the query takes.
pub const HEADER_SIZE: usize = 0x960;

/// The block's size. It follows the header in the query's answer.
pub const BLOCK_SIZE: usize = 0x3A00;

/// Two smaller answers that may follow the header in the block's place, told apart by the size asked for: the
/// directory of what the kernel driver offers, and the per-adapter record. Neither has [`SYSTEM_FLAGS`].
pub const DIRECTORY_SIZE: usize = 0x200;
pub const ADAPTER_RECORD_SIZE: usize = 0x260;

/// The block's version, major and minor. The guest's user-mode driver keeps a copy and doesn't
/// check either, but these are what AMD's own kernel driver says.
pub const MAJOR_VERSION: usize = 0x000;
pub const MINOR_VERSION: usize = 0x004;
pub const BLOCK_VERSION: (u32, u32) = (1, 2);

/// Which generation the card is of, by amdgpu's AMDGPU_FAMILY_* number.
pub const FAMILY: usize = 0xA04;
/// RDNA1 and RDNA2: Navi 1x and 2x, Van Gogh, Rembrandt, and the graphics in the Ryzen 7000 and 9000 desktop
/// processors and in Mendocino.
const FAMILIES_WITH_WRAPPER: [u32; 5] = [143, 144, 146, 149, 151];

/// Whether the driver for cards of this family puts a wrapper before an allocation's private data. See
/// [`super::allocation::Form`].
pub fn wraps_allocations(family: u32) -> bool {
    FAMILIES_WITH_WRAPPER.contains(&family)
}

pub const SYSTEM_FLAGS: usize = 0x208;
/// The guest runs in a virtual machine. The secure-VM, IOMMU, Thunderbolt and USB4 bits stay clear.
pub const SYSTEM_IN_VIRTUAL_MACHINE: u32 = 1 << 1;

/// The sum the guest checks the block against, kept in the block. See [`super::bytes::index_xor_sum`].
pub const CHECKSUM: usize = 0x2E20;

/// The newest submission checksum the kernel takes, which bounds the version a submission's
/// checksum record may give. One is AMD's own default.
pub const SUBMISSION_CHECKSUM_VERSION: u32 = 1;
