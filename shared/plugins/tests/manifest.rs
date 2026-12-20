//! A manifest is read as the goldens have it, said to the user as they have it, and refused in the same
//! words every time.

mod common;

use guesthouse_plugins_core::{Capability, Manifest, Run, SettingValue, guest_name, payload_file, sentences};
use std::path::Path;

fn said(text: &str) -> String {
    Manifest::parse(text).unwrap_err().to_string()
}

const HEAD: &str = "api = 1\nid = \"echo\"\nname = \"Echo\"\nversion = \"0.1.0\"\nrun = \"bin/echo\"\n";

#[test]
fn the_golden_manifests_read_and_ask_as_the_goldens_have_them() {
    for name in common::MANIFESTS {
        let manifest = Manifest::parse(&common::read(&format!("{name}.plugin.toml"))).unwrap();
        let json = serde_json::to_string_pretty(&manifest).unwrap() + "\n";
        common::holds(&format!("{name}.read.json"), &json);
        let consent = sentences(&manifest).join("\n") + "\n";
        common::holds(&format!("{name}.consent.txt"), &consent);
    }
}

#[test]
fn a_manifest_says_what_runs_and_what_it_asks_for() {
    let full = Manifest::parse(&common::read("full.plugin.toml")).unwrap();
    assert_eq!(full.run(), Run::Program("bin/pad-bridge"));
    let mut asked = full.capabilities();
    asked.sort();
    // The physical and read-only grants are intentionally mutually exclusive.
    assert_eq!(
        asked,
        Capability::ALL.into_iter().filter(|c| *c != Capability::UsbProvider).collect::<Vec<_>>()
    );
    assert_eq!(full.setting("rumble").unwrap().default, SettingValue::Toggle(true));
    assert_eq!(full.guest_port("bulk").unwrap().guest, Some(43241));
    let control = full.guest_port("control").unwrap();
    assert_eq!(control.serial_name(&full.id), "com.ruxn.guesthouse.plugin.pad-bridge.control");
    assert!(full.usb_devices[0].matches(0x045e, 0x028e));
    assert!(!full.usb_devices[1].matches(0x28de, 0x1143));
    assert_eq!(full.fits_guesthouse("0.21.0"), Ok(()));
    assert_eq!(
        full.fits_guesthouse("0.20.1").unwrap_err().to_string(),
        "Pad bridge needs Guesthouse 0.21.0 or newer, and this is 0.20.1."
    );
    let external = Manifest::parse(&common::read("external.plugin.toml")).unwrap();
    assert_eq!(external.run(), Run::External);
    let payload = Manifest::parse(&common::read("payload-only.plugin.toml")).unwrap();
    assert_eq!(payload.run(), Run::Nothing);
}

#[test]
fn a_payload_has_its_names_in_the_guest_and_one_digest_for_all_it_says() {
    let payload = Manifest::parse(&common::read("payload-only.plugin.toml")).unwrap();
    let mut windows = payload.guest.windows.unwrap();
    assert_eq!(guest_name(&payload.id), "GuesthousePlugin_guest-fonts");
    assert_eq!(
        payload_file(Path::new("/plugins/guest-fonts"), "bin/setup.exe"),
        Path::new("/plugins/guest-fonts/guest/windows/bin/setup.exe")
    );
    // What a guest keeps, so it is held here: a change installs every plugin's payload again.
    let digest = windows.digest();
    assert_eq!(digest, "1c3cc64aff74fc2de5fbf490accabf72e54d5c40f8368a7e9b952265fcb1abc6");
    windows.run_once[0].args.push("/norestart".into());
    assert_ne!(windows.digest(), digest, "every word of it counts");
}

#[test]
fn another_api_is_refused_before_anything_else_is_read() {
    assert_eq!(
        said("api = 2\nid = \"echo\"\nsandbox = \"landlock\"\n"),
        "The plugin is made for plugin API 2, and this Guesthouse speaks 1."
    );
    assert_eq!(
        said("id = \"echo\"\n"),
        "The plugin's manifest has no api, the version of the plugin API it is made for. This Guesthouse \
         speaks 1."
    );
}

#[test]
fn a_key_or_a_word_it_does_not_know_is_refused_with_its_name() {
    assert_eq!(
        said(&format!("{HEAD}colour = \"red\"\n")),
        "The plugin's manifest could not be read, on line 6: it has colour, which is not a key this \
         Guesthouse knows there."
    );
    assert_eq!(
        said(&format!(
            "{HEAD}capabilities = [\"guest-port\"]\n[[guest_port]]\nname = \"a\"\nkind = \"udp\"\n"
        )),
        "The plugin's manifest could not be read, on line 9: \"udp\" is not a word it takes there, which is \
         serial or tcp."
    );
    assert_eq!(
        said(&format!("{HEAD}capabilities = [\"read-disk\"]\n")),
        "\"read-disk\" is not a capability this Guesthouse knows. A newer Guesthouse may know it."
    );
    assert_eq!(
        said("api = 1\nid = \"echo\"\nname = \"Echo\"\n"),
        "The plugin's manifest could not be read, on line 1: it has no version, which it needs."
    );
    assert_eq!(
        said(&format!("{HEAD}[[setting]]\nkey = \"a\"\nlabel = \"A\"\nkind = \"number\"\ndefault = 1.5\n")),
        "The plugin's manifest could not be read, on line 10: a setting's value is true or false, a whole \
         number, or text in quotes."
    );
    assert_eq!(
        said(&format!("{HEAD}\"\\u001b]0;x\\u0007\" = 1\n")),
        "The plugin's manifest could not be read, on line 6: it has <1b>]0;x<07>, which is not a key this \
         Guesthouse knows there.",
        "what a terminal would obey is shown"
    );
}

#[test]
fn names_paths_and_versions_are_held_to_their_shapes() {
    let with = |line: &str| said(&format!("{}{line}\n", HEAD.replace("id = \"echo\"\n", "")));
    assert_eq!(
        with("id = \"Echo_1\""),
        "\"Echo_1\" is not an id a plugin can have. An id is 2 to 40 lowercase letters, digits and \
         hyphens, starting with a letter."
    );
    let run = said(&HEAD.replace("bin/echo", "../echo"));
    assert_eq!(
        run,
        "The plugin's run, \"../echo\", is not a path inside its folder. A path is letters, digits and . _ - \
         between forward slashes, at most 200 characters."
    );
    assert!(
        said(&HEAD.replace("bin/echo", "/usr/bin/echo")).starts_with("The plugin's run, \"/usr/bin/echo\"")
    );
    assert_eq!(
        said(&HEAD.replace("0.1.0", "1.2")),
        "The plugin's version, \"1.2\", is not a version such as 1.2.0."
    );
    assert_eq!(
        said(&HEAD.replace("\"Echo\"", "\"Echo\\u202e\"")),
        "The plugin's name must be one line of plain text."
    );
}

#[test]
fn what_it_asks_for_and_what_it_declares_go_together() {
    assert_eq!(
        said(&format!("{HEAD}capabilities = [\"guest-port\"]\n")),
        "The plugin asks for guest-port, and has no [[guest_port]] for it."
    );
    assert_eq!(
        said(&format!("{HEAD}[[usb_devices]]\nmatch = \"045e:*\"\n")),
        "The plugin has [[usb_devices]], which is used only with usb-devices."
    );
    assert_eq!(
        said(&format!("{HEAD}capabilities = [\"events\", \"events\"]\n")),
        "The plugin asks for events twice."
    );
    assert_eq!(
        said("api = 1\nid = \"echo\"\nname = \"Echo\"\nversion = \"0.1.0\"\ncapabilities = [\"events\"]\n"),
        "The plugin asks for events, which only its program can use, and it has no run."
    );
}

#[test]
fn ports_and_usb_matches_are_checked() {
    let ports = |body: &str| said(&format!("{HEAD}capabilities = [\"guest-port\"]\n{body}"));
    assert_eq!(
        ports("[[guest_port]]\nname = \"bulk\"\nkind = \"tcp\"\n"),
        "The guest port bulk is a TCP port, so it says which port the guest listens on, from 1 to 65535, as guest."
    );
    assert_eq!(
        ports("[[guest_port]]\nname = \"bulk\"\nkind = \"serial\"\nguest = 5\n"),
        "The guest port bulk is a serial port, which has no guest port number."
    );
    assert_eq!(
        ports(
            "[[guest_port]]\nname = \"bulk\"\nkind = \"serial\"\n[[guest_port]]\nname = \"bulk\"\nkind = \"serial\"\n"
        ),
        "The plugin declares the guest port bulk twice."
    );
    assert_eq!(
        ports("[[guest_port]]\nname = \"agent\"\nkind = \"tcp\"\nguest = 8765\n"),
        "TCP port 8765 in the guest is Guesthouse's own, so the guest port agent can't be it."
    );
    let usb = |pattern: &str| {
        said(&format!("{HEAD}capabilities = [\"usb-devices\"]\n[[usb_devices]]\nmatch = \"{pattern}\"\n"))
    };
    let shape = "is not a USB match. A match is a vendor id and a product id in lowercase hex, such as \
                 045e:028e, or a vendor id and *, such as 045e:*.";
    assert_eq!(usb("*:*"), format!("\"*:*\" {shape}"));
    assert_eq!(usb("045E:028E"), format!("\"045E:028E\" {shape}"));
}

#[test]
fn settings_rows_are_checked_and_take_typed_values() {
    let row = |body: &str| said(&format!("{HEAD}[[setting]]\nkey = \"pads\"\nlabel = \"Pads\"\n{body}"));
    assert_eq!(
        row("kind = \"choice\"\nchoices = [\"auto\"]\ndefault = \"auto\"\n"),
        "pads is a choice, so it has 2 to 16 choices."
    );
    assert_eq!(
        row("kind = \"choice\"\nchoices = [\"auto\", \"off\"]\ndefault = \"on\"\n"),
        "pads's default must be one of its choices, auto, off."
    );
    assert_eq!(
        row("kind = \"toggle\"\nmin = 1\ndefault = true\n"),
        "pads has min or max, which only a number setting has."
    );
    assert_eq!(row("kind = \"number\"\nmin = 5\nmax = 1\ndefault = 3\n"), "pads's min is more than its max.");
    let full = Manifest::parse(&common::read("full.plugin.toml")).unwrap();
    let setting =
        |key: &str, text: &str| full.setting(key).unwrap().value_from_text(text).map_err(|e| e.to_string());
    assert_eq!(setting("rumble", "off"), Ok(SettingValue::Toggle(false)));
    assert_eq!(setting("rumble", "maybe"), Err("rumble is on or off.".into()));
    assert_eq!(setting("poll_hz", "500"), Ok(SettingValue::Number(500)));
    assert_eq!(setting("poll_hz", "5"), Err("poll_hz is from 60 to 1000.".into()));
    assert_eq!(setting("pads", "always"), Ok(SettingValue::Text("always".into())));
    assert_eq!(setting("pads", "never"), Err("pads is one of auto, always, off.".into()));
    assert_eq!(
        setting("greeting", "two\nlines"),
        Err("greeting is one line of plain text of at most 40 characters.".into())
    );
}

#[test]
fn a_windows_payload_names_only_files_it_hashes() {
    let payload = |body: &str| {
        said(&format!(
            "{HEAD}capabilities = [\"guest-install\"]\n[guest.windows]\nversion = \"1.0.0\"\n{body}"
        ))
    };
    let hash = "0".repeat(64);
    assert_eq!(
        payload(&format!("service = \"svc.exe\"\n[guest.windows.sha256]\n\"other.exe\" = \"{hash}\"\n")),
        "The plugin's service, svc.exe, has no SHA-256 in sha256."
    );
    assert_eq!(
        payload(&format!("service = \"svc.bat\"\n[guest.windows.sha256]\n\"svc.bat\" = \"{hash}\"\n")),
        "The plugin's service, svc.bat, is not an .exe file."
    );
    assert_eq!(
        payload("service = \"svc.exe\"\n[guest.windows.sha256]\n\"svc.exe\" = \"ABC\"\n"),
        "The SHA-256 of svc.exe is not 64 lowercase hex digits."
    );
    assert_eq!(
        payload(&format!("[guest.windows.sha256]\n\"svc.exe\" = \"{hash}\"\n")),
        "The plugin's Windows payload has nothing to run: it needs a service, a session program or an \
         installer to run once."
    );
    assert_eq!(
        payload(&format!(
            "session = \"s.exe\"\naccount = \"system\"\n[guest.windows.sha256]\n\"s.exe\" = \"{hash}\"\n"
        )),
        "The plugin's Windows payload has an account, which only a service has."
    );
    assert_eq!(
        payload(&format!(
            "service = \"svc.exe\"\nfirewall = [\"bulk\"]\n[guest.windows.sha256]\n\"svc.exe\" = \"{hash}\"\n"
        )),
        "The plugin's firewall names bulk, which is not one of its TCP guest ports."
    );
    assert_eq!(
        payload(&format!("service = \"svc.exe\"\n[guest.windows.sha256]\n\"..\\\\svc.exe\" = \"{hash}\"\n")),
        "The plugin's payload file, \"..\\svc.exe\", is not a path inside its folder. A path is letters, \
         digits and . _ - between forward slashes, at most 200 characters."
    );
}

#[test]
fn v1_rejects_deferred_features() {
    for field in ["nvidia_gpu_pv", "macos"] {
        assert!(said(&format!("{HEAD}[{field}]\n")).contains(field));
    }
    for word in ["virtual-media", "adjust-memory", "memory-start", "memory-request"] {
        assert!(said(&format!("{HEAD}capabilities = ['{word}']\n")).contains(word));
    }
    for kind in ["button", "usb"] {
        let row = format!("[[setting]]\nkey='action'\nlabel='Action'\nkind='{kind}'\ndefault=''");
        assert!(said(&format!("{HEAD}{row}")).contains(kind));
    }
}

#[test]
fn targets_are_optional_distinct_guest_systems() {
    let any = Manifest::parse(HEAD).unwrap();
    let two = Manifest::parse(&format!("{HEAD}targets=['windows','macos']")).unwrap();
    for os in ["windows", "ubuntu", "macos", "android", "plain"] {
        assert!(any.fits_guest(os).is_ok());
        let one = Manifest::parse(&format!("{HEAD}targets=['{os}']")).unwrap();
        assert!(one.fits_guest(os).is_ok());
        assert_eq!(two.fits_guest(os).is_ok(), matches!(os, "windows" | "macos"));
    }
    assert_eq!(two.fits_guest("ubuntu").unwrap_err().0, "Requires Windows or macOS.");
    for bad in [
        "target='windows'",
        "targets=[]",
        "targets='windows'",
        "targets=['windows','windows']",
        "targets=['Windows']",
        "targets=['ubuntu','unknown']",
    ] {
        assert!(Manifest::parse(&format!("{HEAD}{bad}")).is_err(), "{bad}");
    }
}

#[test]
fn a_windows_payload_cannot_claim_other_guests() {
    let payload = common::read("payload-only.plugin.toml");
    for targets in ["", "targets=['windows']"] {
        Manifest::parse(&format!("{targets}\n{payload}")).unwrap();
    }
    for targets in ["targets=['ubuntu']", "targets=['windows','macos']"] {
        assert_eq!(said(&format!("{targets}\n{payload}")), "A Windows payload can only target windows.");
    }
}

#[test]
fn usb_profiles_are_explicit_exact_and_separate_from_usb_attachment() {
    use guesthouse_plugins_core::link::{GuesthouseMessage, parse_delivery, parse_guesthouse_packet};
    use guesthouse_plugins_core::usb::{Group, Member, Role};
    let sample = include_str!("../../../plugins/usb-profile-example/plugin.toml");
    let manifest = Manifest::parse(sample).unwrap();
    assert_eq!(manifest.usb_profiles.len(), 5);
    assert!(sentences(&manifest).join(" ").contains("Camera (abcd:0002)"));
    for bad in [
        sample.replace("\"usb-provider\"", ""),
        sample.replace("abcd:0002", "abcd:*"),
        sample.replace("microphone", "camera"),
        sample.replace("desk", "calls"),
        sample.replace("gamepad", "capture"),
        sample.replace("304, 305", "304, 304"),
        sample.replace("304, 305", "30, 305"),
        sample.replace("0, 1, 3, 4, 2, 5", "0, 1, 3, 4, 2, 64"),
        sample.replace("match = \"045e:028e\", ", ""),
        sample.replace("role = \"serial-port\"", "path = \"raw\", role = \"serial-port\""),
        sample.replace("\"usb-provider\"", "\"usb-provider\", \"usb-devices\"")
            + "\n[[usb_devices]]\nmatch=\"abcd:0001\"\n",
        format!("{HEAD}capabilities=[\"usb-provider\"]\n"),
    ] {
        assert!(Manifest::parse(&bad).is_err(), "{bad}");
    }
    let member = Member { role: Role::Info, vendor: 1, product: 2, interface_classes: vec![1, 14] };
    let mut group = Group { profile: "info".into(), key: "a".repeat(32), members: vec![member.clone()] };
    let packet = group.packet();
    assert_eq!(parse_guesthouse_packet(&packet).unwrap(), GuesthouseMessage::UsbGroup(group.clone()));
    assert!(parse_delivery(&packet, vec![1]).is_err());
    group.members.push(member);
    assert!(parse_guesthouse_packet(&group.packet()).is_err());
    group.members.clear();
    assert!(parse_guesthouse_packet(&group.packet()).is_ok());
}

#[test]
fn windows_driver_hints_only_describe_a_single_exact_device() {
    let sample = include_str!("../../../plugins/usb-profile-example/plugin.toml");
    let manifest = Manifest::parse(sample).unwrap();
    let profile = manifest.usb_profiles.last().unwrap();
    assert_eq!(profile.driver_model(), Some("abcd:0001"));
    assert!(sentences(&manifest).join(" ").contains("Windows driver suggestion (abcd:0001)"));
    assert!(manifest.usb_profiles[0].driver_model().is_none());
    for bad in [
        sample.replace("abcd:0001", "abcd:*"),
        sample.replace(r#", match = "abcd:0001""#, ""),
        sample.replace(r#"role = "info", match"#, r#"role = "camera", match"#),
        sample.replace(r#""abcd:0001" }"#, r#""abcd:0001" }, { role = "camera" }"#),
        sample.replace("windows_driver = true", "windows_driver = 'setup.exe'"),
    ] {
        assert!(Manifest::parse(&bad).is_err(), "{bad}");
    }
}

#[test]
fn usb_setup_is_local_and_only_references_a_declared_windows_installer() {
    let sample = include_str!("../../../plugins/usb-profile-example/plugin.toml");
    let original = Manifest::parse(sample).unwrap();
    let profile = original.usb_profiles.last().unwrap();
    assert!(profile.setup_instructions.as_deref().unwrap().starts_with("After attaching"));
    assert!(profile.driver_installer.is_none());
    let linked = sample
        .replace("windows_driver = true", "windows_driver = true\ndriver_installer = \"bin/setup.exe\"");
    let package = format!(
        r#"{}
[guest.windows]
version = "1.0.0"
run_once = [{{ program = "bin/setup.exe", args = [] }}]
[guest.windows.sha256]
"bin/setup.exe" = "{}"
"bin/other.exe" = "{}"
"#,
        linked.replace("[\"usb-provider\"]", "[\"usb-provider\", \"guest-install\"]"),
        "a".repeat(64),
        "b".repeat(64)
    );
    let manifest = Manifest::parse(&package).unwrap();
    assert_eq!(manifest.usb_profiles.last().unwrap().driver_installer.as_deref(), Some("bin/setup.exe"));
    assert!(sentences(&manifest).join(" ").contains("Installer: bin/setup.exe"));
    for invalid in [
        linked,
        package.replace("windows_driver = true", "windows_driver = false"),
        package.replace("driver_installer = \"bin/setup.exe\"", "driver_installer = \"bin/other.exe\""),
        package.replace("bin/setup.exe", "../setup.exe"),
        package.replace(&"a".repeat(64), "bad-hash"),
        package.replace(", \"guest-install\"", ""),
        package.replace("After attaching", "First\\nSecond"),
        package.replace("After attaching", &"a".repeat(221)),
        sample.replace("windows_driver = true", "windows_driver = false"),
    ] {
        assert!(Manifest::parse(&invalid).is_err());
    }
}
