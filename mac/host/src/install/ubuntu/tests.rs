// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
use super::*;

const SUMS: &str = "\
c2afd538d66fdd77377d03f1ed2ac76a34f1c116baecc9a8170d68f833121f57 *ubuntu-26.04-desktop-arm64.iso
d31e9b3d01ac0fa8e488d4f8d5a7acfeee869f387674eaedf94335e174155901 *ubuntu-26.04-live-server-arm64+largemem.iso
c9aa567e6560b2eddae3af03fc686002e35b6fee96f97fd5df3271e846439fdd *ubuntu-26.04-live-server-arm64.iso
0e9f326f55dcc4244f15336ca1221e6d2f36722a4954fc544570da0a12067c3e *ubuntu-26.04-live-server-ppc64el.iso
";

#[test]
fn the_image_is_the_plain_arm64_server_disc_with_its_published_checksum() {
    let image = pick_image(SUMS).unwrap();
    assert_eq!(image.name, "ubuntu-26.04-live-server-arm64.iso");
    assert_eq!(image.sha256, "c9aa567e6560b2eddae3af03fc686002e35b6fee96f97fd5df3271e846439fdd");
    assert_eq!(
        image.url,
        "https://cdimage.ubuntu.com/ubuntu/releases/26.04/release/ubuntu-26.04-live-server-arm64.iso"
    );
}

#[test]
fn a_list_with_no_such_image_or_a_bad_checksum_is_said_not_guessed() {
    assert!(pick_image("").unwrap_err().contains("no arm64 server image"));
    assert!(pick_image("abc *ubuntu-26.04-live-server-arm64.iso").unwrap_err().contains("not a SHA-256"));
    // The text form of a line, with two spaces, reads too.
    let text = format!("{}  ubuntu-26.04-live-server-arm64.iso", "a".repeat(64));
    assert_eq!(pick_image(&text).unwrap().sha256, "a".repeat(64));
}

#[test]
fn the_answers_install_with_no_questions_and_say_how_it_ended_on_the_serial_port() {
    let text = user_data("nick", "guesthouse", "Europe/Berlin", Desktop::Weston, None);
    assert!(text.starts_with("#cloud-config\nautoinstall:"));
    assert!(text.contains("username: 'nick'"));
    // The password comes from the account file on the disc, so no command the installer prints
    // and no log it keeps holds it.
    assert!(text.contains("chpasswd") && text.contains(ACCOUNT_FILE));
    assert_eq!(account_file("nick", "k7mn-p3xq-ab9d-w4ht"), "nick:k7mn-p3xq-ab9d-w4ht\n");
    assert!(!text.contains("passwd -d"));
    assert!(text.contains(FINISHED) && text.contains(FAILED));
    assert!(text.contains("shutdown: poweroff"));
    assert!(text.contains("size: largest"));
    assert!(text.contains("timezone: 'Europe/Berlin'"));
}

#[test]
fn the_keyboard_is_the_mac_s_and_us_when_it_is_not_known() {
    use crate::keyboard_layout::Xkb;
    let german = Some(Xkb { layout: "de", variant: "" });
    let swiss = Some(Xkb { layout: "ch", variant: "fr" });
    let text = |keyboard| user_data("nick", "guesthouse", "Europe/Berlin", Desktop::Weston, keyboard);
    assert!(text(german).contains("  keyboard:\n    layout: 'de'\n  storage:"));
    assert!(text(swiss).contains("  keyboard:\n    layout: 'ch'\n    variant: 'fr'\n  storage:"));
    assert!(text(None).contains("  keyboard:\n    layout: 'us'\n  storage:"));
}

#[test]
fn the_time_zone_is_the_mac_s_as_its_link_names_it_and_utc_otherwise() {
    use std::path::Path;
    let zone = |link: &str| time_zone_of(Some(Path::new(link)));
    assert_eq!(zone("/var/db/timezone/zoneinfo/Europe/Berlin"), "Europe/Berlin");
    assert_eq!(zone("/usr/share/zoneinfo/America/Argentina/Buenos_Aires"), "America/Argentina/Buenos_Aires");
    assert_eq!(zone("/var/db/timezone/zoneinfo/Etc/GMT+1"), "Etc/GMT+1");
    assert_eq!(zone("/var/db/timezone/zoneinfo/../../etc/passwd"), "Etc/UTC");
    assert_eq!(zone("/var/db/timezone/zoneinfo/Europe/Ber'lin"), "Etc/UTC");
    assert_eq!(zone("/etc/somewhere"), "Etc/UTC");
    assert_eq!(time_zone_of(None), "Etc/UTC");
    // This Mac's own reads as a name.
    assert!(!mac_time_zone().is_empty());
}

#[test]
fn the_seed_names_the_instance() {
    assert_eq!(meta_data("ubuntu"), "instance-id: guesthouse-ubuntu\nlocal-hostname: 'ubuntu'\n");
}

#[test]
fn the_driver_step_says_why_the_download_failed() {
    let said = driver_download_failed("https://files.ruxn.com/x could not be reached: timed out.");
    assert!(
        said.contains("could not be downloaded: https://files.ruxn.com/x could not be reached: timed out.")
    );
    assert!(said.contains("open Ubuntu without it"));
    assert!(!said.contains("not packaged"));
}

#[test]
fn the_installer_runs_with_no_questions_and_its_console_on_the_screen() {
    assert!(INSTALLER_COMMAND_LINE.starts_with("autoinstall ds=nocloud "));
    let (installer, installed) = INSTALLER_COMMAND_LINE.split_once(" --- ").unwrap();
    assert!(!installer.contains("ttyAMA0"));
    assert!(installed.contains("console=ttyAMA0,115200"));
}

#[test]
fn the_answers_put_the_drivers_service_into_the_installed_system_before_saying_finished() {
    let text = user_data("nick", "guesthouse", "Europe/Berlin", Desktop::Weston, None);
    let service = text.find(&format!("/target/etc/systemd/system/{DRIVER_SERVICE_FILE}")).unwrap();
    let rule = text.find(&format!("/target/etc/udev/rules.d/{DRIVER_RULES_FILE}")).unwrap();
    assert!(text.contains("mount -o ro LABEL=CIDATA"));
    assert!(text.contains("/target/usr/local/sbin/guesthouse-driver"));
    assert!(service < rule && rule < text.find(&format!("echo {FINISHED}")).unwrap());
}

#[test]
fn only_the_driver_volume_asks_systemd_for_the_network_and_the_runner() {
    assert!(DRIVER_RULES.contains(r#"ACTION=="add|change", SUBSYSTEM=="block", KERNEL=="vd*""#));
    assert!(DRIVER_RULES.contains(&format!(r#"ENV{{ID_FS_LABEL}}=="{}""#, crate::install::stick::LABEL)));
    assert!(DRIVER_RULES.contains(r#"ATTRS{serial}=="stick""#));
    assert!(DRIVER_RULES.contains(r#"SYMLINK+="guesthouse-driver", TAG+="systemd""#));
    assert!(DRIVER_RULES.contains(&format!(r#"ENV{{SYSTEMD_WANTS}}+="{DRIVER_SERVICE_FILE}""#)));
    assert!(!DRIVER_SERVICE.contains("WantedBy="));
    assert!(DRIVER_SERVICE.contains("Wants=network-online.target\nAfter=network-online.target"));
    assert!(DRIVER_SERVICE.contains("Type=oneshot\nRemainAfterExit=yes"));
    assert!(DRIVER_SERVICE.contains("TimeoutStartSec=30min"));
}

#[test]
fn the_drivers_service_runs_install_sh_from_the_ruxn_disk_once_a_version() {
    assert!(DRIVER_SERVICE.contains("ExecStart=/bin/sh /usr/local/sbin/guesthouse-driver"));
    assert!(DRIVER_RUNNER.contains("disk=/dev/guesthouse-driver"));
    assert!(DRIVER_RUNNER.contains("sh ./install.sh"));
    assert!(DRIVER_RUNNER.contains(crate::install::driver::LINUX.manifest));
    assert!(DRIVER_RUNNER.contains("driver-version"));
    // Worked: into the desktop; failed: off, so Try Again is a start of its own.
    assert!(DRIVER_RUNNER.contains("systemctl --no-block reboot"));
    assert!(DRIVER_RUNNER.contains("systemctl --no-block poweroff"));
    assert!(DRIVER_RUNNER.contains(&format!("{} exit-", "driver failed")));
}

/// Run the actual guest script with private devices and state. A sleep fails the test
/// immediately, and only the stand-in volume's files can be mounted.
fn run_driver(root: &std::path::Path) -> String {
    let runner = DRIVER_RUNNER
        .replace("/dev/guesthouse-driver", "./dev/guesthouse-driver")
        .replace("/dev/disk/", "./dev/disk/")
        .replace("/run/guesthouse-driver", "./run/guesthouse-driver")
        .replace("/var/lib/guesthouse", "./var/lib/guesthouse")
        .replace(" > /dev/ttyAMA0", "");
    let stubs = r#"
sleep() { exit 99; }
mount() { [ "$1 $2" = "-o ro" ] && cp -R "$3/." "$4/"; }
umount() { :; }
systemctl() { echo "systemctl $*"; }
"#;
    let out = std::process::Command::new("/bin/sh")
        .current_dir(root)
        .arg("-c")
        .arg(format!("{stubs}\n{runner}"))
        .output()
        .unwrap();
    assert!(out.status.success() && out.stderr.is_empty(), "{out:?}");
    String::from_utf8(out.stdout).unwrap()
}

#[test]
fn no_driver_disk_means_no_wait_or_mount_even_with_an_unrelated_ruxn_label() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    assert_eq!(run_driver(root), "");
    std::fs::create_dir_all(root.join("dev/disk/by-label/RUXN")).unwrap();
    assert_eq!(run_driver(root), "");
    assert!(!root.join("run").exists() && !root.join("var").exists());
}

#[test]
fn a_late_driver_volume_installs_once_and_each_new_request_runs_once() {
    use crate::driver_update::carrier;
    use std::fs;

    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let volume = root.join("dev/vdc1");
    fs::create_dir_all(&volume).unwrap();
    fs::write(volume.join(crate::install::driver::LINUX.manifest), r#"{"version":"0.1.7"}"#).unwrap();
    fs::write(volume.join("install.sh"), "echo installed\n").unwrap();
    assert_eq!(run_driver(root), "");

    // udev has now probed the partition, published the link and requested the service.
    std::os::unix::fs::symlink("vdc1", root.join("dev/guesthouse-driver")).unwrap();
    let started = "guesthouse: start task 1\n";
    let installed =
        format!("{started}installed\nguesthouse: graphics-driver ok 0.1.7\nsystemctl --no-block reboot\n");
    assert_eq!(run_driver(root), installed);
    assert_eq!(run_driver(root), started);
    for request in ["1-reinstall", "2-update"] {
        fs::write(volume.join(carrier::RUN_FILE), carrier::text(request, &[]).unwrap()).unwrap();
        assert_eq!(run_driver(root), installed);
        assert_eq!(run_driver(root), started);
    }
}

#[test]
fn the_drivers_service_reads_the_version_from_the_manifest_the_package_carries() {
    use std::io::Write;
    // The manifest as the package's scripts write it (guest/drivers/linux-pvg/package/lib.sh), given to
    // the service's own line on standard input in place of the disk's copy.
    let manifest = "{\"version\": \"0.1.7\", \"files\": [\n  {\"name\": \"guesthouse-linux-driver-0.1.7-install.sh\", \
                    \"as\": \"install.sh\", \"sha256\": \"00\"}\n]}\n";
    let read = DRIVER_RUNNER.lines().find(|l| l.starts_with("version=$(sed")).unwrap();
    let script = format!("mnt=/dev\nmanifest=stdin\n{read}\nprintf %s \"$version\"");
    let mut sh = std::process::Command::new("/bin/sh")
        .arg("-c")
        .arg(script)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    sh.stdin.take().unwrap().write_all(manifest.as_bytes()).unwrap();
    let out = sh.wait_with_output().unwrap();
    assert_eq!(String::from_utf8_lossy(&out.stdout), "0.1.7");
}

/// The service's own `request=` line run with `mnt` holding `run_file`, when there is one.
fn request_read(name: &str, run_file: Option<&str>) -> String {
    let mnt = std::env::temp_dir().join(format!("gh-runner-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&mnt);
    std::fs::create_dir_all(&mnt).unwrap();
    if let Some(text) = run_file {
        std::fs::write(mnt.join(crate::driver_update::carrier::RUN_FILE), text).unwrap();
    }
    let read = DRIVER_RUNNER.lines().find(|l| l.starts_with("request=$(")).unwrap();
    let script = format!("mnt='{}'\n{read}\nprintf %s \"$request\"", mnt.display());
    let out = std::process::Command::new("/bin/sh").arg("-c").arg(script).output().unwrap();
    let _ = std::fs::remove_dir_all(&mnt);
    assert!(out.stderr.is_empty(), "{}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).into_owned()
}

#[test]
fn the_drivers_service_reads_the_request_the_mac_put_on_the_disk() {
    use crate::driver_update::carrier;
    let list = carrier::text("1764460800-reinstall", &[carrier::GRAPHICS_DRIVER]).unwrap();
    assert_eq!(request_read("list", Some(&list)), "1764460800-reinstall");
    assert_eq!(request_read("none", None), "", "an install's disk carries no request");
    assert_eq!(request_read("odd", Some("request ../../x\r\n")), "");
}

#[test]
fn a_failed_update_leaves_the_machine_running_on_its_driver_and_says_which() {
    let update = DRIVER_RUNNER.find("elif [ -n \"$request\" ]; then").unwrap();
    let install = DRIVER_RUNNER[update..].find("else\n").unwrap() + update;
    let failed_update = &DRIVER_RUNNER[update..install];
    assert!(failed_update.contains("say \"graphics-driver failed exit-$code $had\""));
    assert!(!failed_update.contains("poweroff"));
    assert!(DRIVER_RUNNER.contains("say \"graphics-driver ok $version\""));
    assert!(DRIVER_RUNNER.contains("say \"start task 1\""));
    // Each request once, even of the version already in.
    assert!(DRIVER_RUNNER.contains("echo \"$request\" > \"$state/driver-request\""));
}

fn line(sum: char, name: &str) -> String {
    format!("{} *{name}\n", sum.to_string().repeat(64))
}

#[test]
fn the_newest_point_release_in_the_list_is_the_one_taken() {
    // As the folder lists it: the release and its point releases together, other images and
    // architectures among them, the first point release's lines after the release's own.
    let mut sums = String::new();
    sums += &line('a', "ubuntu-26.04-live-server-arm64.iso");
    sums += &line('b', "ubuntu-26.04-live-server-arm64+largemem.iso");
    sums += &line('c', "ubuntu-26.04.1-live-server-arm64+largemem.iso");
    sums += &line('d', "ubuntu-26.04.1-live-server-arm64.iso");
    sums += &line('e', "ubuntu-26.04.1-live-server-s390x.iso");
    sums += &line('f', "ubuntu-26.04.1-desktop-arm64.iso");
    let image = pick_image(&sums).unwrap();
    assert_eq!(image.name, "ubuntu-26.04.1-live-server-arm64.iso");
    assert_eq!(image.sha256, "d".repeat(64));
    assert!(image.url.ends_with("/release/ubuntu-26.04.1-live-server-arm64.iso"));
}

#[test]
fn a_point_release_after_that_is_taken_too_and_the_order_in_the_list_does_not_matter() {
    let mut sums = String::new();
    sums += &line('2', "ubuntu-26.04.2-live-server-arm64.iso");
    sums += &line('1', "ubuntu-26.04.1-live-server-arm64.iso");
    sums += &line('0', "ubuntu-26.04-live-server-arm64.iso");
    sums += &line('9', "ubuntu-26.04.10-live-server-arm64.iso");
    assert_eq!(
        pick_image(&sums).unwrap().name,
        "ubuntu-26.04.10-live-server-arm64.iso",
        "by number, not by text"
    );
    let without_ten: String =
        sums.lines().filter(|l| !l.contains(".10-")).map(|l| format!("{l}\n")).collect();
    assert_eq!(pick_image(&without_ten).unwrap().name, "ubuntu-26.04.2-live-server-arm64.iso");
}

#[test]
fn a_list_of_only_the_release_with_no_point_release_still_gives_the_release() {
    assert_eq!(
        pick_image(&line('a', "ubuntu-26.04-live-server-arm64.iso")).unwrap().name,
        "ubuntu-26.04-live-server-arm64.iso"
    );
}

#[test]
fn names_that_only_look_alike_are_left_out() {
    for name in [
        "ubuntu-26.04.-live-server-arm64.iso",
        "ubuntu-26.04.x-live-server-arm64.iso",
        "ubuntu-26.04.1.2-live-server-arm64.iso",
        "ubuntu-26.045-live-server-arm64.iso",
        "ubuntu-26.04.1-live-server-arm64.iso.zsync",
    ] {
        assert!(pick_image(&line('a', name)).is_err(), "{name}");
    }
}

#[test]
fn the_answers_name_gnome_or_plasma_for_the_driver_package_and_nothing_for_weston() {
    let weston = user_data("nick", "guesthouse", "Europe/Berlin", Desktop::Weston, None);
    assert!(!weston.contains("/etc/guesthouse/desktop"));
    for (desktop, word) in [(Desktop::Gnome, "gnome"), (Desktop::Plasma, "plasma")] {
        let text = user_data("nick", "guesthouse", "Europe/Berlin", desktop, None);
        let line = text.find(&format!("echo {word} > /target/etc/guesthouse/desktop")).unwrap();
        assert!(line < text.find(&format!("echo {FINISHED}")).unwrap());
        assert_eq!(Desktop::parse(word), Some(desktop));
    }
    assert_eq!(Desktop::parse("kde"), None);
}

#[test]
fn ssh_is_enabled_only_when_requested() {
    let off = user_data_with_ssh("nick", "guesthouse", "Europe/Berlin", Desktop::Weston, None, false);
    assert!(off.contains("install-server: false"));
    assert!(off.contains("allow-pw: false"));
    let on = user_data_with_ssh("nick", "guesthouse", "Europe/Berlin", Desktop::Weston, None, true);
    assert!(on.contains("install-server: true"));
    assert!(on.contains("allow-pw: true"));
}

#[test]
fn all_three_linux_installers_enable_the_shared_folder() {
    for answers in [
        user_data("nick", "guesthouse", "Europe/Berlin", Desktop::Weston, None),
        crate::install::debian::setup_script(),
        crate::install::fedora::setup_script(),
    ] {
        assert!(answers.contains(SHARE_RUNNER_FILE));
        assert!(answers.contains("/usr/local/sbin/guesthouse-share"));
        assert!(answers.contains("systemctl enable guesthouse-share.service"));
    }
}

#[test]
fn the_firmware_selects_the_share_and_virtiofs_never_falls_back_to_9p() {
    use std::fs;
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let fwcfg = root.join("sys/firmware/qemu_fw_cfg/by_name/opt/com.ruxn.guesthouse/share/raw");
    fs::create_dir_all(fwcfg.parent().unwrap()).unwrap();
    let devices = root.join("sys/bus/virtio/devices");
    fs::create_dir_all(devices.join("virtio0")).unwrap();
    fs::write(devices.join("virtio0/device"), "0x0009\n").unwrap();

    // Run the installed shell code with a private sysfs tree and a stand-in for mount.
    let stub = root.join("mount");
    fs::write(&stub, "#!/bin/sh\necho \"$@\"\nexit \"$mount_status\"\n").unwrap();
    fs::set_permissions(&stub, fs::Permissions::from_mode(0o755)).unwrap();
    let runner = SHARE_RUNNER
        .replace("/sys/", "./sys/")
        .replace("/mnt/", "./mnt/")
        .replace("/proc/self/mounts", "./mounts");
    let script = format!("modprobe() {{ :; }}\nmountpoint() {{ [ -s ./mounts ]; }}\n{runner}");
    let run = |mounts: &str, status: &str| {
        fs::write(root.join("mounts"), mounts).unwrap();
        let out = std::process::Command::new("/bin/sh")
            .current_dir(root)
            .env("PATH", ".:/usr/bin:/bin")
            .env("mount_status", status)
            .arg("-c")
            .arg(&script)
            .output()
            .unwrap();
        (out.status.code().unwrap(), String::from_utf8(out.stdout).unwrap())
    };
    assert_eq!(run("", "0"), (0, String::new()));
    fs::write(&fwcfg, "guesthouse-fs\0").unwrap();
    assert_eq!(run("", "0"), (1, String::new()));
    fs::create_dir_all(devices.join("virtio1")).unwrap();
    fs::write(devices.join("virtio1/device"), "0x001a\n").unwrap();
    let mount = "-t virtiofs -o ro,nosuid,nodev guesthouse-fs ./mnt/Guesthouse\n";
    assert_eq!(run("", "0"), (0, mount.to_string()));
    let tag = root.join("sys/fs/virtiofs/1/tag");
    fs::create_dir_all(tag.parent().unwrap()).unwrap();
    fs::write(&tag, "other\n").unwrap();
    assert_eq!(run("", "0"), (1, String::new()));
    fs::write(&tag, "guesthouse-fs\n").unwrap();
    assert_eq!(run("", "32"), (32, mount.to_string()));
    let active = "guesthouse-fs ./mnt/Guesthouse virtiofs ro,nodev,nosuid,relatime 0 0\n";
    let old = "guesthouse-share ./mnt/Guesthouse 9p rw 0 0\n";
    assert_eq!(run(active, "0"), (0, String::new()));
    assert_eq!(run(&active.replace("ro,", "rw,"), "0"), (1, String::new()));
    assert_eq!(run(&format!("{active}{old}"), "0"), (1, String::new()));
    fs::write(&fwcfg, "guesthouse-fs-rw\0").unwrap();
    let writable = mount.replace("ro,", "rw,");
    assert_eq!(run("", "0"), (0, writable.clone()));
    assert_eq!(run("", "32"), (32, writable));
    let rw = active.replace("ro,", "rw,");
    assert_eq!(run(&rw, "0"), (0, String::new()));
    for conflict in [
        active.to_owned(),
        rw.replace("nodev,", ""),
        rw.replace("nosuid,", ""),
        rw.replace("rw,", "ro,rw,"),
        format!("{rw}{old}"),
    ] {
        assert_eq!(run(&conflict, "0"), (1, String::new()));
    }
    fs::write(&tag, "guesthouse-fs-rw\n").unwrap();
    assert_eq!(run("", "0"), (1, String::new()));
    fs::write(&fwcfg, "guesthouse-fs-unknown\0").unwrap();
    assert_eq!(run("", "0"), (0, String::new()));
    fs::write(&fwcfg, "guesthouse-share\0").unwrap();
    let options = "trans=virtio,version=9p2000.L,msize=1048576,cache=loose,nosuid,nodev";
    assert_eq!(run("", "0"), (0, format!("-t 9p -o {options} guesthouse-share ./mnt/Guesthouse\n")));
}

/// Ubuntu's list for 26.04 on cdimage.ubuntu.com and its signature, as fetched on 2026-12-15.
const PUBLISHED_SUMS: &str = include_str!("../testdata/ubuntu-26.04-arm64-SHA256SUMS");
const PUBLISHED_SIGNATURE: &str = include_str!("../testdata/ubuntu-26.04-arm64-SHA256SUMS.gpg");

#[test]
fn the_list_of_checksums_counts_only_with_ubuntus_own_signature() {
    assert_eq!(check_sums_signature(PUBLISHED_SUMS, PUBLISHED_SIGNATURE), Ok(()));
    assert!(pick_image(PUBLISHED_SUMS).unwrap().name.ends_with("-live-server-arm64.iso"));
    // One digit of one checksum is another: the list is no longer the one Ubuntu signed.
    let first = PUBLISHED_SUMS.chars().next().unwrap();
    let other = if first == '0' { "1" } else { "0" };
    let changed = format!("{other}{}", &PUBLISHED_SUMS[1..]);
    assert!(
        check_sums_signature(&changed, PUBLISHED_SIGNATURE).unwrap_err().contains("not signed by Ubuntu")
    );
    // A line added for another image, as a mirror that swaps the image would.
    let added = format!("{PUBLISHED_SUMS}{} *ubuntu-26.04.9-live-server-arm64.iso\n", "0".repeat(64));
    assert!(check_sums_signature(&added, PUBLISHED_SIGNATURE).is_err());
    // No signature, a page in its place, and a signature cut short.
    for signature in ["", "<html>Not Found</html>", &PUBLISHED_SIGNATURE[..PUBLISHED_SIGNATURE.len() / 2]] {
        assert!(check_sums_signature(PUBLISHED_SUMS, signature).is_err(), "{signature:?}");
    }
}
