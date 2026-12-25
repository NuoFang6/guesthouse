// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1

use super::*;

struct AlreadyRunningGuest {
    inner: Control,
    stops_at: Option<u64>,
    starts: usize,
}

impl AlreadyRunningGuest {
    fn new(says: Vec<(u64, String)>, stops_at: Option<u64>) -> Self {
        Self { inner: Control { says, ..Default::default() }, stops_at, starts: 0 }
    }
}

impl MachineControl for AlreadyRunningGuest {
    fn make_disc(&mut self, folder: &Path, label: &str, out: &Path) -> Result<(), String> {
        self.inner.make_disc(folder, label, out)
    }

    fn make_stick(&mut self, image: &Path, files: &[PathBuf]) -> Result<(), String> {
        self.inner.make_stick(image, files)
    }

    fn windows_language(&mut self, image: &Path) -> Result<Option<String>, String> {
        self.inner.windows_language(image)
    }

    fn windows_tools(&mut self, id: &str) -> Option<crate::guest_channel::health::Tools> {
        self.inner.windows_tools(id)
    }

    fn windows_helper(&mut self, id: &str) -> Result<u64, String> {
        self.inner.windows_helper(id)
    }

    fn windows_clipboard(&mut self, id: &str) -> bool {
        self.inner.windows_clipboard(id)
    }

    fn extract(&mut self, image: &Path, names: &[&str], folder: &Path) -> Result<(), String> {
        self.inner.extract(image, names, folder)
    }

    fn unpack_disk(&mut self, archive: &Path, name: &str, out: &Path) -> Result<(), String> {
        self.inner.unpack_disk(archive, name, out)
    }

    fn convert_disk(&mut self, image: &Path, out: &Path) -> Result<(), String> {
        self.inner.convert_disk(image, out)
    }

    fn start(&mut self, _id: &str) -> Result<(), String> {
        self.starts += 1;
        Err("must not start a second VM while already running".into())
    }

    fn machine_state(&mut self, _id: &str) -> (String, Option<String>) {
        if self.stops_at.is_some_and(|at| self.inner.now >= at) {
            ("off".into(), None)
        } else {
            ("running".into(), None)
        }
    }

    fn serial(&mut self, id: &str) -> String {
        self.inner.serial(id)
    }

    fn press_key(&mut self, id: &str, qcode: &str) -> Result<(), String> {
        self.inner.press_key(id, qcode)
    }

    fn disk_written(&mut self, id: &str) -> Option<u64> {
        self.inner.disk_written(id)
    }

    fn disc_read(&mut self, id: &str) -> Option<u64> {
        self.inner.disc_read(id)
    }

    fn now_ms(&mut self) -> u64 {
        self.inner.now_ms()
    }

    fn sleep_ms(&mut self, ms: u64) {
        self.inner.sleep_ms(ms);
    }
}

fn ubuntu_disk_machine(name: &str, sentinel: &[u8]) -> (World, PathBuf) {
    let world = World::new(name);
    let folder = world.machines.join("m");
    let disk = folder.join("disk.img");
    fs::write(&disk, sentinel).unwrap();
    fs::write(folder.join("answers.iso"), b"answers").unwrap();
    set_keys(&folder, &[("answer_disc", Some("answers.iso"))]).unwrap();
    (world, disk)
}

#[test]
fn non_express_install_system_rejoins_running_vm_without_truncating_disk() {
    let sentinel = b"existing-ubuntu-install-blocks";
    let (world, disk) = ubuntu_disk_machine("rejoin-running-ubuntu", sentinel);
    let mut control = AlreadyRunningGuest::new(vec![(5_000, ubuntu::FINISHED.into())], Some(10_000));
    let setup = world.setup(Guest::Ubuntu, false);
    let mut network = Network;
    let mut steps = RealSteps { setup, transport: &mut network, control: &mut control };
    let ended = steps.install_system(false, &mut |_| true).unwrap();

    assert_eq!(ended, Ended::Done);
    assert_eq!(control.starts, 0, "must not start a second VM while already running");
    assert_eq!(fs::read(&disk).unwrap(), sentinel, "disk.img must not be truncated");
    assert!(!world.machines.join("m").join("answers.iso").exists());
    let _ = fs::remove_dir_all(world.root);
}

#[test]
fn fresh_disk_refuses_to_truncate_while_machine_is_running() {
    let sentinel = b"live-vm-disk-must-stay-intact";
    let (world, disk) = ubuntu_disk_machine("fresh-disk-running", sentinel);
    let mut control = AlreadyRunningGuest::new(vec![], None);
    let setup = world.setup(Guest::Ubuntu, false);
    let mut network = Network;
    let mut steps = RealSteps { setup, transport: &mut network, control: &mut control };

    let err = steps.fresh_disk().unwrap_err();
    assert!(err.message.contains("running"), "unexpected error: {}", err.message);
    assert_eq!(fs::read(&disk).unwrap(), sentinel, "disk.img must not be truncated");
    let _ = fs::remove_dir_all(world.root);
}
