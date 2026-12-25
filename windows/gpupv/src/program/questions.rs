//! Which questions about the card a guest may ask.
//!
//! A question's bytes go to Windows as the guest wrote them. So only kinds that are plain numbers and text get
//! there, each with the size that Windows gives it. The guest is told that there is no answer to any other, and
//! the log says which it was.

use std::ops::RangeInclusive;

use windows_sys::Wdk::Graphics::Direct3D as d3d;
use windows_sys::core::BOOL;

/// The vendor's description of the card. Its form is the vendor's, so it goes to the vendor's driver unread.
const DESCRIPTIONS: RangeInclusive<usize> = 1..=0x20000;
/// A setting: what is asked, and room for the answer after it.
const SETTINGS: RangeInclusive<usize> = size_of::<d3d::D3DDDI_QUERYREGISTRY_INFO>()..=0x20000;

const fn exactly<T>() -> RangeInclusive<usize> {
    size_of::<T>()..=size_of::<T>()
}

/// Each kind with its sizes. One belongs here only if nothing in it is an address, it changes nothing, and it
/// isn't about a screen of the host's.
const ALLOWED: [(i32, RangeInclusive<usize>); 36] = [
    (d3d::KMTQAITYPE_UMDRIVERPRIVATE, DESCRIPTIONS),
    (d3d::KMTQAITYPE_UMDRIVERNAME, exactly::<d3d::D3DKMT_UMDFILENAMEINFO>()),
    (d3d::KMTQAITYPE_UMOPENGLINFO, exactly::<d3d::D3DKMT_OPENGLINFO>()),
    (d3d::KMTQAITYPE_GETSEGMENTSIZE, exactly::<d3d::D3DKMT_SEGMENTSIZEINFO>()),
    (d3d::KMTQAITYPE_FLIPQUEUEINFO, exactly::<d3d::D3DKMT_FLIPQUEUEINFO>()),
    (d3d::KMTQAITYPE_ADAPTERREGISTRYINFO, exactly::<d3d::D3DKMT_ADAPTERREGISTRYINFO>()),
    (d3d::KMTQAITYPE_CHECKDRIVERUPDATESTATUS, exactly::<BOOL>()),
    (d3d::KMTQAITYPE_DRIVERVERSION, exactly::<d3d::D3DKMT_DRIVERVERSION>()),
    (d3d::KMTQAITYPE_ADAPTERTYPE, exactly::<d3d::D3DKMT_ADAPTERTYPE>()),
    (d3d::KMTQAITYPE_WDDM_1_2_CAPS, exactly::<d3d::D3DKMT_WDDM_1_2_CAPS>()),
    (d3d::KMTQAITYPE_UMD_DRIVER_VERSION, exactly::<d3d::D3DKMT_UMD_DRIVER_VERSION>()),
    (d3d::KMTQAITYPE_DIRECTFLIP_SUPPORT, exactly::<d3d::D3DKMT_DIRECTFLIP_SUPPORT>()),
    (d3d::KMTQAITYPE_WDDM_1_3_CAPS, exactly::<d3d::D3DKMT_WDDM_1_3_CAPS>()),
    (d3d::KMTQAITYPE_WDDM_2_0_CAPS, exactly::<d3d::D3DKMT_WDDM_2_0_CAPS>()),
    (d3d::KMTQAITYPE_NODEMETADATA, exactly::<d3d::D3DKMT_NODEMETADATA>()),
    (d3d::KMTQAITYPE_XBOX, exactly::<d3d::D3DKMT_XBOX>()),
    (d3d::KMTQAITYPE_PHYSICALADAPTERCOUNT, exactly::<d3d::D3DKMT_PHYSICAL_ADAPTER_COUNT>()),
    (d3d::KMTQAITYPE_PHYSICALADAPTERDEVICEIDS, exactly::<d3d::D3DKMT_QUERY_DEVICE_IDS>()),
    (d3d::KMTQAITYPE_QUERY_GPUMMU_CAPS, exactly::<d3d::D3DKMT_QUERY_GPUMMU_CAPS>()),
    (d3d::KMTQAITYPE_QUERYREGISTRY, SETTINGS),
    (d3d::KMTQAITYPE_KMD_DRIVER_VERSION, exactly::<d3d::D3DKMT_KMD_DRIVER_VERSION>()),
    (d3d::KMTQAITYPE_CHECKDRIVERUPDATESTATUS_RENDER, exactly::<BOOL>()),
    (d3d::KMTQAITYPE_DRIVERVERSION_RENDER, exactly::<d3d::D3DKMT_DRIVERVERSION>()),
    (d3d::KMTQAITYPE_ADAPTERTYPE_RENDER, exactly::<d3d::D3DKMT_ADAPTERTYPE>()),
    (d3d::KMTQAITYPE_WDDM_1_2_CAPS_RENDER, exactly::<d3d::D3DKMT_WDDM_1_2_CAPS>()),
    (d3d::KMTQAITYPE_WDDM_1_3_CAPS_RENDER, exactly::<d3d::D3DKMT_WDDM_1_3_CAPS>()),
    (d3d::KMTQAITYPE_QUERY_ADAPTER_UNIQUE_GUID, exactly::<d3d::D3DKMT_QUERY_ADAPTER_UNIQUE_GUID>()),
    (d3d::KMTQAITYPE_NODEPERFDATA, exactly::<d3d::D3DKMT_NODE_PERFDATA>()),
    (d3d::KMTQAITYPE_ADAPTERPERFDATA, exactly::<d3d::D3DKMT_ADAPTER_PERFDATA>()),
    (d3d::KMTQAITYPE_DRIVER_DESCRIPTION, exactly::<d3d::D3DKMT_DRIVER_DESCRIPTION>()),
    (d3d::KMTQAITYPE_DRIVER_DESCRIPTION_RENDER, exactly::<d3d::D3DKMT_DRIVER_DESCRIPTION>()),
    (d3d::KMTQAITYPE_WDDM_2_7_CAPS, exactly::<d3d::D3DKMT_WDDM_2_7_CAPS>()),
    (d3d::KMTQAITYPE_WDDM_2_9_CAPS, exactly::<d3d::D3DKMT_WDDM_2_9_CAPS>()),
    (d3d::KMTQAITYPE_CROSSADAPTERRESOURCE_SUPPORT, exactly::<d3d::D3DKMT_CROSSADAPTERRESOURCE_SUPPORT>()),
    (d3d::KMTQAITYPE_WDDM_3_0_CAPS, exactly::<d3d::D3DKMT_WDDM_3_0_CAPS>()),
    (d3d::KMTQAITYPE_WDDM_3_1_CAPS, exactly::<d3d::D3DKMT_WDDM_3_1_CAPS>()),
];

/// Why a question doesn't get to Windows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum No {
    /// Not one that a guest may ask.
    Kind,
    Size,
}

/// The kind as Windows has it, if a guest may ask that with so many bytes.
pub(super) fn allowed(kind: u32, size: usize) -> Result<i32, No> {
    let (kind, sizes) = ALLOWED.iter().find(|(one, _)| u32::try_from(*one) == Ok(kind)).ok_or(No::Kind)?;
    if sizes.contains(&size) { Ok(*kind) } else { Err(No::Size) }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What a Linux guest with an AMD card has to be able to ask.
    const SEEN: [(u32, usize); 26] = [
        (0, 2400),
        (0, 2912),
        (0, 2915),
        (0, 3008),
        (0, 17248),
        (1, 524),
        (3, 24),
        (13, 4),
        (15, 4),
        (17, 12),
        (18, 8),
        (24, 4),
        (27, 4),
        (30, 4),
        (31, 28),
        (34, 12),
        (48, 552),
        (48, 1064),
        (55, 4),
        (56, 4),
        (60, 80),
        (61, 56),
        (62, 64),
        (66, 8192),
        // The two that this program itself asks.
        (25, 4 + size_of::<d3d::DXGK_NODEMETADATA>()),
        (49, 8),
    ];

    #[test]
    fn what_amds_driver_asks_is_allowed() {
        for (kind, size) in SEEN {
            assert_eq!(allowed(kind, size), Ok(kind as i32), "{kind} with {size} bytes");
        }
    }

    #[test]
    fn a_question_has_the_size_that_windows_gives_it() {
        for (kind, sizes) in ALLOWED {
            for size in [0, sizes.start() - 1, sizes.end() + 1, usize::MAX] {
                assert_eq!(allowed(kind as u32, size), Err(No::Size), "{kind} with {size} bytes");
            }
        }
    }

    /// Only plain questions about the card itself are asked.
    #[test]
    fn a_question_with_addresses_or_about_the_host_is_not_asked() {
        for kind in [7, 9, 10, 41, 47, 14, 81, 0x8000_0000, u32::MAX] {
            for size in [0, 4, 24, 552, 8192] {
                assert_eq!(allowed(kind, size), Err(No::Kind), "{kind}");
            }
        }
    }

    #[test]
    fn no_question_is_there_twice() {
        for (at, (kind, _)) in ALLOWED.iter().enumerate() {
            assert!(!ALLOWED[..at].iter().any(|(other, _)| other == kind), "{kind}");
        }
    }
}
