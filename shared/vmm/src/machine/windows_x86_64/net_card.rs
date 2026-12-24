// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! A Windows host's network card. The VMM starts the net helper itself, as it is this same program, and has
//! no socket of its own. A VMM in a container can start nothing and is given one that runs.

use std::sync::Arc;

use kosm_bus_host::net::NetHelperSetup;

use crate::machine::{MachineConfig, PciSlotPlan};
use crate::mem::GuestMemory;
use crate::os::net_helper_handles;
use crate::pci::{PciBdf, PciBus};
use crate::traits::IrqChip;
use crate::virtio::{HelperNetCard, VirtioPciDevice};

/// Starts the machine's net helper, if it isn't given one, and puts its card on the bus. A process that
/// confines itself has to do this before. The card's thread is started with [`HelperNetCard::start_worker`].
pub(super) fn add(
    cfg: &MachineConfig,
    slots: &PciSlotPlan,
    bus: &PciBus,
    mem: &Arc<GuestMemory>,
    irq_of: impl Fn(PciBdf) -> Arc<dyn IrqChip>,
) -> Result<Option<Arc<HelperNetCard>>, String> {
    let Some(bdf) = slots.net_bdf else { return Ok(None) };
    let card = match &cfg.net_helper_handles {
        Some(option) => net_helper_handles(option)
            .and_then(|handles| HelperNetCard::adopt(handles, cfg.mac, cfg.mtu))
            .map_err(|e| format!("--net-helper-handles: {e}"))?,
        None => start(cfg)?,
    };
    let card = Arc::new(card);
    bus.add_device(Arc::new(VirtioPciDevice::new(bdf, card.clone(), Arc::clone(mem), irq_of(bdf))))?;
    Ok(Some(card))
}

fn start(cfg: &MachineConfig) -> Result<HelperNetCard, String> {
    if cfg.net_restrict && cfg.net_host_loopback {
        eprintln!(
            "guesthouse-vmm: --net-host-loopback 1 does nothing here, as --net-restrict 1 closes that way too"
        );
    }
    let setup = NetHelperSetup {
        mac: cfg.mac,
        mtu: cfg.mtu.into(),
        host_loopback: cfg.net_host_loopback,
        host_only: cfg.net_restrict,
        host_fwds: cfg.hostfwds.clone(),
    };
    let card = HelperNetCard::spawn(&setup).map_err(|e| format!("the network: {e}"))?;
    for (forward, (port, udp)) in cfg.hostfwds.iter().zip(card.bound_ports()) {
        // Nobody knows the port yet that Windows picked.
        if forward.host_port == 0 {
            let kind = if udp { "udp" } else { "tcp" };
            eprintln!("guesthouse-vmm: 127.0.0.1:{port}/{kind} leads to the guest's {}", forward.guest_port);
        }
    }
    Ok(card)
}
