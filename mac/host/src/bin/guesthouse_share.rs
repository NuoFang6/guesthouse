// SPDX-License-Identifier: GPL-2.0-or-later
//! One WebDAV server in a machine's private run folder. With no arguments this
//! still serves one connection on stdin/stdout for older QEMU builds.

#[cfg(target_os = "macos")]
fn listen(socket: &std::ffi::OsStr) -> std::io::Result<()> {
    use guesthouse_share_core::{Access, MOST_QUIET, Share};
    use std::env;
    use std::io::{BufReader, Error, ErrorKind};
    use std::os::unix::net::UnixListener;
    use std::sync::Arc;

    // Windows Explorer can open dozens of connections in a burst. Bound both
    // the number of workers and how long a stalled reader or writer holds one.
    const MAX_CONNECTIONS: usize = 128;
    let root = env::var_os("SHARE").ok_or_else(|| Error::other("missing SHARE"))?;
    let key = env::var("SHARE_KEY").unwrap_or_default();
    let access = env::var("SHARE_ACCESS")
        .ok()
        .as_deref()
        .and_then(Access::from_word)
        .ok_or_else(|| Error::other("invalid SHARE_ACCESS"))?;
    // Open the folder once, before publishing the socket. Each worker gets
    // its own HTTP parser, reader and writer, sharing only the immutable root and policy.
    let share = Arc::new(Share::new(root.as_ref(), &key, access)?);
    let listener = UnixListener::bind(socket)?;
    for incoming in listener.incoming() {
        let stream = match incoming {
            Ok(stream) => stream,
            Err(error) if matches!(error.kind(), ErrorKind::Interrupted | ErrorKind::ConnectionAborted) => {
                continue;
            }
            Err(error) => return Err(error),
        };
        // Only this loop creates references. One belongs to the listener.
        if Arc::strong_count(&share) > MAX_CONNECTIONS
            || stream.set_read_timeout(Some(MOST_QUIET)).is_err()
            || stream.set_write_timeout(Some(MOST_QUIET)).is_err()
        {
            continue;
        }
        let share = Arc::clone(&share);
        let _ = std::thread::Builder::new().spawn(move || {
            // A disconnected client ends this request only. Never log URLs with the share key.
            let _ = share.serve(BufReader::new(&stream), &stream);
        });
    }
    Ok(())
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
