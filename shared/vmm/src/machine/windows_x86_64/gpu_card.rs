// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! The PC's graphics card in a machine that is started with `--gpu-card`.

use std::sync::Arc;

use guesthouse_gpupv::pipe::Kernel;
use guesthouse_gpupv::{Place, Vendor, Which};

use super::MachineConfig;
use super::vmbus::Vmbus;
use crate::devices::gpupv_windows::{GpuCard, Setup};
use crate::hypervisor::whp::{WhpForeignMemory, WhpPartition};
use crate::machine::GpuCardChoice;
use crate::machine::q35::Q35Builder;
use crate::mem::GuestMemory;
use crate::os::gpu_starter_handles;
use crate::pci::PciBdf;

/// Puts the card on the PCI bus, and its channels on the VMBus. Each program of the guest that uses the card opens it
/// itself, in its own process. One more has tried that before.
pub(super) fn add(
    cfg: &MachineConfig,
    board: &Q35Builder,
    vmbus: Option<&Vmbus>,
    partition: &Arc<WhpPartition>,
    mem: &Arc<GuestMemory>,
) -> Result<Option<GpuCard>, String> {
    let Some(choice) = cfg.gpu_card else { return Ok(None) };
    // Whoever starts the VMM knows this line by its beginning, and may start the machine again without the card.
    let card = add_this(choice, cfg, board, vmbus, partition, mem);
    card.map(Some).map_err(|why| format!("the guest can't have the graphics card: {why}"))
}

fn add_this(
    choice: GpuCardChoice,
    cfg: &MachineConfig,
    board: &Q35Builder,
    vmbus: Option<&Vmbus>,
    partition: &Arc<WhpPartition>,
    mem: &Arc<GuestMemory>,
) -> Result<GpuCard, String> {
    let (Some(bdf), Some(vmbus), Some(bus)) =
        (board.plan.slots.gpupv_render_bdf, vmbus, &board.plan.acpi.vmbus)
    else {
        return Err("--gpu-card needs Hyper-V's VMBus".into());
    };
    let (kernel, vendor) = match choice {
        GpuCardChoice::Amd => (Kernel::Windows, Vendor::Amd),
        GpuCardChoice::Nvidia => (Kernel::Windows, Vendor::Nvidia),
        GpuCardChoice::StandIn => (Kernel::StandIn, Vendor::Amd),
    };
    let place = |at: PciBdf| Place { bus: at.bus.into(), device: at.dev.into(), function: at.func.into() };
    let handed = cfg.gpu_starter_handles.as_deref().map(gpu_starter_handles).transpose();
    let starter = handed.map_err(|e| format!("--gpu-starter-handles: {e}"))?;
    let mapper = WhpForeignMemory::new(Arc::clone(partition)).map_err(|e| format!("--gpu-card: {e}"))?;
    let card = GpuCard::new(Setup {
        which: Which { kernel, vendor, at: cfg.gpu_card_at.map(place) },
        starter,
        mapper: Arc::new(mapper),
        memory: Arc::clone(mem),
        window: bus.mmio_base..bus.mmio_base + bus.mmio_size,
        hold_in: cfg.gpu_hold_submissions.as_deref(),
        most_memory: cfg.gpu_memory_mb.map(|mb| mb << 20),
        bdf,
    })?;
    partition.set_lost_memory(card.lost_memory());
    card.try_card()?;
    for channel in card.channels() {
        vmbus.add(channel).map_err(|e| format!("put the graphics card on the VMBus: {e}"))?;
    }
    board.pci_bus.add_device(card.render())?;
    card.start()?;
    Ok(card)
}
