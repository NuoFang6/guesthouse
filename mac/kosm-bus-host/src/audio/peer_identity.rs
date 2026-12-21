// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.0
//! macOS kernel-direct peer code-identity verification for `<run_dir>/mic.sock`.
//!
//! Uses `getsockopt(SOL_LOCAL, LOCAL_PEERTOKEN / LOCAL_PEERPID)` and Darwin's pure kernel
//! `csops_audittoken(2)` syscall (`CS_OPS_STATUS`, `CS_OPS_TEAMID`, `CS_OPS_IDENTITY`),
//! requiring zero `Security.framework` Mach IPC and zero filesystem reads so peer
//! verification works identically inside `(deny default)` `plans::audio_helper` Seatbelt.

use crate::shm::verify_peer_uid;
use std::ffi::{c_int, c_uint, c_void};
use std::io;
use std::mem::size_of;
use std::os::fd::RawFd;

const SOL_LOCAL: c_int = 0;
const LOCAL_PEERPID: c_int = 0x002;
const LOCAL_PEERTOKEN: c_int = 0x006;

const CS_OPS_STATUS: c_uint = 0;
const CS_OPS_IDENTITY: c_uint = 11;
const CS_OPS_TEAMID: c_uint = 14;

pub(super) const CS_VALID: u32 = 0x0000_0001;
pub(super) const CS_ADHOC: u32 = 0x0000_0002;
pub(super) const CS_RUNTIME: u32 = 0x0001_0000;
pub(super) const CS_DEBUGGED: u32 = 0x1000_0000;

/// Code-signing identifiers permitted to stream host microphone PCM over `mic.sock`
/// when running as a Team-ID-signed release/distribution build.
pub(super) const MIC_ALLOWED_SIGNING_IDS: &[&str] =
    &["com.ruxn.guesthouse.screen", "com.ruxn.guesthouse", "com.ruxn.guesthouse.agent"];

/// Darwin `audit_token_t` (`val[1]` = effective UID, `val[5]` = PID, `val[7]` = pidversion).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct AuditToken {
    pub(super) val: [u32; 8],
}

impl AuditToken {
    #[inline]
    pub(super) fn euid(self) -> libc::uid_t {
        self.val[1] as libc::uid_t
    }

    #[inline]
    pub(super) fn pid(self) -> libc::pid_t {
        self.val[5] as libc::pid_t
    }
}

/// Kernel-reported code-signing attributes for a connected `AF_UNIX` peer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct PeerCodeIdentity {
    pub(super) status: u32,
    pub(super) team_id: Option<String>,
    pub(super) signing_id: Option<String>,
}

unsafe extern "C" {
    fn csops(pid: libc::pid_t, ops: c_uint, useraddr: *mut c_void, usersize: libc::size_t) -> c_int;
    fn csops_audittoken(
        pid: libc::pid_t,
        ops: c_uint,
        useraddr: *mut c_void,
        usersize: libc::size_t,
        token: *mut AuditToken,
    ) -> c_int;
}

/// Extracts `(peer_pid, audit_token)` from a connected macOS `AF_UNIX` socket via
/// `LOCAL_PEERTOKEN` and `LOCAL_PEERPID`, verifying that both report the same live PID.
pub(super) fn peer_audit_token(fd: RawFd) -> io::Result<(libc::pid_t, AuditToken)> {
    let mut token = AuditToken::default();
    let mut tok_len = size_of::<AuditToken>() as libc::socklen_t;
    // SAFETY: `fd` is a connected AF_UNIX socket; `token` is writable for `tok_len` bytes.
    if unsafe { libc::getsockopt(fd, SOL_LOCAL, LOCAL_PEERTOKEN, (&raw mut token).cast(), &raw mut tok_len) }
        < 0
    {
        return Err(io::Error::last_os_error());
    }
    if tok_len as usize != size_of::<AuditToken>() {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "short LOCAL_PEERTOKEN response"));
    }

    let mut peer_pid: libc::pid_t = 0;
    let mut pid_len = size_of::<libc::pid_t>() as libc::socklen_t;
    // SAFETY: `fd` is a connected AF_UNIX socket; `peer_pid` is writable for `pid_len` bytes.
    if unsafe { libc::getsockopt(fd, SOL_LOCAL, LOCAL_PEERPID, (&raw mut peer_pid).cast(), &raw mut pid_len) }
        < 0
    {
        return Err(io::Error::last_os_error());
    }
    if pid_len as usize != size_of::<libc::pid_t>() || peer_pid <= 0 || token.pid() != peer_pid {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "LOCAL_PEERPID and LOCAL_PEERTOKEN PID mismatch",
        ));
    }
    Ok((peer_pid, token))
}

/// Parses XNU's `CS_GenericBlob`-framed string returned by `CS_OPS_IDENTITY` / `CS_OPS_TEAMID`:
/// `[magic: be u32][length: be u32][utf-8 payload + NUL]`.
pub(super) fn parse_csops_string_blob(buf: &[u8]) -> Option<String> {
    if buf.len() < 8 {
        return None;
    }
    let total_len = u32::from_be_bytes([buf[4], buf[5], buf[6], buf[7]]) as usize;
    if total_len <= 8 || total_len > buf.len() {
        return None;
    }
    let payload = &buf[8..total_len];
    let str_end = payload.iter().position(|&b| b == 0).unwrap_or(payload.len());
    let s = std::str::from_utf8(&payload[..str_end]).ok()?;
    if s.is_empty() { None } else { Some(s.to_owned()) }
}

/// Queries this process's own Apple Team ID directly from XNU (`CS_OPS_TEAMID`).
/// Returns `None` for unsigned or ad-hoc dev/test builds.
pub(super) fn query_self_team_id() -> Option<String> {
    let mut buf = [0u8; 64];
    // SAFETY: `getpid` is always safe; `buf` is writable for `buf.len()` bytes.
    let rc = unsafe { csops(libc::getpid(), CS_OPS_TEAMID, buf.as_mut_ptr().cast(), buf.len()) };
    if rc == 0 { parse_csops_string_blob(&buf) } else { None }
}

fn query_peer_csops_string(
    peer_pid: libc::pid_t,
    mut token: AuditToken,
    op: c_uint,
    buf: &mut [u8],
) -> io::Result<Option<String>> {
    // SAFETY: `buf` is writable for `buf.len()` bytes and `token` is a valid `AuditToken`.
    let rc = unsafe { csops_audittoken(peer_pid, op, buf.as_mut_ptr().cast(), buf.len(), &raw mut token) };
    if rc == 0 {
        return Ok(parse_csops_string_blob(buf));
    }
    let err = io::Error::last_os_error();
    if err.raw_os_error() == Some(libc::ENOENT) {
        return Ok(None);
    }
    Err(err)
}

/// Queries the peer's kernel code-signing status, Team ID, and signing ID atomically bound
/// to its `audit_token_t` (immune to PID reuse).
pub(super) fn query_peer_code_identity(
    peer_pid: libc::pid_t,
    mut token: AuditToken,
) -> io::Result<PeerCodeIdentity> {
    let mut status: u32 = 0;
    // SAFETY: `status` is a writable `u32` and `token` is a valid `AuditToken`.
    if unsafe {
        csops_audittoken(peer_pid, CS_OPS_STATUS, (&raw mut status).cast(), size_of::<u32>(), &raw mut token)
    } < 0
    {
        return Err(io::Error::last_os_error());
    }

    let mut team_buf = [0u8; 64];
    let team_id = query_peer_csops_string(peer_pid, token, CS_OPS_TEAMID, &mut team_buf)?;

    let mut id_buf = [0u8; 512];
    let signing_id = query_peer_csops_string(peer_pid, token, CS_OPS_IDENTITY, &mut id_buf)?;

    Ok(PeerCodeIdentity { status, team_id, signing_id })
}

/// Evaluates the `mic.sock` peer identity policy:
/// - Always requires `peer_euid == expected_uid`.
/// - When `self_team_id` is non-empty (signed release/distribution build), requires a valid
///   non-ad-hoc signature with Hardened Runtime and no debugger attached (`CS_VALID`, `!CS_ADHOC`,
///   `CS_RUNTIME`, `!CS_DEBUGGED`), exact Team ID match, and a signing ID present in
///   `allowed_signing_ids`.
/// - When `self_team_id` is `None` (ad-hoc/unsigned dev or test build), accepts once
///   `LOCAL_PEERTOKEN`, `csops_audittoken`, and same-UID verification have succeeded.
pub(super) fn evaluate_mic_peer_policy(
    expected_uid: libc::uid_t,
    self_team_id: Option<&str>,
    peer_euid: libc::uid_t,
    peer: &PeerCodeIdentity,
    allowed_signing_ids: &[&str],
) -> io::Result<()> {
    if peer_euid != expected_uid {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("mic peer audit_token euid {peer_euid} != expected {expected_uid}"),
        ));
    }
    let Some(expected_team) = self_team_id.filter(|t| !t.is_empty()) else {
        return Ok(());
    };
    if (peer.status & CS_VALID) == 0 || (peer.status & CS_ADHOC) != 0 {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("mic peer code signature invalid or ad-hoc (status=0x{:08x})", peer.status),
        ));
    }
    if (peer.status & CS_RUNTIME) == 0 {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("mic peer missing CS_RUNTIME hardened runtime (status=0x{:08x})", peer.status),
        ));
    }
    if (peer.status & CS_DEBUGGED) != 0 {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("mic peer has CS_DEBUGGED set (status=0x{:08x})", peer.status),
        ));
    }
    if peer.team_id.as_deref() != Some(expected_team) {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "mic peer Team ID does not match host Team ID",
        ));
    }
    let Some(signing_id) = peer.signing_id.as_deref() else {
        return Err(io::Error::new(io::ErrorKind::PermissionDenied, "mic peer missing signing identifier"));
    };
    if !allowed_signing_ids.contains(&signing_id) {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("mic peer signing identifier '{signing_id}' not allowlisted"),
        ));
    }
    Ok(())
}

/// Verifies a connected `mic.sock` peer via `getpeereid`, `LOCAL_PEERTOKEN`, `LOCAL_PEERPID`,
/// and kernel `csops_audittoken` (`CS_OPS_STATUS`, `CS_OPS_TEAMID`, `CS_OPS_IDENTITY`).
pub(super) fn verify_mic_peer(fd: RawFd, expected_uid: libc::uid_t) -> io::Result<()> {
    verify_peer_uid(fd, expected_uid)?;
    let (peer_pid, token) = peer_audit_token(fd)?;
    let peer_identity = query_peer_code_identity(peer_pid, token)?;
    let self_team = query_self_team_id();
    evaluate_mic_peer_policy(
        expected_uid,
        self_team.as_deref(),
        token.euid(),
        &peer_identity,
        MIC_ALLOWED_SIGNING_IDS,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::mic::MicIngest;
    use std::io::{Read, Write};
    use std::os::fd::AsRawFd;
    use std::os::unix::net::UnixStream;
    use std::path::PathBuf;
    use std::process::{Command, Stdio};
    use std::sync::atomic::{AtomicU64, Ordering};

    const SB_CHILD_DIR_ENV: &str = "GH_MIC_CSOPS_SB_DIR";

    #[test]
    fn peer_audit_token_and_csops_audittoken_on_live_unix_pair() {
        let (a, _b) = UnixStream::pair().expect("UnixStream::pair");
        // SAFETY: `geteuid` and `getpid` are always safe.
        let my_uid = unsafe { libc::geteuid() };
        let my_pid = unsafe { libc::getpid() };

        let (peer_pid, token) = peer_audit_token(a.as_raw_fd()).expect("extract LOCAL_PEERTOKEN");
        assert_eq!(peer_pid, my_pid);
        assert_eq!(token.pid(), my_pid);
        assert_eq!(token.euid(), my_uid);

        let ident = query_peer_code_identity(peer_pid, token).expect("query csops_audittoken");
        assert_ne!(
            ident.status & CS_VALID,
            0,
            "test binary should have CS_VALID set: 0x{:08x}",
            ident.status
        );
        assert!(ident.signing_id.as_deref().is_some_and(|s| !s.is_empty()), "expected non-empty signing_id");

        verify_mic_peer(a.as_raw_fd(), my_uid).expect("same-process peer must verify");
        assert_eq!(
            verify_mic_peer(a.as_raw_fd(), my_uid.wrapping_add(1)).unwrap_err().kind(),
            io::ErrorKind::PermissionDenied
        );
    }

    #[test]
    fn csops_string_blob_parser_handles_valid_and_malformed_inputs() {
        let mut valid = Vec::new();
        valid.extend_from_slice(&0u32.to_be_bytes());
        valid.extend_from_slice(&(8u32 + 11).to_be_bytes());
        valid.extend_from_slice(b"ABCDE12345\0");
        assert_eq!(parse_csops_string_blob(&valid).as_deref(), Some("ABCDE12345"));

        // Too short, length <= 8, length > buffer, or empty payload all return None.
        assert_eq!(parse_csops_string_blob(&[0u8; 4]), None);
        assert_eq!(parse_csops_string_blob(&[0, 0, 0, 0, 0, 0, 0, 8]), None);
        assert_eq!(parse_csops_string_blob(&[0, 0, 0, 0, 0, 0, 1, 0, b'A', 0]), None);
        assert_eq!(parse_csops_string_blob(&[0, 0, 0, 0, 0, 0, 0, 9, 0]), None);
    }

    #[test]
    fn mic_peer_policy_enforces_team_id_cs_flags_and_allowlist() {
        let uid = 501 as libc::uid_t;
        let team = "TEAM123456";

        // Signed build: all 3 allowlisted signing IDs with matching Team ID + CS_VALID | CS_RUNTIME succeed.
        for &allowed in MIC_ALLOWED_SIGNING_IDS {
            let peer = PeerCodeIdentity {
                status: CS_VALID | CS_RUNTIME,
                team_id: Some(team.to_owned()),
                signing_id: Some(allowed.to_owned()),
            };
            evaluate_mic_peer_policy(uid, Some(team), uid, &peer, MIC_ALLOWED_SIGNING_IDS)
                .unwrap_or_else(|e| panic!("allowlisted '{allowed}' should pass: {e}"));
        }

        // Signed build: wrong Team ID rejected.
        let wrong_team = PeerCodeIdentity {
            status: CS_VALID | CS_RUNTIME,
            team_id: Some("EVIL999999".to_owned()),
            signing_id: Some("com.ruxn.guesthouse.screen".to_owned()),
        };
        assert_eq!(
            evaluate_mic_peer_policy(uid, Some(team), uid, &wrong_team, MIC_ALLOWED_SIGNING_IDS)
                .unwrap_err()
                .kind(),
            io::ErrorKind::PermissionDenied
        );

        // Signed build: missing Team ID (ad-hoc attacker spoofing signing ID) rejected.
        let spoof_adhoc = PeerCodeIdentity {
            status: CS_VALID | CS_RUNTIME,
            team_id: None,
            signing_id: Some("com.ruxn.guesthouse.screen".to_owned()),
        };
        assert_eq!(
            evaluate_mic_peer_policy(uid, Some(team), uid, &spoof_adhoc, MIC_ALLOWED_SIGNING_IDS)
                .unwrap_err()
                .kind(),
            io::ErrorKind::PermissionDenied
        );

        // Signed build: matching Team ID but non-allowlisted signing ID rejected.
        let unlisted_id = PeerCodeIdentity {
            status: CS_VALID | CS_RUNTIME,
            team_id: Some(team.to_owned()),
            signing_id: Some("com.ruxn.guesthouse.unlisted".to_owned()),
        };
        assert_eq!(
            evaluate_mic_peer_policy(uid, Some(team), uid, &unlisted_id, MIC_ALLOWED_SIGNING_IDS)
                .unwrap_err()
                .kind(),
            io::ErrorKind::PermissionDenied
        );

        // Signed build: missing CS_VALID, CS_ADHOC set, missing CS_RUNTIME, or CS_DEBUGGED set rejected.
        let invalid_cs = PeerCodeIdentity {
            status: CS_RUNTIME,
            team_id: Some(team.to_owned()),
            signing_id: Some("com.ruxn.guesthouse.screen".to_owned()),
        };
        assert_eq!(
            evaluate_mic_peer_policy(uid, Some(team), uid, &invalid_cs, MIC_ALLOWED_SIGNING_IDS)
                .unwrap_err()
                .kind(),
            io::ErrorKind::PermissionDenied
        );
        let adhoc_flag = PeerCodeIdentity {
            status: CS_VALID | CS_RUNTIME | CS_ADHOC,
            team_id: Some(team.to_owned()),
            signing_id: Some("com.ruxn.guesthouse.screen".to_owned()),
        };
        assert_eq!(
            evaluate_mic_peer_policy(uid, Some(team), uid, &adhoc_flag, MIC_ALLOWED_SIGNING_IDS)
                .unwrap_err()
                .kind(),
            io::ErrorKind::PermissionDenied
        );
        let missing_runtime = PeerCodeIdentity {
            status: CS_VALID,
            team_id: Some(team.to_owned()),
            signing_id: Some("com.ruxn.guesthouse.screen".to_owned()),
        };
        assert_eq!(
            evaluate_mic_peer_policy(uid, Some(team), uid, &missing_runtime, MIC_ALLOWED_SIGNING_IDS)
                .unwrap_err()
                .kind(),
            io::ErrorKind::PermissionDenied
        );
        let debugged_peer = PeerCodeIdentity {
            status: CS_VALID | CS_RUNTIME | CS_DEBUGGED,
            team_id: Some(team.to_owned()),
            signing_id: Some("com.ruxn.guesthouse.screen".to_owned()),
        };
        assert_eq!(
            evaluate_mic_peer_policy(uid, Some(team), uid, &debugged_peer, MIC_ALLOWED_SIGNING_IDS)
                .unwrap_err()
                .kind(),
            io::ErrorKind::PermissionDenied
        );

        // Signed build: mismatched euid rejected even with matching Team ID & signing ID.
        let good_peer = PeerCodeIdentity {
            status: CS_VALID | CS_RUNTIME,
            team_id: Some(team.to_owned()),
            signing_id: Some("com.ruxn.guesthouse.screen".to_owned()),
        };
        assert_eq!(
            evaluate_mic_peer_policy(uid, Some(team), uid + 1, &good_peer, MIC_ALLOWED_SIGNING_IDS)
                .unwrap_err()
                .kind(),
            io::ErrorKind::PermissionDenied
        );

        // Unsigned/dev build (self_team_id = None): same UID passes, foreign UID fails.
        evaluate_mic_peer_policy(uid, None, uid, &spoof_adhoc, MIC_ALLOWED_SIGNING_IDS)
            .expect("dev build accepts same-UID peer");
        assert_eq!(
            evaluate_mic_peer_policy(uid, None, uid + 1, &spoof_adhoc, MIC_ALLOWED_SIGNING_IDS)
                .unwrap_err()
                .kind(),
            io::ErrorKind::PermissionDenied
        );
    }

    #[test]
    fn csops_audittoken_and_mic_peer_verification_work_inside_audio_helper_seatbelt() {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let dir = PathBuf::from(format!(
            "/tmp/kaud_csops_sb_{}_{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp dir");
        let mic_sock = dir.join("mic.sock");

        let exe = std::env::current_exe().expect("current_exe");
        let mut child = Command::new(exe)
            .args([
                "--exact",
                "audio::peer_identity::tests::csops_audio_helper_seatbelt_child",
                "--nocapture",
            ])
            .env(SB_CHILD_DIR_ENV, &dir)
            .stdout(Stdio::piped())
            .spawn()
            .expect("spawn audio_helper Seatbelt child");

        let mut out = child.stdout.take().expect("child stdout");
        let mut acc = Vec::new();
        let mut chunk = [0u8; 256];
        let mut ready = false;
        while acc.len() < 4096 {
            let n = out.read(&mut chunk).unwrap_or(0);
            if n == 0 {
                break;
            }
            acc.extend_from_slice(&chunk[..n]);
            if acc.windows(b"AUDIO_HELPER_SB_READY".len()).any(|w| w == b"AUDIO_HELPER_SB_READY") {
                ready = true;
                break;
            }
        }
        assert!(ready, "child did not reach AUDIO_HELPER_SB_READY");

        // Connect cross-process to the Seatbelt-jailed MicIngest so it verifies a DIFFERENT PID
        // using LOCAL_PEERTOKEN + LOCAL_PEERPID + csops_audittoken inside plans::audio_helper!
        let mut viewer = UnixStream::connect(&mic_sock).expect("connect mic.sock");
        viewer.write_all(&[1u8, 2, 3, 4]).unwrap();

        let status = child.wait().expect("wait child");
        drop(viewer);
        let _ = std::fs::remove_dir_all(&dir);
        assert!(status.success(), "csops_audittoken inside plans::audio_helper Seatbelt failed: {status}");
    }

    #[test]
    fn csops_audio_helper_seatbelt_child() {
        let Ok(dir_env) = std::env::var(SB_CHILD_DIR_ENV) else {
            return;
        };
        let dir = PathBuf::from(dir_env);
        let mic_sock = dir.join("mic.sock");

        // Bind mic.sock BEFORE entering plans::audio_helper Seatbelt (matching kosm_helper.rs).
        let mut mic = MicIngest::bind(mic_sock.clone()).expect("bind mic.sock");
        let real_mic = std::fs::canonicalize(&dir).expect("canon dir").join("mic.sock");

        let plan = guesthouse_jail::macos::plans::audio_helper(&[real_mic.as_path()])
            .expect("build audio_helper plan");
        guesthouse_jail::macos::apply(&plan).expect("apply audio_helper Seatbelt");

        // Confirm Seatbelt denies arbitrary file reads.
        assert_eq!(std::fs::File::open("/etc/passwd").unwrap_err().kind(), io::ErrorKind::PermissionDenied);

        // 1. Live UnixStream::pair() verification inside plans::audio_helper Seatbelt.
        // SAFETY: `geteuid` and `getpid` are always safe.
        let my_uid = unsafe { libc::geteuid() };
        let my_pid = unsafe { libc::getpid() };
        let (a, _b) = UnixStream::pair().expect("UnixStream::pair inside Seatbelt");
        let (pair_pid, pair_tok) = peer_audit_token(a.as_raw_fd()).expect("LOCAL_PEERTOKEN inside Seatbelt");
        assert_eq!(pair_pid, my_pid);
        let pair_id =
            query_peer_code_identity(pair_pid, pair_tok).expect("csops_audittoken(self) inside Seatbelt");
        assert_ne!(pair_id.status & CS_VALID, 0);
        verify_mic_peer(a.as_raw_fd(), my_uid).expect("verify_mic_peer(pair) inside Seatbelt");

        // 2. Notify parent to connect cross-process to mic.sock and verify the external PID!
        println!("AUDIO_HELPER_SB_READY");
        let _ = std::io::stdout().flush();

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
        let accepted = loop {
            if let Some(fd) = mic.on_listener_readable() {
                break fd;
            }
            assert!(std::time::Instant::now() < deadline, "timed out waiting for parent mic.sock peer");
            std::thread::sleep(std::time::Duration::from_millis(5));
        };
        let (ext_pid, ext_tok) =
            peer_audit_token(accepted).expect("LOCAL_PEERTOKEN(cross-process) inside Seatbelt");
        assert_ne!(ext_pid, my_pid, "cross-process peer must have parent's PID");
        let ext_id = query_peer_code_identity(ext_pid, ext_tok)
            .expect("csops_audittoken(cross-process) inside Seatbelt");
        assert_ne!(ext_id.status & CS_VALID, 0);
        assert!(ext_id.signing_id.as_deref().is_some_and(|s| !s.is_empty()));
        verify_mic_peer(accepted, my_uid).expect("verify_mic_peer(cross-process) inside Seatbelt");
    }
}
