//! The initial grant and capacity for a new VM. The saved machine keeps its manual amount.

use crate::context::Context;
use crate::failure::{Failure, Result};
use crate::held_memory::memory_used;
use crate::host::{self, GIB, HOST_KEEPS_FLOOR_GIB, HostUse, IO_SPACE_GIB, RamOffer};
use crate::machine::{MIN_RAM_GIB, Machine};
use crate::processes::running_vms;
use guesthouse_start_checks_core::startup_ram::{Budget, choose_gib};
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::time::Duration;

/// The file system type of the cgroup v2 tree in the mount table.
const CGROUP2: &str = "cgroup2";

/// How long an automatic start waits for another one to finish launching: past the 20 seconds a
/// launch waits for QEMU's monitor, with time to claim the RAM before it.
const LAUNCH_LOCK_WAIT: Duration = Duration::from_secs(60);
/// How often a waiting start looks again.
const LAUNCH_LOCK_POLL: Duration = Duration::from_millis(250);

impl Machine {
    pub fn offers_startup_ram(&self) -> bool {
        self.has_gpu()
    }

    pub fn uses_startup_ram(&self) -> bool {
        self.automatic_ram && self.offers_startup_ram()
    }

    pub fn ram_label(&self) -> String {
        if self.uses_startup_ram() { "Automatic RAM".to_owned() } else { format!("{} GiB", self.ram_gib) }
    }
}

// A systemd unit can have plenty of free memory on the PC and very little inside its slice.
// Check each visible v2 ancestor. Do not add swap or assume a charged cache will be evicted.
fn constrained(root: &Path, groups: &str, mut total: u64, mut available: u64) -> Result<(u64, u64)> {
    let invalid = || Failure::new("Could not read the memory limit for automatic RAM.");
    let Some(group) = groups.lines().find_map(|line| line.strip_prefix("0::")) else {
        return Ok((total, available));
    };
    let path = group.strip_prefix('/').ok_or_else(invalid)?;
    let mut folder = root.to_owned();
    // In a cgroup namespace even the visible root can have a limit.
    let parts = Path::new(path).components().map(Some);
    for part in std::iter::once(None).chain(parts) {
        if let Some(part) = part {
            let Component::Normal(name) = part else { return Err(invalid()) };
            folder.push(name);
        }
        if !folder.is_dir() {
            return Err(invalid());
        }
        let limit = folder.join("memory.max");
        if !limit.try_exists()? {
            continue;
        }
        let read = |text: &str| text.trim().parse::<u64>().map_err(|_| invalid());
        let limit = fs::read_to_string(limit)?;
        if limit.trim() != "max" {
            let max = read(&limit)?;
            let current = read(&fs::read_to_string(folder.join("memory.current"))?)?;
            total = total.min(max);
            available = available.min(max.saturating_sub(current));
        }
    }
    Ok((total, available))
}

/// Committed RAM consumes capacity even before the guest touches it. Only its
/// unbacked part still needs to come out of MemAvailable and cgroup headroom.
#[derive(Default)]
struct OtherVms {
    committed: u64,
    pending: u64,
}

fn other_slots(context: &Context, machine: &Machine) -> Result<OtherVms> {
    let mut held = memory_used(context);
    let mut others = OtherVms::default();
    for (slot, qemu) in running_vms(context) {
        // The window and CLI use slot zero even when another VM owns it.
        let backed = held.remove(&slot);
        if qemu.runs(machine) {
            continue;
        }
        let unknown = || Failure::new("Could not check how much RAM another running VM needs.");
        let initial = u64::from(qemu.boot_ram_gib().ok_or_else(unknown)?) * GIB;
        if initial == 0 {
            return Err(unknown());
        }
        // The daemon and QEMU can both map a GPU VM's RAM and I/O files.
        // A plain VM has no such files. Charge its boot size once.
        let gpu = backed.is_some() || qemu.words.iter().any(|word| word.starts_with(b"gpupv-render,"));
        let claim = initial + if gpu { IO_SPACE_GIB * GIB } else { 0 };
        let resident = backed.unwrap_or(if gpu { 0 } else { initial });
        others.committed = others.committed.saturating_add(claim.max(resident));
        others.pending = others.pending.saturating_add(claim.saturating_sub(resident));
    }
    // Include memory whose daemon still holds it after QEMU has exited.
    others.committed = held.into_values().fold(others.committed, u64::saturating_add);
    Ok(others)
}

/// What Linux keeps free beside an automatic start: its share of the PC's RAM, as the RAM limit keeps
/// it for what the PC is for (a quarter on a desktop, a tenth on a server), or only the floor on a PC
/// where keeping the share would leave no room for the least machine.
fn host_margin(offer: &RamOffer) -> u64 {
    if offer.tight(u64::from(MIN_RAM_GIB)) { HOST_KEEPS_FLOOR_GIB * GIB } else { offer.keeps }
}

/// Where the cgroup v2 tree is mounted: at /sys/fs/cgroup on most hosts, beside the v1 controllers on
/// a hybrid one, and nowhere on a host with only v1, where no v2 limit applies.
fn cgroup2_mount(context: &Context) -> Option<PathBuf> {
    let table = fs::read_to_string(&context.mount_table).ok()?;
    table.lines().find_map(|line| {
        let (mount, filesystem) = line.split_once(" - ")?;
        let point = mount.split(' ').nth(4)?;
        (filesystem.split(' ').next()? == CGROUP2).then(|| PathBuf::from(point))
    })
}

fn host_room(context: &Context) -> Result<(u64, u64)> {
    in_cgroup(context, host::total_ram(context), host::available_ram(context))
}

pub(crate) fn in_cgroup(context: &Context, total: u64, available: u64) -> Result<(u64, u64)> {
    let Some(root) = cgroup2_mount(context) else { return Ok((total, available)) };
    let groups = context.processes.join("self/cgroup");
    let membership = if groups.try_exists()? { fs::read_to_string(groups)? } else { String::new() };
    constrained(&root, &membership, total, available)
}

pub(crate) fn budget(context: &Context, machine: &Machine) -> Result<Budget> {
    let (total, available) = host_room(context)?;
    let others = other_slots(context, machine)?;
    let manual_gib = host::ram_limit_for(context, machine)?;
    choose(total, available, &others, host::host_use(context), manual_gib)
}

/// The start's size from the PC's RAM, what of it is free now, the other VMs, what the PC is for,
/// and the most a manual start may have, in GiB.
fn choose(total: u64, available: u64, others: &OtherVms, host: HostUse, manual_gib: u64) -> Result<Budget> {
    let minimum = MIN_RAM_GIB;
    let offer = RamOffer::new(total, others.committed, host);
    let capacity = offer.limit_gib().min(manual_gib) * GIB;
    let margin = host_margin(&offer).saturating_add(others.pending);
    choose_gib(total, capacity, available, margin, minimum).ok_or_else(|| {
        Failure(format!(
            "Automatic RAM needs at least {minimum} GiB for this VM with room left for Linux. \
             Close some programs or stop another VM and try again."
        ))
    })
}

pub(crate) fn for_start(context: &Context, machine: &Machine) -> Result<u32> {
    Ok(budget(context, machine)?.initial_gib)
}

/// Keep two automatic starts from spending the same free memory between the last check and the
/// allocation. Hold just through launch, never through the guest's sign-in or an in-guest reboot. A
/// second start waits for the first to launch, up to [`LAUNCH_LOCK_WAIT`].
pub(crate) fn check_launch(context: &Context, machine: &Machine) -> Result<Option<fs::File>> {
    if !machine.uses_startup_ram() {
        return Ok(None);
    }
    let guard = fs::File::open(&context.paths.machines)?;
    let end = context.clock.now() + LAUNCH_LOCK_WAIT;
    loop {
        match guard.try_lock() {
            Ok(()) => break,
            Err(fs::TryLockError::WouldBlock) if context.clock.now() < end => {
                context.clock.sleep(LAUNCH_LOCK_POLL);
            }
            Err(fs::TryLockError::WouldBlock) => {
                return Err(Failure::new("Another VM is choosing its RAM. Try again after it starts."));
            }
            Err(fs::TryLockError::Error(error)) => return Err(error.into()),
        }
    }
    if for_start(context, machine)? < machine.ram_gib {
        return Err(Failure::new("Less RAM is available now. Start the VM again to choose a new size."));
    }
    Ok(Some(guard))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::machine::Kind;
    use crate::processes::stand_in::fake_process;
    use crate::slots;
    use crate::testing::{Scratch, scratch_context};

    fn pc(context: &Context, total: u64, free: u64) {
        fs::write(
            &context.meminfo,
            format!("MemTotal: {} kB\nMemAvailable: {} kB\nSwapFree: 65536000 kB\n", total << 20, free << 20),
        )
        .unwrap();
    }

    fn windows() -> Machine {
        Machine { automatic_ram: true, ram_gib: 8, ..Machine::new("w", "Windows", "/disk", "/vars") }
    }

    #[test]
    fn the_manual_amount_survives_the_choice_and_old_settings_stay_manual() {
        let mut vm = windows();
        vm.automatic_ram = false;
        let old = serde_json::to_string(&vm).unwrap();
        assert!(!old.contains("automatic_ram"));
        assert!(!serde_json::from_str::<Machine>(&old).unwrap().uses_startup_ram());
        vm.automatic_ram = true;
        assert!(vm.uses_startup_ram());
        vm.installing = true;
        assert!(!vm.uses_startup_ram());
        vm.installing = false;
        vm.kind = Kind::Plain;
        assert!(!vm.uses_startup_ram());
        assert!(!vm.summary_showing("").contains("Automatic RAM"));
        vm.kind = Kind::Windows;
        assert!(vm.summary_showing("").contains("Automatic RAM"));
        assert_eq!(vm.ram_gib, 8);
    }

    #[test]
    fn size_uses_capacity_free_space_and_guest_minimum_but_never_swap() {
        let scratch = Scratch::new();
        let context = scratch_context(&scratch);
        let win = windows();
        let sizes = |initial_gib, capacity_gib| Budget { initial_gib, capacity_gib };
        pc(&context, 32, 29);
        assert_eq!(budget(&context, &win).unwrap(), sizes(16, 16));
        pc(&context, 24, 20);
        assert_eq!(budget(&context, &win).unwrap(), sizes(12, 16));
        // A desktop keeps 6 GiB of a 16 GiB PC free.
        pc(&context, 16, 14);
        assert_eq!(budget(&context, &win).unwrap(), sizes(8, 8));
        pc(&context, 16, 11);
        assert_eq!(budget(&context, &win).unwrap(), sizes(5, 8));
        pc(&context, 16, 10);
        assert_eq!(for_start(&context, &win).unwrap(), 4);
        pc(&context, 16, 9);
        assert!(for_start(&context, &win).is_err());
        pc(&context, 10, 9);
        assert_eq!(for_start(&context, &win).unwrap(), 4, "honor the existing small PC exception");
        pc(&context, 8, 8);
        assert!(for_start(&context, &win).is_err());
    }

    #[test]
    fn a_server_keeps_a_tenth_free_and_a_desktop_a_quarter() {
        let scratch = Scratch::new();
        let context = scratch_context(&scratch);
        for (total, desktop, server) in [(16, 6, 3), (40, 10, 4), (96, 16, 9)] {
            let keeps = |host| host_margin(&RamOffer::new(total * GIB, 0, host)) / GIB;
            assert_eq!((keeps(HostUse::Desktop), keeps(HostUse::Server)), (desktop, server), "{total} GiB");
        }
        pc(&context, 16, 9);
        assert!(for_start(&context, &windows()).is_err(), "a desktop keeps 6 GiB free");
        host::set_host_use(&context, HostUse::Server).unwrap();
        assert_eq!(for_start(&context, &windows()).unwrap(), 6, "a server keeps 3");
    }

    #[test]
    fn the_server_of_1175_starts_automatically_beside_a_16_gib_machine() {
        // #1175's PC: 32 GB, set to server, with a 16 GiB GPU machine running whose RAM is all in and
        // two thirds of a GiB of its IO space filled, and 12.5 GiB free. Automatic sizing kept a
        // quarter free here and refused, while a manual 8 GiB start fit.
        let scratch = Scratch::new();
        let mut context = scratch_context(&scratch);
        context.ram_limit = None;
        let (total, available) = (30 * GIB + GIB / 3, 12 * GIB + GIB / 2);
        let meminfo = format!("MemTotal: {} kB\nMemAvailable: {} kB\n", total >> 10, available >> 10);
        fs::write(&context.meminfo, meminfo).unwrap();
        let held = 16 * GIB + GIB * 2 / 3;
        let manual = RamOffer::new(total, held, HostUse::Server).limit_gib();
        assert_eq!(manual, 8);
        assert_eq!(host::fits_now(&context, manual * GIB), None, "a manual 8 GiB start fits");
        let claim = (16 + IO_SPACE_GIB) * GIB;
        let others = OtherVms { committed: claim, pending: claim - held };
        let plan = choose(total, available, &others, HostUse::Server, manual).unwrap();
        // A GiB under the manual limit, as the running machine's IO space counts whole until it's filled.
        assert_eq!(plan.initial_gib, 7);
    }

    #[test]
    fn a_lower_host_limit_applies_to_the_initial_amount_and_the_capacity() {
        let scratch = Scratch::new();
        let mut context = scratch_context(&scratch);
        pc(&context, 32, 30);
        context.ram_limit = Some(10);
        let plan = budget(&context, &windows()).unwrap();
        assert_eq!((plan.initial_gib, plan.capacity_gib), (10, 10));
        context.ram_limit = Some(3);
        assert!(budget(&context, &windows()).is_err());
    }

    #[test]
    fn the_tightest_parent_and_the_tightest_remaining_space_can_differ() {
        let scratch = Scratch::new();
        let root = scratch.path("groups");
        scratch.write("groups/memory.max", (64 * GIB).to_string());
        scratch.write("groups/memory.current", (16 * GIB).to_string());
        assert_eq!(constrained(&root, "0::/", 96 * GIB, 80 * GIB).unwrap(), (64 * GIB, 48 * GIB));
        let limits = || constrained(&root, "0::/parent/child\n", 96 * GIB, 70 * GIB);
        scratch.write("groups/parent/memory.max", (32 * GIB).to_string());
        scratch.write("groups/parent/memory.current", (26 * GIB).to_string());
        scratch.write("groups/parent/child/memory.max", (16 * GIB).to_string());
        assert!(limits().is_err(), "a finite limit requires a current charge");
        scratch.write("groups/parent/child/memory.current", (2 * GIB).to_string());
        assert_eq!(limits().unwrap(), (16 * GIB, 6 * GIB));
        scratch.write("groups/parent/child/memory.max", "max\n");
        assert_eq!(limits().unwrap(), (32 * GIB, 6 * GIB));
        scratch.write("groups/parent/memory.current", (33 * GIB).to_string());
        assert_eq!(limits().unwrap().1, 0);
        scratch.write("groups/parent/memory.max", "unknown");
        assert!(limits().is_err());
        assert!(constrained(&root, "0::/../outside", 1, 1).is_err());
    }

    #[test]
    fn the_v2_tree_is_read_where_the_mount_table_has_it() {
        let scratch = Scratch::new();
        let context = scratch_context(&scratch);
        pc(&context, 32, 30);
        scratch.write("proc/self/cgroup", "4:memory:/user.slice\n0::/user.slice\n");
        scratch.write("unified/user.slice/memory.max", (8 * GIB).to_string());
        scratch.write("unified/user.slice/memory.current", (2 * GIB).to_string());
        assert_eq!(host_room(&context).unwrap(), (32 * GIB, 30 * GIB), "only v1: no v2 limit");
        let unified = scratch.path("unified");
        let hybrid = format!(
            "25 1 0:22 / /sys/fs/cgroup ro - tmpfs tmpfs ro\n26 25 0:23 / {} rw - {CGROUP2} cgroup2 rw\n",
            unified.display()
        );
        scratch.write("mountinfo", hybrid);
        assert_eq!(host_room(&context).unwrap(), (8 * GIB, 6 * GIB), "hybrid: the v2 tree beside v1");
    }

    #[test]
    fn a_second_vm_accounts_for_the_running_plan_even_without_named_memory() {
        let scratch = Scratch::new();
        let context = scratch_context(&scratch);
        let socket =
            format!("unix:{}/qmp.sock,server=on", context.paths.run_folder(slots::number(1)).display());
        let qemu = context.paths.qemu.display().to_string();
        fake_process(&context, 40, &[&qemu, "-qmp", &socket, "-m", "6G"], &[], "");
        assert_eq!(other_slots(&context, &windows()).unwrap().committed, 6 * GIB);
        crate::held_memory::stand_in::holds_memfd(
            &context,
            &scratch,
            41,
            "/memfd:gpupv-ram-1 (deleted)",
            4096,
        );
        let others = other_slots(&context, &windows()).unwrap();
        assert_eq!(others.committed, 8 * GIB, "the VM and its I/O allowance count once");
        assert!(others.pending > 7 * GIB, "the guest has hardly touched its RAM");
        pc(&context, 16, 10);
        assert!(for_start(&context, &windows()).is_err());
        pc(&context, 32, 25);
        let plan = budget(&context, &windows()).unwrap();
        assert_eq!(plan.capacity_gib, 14);
        assert_eq!(plan.initial_gib, 9, "keep space for pages not yet charged to Linux");
    }

    #[test]
    fn a_peer_whose_size_cannot_be_read_stops_an_automatic_start() {
        let scratch = Scratch::new();
        let context = scratch_context(&scratch);
        let endpoint = format!("unix:{}/qmp.sock,server=on", context.run_folder(None).display());
        let qemu = context.paths.qemu.display().to_string();
        fake_process(&context, 40, &[&qemu, "-qmp", &endpoint, "-m", "4G"], &[], "");
        assert_eq!(other_slots(&context, &windows()).unwrap().committed, 4 * GIB);
        fake_process(&context, 40, &[&qemu, "-qmp", &endpoint], &[], "");
        assert!(budget(&context, &windows()).is_err());
    }

    #[test]
    fn an_automatic_launch_rechecks_its_budget_and_serializes_with_other_automatic_starts() {
        let scratch = Scratch::new();
        let mut context = scratch_context(&scratch);
        context.clock = std::sync::Arc::new(crate::clock::stand_in::Ticking::default());
        fs::create_dir_all(&context.paths.machines).unwrap();
        pc(&context, 16, 14);
        let vm = windows();
        let guard = check_launch(&context, &vm).unwrap().unwrap();
        let before = context.clock.now();
        assert!(check_launch(&context, &vm).is_err());
        assert!(context.clock.now() - before >= LAUNCH_LOCK_WAIT, "it waits before it gives up");
        drop(guard);
        pc(&context, 16, 13);
        assert!(check_launch(&context, &vm).is_err());
        let manual = Machine { automatic_ram: false, ..vm };
        assert!(check_launch(&context, &manual).unwrap().is_none());
    }

    #[test]
    fn a_second_automatic_start_goes_once_the_first_has_launched() {
        let scratch = Scratch::new();
        let context = scratch_context(&scratch);
        fs::create_dir_all(&context.paths.machines).unwrap();
        pc(&context, 32, 30);
        let vm = windows();
        let first = check_launch(&context, &vm).unwrap().unwrap();
        std::thread::scope(|scope| {
            scope.spawn(move || {
                std::thread::sleep(LAUNCH_LOCK_POLL * 2);
                drop(first);
            });
            assert!(check_launch(&context, &vm).unwrap().is_some());
        });
    }
}
