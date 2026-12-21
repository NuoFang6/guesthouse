// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.0
//! One WebDAV server in a machine's private run folder. With no arguments this
//! still serves one connection on stdin/stdout for older QEMU builds.

#[cfg(target_os = "macos")]
fn listen(socket: &std::ffi::OsStr) -> std::io::Result<()> {
    use guesthouse_share_core::{Access, Share, serve_listener};
    use std::env;
    use std::io::Error;
    use std::os::unix::net::UnixListener;

    let key = env::var("SHARE_KEY").unwrap_or_default();
    let (access, quarantine) = env::var("SHARE_ACCESS")
        .ok()
        .as_deref()
        .and_then(Access::policy)
        .ok_or_else(|| Error::other("invalid SHARE_ACCESS"))?;
    // Open the folder once, before publishing the socket.
    let share = if let Ok(encoded) = env::var("SHARE_MAC_FOLDERS") {
        let grants: Vec<guesthouse_core::share::folders::Grant> = serde_json::from_str(&encoded)?;
        guesthouse_core::share::folders::open(&key, &grants)?
    } else {
        let root = env::var_os("SHARE").ok_or_else(|| Error::other("missing SHARE"))?;
        Share::new(root.as_ref(), &key, access)?
    }
    .with_quarantine(quarantine)
    .with_drive_status(env::var_os("SHARE_DRIVE_STATUS").map(Into::into));
    serve_listener(share, &UnixListener::bind(socket)?)
}

#[cfg(target_os = "macos")]
fn main() -> std::process::ExitCode {
    use std::process::ExitCode;
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    match args.as_slice() {
        [] => guesthouse_share_core::run_stdio(),
        [arg] if arg == "--help" => {
            println!("guesthouse-share --socket PATH");
            ExitCode::SUCCESS
        }
        [arg, socket] if arg == "--socket" => match listen(socket) {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => {
                eprintln!("guesthouse-share: {error}");
                ExitCode::FAILURE
            }
        },
        _ => ExitCode::from(2),
    }
}

#[cfg(not(target_os = "macos"))]
fn main() -> std::process::ExitCode {
    eprintln!("guesthouse-share runs on macOS only.");
    std::process::ExitCode::FAILURE
}
