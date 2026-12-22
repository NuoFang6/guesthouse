// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1

use super::*;
use std::os::unix::fs::symlink;
use std::path::PathBuf;

fn installer(root: &Path, missing: Option<&str>) -> PathBuf {
    fs::create_dir_all(root.join("install.a64/gtk")).unwrap();
    for (name, data) in [
        ("install.a64/vmlinuz", "ARM64 kernel"),
        ("install.a64/initrd.gz", "text installer"),
        ("install.a64/gtk/initrd.gz", "graphical initrd!"),
    ] {
        if missing != Some(name) {
            fs::write(root.join(name), data).unwrap();
        }
    }
    let output = Command::new("/usr/bin/tar")
        .current_dir(root)
        .env("COPYFILE_DISABLE", "1")
        .args(["-cf", "installer.iso", "--format", "iso9660", "install.a64"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    root.join("installer.iso")
}

#[test]
fn another_arm64_installer_keeps_its_boot_menu_even_with_kali_paths() {
    let root = tempfile::tempdir().unwrap();
    let machines = root.path().join("Machines");
    let folder = machines.join("guest");
    fs::create_dir_all(&folder).unwrap();
    installer(&folder, None);
    fs::write(
        folder.join("machine.json"),
        r#"{
        "kind":"linux","name":"guest","cores":2,"memory_mb":2048,
        "disk":"disk.img","firmware_code":"code.fd","firmware_vars":"vars.fd",
        "manual_linux":true,"installer":"installer.iso"
    }"#,
    )
    .unwrap();
    let mut launch = crate::store::find(&machines, "guest").unwrap().launch.unwrap();
    fs::create_dir_all(&launch.run_dir).unwrap();
    assert!(launch.manual_linux && launch.installer.as_ref().unwrap().is_file());
    assert!(prepare(&mut launch).is_none());
    assert!(launch.installer_boot.is_none() && launch.answer_disc.is_none());
    assert!(fs::read_dir(launch.run_dir).unwrap().next().is_none());
}

#[test]
fn graphical_boot_keeps_the_iso_and_initrd_and_adds_an_executable_finish_hook() {
    let root = tempfile::tempdir().unwrap();
    let iso = installer(root.path(), None);
    let before = fs::read(&iso).unwrap();
    let (dir, boot) = stage(&iso, root.path(), None).unwrap();
    assert_eq!(fs::read(&boot.kernel).unwrap(), b"ARM64 kernel");
    assert_eq!(
        boot.command_line,
        "net.ifnames=0 console=tty1 preseed/file=/cdrom/simple-cdd/default.preseed \
         simple-cdd/profiles=kali,offline --- quiet"
    );
    let initrd = fs::read(&boot.initrd).unwrap();
    let prefix = b"graphical initrd!\0\0\0";
    let archive = initrd.strip_prefix(prefix.as_slice()).unwrap();
    assert!(archive.starts_with(b"070701"));
    // Extract into an empty directory so the staging copy cannot satisfy this check.
    let unpack = tempfile::tempdir().unwrap();
    fs::write(unpack.path().join("hook.cpio"), archive).unwrap();
    let output =
        Command::new("/usr/bin/tar").current_dir(unpack.path()).args(["-xf", "hook.cpio"]).output().unwrap();
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    let hook = unpack.path().join("usr/lib/finish-install.d/09guesthouse-display");
    assert_eq!(fs::read(&hook).unwrap(), DISPLAY);
    assert_ne!(hook.metadata().unwrap().permissions().mode() & 0o100, 0);
    drop(dir);
    assert!(!boot.kernel.exists() && !boot.initrd.exists());
    assert_eq!(fs::read(iso).unwrap(), before);
}

#[test]
fn missing_installer_files_leave_no_partial_boot_directory() {
    for missing in [KERNEL, INITRD] {
        let root = tempfile::tempdir().unwrap();
        let run = tempfile::tempdir().unwrap();
        let iso = installer(root.path(), Some(missing));
        let error = stage(&iso, run.path(), None).unwrap_err();
        assert!(error.to_string().contains(missing), "{error}");
        assert!(fs::read_dir(run.path()).unwrap().next().is_none());
    }
}

fn packages(dir: &Path) {
    let mut sums = String::new();
    for name in PACKAGES {
        let package = dir.join(name);
        fs::write(&package, name).unwrap();
        sums.push_str(&format!("{}  {name}\n", sha256_of(&package).unwrap()));
    }
    fs::write(dir.join("SHA256SUMS"), sums).unwrap();
}

#[test]
fn first_boot_checks_the_kernel_archives_and_dependencies_before_installing() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path();
    let marker = dir.join("installed");
    packages(dir);
    // Exercise the real ordering and error handling without a running Linux guest.
    // Stop at dpkg, before the service tries to load the module or remove itself.
    let script = include_str!("../kali-kosm.sh")
        .replace("stage=/var/lib/guesthouse-kosm", "stage=$PWD")
        .replace("/etc/os-release", "os-release")
        .replace("/sys/bus/pci/devices/*/uevent", "uevent")
        .replace("apt-get", "apt_stub")
        .replace("dpkg-deb", "unpack_stub");
    fs::write(dir.join("os-release"), "ID=kali\n").unwrap();
    fs::write(dir.join("uevent"), "PCI_ID=1AF4:10F1\n").unwrap();
    let stubs = r#"
        uname() { echo "$KERNEL"; }
        sha256sum() { /usr/bin/shasum -a 256 "$@"; }
        apt_stub() { [ "$1" = --simulate ] || exit 1; echo "$PLAN"; }
        unpack_stub() { :; }
        ldd() { echo "$LINKS"; }
        dpkg() {
            if [ "$1" = --print-architecture ]; then echo arm64; return; fi
            echo "$@" > installed
            exit 1
        }
    "#;
    let run = |kernel: &str, plan: &str, links: &str| {
        let out = Command::new("/bin/sh")
            .current_dir(dir)
            .env("KERNEL", kernel)
            .env("PLAN", plan)
            .env("LINKS", links)
            .arg("-c")
            .arg(format!("{stubs}\n{script}"))
            .output()
            .unwrap();
        out.status.success()
    };
    let abi = "7.1.5+kali-arm64";
    let plan = "Inst guesthouse-kosm-kmod\nInst guesthouse-kosm-mesa";
    assert!(run("another-kernel", plan, ""));
    assert!(!run(abi, "Inst unrelated", ""));
    assert!(!run(abi, plan, "libSPIRV-Tools.so => not found"));
    fs::write(dir.join(PACKAGES[1]), "changed").unwrap();
    assert!(!run(abi, plan, ""));
    assert!(!marker.exists());
    packages(dir);
    assert!(!run("7.2.15+kali-arm64", plan, ""));
    assert_eq!(fs::read_to_string(&marker).unwrap(), format!("--install {}\n", PACKAGES.join(" ")));
    fs::remove_file(&marker).unwrap();
    assert!(!run(abi, plan, ""));
    assert_eq!(fs::read_to_string(marker).unwrap(), format!("--install {}\n", PACKAGES.join(" ")));
}

#[test]
fn only_complete_packages_travel_with_the_display_hook() {
    let bundle = tempfile::tempdir().unwrap();
    let dir = bundle.path();
    packages(dir);
    fs::write(dir.join("unrelated.deb"), "unrelated").unwrap();
    let check = |drivers: bool| {
        let run = tempfile::tempdir().unwrap();
        let root = run.path();
        let initrd = root.join("initrd");
        File::create(&initrd).unwrap();
        append_hook(root, &initrd, Some(dir)).unwrap();
        let out = tempfile::tempdir().unwrap();
        assert!(
            Command::new("/usr/bin/tar")
                .current_dir(out.path())
                .arg("-xf")
                .arg(initrd)
                .status()
                .unwrap()
                .success()
        );
        assert!(out.path().join(HOOK).is_file());
        let payload = out.path().join(PAYLOAD);
        assert_eq!(payload.exists(), drivers);
        if drivers {
            for name in PACKAGES.into_iter().chain(["SHA256SUMS"]) {
                assert_eq!(fs::read(payload.join(name)).unwrap(), fs::read(dir.join(name)).unwrap());
            }
            assert!(payload.join("guesthouse-kosm.service").is_file());
            assert!(payload.join("install.sh").is_file());
            assert!(!payload.join("unrelated.deb").exists());
        }
    };
    check(true);
    let kmod = dir.join(PACKAGES[0]);
    fs::write(&kmod, "damaged").unwrap();
    check(false);
    fs::remove_file(&kmod).unwrap();
    check(false);
    fs::write(dir.join("other"), PACKAGES[0]).unwrap();
    symlink("other", kmod).unwrap();
    check(false);
}

#[test]
fn finish_hook_requires_kali_arm64_and_kosmodrom_and_preserves_local_rules() {
    let root = tempfile::tempdir().unwrap();
    let rules = root.path().join("target/etc/udev/rules.d");
    let rule = rules.join("72-guesthouse-efi.rules");
    let release = root.path().join("target/etc/os-release");
    let device = root.path().join("sys/bus/pci/devices/0000:00:05.0");
    // Keep the installer's paths relative to the fixture and simulate only its dpkg query.
    let script = std::str::from_utf8(DISPLAY)
        .unwrap()
        .replace("/target", "./target")
        .replace("/sys/", "./sys/")
        .replace("src=/guesthouse-kosm", "src=./guesthouse-kosm");
    let run = |arch: &str| {
        let output = Command::new("/bin/sh")
            .current_dir(root.path())
            .env("ARCH", arch)
            .arg("-c")
            .arg(format!("chroot() {{ echo \"$ARCH\"; }}\n{script}"))
            .output()
            .unwrap();
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    };
    run("arm64");
    assert!(!rules.exists());
    fs::create_dir_all(&rules).unwrap();
    fs::create_dir_all(&device).unwrap();
    fs::write(&release, "ID=kali\n").unwrap();
    fs::write(device.join("uevent"), "PCI_ID=1AF4:1050\n").unwrap();
    run("arm64");
    assert!(!rule.exists());
    fs::write(device.join("uevent"), "PCI_ID=1AF4:10F1\n").unwrap();
    run("amd64");
    assert!(!rule.exists());
    fs::write(&release, "ID=debian\n").unwrap();
    run("arm64");
    assert!(!rule.exists());
    fs::write(&release, "ID=kali\n").unwrap();
    run("arm64");
    let contents = fs::read_to_string(&rule).unwrap();
    for part in
        [r#"KERNEL=="fb0""#, r#"ATTR{name}=="EFI VGA""#, "PCI_ID=1AF4:10F1", r#"TAG+="master-of-seat""#]
    {
        assert!(contents.contains(part), "{contents}");
    }
    fs::write(&rule, "local rule").unwrap();
    run("arm64");
    assert_eq!(fs::read_to_string(&rule).unwrap(), "local rule");
    fs::remove_file(&rule).unwrap();
    symlink("local.rules", &rule).unwrap();
    run("arm64");
    assert!(rule.is_symlink() && !rules.join("local.rules").exists());

    let units = root.path().join("target/etc/systemd/system");
    let stage = root.path().join("target/var/lib/guesthouse-kosm");
    let link = units.join("multi-user.target.wants/guesthouse-kosm.service");
    fs::create_dir_all(&units).unwrap();
    fs::create_dir_all(stage.parent().unwrap()).unwrap();
    run("arm64");
    assert!(!stage.exists() && !link.is_symlink());
    let bundle = tempfile::tempdir().unwrap();
    packages(bundle.path());
    let payload = root.path().join(PAYLOAD);
    stage_drivers(bundle.path(), &payload).unwrap();
    run("amd64");
    assert!(!stage.exists() && !link.is_symlink());
    fs::remove_file(payload.join("guesthouse-kosm.service")).unwrap();
    run("arm64");
    assert!(!stage.exists() && !link.is_symlink());
    fs::write(payload.join("guesthouse-kosm.service"), include_bytes!("../kali-kosm.service")).unwrap();
    run("arm64");
    assert!(link.is_symlink() && link.is_file());
    assert_eq!(fs::read(&link).unwrap(), include_bytes!("../kali-kosm.service"));
    assert_eq!(fs::read(stage.join("install.sh")).unwrap(), include_bytes!("../kali-kosm.sh"));
    assert_eq!(fs::read_dir(&stage).unwrap().count(), 4);
    fs::write(stage.join("install.sh"), "local").unwrap();
    run("arm64");
    assert_eq!(fs::read(stage.join("install.sh")).unwrap(), b"local");
}

#[test]
fn setup_dkms_handles_offline_headers_lock_wait_and_existing_builds() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path();
    fs::create_dir_all(dir.join("etc")).unwrap();
    fs::create_dir_all(dir.join("sys/bus/pci/devices/0000:00:05.0")).unwrap();
    fs::create_dir_all(dir.join("usr/src/guesthouse-kosm-0.1.0+kali4")).unwrap();
    fs::create_dir_all(dir.join("boot")).unwrap();
    fs::create_dir_all(dir.join("var/lib/dpkg")).unwrap();
    fs::create_dir_all(dir.join("var/lib/dkms/guesthouse-kosm/0.1.0+kali4")).unwrap();
    fs::create_dir_all(dir.join("lib/modules/7.1.5+kali-arm64/build")).unwrap();
    fs::create_dir_all(dir.join("lib/modules/7.2.0+kali-arm64/build")).unwrap();
    fs::write(dir.join("etc/os-release"), "ID=kali\n").unwrap();
    fs::write(dir.join("sys/bus/pci/devices/0000:00:05.0/uevent"), "PCI_ID=1AF4:10F1\n").unwrap();
    fs::write(dir.join("usr/src/guesthouse-kosm-0.1.0+kali4/dkms.conf"), "PACKAGE_NAME=guesthouse-kosm\n")
        .unwrap();
    for rel in ["7.1.5+kali-arm64", "7.2.0+kali-arm64", "7.3.0+kali-arm64"] {
        fs::write(dir.join(format!("boot/vmlinuz-{rel}")), "").unwrap();
    }
    let lock = dir.join("var/lib/dpkg/lock-frontend");
    fs::write(&lock, "").unwrap();

    let script = include_str!("../../../../../guest/drivers/linux-pvg/package/kali/setup-dkms.sh")
        .replace("@VERSION@", "0.1.0+kali4")
        .replace("@ABI@", "7.1.5+kali-arm64")
        .replace("/etc/os-release", "./etc/os-release")
        .replace("/sys/bus/pci/devices/*/uevent", "./sys/bus/pci/devices/*/uevent")
        .replace("/usr/src/", "./usr/src/")
        .replace("/boot/", "./boot/")
        .replace("/var/lib/dpkg/", "./var/lib/dpkg/")
        .replace("/var/lib/dkms/", "./var/lib/dkms/")
        .replace("/lib/modules/", "./lib/modules/")
        .replace("apt-get", "apt_stub")
        .replace("apt-cache", "apt_cache_stub")
        .replace("lock_timeout=180", "lock_timeout=2");

    let stubs = r#"
        dpkg() { [ "$1" = --print-architecture ] && echo arm64; }
        apt_cache_stub() { echo "  Depends: linux-headers-7.3.0+kali-arm64"; }
        apt_stub() {
            echo "apt: $*" >> log
            case " $* " in
                *" install "*) mkdir -p ./lib/modules/7.3.0+kali-arm64/build ;;
            esac
        }
        modinfo() {
            [ -f "./lib/modules/$2/pvg.ko" ] || return 1
            echo "./lib/modules/$2/pvg.ko"
        }
        dkms() {
            echo "dkms: $*" >> log
            case "$1" in
                add) ln -sfn "$PWD/usr/src/guesthouse-kosm-0.1.0+kali4" ./var/lib/dkms/guesthouse-kosm/0.1.0+kali4/source ;;
                install)
                    if [ "${SKIP_INSTALL_OUTPUT:-0}" = 0 ]; then
                        : > "./lib/modules/$7/pvg.ko"
                    fi
                    ;;
            esac
        }
    "#;
    let run = |arg: &str, skip_output: bool| {
        let mut cmd = Command::new("/bin/sh");
        cmd.current_dir(dir)
            .env("SKIP_INSTALL_OUTPUT", if skip_output { "1" } else { "0" })
            .arg("-c")
            .arg(format!("{stubs}\n{script}"))
            .arg("setup-dkms.sh");
        if !arg.is_empty() {
            cmd.arg(arg);
        }
        cmd.output().unwrap()
    };

    // 1. Offline upgrade while dpkg holds its lock and the latest kernel lacks headers:
    //    must register DKMS, build for 7.2.0, skip APT and lock waits, and exit 0.
    let mut holder = Command::new("python3")
        .args([
            "-c",
            "import fcntl, os, sys, time; fd = os.open(sys.argv[1], os.O_RDWR); \
             fcntl.lockf(fd, fcntl.LOCK_EX); print('locked', flush=True); time.sleep(10)",
            lock.to_str().unwrap(),
        ])
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let mut line = String::new();
    std::io::BufRead::read_line(&mut std::io::BufReader::new(holder.stdout.take().unwrap()), &mut line)
        .unwrap();
    assert_eq!(line.trim(), "locked");

    let out = run("--offline", false);
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let log = fs::read_to_string(dir.join("log")).unwrap();
    assert!(!log.contains("apt:"), "{log}");
    assert!(log.contains("dkms: add -m guesthouse-kosm -v 0.1.0+kali4"), "{log}");
    assert!(log.contains("dkms: install -m guesthouse-kosm -v 0.1.0+kali4 -k 7.2.0+kali-arm64"), "{log}");
    assert!(!log.contains("7.3.0+kali-arm64") && !log.contains("7.1.5+kali-arm64"), "{log}");

    // Online run while lock stays held must time out without touching dkms or apt.
    fs::write(dir.join("log"), "").unwrap();
    let timed_out = run("", false);
    assert!(!timed_out.status.success());
    assert!(fs::read_to_string(dir.join("log")).unwrap().is_empty());

    let _ = holder.kill();
    let _ = holder.wait();

    // 2. Online run fetches headers without --no-upgrade and skips already-built 7.2.0.
    fs::write(dir.join("log"), "").unwrap();
    let out = run("", false);
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let log = fs::read_to_string(dir.join("log")).unwrap();
    assert!(log.contains("--no-install-recommends --no-remove -y install"), "{log}");
    assert!(!log.contains("--no-upgrade"), "{log}");
    assert!(!log.contains("7.2.0+kali-arm64"), "{log}");
    assert!(log.contains("dkms: install -m guesthouse-kosm -v 0.1.0+kali4 -k 7.3.0+kali-arm64"), "{log}");

    // 3. Offline run still fails when the latest kernel has headers but pvg is missing.
    fs::remove_file(dir.join("lib/modules/7.3.0+kali-arm64/pvg.ko")).unwrap();
    let failed = run("--offline", true);
    assert!(!failed.status.success());

    // 4. Online run waits for an active dpkg transaction (which builds pvg before releasing the
    //    lock) even when dkms and headers already exist, avoiding a race with header_postinst.d.
    fs::write(dir.join("log"), "").unwrap();
    let pvg_path = dir.join("lib/modules/7.3.0+kali-arm64/pvg.ko");
    let mut dpkg_tx = Command::new("python3")
        .args([
            "-c",
            "import fcntl, os, sys, time; fd = os.open(sys.argv[1], os.O_RDWR); \
             fcntl.lockf(fd, fcntl.LOCK_EX); print('locked', flush=True); time.sleep(0.4); \
             open(sys.argv[2], 'wb').close()",
            lock.to_str().unwrap(),
            pvg_path.to_str().unwrap(),
        ])
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    line.clear();
    std::io::BufRead::read_line(&mut std::io::BufReader::new(dpkg_tx.stdout.take().unwrap()), &mut line)
        .unwrap();
    assert_eq!(line.trim(), "locked");

    let out = run("", false);
    let _ = dpkg_tx.wait();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    assert!(fs::read_to_string(dir.join("log")).unwrap().is_empty());
}
