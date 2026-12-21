// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.0
//! Linux processor and memory switches applied at the next boot.

use super::{find, update_settings_json};
use std::path::Path;

/// Turns a Linux machine's x86 memory ordering (`tso`) on or off. Read when the machine starts, so
/// it counts from the next start; a machine of another kind has no such switch.
pub fn set_tso(machines: &Path, id: &str, on: bool) -> Result<(), String> {
    set_linux_switch(machines, id, "tso", on)
}

/// Turns a Linux machine's giving of its free memory back to the Mac (`memory_give_back`) on or
/// off. Read when the machine starts, so it counts from the next start; a machine of another kind
/// has no such switch.
pub fn set_memory_give_back(machines: &Path, id: &str, on: bool) -> Result<(), String> {
    set_linux_switch(machines, id, "memory_give_back", on)
}

fn set_linux_switch(machines: &Path, id: &str, key: &str, on: bool) -> Result<(), String> {
    if find(machines, id)?.kind != crate::launch::LINUX {
        return Err("Only a Linux machine has this setting.".into());
    }
    update_settings_json(machines, id, |settings| {
        settings[key] = on.into();
        Ok(())
    })
}
