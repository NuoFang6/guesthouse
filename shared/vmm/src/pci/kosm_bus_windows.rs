// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! The Kosm-Bus hub shares memory by file descriptor, so a Windows host has none.

use kosm_bus_host::KosmBusHost;

pub enum KosmBusPci {}

impl KosmBusPci {
    pub fn host(&self) -> &KosmBusHost {
        match *self {}
    }
}
