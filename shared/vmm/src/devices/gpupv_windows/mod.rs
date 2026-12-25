// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! The PC's graphics card for the guest, on Windows. What a guest program asks of it is done in a process of
//! its own (`windows/gpupv`). Here is what the programs of a guest share.
//!
//! An AMD card is what this was made for. An NVIDIA card is let through, but **doesn't work yet**.

mod accounts;
mod block;
mod brake;
mod channel;
mod copier;
mod count;
mod gave_up;
mod held;
mod log;
mod looks;
mod notices;
mod outside;
mod pc_memory;
mod program;
mod programs;
mod shares;
mod starter;
mod starts;
mod trial;
mod window;

#[cfg(test)]
mod tests;
#[cfg(test)]
pub(crate) use tests::one_that_starts;

use std::ops::Range;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize};
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

use guesthouse_gpupv::Which;
use guesthouse_gpupv::pipe::Kernel;
use guesthouse_gpupv::program::Limits;
use guesthouse_gpupv::starter::VmmsStarter;

use super::gpupv_ids::GPUPV_VGPU_INSTANCE_GUID;
use super::vmbus::VmbusDevice;
use crate::hypervisor::whp::LostMemory;
use crate::mem::GuestMemory;
use crate::pci::{GpupvRenderConfig, GpupvRenderPci, PciBdf};

use accounts::Accounts;
use brake::Brake;
use channel::{CardChannel, Line, Role};
use held::Records;
use log::Log;
use outside::Outside;
use pc_memory::PcMemory;
use program::Common;
use programs::Programs;
use shares::Shares;
use starter::Starter;
#[cfg(test)]
use window::Kept;
#[cfg(test)]
pub(crate) use window::MOST_SHOWN;
pub use window::Mapper;
pub(crate) use window::Window;

/// The version of the interface that this speaks, and the host's abilities. Windows and Linux guests take these.
const VERSION: u32 = 40;
const ABILITIES: u32 = 0;
/// How long the last programs may take when the VMM ends. After that Windows ends them with it. It's more than one has
/// for its last look, which says how the work of a device went that was just given up. It's also more than the copier
/// has for a copy (`guesthouse_gpupv::copier::host`) and for its end ([`copier`]), which are 7.5 seconds together.
const LAST: Duration = Duration::from_secs(8);

/// What the device is made of.
pub struct Setup<'a> {
    pub which: Which,
    /// The process that starts the programs', if whoever started this one has started it. Otherwise the VMM does.
    pub starter: Option<VmmsStarter>,
    pub mapper: Arc<dyn Mapper>,
    pub memory: Arc<GuestMemory>,
    /// Where the guest may have room for graphics memory.
    pub window: Range<u64>,
    /// Work isn't given to the card but recorded in this folder.
    pub hold_in: Option<&'a Path>,
    /// Bytes of memory for the card that are given to the guest's programs together. If nobody has said, it depends
    /// on the card.
    pub most_memory: Option<u64>,
    pub bdf: PciBdf,
}

/// The card, as the guest's machine has it: two channels on its VMBus, and a PCI card that names one of them.
pub struct GpuCard {
    programs: Arc<Programs>,
    channels: [Arc<CardChannel>; 2],
    render: Arc<GpupvRenderPci>,
}

impl GpuCard {
    /// Has to come before the VMM confines itself, as it starts a process. Nothing asks the card anything before
    /// [`Self::try_card`].
    pub fn new(setup: Setup<'_>) -> Result<Self, String> {
        let Setup { which, starter, mapper, memory, window, hold_in, most_memory, bdf } = setup;
        let records = hold_in.map(Records::new).transpose();
        let records = records.map_err(|e| format!("--gpu-hold-submissions: {e}"))?;
        // The programs' processes and the card have it too, so what the guest frees isn't given back to the PC.
        memory.mark_shared_with_external_worker().map_err(|e| format!("share the guest's memory: {e}"))?;
        let render = GpupvRenderConfig {
            version: VERSION,
            hostcaps: ABILITIES,
            instance_guid: GPUPV_VGPU_INSTANCE_GUID,
            ..GpupvRenderConfig::default_at(bdf)
        };
        let render = Arc::new(GpupvRenderPci::with_capability_list(render));
        let log = Arc::new(Log::default());
        let lines = [Role::Global, Role::Card].map(|role| (role, Arc::new(Line::new(Arc::clone(&log)))));
        let shares = Shares::default();
        #[cfg(not(test))]
        let most_looks = program::MOST_LOOKS;
        #[cfg(test)]
        let (_, most_looks) = tests::next_program();
        let common = Arc::new(Common {
            which,
            starter: Starter::new(which, starter)?,
            memory,
            window: Window::new(mapper, window, shares.kept(), Arc::clone(&log)),
            accounts: Accounts::new(most_memory, shares.kept()),
            shares,
            log,
            limits: Limits { hold_work: records.is_some() },
            records,
            brake: Arc::new(Brake::default()),
            is_copier_over: AtomicBool::new(false),
            copier: Default::default(),
            notices: Arc::clone(&lines[0].1),
            asked: AtomicUsize::new(0),
            outside: Outside::new(program::patience(most_looks)),
            most_looks,
            pc: PcMemory::default(),
            starts: Arc::default(),
        });
        let card = Arc::clone(&render);
        let programs = Arc::new(Programs::new(common, Box::new(move || card.guest_is_linux())));
        let channels =
            lines.map(|(role, line)| Arc::new(CardChannel::new(role, line, Arc::clone(&programs) as _)));
        let what = match which.kernel {
            Kernel::Windows => {
                let place = which.at.map_or(String::new(), |at| format!(" at {at}"));
                format!("the PC's {}{place}{}", which.vendor.name(), which.vendor.caution())
            }
            Kernel::StandIn => "the tests' stand-in for a graphics card, and no card".into(),
        };
        let held = if hold_in.is_some() { ". Its work is recorded, and none of it is done" } else { "" };
        eprintln!("guesthouse-vmm: the guest gets {what}{held}");
        Ok(Self { programs, channels, render })
    }

    /// For the guest's VMBus.
    pub fn channels(&self) -> [Arc<dyn VmbusDevice>; 2] {
        self.channels.each_ref().map(|channel| Arc::clone(channel) as _)
    }

    /// For its PCI bus.
    pub fn render(&self) -> Arc<GpupvRenderPci> {
        Arc::clone(&self.render)
    }

    /// Has a process like the programs' open the card once and end, before the guest runs. Without this a guest would
    /// go on with no card, and only the log would say why.
    pub fn try_card(&self) -> Result<(), String> {
        trial::try_card(self.programs.common(), trial::LIMIT)
    }

    /// Starts to listen, before the guest runs.
    pub fn start(&self) -> Result<(), String> {
        let mut channels = self.channels.iter();
        let started = channels.try_for_each(|channel| channel.start()).and_then(|()| self.watch());
        started.map_err(|e| format!("start the graphics card: {e}"))
    }

    /// Has the card taken from a guest whose work hangs it.
    fn watch(&self) -> std::io::Result<()> {
        let programs = Arc::downgrade(&self.programs);
        let common = self.programs.common();
        let brake = Arc::clone(&common.brake);
        let watch = move || brake::watch(&programs, &brake);
        std::thread::Builder::new().name("gpu-brake".into()).spawn(watch).map(drop)
    }

    /// What a processor of the guest asks that got to where a program's memory was.
    pub fn lost_memory(&self) -> Weak<dyn LostMemory> {
        Arc::downgrade(&self.programs) as _
    }

    /// How many pieces of memory of its programs the guest sees now.
    #[cfg(test)]
    pub fn shown(&self) -> usize {
        self.programs.common().window.shown().0
    }

    /// Whether it knows how the card and the PC are doing, by what a VMM that has confined itself can still ask.
    #[cfg(test)]
    pub fn sees_the_pc(&self) -> bool {
        let common = self.programs.common();
        common.starter.times() > 0 && common.pc.left().unwrap() > 0
    }

    /// The number that the starter has passed on for the card's memory of a program's process, if there is one.
    #[cfg(test)]
    pub fn counted(&self, program: guesthouse_gpupv::ProgramId) -> Option<u64> {
        let number = self.process_number(program)?;
        self.programs.common().starter.memory_of(number).flatten()
    }

    /// Whether what starts the programs has ended, and they with it.
    #[cfg(test)]
    pub fn starter_has_ended(&self) -> bool {
        self.programs.common().starter.code().is_some()
    }

    /// Windows' number of a program's process.
    #[cfg(test)]
    pub fn process_number(&self, program: guesthouse_gpupv::ProgramId) -> Option<u32> {
        self.programs.process_number(program)
    }

    /// Has the guest lose the card, as if its work had failed too often.
    #[cfg(test)]
    pub fn take_away(&self) {
        let brake = &self.programs.common().brake;
        while !brake.is_on() {
            brake.work_failed(Instant::now());
        }
    }

    /// Takes the guest off the card, and waits until nothing uses its memory any more. No processor of it may
    /// run, and its channels have to be closed.
    pub fn wait_at_rest(&self, limit: Duration) -> Result<(), String> {
        self.programs.wait_at_rest(Instant::now() + limit)
    }
}

impl Drop for GpuCard {
    fn drop(&mut self) {
        self.channels.iter().for_each(|channel| channel.stop());
        if let Err(e) = self.wait_at_rest(LAST) {
            eprintln!("guesthouse-vmm: {e}");
        }
    }
}
