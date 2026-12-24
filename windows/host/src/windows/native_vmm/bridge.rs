//! A machine on a network of this PC's, with an address of its own there. Its card is on a port of Hyper-V's
//! virtual switch, which HCN has bound to one of this PC's adapters, the same that a machine on Hyper-V gets.
//! Only an administrator or the system may plug one in, so it's done here, and the program beside the VMM that
//! passes the frames on gets the card's handle and nothing else.

use super::super::boot::bridged_network;
use crate::events::Sink;
use crate::identity::MachineId;
use guesthouse_hcs::network::GUID;
use guesthouse_hcs::switch_port::SwitchPort;
use std::fmt::Debug;
use std::os::windows::io::BorrowedHandle;
use std::sync::Arc;

/// Whether a bridged machine may start. **This is the one place that switches it on.**
///
/// It's off until it has been tried on a real network. What the switch is asked for is in none of Microsoft's
/// documents, and making one cuts this PC's own connection for a moment.
const MAY_BRIDGE: bool = false;

/// What plugs a machine's card into a network of this PC's.
pub trait Switch: Debug + Send + Sync {
    /// Plugs a card with the address `mac` into the network that this PC's `adapter` is on.
    fn plug(
        &self,
        adapter: &str,
        machine: MachineId,
        mac: [u8; 6],
        sink: &dyn Sink,
    ) -> Result<Box<dyn Plugged>, String>;
}

/// A card that is plugged in for as long as this is held.
pub trait Plugged: Send {
    /// Where its frames are read and written, open for overlapped use.
    fn card(&self) -> BorrowedHandle<'_>;
}

/// Windows' own, if it may be used.
pub(super) fn installed() -> Option<Arc<dyn Switch>> {
    MAY_BRIDGE.then(|| Arc::new(HyperVs) as Arc<dyn Switch>)
}

#[derive(Debug)]
pub(super) struct HyperVs;

impl Switch for HyperVs {
    fn plug(
        &self,
        adapter: &str,
        machine: MachineId,
        mac: [u8; 6],
        sink: &dyn Sink,
    ) -> Result<Box<dyn Plugged>, String> {
        let network = bridged_network(adapter, sink)?;
        let port = SwitchPort::plug(&network, &GUID::from_u128(machine.0), mac);
        port.map(|port| Box::new(port) as Box<dyn Plugged>).map_err(|error| error.to_string())
    }
}

impl Plugged for SwitchPort {
    fn card(&self) -> BorrowedHandle<'_> {
        SwitchPort::card(self)
    }
}
