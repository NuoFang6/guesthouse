// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Boots a real Linux kernel, the one that comes with WSL, up to programs of our own that copy one disk to
//! another, and restart or power off. A PC without WSL skips it. Another kernel can be given in `GUESTHOUSE_TEST_KERNEL`.

use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use super::tests::one_at_a_time;
use super::*;
use crate::arch::x86_64::*;
use crate::error::VmmError;
use crate::hypervisor::IrqChip;
use crate::mem::GuestMemory;
use crate::mmio::MmioRouter;
use crate::pci::{NvmePci, NvmePciConfig, PciBdf, PciBus};
use crate::pio::PioRouter;
use crate::psci::ExitReason;
use crate::storage::open_raw_backend;
use crate::virtio::{BlockBackend, BlockFlushMode, VirtioBlkDevice, VirtioPciDevice};

const RAM: usize = 512 << 20;
const DISK: usize = 16 << 20;
const GREETING: &str = "guesthouse: the first program runs\n";

fn kernel() -> Option<Vec<u8>> {
    let path = std::env::var_os("GUESTHOUSE_TEST_KERNEL").map(PathBuf::from).or_else(|| {
        Some(PathBuf::from(std::env::var_os("ProgramFiles")?).join("WSL").join("tools").join("kernel"))
    })?;
    std::fs::read(path).ok()
}

/// A static program for the guest: a list of system calls, and the texts they name.
#[derive(Default)]
struct Program {
    code: Vec<u8>,
    texts: Vec<u8>,
}

impl Program {
    const BASE: u64 = 0x40_0000;
    const HEADERS: u64 = 64 + 56;
    /// Where the texts begin in the file.
    const TEXTS: u64 = 0x1000;

    /// The address of a text, ended by a zero.
    fn text(&mut self, text: &str) -> u64 {
        let at = Self::BASE + Self::TEXTS + self.texts.len() as u64;
        self.texts.extend_from_slice(text.as_bytes());
        self.texts.push(0);
        at
    }

    fn call(&mut self, number: u32, arguments: &[u64]) {
        // mov into rdi, rsi, rdx, r10 and r8
        const INTO: [[u8; 2]; 5] = [[0x48, 0xbf], [0x48, 0xbe], [0x48, 0xba], [0x49, 0xba], [0x49, 0xb8]];
        for (into, argument) in INTO.iter().zip(arguments) {
            self.code.extend_from_slice(into);
            self.code.extend_from_slice(&argument.to_le_bytes());
        }
        self.code.push(0xb8); // mov eax
        self.code.extend_from_slice(&number.to_le_bytes());
        self.code.extend_from_slice(&[0x0f, 0x05]); // syscall
    }

    fn elf(self) -> Vec<u8> {
        let size = Self::TEXTS + self.texts.len() as u64;
        let mut elf = b"\x7fELF\x02\x01\x01\0\0\0\0\0\0\0\0\0".to_vec();
        elf.extend([2u16, 62].iter().flat_map(|n| n.to_le_bytes())); // A program, for x86-64.
        elf.extend(1u32.to_le_bytes());
        elf.extend([Self::BASE + Self::HEADERS, 64, 0].iter().flat_map(|n| n.to_le_bytes()));
        elf.extend(0u32.to_le_bytes());
        elf.extend([64u16, 56, 1, 0, 0, 0].iter().flat_map(|n| n.to_le_bytes()));
        elf.extend([1u32, 5].iter().flat_map(|n| n.to_le_bytes())); // Loaded, readable and executable.
        elf.extend([0, Self::BASE, Self::BASE, size, size, 0x1000].iter().flat_map(|n| n.to_le_bytes()));
        elf.extend(self.code);
        assert!(elf.len() as u64 <= Self::TEXTS);
        elf.resize(Self::TEXTS as usize, 0);
        elf.extend(self.texts);
        elf
    }
}

const POWER_OFF: u64 = 0x4321_fedc;
const RESTART: u64 = 0x0123_4567;

/// Copies `part` of the virtio disk to the NVMe disk, writes [`GREETING`] and turns the machine off or restarts
/// it.
fn copy_and(part: Range<usize>, then: u64) -> Vec<u8> {
    const WRITE: u32 = 1;
    const OPEN: u32 = 2;
    const SEEK: u32 = 8;
    const SENDFILE: u32 = 40;
    const FSYNC: u32 = 74;
    const MOUNT: u32 = 165;
    const REBOOT: u32 = 169;
    const READ_WRITE: u64 = 2;
    // 0 to 2 are the console.
    const FROM: u64 = 3;
    const TO: u64 = 4;
    let mut program = Program::default();
    let (devices, folder) = (program.text("devtmpfs"), program.text("/dev"));
    let (from, to) = (program.text("/dev/vda"), program.text("/dev/nvme0n1"));
    let greeting = program.text(GREETING);
    program.call(MOUNT, &[devices, folder, devices, 0, 0]);
    program.call(OPEN, &[from, 0]);
    program.call(OPEN, &[to, READ_WRITE]);
    program.call(SEEK, &[FROM, part.start as u64, 0]);
    program.call(SEEK, &[TO, part.start as u64, 0]);
    program.call(SENDFILE, &[TO, FROM, 0, part.len() as u64]);
    program.call(FSYNC, &[TO]);
    program.call(WRITE, &[1, greeting, GREETING.len() as u64]);
    program.call(REBOOT, &[0xfee1_dead, 672_274_793, then]);
    program.elf()
}

/// Every eight bytes of it differ.
fn disk_contents() -> Vec<u8> {
    (0..DISK as u64 / 8).flat_map(|n| (n + 1).wrapping_mul(0x9e37_79b9_7f4a_7c15).to_le_bytes()).collect()
}

fn disk(path: &Path, contents: &[u8]) -> Arc<dyn BlockBackend> {
    std::fs::write(path, contents).unwrap();
    open_raw_backend(path, "disk".into(), BlockFlushMode::Full, false, false).unwrap().0
}

/// An initial file system with `/init` in it.
fn initrd(program: Vec<u8>) -> Vec<u8> {
    let mut archive = Vec::new();
    for (name, mode, data) in [("init", 0o100_755, program), ("TRAILER!!!", 0, Vec::new())] {
        let fields = [1, mode, 0, 0, 1, 0, data.len(), 0, 0, 0, 0, name.len() + 1, 0];
        archive.extend_from_slice(b"070701");
        archive.extend(fields.iter().flat_map(|field| format!("{field:08x}").into_bytes()));
        archive.extend_from_slice(name.as_bytes());
        archive.push(0);
        archive.resize(archive.len().next_multiple_of(4), 0);
        archive.extend(data);
        archive.resize(archive.len().next_multiple_of(4), 0);
    }
    archive
}

/// Boot the kernel once for each of `programs`: all but the last have to restart the machine, and the last
/// one has to turn it off. `meanwhile` runs once the first has started, and gets the
/// file with the console. Returns what the guest wrote to its
/// console and how long it took from its start to its end, or `None` where there is nothing to boot or to run it.
fn run(programs: &[Vec<u8>], meanwhile: impl FnOnce(&WhpVcpuManager, &Path)) -> Option<(String, Duration)> {
    let (Ok(()), Some(kernel)) = (WhpPartition::available(), kernel()) else {
        eprintln!("skipped: no hypervisor, or no kernel to boot");
        return None;
    };
    let _turn = one_at_a_time();
    let folder = tempfile::tempdir().unwrap();
    let console = folder.path().join("console.log");
    let partition = Arc::new(WhpPartition::new(2).unwrap());
    let mem = Arc::new(GuestMemory::new_shm(0, RAM).unwrap());
    let (mmio64_base, mmio64_size) = x86_pcie_mmio64_window(X86_HIGH_RAM_BASE);
    let acpi = X86AcpiConfig {
        num_cpus: 2,
        low_ram_size: RAM as u64,
        high_ram_size: 0,
        tpm_enabled: false,
        smm_enabled: false,
        pci_mmio64_base: mmio64_base,
        pci_mmio64_size: mmio64_size,
        vmbus: None,
    };
    let load = |program: &[u8]| {
        let cmdline = "console=ttyS0 earlyprintk=serial,ttyS0 panic=-1";
        let initrd = initrd(program.to_vec());
        load_direct_linux_bzimage_with_acpi(&mem, &kernel, Some(&initrd), cmdline, &acpi).unwrap()
    };
    let entry = Arc::new(Mutex::new(load(&programs[0])));
    let mapper = WhpStage2Mapper::new(Arc::clone(&partition));
    mapper.map_guest_memory(&mem).unwrap();

    let irq = Arc::new(WhpIrqChip::new(Arc::clone(&partition)));
    let line = Arc::clone(&irq) as Arc<dyn IrqChip>;
    let remote = Arc::new(OnceLock::<WhpVcpuRemote>::new());
    let (off, again) = (Arc::clone(&remote), Arc::clone(&remote));
    let on_poweroff = Arc::new(move || off.get().unwrap().request_shutdown(ExitReason::PowerOff));
    let on_reset = Arc::new(move || again.get().unwrap().request_reset(WhpResetCause::GuestPort));
    let pci = PciBus::new_with_windows(X86_PCIE_MMIO32_BASE, X86_PCIE_MMIO32_SIZE, mmio64_base, mmio64_size);
    pci.add_device(Arc::new(Q35HostBridge::new())).unwrap();
    pci.add_device(Arc::new(Ich9LpcBridge::new())).unwrap();
    let (from, to) = (folder.path().join("from.img"), folder.path().join("to.img"));
    let blk = Arc::new(VirtioBlkDevice::new(disk(&from, &disk_contents()), 2));
    let at = PciBdf::new(0, 2, 0);
    let transport = VirtioPciDevice::new(at, blk.clone(), Arc::clone(&mem), Arc::clone(&line));
    pci.add_device(Arc::new(transport)).unwrap();
    let cfg =
        NvmePciConfig { bdf: PciBdf::new(0, 3, 0), intx_intid: GSI_PCIE_INTA + 3, ..Default::default() };
    let nvme = NvmePci::new(cfg, disk(&to, &vec![0; DISK]), Arc::clone(&mem), Arc::clone(&line));
    let nvme = Arc::new(nvme);
    pci.add_device(nvme.clone()).unwrap();
    let pci = Arc::new(pci);
    let mut mmio = MmioRouter::builder();
    mmio.register(X86_PCIE_ECAM_BASE, X86_PCIE_ECAM_SIZE, pci.ecam_device())
        .register(X86_PCIE_MMIO32_BASE, X86_PCIE_MMIO32_SIZE, pci.mmio32_device())
        .register(mmio64_base, mmio64_size, pci.mmio64_device())
        .register(X86_ACPI_GED_BASE, X86_ACPI_GED_SIZE, Arc::new(x86_acpi_ged(Arc::clone(&line))))
        .register(X86_IOAPIC_BASE, 0x1000, irq.io_apic());
    let mmio = Arc::new(mmio.build().unwrap());
    let com1 = Arc::new(Com1Serial::new(Arc::clone(&line), Some(&console)).unwrap());
    let speaker = Arc::new(PitSpeakerPort::new());
    let clock = Arc::new(WhpClock::new(Arc::clone(&partition)));
    let mut pio = PioRouter::builder();
    pio.register(PORT_PIT_BASE, 4, Arc::new(speaker.pit_device()))
        .register(PORT_SPEAKER, 1, speaker)
        .register(PORT_CMOS_BASE, 2, Arc::new(CmosRtc::new(RAM as u64, 0, 2)))
        .register(PORT_COM1_BASE, 8, com1.clone())
        .register(PORT_PM_BASE, 64, Arc::new(Ich9PmDevice::new(line, on_poweroff).with_clock(clock)))
        .register(PORT_PCI_CFG_BASE, 8, Arc::new(PciLegacyConfigPio::new(Arc::clone(&pci), on_reset)));
    let pio = Arc::new(pio.build().unwrap());

    let start = Arc::clone(&entry);
    let cpus = WhpVcpuManager::new(
        partition,
        irq,
        Arc::clone(&mem),
        Arc::clone(&pio),
        Arc::clone(&mmio),
        Box::new(
            move |index, partition| {
                if index == 0 { enter_linux(partition, &start.lock().unwrap()) } else { Ok(()) }
            },
        ),
    )
    .unwrap();
    let _ = remote.set(cpus.remote());
    // A kernel that hangs must fail the test, not hang it.
    let late = cpus.remote();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_secs(90));
        late.request_shutdown(ExitReason::Fatal("the kernel took too long".into()));
    });
    let started = Instant::now();
    cpus.start();
    meanwhile(&cpus, &console);
    let mut restarts = 0;
    while cpus.wait_for_reset().is_some() {
        restarts += 1;
        let Some(program) = programs.get(restarts) else {
            cpus.request_shutdown(ExitReason::Reset);
            break;
        };
        let devices = || {
            pci.reset_all();
            pio.reset_all();
            mmio.reset_all();
            pci.wait_quiet(Duration::from_secs(10)).map_err(VmmError::hypervisor)?;
            *entry.lock().unwrap() = load(program);
            Ok(())
        };
        cpus.perform_reset(Duration::from_secs(30), devices).unwrap();
    }
    let end = cpus.wait();
    let took = started.elapsed();
    com1.flush();
    let log = String::from_utf8_lossy(&std::fs::read(&console).unwrap()).into_owned();
    if let Some(keep) = std::env::var_os("GUESTHOUSE_TEST_CONSOLE") {
        std::fs::write(keep, &log).unwrap();
    }
    assert_eq!((restarts + 1, end), (programs.len(), ExitReason::PowerOff), "{log}");
    assert_eq!(log.matches(GREETING.trim_end()).count(), programs.len(), "{log}");
    assert_eq!(log.matches("Brought up 1 node, 2 CPUs").count(), programs.len(), "{log}");
    assert!(blk.shutdown() && nvme.shutdown());
    // The files belong to the devices until all that hold those are gone.
    drop((cpus, blk, nvme, pci, pio, mmio));
    // Not `assert_eq`, which would print both disks.
    assert!(std::fs::read(&to).unwrap() == disk_contents(), "the copy differs\n{log}");
    Some((log, took))
}

#[test]
fn linux_copies_half_a_disk_restarts_and_copies_the_rest() {
    run(&[copy_and(0..DISK / 2, RESTART), copy_and(DISK / 2..DISK, POWER_OFF)], |_, _| ());
}

#[test]
fn linux_does_not_notice_a_pause() {
    const PAUSE: Duration = Duration::from_millis(400);
    const PAUSES: u32 = 5;
    let mut paused = Duration::ZERO;
    let Some((log, took)) = run(&[copy_and(0..DISK, POWER_OFF)], |cpus, console| {
        // Its clock starts when it has unpacked itself.
        while std::fs::read(console).unwrap().is_empty() && cpus.status().running {
            std::thread::sleep(Duration::from_millis(5));
        }
        for _ in 0..PAUSES {
            // Short enough that the guest is still at it in the last pause.
            std::thread::sleep(Duration::from_millis(100));
            match cpus.stop() {
                // It got to its end first.
                Err(_) if cpus.status().exit_reason.is_some() => break,
                result => result.unwrap(),
            }
            std::thread::sleep(PAUSE);
            paused += PAUSE;
            cpus.cont().unwrap();
        }
    }) else {
        return;
    };
    let last =
        log.lines().rev().find_map(|line| line.strip_prefix('[')?.split(']').next()?.trim().parse().ok());
    let guest: f64 = last.expect("the kernel writes the time of each line");
    assert!(paused > PAUSE, "it was over before the second pause");
    let running = (took - paused).as_secs_f64();
    assert!(guest < running, "the guest counted {guest} s of the {running} s that it ran\n{log}");
    for complaint in ["detected stalls", "soft lockup", "timekeeping watchdog", "I/O error"] {
        assert!(!log.contains(complaint), "{log}");
    }
}
