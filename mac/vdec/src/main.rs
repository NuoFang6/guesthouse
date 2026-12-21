// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.0
//! Confine the decoder before it connects to QEMU or sees a byte from the guest.

#[cfg(target_os = "macos")]
use std::ffi::{CString, OsStr, c_char, c_int};
#[cfg(target_os = "macos")]
use std::os::unix::ffi::OsStrExt;

#[cfg(target_os = "macos")]
unsafe extern "C" {
    fn CFBundleGetMainBundle() -> *const std::ffi::c_void;
    fn guesthouse_vdec_main(argc: c_int, argv: *const *const c_char) -> c_int;
}

/// As in guesthouse_vdec.m, the last path wins and --socket takes even a name starting with '-'.
/// Optional --vdec-service names the VM-scoped pvg-host Mach port for zero-copy IOSurface handoff.
#[cfg(target_os = "macos")]
fn parse_args(args: &[CString]) -> (Option<&OsStr>, Option<&str>) {
    let mut path = None;
    let mut service: Option<&str> = None;
    let mut remaining = args.iter().skip(1);
    while let Some(arg) = remaining.next() {
        if arg.as_c_str() == c"--socket" {
            if let Some(value) = remaining.next() {
                path = Some(value);
            }
        } else if arg.as_c_str() == c"--vdec-service" {
            if let Some(value) = remaining.next() {
                if let Ok(text) = value.to_str()
                    && !text.is_empty()
                    && text.len() < 128
                    && text.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
                {
                    service = Some(text);
                }
            }
        } else if !arg.as_bytes().starts_with(b"-") {
            path = Some(arg);
        }
    }
    let Some(path) = path else {
        return (None, service);
    };
    let bytes = path.as_bytes();
    const CAPACITY: usize =
        size_of::<libc::sockaddr_un>() - std::mem::offset_of!(libc::sockaddr_un, sun_path);
    ((bytes.len() < CAPACITY).then(|| OsStr::from_bytes(bytes)), service)
}

#[cfg(all(test, target_os = "macos"))]
fn socket(args: &[CString]) -> Option<&OsStr> {
    parse_args(args).0
}

#[cfg(target_os = "macos")]
fn main() -> std::process::ExitCode {
    let args: Vec<_> =
        std::env::args_os().map(|arg| CString::new(arg.as_bytes()).expect("no zero byte in argv")).collect();
    let (sock, service) = parse_args(&args);
    if let Some(path) = sock {
        // IOSurface assumes the main bundle exists. Let CoreFoundation find it while it can
        // still read the executable's folder, even when running a build under the home folder.
        // SAFETY: the bundle belongs to CoreFoundation and we keep no reference to it.
        unsafe { CFBundleGetMainBundle() };
        guesthouse_helper_mac::jail::decode_with_service(std::path::Path::new(path), service);
    }
    // Leave the usage line and its exit code to the same entry as the standalone decoder.
    let mut argv: Vec<_> = args.iter().map(|arg| arg.as_ptr()).collect();
    argv.push(std::ptr::null());
    // SAFETY: the decoder only reads argv. The strings and the null-terminated array live until it returns.
    let code = unsafe { guesthouse_vdec_main(args.len() as c_int, argv.as_ptr()) };
    std::process::ExitCode::from(code as u8)
}

#[cfg(not(target_os = "macos"))]
fn main() -> std::process::ExitCode {
    eprintln!("guesthouse-vdec: video decode runs on a Mac only");
    std::process::ExitCode::FAILURE
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;

    fn selected(arguments: &[&[u8]]) -> Option<Vec<u8>> {
        let mut args = vec![CString::new("vdec").unwrap()];
        args.extend(arguments.iter().map(|arg| CString::new(*arg).unwrap()));
        socket(&args).map(|name| name.as_bytes().to_vec())
    }

    #[test]
    fn the_socket_is_the_one_the_decoder_will_connect_to() {
        assert_eq!(selected(&[b"--ignored", b"first", b"--socket", b"-last"]), Some(b"-last".to_vec()));
        assert_eq!(selected(&[b"--socket", b"first", b"second", b"--socket"]), Some(b"second".to_vec()));
        assert_eq!(selected(&[b"--socket", b"\xff"]), Some(vec![255]));
        assert_eq!(selected(&[b""]), Some(vec![]));
        assert_eq!(selected(&[&[b'x'; 103]]), Some(vec![b'x'; 103]));
        assert_eq!(selected(&[&[b'x'; 104]]), None);
        assert_eq!(selected(&[b"--socket"]), None);
    }
}
