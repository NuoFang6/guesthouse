//! An Intel card for a Linux guest, as an experiment. It goes the way an AMD card does: a virtio GPU
//! whose 3D virglrenderer runs on the card, with native context handing the guest's own iris and ANV
//! the card's kernel driver, and Venus as the fallback. Upstream's virglrenderer and Mesa have no native
//! context for the xe driver, so the host's half is a patch on the virglrenderer a release builds
//! (`qemu/virglrenderer-xe.patch`) and the guest's half a patch on the Mesa it builds for itself
//! (`guest/linux/setup/guest/amd/xe`).
//!
//! Only a card on the xe driver counts. One on i915 is not offered. A new machine never gets an Intel
//! card by itself: it's chosen in the machine's settings.

use crate::context::Context;
use crate::gpu_maker::GpuMaker;
use crate::render_cards::{RenderCard, render_cards};
use crate::usb::sysfs_text;
use std::fs;

/// The kernel driver a card is bound to, as a link from its PCI device.
const DRIVER_LINK: &str = "device/driver";
const XE_DRIVER: &str = "xe";
/// Set to anything, a chip that starts on Venus for its engine resets starts on native context.
const NATIVE_ANYWAY: &str = "GUESTHOUSE_XE_NATIVE_ANYWAY";
/// Lunar Lake and Panther Lake. On native context the host's xe has reset the engine at the guest's
/// first draw on both, which left the guest's desktop black (reports on the patches' own tracker, an
/// Ultra 7 258V and an Ultra X7 358H). Panther Lake has also worked, for the patches' author.
const RESETS_ON_NATIVE: [u32; 15] = [
    0x6420, 0x64a0, 0x64b0, 0xb080, 0xb081, 0xb082, 0xb083, 0xb084, 0xb085, 0xb086, 0xb087, 0xb08f, 0xb090,
    0xb0a0, 0xb0b0,
];
pub const HELD_ON_VENUS: &str = "The guest is on Venus: on this Intel chip, native context has made the \
                                 host's driver reset the GPU at the guest's first draw.";

pub(crate) fn on_xe(context: &Context, card: &RenderCard) -> bool {
    // A recorded card has no node, and no driver.
    let Some(node) = card.render_node.file_name() else { return false };
    let driver = fs::read_link(context.drm_class.join(node).join(DRIVER_LINK));
    driver.is_ok_and(|driver| driver.file_name().is_some_and(|name| name == XE_DRIVER))
}

/// The Intel render card at `pci` if it is bound to the `xe` driver.
pub(crate) fn xe_card(context: &Context, pci: &str) -> Option<RenderCard> {
    crate::render_cards::render_card(context, GpuMaker::Intel, pci).filter(|card| on_xe(context, card))
}

/// The Intel cards a Linux guest can be given: those the xe driver has, by PCI address.
pub fn xe_cards(context: &Context) -> Vec<RenderCard> {
    render_cards(context, GpuMaker::Intel).into_iter().filter(|card| on_xe(context, card)).collect()
}

fn pci_number(context: &Context, pci: &str, file: &str) -> Option<u32> {
    let text = sysfs_text(&context.pci_devices.join(pci).join(file));
    u32::from_str_radix(text.trim_start_matches("0x"), 16).ok()
}

/// Whether the card at this address is Intel's, by its PCI vendor. A card that has gone is not.
pub fn is_intel(context: &Context, pci: &str) -> bool {
    !pci.is_empty() && pci_number(context, pci, "vendor") == Some(u32::from(GpuMaker::Intel.vendor()))
}

fn resets_on_native(device: u32) -> bool {
    RESETS_ON_NATIVE.contains(&device)
}

fn held(context: &Context, pci: &str, anyway: bool) -> bool {
    !anyway && is_intel(context, pci) && pci_number(context, pci, "device").is_some_and(resets_on_native)
}

/// Whether the card at this address starts its guests on Venus, whatever the guest says of native
/// context: an Intel chip native context is known to reset.
pub fn held_on_venus(context: &Context, pci: &str) -> bool {
    held(context, pci, std::env::var_os(NATIVE_ANYWAY).is_some())
}

#[cfg(test)]
pub mod stand_in {
    use crate::testing::Scratch;
    use std::os::unix::fs::symlink;

    /// The kernel driver the PCI device at `pci` is bound to, as sysfs links it.
    pub fn fake_driver(scratch: &Scratch, pci: &str, driver: &str) {
        let folder = scratch.path(&format!("drivers/{driver}"));
        std::fs::create_dir_all(&folder).unwrap();
        symlink(folder, scratch.path(&format!("pci/{pci}/driver"))).unwrap();
    }
}

#[cfg(test)]
mod tests {
    use super::stand_in::fake_driver;
    use super::*;
    use crate::linux::amd::stand_in::fake_render_node;
    use crate::testing::{Scratch, scratch_context};

    const B580: &str = "0000:03:00.0";
    const OLD_IGPU: &str = "0000:00:02.0";

    fn context(scratch: &Scratch) -> Context {
        let mut context = scratch_context(scratch);
        context.drm_class = scratch.path("drm");
        context.pci_devices = scratch.path("pci");
        context.pci_names = scratch
            .write("pci.ids", "8085  Other\n8086  Intel Corporation\n\te20b  Battlemage G21 [Arc B580]\n");
        context
    }

    #[test]
    fn only_a_card_on_the_xe_driver_is_one_a_linux_guest_can_have() {
        let scratch = Scratch::new();
        fake_render_node(&scratch, 128, OLD_IGPU, "0x8086", 0x4680);
        fake_driver(&scratch, OLD_IGPU, "i915");
        fake_render_node(&scratch, 129, B580, "0x8086", 0xe20b);
        fake_driver(&scratch, B580, "xe");
        fake_render_node(&scratch, 130, "0000:7c:00.0", "0x1002", 0x13c0);
        fake_driver(&scratch, "0000:7c:00.0", "amdgpu");
        let cards = xe_cards(&context(&scratch));
        let found: Vec<(&str, &str)> =
            cards.iter().map(|card| (card.pci.as_str(), card.render_node.to_str().unwrap())).collect();
        assert_eq!(found, [(B580, "/dev/dri/renderD129")]);
        assert!(cards[0].name.contains("Arc B580"), "{}", cards[0].name);
    }

    #[test]
    fn a_card_with_no_driver_bound_is_not_on_xe() {
        let scratch = Scratch::new();
        fake_render_node(&scratch, 128, B580, "0x8086", 0xe20b);
        assert!(xe_cards(&context(&scratch)).is_empty());
    }

    #[test]
    fn a_card_is_intels_by_its_vendor_and_a_gone_one_is_not() {
        let scratch = Scratch::new();
        fake_render_node(&scratch, 128, B580, "0x8086", 0xe20b);
        fake_render_node(&scratch, 129, "0000:7c:00.0", "0x1002", 0x13c0);
        let context = context(&scratch);
        assert!(is_intel(&context, B580));
        assert!(!is_intel(&context, "0000:7c:00.0"));
        assert!(!is_intel(&context, "0000:09:00.0"), "no card there");
        assert!(!is_intel(&context, ""), "the NVIDIA card setup chose");
    }

    #[test]
    fn the_chips_native_context_resets_start_on_venus_unless_told_otherwise() {
        let scratch = Scratch::new();
        fake_render_node(&scratch, 128, OLD_IGPU, "0x8086", 0x64a0);
        fake_render_node(&scratch, 129, B580, "0x8086", 0xe20b);
        // The same device number under another maker is another card.
        fake_render_node(&scratch, 130, "0000:7c:00.0", "0x1002", 0x64a0);
        let context = context(&scratch);
        assert!(held(&context, OLD_IGPU, false), "Lunar Lake");
        assert!(!held(&context, OLD_IGPU, true), "a tester's own choice");
        assert!(!held(&context, B580, false), "Battlemage has run it");
        assert!(!held(&context, "0000:7c:00.0", false));
        assert!(!held(&context, "0000:09:00.0", false), "no card there");
    }
}
