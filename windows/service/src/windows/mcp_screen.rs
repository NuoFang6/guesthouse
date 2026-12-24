//! Launches `guesthouse-viewer.exe --mcp-pipe <PIPE>` in the user's session with the same
//! S4U token and socket handoff as the live viewer, returning the unique named pipe path.

use windows_sys::Win32::Security::Cryptography::{BCRYPT_USE_SYSTEM_PREFERRED_RNG, BCryptGenRandom};

use super::shown::By;
use super::viewer::{Machine, SHOWN, open_with_args, push_card_arg};

/// Has the viewer serve an MCP client on a pipe, and show no window.
pub(super) const MCP_PIPE: &str = "--mcp-pipe";

/// Generates a unique per-session pipe name and starts `guesthouse-viewer.exe --mcp-pipe <PIPE>`.
pub fn open(machine: Machine, card: Option<&str>) -> Result<String, String> {
    let (name, own_vmm) = (machine.name, machine.own_vmm.is_some());
    // On Hyper-V each has the screen for itself.
    let begun = own_vmm.then(|| SHOWN.begin(name, By::Mcp, true)).transpose().map_err(|_| {
        format!(
            "Another MCP client has {name}'s screen, and Guesthouse's own VMM shows it to one at a time. Close \
             that first."
        )
    })?;
    let pipe = random_pipe_name()?;
    let mut args: Vec<&str> =
        if machine.linux { vec![MCP_PIPE, &pipe, "--linux"] } else { vec![MCP_PIPE, &pipe] };
    push_card_arg(&mut args, card);
    open_with_args(machine, &args, begun.as_ref())?;
    Ok(pipe)
}

fn random_pipe_name() -> Result<String, String> {
    let mut bytes = [0u8; 8];
    // SAFETY: fills an 8-byte stack buffer using the system preferred CSPRNG.
    let status = unsafe {
        BCryptGenRandom(
            std::ptr::null_mut(),
            bytes.as_mut_ptr(),
            bytes.len() as u32,
            BCRYPT_USE_SYSTEM_PREFERRED_RNG,
        )
    };
    if status != 0 {
        return Err(format!("generating MCP pipe name failed: {status:#010x}"));
    }
    let hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    Ok(format!(r"\\.\pipe\guesthouse-mcp-{hex}"))
}
