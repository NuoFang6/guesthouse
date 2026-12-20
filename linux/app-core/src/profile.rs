//! Performance profiles: three sizes of machine worked out for this PC, so the cores, the memory and
//! Core Pinning are set in one go instead of one at a time.
//!
//! A profile is not a setting of its own and nothing is kept of it: choosing one writes the three
//! settings, and a machine is said to have a profile when its three settings are that profile's on
//! this PC. Change one of them by hand and it has none. So a machine file from before profiles, or
//! one moved to another PC, reads as it always did.
//!
//! The sizes are shares of this PC, held between a floor a guest needs and a ceiling past which more
//! is rarely used:
//!
//! - Light: a quarter of the cores, 2 to 4, and an eighth of the memory, 4 to 8 GiB. For a guest that
//!   runs beside the work on this PC.
//! - Balanced: half the cores, up to 8, and a quarter of the memory, 8 to 16 GiB.
//! - Gaming: where the CPU has a set of cores to pin to ([`crate::pin_cores`]), every core of the set,
//!   one vCPU on each, pinned. On a CPU whose cores are all alike that set is every core but the two
//!   this PC keeps. A CPU with no set, one of few cores, gives them all, unpinned. Half the memory, 8
//!   to 32 GiB.
//!
//! Each is then held within what this machine may have here ([`crate::limits`]).

use crate::context::Context;
use crate::host::{physical_cores, total_ram};
use crate::limits::{cores_range, ram_field};
use crate::machine::Machine;
use crate::pin_cores::preferred_cpus;
use crate::pin_layout::cores_of;

const GIB: u64 = 1 << 30;
/// The cores this PC keeps under Gaming on a CPU with no set to pin to, and the fewest it has to have
/// for any to be kept.
const KEPT_CORES: u32 = 2;
const FEWEST_CORES_TO_KEEP_SOME: u32 = 6;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Profile {
    Light,
    Balanced,
    Gaming,
}

/// Every profile, in the order they are offered.
pub const ALL: [Profile; 3] = [Profile::Light, Profile::Balanced, Profile::Gaming];

impl Profile {
    pub fn name(self) -> &'static str {
        match self {
            Profile::Light => "Light",
            Profile::Balanced => "Balanced",
            Profile::Gaming => "Gaming",
        }
    }

    /// The profile of this name, as the command line takes it.
    pub fn named(name: &str) -> Option<Self> {
        ALL.into_iter().find(|profile| profile.name().eq_ignore_ascii_case(name))
    }
}

/// What a profile's sizes are worked out from: this PC, and what this machine may have on it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Pc {
    /// The PC's cores, each counted once whatever its threads.
    pub cores: u32,
    /// The cores of the set a pinned machine runs on; none on a CPU with no such set.
    pub pin_cores: u32,
    pub ram_gib: u64,
    pub least_cores: u32,
    pub least_ram: u64,
    pub most_ram: u64,
}

/// The three settings a profile writes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Sizes {
    pub cores: u32,
    pub ram_gib: u32,
    pub pinned: bool,
}

impl Sizes {
    /// "8 cores, 32 GiB, pinned".
    pub fn said(self) -> String {
        let cores = if self.cores == 1 { "1 core".to_owned() } else { format!("{} cores", self.cores) };
        let pinned = if self.pinned { ", pinned" } else { "" };
        format!("{cores}, {} GiB{pinned}", self.ram_gib)
    }
}

/// This PC as this machine sees it.
pub fn pc(context: &Context, machine: &Machine) -> Pc {
    let cores = physical_cores(&context.cpus);
    let ram = ram_field(context, machine);
    Pc {
        cores,
        pin_cores: cores_of(&context.cpus, &preferred_cpus(&context.cpus)).len() as u32,
        ram_gib: fitted_gib(total_ram(context)),
        least_cores: cores_range(context, machine).0,
        least_ram: ram.lower,
        most_ram: ram.upper,
    }
}

/// The memory fitted, from what the kernel has of it. The kernel's figure is a few GiB under, by what
/// the firmware and a built-in GPU keep (62 of 64, 91 of 96), and memory is sold in fours from 8 up,
/// so the next four above it.
fn fitted_gib(kernel_bytes: u64) -> u64 {
    kernel_bytes.div_ceil(GIB).div_ceil(4) * 4
}

/// A profile's sizes on this PC.
pub fn sizes(profile: Profile, pc: &Pc) -> Sizes {
    let (cores, ram, pinned) = match profile {
        Profile::Light => ((pc.cores / 4).clamp(2, 4), (pc.ram_gib / 8).clamp(4, 8), false),
        Profile::Balanced => ((pc.cores / 2).clamp(2, 8), (pc.ram_gib / 4).clamp(8, 16), false),
        Profile::Gaming => {
            let ram = (pc.ram_gib / 2).clamp(8, 32);
            if pc.pin_cores >= pc.least_cores.max(2) {
                (pc.pin_cores, ram, true)
            } else if pc.cores >= FEWEST_CORES_TO_KEEP_SOME {
                (pc.cores - KEPT_CORES, ram, false)
            } else {
                (pc.cores, ram, false)
            }
        }
    };
    let most_ram = pc.most_ram.max(pc.least_ram);
    Sizes {
        cores: cores.clamp(pc.least_cores, pc.cores.max(pc.least_cores)),
        ram_gib: u32::try_from(ram.clamp(pc.least_ram, most_ram)).unwrap_or(u32::MAX),
        pinned,
    }
}

/// What this machine has now.
pub fn of(machine: &Machine) -> Sizes {
    Sizes { cores: machine.cores, ram_gib: machine.ram_gib, pinned: machine.vcache_pin }
}

/// The profile whose sizes this machine has, if any. On a small PC two profiles can come to the same
/// sizes, and then it is the first of them.
pub fn matching(machine: &Machine, pc: &Pc) -> Option<Profile> {
    if machine.uses_startup_ram() {
        return None;
    }
    ALL.into_iter().find(|profile| sizes(*profile, pc) == of(machine))
}

/// Writes a profile's sizes into the machine.
pub fn apply(machine: &mut Machine, sizes: Sizes) {
    machine.cores = sizes.cores;
    machine.automatic_ram = false;
    machine.ram_gib = sizes.ram_gib;
    machine.vcache_pin = sizes.pinned;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn a_pc(cores: u32, pin_cores: u32, ram_gib: u64) -> Pc {
        Pc { cores, pin_cores, ram_gib, least_cores: 2, least_ram: 4, most_ram: ram_gib.saturating_sub(4) }
    }

    fn all(pc: &Pc) -> [String; 3] {
        ALL.map(|profile| sizes(profile, pc).said())
    }

    #[test]
    fn a_two_die_ryzen_games_on_its_vcache_cores() {
        let pc = a_pc(16, 8, 96);
        assert_eq!(all(&pc), ["4 cores, 8 GiB", "8 cores, 16 GiB", "8 cores, 32 GiB, pinned"]);
    }

    #[test]
    fn a_cpu_with_no_set_to_pin_to_keeps_two_cores_for_the_pc() {
        assert_eq!(all(&a_pc(8, 0, 32)), ["2 cores, 4 GiB", "4 cores, 8 GiB", "6 cores, 16 GiB"]);
        // Too few cores to keep any: Gaming has them all.
        assert_eq!(sizes(Profile::Gaming, &a_pc(4, 0, 16)).said(), "4 cores, 8 GiB");
    }

    #[test]
    fn a_small_pc_holds_every_profile_within_what_it_can_give() {
        // 8 GiB fitted, 4 of them the most a machine may have.
        let pc = a_pc(4, 0, 8);
        assert_eq!(all(&pc), ["2 cores, 4 GiB", "2 cores, 4 GiB", "4 cores, 4 GiB"]);
        // A machine that needs more than this PC can give gets the least it needs, not less.
        let short = Pc { least_ram: 8, most_ram: 6, ..a_pc(4, 0, 8) };
        assert_eq!(sizes(Profile::Light, &short).ram_gib, 8);
    }

    #[test]
    fn a_machine_has_a_profile_only_while_all_three_settings_are_its() {
        let pc = a_pc(16, 8, 96);
        let mut machine = Machine::new("vm", "VM", "disk", "vars");
        apply(&mut machine, sizes(Profile::Gaming, &pc));
        assert_eq!((machine.cores, machine.ram_gib, machine.vcache_pin), (8, 32, true));
        assert_eq!(matching(&machine, &pc), Some(Profile::Gaming));
        machine.vcache_pin = false;
        assert_eq!(matching(&machine, &pc), None, "8 cores and 32 GiB unpinned is nobody's");
        machine.ram_gib = 16;
        assert_eq!(matching(&machine, &pc), Some(Profile::Balanced));
        // Where two come to the same sizes it is the first.
        let small = a_pc(4, 0, 8);
        apply(&mut machine, sizes(Profile::Balanced, &small));
        assert_eq!(matching(&machine, &small), Some(Profile::Light));
    }

    #[test]
    fn the_memory_fitted_is_the_next_four_above_what_the_kernel_has() {
        let kib = |kib: u64| fitted_gib(kib * 1024);
        assert_eq!([kib(65_000_000), kib(95_500_000), kib(16_000_000), kib(7_900_000)], [64, 92, 16, 8]);
    }

    #[test]
    fn a_profile_is_named_as_the_command_line_takes_it() {
        assert_eq!(Profile::named("gaming"), Some(Profile::Gaming));
        assert_eq!(Profile::named("Balanced"), Some(Profile::Balanced));
        assert_eq!(Profile::named("fast"), None);
    }
}
