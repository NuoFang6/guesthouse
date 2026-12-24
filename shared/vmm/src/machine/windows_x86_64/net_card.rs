// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! A Windows host's network card, virtio's or Hyper-V's. The VMM starts the net helper itself, as it is this same
//! program, and has no socket of its own. A VMM in a container can start nothing and is given one that runs.

use std::io;
use std::sync::Arc;

use kosm_bus_host::net::{NetHelperHandles, NetHelperSetup};

use super::vmbus::Vmbus;
use crate::devices::vmbus::netvsp::HyperVNetCard;
use crate::machine::{self, MachineConfig, PciSlotPlan};
use crate::mem::GuestMemory;
use crate::os::net_helper_handles;
use crate::pci::{PciBdf, PciBus};
use crate::traits::IrqChip;
use crate::virtio::{HelperNetCard, VirtioPciDevice};

#[derive(Clone)]
pub(super) enum NetCard {
    Virtio(Arc<HelperNetCard>),
    HyperV(Arc<HyperVNetCard>),
}

impl NetCard {
    pub(super) fn start_worker(&self) -> io::Result<()> {
        match self {
            Self::Virtio(card) => card.start_worker(),
            Self::HyperV(card) => card.start_worker(),
        }
    }

    /// A paused guest answers nobody, and its connections aren't to be given up for that.
    pub(super) fn set_paused(&self, paused: bool) {
        match self {
            Self::Virtio(card) => card.set_paused(paused),
            Self::HyperV(card) => card.set_paused(paused),
        }
    }

    /// The ports of this PC that lead to the guest, in the order they were asked for, and whether each is a
    /// UDP one. There are none here if somebody else started the helper, who has them.
    pub(super) fn bound_ports(&self) -> Vec<(u16, bool)> {
        match self {
            Self::Virtio(card) => card.bound_ports(),
            Self::HyperV(card) => card.bound_ports(),
        }
    }
}

/// Starts the machine's net helper, if it isn't given one, and puts its card on the bus. A process that
/// confines itself has to do this before. The card's thread is started with [`NetCard::start_worker`].
pub(super) fn add(
    cfg: &MachineConfig,
    slots: &PciSlotPlan,
    bus: &PciBus,
    mem: &Arc<GuestMemory>,
    irq_of: impl Fn(PciBdf) -> Arc<dyn IrqChip>,
    vmbus: Option<&Vmbus>,
) -> Result<Option<NetCard>, String> {
    if cfg.no_net {
        return Ok(None);
    }
    let card = match cfg.net_card {
        machine::NetCard::Virtio => {
            let Some(bdf) = slots.net_bdf else { return Ok(None) };
            let adopt = |handles| HelperNetCard::adopt(handles, cfg.mac, cfg.mtu);
            let card = Arc::new(over_a_helper(cfg, adopt, HelperNetCard::spawn)?);
            let device = VirtioPciDevice::new(bdf, card.clone(), Arc::clone(mem), irq_of(bdf));
            bus.add_device(Arc::new(device))?;
            NetCard::Virtio(card)
        }
        machine::NetCard::HyperV => {
            let vmbus = vmbus.ok_or("--net-card hyperv needs --hyperv on")?;
            let adopt = |handles| HyperVNetCard::adopt(handles, Arc::clone(mem), cfg.mac, cfg.mtu);
            let start = |setup: &NetHelperSetup| HyperVNetCard::spawn(Arc::clone(mem), setup);
            let card = Arc::new(over_a_helper(cfg, adopt, start)?);
            vmbus.add(card.clone()).map_err(|e| format!("put the network card on the VMBus: {e}"))?;
            NetCard::HyperV(card)
        }
    };
    for (forward, (port, udp)) in cfg.hostfwds.iter().zip(card.bound_ports()) {
        // Nobody knows the port yet that Windows picked.
        if forward.host_port == 0 {
            let kind = if udp { "udp" } else { "tcp" };
            eprintln!("guesthouse-vmm: 127.0.0.1:{port}/{kind} leads to the guest's {}", forward.guest_port);
        }
    }
    Ok(Some(card))
}

/// A card over the helper that the machine is given, or else over one that it starts.
fn over_a_helper<Card>(
    cfg: &MachineConfig,
    adopt: impl FnOnce(NetHelperHandles) -> io::Result<Card>,
    start: impl FnOnce(&NetHelperSetup) -> io::Result<Card>,
) -> Result<Card, String> {
    if let Some(option) = &cfg.net_helper_handles {
        return net_helper_handles(option).and_then(adopt).map_err(|e| format!("--net-helper-handles: {e}"));
    }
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
    start(&setup).map_err(|e| format!("the network: {e}"))
}
