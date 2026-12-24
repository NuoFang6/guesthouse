// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! A guest that is held, as its machine is paused. It answers nothing, and after two minutes of that all its
//! connections would be cut. So their clock stands still with it.

use super::{ConnectionInstant, NetEngine};
use smoltcp::time::Instant as SmolInstant;

pub(super) struct Held {
    since: ConnectionInstant,
    /// What the clock of the connections says until the guest goes on.
    pub(super) time: SmolInstant,
}

impl NetEngine {
    /// Stops the clock of the connections with the guest, or has it go on where it was.
    pub(super) fn look_whether_the_guest_is_held(&mut self) {
        let is_held = self.tx_rings.as_ref().expect("tx_rings present").guest_is_held();
        match (&self.held, is_held) {
            (None, true) => {
                self.held = Some(Held { since: ConnectionInstant::now(), time: self.smol_now() });
            }
            (Some(held), false) => {
                let stood = held.since.elapsed();
                self.held = None;
                self.start_time += stood;
                for conn in self.tcp_conns.values_mut() {
                    // Of one that something came for meanwhile this is ahead, which counts as just now.
                    conn.last_activity += stood;
                    if let Some(pending) = &mut conn.pending_syn {
                        pending.deadline += stood;
                    }
                }
                for entry in self.udp_by_id.values_mut() {
                    entry.last_used += stood;
                }
            }
            _ => {}
        }
    }
}
