// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.0
//! Alpine Standard's initramfs tries simpledrm before the module is available.
//! Alpine's own apkovl mechanism lets OpenRC load it after modloop is mounted.
//! A complete Kosmodrom package set in the app can also travel to the installed
//! system this way. setup-disk copies /etc with lbu before the first disk boot.

use crate::launch::Launch;
use std::fs;
use std::io;
use std::os::unix::fs::{FileExt, PermissionsExt, symlink};
use std::path::{Path, PathBuf};
#[cfg(test)]
use std::process::Command;
use tempfile::TempDir;

const TAR: &str = "/usr/bin/tar";
const KOSM_SERVICE: &str = include_str!("alpine-kosm.initd");
const KOSM_DIR: &str = "etc/guesthouse-kosm";
const SERVICE: &str = "etc/init.d/guesthouse-kosm";
const RUNLEVEL: &str = "etc/runlevels/default/guesthouse-kosm";
const PROFILE: &str = "etc/profile.d/guesthouse-kosm-live.sh";
const PROTECTED: &str = "etc/apk/protected_paths.d/guesthouse-kosm.list";

/// Keep both the original ISO and machine.json untouched. The extra disc exists
/// for this QEMU process only. The serial console still works if preparation fails.
pub(super) fn prepare(launch: &mut Launch) -> Option<TempDir> {
    let iso = launch.installer.as_deref()?;
    if !launch.manual_linux || launch.answer_disc.is_some() || launch.installer_boot.is_some() {
        return None;
    }
    let version = standard_iso(iso)?;
    let bundle = driver_bundle(&version);
    match overlay(&launch.run_dir, bundle.as_deref(), launch.memory_mb) {
        Ok(dir) => {
            launch.answer_disc = Some(dir.path().join("display.iso"));
            Some(dir)
        }
        Err(e) => {
            eprintln!("guesthouse-agent: could not prepare the Alpine display configuration: {e}");
            None
        }
    }
}

fn standard_iso(iso: &Path) -> Option<String> {
    // Read the ISO 9660 primary volume descriptor, independent of the file name.
    let mut header = [0; 72];
    fs::File::open(iso).ok()?.read_exact_at(&mut header, 16 * 2048).ok()?;
    if &header[..7] != b"\x01CD001\x01" {
        return None;
    }
    let version = standard_version(&header[40..])?;
    // An Alpine image with its own overlay must keep that configuration.
    let list = crate::environment::Child::Tool.command(TAR).arg("-tf").arg(iso).output().ok()?;
    (list.status.success() && standard_contents(&String::from_utf8_lossy(&list.stdout)))
        .then(|| version.to_owned())
}

fn standard_version(bytes: &[u8]) -> Option<&str> {
    let label = std::str::from_utf8(bytes).ok()?;
    let version = label.trim_end().strip_prefix("alpine-std ")?.strip_suffix(" aarch64")?;
    let mut parts = version.split('.');
    ((0..3).all(|_| parts.next().is_some_and(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())))
        && parts.next().is_none())
    .then_some(version)
}

fn standard_contents(list: &str) -> bool {
    !list.contains(".apkovl.")
        && [".alpine-release", "apks/.boot_repository", "boot/modloop-lts"]
            .iter()
            .all(|name| list.lines().any(|entry| entry == *name))
}

// The executable's own resources are the only source of APKs and trust keys.
// In particular, never search beside a custom ISO, QEMU or machine folder.
fn driver_bundle(version: &str) -> Option<PathBuf> {
    if !version.starts_with("3.25.") {
        return None;
    }
    let exe = std::env::current_exe().ok()?.canonicalize().ok()?;
    let helpers = crate::tools::helpers_beside(&exe)?;
    let folder = helpers.parent()?.join("Resources/alpine/3.25/aarch64");
    (folder.canonicalize().ok()? == folder).then_some(folder)
}

fn overlay(run: &Path, bundle: Option<&Path>, memory_mb: u64) -> io::Result<TempDir> {
    if let Some(bundle) = bundle {
        match make_overlay(run, Some(bundle), memory_mb) {
            Ok(dir) => return Ok(dir),
            Err(error) => eprintln!("guesthouse-agent: using the Alpine framebuffer only: {error}"),
        }
    }
    make_overlay(run, None, memory_mb)
}

fn make_overlay(run: &Path, bundle: Option<&Path>, memory_mb: u64) -> io::Result<TempDir> {
    let dir = tempfile::tempdir_in(run)?;
    let modules = dir.path().join("etc/modules-load.d");
    fs::create_dir_all(&modules)?;
    fs::write(modules.join("guesthouse.conf"), "simpledrm\n")?;
    // Without this marker Alpine assumes the overlay supplies its own runlevels.
    fs::write(dir.path().join("etc/.default_boot_services"), "")?;
    let mut args = vec![
        "-czf",
        "display.apkovl.tar.gz",
        "--format",
        "ustar",
        "--uid",
        "0",
        "--gid",
        "0",
        "etc/modules-load.d/guesthouse.conf",
        "etc/.default_boot_services",
    ];
    if let Some(bundle) = bundle {
        stage_driver(dir.path(), bundle, memory_mb)?;
        args.extend([KOSM_DIR, SERVICE, RUNLEVEL, PROFILE, PROTECTED]);
    }
    archive(dir.path(), &args)?;
    // Alpine mounts with nojoliet. Rock Ridge preserves all dots in the overlay
    // name, which plain ISO 9660 would shorten to displayapkovltar.gz.
    archive(dir.path(), &["-cf", "display.iso", "--format", "iso9660", "display.apkovl.tar.gz"])?;
    Ok(dir)
}

fn stage_driver(root: &Path, bundle: &Path, memory_mb: u64) -> io::Result<()> {
    let packages = root.join(KOSM_DIR);
    fs::create_dir(&packages)?;
    let mut found = [false; 4];
    for item in fs::read_dir(bundle)? {
        let item = item?;
        let file = item.file_name();
        let Some(name) = file.to_str() else { continue };
        // A numeric version separates the Mesa package from its OpenRC subpackage.
        let package = |prefix: &str| {
            name.ends_with(".apk")
                && name.strip_prefix(prefix).is_some_and(|v| v.starts_with(|c: char| c.is_ascii_digit()))
        };
        let index = if package("guesthouse-kosm-lts-") {
            0
        } else if package("guesthouse-kosm-mesa-") {
            1
        } else if package("guesthouse-kosm-mesa-openrc-") {
            2
        } else if name.ends_with(".rsa.pub") {
            3
        } else {
            continue;
        };
        // Keep the original filenames. APK signatures refer to the public key by name.
        if found[index] || !item.file_type()?.is_file() || item.metadata()?.len() == 0 {
            return Err(io::Error::other(format!("invalid or duplicate Alpine driver file: {name}")));
        }
        fs::copy(item.path(), packages.join(name))?;
        found[index] = true;
    }
    if !found.iter().all(|&present| present) {
        return Err(io::Error::other("incomplete Alpine driver package set"));
    }
    for folder in ["etc/init.d", "etc/runlevels/default", "etc/profile.d", "etc/apk/protected_paths.d"] {
        fs::create_dir_all(root.join(folder))?;
    }
    // lbu uses apk audit, which otherwise omits init scripts while retaining
    // the runlevel symlink. Keep this rule separate from the user's lbu.list.
    fs::write(root.join(PROTECTED), format!("+{SERVICE}\n"))?;
    fs::write(root.join(SERVICE), KOSM_SERVICE)?;
    fs::set_permissions(root.join(SERVICE), fs::Permissions::from_mode(0o755))?;
    symlink("../../init.d/guesthouse-kosm", root.join(RUNLEVEL))?;
    // setup-disk writes KERNELOPTS into GRUB. Match the package's CMA sizing
    // on the first boot without editing a user's bootloader after installation.
    let gib = memory_mb.div_ceil(1024);
    let cma = if gib >= 8 { 2816 } else { gib * 256 };
    fs::write(
        root.join(PROFILE),
        format!(
            "if [ -L /etc/runlevels/sysinit/modloop ] && [ -z \"${{KERNELOPTS+x}}\" ]; then\n\
             \texport KERNELOPTS=\"quiet cma={cma}M\"\nfi\n"
        ),
    )
}

fn archive(folder: &Path, args: &[&str]) -> io::Result<()> {
    let tar = crate::environment::Child::Archive.command(TAR).current_dir(folder).args(args).output()?;
    if !tar.status.success() {
        return Err(io::Error::other(String::from_utf8_lossy(&tar.stderr).into_owned()));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn alpine_grub_uses_the_firmware_console_only_for_the_arm_uart() {
        let run = tempfile::tempdir().unwrap();
        fs::write(run.path().join("service"), KOSM_SERVICE).unwrap();
        let installer = r#"grub_serial_config() {
    local unit="${serial_console%,*}"
    unit="${unit#ttyS}"
    echo "serial --unit=$unit"
}
"#;
        fs::write(run.path().join("setup-disk"), installer).unwrap();
        let output = Command::new("/bin/sh")
            .current_dir(run.path())
            .args([
                "-ec",
                r#". ./service
                prepare_live_installer setup-disk local/setup-disk
                test -x local/setup-disk
                . ./local/setup-disk
                serial_console=ttyAMA0,115200
                grub_serial_config
                echo "$serial_console"
                serial_console=ttyS3,57600
                grub_serial_config
                echo custom > local/setup-disk
                prepare_live_installer setup-disk local/setup-disk
                cat local/setup-disk"#,
            ])
            .output()
            .unwrap();
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        assert_eq!(output.stdout, b"GRUB_TERMINAL=console\nttyAMA0,115200\nserial --unit=3\ncustom\n");
        assert_eq!(fs::read_to_string(run.path().join("setup-disk")).unwrap(), installer);
    }

    #[test]
    fn alpine_overlay_preserves_the_archive_name_and_default_services() {
        let run = tempfile::tempdir().unwrap();
        let overlay = overlay(run.path(), None, 2048).unwrap();
        assert!(!overlay.path().join(PROFILE).exists());
        let path = overlay.path().join("display.iso");
        let listing = Command::new(TAR).arg("-tf").arg(&path).output().unwrap();
        assert!(listing.status.success());
        assert!(String::from_utf8_lossy(&listing.stdout).lines().any(|name| name == "display.apkovl.tar.gz"));
        let contents = Command::new(TAR)
            .current_dir(overlay.path())
            .args([
                "-xOzf",
                "display.apkovl.tar.gz",
                "etc/.default_boot_services",
                "etc/modules-load.d/guesthouse.conf",
            ])
            .output()
            .unwrap();
        assert!(contents.status.success());
        assert_eq!(contents.stdout, b"simpledrm\n");
        drop(overlay);
        assert!(!path.exists());
    }

    #[test]
    fn only_standard_arm64_media_without_a_custom_overlay_gets_the_display_configuration() {
        assert_eq!(standard_version(b"alpine-std 3.25.0 aarch64       "), Some("3.25.0"));
        assert_eq!(standard_version(b"alpine-std 3.25.0 x86_64"), None);
        assert_eq!(standard_version(b"alpine-std custom aarch64"), None);
        assert_eq!(standard_version(b"ubuntu 26.04 aarch64"), None);
        // A label is the image's own word: only three plain numbers count, and no other byte.
        for label in [
            &b"alpine-std 3..0 aarch64"[..],
            b"alpine-std 3.25 aarch64",
            b"alpine-std 3.25.0.1 aarch64",
            b"alpine-std 3.25.0/../x aarch64",
            b"alpine-std 3.25.0\n aarch64",
            b"alpine-std \xff.25.0 aarch64",
            b"alpine-std  aarch64",
            b"",
        ] {
            assert_eq!(standard_version(label), None, "{label:?}");
        }
        // An image that ends before its volume descriptor, and one with Alpine's label and nothing
        // a disc has behind it: neither is Alpine's standard image.
        let dir = tempfile::tempdir().unwrap();
        let short = dir.path().join("short.iso");
        fs::write(&short, vec![0; 16 * 2048 + 71]).unwrap();
        assert_eq!(standard_iso(&short), None);
        let mut hollow = vec![0u8; 20 * 2048];
        hollow[16 * 2048..16 * 2048 + 7].copy_from_slice(b"\x01CD001\x01");
        hollow[16 * 2048 + 40..16 * 2048 + 72].copy_from_slice(b"alpine-std 3.25.0 aarch64       ");
        let hollow_iso = dir.path().join("hollow.iso");
        fs::write(&hollow_iso, hollow).unwrap();
        assert_eq!(standard_iso(&hollow_iso), None);
        assert!(driver_bundle("3.24.0").is_none());
        let files = ".alpine-release\napks/.boot_repository\nboot/modloop-lts\n";
        assert!(standard_contents(files));
        assert!(!standard_contents(&format!("{files}local.apkovl.tar.gz\n")));
        assert!(!standard_contents("boot/modloop-lts\n"));
    }

    #[test]
    fn only_a_complete_driver_set_enables_the_first_disk_boot_service() {
        let run = tempfile::tempdir().unwrap();
        let bundle = tempfile::tempdir().unwrap();
        let key = "test-key.rsa.pub";
        let kernel = "guesthouse-kosm-lts-0.1.23.7.3.8.0-r0.apk";
        let mesa = "guesthouse-kosm-mesa-0.1.23-r0.apk";
        let openrc = "guesthouse-kosm-mesa-openrc-0.1.23-r0.apk";
        for name in [kernel, mesa, openrc, key, "unrelated.apk"] {
            fs::write(bundle.path().join(name), "fixture").unwrap();
        }
        for missing in [kernel, mesa, openrc, key] {
            let file = bundle.path().join(missing);
            fs::remove_file(&file).unwrap();
            let fallback = overlay(run.path(), Some(bundle.path()), 2048).unwrap();
            assert!(!fallback.path().join(PROFILE).exists());
            assert!(!fallback.path().join(SERVICE).exists());
            fs::write(file, "fixture").unwrap();
        }
        let dir = overlay(run.path(), Some(bundle.path()), 2048).unwrap();
        let archive = Command::new(TAR)
            .current_dir(dir.path())
            .args(["-tzf", "display.apkovl.tar.gz"])
            .output()
            .unwrap();
        assert!(archive.status.success());
        let files = String::from_utf8(archive.stdout).unwrap();
        for path in [PROFILE, SERVICE, RUNLEVEL, PROTECTED, kernel, mesa, openrc, key] {
            assert!(files.contains(path), "{files}");
        }
        assert_eq!(fs::read_to_string(dir.path().join(PROTECTED)).unwrap(), format!("+{SERVICE}\n"));
        assert!(!files.contains("unrelated.apk"));
        assert_eq!(
            fs::canonicalize(dir.path().join(RUNLEVEL)).unwrap(),
            fs::canonicalize(dir.path().join(SERVICE)).unwrap()
        );
        let profile = fs::read_to_string(dir.path().join(PROFILE)).unwrap();
        let profile = profile.replace("/etc/runlevels/sysinit/modloop", RUNLEVEL);
        for (explicit, expected) in [(None, "quiet cma=512M"), (Some("quiet cma=256M"), "quiet cma=256M")] {
            let mut shell = Command::new("/bin/sh");
            shell.env_remove("KERNELOPTS");
            if let Some(value) = explicit {
                shell.env("KERNELOPTS", value);
            }
            let output = shell
                .current_dir(dir.path())
                .args(["-c", &format!("{profile}\nprintf %s \"$KERNELOPTS\"")])
                .output()
                .unwrap();
            assert!(output.status.success());
            assert_eq!(output.stdout, expected.as_bytes());
        }
        fs::write(bundle.path().join("another.rsa.pub"), "duplicate").unwrap();
        let duplicate = overlay(run.path(), Some(bundle.path()), 2048).unwrap();
        assert!(!duplicate.path().join(SERVICE).exists());
    }
}
