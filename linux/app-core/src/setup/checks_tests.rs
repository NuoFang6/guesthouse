use super::*;
use crate::linux::amd::stand_in::{fake_graphics, fake_render_node};
use crate::setup::cards::stand_in::{NAMES, fake_pci};
use crate::testing::{Scratch, scratch_context};
use std::fs;
use std::os::unix::fs::PermissionsExt;

#[test]
fn only_a_driver_of_another_branch_is_a_branch_failure() {
    let scratch = Scratch::new();
    let mut context = scratch_context(&scratch);
    context.driver_version_file = scratch.path("nothing");
    assert!(check_driver_branch(&context).is_none(), "the driver check says when none is loaded");
    context.driver_version_file = scratch.write("version", "615.90.01\n");
    assert!(check_driver_branch(&context).is_none(), "another point release only warns");
    fs::write(&context.driver_version_file, "620.70.06\n").unwrap();
    assert!(check_driver_branch(&context).is_none(), "the backend has a profile for 620");
    fs::write(&context.driver_version_file, "999.11\n").unwrap();
    let found = check_driver_branch(&context).unwrap();
    assert!(found.state == CheckState::Failed && found.text.contains("999"));
}

#[test]
fn a_failed_host_check_turns_the_gpu_off_and_room_does_not() {
    let scratch = Scratch::new();
    let mut context = scratch_context(&scratch);
    context.driver_version_file = scratch.write("version", "999.11\n");
    context.pci_names = scratch.write("pci.ids", NAMES);
    fake_pci(&scratch, "0000:01:00.0", 0x2704, "0x10de", "0x030000");
    let report = check_host(&context);
    assert!(!report.gpu);
    assert!(report.checks.iter().any(|check| check.title == "Host driver branch"));
}

#[test]
fn the_card_check_says_what_is_known() {
    let scratch = Scratch::new();
    let mut context = scratch_context(&scratch);
    context.pci_devices = scratch.path("pci");
    context.pci_names = scratch.write("pci.ids", NAMES);
    context.drm_class = scratch.path("drm");
    assert_eq!(check_card(&context), None);
    let found = check_cards(&context);
    assert!(
        found.len() == 1
            && found[0].state == CheckState::Failed
            && found[0].text.contains("No NVIDIA, AMD or Intel card")
            && found[0].fix.contains("AMD")
    );
    assert!(!gpu_verdict(&found).any());
    fake_pci(&scratch, "0000:01:00.0", 0x2BB1, "0x10de", "0x030000");
    let found = check_card(&context).unwrap();
    assert!(found.state == CheckState::Failed && found.text.contains("Not supported"));
    assert_eq!(found.part, Part::Nvidia);
    fake_pci(&scratch, "0000:02:00.0", 0x2C05, "0x10de", "0x030000");
    let found = check_card(&context).unwrap();
    assert_eq!(found.state, CheckState::Warning);
    assert!(found.text.contains("Experimental") && found.text.contains("GB203") && !found.fix.is_empty());
    fake_pci(&scratch, "0000:03:00.0", 0x2B85, "0x10de", "0x030000");
    assert_eq!(check_card(&context).unwrap().state, CheckState::Ok);
}

#[test]
fn the_cards_testers_ran_are_tested() {
    let scratch = Scratch::new();
    let mut context = scratch_context(&scratch);
    context.pci_devices = scratch.path("pci");
    context.pci_names = scratch.write("pci.ids", NAMES);
    for device in [0x2C02, 0x2704, 0x2204, 0x21C4] {
        fake_pci(&scratch, "0000:01:00.0", device, "0x10de", "0x030000");
        let found = check_card(&context).unwrap();
        assert_eq!(found.state, CheckState::Ok, "{device:04x}: {}", found.text);
    }
}

#[test]
fn an_amd_card_is_judged_by_its_graphics_generation() {
    let scratch = Scratch::new();
    let mut context = scratch_context(&scratch);
    context.pci_devices = scratch.path("pci");
    context.drm_class = scratch.path("drm");
    fake_render_node(&scratch, 128, "0000:7c:00.0", "0x1002", 0x67DF);
    let found = check_cards(&context);
    assert_eq!(found.len(), 1, "an AMD card alone is no failure of NVIDIA's");
    assert!(found[0].state == CheckState::Failed && found[0].fix.contains("Polaris"), "{found:?}");
    fake_graphics(&scratch, "0000:7c:00.0", 9);
    assert_eq!(check_cards(&context)[0].state, CheckState::Failed, "Vega is before RDNA");
    fake_graphics(&scratch, "0000:7c:00.0", 11);
    let found = check_cards(&context);
    assert!(found[0].state == CheckState::Warning && found[0].text.contains("Experimental"));
    assert_eq!(gpu_verdict(&found), GpuVerdict { nvidia: false, amd: true, intel: false });
    fake_render_node(&scratch, 129, "0000:03:00.0", "0x1002", 0x7550);
    fake_graphics(&scratch, "0000:03:00.0", 12);
    let found = check_cards(&context);
    assert!(found[0].state == CheckState::Ok && found[0].text.contains("at 0000:03:00.0"), "{found:?}");
}

#[test]
fn one_makers_failure_leaves_the_other_makers_card() {
    let check = |state, part| Check { part, ..Check::new("x", state, "", "") };
    let both = [check(CheckState::Failed, Part::Nvidia), check(CheckState::Warning, Part::Amd)];
    assert_eq!(gpu_verdict(&both), GpuVerdict { nvidia: false, amd: true, intel: false });
    let pc_failed = [check(CheckState::Ok, Part::Nvidia), check(CheckState::Failed, Part::Pc)];
    assert!(!gpu_verdict(&pc_failed).any());
}

#[test]
fn a_pc_with_only_an_amd_card_is_not_asked_about_nvidia() {
    let scratch = Scratch::new();
    let mut context = scratch_context(&scratch);
    context.pci_devices = scratch.path("pci");
    context.drm_class = scratch.path("drm");
    context.driver_version_file = scratch.path("nothing");
    fake_render_node(&scratch, 128, "0000:7c:00.0", "0x1002", 0x13C0);
    fake_graphics(&scratch, "0000:7c:00.0", 10);
    assert!(nvidia_checks(&context).is_empty());
    let report = check_host(&context);
    assert!(report.checks.iter().all(|check| !check.title.contains("NVIDIA")), "{:?}", report.checks);
    assert_eq!(check_ubuntu(&context, &["sh"]).state, CheckState::Ok);
}

fn with_render_nodes(scratch: &Scratch, nodes: &[(u32, &str, &str, u32)]) -> Context {
    let mut context = scratch_context(scratch);
    context.pci_devices = scratch.path("pci");
    context.drm_class = scratch.path("drm");
    context.pci_names = scratch.write("pci.ids", NAMES);
    context.driver_version_file = scratch.path("nothing");
    for (minor, pci, vendor, device) in nodes {
        fake_render_node(scratch, *minor, pci, vendor, *device);
    }
    context
}

#[test]
fn a_pc_with_only_an_intel_card_can_run_windows_with_nothing_red_about_nvidia() {
    let scratch = Scratch::new();
    let mut context = with_render_nodes(&scratch, &[(128, "0000:03:00.0", "0x8086", 0xE20B)]);
    // The verdict takes virtualization too, which the PC the tests run on may not have.
    context.kvm = scratch.write("kvm", "");
    let found = check_cards(&context);
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!((found[0].part, found[0].state), (Part::Intel, CheckState::Warning));
    assert!(found[0].text.contains("0000:03:00.0"), "{found:?}");
    assert_eq!(gpu_verdict(&found), GpuVerdict { nvidia: false, amd: false, intel: true });
    assert!(nvidia_checks(&context).is_empty());
    let report = check_host(&context);
    assert!(report.gpu);
    let red = report.checks.iter().filter(|check| check.state == CheckState::Failed);
    assert!(red.clone().all(|check| !check.title.contains("NVIDIA") && check.title != "Graphics card"));
}

#[test]
fn an_intel_card_beside_an_amd_one_changes_nothing_and_an_intel_igpu_it_does_not_run_on_is_not_one() {
    let scratch = Scratch::new();
    let beside = with_render_nodes(
        &scratch,
        &[(128, "0000:7c:00.0", "0x1002", 0x13C0), (129, "0000:03:00.0", "0x8086", 0xE20B)],
    );
    fake_graphics(&scratch, "0000:7c:00.0", 10);
    assert!(check_cards(&beside).iter().all(|check| check.part == Part::Amd));
    let other = Scratch::new();
    let unsupported = with_render_nodes(&other, &[(128, "0000:00:02.0", "0x8086", 0x46A6)]);
    let found = check_cards(&unsupported);
    assert_eq!(found[0].state, CheckState::Failed);
    assert_eq!(found[0].text, "No NVIDIA, AMD or Intel card was found.");
    assert!(!gpu_verdict(&found).any());
}

#[test]
fn an_intel_card_the_daemon_knows_on_i915_says_how_to_give_it_to_xe() {
    let scratch = Scratch::new();
    let context = with_render_nodes(&scratch, &[(128, "0000:00:02.0", "0x8086", 0x64A0)]);
    crate::setup::intel::tests::bind(&scratch, "0000:00:02.0", "i915");
    let found = check_cards(&context);
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!((found[0].part, found[0].state), (Part::Intel, CheckState::Failed));
    assert!(found[0].text.contains("on the i915 driver"), "{}", found[0].text);
    assert!(found[0].fix.contains("xe.force_probe=64a0"), "{}", found[0].fix);
    assert!(!gpu_verdict(&found).any());
}

#[test]
fn an_experimental_card_is_said_before_a_vm_starts_and_a_tested_one_is_not() {
    let scratch = Scratch::new();
    let mut context = scratch_context(&scratch);
    context.pci_devices = scratch.path("pci");
    context.pci_names = scratch.write("pci.ids", NAMES);
    context.driver_version_file = scratch.write("version", format!("{}\n", TESTED_DRIVERS[0]));
    assert_eq!(gpu_warning(&context), None);
    fake_pci(&scratch, "0000:01:00.0", 0x2C05, "0x10de", "0x030000");
    let said = gpu_warning(&context).unwrap();
    assert!(said.contains("card 2c05 is experimental"), "{said}");
    fake_pci(&scratch, "0000:00:01.0", 0x2B85, "0x10de", "0x030000");
    assert_eq!(gpu_warning(&context), None);
    let on_setups = Machine::new("w", "W", "/d", "/v");
    assert_eq!(machine_gpu_warning(&context, &on_setups), None, "setup would choose the tested one");
    let mut on_second = on_setups;
    on_second.use_windows_card(GpuMaker::Nvidia, "0000:01:00.0");
    let said = machine_gpu_warning(&context, &on_second).unwrap();
    assert!(said.contains("card 2c05 is experimental"), "{said}");
    assert!(machine_card_warning(&context, &on_second).is_some_and(|said| said.contains("2c05")));
}

#[test]
fn the_host_driver_is_checked_against_what_was_tested() {
    let scratch = Scratch::new();
    let mut context = scratch_context(&scratch);
    context.driver_version_file = scratch.path("nothing");
    assert_eq!(check_host_driver(&context).state, CheckState::Failed);
    assert!(driver_warning(&context).unwrap().contains("not seem to be loaded"));
    for tested in ["620.70.06", "620.99.01", "615.78.08", "615.90.01"] {
        context.driver_version_file = scratch.write("version", format!("{tested}\n"));
        assert_eq!(check_host_driver(&context).state, CheckState::Ok);
        assert_eq!(driver_warning(&context), None);
    }
    fs::write(&context.driver_version_file, "600.1\n").unwrap();
    let found = check_host_driver(&context);
    assert!(
        found.state == CheckState::Warning
            && found.text.contains("600.1")
            && found.fix.contains(TESTED_DRIVERS[0])
    );
    let warning = driver_warning(&context).unwrap();
    assert!(warning.contains("600.1") && warning.contains("any 620 driver"), "{warning}");
}

#[test]
fn an_amd_card_is_told_when_its_guest_memory_goes_the_slow_way() {
    let scratch = Scratch::new();
    let mut context = scratch_context(&scratch);
    context.udmabuf = scratch.path("udmabuf");
    assert_eq!(check_amd_memory(&context), None, "a PC with no AMD card isn't asked");
    fake_render_node(&scratch, 128, "0000:03:00.0", "0x1002", 0x7550);
    let found = check_amd_memory(&context).unwrap();
    assert!(found.state == CheckState::Warning && found.fix.contains("module"));
    fs::write(&context.udmabuf, "").unwrap();
    fs::set_permissions(&context.udmabuf, fs::Permissions::from_mode(0o600)).unwrap();
    assert_eq!(check_amd_memory(&context).unwrap().state, CheckState::Ok);
    fs::write(&context.udmabuf_limit, "64\n").unwrap();
    let found = check_amd_memory(&context).unwrap();
    assert!(
        found.state == CheckState::Warning
            && found.text.contains("64 MiB")
            && found.fix.contains("size_limit_mb=16384"),
        "{found:?}"
    );
    fs::write(&context.udmabuf_limit, "16384\n").unwrap();
    assert_eq!(check_amd_memory(&context).unwrap().state, CheckState::Ok);
    fs::set_permissions(&context.udmabuf, fs::Permissions::from_mode(0o000)).unwrap();
    let found = check_amd_memory(&context).unwrap();
    assert!(
        rustix::process::geteuid().is_root()
            || (found.state == CheckState::Warning && found.fix.contains("usermod"))
    );
}

#[test]
fn a_closed_udmabuf_does_not_take_the_gpu_from_a_pc() {
    let scratch = Scratch::new();
    let mut context = scratch_context(&scratch);
    context.udmabuf = scratch.path("udmabuf");
    let before = check_host(&context).gpu;
    fake_render_node(&scratch, 128, "0000:03:00.0", "0x1002", 0x7550);
    let report = check_host(&context);
    assert_eq!(report.gpu, before);
    assert!(report.checks.iter().any(|check| check.title == "AMD card's guest memory"));
}

#[test]
fn kvm_must_be_there_and_open() {
    let scratch = Scratch::new();
    let mut context = scratch_context(&scratch);
    context.kvm = scratch.path("kvm");
    let found = check_kvm(&context);
    assert!(found.state == CheckState::Failed && found.fix.contains("firmware"));
    fs::write(&context.kvm, "").unwrap();
    fs::set_permissions(&context.kvm, fs::Permissions::from_mode(0o600)).unwrap();
    assert_eq!(check_kvm(&context).state, CheckState::Ok);
    fs::set_permissions(&context.kvm, fs::Permissions::from_mode(0o000)).unwrap();
    let found = check_kvm(&context);
    assert!(
        rustix::process::geteuid().is_root()
            || (found.state == CheckState::Failed && found.fix.contains("usermod"))
    );
}

#[test]
fn qemu_must_run_and_says_why_if_it_cannot() {
    let scratch = Scratch::new();
    let mut context = scratch_context(&scratch);
    context.paths.qemu = scratch.path("qemu");
    let found = check_qemu(&context);
    assert!(found.state == CheckState::Failed && found.fix.contains("qemu/README.md"));
    let script = "#!/bin/sh\necho 'error while loading shared libraries: libslirp.so.0' >&2\nexit 127\n";
    scratch.program("qemu", script);
    let found = check_qemu(&context);
    assert!(
        found.state == CheckState::Failed
            && found.text.contains("libslirp.so.0")
            && found.fix.contains("dnf install")
    );
    scratch.program("qemu", "#!/bin/sh\necho QEMU\n");
    assert_eq!(check_qemu(&context).state, CheckState::Ok);
}

#[test]
fn nothing_about_ubuntu_stops_it_booting() {
    let scratch = Scratch::new();
    let mut context = scratch_context(&scratch);
    context.driver_version_file = scratch.write("version", "615.78.08\n");
    assert_eq!(check_ubuntu(&context, &["sh"]).state, CheckState::Ok);
    fs::write(&context.driver_version_file, "615.71.10\n").unwrap();
    let found = check_ubuntu(&context, &["sh"]);
    assert!(found.state == CheckState::Warning && found.fix.contains("615.71.10"));
    fs::write(&context.driver_version_file, "620.70.06\n").unwrap();
    assert_eq!(check_ubuntu(&context, &["sh"]).state, CheckState::Ok);
    fs::write(&context.driver_version_file, "625.11\n").unwrap();
    let found = check_ubuntu(&context, &["sh"]);
    assert!(found.state == CheckState::Warning && found.text.contains("no GPU") && found.fix.contains("625"));
    let found = check_ubuntu(&context, &["no-such-tool"]);
    assert!(found.state == CheckState::Warning && found.text.contains("no-such-tool"));
}

#[test]
fn missing_tools_are_named() {
    let scratch = Scratch::new();
    let mut context = scratch_context(&scratch);
    context.paths.firmware.vars = scratch.path("nothing");
    let found = check_tools(&context, &["no-such-tool", "sh"]);
    assert_eq!(found.state, CheckState::Failed);
    assert!(
        found.text.contains("no-such-tool") && found.text.contains("OVMF") && !found.text.contains("sh,")
    );
}

#[test]
fn the_fix_names_packages_only_for_what_is_missing() {
    let found = tools_fix(&[FIRMWARE]);
    assert_eq!(
        found,
        "On Fedora: sudo dnf install edk2-ovmf. On Debian or Ubuntu: sudo apt install ovmf. On Arch: sudo \
         pacman -S edk2-ovmf."
    );
    let found = tools_fix(&["qemu-img", "swtpm"]);
    assert!(found.contains("apt install qemu-utils swtpm.") && !found.contains("ovmf"), "{found}");
    assert_eq!(tools_fix(&["no-such-tool"]), "");
}

#[test]
fn with_everything_missing_the_fix_names_every_package() {
    let mut missing = TOOLS.to_vec();
    missing.push(FIRMWARE);
    assert_eq!(
        tools_fix(&missing),
        "On Fedora: sudo dnf install 7zip genisoimage qemu-img swtpm edk2-ovmf. On Debian or Ubuntu: sudo apt \
         install 7zip genisoimage qemu-utils swtpm ovmf. On Arch: sudo pacman -S 7zip cdrtools qemu-img swtpm \
         edk2-ovmf."
    );
}

#[test]
fn every_tool_has_a_package_to_name() {
    for tool in TOOLS {
        assert!(TOOL_PACKAGES.iter().any(|(named, _)| *named == tool), "{tool}");
    }
}

#[test]
fn the_ram_is_judged_by_what_a_gpu_machine_could_have() {
    let states =
        [(8, CheckState::Failed), (11, CheckState::Warning), (16, CheckState::Warning), (32, CheckState::Ok)];
    for (total_gib, state) in states {
        let found = judge_ram(&RamOffer::new(total_gib * crate::host::GIB, 0, Default::default()));
        assert_eq!(found.state, state, "{total_gib}");
        assert!(found.text.contains(&format!("This PC has {total_gib} GiB of RAM")), "{}", found.text);
        assert!(!found.fix.contains("/dev/shm") && !found.text.contains("/dev/shm"));
    }
}

#[test]
fn the_driver_needs_room_too() {
    let place = Path::new("/");
    assert_eq!(judge_disk(INSTALL_ROOM_GIB as f64, place, false).state, CheckState::Failed);
    let room = (INSTALL_ROOM_GIB + DRIVER_ROOM_GIB) as f64;
    assert_eq!(judge_disk(room, place, false).state, CheckState::Ok);
}

#[test]
fn with_a_windows_machine_made_too_little_room_is_only_a_warning() {
    let found = judge_disk(42.0, Path::new("/"), true);
    assert!(found.state == CheckState::Warning && found.fix.contains("new Windows machine"), "{found:?}");
}

#[test]
fn the_nearest_folder_is_found() {
    let scratch = Scratch::new();
    assert_eq!(existing_parent(&scratch.path("a/b/store")), scratch.root());
}
