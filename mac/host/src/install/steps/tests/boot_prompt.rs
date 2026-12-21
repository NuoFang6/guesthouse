// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.0

/// The firmware's lines for a Windows disc, as the serial port of the contributor's machine had them.
const FIRMWARE_STARTS: &str = "BdsDxe: starting Boot0002 \"UEFI QEMU QEMU USB HARDDRIVE 1-0000:00:01.0-3\"";
const PROMPT: &str = "Press any key to boot from CD or DVD......";

/// A Windows install's steps on the stand-in guest, for what happens before the installer runs.
fn windows_steps<'a>(world: &World, network: &'a mut Network, control: &'a mut Control) -> RealSteps<'a> {
    RealSteps { setup: world.setup(Guest::Windows, true), transport: network, control }
}

#[test]
fn the_key_is_pressed_while_the_boot_prompt_stands_and_stops_after() {
    let world = World::new("prompt");
    let mut control = Control::default();
    control.says = vec![(2_000, FIRMWARE_STARTS.into()), (3_000, PROMPT.into())];
    let mut network = Network;
    windows_steps(&world, &mut network, &mut control).pass_boot_prompt().unwrap();
    let times: Vec<u64> = control.pressed.iter().map(|(at, _)| *at).collect();
    assert!(control.pressed.iter().all(|(_, key)| key == "spc"));
    // Nothing before the firmware started the disc, a key every half second from then, and none
    // once the prompt had stood for its countdown.
    assert_eq!(times.first(), Some(&2_000));
    assert!(times.windows(2).all(|pair| pair[1] - pair[0] == 500));
    assert!(*times.last().unwrap() < 3_000 + 8_000);
    assert_eq!(times.len(), 18);
    let _ = fs::remove_dir_all(world.root);
}

#[test]
fn a_second_prompt_after_a_time_out_is_answered_too_and_the_installer_ends_it() {
    let world = World::new("second");
    let mut control = Control::default();
    control.says = vec![
        (1_000, PROMPT.into()),
        (2_000, "Error: Image at 00045CDF000 start failed: Time out".into()),
        (4_000, PROMPT.into()),
        (9_000, "guesthouse: system installed".into()),
    ];
    let mut network = Network;
    windows_steps(&world, &mut network, &mut control).pass_boot_prompt().unwrap();
    let times: Vec<u64> = control.pressed.iter().map(|(at, _)| *at).collect();
    // The first prompt is answered until it times out, the second from when it shows, and the
    // guest's own words end the pressing.
    assert!(times.iter().any(|at| *at < 2_000) && times.iter().any(|at| *at >= 4_000));
    assert!(times.iter().all(|at| !(2_000..4_000).contains(at)), "none while it is timed out: {times:?}");
    assert!(times.iter().all(|at| *at < 9_000));
    let _ = fs::remove_dir_all(world.root);
}

#[test]
fn the_key_is_pressed_from_the_firmware_starting_the_disc_when_the_prompt_is_on_the_screen_only() {
    // As the Studio's serial port had it on 2026-11-28, with the graphics ROM: the firmware's
    // line, no prompt, and the disc timing out.
    let world = World::new("screenonly");
    let mut control = Control::default();
    control.says = vec![(1_000, FIRMWARE_STARTS.into())];
    let mut network = Network;
    windows_steps(&world, &mut network, &mut control).pass_boot_prompt().unwrap();
    let times: Vec<u64> = control.pressed.iter().map(|(at, _)| *at).collect();
    assert_eq!(times.first(), Some(&1_000));
    assert!(*times.last().unwrap() < 1_000 + 6_000, "not so long it reaches Setup: {times:?}");
    assert_eq!(times.len(), 12);
    let _ = fs::remove_dir_all(world.root);
}

/// The serial port of a Windows install on the Studio on 2026-11-30, with the firmware the app
/// ships, which logs errors only: no line for starting the disc and no prompt, the disc's loader
/// at about six seconds, and its time-out three seconds later.
fn silent_firmware(timed_out: bool) -> Vec<(u64, String)> {
    let mut says: Vec<(u64, String)> = vec![
        (
            0,
            "UEFI firmware (version edk2-stable202608-prebuilt.qemu.org built at 17:21:12 on Aug 21 2026)"
                .into(),
        ),
        (100, "Tpm2GetCapabilityPcrs fail!".into()),
        (6_000, "BdsDxe: failed to load Boot0002 \"UEFI QEMU NVMe Ctrl win0 1\": Not Found".into()),
        (6_000, "ConvertPages: failed to find range 10000000 - 1012BFFF".into()),
    ];
    if timed_out {
        says.push((9_000, "Error: Image at 00045013000 start failed: Time out".into()));
        says.push((9_000, "[Bds] Unable to boot!".into()));
        says.push((9_000, "BdsDxe: No bootable option or device was found.".into()));
    }
    says
}

#[test]
fn with_a_firmware_that_logs_errors_only_the_key_is_pressed_until_the_disc_loads_windows_pe() {
    let world = World::new("silent");
    let mut control = Control::default();
    control.says = silent_firmware(false);
    // The disc's reads as QEMU counted them: the firmware's look, the loader, then Windows PE once
    // the prompt was answered.
    control.read = vec![(0, 0), (2_000, 100_000), (6_000, 1_500_000), (7_000, 642_000_000)];
    let mut network = Network;
    windows_steps(&world, &mut network, &mut control).pass_boot_prompt().unwrap();
    let times: Vec<u64> = control.pressed.iter().map(|(at, _)| *at).collect();
    // From the start, through the prompt's countdown, every half second, and none once Windows PE
    // loads: done there, not waited out.
    assert_eq!(times.first(), Some(&0));
    assert!(times.windows(2).all(|pair| pair[1] - pair[0] == 500));
    assert!(times.iter().any(|at| (6_000..7_000).contains(at)), "{times:?}");
    assert!(*times.last().unwrap() < 7_000, "{times:?}");
    assert!(control.now <= 7_000, "{}", control.now);
    let _ = fs::remove_dir_all(world.root);
}

#[test]
fn with_a_firmware_that_logs_errors_only_a_disc_that_timed_out_gets_no_more_keys() {
    let world = World::new("silentout");
    let mut control = Control::default();
    control.says = silent_firmware(true);
    control.read = vec![(0, 0), (6_000, 1_500_000), (9_000, 1_900_000)];
    let mut network = Network;
    let error = windows_steps(&world, &mut network, &mut control).pass_boot_prompt().unwrap_err();
    assert_eq!(error.code.as_deref(), Some("no_boot"));
    assert!(!control.pressed.is_empty());
    assert!(control.pressed.iter().all(|(at, _)| *at < 9_000));
    let _ = fs::remove_dir_all(world.root);
}

#[test]
fn no_key_is_pressed_when_the_firmware_says_nothing_and_the_wait_is_bounded() {
    let world = World::new("noprompt");
    let mut control = Control::default();
    let mut network = Network;
    windows_steps(&world, &mut network, &mut control).pass_boot_prompt().unwrap();
    assert!(control.pressed.is_empty());
    assert!(control.now <= 91_000, "it gave up when the firmware gave no prompt: {}", control.now);
    let _ = fs::remove_dir_all(world.root);
}

#[test]
fn a_firmware_with_nothing_to_boot_is_said_at_once_and_not_waited_out() {
    let world = World::new("nothing");
    let mut control = Control::default();
    control.says =
        vec![(1_000, PROMPT.into()), (9_000, "BdsDxe: No bootable option or device was found.".into())];
    let mut network = Network;
    let error = windows_steps(&world, &mut network, &mut control).pass_boot_prompt().unwrap_err();
    assert_eq!(error.code.as_deref(), Some("no_boot"));
    let _ = fs::remove_dir_all(world.root);
}
