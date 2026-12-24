// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! The sound card of a machine that is given a way out for it (`--sound-sock`).

use std::sync::Arc;

use super::MachineConfig;
use crate::arch::x86_64::layout::GSI_PCIE_INTA;
use crate::machine::q35::Q35Builder;
use crate::mem::GuestMemory;
use crate::pci::{HdaConfig, HdaPci, SoundLink};

/// Puts the card on the bus, after the devices every host has. Whoever pauses the machine has to pause the
/// card too ([`HdaPci::set_paused`]).
pub(super) fn add_card(
    cfg: &MachineConfig,
    mem: &Arc<GuestMemory>,
    board: &Q35Builder,
) -> Result<Option<Arc<HdaPci>>, String> {
    let (Some(bdf), Some(path)) = (board.plan.slots.sound_bdf, &cfg.sound_sock) else { return Ok(None) };
    let link = SoundLink::connect(path).map_err(|e| format!("connect --sound-sock: {e}"))?;
    let intx_intid = GSI_PCIE_INTA + (u32::from(bdf.dev) % 4);
    let card = HdaConfig { bdf, intx_intid, has_microphone: cfg.sound_microphone };
    let card = HdaPci::new(&card, Arc::clone(mem), board.pci_irqs.for_device(bdf), Arc::new(link));
    let card = Arc::new(card);
    card.start_worker().map_err(|e| format!("start the sound card: {e}"))?;
    board.pci_bus.add_device(card.clone())?;
    Ok(Some(card))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hypervisor::whp::WhpPartition;
    use crate::hypervisor::whp::tests::one_at_a_time;
    use crate::machine::windows_x86_64::WindowsMachine;
    use crate::pci::PciDevice;
    use crate::skipped::skipped;
    use kosm_bus_host::packet_pipe::PacketPipe;
    use std::path::PathBuf;
    use std::time::Duration;

    #[test]
    fn a_machine_has_the_card_only_with_a_way_out_for_its_sound() {
        if WhpPartition::available().is_err() {
            skipped("no hypervisor");
            return;
        }
        let _turn = one_at_a_time();
        let folder = tempfile::tempdir().unwrap();
        let (code, vars) = (folder.path().join("code.fd"), folder.path().join("vars.fd"));
        std::fs::write(&code, [0xf4; 4096]).unwrap();
        std::fs::write(&vars, [0xff; 4096]).unwrap();
        let name = PathBuf::from(format!(r"\\.\pipe\guesthouse-test-machine-{}", std::process::id()));
        let silent = MachineConfig {
            memory_mb: 64,
            no_net: true,
            code_path: code,
            vars_path: vars,
            ..MachineConfig::default()
        };
        assert!(WindowsMachine::new(&silent).unwrap().sound.is_none());

        let cfg = MachineConfig { sound_sock: Some(name.clone()), sound_microphone: true, ..silent };
        let refused = WindowsMachine::new(&cfg).err().expect("nobody serves the pipe");
        assert!(refused.contains("--sound-sock"), "{refused}");

        let helper = PacketPipe::serve(&name).unwrap();
        let machine = WindowsMachine::new(&cfg).unwrap();
        assert!(helper.accept(Duration::ZERO).unwrap());
        assert_eq!(helper.receive(&mut [0; 16], Some(Duration::ZERO)).unwrap(), Some(4), "the VMM is there");
        let card = machine.sound.as_ref().unwrap();
        // As a guest finds it, by its place on the bus.
        assert_eq!(machine.board.pci_bus.config_read(card.bdf(), 0, 4), 0x293e_8086);
        // The helper ends with the machine.
        drop(machine);
        let ended = helper.receive(&mut [0; 16], Some(Duration::from_secs(5))).unwrap();
        assert_eq!(ended, Some(0));
    }
}
