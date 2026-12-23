// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Boots the UEFI firmware that `windows/firmware/build.ps1` makes, up to a program of our own and to Linux.
//! `GUESTHOUSE_TEST_FIRMWARE` names the folder it wrote. Without that these tests are skipped.

use guesthouse_firmware_store::keys::{CERTIFICATE, GUESTHOUSE, SHA256, append};
use guesthouse_firmware_store::{
    BOOT_SERVICE, GLOBAL, Guid, NON_VOLATILE, RUNTIME, SECURITY_DATABASE, Store, Time, Variable, empty, guid,
};

use super::*;
use crate::devices::tpm_crb::sha256;

mod leftovers;
mod setup_screen;

const KEPT: u32 = NON_VOLATILE | BOOT_SERVICE | RUNTIME;
/// EDK2's `gEfiSecureBootEnableDisableGuid`.
const ENABLE: Guid = guid(0xf0a3_0bc7, 0xaf08, 0x4556, [0x99, 0xc4, 0x00, 0x10, 0x09, 0xc9, 0x3a, 0x44]);

pub(super) fn built(name: &str) -> Option<PathBuf> {
    if WhpPartition::available().is_err() {
        skipped("no hypervisor");
        return None;
    }
    let Some(folder) = std::env::var_os("GUESTHOUSE_TEST_FIRMWARE") else {
        skipped("GUESTHOUSE_TEST_FIRMWARE doesn't name a built firmware");
        return None;
    };
    let file = Path::new(&folder).join(name);
    assert!(file.is_file(), "there is no {}", file.display());
    Some(file)
}

fn utf16(text: &str) -> Vec<u8> {
    text.encode_utf16().chain([0]).flat_map(u16::to_le_bytes).collect()
}

/// A program for the firmware, in machine code.
#[derive(Default)]
struct EfiProgram {
    code: Vec<u8>,
    data: Vec<u8>,
}

impl EfiProgram {
    /// Where the code and the data are, in the file as in memory.
    const CODE: usize = 0x1000;
    const DATA: usize = 0x2000;
    const END: usize = 0x3000;
    /// `SetVariable`, `GetVariable` and `ResetSystem` in the table of runtime services.
    const GET: u8 = 72;
    const SET: u8 = 88;
    const RESET: u8 = 104;

    fn new() -> Self {
        let mut program = Self::default();
        program.code.extend([0x4c, 0x8b, 0x62, 0x58]); // mov r12, [rdx + 0x58], the runtime services
        program.code.extend([0x48, 0x83, 0xec, 0x48]); // sub rsp, 0x48
        program
    }

    fn put(&mut self, bytes: &[u8]) -> usize {
        self.data.resize(self.data.len().next_multiple_of(8), 0);
        let at = self.data.len();
        self.data.extend(bytes);
        at
    }

    /// An instruction that ends with the distance to something in the data, and `after` behind that.
    fn about(&mut self, instruction: &[u8], data: usize, after: &[u8]) {
        self.code.extend(instruction);
        let next = Self::CODE + self.code.len() + 4 + after.len();
        self.code.extend(((Self::DATA + data - next) as u32).to_le_bytes());
        self.code.extend(after);
    }

    /// Write the character in `al` to the serial port.
    fn write(&mut self) {
        self.code.extend([0xba]); // mov edx
        self.code.extend(u32::from(PORT_COM1_BASE).to_le_bytes());
        self.code.push(0xee); // out dx, al
    }

    fn say(&mut self, text: &str) {
        for byte in text.bytes() {
            self.code.extend([0xb0, byte]); // mov al
            self.write();
        }
    }

    /// Say the byte at `data` as a digit.
    fn say_digit(&mut self, data: usize) {
        self.about(&[0x8a, 0x05], data, &[]); // mov al, [data]
        self.code.extend([0x04, b'0']); // add al
        self.write();
    }

    /// Call `SetVariable` or `GetVariable`, whose third argument differs, and say the low byte of the result, from
    /// `A` for 0.
    fn variable(&mut self, service: u8, name: &str, vendor: Guid, third: u32, size: u32, data: usize) {
        let (name, vendor) = (self.put(&utf16(name)), self.put(&vendor));
        self.about(&[0x48, 0x8d, 0x05], data, &[]); // lea rax, [data]
        self.code.extend([0x48, 0x89, 0x44, 0x24, 0x20]); // mov [rsp + 0x20], rax
        self.about(&[0x48, 0x8d, 0x0d], name, &[]); // lea rcx
        self.about(&[0x48, 0x8d, 0x15], vendor, &[]); // lea rdx
        self.code.extend([0x41, 0xb8]); // mov r8d
        self.code.extend(third.to_le_bytes());
        if service == Self::GET {
            let size = self.put(&u64::from(size).to_le_bytes());
            self.about(&[0x4c, 0x8d, 0x0d], size, &[]); // lea r9
        } else {
            self.code.extend([0x41, 0xb9]); // mov r9d
            self.code.extend(size.to_le_bytes());
        }
        self.code.extend([0x41, 0xff, 0x54, 0x24, service]); // call [r12 + service]
        self.code.extend([0x04, b'A']); // add al
        self.write();
    }

    /// Restart, or turn the machine off if the byte at `data` is `last`.
    fn reset_until(&mut self, data: usize, last: u8) {
        self.code.extend([0x31, 0xc9]); // xor ecx, ecx
        self.about(&[0x80, 0x3d], data, &[last]); // cmp byte [data], last
        self.code.extend([0x75, 0x05, 0xb9, 2, 0, 0, 0]); // jne over: mov ecx, 2
        self.code.extend([0x31, 0xd2, 0x45, 0x31, 0xc0, 0x45, 0x31, 0xc9]); // no status and no data
        self.code.extend([0x41, 0xff, 0x54, 0x24, Self::RESET, 0xf4, 0xeb, 0xfd]);
    }

    /// The program as a file, as the PE format has it.
    fn file(self) -> Vec<u8> {
        let numbers = |list: &[u32]| list.iter().flat_map(|n| n.to_le_bytes()).collect::<Vec<u8>>();
        let mut file = b"MZ".to_vec();
        file.resize(0x3c, 0);
        file.extend(numbers(&[0x40]));
        file.extend(b"PE\0\0");
        file.extend([0x64, 0x86, 2, 0]); // For x86-64, with two sections.
        file.extend(numbers(&[0, 0, 0]));
        file.extend([240, 0, 0x22, 0]);
        file.extend([0x0b, 0x02, 0, 0]);
        file.extend(numbers(&[0x1000, 0x1000, 0, Self::CODE as u32, Self::CODE as u32]));
        file.extend(0x1_0000_0000u64.to_le_bytes());
        file.extend(numbers(&[0x1000, 0x1000, 0, 0, 0, 0, Self::END as u32, 0x1000]));
        file.extend(numbers(&[0, 10])); // No checksum, and a UEFI application.
        file.extend([0; 32]);
        file.extend(numbers(&[0, 16]));
        file.extend([0; 128]);
        for (name, at, kind) in
            [(b".text\0\0\0", Self::CODE, 0x6000_0020), (b".data\0\0\0", Self::DATA, 0xc000_0040)]
        {
            file.extend(name);
            file.extend(numbers(&[0x1000, at as u32, 0x1000, at as u32, 0, 0, 0, kind]));
        }
        assert!(self.code.len() <= 0x1000 && self.data.len() <= 0x1000);
        file.resize(Self::CODE, 0);
        file.extend(self.code);
        file.resize(Self::DATA, 0);
        file.extend(self.data);
        file.resize(Self::END, 0);
        file
    }
}

/// What Secure Boot compares: the hash of a program without its checksum and the place of its signature. Only
/// for programs of [`EfiProgram`] and others that have nothing behind their sections.
pub(super) fn hash(program: &[u8]) -> [u8; 32] {
    let header = u32::from_le_bytes(program[0x3c..0x40].try_into().unwrap()) as usize + 24;
    let (checksum, signature) = (header + 64, header + 144);
    let parts = [&program[..checksum], &program[checksum + 4..signature], &program[signature + 8..]];
    sha256(&parts.concat())
}

/// A FAT16 disk with these files. The folders in their names are made, and names are of eight and three
/// letters.
pub(super) fn fat(files: &[(&str, &[u8])]) -> Vec<u8> {
    const SECTOR: usize = 512;
    const PER_CLUSTER: usize = 8;
    const CLUSTER: usize = PER_CLUSTER * SECTOR;
    const CLUSTERS: usize = 12_000;
    const FAT_SECTORS: usize = (CLUSTERS + 2) * 2 / SECTOR + 1;
    const ROOT_SECTORS: usize = 32;
    const DATA: usize = (1 + FAT_SECTORS + ROOT_SECTORS) * SECTOR;
    let total = DATA / SECTOR + CLUSTERS * PER_CLUSTER;
    let mut disk = vec![0; total * SECTOR];
    disk[..11].copy_from_slice(b"\xeb\x3c\x90MSDOS5.0");
    disk[11..26].copy_from_slice(&[
        0,
        2,
        PER_CLUSTER as u8,
        1,
        0,
        1,
        0,
        2,
        0,
        0,
        0xf8,
        FAT_SECTORS as u8,
        0,
        63,
        0,
    ]);
    disk[26] = 16;
    disk[32..36].copy_from_slice(&(total as u32).to_le_bytes());
    disk[36..39].copy_from_slice(&[0x80, 0, 0x29]);
    disk[43..62].copy_from_slice(b"GUESTHOUSE FAT16   ");
    disk[510..512].copy_from_slice(&[0x55, 0xaa]);
    disk[SECTOR..SECTOR + 4].copy_from_slice(&[0xf8, 0xff, 0xff, 0xff]);
    let mut free = 2;
    // Gives clusters one after the other, and says where they are.
    let mut give = |disk: &mut Vec<u8>, bytes: usize| {
        let (first, count) = (free, bytes.div_ceil(CLUSTER).max(1));
        free += count;
        assert!(free <= CLUSTERS);
        for cluster in first..free {
            let next = if cluster + 1 == free { 0xffff } else { cluster as u16 + 1 };
            disk[SECTOR + 2 * cluster..][..2].copy_from_slice(&next.to_le_bytes());
        }
        (first, DATA + (first - 2) * CLUSTER)
    };
    let entry = |name: &str, folder: bool, cluster: usize, size: usize| {
        let (base, extension) = name.split_once('.').filter(|_| !name.starts_with('.')).unwrap_or((name, ""));
        let mut entry = format!("{base:8}{extension:3}").into_bytes();
        entry.push(if folder { 0x10 } else { 0x20 });
        entry.resize(26, 0);
        entry.extend((cluster as u16).to_le_bytes());
        entry.extend((size as u32).to_le_bytes());
        entry
    };
    let add = |disk: &mut Vec<u8>, folder: usize, entry: Vec<u8>| {
        let at = (folder..).step_by(32).find(|&at| disk[at] == 0).unwrap();
        disk[at..at + 32].copy_from_slice(&entry);
    };
    let root = (1 + FAT_SECTORS) * SECTOR;
    let mut folders = vec![(String::new(), 0, root)];
    for (path, contents) in files {
        let mut parts: Vec<_> = path.split('/').collect();
        let name = parts.pop().unwrap();
        let (mut path, mut above, mut into) = (String::new(), 0, root);
        for part in parts {
            path = format!("{path}/{part}");
            if let Some((_, cluster, at)) = folders.iter().find(|(there, ..)| *there == path) {
                (above, into) = (*cluster, *at);
                continue;
            }
            let (cluster, at) = give(&mut disk, 0);
            add(&mut disk, into, entry(part, true, cluster, 0));
            add(&mut disk, at, entry(".", true, cluster, 0));
            add(&mut disk, at, entry("..", true, above, 0));
            folders.push((path.clone(), cluster, at));
            (above, into) = (cluster, at);
        }
        let (cluster, at) = give(&mut disk, contents.len());
        disk[at..at + contents.len()].copy_from_slice(contents);
        add(&mut disk, into, entry(name, false, cluster, contents.len()));
    }
    disk
}

/// The variables of the store at `path`, with `change` made to them, in a new one.
pub(super) fn changed(path: &Path, change: impl FnOnce(&mut Vec<Variable>)) -> Vec<u8> {
    let mut variables = Store::open(std::fs::read(path).unwrap()).unwrap().variables().unwrap();
    change(&mut variables);
    let mut store = Store::open(empty(0x8_4000, 0x4_0000)).unwrap();
    variables.iter().for_each(|variable| store.add(variable).unwrap());
    store.into_file()
}

/// Let programs with these hashes start.
pub(super) fn allow(variables: &mut [Variable], hashes: &[[u8; 32]]) {
    let db = variables.iter_mut().find(|variable| variable.name == "db").unwrap();
    for hash in hashes {
        let sizes = [28 + 48, 0, 48].map(u32::to_le_bytes).concat();
        let list = [&SHA256[..], &sizes, &GUESTHOUSE, hash].concat();
        db.data = append(&db.data, &list).unwrap();
    }
}

/// What the firmware says when it has tried everything.
const NOTHING: &str = "No bootable option or device was found";

struct Setup {
    folder: tempfile::TempDir,
    cfg: MachineConfig,
}

impl Setup {
    fn new(code: PathBuf, variables: &[u8], disk: &[u8], controller: DiskController) -> Self {
        let folder = tempfile::tempdir().unwrap();
        let file = |name: &str| folder.path().join(name);
        std::fs::write(file("vars.fd"), variables).unwrap();
        let cfg = MachineConfig {
            cpus: 2,
            memory_mb: 512,
            code_path: code,
            uefi_vars: Some(file("vars.fd")),
            disks: vec![super::disk(&file("disk.img"), disk, controller)],
            disk_cow: DiskCowMode::Off,
            console_log: Some(file("console.log")),
            tpm_builtin: true,
            ..MachineConfig::default()
        };
        Self { folder, cfg }
    }

    /// Run it to its end, or until the firmware finds nothing to start, but no longer than [`LIMIT`]. Returns what
    /// came over the serial port since its start.
    fn run(&self) -> (ExitReason, String) {
        let console = self.folder.path().join("console.log");
        let machine = WindowsMachine::new(&self.cfg).unwrap();
        end_after(&machine, LIMIT);
        let (over, stop) = (std::sync::atomic::AtomicBool::new(false), machine.vcpus.remote());
        let end = std::thread::scope(|scope| {
            scope.spawn(|| {
                while !over.load(std::sync::atomic::Ordering::Relaxed) {
                    if String::from_utf8_lossy(&std::fs::read(&console).unwrap_or_default()).contains(NOTHING)
                    {
                        stop.request_shutdown(ExitReason::Fatal(NOTHING.into()));
                    }
                    std::thread::sleep(Duration::from_millis(50));
                }
            });
            let end = machine.run();
            over.store(true, std::sync::atomic::Ordering::Relaxed);
            end
        });
        drop(machine);
        let log = String::from_utf8_lossy(&std::fs::read(&console).unwrap()).into_owned();
        if let Some(keep) = std::env::var_os("GUESTHOUSE_TEST_CONSOLE") {
            std::fs::write(keep, &log).unwrap();
        }
        (end, log)
    }

    fn variables(&self) -> Vec<Variable> {
        let bytes = std::fs::read(self.folder.path().join("vars.fd")).unwrap();
        Store::open(bytes).unwrap().variables().unwrap()
    }
}

/// Counts its starts in a variable, and turns the machine off at the third and the sixth. Then it tries what
/// it must not be able to do.
fn counter(off_at: u8) -> Vec<u8> {
    let mut program = EfiProgram::new();
    let (count, secure, zero) = (program.put(&[0]), program.put(&[0]), program.put(&[0; 64]));
    program.say("<");
    program.variable(EfiProgram::GET, "Count", GUESTHOUSE, 0, 1, count);
    program.about(&[0xfe, 0x05], count, &[]); // inc byte [count]
    program.variable(EfiProgram::SET, "Count", GUESTHOUSE, KEPT, 1, count);
    program.say_digit(count);
    program.say(" ");
    program.variable(EfiProgram::GET, "SecureBoot", GLOBAL, 0, 1, secure);
    program.say_digit(secure);
    program.say(" ");
    program.variable(EfiProgram::SET, "SecureBootEnable", ENABLE, NON_VOLATILE | BOOT_SERVICE, 1, zero);
    program.variable(EfiProgram::SET, "PK", GLOBAL, 0x27, 0, zero);
    program.variable(EfiProgram::SET, "db", SECURITY_DATABASE, 0x27, 64, zero);
    program.say(">");
    program.reset_until(count, off_at);
    program.file()
}

pub(super) const PROGRAM: &str = "EFI/BOOT/BOOTX64.EFI";
/// Long enough for a PC that is busy with other things.
const LIMIT: Duration = Duration::from_secs(120);

/// What the program said at each start.
fn said(log: &str) -> Vec<&str> {
    log.split('<').skip(1).filter_map(|rest| Some(rest.split_once('>')?.0)).collect()
}

#[test]
fn a_variable_is_there_after_a_reset_and_for_the_next_process() {
    let (Some(code), Some(vars)) = (built("OVMF_CODE.fd"), built("OVMF_VARS.fd")) else { return };
    let _turn = one_at_a_time();
    // One after the other, as each kind of disk has a driver of its own in the firmware.
    for controller in [DiskController::Nvme, DiskController::Virtio, DiskController::Sata] {
        let vars = std::fs::read(&vars).unwrap();
        let machine = Setup::new(code.clone(), &vars, &fat(&[(PROGRAM, &counter(3))]), controller);
        let (end, log) = machine.run();
        assert_eq!(end, ExitReason::PowerOff, "{log}");
        // There is no "Count" at first, and no Secure Boot without keys. O is "not found", I "write protected"
        // and C "invalid parameter" or, for the keys, a change that is none.
        let starts = said(&log);
        assert_eq!(starts.len(), 3, "{log}");
        assert!(starts[0].starts_with("OA1 A0 I"), "{starts:?}");
        assert!(starts[2].starts_with("AA3 A0 I"), "{starts:?}");
        let count = machine.variables().into_iter().find(|variable| variable.name == "Count").unwrap();
        assert_eq!((count.vendor, count.attributes, count.data), (GUESTHOUSE, KEPT, vec![3]));
        // A new machine from the same files, whose program goes on to six.
        std::fs::write(machine.folder.path().join("disk.img"), fat(&[(PROGRAM, &counter(6))])).unwrap();
        let (end, log) = machine.run();
        assert_eq!((end, said(&log).len()), (ExitReason::PowerOff, 3), "{log}");
        assert!(said(&log)[0].starts_with("AA4 A0 I"), "{log}");
    }
}

#[test]
fn secure_boot_starts_only_what_its_keys_allow() {
    let (Some(code), Some(vars)) = (built("OVMF_CODE.fd"), built("OVMF_VARS.secboot.fd")) else { return };
    let _turn = one_at_a_time();
    let program = counter(3);
    let keys = std::fs::read(&vars).unwrap();
    let machine = Setup::new(code.clone(), &keys, &fat(&[(PROGRAM, &program)]), DiskController::Nvme);
    let (end, log) = machine.run();
    assert_eq!(end, ExitReason::Fatal(NOTHING.into()), "{log}");
    assert_eq!(said(&log), [""; 0], "{log}");
    assert!(log.contains("Access Denied") || log.contains("Security Violation"), "{log}");

    // The same program with its hash among what is allowed, and one of another program.
    for (hash, starts) in [(hash(&program), true), (hash(&counter(4)), false)] {
        let vars = changed(&vars, |variables| allow(variables, &[hash]));
        let machine = Setup::new(code.clone(), &vars, &fat(&[(PROGRAM, &program)]), DiskController::Nvme);
        let (end, log) = machine.run();
        if !starts {
            assert_eq!(end, ExitReason::Fatal(NOTHING.into()), "{log}");
            assert_eq!(said(&log), [""; 0], "{log}");
            continue;
        }
        assert_eq!(end, ExitReason::PowerOff, "{log}");
        // It can't turn Secure Boot off, take the platform key out or allow another program. [ is "security
        // violation".
        assert_eq!(said(&log), ["OA1 A1 I[[", "AA2 A1 I[[", "AA3 A1 I[["], "{log}");
        let (before, after) = (Store::open(vars).unwrap().variables().unwrap(), machine.variables());
        for name in ["PK", "KEK", "db"] {
            let find = |all: &[Variable]| all.iter().find(|variable| variable.name == name).cloned().unwrap();
            assert!(find(&before) == find(&after), "{name}");
        }
        assert!(after.iter().all(|variable| variable.name != "PK" || variable.data[..16] == CERTIFICATE));
    }
}

/// The host's word counts for the firmware as well: whatever is on the disk starts then, but the keys are as safe.
#[test]
fn the_host_turns_secure_boot_off() {
    let (Some(code), Some(vars)) = (built("OVMF_CODE.fd"), built("OVMF_VARS.secboot.fd")) else { return };
    let _turn = one_at_a_time();
    let vars = std::fs::read(vars).unwrap();
    let mut machine = Setup::new(code, &vars, &fat(&[(PROGRAM, &counter(2))]), DiskController::Nvme);
    machine.cfg.secure_boot.on = false;
    let (end, log) = machine.run();
    assert_eq!(end, ExitReason::PowerOff, "{log}");
    // Off is what `SecureBootEnable` says already.
    assert_eq!(said(&log), ["OA1 A0 A[[", "AA2 A0 A[["], "{log}");
}

/// Adds the entry that starts `\EFI\BOOT\BOOTX64.EFI` with this command line.
pub(super) fn boot_entry(variables: &mut Vec<Variable>, command_line: &str) {
    let path = utf16(r"\EFI\BOOT\BOOTX64.EFI");
    let node = [&[4, 4], &(path.len() as u16 + 4).to_le_bytes()[..], &path, &[0x7f, 0xff, 4, 0]].concat();
    let entry = [
        &1u32.to_le_bytes()[..],
        &(node.len() as u16).to_le_bytes(),
        &utf16("Linux"),
        &node,
        &utf16(command_line),
    ];
    for (name, data) in [("Boot0000", entry.concat()), ("BootOrder", vec![0, 0]), ("Timeout", vec![0, 0])] {
        let time = Time::default();
        variables.push(Variable { vendor: GLOBAL, name: name.into(), attributes: KEPT, time, data });
    }
}

/// Mounts the firmware's variables, writes one, tries to add a program that starts before the system, and
/// turns the machine off. Linux guards a variable it doesn't know, so one that is `there` is freed first.
fn write_a_variable(value: &str, there: bool) -> Vec<u8> {
    const WRITE: u32 = 1;
    const OPEN: u32 = 2;
    const IOCTL: u32 = 16;
    const SET_FLAGS: u64 = 0x4008_6602;
    const MKDIR: u32 = 83;
    const MOUNT: u32 = 165;
    const REBOOT: u32 = 169;
    const WRITE_NEW: u64 = 0o101;
    let mut program = Program::default();
    let (kind, folder) = (program.text("efivarfs"), program.text("/vars"));
    let greeting = program.text(GREETING);
    program.call(MKDIR, &[folder, 0o755]);
    program.call(MOUNT, &[kind, folder, kind, 0, 0]);
    let ours = "/vars/FromLinux-32d2ca51-0bbf-4759-8e5c-39c560359687";
    // 0 to 2 are the console.
    let mut next = 3;
    if there {
        let (name, no_flags) = (program.text(ours), program.text("\0\0\0\0"));
        program.call(OPEN, &[name, 0]);
        program.call(IOCTL, &[next, SET_FLAGS, no_flags]);
        next += 1;
    }
    for (fd, name) in [(next, ours), (next + 1, "/vars/SysPrep0000-8be4df61-93ca-11d2-aa0d-00e098032b8c")] {
        let (name, data) = (program.text(name), program.text(&format!("\x07\0\0\0{value}")));
        program.call(OPEN, &[name, WRITE_NEW, 0o644]);
        program.call(WRITE, &[fd, data, 4 + value.len() as u64]);
    }
    program.call(WRITE, &[1, greeting, GREETING.len() as u64]);
    program.call(REBOOT, &[0xfee1_dead, 672_274_793, POWER_OFF]);
    program.elf()
}

#[test]
fn linux_starts_with_secure_boot_and_changes_only_its_own_variables() {
    let (Some(code), Some(vars)) = (built("OVMF_CODE.fd"), built("OVMF_VARS.secboot.fd")) else { return };
    let Some(kernel) = kernel() else {
        skipped("no kernel to boot");
        return;
    };
    let kernel = std::fs::read(kernel).unwrap();
    let vars = changed(&vars, |variables| {
        allow(variables, &[hash(&kernel)]);
        boot_entry(variables, r"initrd=\INITRD console=ttyS0 panic=-1");
    });
    let _turn = one_at_a_time();
    let disk = |value, there| {
        let first = initrd(write_a_variable(value, there));
        fat(&[(PROGRAM, &kernel), ("INITRD", &first)])
    };
    let machine = Setup::new(code, &vars, &disk("one", false), DiskController::Nvme);
    for (value, there) in [("one", false), ("two", true)] {
        std::fs::write(machine.folder.path().join("disk.img"), disk(value, there)).unwrap();
        let (end, log) = machine.run();
        assert_eq!(end, ExitReason::PowerOff, "{log}");
        assert!(log.contains(GREETING.trim_end()), "{log}");
        assert!(log.contains("Secure boot enabled"), "{log}");
        assert!(log.contains("Brought up 1 node, 2 CPUs"), "{log}");
        let variables = machine.variables();
        let ours = variables.iter().find(|variable| variable.name == "FromLinux").expect(&log);
        assert_eq!((ours.vendor, ours.attributes, &ours.data[..]), (GUESTHOUSE, KEPT, value.as_bytes()));
        assert!(variables.iter().all(|variable| variable.name != "SysPrep0000"));
    }
}
