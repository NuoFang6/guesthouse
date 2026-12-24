// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! `SwtpmBackend` against a server that is played here.

use std::os::fd::{AsRawFd, FromRawFd, RawFd};
use std::os::unix::net::{UnixListener, UnixStream};
use std::sync::Arc;
use std::thread;

use super::*;
use crate::devices::tpm_crb::proto::*;
use crate::devices::tpm_crb::tests::{build_tpm2_cmd, crb_transact, parse_rsp_header};
use crate::devices::tpm_crb::*;
use crate::traits::MmioDevice;

fn recv_cmd_with_fd(ctrl: &mut UnixStream) -> io::Result<(u32, UnixStream)> {
    let mut cmd_buf = [0u8; 4];
    let mut read_total = 0usize;
    let mut received_fd: Option<RawFd> = None;

    while read_total < cmd_buf.len() {
        let mut iov = libc::iovec {
            iov_base: cmd_buf[read_total..].as_mut_ptr().cast(),
            iov_len: cmd_buf.len() - read_total,
        };
        let mut cmsg_buf = AlignedCmsgBuf { _align: [], bytes: [0u8; 64] };

        // SAFETY: Valid stack-local `iov` and aligned `cmsg_buf` for `libc::recvmsg`.
        let n = unsafe {
            let mut msg: libc::msghdr = std::mem::zeroed();
            msg.msg_iov = &raw mut iov;
            msg.msg_iovlen = 1;
            msg.msg_control = cmsg_buf.bytes.as_mut_ptr().cast();
            msg.msg_controllen = cmsg_buf.bytes.len() as _;

            let ret = libc::recvmsg(ctrl.as_raw_fd(), &raw mut msg, 0);
            if ret < 0 {
                let err = io::Error::last_os_error();
                if err.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                return Err(err);
            }

            let mut cmsg = libc::CMSG_FIRSTHDR(&raw const msg);
            while !cmsg.is_null() {
                if (*cmsg).cmsg_level == libc::SOL_SOCKET && (*cmsg).cmsg_type == libc::SCM_RIGHTS {
                    let mut fd: RawFd = -1;
                    std::ptr::copy_nonoverlapping(
                        libc::CMSG_DATA(cmsg),
                        (&raw mut fd).cast::<u8>(),
                        std::mem::size_of::<RawFd>(),
                    );
                    received_fd = Some(fd);
                }
                cmsg = libc::CMSG_NXTHDR(&raw const msg, cmsg);
            }
            ret as usize
        };
        if n == 0 {
            return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "ctrl closed"));
        }
        read_total += n;
    }

    let fd = received_fd.ok_or_else(|| io::Error::other("missing SCM_RIGHTS fd"))?;
    // SAFETY: `fd` is a newly received file descriptor owned by this process.
    let data_stream = unsafe { UnixStream::from_raw_fd(fd) };
    Ok((u32::from_be_bytes(cmd_buf), data_stream))
}

#[test]
fn swtpm_backend_full_protocol_handshake_and_crb_roundtrip() {
    let dir = tempfile::tempdir().unwrap();
    let sock_path = dir.path().join("swtpm.sock");
    let listener = UnixListener::bind(&sock_path).unwrap();

    let server_thread = thread::spawn(move || {
        let (mut ctrl, _) = listener.accept().unwrap();
        let inner_tpm = Arc::new(BuiltinTpm2Backend::new());
        let mut log = Vec::<String>::new();

        // 1. Expect CMD_GET_CAPABILITY (1).
        assert_eq!(swtpm_read_u32_be(&mut ctrl).unwrap(), CMD_GET_CAPABILITY);
        log.push("GET_CAPABILITY".into());
        let mut cap_rsp = Vec::with_capacity(8);
        cap_rsp.extend_from_slice(&0u32.to_be_bytes());
        cap_rsp.extend_from_slice(&SWTPM_REQUIRED_CAPS.to_be_bytes());
        ctrl.write_all(&cap_rsp).unwrap();

        // 2. Expect CMD_SET_DATAFD (16) with SCM_RIGHTS fd.
        let (cmd, mut data_sock) = recv_cmd_with_fd(&mut ctrl).unwrap();
        assert_eq!(cmd, CMD_SET_DATAFD);
        log.push("SET_DATAFD".into());
        ctrl.write_all(&0u32.to_be_bytes()).unwrap();

        // 3. Expect CMD_SET_BUFFERSIZE (17) requesting 4096.
        assert_eq!(swtpm_read_u32_be(&mut ctrl).unwrap(), CMD_SET_BUFFERSIZE);
        let req_sz = swtpm_read_u32_be(&mut ctrl).unwrap();
        assert_eq!(req_sz, SWTPM_REQUESTED_BUFFER_SIZE);
        log.push(format!("SET_BUFFERSIZE({req_sz})"));
        let mut buf_rsp = Vec::with_capacity(16);
        buf_rsp.extend_from_slice(&0u32.to_be_bytes()); // res
        buf_rsp.extend_from_slice(&4096u32.to_be_bytes()); // buffersize
        buf_rsp.extend_from_slice(&1024u32.to_be_bytes()); // minsize
        buf_rsp.extend_from_slice(&4096u32.to_be_bytes()); // maxsize
        ctrl.write_all(&buf_rsp).unwrap();

        // 4. Expect CMD_INIT (2) with flags = 0.
        assert_eq!(swtpm_read_u32_be(&mut ctrl).unwrap(), CMD_INIT);
        assert_eq!(swtpm_read_u32_be(&mut ctrl).unwrap(), 0);
        log.push("INIT".into());
        ctrl.write_all(&0u32.to_be_bytes()).unwrap();

        // Serve data-socket TPM commands on a helper thread while ctrl handles locality/shutdown.
        let tpm_for_data = Arc::clone(&inner_tpm);
        let data_thread = thread::spawn(move || {
            let mut served = 0usize;
            loop {
                let mut hdr = [0u8; TPM2_HEADER_SIZE];
                if data_sock.read_exact(&mut hdr).is_err() {
                    break;
                }
                let len = u32::from_be_bytes([hdr[2], hdr[3], hdr[4], hdr[5]]) as usize;
                let mut cmd = vec![0u8; len];
                cmd[..TPM2_HEADER_SIZE].copy_from_slice(&hdr);
                if len > TPM2_HEADER_SIZE {
                    data_sock.read_exact(&mut cmd[TPM2_HEADER_SIZE..]).unwrap();
                }
                let rsp = tpm_for_data.execute(&cmd);
                data_sock.write_all(&rsp).unwrap();
                served += 1;
            }
            served
        });

        // 5. Handle CMD_SET_LOCALITY and CMD_SHUTDOWN on ctrl channel.
        while let Ok(ctrl_cmd) = swtpm_read_u32_be(&mut ctrl) {
            match ctrl_cmd {
                CMD_SET_LOCALITY => {
                    let mut loc_buf = [0u8; 4];
                    ctrl.read_exact(&mut loc_buf).unwrap();
                    assert_eq!(&loc_buf[1..4], &[0, 0, 0]);
                    inner_tpm.set_locality(loc_buf[0]);
                    log.push(format!("SET_LOCALITY({})", loc_buf[0]));
                    ctrl.write_all(&0u32.to_be_bytes()).unwrap();
                }
                CMD_SHUTDOWN => {
                    log.push("SHUTDOWN".into());
                    ctrl.write_all(&0u32.to_be_bytes()).unwrap();
                    break;
                }
                other => panic!("unexpected swtpm ctrl cmd: {other}"),
            }
        }

        (log, data_thread)
    });

    let swtpm = Arc::new(SwtpmBackend::connect(&sock_path).unwrap());
    let crb = TpmCrb::new(swtpm);
    assert_eq!(crb.backend_name(), "swtpm");

    // Perform full CRB guest flow over `SwtpmBackend`: locality -> ready -> commands -> shutdown.
    crb.write(REG_LOC_CTRL, 4, u64::from(CRB_LOC_CTRL_REQUEST_ACCESS));
    // Repeated locality 0 request must be cached and not resend CMD_SET_LOCALITY.
    crb.write(REG_LOC_CTRL, 4, u64::from(CRB_LOC_CTRL_REQUEST_ACCESS));
    crb.write(REG_CTRL_REQ, 4, u64::from(CRB_CTRL_REQ_CMD_READY));

    let startup = build_tpm2_cmd(TPM_ST_NO_SESSIONS, TPM2_CC_STARTUP, &TPM_SU_CLEAR.to_be_bytes());
    let rsp = crb_transact(&crb, &startup);
    assert_eq!(parse_rsp_header(&rsp), (TPM_ST_NO_SESSIONS, 10, TPM_RC_SUCCESS));

    let rnd = build_tpm2_cmd(TPM_ST_NO_SESSIONS, TPM2_CC_GET_RANDOM, &16u16.to_be_bytes());
    let rnd_rsp = crb_transact(&crb, &rnd);
    assert_eq!(parse_rsp_header(&rnd_rsp), (TPM_ST_NO_SESSIONS, 12 + 16, TPM_RC_SUCCESS));
    assert_eq!(u16::from_be_bytes([rnd_rsp[10], rnd_rsp[11]]), 16);

    // Shut down cleanly; subsequent execute returns TPM_RC_FAILURE cleanly.
    crb.shutdown();
    let after_shut = crb_transact(&crb, &rnd);
    assert_eq!(parse_rsp_header(&after_shut), (TPM_ST_NO_SESSIONS, 10, TPM_RC_FAILURE));
    drop(crb);

    let (log, data_thread) = server_thread.join().unwrap();
    let served = data_thread.join().unwrap();
    assert_eq!(served, 2);
    assert_eq!(
        log,
        vec!["GET_CAPABILITY", "SET_DATAFD", "SET_BUFFERSIZE(4096)", "INIT", "SET_LOCALITY(0)", "SHUTDOWN",]
    );
}

#[test]
fn t_teardown_1_unresponsive_swtpm_peer_returns_rc_failure_and_clamps_buffer_size() {
    use std::time::{Duration, Instant};

    // Part A: malicious peer negotiates `max_buffer_size = u32::MAX` and claims an oversized
    // 1 GiB TPM response header -> upper clamp rejects with `TPM_RC_FAILURE` without OOM!
    let dir = tempfile::tempdir().unwrap();
    let sock_clamp = dir.path().join("swtpm-clamp.sock");
    let listener_clamp = UnixListener::bind(&sock_clamp).unwrap();

    let clamp_server = thread::spawn(move || {
        let (mut ctrl, _) = listener_clamp.accept().unwrap();
        assert_eq!(swtpm_read_u32_be(&mut ctrl).unwrap(), CMD_GET_CAPABILITY);
        ctrl.write_all(&[0u32.to_be_bytes(), SWTPM_REQUIRED_CAPS.to_be_bytes()].concat()).unwrap();

        let (cmd, mut data_sock) = recv_cmd_with_fd(&mut ctrl).unwrap();
        assert_eq!(cmd, CMD_SET_DATAFD);
        ctrl.write_all(&0u32.to_be_bytes()).unwrap();

        assert_eq!(swtpm_read_u32_be(&mut ctrl).unwrap(), CMD_SET_BUFFERSIZE);
        let _ = swtpm_read_u32_be(&mut ctrl).unwrap();
        // Advertise u32::MAX buffer size to test upper clamp.
        let mut buf_rsp = Vec::with_capacity(16);
        buf_rsp.extend_from_slice(&0u32.to_be_bytes());
        buf_rsp.extend_from_slice(&u32::MAX.to_be_bytes());
        buf_rsp.extend_from_slice(&1024u32.to_be_bytes());
        buf_rsp.extend_from_slice(&u32::MAX.to_be_bytes());
        ctrl.write_all(&buf_rsp).unwrap();

        assert_eq!(swtpm_read_u32_be(&mut ctrl).unwrap(), CMD_INIT);
        let _ = swtpm_read_u32_be(&mut ctrl).unwrap();
        ctrl.write_all(&0u32.to_be_bytes()).unwrap();

        // Acknowledge CMD_SET_LOCALITY(0).
        assert_eq!(swtpm_read_u32_be(&mut ctrl).unwrap(), CMD_SET_LOCALITY);
        let mut loc = [0u8; 4];
        ctrl.read_exact(&mut loc).unwrap();
        ctrl.write_all(&0u32.to_be_bytes()).unwrap();

        // Read command header, then reply with an oversized 1 GiB response length header!
        let mut hdr = [0u8; TPM2_HEADER_SIZE];
        data_sock.read_exact(&mut hdr).unwrap();
        let mut evil_rsp_hdr = [0u8; TPM2_HEADER_SIZE];
        evil_rsp_hdr[0..2].copy_from_slice(&TPM_ST_NO_SESSIONS.to_be_bytes());
        evil_rsp_hdr[2..6].copy_from_slice(&(1u32 << 30).to_be_bytes());
        evil_rsp_hdr[6..10].copy_from_slice(&TPM_RC_SUCCESS.to_be_bytes());
        let _ = data_sock.write_all(&evil_rsp_hdr);
    });

    let swtpm_clamp = Arc::new(
        SwtpmBackend::connect_within(&sock_clamp, super::tests::limits(Duration::from_millis(500))).unwrap(),
    );
    let crb_clamp = TpmCrb::new(swtpm_clamp);
    let startup = build_tpm2_cmd(TPM_ST_NO_SESSIONS, TPM2_CC_STARTUP, &TPM_SU_CLEAR.to_be_bytes());
    let rsp_clamp = crb_transact(&crb_clamp, &startup);
    assert_eq!(parse_rsp_header(&rsp_clamp), (TPM_ST_NO_SESSIONS, 10, TPM_RC_FAILURE));
    crb_clamp.shutdown();
    drop(crb_clamp);
    clamp_server.join().unwrap();

    // Part B: unresponsive peer hangs forever on data socket -> CRB command returns
    // `TPM_RC_FAILURE` within bounded timeout and shutdown/drop return immediately!
    let sock_hang = dir.path().join("swtpm-hang.sock");
    let listener_hang = UnixListener::bind(&sock_hang).unwrap();
    let (done_tx, done_rx) = std::sync::mpsc::channel::<()>();

    let hang_server = thread::spawn(move || {
        let (mut ctrl, _) = listener_hang.accept().unwrap();
        assert_eq!(swtpm_read_u32_be(&mut ctrl).unwrap(), CMD_GET_CAPABILITY);
        ctrl.write_all(&[0u32.to_be_bytes(), SWTPM_REQUIRED_CAPS.to_be_bytes()].concat()).unwrap();

        let (cmd, _data_sock_held) = recv_cmd_with_fd(&mut ctrl).unwrap();
        assert_eq!(cmd, CMD_SET_DATAFD);
        ctrl.write_all(&0u32.to_be_bytes()).unwrap();

        assert_eq!(swtpm_read_u32_be(&mut ctrl).unwrap(), CMD_SET_BUFFERSIZE);
        let _ = swtpm_read_u32_be(&mut ctrl).unwrap();
        ctrl.write_all(&[0u32, 4096, 1024, 4096].map(u32::to_be_bytes).concat()).unwrap();

        assert_eq!(swtpm_read_u32_be(&mut ctrl).unwrap(), CMD_INIT);
        let _ = swtpm_read_u32_be(&mut ctrl).unwrap();
        ctrl.write_all(&0u32.to_be_bytes()).unwrap();

        // Acknowledge CMD_SET_LOCALITY(0), then stall forever without answering data commands!
        assert_eq!(swtpm_read_u32_be(&mut ctrl).unwrap(), CMD_SET_LOCALITY);
        let mut loc = [0u8; 4];
        ctrl.read_exact(&mut loc).unwrap();
        ctrl.write_all(&0u32.to_be_bytes()).unwrap();

        let _ = done_rx.recv_timeout(Duration::from_secs(5));
    });

    let swtpm_hang = Arc::new(
        SwtpmBackend::connect_within(&sock_hang, super::tests::limits(Duration::from_millis(150))).unwrap(),
    );
    let crb_hang = TpmCrb::new(swtpm_hang);

    let t0 = Instant::now();
    let rsp_hang = crb_transact(&crb_hang, &startup);
    let elapsed = t0.elapsed();
    assert_eq!(parse_rsp_header(&rsp_hang), (TPM_ST_NO_SESSIONS, 10, TPM_RC_FAILURE));
    assert!(elapsed < Duration::from_secs(1), "hung swtpm did not time out promptly: {elapsed:?}");

    let t_shut = Instant::now();
    crb_hang.shutdown();
    drop(crb_hang);
    assert!(t_shut.elapsed() < Duration::from_secs(1), "swtpm shutdown/drop hung");

    let _ = done_tx.send(());
    hang_server.join().unwrap();
}
