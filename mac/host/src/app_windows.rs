// SPDX-License-Identifier: GPL-2.0-or-later
//! Control of the one viewer per VM. Only the viewer owns input and rmframes.
use std::collections::BTreeMap;
use std::io;
use std::os::unix::net::UnixDatagram;
use std::path::Path;

pub const CONTROL: &str = "apps.ctl";
pub const PINS: &str = "apps-dock.json";
pub const INITIAL: &str = "GUESTHOUSE_OPEN_APP";

/// First Windows package that retries a failed contiguous Kosmodrom allocation
/// with the smaller value table. Older guests can still run Osmose.
pub fn graphics_advice(installed: &str) -> Option<String> {
    let version = crate::driver_version::normalize_reported(installed)?;
    guesthouse_update_check::newer("0.3.242", &version).then(|| {
        format!(
            "Windows reports graphics driver {version}. If Notepad opens with a black editing area, \
             check Display for driver 0.3.242 or later."
        )
    })
}

pub fn pins(folder: &Path) -> BTreeMap<String, String> {
    std::fs::read(folder.join(PINS)).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
}

pub fn send(run: &Path, command: &str) -> io::Result<()> {
    let socket = UnixDatagram::unbound()?;
    socket.set_nonblocking(true)?;
    socket.send_to(command.as_bytes(), run.join(CONTROL))?;
    Ok(())
}
