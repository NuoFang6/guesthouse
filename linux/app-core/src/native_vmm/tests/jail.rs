// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Jail choices for the native VMM and its helpers.

use super::*;

#[test]
fn without_signal_scoping_the_optional_fs_service_does_not_cost_the_guest_its_jail() {
    let scratch = Scratch::new();
    let context = scratch_context(&scratch);
    let bins = fake_binaries(&scratch);
    let machine = Machine {
        kind: Kind::Windows,
        share: "/home/user/share".into(),
        ..Machine::new("win", "Windows", "/vm/disk.raw", "/vm/vars.fd")
    };
    let plan = VmPlan::new(&context, &machine, Boot::Gpu, slots::first(), 0);
    for abi in [4, 5, 6] {
        let native = NativeVmmLaunchPlan::build_for_abi(&plan, &machine, &bins, abi).unwrap();
        assert!(native.require_sandbox);
        assert_eq!(native.helpers.iter().any(|h| h.kind == NativeHelperKind::Fs), abi >= 6);
        assert_eq!(flag_value(&native.args, "--fs-supervisor-sock").is_some(), abi >= 6);
        assert_eq!(flag_value(&native.args, "--fs-path"), None);
        let services = flag_value(&native.args, "--kosm-bus").unwrap();
        assert_eq!(services.split('+').any(|s| s == "fs"), abi >= 6);
    }
}

#[test]
fn every_helper_gets_the_same_choice_of_jail_as_the_vmm() {
    let scratch = Scratch::new();
    let context = scratch_context(&scratch);
    let bins = fake_binaries(&scratch);
    for start_without_jail in [true, false] {
        let machine = Machine {
            kind: Kind::Windows,
            sound: true,
            share: "/home/user/share".into(),
            start_without_jail,
            ..Machine::new("win", "Windows", "/vm/disk.raw", "/vm/vars.fd")
        };
        let plan = VmPlan::new(&context, &machine, Boot::Gpu, slots::first(), 0);
        let native = NativeVmmLaunchPlan::build(&plan, &machine, &bins).unwrap();
        assert_eq!(native.require_sandbox, !start_without_jail);
        for helper in &native.helpers {
            let flags = flag_values(&helper.args, "--require-sandbox");
            assert_eq!(flags, [if start_without_jail { "0" } else { "1" }], "{:?}", helper.kind);
        }
    }
}

#[test]
fn namespace_policy_wraps_under_apparmor_and_notes_when_namespaces_are_unavailable() {
    let scratch = Scratch::new();
    let context = scratch_context(&scratch);
    let bins = fake_binaries(&scratch);
    let bwrap = PathBuf::from("/usr/bin/bwrap");

    let windows = Machine {
        kind: Kind::Windows,
        sound: false,
        ..Machine::new("win-ns", "Win NS", "/vm/win.raw", "/vm/vars.fd")
    };
    let plain = Machine {
        kind: Kind::Plain,
        sound: false,
        ..Machine::new("plain-ns", "Plain NS", "/vm/plain.raw", "/vm/vars.fd")
    };
    let cases = [
        (&windows, VmPlan::new(&context, &windows, Boot::Gpu, slots::first(), 0)),
        (&plain, VmPlan::new(&context, &plain, Boot::Plain { iso: String::new() }, slots::first(), 0)),
    ];

    for (machine, plan) in &cases {
        assert!(plan.jail.is_none(), "neither Windows nor Plain pre-populates plan.jail");

        // Direct unshare blocked (e.g. AppArmor userns restriction or setuid bwrap only) with
        // working bwrap: wraps in bwrap, full jail note.
        let bwrap_only = NamespaceHost {
            direct_namespaces: false,
            bwrap_namespaces: true,
            bwrap: Some(bwrap.clone()),
            landlock_abi: SIGNAL_SCOPE_ABI,
            seccomp: true,
        };
        let wrapped = NativeVmmLaunchPlan::build_with_namespaces(plan, machine, &bins, &bwrap_only).unwrap();
        assert_eq!(wrapped.program, bwrap);
        assert_eq!(flag_value(&wrapped.args, "--no-namespaces"), Some("1"));
        assert_eq!(wrapped.jail_note, "");

        // Direct unshare blocked and bwrap cannot create namespaces (or is missing).
        for both_blocked in [
            NamespaceHost {
                direct_namespaces: false,
                bwrap_namespaces: false,
                bwrap: Some(bwrap.clone()),
                landlock_abi: SIGNAL_SCOPE_ABI,
                seccomp: true,
            },
            NamespaceHost {
                direct_namespaces: false,
                bwrap_namespaces: true,
                bwrap: None,
                landlock_abi: SIGNAL_SCOPE_ABI,
                seccomp: true,
            },
        ] {
            let unboxed =
                NativeVmmLaunchPlan::build_with_namespaces(plan, machine, &bins, &both_blocked).unwrap();
            assert_eq!(unboxed.program, bins.vmm);
            assert_eq!(unboxed.jail_note, crate::jailing::WITHOUT_NAMESPACES);
        }

        // Direct unshare works: VMM makes its own namespaces, with or without bubblewrap installed.
        for direct_ok in [
            NamespaceHost {
                direct_namespaces: true,
                bwrap_namespaces: true,
                bwrap: Some(bwrap.clone()),
                landlock_abi: SIGNAL_SCOPE_ABI,
                seccomp: true,
            },
            NamespaceHost {
                direct_namespaces: true,
                bwrap_namespaces: false,
                bwrap: None,
                landlock_abi: SIGNAL_SCOPE_ABI,
                seccomp: true,
            },
        ] {
            let direct =
                NativeVmmLaunchPlan::build_with_namespaces(plan, machine, &bins, &direct_ok).unwrap();
            assert_eq!(direct.program, bins.vmm);
            assert_eq!(direct.jail_note, "");
        }
    }

    let unjailed = Machine { start_without_jail: true, ..plain };
    let unjailed_plan =
        VmPlan::new(&context, &unjailed, Boot::Plain { iso: String::new() }, slots::first(), 0);
    let blocked = |landlock_abi| NamespaceHost {
        direct_namespaces: false,
        bwrap_namespaces: false,
        bwrap: None,
        landlock_abi,
        seccomp: true,
    };
    let start = |abi| {
        NativeVmmLaunchPlan::build_with_namespaces(&unjailed_plan, &unjailed, &bins, &blocked(abi)).unwrap()
    };
    assert!(start(0).jail_note.starts_with("Not jailed: "), "{}", start(0).jail_note);
    assert_eq!(
        start(JAIL_ABI).jail_note,
        format!(
            "{} This kernel's Landlock can't hold back abstract sockets and signals.",
            crate::jailing::WITHOUT_NAMESPACES
        ),
        "it is jailed all the same and names what Landlock 4 leaves out"
    );
    assert_eq!(start(SIGNAL_SCOPE_ABI).jail_note, crate::jailing::WITHOUT_NAMESPACES);
}

/// A machine that got the setting on an older kernel keeps it, and is not to lose its jail by that on one
/// that can jail it.
#[test]
fn start_without_a_jail_takes_the_jail_from_nothing_that_the_kernel_can_jail() {
    let scratch = Scratch::new();
    let mut context = scratch_context(&scratch);
    context.paths.firmware.code_secure = scratch.write("firmware/OVMF_CODE.secboot.fd", vec![0u8; 64]);
    let bins = fake_binaries(&scratch);
    let machine = Machine {
        kind: Kind::Windows,
        sound: true,
        share: "/home/user/share".into(),
        start_without_jail: true,
        tpm: true,
        ..Machine::new("win", "Windows", "/vm/disk.raw", "/vm/vars.fd")
    };
    let plan = VmPlan::new(&context, &machine, Boot::Gpu, slots::first(), 0);
    let off = ("GUESTHOUSE_JAIL".to_owned(), "off".to_owned());
    for abi in [0, 3, 4, 8, 9] {
        let native = NativeVmmLaunchPlan::build_for_abi(&plan, &machine, &bins, abi).unwrap();
        assert_eq!(native.jail_off, abi < 4, "ABI {abi}");
        assert_eq!(native.env.contains(&off), abi < 4, "ABI {abi}");
        assert!(!native.require_sandbox, "it starts whatever a program finds missing");
        let tpm = native.tpm.as_ref().unwrap();
        assert_eq!(tpm.args.first().is_some_and(|word| word == "swtpm-jail"), abi >= 4, "ABI {abi}");
    }
}

/// Below ABI 9 the network helper goes without its jail when it serves a folder and may. The machine is
/// jailed but for that, and must not be shown as jailed whole.
#[test]
fn a_shared_folder_that_costs_the_network_helper_its_jail_is_in_the_row() {
    let scratch = Scratch::new();
    let context = scratch_context(&scratch);
    let bins = fake_binaries(&scratch);
    let note = |share: &str, start_without_jail, abi| {
        let machine = Machine {
            kind: Kind::Windows,
            sound: false,
            share: share.into(),
            start_without_jail,
            ..Machine::new("win", "Windows", "/vm/disk.raw", "/vm/vars.fd")
        };
        let plan = VmPlan::new(&context, &machine, Boot::Gpu, slots::first(), 0);
        NativeVmmLaunchPlan::build_for_abi(&plan, &machine, &bins, abi).unwrap().jail_note
    };
    let unjailed = "The network helper isn't jailed, as this kernel's Landlock can't hold it back while it \
                    serves the shared folder.";
    let folder = "/home/user/share";
    assert_eq!(note(folder, true, 8), format!("Jailed. {unjailed}"));
    let older = note(folder, true, 4);
    assert!(older.starts_with("Jailed. This kernel's Landlock ") && older.ends_with(unjailed), "{older}");
    for (share, start_without_jail, abi) in [(folder, true, 9), (folder, false, 9), ("", true, 8)] {
        assert_eq!(note(share, start_without_jail, abi), "", "{share:?} {start_without_jail} {abi}");
    }
}

#[test]
fn missing_seccomp_turns_jail_off_when_allowed_even_with_modern_landlock() {
    let scratch = Scratch::new();
    let mut context = scratch_context(&scratch);
    context.paths.firmware.code_secure = scratch.write("firmware/OVMF_CODE.secboot.fd", vec![0u8; 64]);
    let bins = fake_binaries(&scratch);
    let no_seccomp = NamespaceHost {
        direct_namespaces: true,
        bwrap_namespaces: true,
        bwrap: None,
        landlock_abi: 8,
        seccomp: false,
    };
    let off = ("GUESTHOUSE_JAIL".to_owned(), "off".to_owned());

    let allowed = Machine {
        kind: Kind::Windows,
        tpm: true,
        start_without_jail: true,
        ..Machine::new("win", "Windows", "/vm/disk.raw", "/vm/vars.fd")
    };
    let plan = VmPlan::new(&context, &allowed, Boot::Gpu, slots::first(), 0);
    let native = NativeVmmLaunchPlan::build_with_namespaces(&plan, &allowed, &bins, &no_seccomp).unwrap();
    assert!(native.jail_off, "missing seccomp with start_without_jail must turn jail off");
    assert!(native.env.contains(&off), "{:?}", native.env);
    assert!(!native.require_sandbox);
    assert!(!native.tpm.as_ref().unwrap().jailed);
    assert!(native.jail_note.starts_with("Not jailed: "), "{}", native.jail_note);

    let strict = Machine { start_without_jail: false, ..allowed };
    let strict_plan = VmPlan::new(&context, &strict, Boot::Gpu, slots::first(), 0);
    let native_strict =
        NativeVmmLaunchPlan::build_with_namespaces(&strict_plan, &strict, &bins, &no_seccomp).unwrap();
    assert!(!native_strict.jail_off);
    assert!(!native_strict.env.contains(&off));
    assert!(native_strict.require_sandbox);
}

#[test]
fn landlock_4_and_5_note_what_the_kernel_leaves_out_as_qemu_does() {
    let scratch = Scratch::new();
    let context = scratch_context(&scratch);
    let bins = fake_binaries(&scratch);

    for start_without_jail in [false, true] {
        let nat = Machine {
            kind: Kind::Windows,
            sound: false,
            start_without_jail,
            ..Machine::new("win", "Windows", "/vm/disk.raw", "/vm/vars.fd")
        };
        let nat_plan = VmPlan::new(&context, &nat, Boot::Gpu, slots::first(), 0);
        for abi in [4, 5] {
            let native = NativeVmmLaunchPlan::build_for_abi(&nat_plan, &nat, &bins, abi).unwrap();
            assert_eq!(
                native.jail_note,
                "Jailed. This kernel's Landlock can't hold back abstract sockets and signals.",
                "ABI {abi}, start_without_jail={start_without_jail}"
            );
        }
        let abi6 = NativeVmmLaunchPlan::build_for_abi(&nat_plan, &nat, &bins, 6).unwrap();
        assert_eq!(abi6.jail_note, "");
    }

    let bridged = Machine {
        kind: Kind::Plain,
        sound: false,
        network_mode: Mode::Bridged,
        bridge: "br0".into(),
        ..Machine::new("br", "Bridged", "/vm/disk.raw", "/vm/vars.fd")
    };
    let bridged_plan = VmPlan::new(&context, &bridged, Boot::Plain { iso: String::new() }, slots::first(), 0);
    let abi4 = NativeVmmLaunchPlan::build_for_abi(&bridged_plan, &bridged, &bins, 4).unwrap();
    assert_eq!(
        abi4.jail_note,
        "Jailed. This kernel's Landlock can't hold back abstract sockets and signals, UDP ports."
    );
}
