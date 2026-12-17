//! What the Display area's rows say that only files can tell: the display driver's state in the
//! machine's folder, what the app found out about this PC's screen and HDR, whether this build has the
//! driver, and the cards a machine can be given. Read on a job's thread for the machine shown, while
//! one of the area's tabs shows, and again every few seconds as a task changes them (the GTK app read
//! them as each refresh came).

use guesthouse_app_core::card_choice::{CardChoice, same_maker_choices, windows_card_choices};
use guesthouse_app_core::context::Context;
use guesthouse_app_core::display::{
    DisplayState as DriverState, DriverPackage, ScreenHdr, read_state, screen_hdr,
};
use guesthouse_app_core::gpu_maker::GpuMaker;
use guesthouse_app_core::linux::amd::amd_cards;
use guesthouse_app_core::linux::xe::xe_cards;
use guesthouse_app_core::machine::{Kind, Machine};
use guesthouse_app_core::render_cards::render_cards;

/// What was read for one machine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DisplayFacts {
    pub machine: String,
    pub driver: DriverState,
    pub hdr: ScreenHdr,
    /// This build has the display driver to put in Windows.
    pub package: bool,
    /// The installed macOS part offers the chosen size and rate to the guest.
    pub macos_display_modes: bool,
    /// This PC's AMD cards, by PCI address, with what to call them. For a Linux guest, its Intel cards
    /// on the xe driver come after them, named as the experiment they are.
    pub amd_cards: Vec<(String, String)>,
    /// Every card with a render node, for Android.
    pub render_cards: Vec<(String, String)>,
    /// A Windows machine's cards.
    pub windows: Option<WindowsCards>,
}

/// The cards a Windows machine may run on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WindowsCards {
    /// Its maker's cards, its own among them.
    pub choices: Vec<CardChoice>,
    /// How many cards a Windows machine could run on here, of any maker.
    pub offered: usize,
    pub own_card_here: bool,
}

impl DisplayFacts {
    /// What is known before anything was read: what the preview and the tests make up start from.
    #[cfg(any(test, feature = "preview"))]
    pub fn unknown(machine: &str) -> Self {
        Self {
            machine: machine.to_owned(),
            driver: DriverState::default(),
            hdr: ScreenHdr::CantTell,
            package: false,
            macos_display_modes: false,
            amd_cards: Vec::new(),
            render_cards: Vec::new(),
            windows: None,
        }
    }
}

fn named(pci: &str, name: &str) -> (String, String) {
    (pci.to_owned(), format!("{name} at {pci}"))
}

/// The cards a Linux guest's virtio GPU can run on. macOS takes an AMD card only.
fn linux_cards(context: &Context, machine: &Machine) -> Vec<(String, String)> {
    let mut cards: Vec<(String, String)> =
        amd_cards(context).iter().map(|card| named(&card.pci, &card.name)).collect();
    if !machine.macos() {
        let intel = xe_cards(context);
        cards.extend(
            intel
                .iter()
                .map(|card| (card.pci.clone(), format!("{} at {}, experimental", card.name, card.pci))),
        );
    }
    cards
}

/// Reads them. It reads a few small files and the PCI devices' folders, so it is a job's.
pub fn read(context: &Context, machine: &Machine) -> DisplayFacts {
    let windows = (machine.kind == Kind::Windows).then(|| {
        let offered = windows_card_choices(context);
        WindowsCards {
            choices: same_maker_choices(context, machine),
            own_card_here: offered.iter().any(|choice| choice.is_machines(machine)),
            offered: offered.len(),
        }
    });
    let amd = machine.kind == Kind::Linux || (machine.kind == Kind::Plain && !machine.android());
    let render = GpuMaker::ALL.into_iter().flat_map(|maker| render_cards(context, maker));
    DisplayFacts {
        machine: machine.id.clone(),
        driver: if machine.kind == Kind::Windows {
            read_state(context, machine)
        } else {
            DriverState::default()
        },
        hdr: screen_hdr(context),
        package: DriverPackage::find(context).is_some(),
        macos_display_modes: machine.macos()
            && guesthouse_app_core::macos_part::supports_display_modes(&context.paths),
        amd_cards: if amd { linux_cards(context, machine) } else { Vec::new() },
        render_cards: if machine.android() {
            render
                .filter(|card| !card.render_node.as_os_str().is_empty())
                .map(|card| named(&card.pci, &card.name))
                .collect()
        } else {
            Vec::new()
        },
        windows,
    }
}

/// A guest's card choices, as the GTK app's `gpu_choice` lists them: the NVIDIA card under the
/// guest's own words for it, each AMD card, and the chosen one if it has gone. Empty when there is
/// nothing to choose: no AMD card here and none chosen.
pub fn amd_choices(facts: &DisplayFacts, chosen: &str, nvidia: &str) -> Vec<(String, String)> {
    if facts.amd_cards.is_empty() && chosen.is_empty() {
        return Vec::new();
    }
    let mut choices = vec![(String::new(), nvidia.to_owned())];
    choices.extend(facts.amd_cards.iter().cloned());
    if !choices.iter().any(|(pci, _)| pci == chosen) {
        choices.push((chosen.to_owned(), format!("The card at {chosen}, which isn't in this PC now")));
    }
    choices
}

/// Android's card choices: any card, NVIDIA's first, then each with a render node, and the chosen one
/// if it has gone.
pub fn android_choices(facts: &DisplayFacts, chosen: &str) -> Vec<(String, String)> {
    let mut choices = vec![(String::new(), ANDROID_AUTOMATIC.to_owned())];
    choices.extend(facts.render_cards.iter().cloned());
    if !choices.iter().any(|(pci, _)| pci == chosen) {
        choices.push((chosen.to_owned(), format!("The card at {chosen}, which isn't in this PC now")));
    }
    choices
}

pub const ANDROID_AUTOMATIC: &str = "Any, NVIDIA's first";
/// What a Linux guest calls the NVIDIA card in its choice.
pub const LINUX_NVIDIA: &str = "NVIDIA, forwarded";
/// What macOS calls it.
pub const MACOS_NVIDIA: &str = "The NVIDIA card";

#[cfg(test)]
mod tests {
    use super::*;
    use guesthouse_app_core::testing::{Scratch, scratch_context};
    use std::os::unix::fs::symlink;

    /// A card with a render node, bound to a kernel driver, as sysfs lays one out.
    fn card(scratch: &Scratch, node: u32, pci: &str, vendor: &str, device: u32, driver: &str) {
        scratch.write(&format!("pci/{pci}/vendor"), format!("{vendor}\n"));
        scratch.write(&format!("pci/{pci}/device"), format!("0x{device:04x}\n"));
        let folder = scratch.path(&format!("drm/renderD{node}"));
        std::fs::create_dir_all(&folder).unwrap();
        symlink(scratch.path(&format!("pci/{pci}")), folder.join("device")).unwrap();
        let bound = scratch.path(&format!("drivers/{driver}"));
        std::fs::create_dir_all(&bound).unwrap();
        symlink(bound, scratch.path(&format!("pci/{pci}/driver"))).unwrap();
    }

    #[test]
    fn a_linux_guest_is_offered_an_intel_card_on_xe_after_amds_and_macos_is_not() {
        let scratch = Scratch::new();
        card(&scratch, 128, "0000:7c:00.0", "0x1002", 0x13c0, "amdgpu");
        card(&scratch, 129, "0000:03:00.0", "0x8086", 0xe20b, "xe");
        card(&scratch, 130, "0000:00:02.0", "0x8086", 0x4680, "i915");
        let mut context = scratch_context(&scratch);
        context.drm_class = scratch.path("drm");
        context.pci_devices = scratch.path("pci");
        context.pci_names = scratch.path("no-pci.ids");
        let linux = Machine { kind: Kind::Linux, ..Machine::new("u", "U", "/d", "") };
        let offered = read(&context, &linux).amd_cards;
        let addresses: Vec<&str> = offered.iter().map(|(pci, _)| pci.as_str()).collect();
        assert_eq!(addresses, ["0000:7c:00.0", "0000:03:00.0"], "the card on i915 is not offered");
        assert!(!offered[0].1.contains("experimental"), "{}", offered[0].1);
        assert!(offered[1].1.ends_with("at 0000:03:00.0, experimental"), "{}", offered[1].1);
        let macos = Machine {
            kind: Kind::Plain,
            opencore: "/m/opencore.img".into(),
            ..Machine::new("m", "M", "/d", "")
        };
        assert!(macos.macos());
        let offered = read(&context, &macos).amd_cards;
        assert_eq!(offered.len(), 1, "macOS takes an AMD card only: {offered:?}");
    }
}
