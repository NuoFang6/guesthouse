//! Launches `guesthouse-viewer.exe --mcp-pipe <PIPE>` in the user's session with the same
//! S4U token and socket handoff as the live viewer, returning the unique named pipe path.

use windows_sys::Win32::Security::Cryptography::{BCRYPT_USE_SYSTEM_PREFERRED_RNG, BCryptGenRandom};

/// Generates a unique per-session pipe name and starts `guesthouse-viewer.exe --mcp-pipe <PIPE>`.
pub fn open(id: &str, name: &str, linux: bool, card: Option<&str>) -> Result<String, String> {
    let pipe = random_pipe_name()?;
    let mut args: Vec<&str> =
        if linux { vec!["--mcp-pipe", &pipe, "--linux"] } else { vec!["--mcp-pipe", &pipe] };
    super::viewer::push_card_arg(&mut args, card);
    super::viewer::open_with_args(id, name, linux, &args)?;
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
