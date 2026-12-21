// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.0
use super::*;
use std::sync::atomic::{AtomicU32, Ordering};

/// A fresh folder for one test, with a machines folder and some source files in it.
struct Scratch(PathBuf);

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

impl Scratch {
    fn new() -> Scratch {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let path = std::env::temp_dir().join(format!(
            "gh-create-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(path.join("Machines")).unwrap();
        Scratch(path)
    }

    fn machines(&self) -> PathBuf {
        self.0.join("Machines")
    }

    fn source(&self, name: &str, content: &[u8]) -> PathBuf {
        let path = self.0.join(name);
        fs::write(&path, content).unwrap();
        path
    }

    fn request(&self, name: &str) -> NewMachine {
        NewMachine {
            name: name.into(),
            cores: 4,
            memory_mb: 6144,
            disk: self.source("in.img", b"disk"),
            firmware_code: self.source("in-code.fd", b"code"),
            firmware_vars: self.source("in-vars.fd", b"vars"),
            disk_folder: None,
            host_memory_mb: 16384,
            host_cores: 10,
        }
    }

    fn linux_request(&self) -> NewMachine {
        let mut request = self.request("Alpine");
        let mut iso = vec![0u8; 17 * 2048];
        iso[16 * 2048 + 1..16 * 2048 + 6].copy_from_slice(b"CD001");
        request.disk = self.source("alpine, aarch64.iso", &iso);
        request
    }
}

#[test]
fn linux_iso_boots_the_read_only_disc_until_ejected_and_keeps_the_disk() {
    let s = Scratch::new();
    let request = s.linux_request();
    let machines = s.machines();
    let id = create_linux_iso(&machines, &request, 8).unwrap();
    let machine = store::find(&machines, &id).unwrap();
    let iso = request.disk.canonicalize().unwrap();
    assert_eq!(linux_iso(&machine), Some(iso.as_path()));
    assert_eq!(fs::metadata(&machine.disk).unwrap().len(), 8 * GIB);
    let launch = machine.launch.as_ref().unwrap();
    let args = crate::vmm::native::command_args(launch, &launch.run_dir, None, Default::default());
    assert!(args.windows(2).any(|w| w[0] == "--cdrom" && w[1].contains("alpine, aarch64.iso")), "{args:?}");
    assert!(args.windows(2).any(|w| w[0] == "--boot-order" && w[1] == "cd,hd"), "{args:?}");
    assert!(args.windows(2).any(|w| w[0] == "--serial-sock" && w[1].ends_with("/serial.sock")), "{args:?}");
    assert!(!args.iter().any(|a| a == "--kernel" || a == "--initrd" || a == "--append"), "{args:?}");
    assert!(!machines.join(&id).join(crate::install::state::STATE_FILE).exists());

    eject_linux_iso(&machines, &id).unwrap();
    let after = store::find(&machines, &id).unwrap();
    assert_eq!(linux_iso(&after), None);
    assert!(after.launch.as_ref().unwrap().installer.is_none());
    assert!(after.launch.as_ref().unwrap().manual_linux);
    assert_eq!(after.disk, machine.disk);
    assert_eq!(fs::metadata(&after.disk).unwrap().len(), 8 * GIB);
    assert!(iso.is_file());
    assert!(eject_linux_iso(&machines, &id).is_err());
}

#[test]
fn linux_iso_refuses_invalid_media_or_disk_sizes_before_making_a_machine() {
    let s = Scratch::new();
    let machines = s.machines();
    let mut request = s.linux_request();
    assert!(create_linux_iso(&machines, &request, 0).is_err());
    assert!(create_linux_iso(&machines, &request, u64::MAX).is_err());
    request.disk = s.source("bad.iso", &[0; 17 * 2048]);
    assert!(create_linux_iso(&machines, &request, 8).unwrap_err()[0].contains("ISO"));
    request.disk = s.0.join("missing.iso");
    assert!(create_linux_iso(&machines, &request, 8).is_err());
    // A file that ends before its volume descriptor, one that ends inside it, one whose words are
    // a sector off, and a folder: each is refused by the five bytes read, and none is read further.
    let mut early = vec![0u8; 17 * 2048];
    early[15 * 2048 + 1..15 * 2048 + 6].copy_from_slice(b"CD001");
    for (name, bytes) in [
        ("empty.iso", &[][..]),
        ("short.iso", &[0; 16 * 2048][..]),
        ("cut.iso", &b"\x01CD0"[..]),
        ("early.iso", &early[..]),
    ] {
        request.disk = s.source(name, bytes);
        assert!(create_linux_iso(&machines, &request, 8).unwrap_err()[0].contains("ISO"), "{name}");
    }
    request.disk = s.0.clone();
    assert!(create_linux_iso(&machines, &request, 8).is_err(), "a folder is no disc");
    assert_eq!(fs::read_dir(&machines).unwrap().count(), 0);
}

#[test]
fn linux_iso_uses_the_selected_disk_folder_and_preserves_a_file_already_there() {
    let s = Scratch::new();
    let machines = s.machines();
    let mut request = s.linux_request();
    let external = s.0.join("external");
    fs::create_dir(&external).unwrap();
    request.disk_folder = Some(external.clone());
    let target = external.join("alpine.img");
    fs::write(&target, b"existing").unwrap();
    assert!(create_linux_iso(&machines, &request, 8).is_err());
    assert_eq!(fs::read(&target).unwrap(), b"existing");
    assert_eq!(fs::read_dir(&machines).unwrap().count(), 0);
    fs::remove_file(&target).unwrap();
    let id = create_linux_iso(&machines, &request, 8).unwrap();
    let machine = store::find(&machines, &id).unwrap();
    assert_eq!(Path::new(&machine.disk), target.canonicalize().unwrap());
    assert_eq!(fs::metadata(&target).unwrap().len(), 8 * GIB);
    assert!(!machines.join(&id).join(DISK_FILE).exists());
}

#[test]
fn linux_iso_eject_refuses_running_and_managed_installs_and_tolerates_a_moved_disc() {
    use crate::{agent::PID_FILE, install::state::STATE_FILE, process};
    let s = Scratch::new();
    let request = s.linux_request();
    let machines = s.machines();
    let id = create_linux_iso(&machines, &request, 8).unwrap();
    let run = store::run_folder(&machines, &id);
    fs::create_dir_all(&run).unwrap();
    let me = process::identify(std::process::id() as i32).unwrap();
    process::write_file(&run.join(PID_FILE), &me).unwrap();
    assert!(eject_linux_iso(&machines, &id).is_err());
    fs::remove_file(run.join(PID_FILE)).unwrap();
    let state = machines.join(&id).join(STATE_FILE);
    fs::write(&state, "{}").unwrap();
    assert!(eject_linux_iso(&machines, &id).is_err());
    fs::remove_file(state).unwrap();
    fs::remove_file(request.disk).unwrap();
    let launch = store::find(&machines, &id).unwrap().launch.unwrap();
    assert!(launch.problem().unwrap().contains("eject"));
    eject_linux_iso(&machines, &id).unwrap();
}

#[test]
fn a_good_request_makes_a_machine_the_store_reads() {
    let s = Scratch::new();
    let request = s.request("Windows 11");
    let id = create(&s.machines(), &request).unwrap();
    assert_eq!(id, "windows-11");
    let folder = s.machines().join(&id);
    assert_eq!(fs::read(folder.join("disk.img")).unwrap(), b"disk");
    let file: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(folder.join(MACHINE_FILE)).unwrap()).unwrap();
    assert!(file.get("graphics").is_none() && file.get("option_rom").is_none());
    let listing = store::list(&s.machines()).unwrap();
    assert!(listing.skipped.is_empty());
    let machine = &listing.machines[0];
    assert_eq!(machine.name, "Windows 11");
    assert_eq!((machine.cores, machine.memory_mb), (4, 6144));
    assert!(machine.startable);
    // The source files are left alone.
    assert!(request.disk.is_file());
}

#[test]
fn the_files_are_copies_not_the_originals() {
    let s = Scratch::new();
    let request = s.request("A");
    let id = create(&s.machines(), &request).unwrap();
    fs::write(s.machines().join(id).join("vars.fd"), b"changed").unwrap();
    assert_eq!(fs::read(&request.firmware_vars).unwrap(), b"vars");
}

#[test]
fn every_problem_is_reported_together() {
    let s = Scratch::new();
    let mut request = s.request("  ");
    request.cores = 64;
    request.memory_mb = 1024;
    request.disk = s.0.join("nope.img");
    let found = problems(&s.machines(), &request);
    assert_eq!(found.len(), 4, "{found:?}");
    assert!(found.iter().any(|p| p.contains("name")));
    assert!(found.iter().any(|p| p.contains("Processors")));
    assert!(found.iter().any(|p| p.contains("Memory")));
    assert!(found.iter().any(|p| p.contains("disk image is not there")));
    // Nothing was made.
    assert_eq!(fs::read_dir(s.machines()).unwrap().count(), 0);
}

#[test]
fn memory_stays_within_the_mac() {
    let s = Scratch::new();
    let mut request = s.request("Big");
    request.memory_mb = 16384;
    let found = problems(&s.machines(), &request);
    assert!(found[0].contains("at most 14 GB"), "{found:?}");
    request.memory_mb = 14336;
    assert!(problems(&s.machines(), &request).is_empty());
}

#[test]
fn a_qcow2_disk_is_refused() {
    let s = Scratch::new();
    let mut request = s.request("Q");
    request.disk = s.source("q.qcow2", b"QFI\xfb\0\0\0\x03");
    let found = problems(&s.machines(), &request);
    assert!(found.iter().any(|p| p.contains("qcow2")));
}

#[test]
fn a_second_machine_with_the_same_name_is_refused_and_ids_never_collide() {
    let s = Scratch::new();
    create(&s.machines(), &s.request("Win")).unwrap();
    let found = problems(&s.machines(), &s.request("Win"));
    assert_eq!(found, vec!["A machine called Win already exists.".to_string()]);
    // Different names that make the same id get different folders.
    let first = create(&s.machines(), &s.request("a b")).unwrap();
    let second = create(&s.machines(), &s.request("a-b")).unwrap();
    assert_ne!(first, second);
}

#[test]
fn ids_are_short_and_plain() {
    let s = Scratch::new();
    let id = create(&s.machines(), &s.request("Ünïcode Name With A Very Long Title Indeed")).unwrap();
    assert!(id.len() <= MAX_ID_CHARS, "{id}");
    assert!(id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-'));
}

#[test]
fn a_support_folder_with_no_room_for_sockets_is_said_plainly() {
    let s = Scratch::new();
    let deep = s.0.join("x".repeat(100)).join("Machines");
    fs::create_dir_all(&deep).unwrap();
    let found = problems(&deep, &s.request("W"));
    assert_eq!(found.len(), 1);
    assert!(found[0].contains("too long for the machine's sockets"));
}

#[test]
fn a_failed_copy_leaves_no_folder() {
    let s = Scratch::new();
    let mut request = s.request("F");
    // A folder where a file belongs.
    request.firmware_vars = s.0.clone();
    assert!(!problems(&s.machines(), &request).is_empty());
    assert!(create(&s.machines(), &request).is_err());
    assert_eq!(fs::read_dir(s.machines()).unwrap().count(), 0);
}

#[test]
fn rename_keeps_every_other_setting() {
    let s = Scratch::new();
    let id = create(&s.machines(), &s.request("Old")).unwrap();
    let file = s.machines().join(&id).join(MACHINE_FILE);
    let mut settings: serde_json::Value = serde_json::from_str(&fs::read_to_string(&file).unwrap()).unwrap();
    settings["modes"] = serde_json::json!(["1024x768@60"]);
    fs::write(&file, settings.to_string()).unwrap();

    rename(&s.machines(), &id, " New ").unwrap();
    let after: serde_json::Value = serde_json::from_str(&fs::read_to_string(&file).unwrap()).unwrap();
    assert_eq!(after["name"], "New");
    assert_eq!(after["modes"], settings["modes"]);
    assert_eq!(after["cores"], 4);
}

#[test]
fn rename_refuses_empty_taken_and_unknown() {
    let s = Scratch::new();
    let a = create(&s.machines(), &s.request("A")).unwrap();
    create(&s.machines(), &s.request("B")).unwrap();
    assert!(rename(&s.machines(), &a, "").is_err());
    assert!(rename(&s.machines(), &a, "B").unwrap_err().contains("already exists"));
    assert!(rename(&s.machines(), "nope", "C").is_err());
    // Keeping its own name is fine.
    rename(&s.machines(), &a, "A").unwrap();
}

#[test]
fn hardware_is_changed_within_the_macs_size_and_nothing_else_moves() {
    let s = Scratch::new();
    let id = create(&s.machines(), &s.request("H")).unwrap();
    set_hardware(&s.machines(), &id, 2, 8192, 10, 16384).unwrap();
    let machine = store::find(&s.machines(), &id).unwrap();
    assert_eq!((machine.cores, machine.memory_mb), (2, 8192));
    assert!(machine.startable);
    let found = set_hardware(&s.machines(), &id, 0, 1024, 10, 16384).unwrap_err();
    assert_eq!(found.len(), 2, "{found:?}");
    assert!(set_hardware(&s.machines(), &id, 4, 16384, 10, 16384).is_err());
    // A refused change leaves the file as it was.
    assert_eq!(store::find(&s.machines(), &id).unwrap().cores, 2);
    assert!(set_hardware(&s.machines(), "nope", 2, 4096, 10, 16384).is_err());
}

#[test]
fn raw_disk_can_grow_and_shrink_or_invalid_sizes_are_refused() {
    let s = Scratch::new();
    let id = create(&s.machines(), &s.request("Grow")).unwrap();
    let disk = PathBuf::from(&store::find(&s.machines(), &id).unwrap().disk);
    let initial_len = fs::metadata(&disk).unwrap().len();
    assert!(initial_len < GIB);

    let new_bytes = grow_disk(&s.machines(), &id, 2).unwrap();
    assert_eq!(new_bytes, 2 * GIB);
    assert_eq!(fs::metadata(&disk).unwrap().len(), 2 * GIB);
    let mut head = [0u8; 4];
    fs::File::open(&disk).unwrap().read_exact(&mut head).unwrap();
    assert_eq!(&head, b"disk");

    assert!(grow_disk(&s.machines(), &id, 0).is_err());
    assert!(grow_disk(&s.machines(), &id, MAX_DISK_GB + 1).is_err());
    assert!(grow_disk(&s.machines(), &id, 2).unwrap_err().contains("not shrink"));
    assert!(grow_disk(&s.machines(), &id, 1).is_err());
    assert_eq!(fs::metadata(&disk).unwrap().len(), 2 * GIB);
    assert!(grow_disk(&s.machines(), "nope", 4).is_err());

    fs::write(&disk, b"QFI\xfbhello").unwrap();
    assert!(grow_disk(&s.machines(), &id, 4).unwrap_err().contains("qcow2"));
}

#[test]
fn custom_disk_folder_places_main_disk_outside_machine_folder() {
    let s = Scratch::new();
    let custom = s.0.join("FastSSD");
    fs::create_dir_all(&custom).unwrap();
    let mut request = s.request("Custom Disk");
    request.disk_folder = Some(custom.clone());

    let id = create(&s.machines(), &request).unwrap();
    let machine = store::find(&s.machines(), &id).unwrap();
    let expected = custom.canonicalize().unwrap().join(format!("{id}.img"));
    assert_eq!(PathBuf::from(&machine.disk), expected);
    assert!(expected.is_file());
    assert!(!s.machines().join(&id).join("disk.img").exists());
    assert_eq!(
        machine.disk_folder.as_deref(),
        Some(custom.canonicalize().unwrap().to_string_lossy().as_ref())
    );
}
