// SPDX-License-Identifier: GPL-2.0-or-later
//! TCG PC Client Platform TPM Profile (PTP) 2.0 Command Response Buffer (CRB) MMIO device
//! (`MSFT0101` at `0x090A_0000`, 4 KiB) with both an external `swtpm` Unix-socket backend
//! and a self-contained in-process TPM 2.0 backend.

use std::collections::BTreeMap;
use std::io::{self, Read, Write};
use std::os::fd::{AsRawFd, RawFd};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use crate::layout::TPM_CRB_DATA_BUFFER_IPA;
use crate::traits::MmioDevice;

/// Size of the CRB command/response data buffer (`0x0080..0x1000` = 3968 bytes).
pub const TPM_CRB_DATA_BUFFER_SIZE: usize = 0x1000 - 0x80;

// ---------------------------------------------------------------------------
// CRB MMIO register offsets (TCG PTP 1.05 & QEMU `hw/tpm/tpm_crb.c`)
// ---------------------------------------------------------------------------

const REG_LOC_STATE: u64 = 0x00;
const REG_LOC_CTRL: u64 = 0x08;
const REG_LOC_STS: u64 = 0x0C;
const REG_INTF_ID: u64 = 0x30;
const REG_INTF_ID2: u64 = 0x34;
const REG_CTRL_EXT_LO: u64 = 0x38;
const REG_CTRL_EXT_HI: u64 = 0x3C;
const REG_CTRL_REQ: u64 = 0x40;
const REG_CTRL_STS: u64 = 0x44;
const REG_CTRL_CANCEL: u64 = 0x48;
const REG_CTRL_START: u64 = 0x4C;
const REG_CTRL_INT_ENABLE: u64 = 0x50;
const REG_CTRL_INT_STS: u64 = 0x54;
const REG_CTRL_CMD_SIZE: u64 = 0x58;
const REG_CTRL_CMD_PA_LOW: u64 = 0x5C;
const REG_CTRL_CMD_PA_HIGH: u64 = 0x60;
const REG_CTRL_RSP_SIZE: u64 = 0x64;
const REG_CTRL_RSP_PA_LOW: u64 = 0x68;
const REG_CTRL_RSP_PA_HIGH: u64 = 0x6C;
const REG_DATA_BUFFER: u64 = 0x80;
const REG_MMIO_END: u64 = 0x1000;

// CRB_LOC_STATE bitfields.
const CRB_LOC_STATE_TPM_ESTABLISHED: u32 = 1 << 0; // Active-low: 1 = not established (default)
const CRB_LOC_STATE_LOC_ASSIGNED: u32 = 1 << 1;
const CRB_LOC_STATE_ACTIVE_LOC_SHIFT: u32 = 2;
const CRB_LOC_STATE_TPM_REG_VALID_STS: u32 = 1 << 7;

// CRB_LOC_CTRL command bits.
const CRB_LOC_CTRL_REQUEST_ACCESS: u32 = 1 << 0;
const CRB_LOC_CTRL_RELINQUISH: u32 = 1 << 1;
const CRB_LOC_CTRL_SEIZE: u32 = 1 << 2;
const CRB_LOC_CTRL_RESET_ESTABLISHMENT: u32 = 1 << 3;

// CRB_LOC_STS bitfields.
const CRB_LOC_STS_GRANTED: u32 = 1 << 0;
const CRB_LOC_STS_BEEN_SEIZED: u32 = 1 << 1;

// CRB_INTF_ID (0x30) & CRB_INTF_ID2 (0x34), matching QEMU `tpm_crb.c` / TCG PTP 1.05:
//   bits [3:0]   InterfaceType          = 0x1 (CRB active)
//   bits [7:4]   InterfaceVersion       = 0x1 (CRB 1)
//   bit  [8]     CapLocality            = 0x0 (Locality 0 only)
//   bit  [9]     CapCRBIdleBypass       = 0x0 (Idle/Ready transitions required)
//   bit  [10]    CapCRBChunk            = 0x0 (single buffer up to 3968 bytes)
//   bits [12:11] CapDataXferSizeSupport = 0x3 (up to 64-byte transfers)
//   bit  [13]    CapFIFO                = 0x0 (FIFO unsupported)
//   bit  [14]    CapCRB                 = 0x1 (CRB supported)
//   bits [16:15] CapIFRes               = 0x0
//   bits [18:17] InterfaceSelector      = 0x1 (CRB selected)
//   bit  [19]    IntfSelLock            = 0x0
//   bits [31:24] RID                    = 0x00
const CRB_INTF_ID_LOW: u32 = (0x1) | (0x1 << 4) | (0x3 << 11) | (0x1 << 14) | (0x1 << 17);
//   bits [15:0]  VID = 0x1014 (IBM, matching QEMU `PCI_VENDOR_ID_IBM`)
//   bits [31:16] DID = 0x0000
const CRB_INTF_ID_HIGH: u32 = 0x0000_1014;

// CRB_CTRL_REQ bits.
const CRB_CTRL_REQ_CMD_READY: u32 = 1 << 0;
const CRB_CTRL_REQ_GO_IDLE: u32 = 1 << 1;

// CRB_CTRL_STS bits.
const CRB_CTRL_STS_TPM_STS: u32 = 1 << 0; // 1 = fatal error
const CRB_CTRL_STS_TPM_IDLE: u32 = 1 << 1; // 1 = idle

// CRB_CTRL_START bits.
const CRB_CTRL_START_INVOKE: u32 = 1 << 0;

// ---------------------------------------------------------------------------
// TPM 2.0 wire protocol constants (TCG TPM 2.0 Library Specification)
// ---------------------------------------------------------------------------

const TPM2_HEADER_SIZE: usize = 10;

const TPM_ST_NO_SESSIONS: u16 = 0x8001;
const TPM_ST_SESSIONS: u16 = 0x8002;
const TPM_ST_CREATION: u16 = 0x8021;

const TPM2_CC_CREATE_PRIMARY: u32 = 0x0000_0131;
const TPM2_CC_SELF_TEST: u32 = 0x0000_0143;
const TPM2_CC_STARTUP: u32 = 0x0000_0144;
const TPM2_CC_SHUTDOWN: u32 = 0x0000_0145;
const TPM2_CC_CONTEXT_LOAD: u32 = 0x0000_0161;
const TPM2_CC_CONTEXT_SAVE: u32 = 0x0000_0162;
const TPM2_CC_FLUSH_CONTEXT: u32 = 0x0000_0165;
const TPM2_CC_READ_PUBLIC: u32 = 0x0000_0173;
const TPM2_CC_START_AUTH_SESSION: u32 = 0x0000_0176;
const TPM2_CC_GET_CAPABILITY: u32 = 0x0000_017A;
const TPM2_CC_GET_RANDOM: u32 = 0x0000_017B;
const TPM2_CC_PCR_READ: u32 = 0x0000_017E;
const TPM2_CC_READ_CLOCK: u32 = 0x0000_0181;
const TPM2_CC_PCR_EXTEND: u32 = 0x0000_0182;
const TPM2_CC_TEST_PARMS: u32 = 0x0000_018A;

const TPM_RC_SUCCESS: u32 = 0x0000_0000;
const TPM_RC_BAD_TAG: u32 = 0x0000_001E;
const TPM_RC_ATTRIBUTES: u32 = 0x0000_0082;
const TPM_RC_HASH: u32 = 0x0000_0083;
const TPM_RC_VALUE: u32 = 0x0000_0084;
const TPM_RC_HIERARCHY: u32 = 0x0000_0085;
const TPM_RC_TYPE: u32 = 0x0000_008A;
const TPM_RC_HANDLE: u32 = 0x0000_008B;
const TPM_RC_SCHEME: u32 = 0x0000_0092;
const TPM_RC_SIZE: u32 = 0x0000_0095;
const TPM_RC_SYMMETRIC: u32 = 0x0000_0096;
const TPM_RC_INTEGRITY: u32 = 0x0000_009F;
const TPM_RC_BAD_AUTH: u32 = 0x0000_00A2;
const TPM_RC_CURVE: u32 = 0x0000_00A6;
const TPM_RC_ECC_POINT: u32 = 0x0000_00A7;
const TPM_RC_INITIALIZE: u32 = 0x0000_0100;
const TPM_RC_FAILURE: u32 = 0x0000_0101;
const TPM_RC_COMMAND_SIZE: u32 = 0x0000_0142;
const TPM_RC_COMMAND_CODE: u32 = 0x0000_0143;
const TPM_RC_S: u32 = 0x0000_0800;
const TPM_RC_OBJECT_MEMORY: u32 = 0x0000_0902;
const TPM_RC_SESSION_MEMORY: u32 = 0x0000_0903;
const TPM_RC_REFERENCE_H0: u32 = 0x0000_0910;
const TPM_RC_REFERENCE_S0: u32 = 0x0000_0918;

const TPM_SU_CLEAR: u16 = 0x0000;
const TPM_SU_STATE: u16 = 0x0001;

const TPM_ALG_SHA1: u16 = 0x0004;
const TPM_ALG_HMAC: u16 = 0x0005;
const TPM_ALG_AES: u16 = 0x0006;
const TPM_ALG_KEYEDHASH: u16 = 0x0008;
const TPM_ALG_XOR: u16 = 0x000A;
const TPM_ALG_SHA256: u16 = 0x000B;
const TPM_ALG_SHA384: u16 = 0x000C;
const TPM_ALG_SHA512: u16 = 0x000D;
const TPM_ALG_NULL: u16 = 0x0010;
const TPM_ALG_SM3_256: u16 = 0x0012;
const TPM_ALG_ECDSA: u16 = 0x0018;
const TPM_ALG_ECDH: u16 = 0x0019;
const TPM_ALG_ECDAA: u16 = 0x001A;
const TPM_ALG_SM2: u16 = 0x001B;
const TPM_ALG_ECSCHNORR: u16 = 0x001C;
const TPM_ALG_ECMQV: u16 = 0x001D;
const TPM_ALG_KDF1_SP800_56A: u16 = 0x0020;
const TPM_ALG_KDF2: u16 = 0x0021;
const TPM_ALG_KDF1_SP800_108: u16 = 0x0022;
const TPM_ALG_ECC: u16 = 0x0023;
const TPM_ALG_SYMCIPHER: u16 = 0x0025;
const TPM_ALG_CFB: u16 = 0x0043;

const TPM_ECC_NIST_P256: u16 = 0x0003;

const TPM_CAP_ALGS: u32 = 0x0000_0000;
const TPM_CAP_HANDLES: u32 = 0x0000_0001;
const TPM_CAP_COMMANDS: u32 = 0x0000_0002;
const TPM_CAP_PP_COMMANDS: u32 = 0x0000_0003;
const TPM_CAP_AUDIT_COMMANDS: u32 = 0x0000_0004;
const TPM_CAP_PCRS: u32 = 0x0000_0005;
const TPM_CAP_TPM_PROPERTIES: u32 = 0x0000_0006;
const TPM_CAP_PCR_PROPERTIES: u32 = 0x0000_0007;
const TPM_CAP_ECC_CURVES: u32 = 0x0000_0008;

const TPM_RH_OWNER: u32 = 0x4000_0001;
const TPM_RH_NULL: u32 = 0x4000_0007;
const TPM_RS_PW: u32 = 0x4000_0009;
const TPM_RH_ENDORSEMENT: u32 = 0x4000_000B;
const TPM_RH_PLATFORM: u32 = 0x4000_000C;

const TPM_HT_HMAC_SESSION: u32 = 0x02;
const TPM_HT_POLICY_SESSION: u32 = 0x03;
const TPM_HT_TRANSIENT: u32 = 0x80;

const TPM_SE_HMAC: u8 = 0x00;
const TPM_SE_POLICY: u8 = 0x01;
const TPM_SE_TRIAL: u8 = 0x03;

const TPMA_SESSION_CONTINUESESSION: u8 = 1 << 0;
const TPMA_SESSION_AUDITEXCLUSIVE: u8 = 1 << 1;
const TPMA_SESSION_DECRYPT: u8 = 1 << 5;
const TPMA_SESSION_ENCRYPT: u8 = 1 << 6;
const TPMA_SESSION_AUDIT: u8 = 1 << 7;

const TPM_PCR_COUNT: usize = 24;
const TPM_SHA256_DIGEST_SIZE: usize = 32;
const TPM_MAX_GET_RANDOM_BYTES: usize = 48;
const TPM_MAX_LOADED_OBJECTS: usize = 16;
const TPM_MAX_ACTIVE_SESSIONS: usize = 64;

// ---------------------------------------------------------------------------
// `swtpm` Unix control channel wire protocol (`backends/tpm/tpm_ioctl.h`)
// ---------------------------------------------------------------------------

const CMD_GET_CAPABILITY: u32 = 1;
const CMD_INIT: u32 = 2;
const CMD_SHUTDOWN: u32 = 3;
const CMD_SET_LOCALITY: u32 = 5;
const CMD_SET_DATAFD: u32 = 16;
const CMD_SET_BUFFERSIZE: u32 = 17;

const PTM_CAP_INIT: u32 = 1 << 0;
const PTM_CAP_SHUTDOWN: u32 = 1 << 1;
const PTM_CAP_SET_LOCALITY: u32 = 1 << 3;
const PTM_CAP_SET_DATAFD: u32 = 1 << 12;
const PTM_CAP_SET_BUFFERSIZE: u32 = 1 << 13;

const SWTPM_REQUIRED_CAPS: u32 =
    PTM_CAP_INIT | PTM_CAP_SHUTDOWN | PTM_CAP_SET_LOCALITY | PTM_CAP_SET_DATAFD | PTM_CAP_SET_BUFFERSIZE;

const SWTPM_REQUESTED_BUFFER_SIZE: u32 = 4096;

// ---------------------------------------------------------------------------
// Public Backend Trait
// ---------------------------------------------------------------------------

/// Pluggable TPM 2.0 execution backend used by [`TpmCrb`].
pub trait TpmBackend: Send + Sync {
    /// Execute one raw TPM 2.0 command buffer and return the raw TPM 2.0 response buffer.
    fn execute(&self, cmd: &[u8]) -> Vec<u8>;
    /// Notify backend of active CRB locality (`0..=4`).
    fn set_locality(&self, _locality: u8) {}
    /// Gracefully shut down the backend (e.g. `CMD_SHUTDOWN` on `swtpm`).
    fn shutdown(&self) {}
    /// Short backend name for logs and diagnostics.
    fn backend_name(&self) -> &'static str;
}

/// Build a 10-byte `TPM_ST_NO_SESSIONS` response (used for simple success and all error codes).
fn tpm2_simple_response(rc: u32) -> Vec<u8> {
    let mut rsp = Vec::with_capacity(TPM2_HEADER_SIZE);
    rsp.extend_from_slice(&TPM_ST_NO_SESSIONS.to_be_bytes());
    rsp.extend_from_slice(&(TPM2_HEADER_SIZE as u32).to_be_bytes());
    rsp.extend_from_slice(&rc.to_be_bytes());
    rsp
}

// ---------------------------------------------------------------------------
// `SwtpmBackend`: Real external `swtpm` Unix control + SCM_RIGHTS data client
// ---------------------------------------------------------------------------

struct SwtpmConn {
    ctrl: UnixStream,
    data: UnixStream,
    max_buffer_size: usize,
    current_locality: Option<u8>,
    shut_down: bool,
}

/// Real `swtpm` external emulator client communicating over the Unix control socket
/// (`swtpm socket --tpm2 --ctrl type=unixio,path=...`) and an `SCM_RIGHTS` data socketpair.
pub struct SwtpmBackend {
    conn: Mutex<SwtpmConn>,
}

#[repr(C)]
struct AlignedCmsgBuf {
    _align: [libc::cmsghdr; 0],
    bytes: [u8; 64],
}

fn disable_sigpipe(fd: RawFd) {
    #[cfg(target_os = "macos")]
    // SAFETY: `fd` is an open socket file descriptor and `on` is a valid stack `c_int`.
    unsafe {
        let on: libc::c_int = 1;
        let _ = libc::setsockopt(
            fd,
            libc::SOL_SOCKET,
            libc::SO_NOSIGPIPE,
            (&raw const on).cast(),
            std::mem::size_of::<libc::c_int>() as libc::socklen_t,
        );
    }
    #[cfg(not(target_os = "macos"))]
    let _ = fd;
}

fn send_ctrl_cmd_with_fd(ctrl: &mut UnixStream, cmd: u32, fd_to_send: RawFd) -> io::Result<()> {
    let payload = cmd.to_be_bytes();
    let mut iov = libc::iovec { iov_base: payload.as_ptr().cast_mut().cast(), iov_len: payload.len() };
    let mut cmsg_buf = AlignedCmsgBuf { _align: [], bytes: [0u8; 64] };
    let fd_len = std::mem::size_of::<RawFd>() as libc::c_uint;
    // SAFETY: `CMSG_SPACE` is a pure size calculation helper.
    let cmsg_space = unsafe { libc::CMSG_SPACE(fd_len) } as usize;
    if cmsg_space > cmsg_buf.bytes.len() {
        return Err(io::Error::other("SCM_RIGHTS control buffer too small"));
    }

    // SAFETY: `msghdr` is zero-initialized and populated with valid stack-local pointers
    // (`iov` and properly aligned `cmsg_buf`) before invoking `libc::sendmsg`.
    let sent = unsafe {
        let mut msg: libc::msghdr = std::mem::zeroed();
        msg.msg_iov = &raw mut iov;
        msg.msg_iovlen = 1;
        msg.msg_control = cmsg_buf.bytes.as_mut_ptr().cast();
        msg.msg_controllen = cmsg_space as libc::socklen_t;

        let cmsg = libc::CMSG_FIRSTHDR(&raw const msg);
        if cmsg.is_null() {
            return Err(io::Error::other("CMSG_FIRSTHDR returned null"));
        }
        (*cmsg).cmsg_level = libc::SOL_SOCKET;
        (*cmsg).cmsg_type = libc::SCM_RIGHTS;
        (*cmsg).cmsg_len = libc::CMSG_LEN(fd_len) as libc::socklen_t;
        std::ptr::copy_nonoverlapping(
            (&raw const fd_to_send).cast::<u8>(),
            libc::CMSG_DATA(cmsg),
            std::mem::size_of::<RawFd>(),
        );

        loop {
            let n = libc::sendmsg(ctrl.as_raw_fd(), &raw const msg, 0);
            if n < 0 {
                let err = io::Error::last_os_error();
                if err.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                return Err(err);
            }
            break n as usize;
        }
    };

    if sent == 0 {
        return Err(io::Error::new(
            io::ErrorKind::WriteZero,
            "swtpm control socket closed while sending CMD_SET_DATAFD",
        ));
    }
    if sent < payload.len() {
        ctrl.write_all(&payload[sent..])?;
    }
    Ok(())
}

fn swtpm_ctrl_write(ctrl: &mut UnixStream, cmd: u32, req_payload: &[u8]) -> io::Result<()> {
    let mut buf = Vec::with_capacity(4 + req_payload.len());
    buf.extend_from_slice(&cmd.to_be_bytes());
    buf.extend_from_slice(req_payload);
    ctrl.write_all(&buf)
}

fn swtpm_read_u32_be(stream: &mut UnixStream) -> io::Result<u32> {
    let mut b = [0u8; 4];
    stream.read_exact(&mut b)?;
    Ok(u32::from_be_bytes(b))
}

fn swtpm_send_set_locality(conn: &mut SwtpmConn, locality: u8) -> io::Result<()> {
    if conn.current_locality == Some(locality) {
        return Ok(());
    }
    // `struct ptm_loc` is a 4-byte union (`u.req.loc` at byte 0, bytes 1..3 zeroed).
    let req = [locality, 0, 0, 0];
    swtpm_ctrl_write(&mut conn.ctrl, CMD_SET_LOCALITY, &req)?;
    let res = swtpm_read_u32_be(&mut conn.ctrl)?;
    if res != 0 {
        return Err(io::Error::other(format!(
            "swtpm CMD_SET_LOCALITY({locality}) failed with ptm_res=0x{res:08x}"
        )));
    }
    conn.current_locality = Some(locality);
    Ok(())
}

impl SwtpmBackend {
    /// Connect to a running `swtpm` Unix control socket and perform the full control
    /// channel handshake (`CMD_GET_CAPABILITY`, `CMD_SET_DATAFD`, `CMD_SET_BUFFERSIZE`,
    /// `CMD_INIT`).
    pub fn connect(ctrl_socket: &Path) -> io::Result<Self> {
        let mut ctrl = UnixStream::connect(ctrl_socket)?;
        disable_sigpipe(ctrl.as_raw_fd());

        // 1. CMD_GET_CAPABILITY -> 8-byte `ptm_cap_n` (`ptm_res` BE32 + `caps` BE32).
        swtpm_ctrl_write(&mut ctrl, CMD_GET_CAPABILITY, &[])?;
        let cap_res = swtpm_read_u32_be(&mut ctrl)?;
        if cap_res != 0 {
            return Err(io::Error::other(format!(
                "swtpm CMD_GET_CAPABILITY failed with ptm_res=0x{cap_res:08x}"
            )));
        }
        let caps = swtpm_read_u32_be(&mut ctrl)?;
        if (caps & SWTPM_REQUIRED_CAPS) != SWTPM_REQUIRED_CAPS {
            return Err(io::Error::other(format!(
                "swtpm missing required capabilities: got 0x{caps:08x}, need 0x{SWTPM_REQUIRED_CAPS:08x}"
            )));
        }

        // 2. CMD_SET_DATAFD -> create Unix socketpair and pass remote fd via SCM_RIGHTS.
        // Keep `data_remote` open until the server acknowledges receipt (`datafd_res`) so macOS
        // XNU never observes a zero-owner in-flight socketpair endpoint during `SCM_RIGHTS` transit.
        let (data_local, data_remote) = UnixStream::pair()?;
        disable_sigpipe(data_local.as_raw_fd());
        disable_sigpipe(data_remote.as_raw_fd());
        send_ctrl_cmd_with_fd(&mut ctrl, CMD_SET_DATAFD, data_remote.as_raw_fd())?;
        let datafd_res = swtpm_read_u32_be(&mut ctrl)?;
        drop(data_remote);
        if datafd_res != 0 {
            return Err(io::Error::other(format!(
                "swtpm CMD_SET_DATAFD failed with ptm_res=0x{datafd_res:08x}"
            )));
        }

        // 3. CMD_SET_BUFFERSIZE -> request 4096 bytes, read 16-byte response.
        swtpm_ctrl_write(&mut ctrl, CMD_SET_BUFFERSIZE, &SWTPM_REQUESTED_BUFFER_SIZE.to_be_bytes())?;
        let buf_res = swtpm_read_u32_be(&mut ctrl)?;
        if buf_res != 0 {
            return Err(io::Error::other(format!(
                "swtpm CMD_SET_BUFFERSIZE failed with ptm_res=0x{buf_res:08x}"
            )));
        }
        let negotiated = swtpm_read_u32_be(&mut ctrl)?;
        let _minsize = swtpm_read_u32_be(&mut ctrl)?;
        let _maxsize = swtpm_read_u32_be(&mut ctrl)?;
        let max_buffer_size = (negotiated as usize).max(TPM_CRB_DATA_BUFFER_SIZE);

        // 4. CMD_INIT -> initialize emulator with `init_flags = 0`.
        swtpm_ctrl_write(&mut ctrl, CMD_INIT, &0u32.to_be_bytes())?;
        let init_res = swtpm_read_u32_be(&mut ctrl)?;
        if init_res != 0 {
            return Err(io::Error::other(format!("swtpm CMD_INIT failed with ptm_res=0x{init_res:08x}")));
        }

        Ok(Self {
            conn: Mutex::new(SwtpmConn {
                ctrl,
                data: data_local,
                max_buffer_size,
                current_locality: None,
                shut_down: false,
            }),
        })
    }
}

impl TpmBackend for SwtpmBackend {
    fn execute(&self, cmd: &[u8]) -> Vec<u8> {
        if cmd.len() < TPM2_HEADER_SIZE {
            return tpm2_simple_response(TPM_RC_COMMAND_SIZE);
        }
        let declared_len = u32::from_be_bytes([cmd[2], cmd[3], cmd[4], cmd[5]]) as usize;
        if declared_len < TPM2_HEADER_SIZE || declared_len > cmd.len() {
            return tpm2_simple_response(TPM_RC_COMMAND_SIZE);
        }

        let Ok(mut conn) = self.conn.lock() else {
            return tpm2_simple_response(TPM_RC_FAILURE);
        };
        if conn.shut_down {
            return tpm2_simple_response(TPM_RC_FAILURE);
        }

        // Ensure locality 0 is established before the first data command if not already set.
        if conn.current_locality.is_none() && swtpm_send_set_locality(&mut conn, 0).is_err() {
            return tpm2_simple_response(TPM_RC_FAILURE);
        }

        if conn.data.write_all(&cmd[..declared_len]).is_err() {
            return tpm2_simple_response(TPM_RC_FAILURE);
        }

        let mut hdr = [0u8; TPM2_HEADER_SIZE];
        if conn.data.read_exact(&mut hdr).is_err() {
            return tpm2_simple_response(TPM_RC_FAILURE);
        }

        let rsp_len = u32::from_be_bytes([hdr[2], hdr[3], hdr[4], hdr[5]]) as usize;
        if rsp_len < TPM2_HEADER_SIZE || rsp_len > conn.max_buffer_size {
            return tpm2_simple_response(TPM_RC_FAILURE);
        }

        let mut rsp = vec![0u8; rsp_len];
        rsp[..TPM2_HEADER_SIZE].copy_from_slice(&hdr);
        if rsp_len > TPM2_HEADER_SIZE && conn.data.read_exact(&mut rsp[TPM2_HEADER_SIZE..]).is_err() {
            return tpm2_simple_response(TPM_RC_FAILURE);
        }

        rsp
    }

    fn set_locality(&self, locality: u8) {
        if locality > 4 {
            return;
        }
        if let Ok(mut conn) = self.conn.lock() {
            if conn.shut_down {
                return;
            }
            let _ = swtpm_send_set_locality(&mut conn, locality);
        }
    }

    fn shutdown(&self) {
        if let Ok(mut conn) = self.conn.lock() {
            if conn.shut_down {
                return;
            }
            conn.shut_down = true;
            if swtpm_ctrl_write(&mut conn.ctrl, CMD_SHUTDOWN, &[]).is_ok() {
                let _ = swtpm_read_u32_be(&mut conn.ctrl);
            }
        }
    }

    fn backend_name(&self) -> &'static str {
        "swtpm"
    }
}

impl Drop for SwtpmBackend {
    fn drop(&mut self) {
        self.shutdown();
    }
}

// ---------------------------------------------------------------------------
// Pure-Rust Crypto Primitives for `BuiltinTpm2Backend`
// (SHA-256, HMAC-SHA256, TCG KDFa/KDFe, FIPS 197 AES-128-CFB, NIST P-256)
// ---------------------------------------------------------------------------

const SHA256_K: [u32; 64] = [
    0x428a_2f98,
    0x7137_4491,
    0xb5c0_fbcf,
    0xe9b5_dba5,
    0x3956_c25b,
    0x59f1_11f1,
    0x923f_82a4,
    0xab1c_5ed5,
    0xd807_aa98,
    0x1283_5b01,
    0x2431_85be,
    0x550c_7dc3,
    0x72be_5d74,
    0x80de_b1fe,
    0x9bdc_06a7,
    0xc19b_f174,
    0xe49b_69c1,
    0xefbe_4786,
    0x0fc1_9dc6,
    0x240c_a1cc,
    0x2de9_2c6f,
    0x4a74_84aa,
    0x5cb0_a9dc,
    0x76f9_88da,
    0x983e_5152,
    0xa831_c66d,
    0xb003_27c8,
    0xbf59_7fc7,
    0xc6e0_0bf3,
    0xd5a7_9147,
    0x06ca_6351,
    0x1429_2967,
    0x27b7_0a85,
    0x2e1b_2138,
    0x4d2c_6dfc,
    0x5338_0d13,
    0x650a_7354,
    0x766a_0abb,
    0x81c2_c92e,
    0x9272_2c85,
    0xa2bf_e8a1,
    0xa81a_664b,
    0xc24b_8b70,
    0xc76c_51a3,
    0xd192_e819,
    0xd699_0624,
    0xf40e_3585,
    0x106a_a070,
    0x19a4_c116,
    0x1e37_6c08,
    0x2748_774c,
    0x34b0_bcb5,
    0x391c_0cb3,
    0x4ed8_aa4a,
    0x5b9c_ca4f,
    0x682e_6ff3,
    0x748f_82ee,
    0x78a5_636f,
    0x84c8_7814,
    0x8cc7_0208,
    0x90be_fffa,
    0xa450_6ceb,
    0xbef9_a3f7,
    0xc671_78f2,
];

const SHA256_H0: [u32; 8] =
    [0x6a09_e667, 0xbb67_ae85, 0x3c6e_f372, 0xa54f_f53a, 0x510e_527f, 0x9b05_688c, 0x1f83_d9ab, 0x5be0_cd19];

#[derive(Clone)]
struct Sha256 {
    h: [u32; 8],
    buf: [u8; 64],
    buf_len: usize,
    total_len: u64,
}

impl Sha256 {
    fn new() -> Self {
        Self { h: SHA256_H0, buf: [0u8; 64], buf_len: 0, total_len: 0 }
    }

    fn compress(h: &mut [u32; 8], block: &[u8; 64]) {
        let mut w = [0u32; 64];
        for (i, &word) in block.as_chunks::<4>().0.iter().enumerate() {
            w[i] = u32::from_be_bytes(word);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16].wrapping_add(s0).wrapping_add(w[i - 7]).wrapping_add(s1);
        }

        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = *h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = hh.wrapping_add(s1).wrapping_add(ch).wrapping_add(SHA256_K[i]).wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);

            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }

        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
        h[5] = h[5].wrapping_add(f);
        h[6] = h[6].wrapping_add(g);
        h[7] = h[7].wrapping_add(hh);
    }

    fn update(&mut self, mut data: &[u8]) {
        self.total_len = self.total_len.wrapping_add(data.len() as u64);
        if self.buf_len > 0 {
            let take = (64 - self.buf_len).min(data.len());
            self.buf[self.buf_len..self.buf_len + take].copy_from_slice(&data[..take]);
            self.buf_len += take;
            data = &data[take..];
            if self.buf_len == 64 {
                let block = self.buf;
                Self::compress(&mut self.h, &block);
                self.buf_len = 0;
            }
        }
        let (chunks, rem) = data.as_chunks::<64>();
        for chunk in chunks {
            Self::compress(&mut self.h, chunk);
        }
        if !rem.is_empty() {
            self.buf[..rem.len()].copy_from_slice(rem);
            self.buf_len = rem.len();
        }
    }

    fn finalize(mut self) -> [u8; 32] {
        let bit_len = self.total_len.wrapping_mul(8);
        self.buf[self.buf_len] = 0x80;
        self.buf_len += 1;
        if self.buf_len > 56 {
            self.buf[self.buf_len..64].fill(0);
            let block = self.buf;
            Self::compress(&mut self.h, &block);
            self.buf_len = 0;
        }
        self.buf[self.buf_len..56].fill(0);
        self.buf[56..64].copy_from_slice(&bit_len.to_be_bytes());
        let block = self.buf;
        Self::compress(&mut self.h, &block);

        let mut out = [0u8; 32];
        for (i, word) in self.h.iter().enumerate() {
            out[i * 4..(i + 1) * 4].copy_from_slice(&word.to_be_bytes());
        }
        out
    }
}

fn sha256(data: &[u8]) -> [u8; 32] {
    let mut h = Sha256::new();
    h.update(data);
    h.finalize()
}

fn hmac_sha256_parts(key: &[u8], parts: &[&[u8]]) -> [u8; 32] {
    let mut key_block = [0u8; 64];
    if key.len() > 64 {
        let hashed = sha256(key);
        key_block[..32].copy_from_slice(&hashed);
    } else {
        key_block[..key.len()].copy_from_slice(key);
    }
    let mut ipad = [0x36u8; 64];
    let mut opad = [0x5cu8; 64];
    for i in 0..64 {
        ipad[i] ^= key_block[i];
        opad[i] ^= key_block[i];
    }
    let mut inner = Sha256::new();
    inner.update(&ipad);
    for part in parts {
        inner.update(part);
    }
    let inner_digest = inner.finalize();

    let mut outer = Sha256::new();
    outer.update(&opad);
    outer.update(&inner_digest);
    outer.finalize()
}

fn hmac_sha256(key: &[u8], data: &[u8]) -> [u8; 32] {
    hmac_sha256_parts(key, &[data])
}

/// TCG TPM 2.0 Part 1 §11.4.9.1 `KDFa` (SP 800-108 Counter Mode with HMAC-SHA256).
fn kdfa_sha256(key: &[u8], label: &[u8], context_u: &[u8], context_v: &[u8], bits: u32) -> Vec<u8> {
    let total_bytes = (bits as usize).div_ceil(8);
    let mut out = Vec::with_capacity(total_bytes);
    let bits_be = bits.to_be_bytes();
    let nul_sep: &[u8] = if label.last() == Some(&0) { &[] } else { &[0] };

    let mut counter = 1u32;
    while out.len() < total_bytes {
        let ctr_be = counter.to_be_bytes();
        let block = hmac_sha256_parts(key, &[&ctr_be, label, nul_sep, context_u, context_v, &bits_be]);
        let need = (total_bytes - out.len()).min(block.len());
        out.extend_from_slice(&block[..need]);
        counter = counter.wrapping_add(1);
    }
    let rem_bits = bits % 8;
    if rem_bits != 0 && !out.is_empty() {
        out[0] &= (1u8 << rem_bits) - 1;
    }
    out
}

/// TCG TPM 2.0 Part 1 §11.4.9.2 `KDFe` (SP 800-56A Concatenation KDF with SHA-256).
fn kdfe_sha256(z: &[u8], use_label: &[u8], party_u: &[u8], party_v: &[u8], bits: u32) -> Vec<u8> {
    let total_bytes = (bits as usize).div_ceil(8);
    let mut out = Vec::with_capacity(total_bytes);
    let nul_sep: &[u8] = if use_label.last() == Some(&0) { &[] } else { &[0] };

    let mut counter = 1u32;
    while out.len() < total_bytes {
        let mut h = Sha256::new();
        h.update(&counter.to_be_bytes());
        h.update(z);
        h.update(use_label);
        h.update(nul_sep);
        h.update(party_u);
        h.update(party_v);
        let block = h.finalize();
        let need = (total_bytes - out.len()).min(block.len());
        out.extend_from_slice(&block[..need]);
        counter = counter.wrapping_add(1);
    }
    out
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

// ---------------------------------------------------------------------------
// FIPS 197 AES-128 + NIST SP 800-38A AES-128-CFB128
// ---------------------------------------------------------------------------

const AES_SBOX: [u8; 256] = [
    0x63, 0x7c, 0x77, 0x7b, 0xf2, 0x6b, 0x6f, 0xc5, 0x30, 0x01, 0x67, 0x2b, 0xfe, 0xd7, 0xab, 0x76, 0xca,
    0x82, 0xc9, 0x7d, 0xfa, 0x59, 0x47, 0xf0, 0xad, 0xd4, 0xa2, 0xaf, 0x9c, 0xa4, 0x72, 0xc0, 0xb7, 0xfd,
    0x93, 0x26, 0x36, 0x3f, 0xf7, 0xcc, 0x34, 0xa5, 0xe5, 0xf1, 0x71, 0xd8, 0x31, 0x15, 0x04, 0xc7, 0x23,
    0xc3, 0x18, 0x96, 0x05, 0x9a, 0x07, 0x12, 0x80, 0xe2, 0xeb, 0x27, 0xb2, 0x75, 0x09, 0x83, 0x2c, 0x1a,
    0x1b, 0x6e, 0x5a, 0xa0, 0x52, 0x3b, 0xd6, 0xb3, 0x29, 0xe3, 0x2f, 0x84, 0x53, 0xd1, 0x00, 0xed, 0x20,
    0xfc, 0xb1, 0x5b, 0x6a, 0xcb, 0xbe, 0x39, 0x4a, 0x4c, 0x58, 0xcf, 0xd0, 0xef, 0xaa, 0xfb, 0x43, 0x4d,
    0x33, 0x85, 0x45, 0xf9, 0x02, 0x7f, 0x50, 0x3c, 0x9f, 0xa8, 0x51, 0xa3, 0x40, 0x8f, 0x92, 0x9d, 0x38,
    0xf5, 0xbc, 0xb6, 0xda, 0x21, 0x10, 0xff, 0xf3, 0xd2, 0xcd, 0x0c, 0x13, 0xec, 0x5f, 0x97, 0x44, 0x17,
    0xc4, 0xa7, 0x7e, 0x3d, 0x64, 0x5d, 0x19, 0x73, 0x60, 0x81, 0x4f, 0xdc, 0x22, 0x2a, 0x90, 0x88, 0x46,
    0xee, 0xb8, 0x14, 0xde, 0x5e, 0x0b, 0xdb, 0xe0, 0x32, 0x3a, 0x0a, 0x49, 0x06, 0x24, 0x5c, 0xc2, 0xd3,
    0xac, 0x62, 0x91, 0x95, 0xe4, 0x79, 0xe7, 0xc8, 0x37, 0x6d, 0x8d, 0xd5, 0x4e, 0xa9, 0x6c, 0x56, 0xf4,
    0xea, 0x65, 0x7a, 0xae, 0x08, 0xba, 0x78, 0x25, 0x2e, 0x1c, 0xa6, 0xb4, 0xc6, 0xe8, 0xdd, 0x74, 0x1f,
    0x4b, 0xbd, 0x8b, 0x8a, 0x70, 0x3e, 0xb5, 0x66, 0x48, 0x03, 0xf6, 0x0e, 0x61, 0x35, 0x57, 0xb9, 0x86,
    0xc1, 0x1d, 0x9e, 0xe1, 0xf8, 0x98, 0x11, 0x69, 0xd9, 0x8e, 0x94, 0x9b, 0x1e, 0x87, 0xe9, 0xce, 0x55,
    0x28, 0xdf, 0x8c, 0xa1, 0x89, 0x0d, 0xbf, 0xe6, 0x42, 0x68, 0x41, 0x99, 0x2d, 0x0f, 0xb0, 0x54, 0xbb,
    0x16,
];

const AES_RCON: [u8; 10] = [0x01, 0x02, 0x04, 0x08, 0x10, 0x20, 0x40, 0x80, 0x1b, 0x36];

struct Aes128 {
    round_keys: [[u8; 16]; 11],
}

impl Aes128 {
    fn new(key: &[u8; 16]) -> Self {
        let mut rk = [[0u8; 16]; 11];
        rk[0] = *key;
        for (r, &rc) in AES_RCON.iter().enumerate() {
            let prev = rk[r];
            let mut next = [0u8; 16];
            // First 4-byte word: prev[0..4] ^ SubWord(RotWord(prev[12..16])) ^ [rc, 0, 0, 0].
            next[0] = prev[0] ^ AES_SBOX[usize::from(prev[13])] ^ rc;
            next[1] = prev[1] ^ AES_SBOX[usize::from(prev[14])];
            next[2] = prev[2] ^ AES_SBOX[usize::from(prev[15])];
            next[3] = prev[3] ^ AES_SBOX[usize::from(prev[12])];
            for i in 4..16 {
                next[i] = prev[i] ^ next[i - 4];
            }
            rk[r + 1] = next;
        }
        Self { round_keys: rk }
    }

    fn xtime(b: u8) -> u8 {
        (b << 1) ^ if (b & 0x80) != 0 { 0x1b } else { 0 }
    }

    fn encrypt_block(&self, block: [u8; 16]) -> [u8; 16] {
        let mut s = block;
        for i in 0..16 {
            s[i] ^= self.round_keys[0][i];
        }
        for (round, rk) in self.round_keys.iter().enumerate().skip(1) {
            for b in &mut s {
                *b = AES_SBOX[usize::from(*b)];
            }
            // ShiftRows on column-major 4x4 state.
            let t1 = s[1];
            s[1] = s[5];
            s[5] = s[9];
            s[9] = s[13];
            s[13] = t1;

            s.swap(2, 10);
            s.swap(6, 14);

            let t3 = s[15];
            s[15] = s[11];
            s[11] = s[7];
            s[7] = s[3];
            s[3] = t3;

            if round < 10 {
                for c in 0..4 {
                    let i = c * 4;
                    let (a0, a1, a2, a3) = (s[i], s[i + 1], s[i + 2], s[i + 3]);
                    let t = a0 ^ a1 ^ a2 ^ a3;
                    s[i] = a0 ^ t ^ Self::xtime(a0 ^ a1);
                    s[i + 1] = a1 ^ t ^ Self::xtime(a1 ^ a2);
                    s[i + 2] = a2 ^ t ^ Self::xtime(a2 ^ a3);
                    s[i + 3] = a3 ^ t ^ Self::xtime(a3 ^ a0);
                }
            }

            for i in 0..16 {
                s[i] ^= rk[i];
            }
        }
        s
    }
}

fn aes128_cfb_encrypt(key: &[u8; 16], iv: [u8; 16], data: &mut [u8]) {
    let aes = Aes128::new(key);
    let mut feedback = iv;
    for chunk in data.chunks_mut(16) {
        let ks = aes.encrypt_block(feedback);
        for (b, k) in chunk.iter_mut().zip(ks.iter()) {
            *b ^= *k;
        }
        if chunk.len() == 16 {
            feedback.copy_from_slice(chunk);
        }
    }
}

fn aes128_cfb_decrypt(key: &[u8; 16], iv: [u8; 16], data: &mut [u8]) {
    let aes = Aes128::new(key);
    let mut feedback = iv;
    for chunk in data.chunks_mut(16) {
        let ks = aes.encrypt_block(feedback);
        let mut next_fb = [0u8; 16];
        if chunk.len() == 16 {
            next_fb.copy_from_slice(chunk);
        }
        for (b, k) in chunk.iter_mut().zip(ks.iter()) {
            *b ^= *k;
        }
        feedback = next_fb;
    }
}

// ---------------------------------------------------------------------------
// NIST P-256 (`secp256r1`) Montgomery Field & Jacobian Point Arithmetic
// ---------------------------------------------------------------------------

// Prime p = 2^256 - 2^224 + 2^192 + 2^96 - 1 (little-endian 64-bit limbs).
const P256_P: [u64; 4] =
    [0xFFFF_FFFF_FFFF_FFFF, 0x0000_0000_FFFF_FFFF, 0x0000_0000_0000_0000, 0xFFFF_FFFF_0000_0001];

// p - 2 (Fermat inversion exponent).
const P256_P_MINUS_2: [u64; 4] =
    [0xFFFF_FFFF_FFFF_FFFD, 0x0000_0000_FFFF_FFFF, 0x0000_0000_0000_0000, 0xFFFF_FFFF_0000_0001];

// Group order n.
const P256_N: [u64; 4] =
    [0xF3B9_CAC2_FC63_2551, 0xBCE6_FAAD_A717_9E84, 0xFFFF_FFFF_FFFF_FFFF, 0xFFFF_FFFF_0000_0000];

// Curve constant b in y^2 = x^3 - 3x + b (mod p).
const P256_B: [u64; 4] =
    [0x3BCE_3C3E_27D2_604B, 0x651D_06B0_CC53_B0F6, 0xB3EB_BD55_7698_86BC, 0x5AC6_35D8_AA3A_93E7];

// Generator G = (Gx, Gy).
const P256_GX: [u64; 4] =
    [0xF4A1_3945_D898_C296, 0x7703_7D81_2DEB_33A0, 0xF8BC_E6E5_63A4_40F2, 0x6B17_D1F2_E12C_4247];
const P256_GY: [u64; 4] =
    [0xCBB6_4068_37BF_51F5, 0x2BCE_3357_6B31_5ECE, 0x8EE7_EB4A_7C0F_9E16, 0x4FE3_42E2_FE1A_7F9B];

// R mod p = 2^256 - p (Montgomery representation of 1).
const P256_R_MOD_P: [u64; 4] =
    [0x0000_0000_0000_0001, 0xFFFF_FFFF_0000_0000, 0xFFFF_FFFF_FFFF_FFFF, 0x0000_0000_FFFF_FFFE];

const fn u256_ge(a: [u64; 4], b: [u64; 4]) -> bool {
    let mut i = 4usize;
    while i > 0 {
        i -= 1;
        if a[i] != b[i] {
            return a[i] > b[i];
        }
    }
    true
}

const fn u256_sub_raw(a: [u64; 4], b: [u64; 4]) -> ([u64; 4], bool) {
    let mut out = [0u64; 4];
    let mut borrow = false;
    let mut i = 0usize;
    while i < 4 {
        let (d1, b1) = a[i].overflowing_sub(b[i]);
        let (d2, b2) = d1.overflowing_sub(borrow as u64);
        out[i] = d2;
        borrow = b1 || b2;
        i += 1;
    }
    (out, borrow)
}

const fn u256_add_raw(a: [u64; 4], b: [u64; 4]) -> ([u64; 4], bool) {
    let mut out = [0u64; 4];
    let mut carry = false;
    let mut i = 0usize;
    while i < 4 {
        let (s1, c1) = a[i].overflowing_add(b[i]);
        let (s2, c2) = s1.overflowing_add(carry as u64);
        out[i] = s2;
        carry = c1 || c2;
        i += 1;
    }
    (out, carry)
}

const fn fp_add_raw(a: [u64; 4], b: [u64; 4]) -> [u64; 4] {
    let (sum, carry) = u256_add_raw(a, b);
    if carry || u256_ge(sum, P256_P) { u256_sub_raw(sum, P256_P).0 } else { sum }
}

const fn p256_compute_r2_mod_p() -> [u64; 4] {
    let mut acc = P256_R_MOD_P;
    let mut i = 0usize;
    while i < 256 {
        acc = fp_add_raw(acc, acc);
        i += 1;
    }
    acc
}

// R^2 mod p (computed at compile time for Montgomery conversion).
const P256_R2_MOD_P: [u64; 4] = p256_compute_r2_mod_p();

/// Field element modulo `P256_P` stored in Montgomery form (`val * 2^256 mod p`).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct P256Fp([u64; 4]);

impl P256Fp {
    const ZERO: Self = Self([0, 0, 0, 0]);
    const ONE: Self = Self(P256_R_MOD_P);

    fn is_zero(self) -> bool {
        self.0 == [0, 0, 0, 0]
    }

    fn mont_reduce(mut t: [u64; 8]) -> Self {
        // Because P256_P[0] == 2^64 - 1, -P256_P[0]^(-1) mod 2^64 == 1, so m = t[i].
        let mut carry_hi = 0u64;
        for i in 0..4 {
            let m = t[i];
            let mut c = 0u128;
            for j in 0..4 {
                let v = u128::from(t[i + j]) + u128::from(m) * u128::from(P256_P[j]) + c;
                t[i + j] = v as u64;
                c = v >> 64;
            }
            for tk in &mut t[(i + 4)..8] {
                let v = u128::from(*tk) + c;
                *tk = v as u64;
                c = v >> 64;
            }
            carry_hi += c as u64;
        }
        let res = [t[4], t[5], t[6], t[7]];
        if carry_hi != 0 || u256_ge(res, P256_P) { Self(u256_sub_raw(res, P256_P).0) } else { Self(res) }
    }

    fn mul_raw(a: [u64; 4], b: [u64; 4]) -> [u64; 8] {
        let mut t = [0u64; 8];
        for i in 0..4 {
            let mut c = 0u128;
            for j in 0..4 {
                let v = u128::from(t[i + j]) + u128::from(a[i]) * u128::from(b[j]) + c;
                t[i + j] = v as u64;
                c = v >> 64;
            }
            t[i + 4] = c as u64;
        }
        t
    }

    fn from_canonical(v: [u64; 4]) -> Self {
        Self::mont_reduce(Self::mul_raw(v, P256_R2_MOD_P))
    }

    fn to_canonical(self) -> [u64; 4] {
        Self::mont_reduce([self.0[0], self.0[1], self.0[2], self.0[3], 0, 0, 0, 0]).0
    }

    fn from_be_bytes(bytes: &[u8; 32]) -> Option<Self> {
        let v = [
            u64::from_be_bytes(bytes[24..32].try_into().ok()?),
            u64::from_be_bytes(bytes[16..24].try_into().ok()?),
            u64::from_be_bytes(bytes[8..16].try_into().ok()?),
            u64::from_be_bytes(bytes[0..8].try_into().ok()?),
        ];
        if u256_ge(v, P256_P) {
            return None;
        }
        Some(Self::from_canonical(v))
    }

    fn to_be_bytes(self) -> [u8; 32] {
        let v = self.to_canonical();
        let mut out = [0u8; 32];
        out[0..8].copy_from_slice(&v[3].to_be_bytes());
        out[8..16].copy_from_slice(&v[2].to_be_bytes());
        out[16..24].copy_from_slice(&v[1].to_be_bytes());
        out[24..32].copy_from_slice(&v[0].to_be_bytes());
        out
    }

    fn add(self, rhs: Self) -> Self {
        Self(fp_add_raw(self.0, rhs.0))
    }

    fn sub(self, rhs: Self) -> Self {
        let (diff, borrow) = u256_sub_raw(self.0, rhs.0);
        if borrow { Self(u256_add_raw(diff, P256_P).0) } else { Self(diff) }
    }

    fn double(self) -> Self {
        self.add(self)
    }

    fn triple(self) -> Self {
        self.double().add(self)
    }

    fn mul(self, rhs: Self) -> Self {
        Self::mont_reduce(Self::mul_raw(self.0, rhs.0))
    }

    fn sqr(self) -> Self {
        self.mul(self)
    }

    fn inv(self) -> Self {
        let mut acc = Self::ONE;
        let mut base = self;
        for limb in P256_P_MINUS_2 {
            for bit in 0..64 {
                if ((limb >> bit) & 1) != 0 {
                    acc = acc.mul(base);
                }
                base = base.sqr();
            }
        }
        acc
    }
}

#[derive(Clone, Copy)]
struct P256Jacobian {
    x: P256Fp,
    y: P256Fp,
    z: P256Fp,
}

impl P256Jacobian {
    const INFINITY: Self = Self { x: P256Fp::ZERO, y: P256Fp::ONE, z: P256Fp::ZERO };

    fn from_affine(x: P256Fp, y: P256Fp) -> Self {
        Self { x, y, z: P256Fp::ONE }
    }

    fn generator() -> Self {
        Self::from_affine(P256Fp::from_canonical(P256_GX), P256Fp::from_canonical(P256_GY))
    }

    fn is_infinity(self) -> bool {
        self.z.is_zero()
    }

    fn double(self) -> Self {
        if self.z.is_zero() || self.y.is_zero() {
            return Self::INFINITY;
        }
        // Optimized doubling for a = -3 (EFD dbl-2001-b).
        let delta = self.z.sqr();
        let gamma = self.y.sqr();
        let beta = self.x.mul(gamma);
        let alpha = self.x.sub(delta).mul(self.x.add(delta)).triple();
        let beta4 = beta.double().double();
        let beta8 = beta4.double();
        let x3 = alpha.sqr().sub(beta8);
        let z3 = self.y.add(self.z).sqr().sub(gamma).sub(delta);
        let gamma2_8 = gamma.sqr().double().double().double();
        let y3 = alpha.mul(beta4.sub(x3)).sub(gamma2_8);
        Self { x: x3, y: y3, z: z3 }
    }

    fn add(self, rhs: Self) -> Self {
        if self.is_infinity() {
            return rhs;
        }
        if rhs.is_infinity() {
            return self;
        }
        // General Jacobian addition (EFD add-2007-bl).
        let z1z1 = self.z.sqr();
        let z2z2 = rhs.z.sqr();
        let u1 = self.x.mul(z2z2);
        let u2 = rhs.x.mul(z1z1);
        let s1 = self.y.mul(rhs.z).mul(z2z2);
        let s2 = rhs.y.mul(self.z).mul(z1z1);
        if u1 == u2 {
            return if s1 == s2 { self.double() } else { Self::INFINITY };
        }
        let h = u2.sub(u1);
        let i = h.double().sqr();
        let j = h.mul(i);
        let r = s2.sub(s1).double();
        let v = u1.mul(i);
        let x3 = r.sqr().sub(j).sub(v.double());
        let y3 = r.mul(v.sub(x3)).sub(s1.mul(j).double());
        let z3 = self.z.add(rhs.z).sqr().sub(z1z1).sub(z2z2).mul(h);
        Self { x: x3, y: y3, z: z3 }
    }

    fn to_affine(self) -> Option<([u8; 32], [u8; 32])> {
        if self.is_infinity() {
            return None;
        }
        let z_inv = self.z.inv();
        let z_inv2 = z_inv.sqr();
        let z_inv3 = z_inv2.mul(z_inv);
        let x = self.x.mul(z_inv2).to_be_bytes();
        let y = self.y.mul(z_inv3).to_be_bytes();
        Some((x, y))
    }
}

fn p256_point_from_be_bytes(x_bytes: &[u8; 32], y_bytes: &[u8; 32]) -> Option<P256Jacobian> {
    let x = P256Fp::from_be_bytes(x_bytes)?;
    let y = P256Fp::from_be_bytes(y_bytes)?;
    // Verify y^2 == x^3 - 3x + b (mod p).
    let lhs = y.sqr();
    let b = P256Fp::from_canonical(P256_B);
    let rhs = x.sqr().mul(x).sub(x.triple()).add(b);
    if lhs != rhs {
        return None;
    }
    Some(P256Jacobian::from_affine(x, y))
}

fn p256_scalar_mul(scalar_be: &[u8; 32], point: P256Jacobian) -> P256Jacobian {
    let mut acc = P256Jacobian::INFINITY;
    for &byte in scalar_be {
        for shift in (0..8).rev() {
            acc = acc.double();
            if ((byte >> shift) & 1) != 0 {
                acc = acc.add(point);
            }
        }
    }
    acc
}

fn p256_derive_scalar(seed_32: &[u8; 32]) -> [u8; 32] {
    let mut v = [
        u64::from_be_bytes(seed_32[24..32].try_into().unwrap()),
        u64::from_be_bytes(seed_32[16..24].try_into().unwrap()),
        u64::from_be_bytes(seed_32[8..16].try_into().unwrap()),
        u64::from_be_bytes(seed_32[0..8].try_into().unwrap()),
    ];
    if u256_ge(v, P256_N) {
        v = u256_sub_raw(v, P256_N).0;
    }
    if v == [0, 0, 0, 0] {
        v[0] = 1;
    }
    let mut out = [0u8; 32];
    out[0..8].copy_from_slice(&v[3].to_be_bytes());
    out[8..16].copy_from_slice(&v[2].to_be_bytes());
    out[16..24].copy_from_slice(&v[1].to_be_bytes());
    out[24..32].copy_from_slice(&v[0].to_be_bytes());
    out
}

// ---------------------------------------------------------------------------
// Safe big-endian TPM 2.0 wire reader helper
// ---------------------------------------------------------------------------

struct TpmReader<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> TpmReader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }

    fn remaining(&self) -> usize {
        self.data.len().saturating_sub(self.pos)
    }

    fn read_u8(&mut self) -> Result<u8, u32> {
        let b = *self.data.get(self.pos).ok_or(TPM_RC_COMMAND_SIZE)?;
        self.pos += 1;
        Ok(b)
    }

    fn read_u16(&mut self) -> Result<u16, u32> {
        let s = self.read_bytes(2)?;
        Ok(u16::from_be_bytes([s[0], s[1]]))
    }

    fn read_u32(&mut self) -> Result<u32, u32> {
        let s = self.read_bytes(4)?;
        Ok(u32::from_be_bytes([s[0], s[1], s[2], s[3]]))
    }

    fn read_u64(&mut self) -> Result<u64, u32> {
        let s = self.read_bytes(8)?;
        Ok(u64::from_be_bytes([s[0], s[1], s[2], s[3], s[4], s[5], s[6], s[7]]))
    }

    fn read_bytes(&mut self, n: usize) -> Result<&'a [u8], u32> {
        let end = self.pos.checked_add(n).ok_or(TPM_RC_SIZE)?;
        if end > self.data.len() {
            return Err(TPM_RC_COMMAND_SIZE);
        }
        let s = &self.data[self.pos..end];
        self.pos = end;
        Ok(s)
    }

    fn read_tpm2b(&mut self) -> Result<&'a [u8], u32> {
        let len = usize::from(self.read_u16()?);
        self.read_bytes(len)
    }
}

fn push_tpm2b(dst: &mut Vec<u8>, bytes: &[u8]) {
    dst.extend_from_slice(&(bytes.len() as u16).to_be_bytes());
    dst.extend_from_slice(bytes);
}

fn pad_coord_32(src: &[u8]) -> Result<[u8; 32], u32> {
    if src.len() > 32 {
        return Err(TPM_RC_SIZE);
    }
    let mut out = [0u8; 32];
    out[32 - src.len()..].copy_from_slice(src);
    Ok(out)
}

// ---------------------------------------------------------------------------
// `BuiltinTpm2Backend`: Self-contained in-process TPM 2.0 emulator
// ---------------------------------------------------------------------------

// `TPMA_CC` bitfields (TCG TPM 2.0 Part 2 Table 29).
const TPMA_CC_NV: u32 = 1 << 22;
const TPMA_CC_FLUSHED: u32 = 1 << 24;
const TPMA_CC_CHANDLES_SHIFT: u32 = 25;
const TPMA_CC_RHANDLE: u32 = 1 << 28;

// Supported `TPMA_CC` entries sorted strictly ascending by command index (bits 15:0).
// Linux `tpm2-cmd.c` caches these in `cc_attrs_tbl` and both `tpm2-space.c` and
// `tpm2-sessions.c` rely on `cHandles` (bits [27:25]) and `rHandle` (bit 28).
const SUPPORTED_COMMANDS: &[u32] = &[
    TPM2_CC_CREATE_PRIMARY | (1 << TPMA_CC_CHANDLES_SHIFT) | TPMA_CC_RHANDLE,
    TPM2_CC_SELF_TEST,
    TPM2_CC_STARTUP,
    TPM2_CC_SHUTDOWN,
    TPM2_CC_CONTEXT_LOAD | TPMA_CC_RHANDLE,
    TPM2_CC_CONTEXT_SAVE | (1 << TPMA_CC_CHANDLES_SHIFT),
    TPM2_CC_FLUSH_CONTEXT | TPMA_CC_FLUSHED,
    TPM2_CC_READ_PUBLIC | (1 << TPMA_CC_CHANDLES_SHIFT),
    TPM2_CC_START_AUTH_SESSION | (2 << TPMA_CC_CHANDLES_SHIFT) | TPMA_CC_RHANDLE,
    TPM2_CC_GET_CAPABILITY,
    TPM2_CC_GET_RANDOM,
    TPM2_CC_PCR_READ,
    TPM2_CC_READ_CLOCK,
    TPM2_CC_PCR_EXTEND | TPMA_CC_NV | (1 << TPMA_CC_CHANDLES_SHIFT),
    TPM2_CC_TEST_PARMS,
];

// `TPMA_ALGORITHM` bitfields (TCG TPM 2.0 Part 2 Table 30).
const TPMA_ALGORITHM_ASYMMETRIC: u32 = 1 << 0;
const TPMA_ALGORITHM_SYMMETRIC: u32 = 1 << 1;
const TPMA_ALGORITHM_HASH: u32 = 1 << 2;
const TPMA_ALGORITHM_OBJECT: u32 = 1 << 3;
const TPMA_ALGORITHM_SIGNING: u32 = 1 << 8;
const TPMA_ALGORITHM_ENCRYPTING: u32 = 1 << 9;

// Supported algorithms sorted strictly ascending by `TPM_ALG_ID`.
const SUPPORTED_ALGS: &[(u16, u32)] = &[
    (TPM_ALG_HMAC, TPMA_ALGORITHM_HASH | TPMA_ALGORITHM_SIGNING),
    (TPM_ALG_AES, TPMA_ALGORITHM_SYMMETRIC),
    (
        TPM_ALG_KEYEDHASH,
        TPMA_ALGORITHM_HASH | TPMA_ALGORITHM_OBJECT | TPMA_ALGORITHM_SIGNING | TPMA_ALGORITHM_ENCRYPTING,
    ),
    (TPM_ALG_SHA256, TPMA_ALGORITHM_HASH),
    (TPM_ALG_ECC, TPMA_ALGORITHM_ASYMMETRIC | TPMA_ALGORITHM_OBJECT),
    (TPM_ALG_CFB, TPMA_ALGORITHM_SYMMETRIC | TPMA_ALGORITHM_ENCRYPTING),
];

const SUPPORTED_ECC_CURVES: &[u16] = &[TPM_ECC_NIST_P256];

// `PT_FIXED` (`0x100..=0x1FF`) properties sorted strictly ascending by `TPM_PT` ID.
const FIXED_TPM_PROPERTIES: &[(u32, u32)] = &[
    (0x100, 0x322E_3000),                     // TPM_PT_FAMILY_INDICATOR ("2.0\0")
    (0x101, 0),                               // TPM_PT_LEVEL
    (0x102, 159),                             // TPM_PT_REVISION (1.59)
    (0x103, 1),                               // TPM_PT_DAY_OF_YEAR
    (0x104, 2026),                            // TPM_PT_YEAR
    (0x105, 0x4748_5354),                     // TPM_PT_MANUFACTURER ("GHST")
    (0x106, 0x4775_6573),                     // TPM_PT_VENDOR_STRING_1 ("Gues")
    (0x107, 0x7468_6F75),                     // TPM_PT_VENDOR_STRING_2 ("thou")
    (0x108, 0x7365_0000),                     // TPM_PT_VENDOR_STRING_3 ("se\0\0")
    (0x109, 0x0000_0000),                     // TPM_PT_VENDOR_STRING_4
    (0x10A, 1),                               // TPM_PT_VENDOR_TPM_TYPE
    (0x10B, 0x0001_0000),                     // TPM_PT_FIRMWARE_VERSION_1 (v1.0)
    (0x10C, 0x0000_0001),                     // TPM_PT_FIRMWARE_VERSION_2
    (0x10D, 1024),                            // TPM_PT_INPUT_BUFFER
    (0x10E, 3),                               // TPM_PT_HR_TRANSIENT_MIN
    (0x10F, 7),                               // TPM_PT_HR_PERSISTENT_MIN
    (0x110, 3),                               // TPM_PT_HR_LOADED_MIN
    (0x111, 64),                              // TPM_PT_ACTIVE_SESSIONS_MAX
    (0x112, TPM_PCR_COUNT as u32),            // TPM_PT_PCR_COUNT
    (0x113, 3),                               // TPM_PT_PCR_SELECT_MIN
    (0x114, 0xFFFF),                          // TPM_PT_CONTEXT_GAP_MAX
    (0x116, 0),                               // TPM_PT_NV_COUNTERS_MAX
    (0x117, 2048),                            // TPM_PT_NV_INDEX_MAX
    (0x118, 0x07),                            // TPM_PT_MEMORY
    (0x119, 1024),                            // TPM_PT_CLOCK_UPDATE
    (0x11A, TPM_ALG_SHA256 as u32),           // TPM_PT_CONTEXT_HASH
    (0x11B, TPM_ALG_AES as u32),              // TPM_PT_CONTEXT_SYM
    (0x11C, 128),                             // TPM_PT_CONTEXT_SYM_SIZE
    (0x11D, 255),                             // TPM_PT_ORDERLY_COUNT
    (0x11E, TPM_CRB_DATA_BUFFER_SIZE as u32), // TPM_PT_MAX_COMMAND_SIZE (3968)
    (0x11F, TPM_CRB_DATA_BUFFER_SIZE as u32), // TPM_PT_MAX_RESPONSE_SIZE (3968)
    (0x120, TPM_SHA256_DIGEST_SIZE as u32),   // TPM_PT_MAX_DIGEST (32)
    (0x121, 1024),                            // TPM_PT_MAX_OBJECT_CONTEXT
    (0x122, 512),                             // TPM_PT_MAX_SESSION_CONTEXT
    (0x123, 0x322E_3000),                     // TPM_PT_PS_FAMILY_INDICATOR
    (0x124, 0),                               // TPM_PT_PS_LEVEL
    (0x125, 105),                             // TPM_PT_PS_REVISION
    (0x126, 1),                               // TPM_PT_PS_DAY_OF_YEAR
    (0x127, 2026),                            // TPM_PT_PS_YEAR
    (0x128, 128),                             // TPM_PT_SPLIT_MAX
    (0x129, SUPPORTED_COMMANDS.len() as u32), // TPM_PT_TOTAL_COMMANDS
    (0x12A, SUPPORTED_COMMANDS.len() as u32), // TPM_PT_LIBRARY_COMMANDS
    (0x12B, 0),                               // TPM_PT_VENDOR_COMMANDS
    (0x12C, 1024),                            // TPM_PT_NV_BUFFER_MAX
    (0x12D, 0),                               // TPM_PT_MODES
    (0x12E, 1024),                            // TPM_PT_MAX_CAP_BUFFER
];

// `PT_VAR` (`0x200..=0x2FF`) baseline properties sorted strictly ascending by `TPM_PT` ID.
const VAR_TPM_PROPERTIES: &[(u32, u32)] = &[
    (0x200, 0),    // TPM_PT_PERMANENT
    (0x201, 0x07), // TPM_PT_STARTUP_CLEAR (phEnable | shEnable | ehEnable)
    (0x202, 0),    // TPM_PT_HR_NV_INDEX
    (0x203, 0),    // TPM_PT_HR_LOADED
    (0x204, 3),    // TPM_PT_HR_LOADED_AVAIL
    (0x205, 0),    // TPM_PT_HR_ACTIVE
    (0x206, 64),   // TPM_PT_HR_ACTIVE_AVAIL
    (0x207, 3),    // TPM_PT_HR_TRANSIENT_AVAIL
    (0x208, 0),    // TPM_PT_HR_PERSISTENT
    (0x209, 7),    // TPM_PT_HR_PERSISTENT_AVAIL
    (0x20A, 0),    // TPM_PT_NV_COUNTERS
    (0x20B, 7),    // TPM_PT_NV_COUNTERS_AVAIL
    (0x20C, 0),    // TPM_PT_ALGORITHM_SET
    (0x20D, 0),    // TPM_PT_LOADED_CURVES
    (0x20E, 0),    // TPM_PT_LOCKOUT_COUNTER
    (0x20F, 32),   // TPM_PT_MAX_AUTH_FAIL
    (0x210, 1000), // TPM_PT_LOCKOUT_INTERVAL
    (0x211, 1000), // TPM_PT_LOCKOUT_RECOVERY
];

const CONTEXT_KIND_OBJECT: u8 = 1;
const CONTEXT_KIND_SESSION: u8 = 2;

#[derive(Clone)]
struct LoadedObject {
    hierarchy: u32,
    private_key: [u8; 32],
    public_x: [u8; 32],
    public_y: [u8; 32],
    public_area: Vec<u8>,
    name: Vec<u8>,
    qualified_name: Vec<u8>,
    auth_value: Vec<u8>,
}

impl LoadedObject {
    fn encode_context_body(&self) -> Vec<u8> {
        let mut out = Vec::new();
        out.push(CONTEXT_KIND_OBJECT);
        out.extend_from_slice(&self.hierarchy.to_be_bytes());
        out.extend_from_slice(&self.private_key);
        out.extend_from_slice(&self.public_x);
        out.extend_from_slice(&self.public_y);
        push_tpm2b(&mut out, &self.public_area);
        push_tpm2b(&mut out, &self.name);
        push_tpm2b(&mut out, &self.qualified_name);
        push_tpm2b(&mut out, &self.auth_value);
        out
    }

    fn decode_context_body(body: &[u8]) -> Result<Self, u32> {
        let mut r = TpmReader::new(body);
        if r.read_u8()? != CONTEXT_KIND_OBJECT {
            return Err(TPM_RC_INTEGRITY);
        }
        let hierarchy = r.read_u32()?;
        let private_key: [u8; 32] = r.read_bytes(32)?.try_into().map_err(|_| TPM_RC_INTEGRITY)?;
        let public_x: [u8; 32] = r.read_bytes(32)?.try_into().map_err(|_| TPM_RC_INTEGRITY)?;
        let public_y: [u8; 32] = r.read_bytes(32)?.try_into().map_err(|_| TPM_RC_INTEGRITY)?;
        let public_area = r.read_tpm2b()?.to_vec();
        let name = r.read_tpm2b()?.to_vec();
        let qualified_name = r.read_tpm2b()?.to_vec();
        let auth_value = r.read_tpm2b()?.to_vec();
        if r.remaining() != 0 {
            return Err(TPM_RC_INTEGRITY);
        }
        Ok(Self { hierarchy, private_key, public_x, public_y, public_area, name, qualified_name, auth_value })
    }
}

#[derive(Clone)]
struct AuthSession {
    session_type: u8,
    auth_hash: u16,
    sym_alg: u16,
    sym_key_bits: u16,
    sym_mode: u16,
    session_key: Vec<u8>,
    nonce_tpm: [u8; 32],
    bound_entity_name: Option<Vec<u8>>,
}

impl AuthSession {
    fn supports_aes128_cfb(&self) -> bool {
        self.sym_alg == TPM_ALG_AES && self.sym_key_bits == 128 && self.sym_mode == TPM_ALG_CFB
    }

    fn encode_context_body(&self) -> Vec<u8> {
        let mut out = Vec::new();
        out.push(CONTEXT_KIND_SESSION);
        out.push(self.session_type);
        out.extend_from_slice(&self.auth_hash.to_be_bytes());
        out.extend_from_slice(&self.sym_alg.to_be_bytes());
        out.extend_from_slice(&self.sym_key_bits.to_be_bytes());
        out.extend_from_slice(&self.sym_mode.to_be_bytes());
        push_tpm2b(&mut out, &self.session_key);
        out.extend_from_slice(&self.nonce_tpm);
        match &self.bound_entity_name {
            Some(name) => {
                out.push(1);
                push_tpm2b(&mut out, name);
            }
            None => out.push(0),
        }
        out
    }

    fn decode_context_body(body: &[u8]) -> Result<Self, u32> {
        let mut r = TpmReader::new(body);
        if r.read_u8()? != CONTEXT_KIND_SESSION {
            return Err(TPM_RC_INTEGRITY);
        }
        let session_type = r.read_u8()?;
        let auth_hash = r.read_u16()?;
        let sym_alg = r.read_u16()?;
        let sym_key_bits = r.read_u16()?;
        let sym_mode = r.read_u16()?;
        let session_key = r.read_tpm2b()?.to_vec();
        let nonce_tpm: [u8; 32] = r.read_bytes(32)?.try_into().map_err(|_| TPM_RC_INTEGRITY)?;
        let bound_entity_name = match r.read_u8()? {
            0 => None,
            1 => Some(r.read_tpm2b()?.to_vec()),
            _ => return Err(TPM_RC_INTEGRITY),
        };
        if r.remaining() != 0 {
            return Err(TPM_RC_INTEGRITY);
        }
        Ok(Self {
            session_type,
            auth_hash,
            sym_alg,
            sym_key_bits,
            sym_mode,
            session_key,
            nonce_tpm,
            bound_entity_name,
        })
    }
}

struct CommandMeta {
    c_handles: usize,
    r_handle: bool,
    auth_handles: usize,
    can_decrypt_first_param: bool,
    can_encrypt_first_rsp_param: bool,
}

fn command_meta(cc: u32) -> Option<CommandMeta> {
    let m = match cc {
        TPM2_CC_CREATE_PRIMARY => CommandMeta {
            c_handles: 1,
            r_handle: true,
            auth_handles: 1,
            can_decrypt_first_param: true,
            can_encrypt_first_rsp_param: true,
        },
        TPM2_CC_SELF_TEST
        | TPM2_CC_STARTUP
        | TPM2_CC_SHUTDOWN
        | TPM2_CC_FLUSH_CONTEXT
        | TPM2_CC_GET_CAPABILITY
        | TPM2_CC_PCR_READ
        | TPM2_CC_READ_CLOCK
        | TPM2_CC_TEST_PARMS => CommandMeta {
            c_handles: 0,
            r_handle: false,
            auth_handles: 0,
            can_decrypt_first_param: false,
            can_encrypt_first_rsp_param: false,
        },
        TPM2_CC_CONTEXT_LOAD => CommandMeta {
            c_handles: 0,
            r_handle: true,
            auth_handles: 0,
            can_decrypt_first_param: false,
            can_encrypt_first_rsp_param: false,
        },
        TPM2_CC_CONTEXT_SAVE => CommandMeta {
            c_handles: 1,
            r_handle: false,
            auth_handles: 0,
            can_decrypt_first_param: false,
            can_encrypt_first_rsp_param: false,
        },
        TPM2_CC_READ_PUBLIC => CommandMeta {
            c_handles: 1,
            r_handle: false,
            auth_handles: 0,
            can_decrypt_first_param: false,
            can_encrypt_first_rsp_param: true,
        },
        TPM2_CC_START_AUTH_SESSION => CommandMeta {
            c_handles: 2,
            r_handle: true,
            auth_handles: 0,
            can_decrypt_first_param: true,
            can_encrypt_first_rsp_param: true,
        },
        TPM2_CC_GET_RANDOM => CommandMeta {
            c_handles: 0,
            r_handle: false,
            auth_handles: 0,
            can_decrypt_first_param: false,
            can_encrypt_first_rsp_param: true,
        },
        TPM2_CC_PCR_EXTEND => CommandMeta {
            c_handles: 1,
            r_handle: false,
            auth_handles: 1,
            can_decrypt_first_param: false,
            can_encrypt_first_rsp_param: false,
        },
        _ => return None,
    };
    Some(m)
}

struct ParsedAuthCmd {
    session_handle: u32,
    nonce_caller: Vec<u8>,
    attrs: u8,
    hmac: Vec<u8>,
}

fn parse_sym_def(r: &mut TpmReader<'_>) -> Result<(u16, u16, u16), u32> {
    let alg = r.read_u16()?;
    match alg {
        TPM_ALG_NULL => Ok((TPM_ALG_NULL, 0, TPM_ALG_NULL)),
        TPM_ALG_AES => {
            let key_bits = r.read_u16()?;
            let mode = r.read_u16()?;
            if key_bits != 128 || mode != TPM_ALG_CFB {
                return Err(TPM_RC_SYMMETRIC);
            }
            Ok((TPM_ALG_AES, key_bits, mode))
        }
        TPM_ALG_XOR => {
            let hash = r.read_u16()?;
            if hash != TPM_ALG_SHA256 {
                return Err(TPM_RC_HASH);
            }
            Ok((TPM_ALG_XOR, 0, hash))
        }
        _ => Err(TPM_RC_SYMMETRIC),
    }
}

fn parse_ecc_parms(r: &mut TpmReader<'_>) -> Result<(), u32> {
    let _sym = parse_sym_def(r)?;
    let scheme = r.read_u16()?;
    match scheme {
        TPM_ALG_NULL => {}
        TPM_ALG_ECDSA | TPM_ALG_ECDH | TPM_ALG_SM2 | TPM_ALG_ECSCHNORR | TPM_ALG_ECMQV => {
            let _hash_alg = r.read_u16()?;
        }
        TPM_ALG_ECDAA => {
            let _hash_alg = r.read_u16()?;
            let _count = r.read_u16()?;
        }
        _ => return Err(TPM_RC_SCHEME),
    }
    let curve_id = r.read_u16()?;
    if curve_id != TPM_ECC_NIST_P256 {
        return Err(TPM_RC_CURVE);
    }
    let kdf_alg = r.read_u16()?;
    match kdf_alg {
        TPM_ALG_NULL => {}
        TPM_ALG_KDF1_SP800_56A | TPM_ALG_KDF2 | TPM_ALG_KDF1_SP800_108 => {
            let hash_alg = r.read_u16()?;
            if hash_alg != TPM_ALG_SHA256 {
                return Err(TPM_RC_HASH);
            }
        }
        _ => return Err(TPM_RC_SCHEME),
    }
    Ok(())
}

struct BuiltinTpm2State {
    started: bool,
    locality: u8,
    pcr_sha256: [[u8; TPM_SHA256_DIGEST_SIZE]; TPM_PCR_COUNT],
    pcr_update_counter: u32,
    reset_count: u32,
    restart_count: u32,
    boot_instant: Instant,
    fallback_rng: u64,
    null_seed: [u8; 32],
    owner_seed: [u8; 32],
    endorsement_seed: [u8; 32],
    platform_seed: [u8; 32],
    boot_context_key: [u8; 32],
    context_counter: u64,
    loaded_objects: BTreeMap<u32, LoadedObject>,
    sessions: BTreeMap<u32, AuthSession>,
}

impl BuiltinTpm2State {
    fn new() -> Self {
        static SEED_COUNTER: AtomicU64 = AtomicU64::new(1);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(0x9E37_79B9_7F4A_7C15);
        let seq = SEED_COUNTER.fetch_add(1, Ordering::Relaxed);
        let mut st = Self {
            started: false,
            locality: 0,
            pcr_sha256: [[0u8; TPM_SHA256_DIGEST_SIZE]; TPM_PCR_COUNT],
            pcr_update_counter: 0,
            reset_count: 0,
            restart_count: 0,
            boot_instant: Instant::now(),
            fallback_rng: nanos ^ seq.wrapping_mul(0x9E37_79B9_7F4A_7C15),
            null_seed: [0u8; 32],
            owner_seed: [0u8; 32],
            endorsement_seed: [0u8; 32],
            platform_seed: [0u8; 32],
            boot_context_key: [0u8; 32],
            context_counter: 0,
            loaded_objects: BTreeMap::new(),
            sessions: BTreeMap::new(),
        };
        let mut init_seeds = [0u8; 160];
        st.fill_random(&mut init_seeds);
        st.null_seed.copy_from_slice(&init_seeds[0..32]);
        st.owner_seed.copy_from_slice(&init_seeds[32..64]);
        st.endorsement_seed.copy_from_slice(&init_seeds[64..96]);
        st.platform_seed.copy_from_slice(&init_seeds[96..128]);
        st.boot_context_key.copy_from_slice(&init_seeds[128..160]);
        st
    }

    fn fill_random(&mut self, dst: &mut [u8]) {
        for chunk in dst.chunks_mut(256) {
            // `getentropy` accepts up to 256 bytes per call on macOS/POSIX.
            // SAFETY: `chunk.as_mut_ptr()` is valid for writes of `chunk.len()` bytes.
            let rc = unsafe { libc::getentropy(chunk.as_mut_ptr().cast(), chunk.len()) };
            if rc == 0 {
                continue;
            }
            // Fallback SplitMix64 if `getentropy` ever fails.
            for sub in chunk.chunks_mut(8) {
                self.fallback_rng = self.fallback_rng.wrapping_add(0x9E37_79B9_7F4A_7C15);
                let mut z = self.fallback_rng;
                z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
                z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
                z ^= z >> 31;
                let bytes = z.to_le_bytes();
                sub.copy_from_slice(&bytes[..sub.len()]);
            }
        }
    }

    fn hierarchy_seed(&self, hierarchy: u32) -> Result<&[u8; 32], u32> {
        match hierarchy {
            TPM_RH_NULL => Ok(&self.null_seed),
            TPM_RH_OWNER => Ok(&self.owner_seed),
            TPM_RH_ENDORSEMENT => Ok(&self.endorsement_seed),
            TPM_RH_PLATFORM => Ok(&self.platform_seed),
            _ => Err(TPM_RC_HIERARCHY),
        }
    }

    fn context_mac_key(&self, hierarchy: u32) -> [u8; 32] {
        if hierarchy == TPM_RH_NULL {
            hmac_sha256(&self.null_seed, b"CONTEXT_NULL\0")
        } else {
            hmac_sha256(&self.boot_context_key, &hierarchy.to_be_bytes())
        }
    }

    fn entity_name(&self, handle: u32) -> Vec<u8> {
        if let Some(obj) = self.loaded_objects.get(&handle) {
            obj.name.clone()
        } else {
            handle.to_be_bytes().to_vec()
        }
    }

    fn entity_auth_value(&self, handle: u32) -> Vec<u8> {
        if let Some(obj) = self.loaded_objects.get(&handle) { obj.auth_value.clone() } else { Vec::new() }
    }

    fn allocate_transient_handle(&self) -> Result<u32, u32> {
        if self.loaded_objects.len() >= TPM_MAX_LOADED_OBJECTS {
            return Err(TPM_RC_OBJECT_MEMORY);
        }
        let base = TPM_HT_TRANSIENT << 24;
        for slot in 0..(TPM_MAX_LOADED_OBJECTS as u32) {
            let h = base | slot;
            if !self.loaded_objects.contains_key(&h) {
                return Ok(h);
            }
        }
        Err(TPM_RC_OBJECT_MEMORY)
    }

    fn allocate_session_handle(&self, session_type: u8) -> Result<u32, u32> {
        if self.sessions.len() >= TPM_MAX_ACTIVE_SESSIONS {
            return Err(TPM_RC_SESSION_MEMORY);
        }
        let ht = if session_type == TPM_SE_HMAC { TPM_HT_HMAC_SESSION } else { TPM_HT_POLICY_SESSION };
        let base = ht << 24;
        for slot in 0..(TPM_MAX_ACTIVE_SESSIONS as u32) {
            let h = base | slot;
            if !self.sessions.contains_key(&h) {
                return Ok(h);
            }
        }
        Err(TPM_RC_SESSION_MEMORY)
    }

    fn handle_startup(&mut self, params: &[u8]) -> Result<(Option<u32>, Vec<u8>), u32> {
        let mut r = TpmReader::new(params);
        let startup_type = r.read_u16()?;
        match startup_type {
            TPM_SU_CLEAR => {
                if self.started {
                    return Err(TPM_RC_INITIALIZE);
                }
                self.started = true;
                self.pcr_sha256 = [[0u8; TPM_SHA256_DIGEST_SIZE]; TPM_PCR_COUNT];
                self.pcr_update_counter = 0;
                self.reset_count = self.reset_count.wrapping_add(1);
                self.loaded_objects.clear();
                self.sessions.clear();
                let mut fresh = [0u8; 64];
                self.fill_random(&mut fresh);
                self.null_seed.copy_from_slice(&fresh[0..32]);
                self.boot_context_key.copy_from_slice(&fresh[32..64]);
                Ok((None, Vec::new()))
            }
            TPM_SU_STATE => {
                if self.started {
                    return Err(TPM_RC_INITIALIZE);
                }
                self.started = true;
                self.restart_count = self.restart_count.wrapping_add(1);
                self.loaded_objects.clear();
                self.sessions.clear();
                let mut fresh_null = [0u8; 32];
                self.fill_random(&mut fresh_null);
                self.null_seed = fresh_null;
                Ok((None, Vec::new()))
            }
            _ => Err(TPM_RC_VALUE),
        }
    }

    fn handle_self_test(&self, params: &[u8]) -> Result<(Option<u32>, Vec<u8>), u32> {
        if params.is_empty() {
            return Err(TPM_RC_COMMAND_SIZE);
        }
        Ok((None, Vec::new()))
    }

    fn handle_shutdown(&mut self, params: &[u8]) -> Result<(Option<u32>, Vec<u8>), u32> {
        let mut r = TpmReader::new(params);
        let shutdown_type = r.read_u16()?;
        if shutdown_type != TPM_SU_CLEAR && shutdown_type != TPM_SU_STATE {
            return Err(TPM_RC_VALUE);
        }
        self.started = false;
        Ok((None, Vec::new()))
    }

    fn handle_get_random(&mut self, params: &[u8]) -> Result<(Option<u32>, Vec<u8>), u32> {
        let mut r = TpmReader::new(params);
        let requested = usize::from(r.read_u16()?);
        let count = requested.min(TPM_MAX_GET_RANDOM_BYTES);
        let mut bytes = vec![0u8; count];
        self.fill_random(&mut bytes);
        let mut out = Vec::with_capacity(2 + count);
        push_tpm2b(&mut out, &bytes);
        Ok((None, out))
    }

    fn live_var_property(&self, id: u32, baseline: u32) -> u32 {
        match id {
            0x203 => self.loaded_objects.len() as u32,
            0x204 => 3usize.saturating_sub(self.loaded_objects.len()) as u32,
            0x205 => self.sessions.len() as u32,
            0x206 => TPM_MAX_ACTIVE_SESSIONS.saturating_sub(self.sessions.len()) as u32,
            0x207 => 3usize.saturating_sub(self.loaded_objects.len()) as u32,
            _ => baseline,
        }
    }

    fn handle_get_capability(&self, params: &[u8]) -> Result<(Option<u32>, Vec<u8>), u32> {
        let mut r = TpmReader::new(params);
        let cap = r.read_u32()?;
        let prop = r.read_u32()?;
        let prop_count = r.read_u32()?;
        let max_count = (prop_count as usize).min(256);

        let mut body = Vec::new();
        let more_data: u8;

        match cap {
            TPM_CAP_TPM_PROPERTIES => {
                let is_var = (0x200..0x300).contains(&prop);
                let table: &[(u32, u32)] = if prop < 0x200 {
                    FIXED_TPM_PROPERTIES
                } else if is_var {
                    VAR_TPM_PROPERTIES
                } else {
                    &[]
                };
                let start_idx = table.partition_point(|&(id, _)| id < prop);
                let matching = &table[start_idx..];
                let take = matching.len().min(max_count);
                more_data = u8::from(matching.len() > take);

                body.extend_from_slice(&(take as u32).to_be_bytes());
                for &(id, val) in &matching[..take] {
                    let effective = if is_var { self.live_var_property(id, val) } else { val };
                    body.extend_from_slice(&id.to_be_bytes());
                    body.extend_from_slice(&effective.to_be_bytes());
                }
            }
            TPM_CAP_PCRS => {
                if max_count == 0 {
                    more_data = 1;
                    body.extend_from_slice(&0u32.to_be_bytes());
                } else {
                    more_data = 0;
                    // `TPML_PCR_SELECTION`: 1 SHA-256 bank, 3-byte bitmap covering PCRs 0..=23.
                    body.extend_from_slice(&1u32.to_be_bytes());
                    body.extend_from_slice(&TPM_ALG_SHA256.to_be_bytes());
                    body.push(3);
                    body.extend_from_slice(&[0xFF, 0xFF, 0xFF]);
                }
            }
            TPM_CAP_COMMANDS => {
                let start_idx = SUPPORTED_COMMANDS.partition_point(|&cca| (cca & 0xFFFF) < prop);
                let matching = &SUPPORTED_COMMANDS[start_idx..];
                let take = matching.len().min(max_count);
                more_data = u8::from(matching.len() > take);

                body.extend_from_slice(&(take as u32).to_be_bytes());
                for &cca in &matching[..take] {
                    body.extend_from_slice(&cca.to_be_bytes());
                }
            }
            TPM_CAP_ALGS => {
                let start_idx = SUPPORTED_ALGS.partition_point(|&(alg, _)| u32::from(alg) < prop);
                let matching = &SUPPORTED_ALGS[start_idx..];
                let take = matching.len().min(max_count);
                more_data = u8::from(matching.len() > take);

                body.extend_from_slice(&(take as u32).to_be_bytes());
                for &(alg, attrs) in &matching[..take] {
                    body.extend_from_slice(&alg.to_be_bytes());
                    body.extend_from_slice(&attrs.to_be_bytes());
                }
            }
            TPM_CAP_ECC_CURVES => {
                let start_idx = SUPPORTED_ECC_CURVES.partition_point(|&c| u32::from(c) < prop);
                let matching = &SUPPORTED_ECC_CURVES[start_idx..];
                let take = matching.len().min(max_count);
                more_data = u8::from(matching.len() > take);

                body.extend_from_slice(&(take as u32).to_be_bytes());
                for &curve in &matching[..take] {
                    body.extend_from_slice(&curve.to_be_bytes());
                }
            }
            TPM_CAP_HANDLES => {
                let ht = prop >> 24;
                let matching: Vec<u32> = match ht {
                    TPM_HT_TRANSIENT => self.loaded_objects.keys().copied().filter(|&h| h >= prop).collect(),
                    TPM_HT_HMAC_SESSION | TPM_HT_POLICY_SESSION => {
                        self.sessions.keys().copied().filter(|&h| (h >> 24) == ht && h >= prop).collect()
                    }
                    _ => Vec::new(),
                };
                let take = matching.len().min(max_count);
                more_data = u8::from(matching.len() > take);
                body.extend_from_slice(&(take as u32).to_be_bytes());
                for &h in &matching[..take] {
                    body.extend_from_slice(&h.to_be_bytes());
                }
            }
            TPM_CAP_PP_COMMANDS | TPM_CAP_AUDIT_COMMANDS | TPM_CAP_PCR_PROPERTIES => {
                more_data = 0;
                body.extend_from_slice(&0u32.to_be_bytes());
            }
            _ => return Err(TPM_RC_VALUE),
        }

        let mut out = Vec::with_capacity(1 + 4 + body.len());
        out.push(more_data);
        out.extend_from_slice(&cap.to_be_bytes());
        out.extend_from_slice(&body);
        Ok((None, out))
    }

    fn handle_pcr_read(&self, params: &[u8]) -> Result<(Option<u32>, Vec<u8>), u32> {
        let mut r = TpmReader::new(params);
        let sel_count = r.read_u32()? as usize;
        if sel_count > 16 {
            return Err(TPM_RC_SIZE);
        }

        let mut sel_out = Vec::new();
        sel_out.extend_from_slice(&(sel_count as u32).to_be_bytes());
        let mut digests: Vec<[u8; TPM_SHA256_DIGEST_SIZE]> = Vec::new();

        for _ in 0..sel_count {
            let hash = r.read_u16()?;
            let sizeof_select = usize::from(r.read_u8()?);
            if sizeof_select > 4 {
                return Err(TPM_RC_SIZE);
            }
            let in_bitmap = r.read_bytes(sizeof_select)?;

            let mut out_bitmap = vec![0u8; sizeof_select];
            if hash == TPM_ALG_SHA256 {
                for (pcr_idx, digest) in self.pcr_sha256.iter().enumerate() {
                    let byte_idx = pcr_idx / 8;
                    let mask = 1u8 << (pcr_idx % 8);
                    if byte_idx < sizeof_select && (in_bitmap[byte_idx] & mask) != 0 {
                        out_bitmap[byte_idx] |= mask;
                        digests.push(*digest);
                    }
                }
            }

            sel_out.extend_from_slice(&hash.to_be_bytes());
            sel_out.push(sizeof_select as u8);
            sel_out.extend_from_slice(&out_bitmap);
        }

        let mut out =
            Vec::with_capacity(4 + sel_out.len() + 4 + digests.len() * (2 + TPM_SHA256_DIGEST_SIZE));
        out.extend_from_slice(&self.pcr_update_counter.to_be_bytes());
        out.extend_from_slice(&sel_out);
        out.extend_from_slice(&(digests.len() as u32).to_be_bytes());
        for d in &digests {
            push_tpm2b(&mut out, d);
        }
        Ok((None, out))
    }

    fn handle_pcr_extend(&mut self, handles: &[u32], params: &[u8]) -> Result<(Option<u32>, Vec<u8>), u32> {
        let pcr_handle = handles[0];
        let mut r = TpmReader::new(params);
        let digest_count = r.read_u32()? as usize;
        if digest_count > 16 {
            return Err(TPM_RC_SIZE);
        }

        let mut sha256_digests: Vec<[u8; TPM_SHA256_DIGEST_SIZE]> = Vec::new();
        for _ in 0..digest_count {
            let alg = r.read_u16()?;
            let digest_len = match alg {
                TPM_ALG_SHA1 => 20,
                TPM_ALG_SHA256 | TPM_ALG_SM3_256 => 32,
                TPM_ALG_SHA384 => 48,
                TPM_ALG_SHA512 => 64,
                TPM_ALG_NULL => 0,
                _ => return Err(TPM_RC_HASH),
            };
            let bytes = r.read_bytes(digest_len)?;
            if alg == TPM_ALG_SHA256 {
                let mut d = [0u8; TPM_SHA256_DIGEST_SIZE];
                d.copy_from_slice(bytes);
                sha256_digests.push(d);
            }
        }

        if pcr_handle != TPM_RH_NULL {
            let pcr_idx = pcr_handle as usize;
            if pcr_idx >= TPM_PCR_COUNT {
                return Err(TPM_RC_VALUE);
            }
            for digest in &sha256_digests {
                let mut block = [0u8; TPM_SHA256_DIGEST_SIZE * 2];
                block[..TPM_SHA256_DIGEST_SIZE].copy_from_slice(&self.pcr_sha256[pcr_idx]);
                block[TPM_SHA256_DIGEST_SIZE..].copy_from_slice(digest);
                self.pcr_sha256[pcr_idx] = sha256(&block);
                self.pcr_update_counter = self.pcr_update_counter.wrapping_add(1);
            }
        }
        Ok((None, Vec::new()))
    }

    fn handle_read_clock(&self) -> Result<(Option<u32>, Vec<u8>), u32> {
        let elapsed_ms = self.boot_instant.elapsed().as_millis() as u64;
        // `TPMS_TIME_INFO` (8B time + 8B clock + 4B reset + 4B restart + 1B safe).
        let mut out = Vec::with_capacity(25);
        out.extend_from_slice(&elapsed_ms.to_be_bytes());
        out.extend_from_slice(&elapsed_ms.to_be_bytes());
        out.extend_from_slice(&self.reset_count.to_be_bytes());
        out.extend_from_slice(&self.restart_count.to_be_bytes());
        out.push(1); // clockInfo.safe = YES
        Ok((None, out))
    }

    fn handle_test_parms(&self, params: &[u8]) -> Result<(Option<u32>, Vec<u8>), u32> {
        let mut r = TpmReader::new(params);
        let alg_type = r.read_u16()?;
        match alg_type {
            TPM_ALG_SHA256 => Ok((None, Vec::new())),
            TPM_ALG_KEYEDHASH => {
                let scheme = r.read_u16()?;
                match scheme {
                    TPM_ALG_NULL => Ok((None, Vec::new())),
                    TPM_ALG_HMAC | TPM_ALG_XOR => {
                        let hash_alg = r.read_u16()?;
                        if hash_alg == TPM_ALG_SHA256 { Ok((None, Vec::new())) } else { Err(TPM_RC_HASH) }
                    }
                    _ => Err(TPM_RC_VALUE),
                }
            }
            TPM_ALG_ECC => {
                parse_ecc_parms(&mut r)?;
                Ok((None, Vec::new()))
            }
            TPM_ALG_SYMCIPHER => {
                let (sym_alg, _, _) = parse_sym_def(&mut r)?;
                if sym_alg == TPM_ALG_AES { Ok((None, Vec::new())) } else { Err(TPM_RC_SYMMETRIC) }
            }
            _ => Err(TPM_RC_TYPE),
        }
    }

    fn handle_create_primary(
        &mut self,
        handles: &[u32],
        params: &[u8],
    ) -> Result<(Option<u32>, Vec<u8>), u32> {
        let primary_handle = handles[0];
        let seed = *self.hierarchy_seed(primary_handle)?;

        let mut r = TpmReader::new(params);
        // 1. `inSensitive` (`TPM2B_SENSITIVE_CREATE`).
        let in_sensitive_bytes = r.read_tpm2b()?;
        let mut sr = TpmReader::new(in_sensitive_bytes);
        let user_auth = sr.read_tpm2b()?.to_vec();
        let _sensitive_data = sr.read_tpm2b()?;

        // 2. `inPublic` (`TPM2B_PUBLIC` -> `TPMT_PUBLIC`).
        let in_public_bytes = r.read_tpm2b()?;
        let mut pr = TpmReader::new(in_public_bytes);
        let pub_type = pr.read_u16()?;
        if pub_type != TPM_ALG_ECC {
            return Err(TPM_RC_TYPE);
        }
        let name_alg = pr.read_u16()?;
        if name_alg != TPM_ALG_SHA256 {
            return Err(TPM_RC_HASH);
        }
        let _obj_attrs = pr.read_u32()?;
        let _auth_policy = pr.read_tpm2b()?;
        parse_ecc_parms(&mut pr)?;
        let unique_start = pr.pos;
        let _in_unique_x = pr.read_tpm2b()?;
        let _in_unique_y = pr.read_tpm2b()?;
        if pr.remaining() != 0 {
            return Err(TPM_RC_SIZE);
        }

        // 3. `outsideInfo` (`TPM2B_DATA`).
        let outside_info = r.read_tpm2b()?;

        // 4. `creationPCR` (`TPML_PCR_SELECTION`).
        let creation_pcr_start = r.pos;
        let pcr_sel_count = r.read_u32()? as usize;
        if pcr_sel_count > 16 {
            return Err(TPM_RC_SIZE);
        }
        let mut pcr_hasher = Sha256::new();
        for _ in 0..pcr_sel_count {
            let hash = r.read_u16()?;
            let sizeof_select = usize::from(r.read_u8()?);
            if sizeof_select > 4 {
                return Err(TPM_RC_SIZE);
            }
            let bitmap = r.read_bytes(sizeof_select)?;
            if hash == TPM_ALG_SHA256 {
                for (pcr_idx, digest) in self.pcr_sha256.iter().enumerate() {
                    let byte_idx = pcr_idx / 8;
                    let mask = 1u8 << (pcr_idx % 8);
                    if byte_idx < sizeof_select && (bitmap[byte_idx] & mask) != 0 {
                        pcr_hasher.update(digest);
                    }
                }
            }
        }
        let creation_pcr_raw = &params[creation_pcr_start..r.pos];
        let pcr_digest = pcr_hasher.finalize();

        // Deterministically derive NIST P-256 primary keypair from `(hierarchy_seed, inPublic)`.
        let template_hash = sha256(in_public_bytes);
        let derived = kdfa_sha256(&seed, b"PRIMARY", &template_hash, &[], 256);
        let derived_32: [u8; 32] = derived.try_into().map_err(|_| TPM_RC_FAILURE)?;
        let private_key = p256_derive_scalar(&derived_32);
        let (public_x, public_y) =
            p256_scalar_mul(&private_key, P256Jacobian::generator()).to_affine().ok_or(TPM_RC_FAILURE)?;

        // Build `outPublic` (`TPMT_PUBLIC` echoing all template fields with computed ECC point).
        let mut out_public_area = Vec::with_capacity(unique_start + 68);
        out_public_area.extend_from_slice(&in_public_bytes[..unique_start]);
        push_tpm2b(&mut out_public_area, &public_x);
        push_tpm2b(&mut out_public_area, &public_y);

        // Compute `name = [nameAlg(2B)] || SHA256(outPublic)` and `qualifiedName`.
        let pub_digest = sha256(&out_public_area);
        let mut name = Vec::with_capacity(2 + TPM_SHA256_DIGEST_SIZE);
        name.extend_from_slice(&TPM_ALG_SHA256.to_be_bytes());
        name.extend_from_slice(&pub_digest);

        let mut qn_hasher = Sha256::new();
        qn_hasher.update(&primary_handle.to_be_bytes());
        qn_hasher.update(&name);
        let mut qualified_name = Vec::with_capacity(2 + TPM_SHA256_DIGEST_SIZE);
        qualified_name.extend_from_slice(&TPM_ALG_SHA256.to_be_bytes());
        qualified_name.extend_from_slice(&qn_hasher.finalize());

        let obj_handle = self.allocate_transient_handle()?;
        let obj = LoadedObject {
            hierarchy: primary_handle,
            private_key,
            public_x,
            public_y,
            public_area: out_public_area.clone(),
            name: name.clone(),
            qualified_name,
            auth_value: user_auth,
        };
        self.loaded_objects.insert(obj_handle, obj);

        // Build `TPMS_CREATION_DATA`.
        let mut creation_data = Vec::new();
        creation_data.extend_from_slice(creation_pcr_raw);
        push_tpm2b(&mut creation_data, &pcr_digest);
        creation_data.push(1u8 << (self.locality.min(4))); // TPMA_LOCALITY
        creation_data.extend_from_slice(&TPM_ALG_NULL.to_be_bytes()); // parentNameAlg
        push_tpm2b(&mut creation_data, &primary_handle.to_be_bytes()); // parentName
        push_tpm2b(&mut creation_data, &primary_handle.to_be_bytes()); // parentQualifiedName
        push_tpm2b(&mut creation_data, outside_info);

        let creation_hash = sha256(&creation_data);

        // Build response parameters:
        // `outPublic`, `creationData`, `creationHash`, `creationTicket`, `name`.
        let mut out = Vec::new();
        push_tpm2b(&mut out, &out_public_area);
        push_tpm2b(&mut out, &creation_data);
        push_tpm2b(&mut out, &creation_hash);
        // `TPMT_TK_CREATION`: tag(TPM_ST_CREATION), hierarchy, digest (empty for TPM_RH_NULL).
        out.extend_from_slice(&TPM_ST_CREATION.to_be_bytes());
        out.extend_from_slice(&primary_handle.to_be_bytes());
        if primary_handle == TPM_RH_NULL {
            push_tpm2b(&mut out, &[]);
        } else {
            let tk_digest = hmac_sha256_parts(&seed, &[b"CREATION\0", &creation_hash, &name]);
            push_tpm2b(&mut out, &tk_digest);
        }
        push_tpm2b(&mut out, &name);

        Ok((Some(obj_handle), out))
    }

    fn handle_read_public(&self, handles: &[u32]) -> Result<(Option<u32>, Vec<u8>), u32> {
        let obj = self.loaded_objects.get(&handles[0]).ok_or(TPM_RC_REFERENCE_H0)?;
        let mut out = Vec::new();
        push_tpm2b(&mut out, &obj.public_area);
        push_tpm2b(&mut out, &obj.name);
        push_tpm2b(&mut out, &obj.qualified_name);
        Ok((None, out))
    }

    fn handle_context_save(&mut self, handles: &[u32]) -> Result<(Option<u32>, Vec<u8>), u32> {
        let save_handle = handles[0];
        let (sequence, saved_handle, hierarchy, inner_body) =
            if let Some(obj) = self.loaded_objects.get(&save_handle) {
                // Transient objects remain loaded after `ContextSave` until `FlushContext`.
                (0u64, TPM_HT_TRANSIENT << 24, obj.hierarchy, obj.encode_context_body())
            } else if let Some(sess) = self.sessions.remove(&save_handle) {
                // Active sessions are unloaded from volatile RAM upon `ContextSave`.
                self.context_counter = self.context_counter.wrapping_add(1);
                (self.context_counter, save_handle, TPM_RH_NULL, sess.encode_context_body())
            } else {
                return Err(TPM_RC_HANDLE);
            };

        let mac_key = self.context_mac_key(hierarchy);
        let mac = hmac_sha256_parts(
            &mac_key,
            &[&sequence.to_be_bytes(), &saved_handle.to_be_bytes(), &hierarchy.to_be_bytes(), &inner_body],
        );
        let mut blob = Vec::with_capacity(32 + inner_body.len());
        blob.extend_from_slice(&mac);
        blob.extend_from_slice(&inner_body);

        // `TPMS_CONTEXT`: sequence(8) || savedHandle(4) || hierarchy(4) || contextBlob(TPM2B).
        let mut out = Vec::with_capacity(18 + blob.len());
        out.extend_from_slice(&sequence.to_be_bytes());
        out.extend_from_slice(&saved_handle.to_be_bytes());
        out.extend_from_slice(&hierarchy.to_be_bytes());
        push_tpm2b(&mut out, &blob);
        Ok((None, out))
    }

    fn handle_context_load(&mut self, params: &[u8]) -> Result<(Option<u32>, Vec<u8>), u32> {
        let mut r = TpmReader::new(params);
        let sequence = r.read_u64()?;
        let saved_handle = r.read_u32()?;
        let hierarchy = r.read_u32()?;
        let blob = r.read_tpm2b()?;
        if blob.len() < 33 {
            return Err(TPM_RC_INTEGRITY);
        }
        let stored_mac = &blob[..32];
        let inner_body = &blob[32..];
        let mac_key = self.context_mac_key(hierarchy);
        let expected_mac = hmac_sha256_parts(
            &mac_key,
            &[&sequence.to_be_bytes(), &saved_handle.to_be_bytes(), &hierarchy.to_be_bytes(), inner_body],
        );
        if !constant_time_eq(stored_mac, &expected_mac) {
            return Err(TPM_RC_INTEGRITY);
        }

        match inner_body[0] {
            CONTEXT_KIND_OBJECT => {
                let obj = LoadedObject::decode_context_body(inner_body)?;
                let new_handle = self.allocate_transient_handle()?;
                self.loaded_objects.insert(new_handle, obj);
                Ok((Some(new_handle), Vec::new()))
            }
            CONTEXT_KIND_SESSION => {
                let sess = AuthSession::decode_context_body(inner_body)?;
                if !self.sessions.contains_key(&saved_handle)
                    && self.sessions.len() >= TPM_MAX_ACTIVE_SESSIONS
                {
                    return Err(TPM_RC_SESSION_MEMORY);
                }
                self.sessions.insert(saved_handle, sess);
                Ok((Some(saved_handle), Vec::new()))
            }
            _ => Err(TPM_RC_INTEGRITY),
        }
    }

    fn handle_flush_context(&mut self, params: &[u8]) -> Result<(Option<u32>, Vec<u8>), u32> {
        let mut r = TpmReader::new(params);
        let flush_handle = r.read_u32()?;
        if self.loaded_objects.remove(&flush_handle).is_some()
            || self.sessions.remove(&flush_handle).is_some()
        {
            Ok((None, Vec::new()))
        } else {
            Err(TPM_RC_HANDLE)
        }
    }

    fn handle_start_auth_session(
        &mut self,
        handles: &[u32],
        params: &[u8],
    ) -> Result<(Option<u32>, Vec<u8>), u32> {
        let tpm_key = handles[0];
        let bind = handles[1];

        let mut r = TpmReader::new(params);
        let nonce_caller = r.read_tpm2b()?;
        if nonce_caller.len() < 16 || nonce_caller.len() > 32 {
            return Err(TPM_RC_SIZE);
        }
        let encrypted_salt = r.read_tpm2b()?;
        let session_type = r.read_u8()?;
        if session_type != TPM_SE_HMAC && session_type != TPM_SE_POLICY && session_type != TPM_SE_TRIAL {
            return Err(TPM_RC_VALUE);
        }
        let (sym_alg, sym_key_bits, sym_mode) = parse_sym_def(&mut r)?;
        let auth_hash = r.read_u16()?;
        if auth_hash != TPM_ALG_SHA256 {
            return Err(TPM_RC_HASH);
        }

        // Recover salt via NIST P-256 ECDH + TCG KDFe("SECRET") when `tpmKey != TPM_RH_NULL`.
        let salt: Vec<u8> = if tpm_key == TPM_RH_NULL {
            if !encrypted_salt.is_empty() {
                return Err(TPM_RC_SIZE);
            }
            Vec::new()
        } else {
            let obj = self.loaded_objects.get(&tpm_key).ok_or(TPM_RC_REFERENCE_H0)?.clone();
            let mut sr = TpmReader::new(encrypted_salt);
            let qe_x = pad_coord_32(sr.read_tpm2b()?)?;
            let qe_y = pad_coord_32(sr.read_tpm2b()?)?;
            if sr.remaining() != 0 {
                return Err(TPM_RC_SIZE);
            }
            let qe_point = p256_point_from_be_bytes(&qe_x, &qe_y).ok_or(TPM_RC_ECC_POINT)?;
            let (z_x, _z_y) = p256_scalar_mul(&obj.private_key, qe_point).to_affine().ok_or(TPM_RC_VALUE)?;
            // Per TCG TPM 2.0 Part 1 §11.4.9.2 & Linux `tpm2_KDFe`:
            // `salt = KDFe(SHA256, Z.x, "SECRET\0", Q_e.x, Q_s.x, 256)`.
            kdfe_sha256(&z_x, b"SECRET", &qe_x, &obj.public_x, 256)
        };

        // Resolve optional bound entity (`bind != TPM_RH_NULL`).
        let (bound_entity_name, bind_auth) = if bind == TPM_RH_NULL {
            (None, Vec::new())
        } else if let Some(obj) = self.loaded_objects.get(&bind) {
            (Some(obj.name.clone()), obj.auth_value.clone())
        } else if (bind >> 24) == TPM_HT_TRANSIENT {
            return Err(TPM_RC_REFERENCE_H0 + 1);
        } else {
            (Some(bind.to_be_bytes().to_vec()), Vec::new())
        };

        let mut nonce_tpm = [0u8; 32];
        self.fill_random(&mut nonce_tpm);

        // Per TCG TPM 2.0 Part 1 §19.6.8:
        // `sessionKey = KDFa(SHA256, authValue || salt, "ATH\0", nonceTPM, nonceCaller, 256)`
        // (empty when both unsalted and unbound).
        let session_key = if tpm_key == TPM_RH_NULL && bind == TPM_RH_NULL {
            Vec::new()
        } else {
            let mut key_mat = Vec::with_capacity(bind_auth.len() + salt.len());
            key_mat.extend_from_slice(&bind_auth);
            key_mat.extend_from_slice(&salt);
            kdfa_sha256(&key_mat, b"ATH", &nonce_tpm, nonce_caller, 256)
        };

        let session_handle = self.allocate_session_handle(session_type)?;
        self.sessions.insert(
            session_handle,
            AuthSession {
                session_type,
                auth_hash,
                sym_alg,
                sym_key_bits,
                sym_mode,
                session_key,
                nonce_tpm,
                bound_entity_name,
            },
        );

        let mut out = Vec::with_capacity(2 + 32);
        push_tpm2b(&mut out, &nonce_tpm);
        Ok((Some(session_handle), out))
    }

    fn session_hmac_key(
        &self,
        session: &AuthSession,
        auth_idx: usize,
        auth_handles: usize,
        handles: &[u32],
    ) -> Vec<u8> {
        let mut key = session.session_key.clone();
        if auth_idx < auth_handles && auth_idx < handles.len() {
            let target_handle = handles[auth_idx];
            let target_name = self.entity_name(target_handle);
            if session.bound_entity_name.as_deref() != Some(target_name.as_slice()) {
                key.extend_from_slice(&self.entity_auth_value(target_handle));
            }
        }
        key
    }

    fn dispatch_command(
        &mut self,
        cc: u32,
        handles: &[u32],
        params: &[u8],
    ) -> Result<(Option<u32>, Vec<u8>), u32> {
        match cc {
            TPM2_CC_STARTUP => self.handle_startup(params),
            TPM2_CC_SELF_TEST => self.handle_self_test(params),
            TPM2_CC_SHUTDOWN => self.handle_shutdown(params),
            TPM2_CC_GET_RANDOM => self.handle_get_random(params),
            TPM2_CC_GET_CAPABILITY => self.handle_get_capability(params),
            TPM2_CC_PCR_READ => self.handle_pcr_read(params),
            TPM2_CC_PCR_EXTEND => self.handle_pcr_extend(handles, params),
            TPM2_CC_READ_CLOCK => self.handle_read_clock(),
            TPM2_CC_TEST_PARMS => self.handle_test_parms(params),
            TPM2_CC_CREATE_PRIMARY => self.handle_create_primary(handles, params),
            TPM2_CC_READ_PUBLIC => self.handle_read_public(handles),
            TPM2_CC_CONTEXT_SAVE => self.handle_context_save(handles),
            TPM2_CC_CONTEXT_LOAD => self.handle_context_load(params),
            TPM2_CC_FLUSH_CONTEXT => self.handle_flush_context(params),
            TPM2_CC_START_AUTH_SESSION => self.handle_start_auth_session(handles, params),
            _ => Err(TPM_RC_COMMAND_CODE),
        }
    }

    fn execute_command(&mut self, tag: u16, cc: u32, payload: &[u8]) -> Vec<u8> {
        let Some(meta) = command_meta(cc) else {
            return tpm2_simple_response(TPM_RC_COMMAND_CODE);
        };

        let mut r = TpmReader::new(payload);
        let mut handles = Vec::with_capacity(meta.c_handles);
        for _ in 0..meta.c_handles {
            match r.read_u32() {
                Ok(h) => handles.push(h),
                Err(rc) => return tpm2_simple_response(rc),
            }
        }

        // Parse optional `TPM_ST_SESSIONS` authorization area.
        let mut auth_cmds: Vec<ParsedAuthCmd> = Vec::new();
        if tag == TPM_ST_SESSIONS {
            let auth_size = match r.read_u32() {
                Ok(sz) => sz as usize,
                Err(rc) => return tpm2_simple_response(rc),
            };
            if auth_size < 9 {
                return tpm2_simple_response(TPM_RC_SIZE);
            }
            let auth_slice = match r.read_bytes(auth_size) {
                Ok(s) => s,
                Err(_) => return tpm2_simple_response(TPM_RC_SIZE),
            };
            let mut ar = TpmReader::new(auth_slice);
            while ar.remaining() > 0 {
                if auth_cmds.len() >= 3 {
                    return tpm2_simple_response(TPM_RC_SIZE);
                }
                let session_handle = match ar.read_u32() {
                    Ok(h) => h,
                    Err(_) => return tpm2_simple_response(TPM_RC_SIZE),
                };
                let nonce_caller = match ar.read_tpm2b() {
                    Ok(b) => b.to_vec(),
                    Err(_) => return tpm2_simple_response(TPM_RC_SIZE),
                };
                let attrs = match ar.read_u8() {
                    Ok(a) => a,
                    Err(_) => return tpm2_simple_response(TPM_RC_SIZE),
                };
                let hmac = match ar.read_tpm2b() {
                    Ok(b) => b.to_vec(),
                    Err(_) => return tpm2_simple_response(TPM_RC_SIZE),
                };
                auth_cmds.push(ParsedAuthCmd { session_handle, nonce_caller, attrs, hmac });
            }
            if auth_cmds.is_empty() {
                return tpm2_simple_response(TPM_RC_SIZE);
            }
        }

        let wire_params = &payload[r.pos..];

        // Verify authorization sessions & compute `cpHash` over wire parameters BEFORE decryption
        // (TCG TPM 2.0 Part 1: encrypted parameters are hashed in ciphertext form; matches Linux
        // `tpm_buf_fill_hmac_session`).
        let mut decrypt_sess_idx: Option<usize> = None;
        let mut encrypt_sess_idx: Option<usize> = None;
        let mut session_keys_for_cmd: Vec<Vec<u8>> = Vec::with_capacity(auth_cmds.len());

        if tag == TPM_ST_SESSIONS {
            let mut cp_hasher = Sha256::new();
            cp_hasher.update(&cc.to_be_bytes());
            for &h in &handles {
                cp_hasher.update(&self.entity_name(h));
            }
            cp_hasher.update(wire_params);
            let cp_hash = cp_hasher.finalize();

            for (idx, auth_cmd) in auth_cmds.iter().enumerate() {
                if auth_cmd.session_handle == TPM_RS_PW {
                    if (auth_cmd.attrs & (TPMA_SESSION_DECRYPT | TPMA_SESSION_ENCRYPT | TPMA_SESSION_AUDIT))
                        != 0
                    {
                        return tpm2_simple_response(TPM_RC_ATTRIBUTES);
                    }
                    if idx < meta.auth_handles && idx < handles.len() {
                        let expected_pw = self.entity_auth_value(handles[idx]);
                        if !constant_time_eq(&auth_cmd.hmac, &expected_pw) {
                            return tpm2_simple_response(
                                TPM_RC_BAD_AUTH | TPM_RC_S | (((idx as u32) + 1) << 8),
                            );
                        }
                    }
                    session_keys_for_cmd.push(Vec::new());
                    continue;
                }

                let ht = auth_cmd.session_handle >> 24;
                if ht != TPM_HT_HMAC_SESSION && ht != TPM_HT_POLICY_SESSION {
                    return tpm2_simple_response(TPM_RC_HANDLE);
                }
                let Some(sess) = self.sessions.get(&auth_cmd.session_handle) else {
                    return tpm2_simple_response(TPM_RC_REFERENCE_S0 + idx as u32);
                };

                let hmac_key = self.session_hmac_key(sess, idx, meta.auth_handles, &handles);

                if ht == TPM_HT_HMAC_SESSION {
                    let expected_hmac = hmac_sha256_parts(
                        &hmac_key,
                        &[&cp_hash, &auth_cmd.nonce_caller, &sess.nonce_tpm, &[auth_cmd.attrs]],
                    );
                    if !constant_time_eq(&auth_cmd.hmac, &expected_hmac) {
                        return tpm2_simple_response(TPM_RC_BAD_AUTH | TPM_RC_S | (((idx as u32) + 1) << 8));
                    }
                }

                if (auth_cmd.attrs & TPMA_SESSION_DECRYPT) != 0 {
                    if decrypt_sess_idx.is_some()
                        || !meta.can_decrypt_first_param
                        || !sess.supports_aes128_cfb()
                    {
                        return tpm2_simple_response(TPM_RC_ATTRIBUTES);
                    }
                    decrypt_sess_idx = Some(idx);
                }
                if (auth_cmd.attrs & TPMA_SESSION_ENCRYPT) != 0 {
                    if encrypt_sess_idx.is_some()
                        || !meta.can_encrypt_first_rsp_param
                        || !sess.supports_aes128_cfb()
                    {
                        return tpm2_simple_response(TPM_RC_ATTRIBUTES);
                    }
                    encrypt_sess_idx = Some(idx);
                }
                session_keys_for_cmd.push(hmac_key);
            }
        }

        // Decrypt first command `TPM2B` parameter payload if `TPMA_SESSION_DECRYPT` is set.
        let mut decrypted_buf: Vec<u8>;
        let exec_params: &[u8] = if let Some(idx) = decrypt_sess_idx {
            if wire_params.len() < 2 {
                return tpm2_simple_response(TPM_RC_COMMAND_SIZE);
            }
            let first_len = usize::from(u16::from_be_bytes([wire_params[0], wire_params[1]]));
            if 2 + first_len > wire_params.len() {
                return tpm2_simple_response(TPM_RC_SIZE);
            }
            let auth_cmd = &auth_cmds[idx];
            let sess = &self.sessions[&auth_cmd.session_handle];
            let kdf =
                kdfa_sha256(&session_keys_for_cmd[idx], b"CFB", &auth_cmd.nonce_caller, &sess.nonce_tpm, 256);
            let aes_key: [u8; 16] = kdf[0..16].try_into().unwrap();
            let iv: [u8; 16] = kdf[16..32].try_into().unwrap();
            decrypted_buf = wire_params.to_vec();
            aes128_cfb_decrypt(&aes_key, iv, &mut decrypted_buf[2..2 + first_len]);
            &decrypted_buf
        } else {
            wire_params
        };

        // Execute core TPM 2.0 command handler.
        let (rsp_handle, mut rsp_params) = match self.dispatch_command(cc, &handles, exec_params) {
            Ok(res) => res,
            Err(rc) => return tpm2_simple_response(rc),
        };

        // Unwrapped `TPM_ST_NO_SESSIONS` response.
        if tag == TPM_ST_NO_SESSIONS {
            let handle_len = usize::from(meta.r_handle) * 4;
            let total_size = (TPM2_HEADER_SIZE + handle_len + rsp_params.len()) as u32;
            let mut rsp = Vec::with_capacity(total_size as usize);
            rsp.extend_from_slice(&TPM_ST_NO_SESSIONS.to_be_bytes());
            rsp.extend_from_slice(&total_size.to_be_bytes());
            rsp.extend_from_slice(&TPM_RC_SUCCESS.to_be_bytes());
            if let Some(h) = rsp_handle {
                rsp.extend_from_slice(&h.to_be_bytes());
            }
            rsp.extend_from_slice(&rsp_params);
            return rsp;
        }

        // Roll fresh `nonceTPM` for every active session used in this command.
        let mut new_nonces: Vec<[u8; 32]> = vec![[0u8; 32]; auth_cmds.len()];
        for (idx, auth_cmd) in auth_cmds.iter().enumerate() {
            if auth_cmd.session_handle != TPM_RS_PW {
                let mut fresh = [0u8; 32];
                self.fill_random(&mut fresh);
                if let Some(sess) = self.sessions.get_mut(&auth_cmd.session_handle) {
                    sess.nonce_tpm = fresh;
                }
                new_nonces[idx] = fresh;
            }
        }

        // Encrypt first response `TPM2B` parameter payload if `TPMA_SESSION_ENCRYPT` is set
        // BEFORE computing `rpHash` (TCG TPM 2.0 Part 1 & Linux `tpm_buf_check_hmac_response`).
        if let Some(idx) = encrypt_sess_idx
            && rsp_params.len() >= 2
        {
            let first_len = usize::from(u16::from_be_bytes([rsp_params[0], rsp_params[1]]));
            if 2 + first_len <= rsp_params.len() {
                let auth_cmd = &auth_cmds[idx];
                let kdf = kdfa_sha256(
                    &session_keys_for_cmd[idx],
                    b"CFB",
                    &new_nonces[idx],
                    &auth_cmd.nonce_caller,
                    256,
                );
                let aes_key: [u8; 16] = kdf[0..16].try_into().unwrap();
                let iv: [u8; 16] = kdf[16..32].try_into().unwrap();
                aes128_cfb_encrypt(&aes_key, iv, &mut rsp_params[2..2 + first_len]);
            }
        }

        // Compute `rpHash = SHA256(rc(0) || cc || rsp_params)` (handles excluded per TCG Part 1 §18.8).
        let mut rp_hasher = Sha256::new();
        rp_hasher.update(&TPM_RC_SUCCESS.to_be_bytes());
        rp_hasher.update(&cc.to_be_bytes());
        rp_hasher.update(&rsp_params);
        let rp_hash = rp_hasher.finalize();

        // Build response authorization area and auto-flush non-continuing sessions.
        let mut auth_rsp = Vec::new();
        for (idx, auth_cmd) in auth_cmds.iter().enumerate() {
            if auth_cmd.session_handle == TPM_RS_PW {
                // Standard empty PWAP `TPMS_AUTH_RESPONSE`: nonce(0), attrs=continueSession, hmac(0).
                auth_rsp.extend_from_slice(&[0x00, 0x00, TPMA_SESSION_CONTINUESESSION, 0x00, 0x00]);
            } else {
                let rsp_attrs = auth_cmd.attrs
                    & (TPMA_SESSION_CONTINUESESSION
                        | TPMA_SESSION_AUDITEXCLUSIVE
                        | TPMA_SESSION_DECRYPT
                        | TPMA_SESSION_ENCRYPT
                        | TPMA_SESSION_AUDIT);
                let rsp_hmac = hmac_sha256_parts(
                    &session_keys_for_cmd[idx],
                    &[&rp_hash, &new_nonces[idx], &auth_cmd.nonce_caller, &[rsp_attrs]],
                );
                push_tpm2b(&mut auth_rsp, &new_nonces[idx]);
                auth_rsp.push(rsp_attrs);
                push_tpm2b(&mut auth_rsp, &rsp_hmac);

                if (auth_cmd.attrs & TPMA_SESSION_CONTINUESESSION) == 0 {
                    self.sessions.remove(&auth_cmd.session_handle);
                }
            }
        }

        let handle_len = usize::from(meta.r_handle) * 4;
        let total_size = (TPM2_HEADER_SIZE + handle_len + 4 + rsp_params.len() + auth_rsp.len()) as u32;
        let mut rsp = Vec::with_capacity(total_size as usize);
        rsp.extend_from_slice(&TPM_ST_SESSIONS.to_be_bytes());
        rsp.extend_from_slice(&total_size.to_be_bytes());
        rsp.extend_from_slice(&TPM_RC_SUCCESS.to_be_bytes());
        if let Some(h) = rsp_handle {
            rsp.extend_from_slice(&h.to_be_bytes());
        }
        rsp.extend_from_slice(&(rsp_params.len() as u32).to_be_bytes());
        rsp.extend_from_slice(&rsp_params);
        rsp.extend_from_slice(&auth_rsp);
        rsp
    }
}

/// Self-contained in-process TPM 2.0 backend supporting core TPM 2.0 discovery,
/// random generation, SHA-256 PCR read/extend, clock, lifecycle, primary keys,
/// context management, and salted NIST P-256 ECDH / HMAC-SHA256 / AES-128-CFB sessions.
pub struct BuiltinTpm2Backend {
    state: Mutex<BuiltinTpm2State>,
}

impl BuiltinTpm2Backend {
    /// Construct a fresh in-process TPM 2.0 backend with zeroed SHA-256 PCR banks.
    pub fn new() -> Self {
        Self { state: Mutex::new(BuiltinTpm2State::new()) }
    }
}

impl Default for BuiltinTpm2Backend {
    fn default() -> Self {
        Self::new()
    }
}

impl TpmBackend for BuiltinTpm2Backend {
    fn execute(&self, cmd: &[u8]) -> Vec<u8> {
        if cmd.len() < TPM2_HEADER_SIZE {
            return tpm2_simple_response(TPM_RC_COMMAND_SIZE);
        }
        let tag = u16::from_be_bytes([cmd[0], cmd[1]]);
        if tag != TPM_ST_NO_SESSIONS && tag != TPM_ST_SESSIONS {
            return tpm2_simple_response(TPM_RC_BAD_TAG);
        }
        let declared_len = u32::from_be_bytes([cmd[2], cmd[3], cmd[4], cmd[5]]) as usize;
        if declared_len < TPM2_HEADER_SIZE || declared_len > cmd.len() {
            return tpm2_simple_response(TPM_RC_COMMAND_SIZE);
        }
        let cc = u32::from_be_bytes([cmd[6], cmd[7], cmd[8], cmd[9]]);
        let payload = &cmd[TPM2_HEADER_SIZE..declared_len];

        let Ok(mut st) = self.state.lock() else {
            return tpm2_simple_response(TPM_RC_FAILURE);
        };

        st.execute_command(tag, cc, payload)
    }

    fn set_locality(&self, locality: u8) {
        if locality <= 4
            && let Ok(mut st) = self.state.lock()
        {
            st.locality = locality;
        }
    }

    fn shutdown(&self) {
        if let Ok(mut st) = self.state.lock() {
            st.started = false;
        }
    }

    fn backend_name(&self) -> &'static str {
        "builtin-tpm2"
    }
}

// ---------------------------------------------------------------------------
// `TpmCrb`: TCG PTP 2.0 CRB MMIO Device (`0x090A_0000`, 4 KiB)
// ---------------------------------------------------------------------------

struct CrbState {
    loc_assigned: bool,
    active_locality: u8,
    loc_granted: bool,
    been_seized: bool,
    ctrl_ext: u64,
    ctrl_sts: u32,
    ctrl_cancel: u32,
    ctrl_start: u32,
    ctrl_int_enable: u32,
    ctrl_int_sts: u32,
    data_buffer: Box<[u8; TPM_CRB_DATA_BUFFER_SIZE]>,
}

impl CrbState {
    fn new() -> Self {
        Self {
            loc_assigned: false,
            active_locality: 0,
            loc_granted: false,
            been_seized: false,
            ctrl_ext: 0,
            ctrl_sts: CRB_CTRL_STS_TPM_IDLE,
            ctrl_cancel: 0,
            ctrl_start: 0,
            ctrl_int_enable: 0,
            ctrl_int_sts: 0,
            data_buffer: Box::new([0u8; TPM_CRB_DATA_BUFFER_SIZE]),
        }
    }

    fn loc_state_reg(&self) -> u32 {
        let mut val = CRB_LOC_STATE_TPM_ESTABLISHED | CRB_LOC_STATE_TPM_REG_VALID_STS;
        if self.loc_assigned {
            val |= CRB_LOC_STATE_LOC_ASSIGNED;
            val |= u32::from(self.active_locality & 0x7) << CRB_LOC_STATE_ACTIVE_LOC_SHIFT;
        }
        val
    }

    fn loc_sts_reg(&self) -> u32 {
        let mut val = 0u32;
        if self.loc_granted {
            val |= CRB_LOC_STS_GRANTED;
        }
        if self.been_seized {
            val |= CRB_LOC_STS_BEEN_SEIZED;
        }
        val
    }

    fn read_reg32(&self, aligned_offset: u64) -> u32 {
        match aligned_offset {
            REG_LOC_STATE => self.loc_state_reg(),
            REG_LOC_CTRL => 0,
            REG_LOC_STS => self.loc_sts_reg(),
            REG_INTF_ID => CRB_INTF_ID_LOW,
            REG_INTF_ID2 => CRB_INTF_ID_HIGH,
            REG_CTRL_EXT_LO => self.ctrl_ext as u32,
            REG_CTRL_EXT_HI => (self.ctrl_ext >> 32) as u32,
            REG_CTRL_REQ => 0, // cmdReady / goIdle self-clear immediately upon handling
            REG_CTRL_STS => self.ctrl_sts,
            REG_CTRL_CANCEL => self.ctrl_cancel,
            REG_CTRL_START => self.ctrl_start,
            REG_CTRL_INT_ENABLE => self.ctrl_int_enable,
            REG_CTRL_INT_STS => self.ctrl_int_sts,
            REG_CTRL_CMD_SIZE => TPM_CRB_DATA_BUFFER_SIZE as u32,
            REG_CTRL_CMD_PA_LOW => TPM_CRB_DATA_BUFFER_IPA as u32,
            REG_CTRL_CMD_PA_HIGH => (TPM_CRB_DATA_BUFFER_IPA >> 32) as u32,
            REG_CTRL_RSP_SIZE => TPM_CRB_DATA_BUFFER_SIZE as u32,
            REG_CTRL_RSP_PA_LOW => TPM_CRB_DATA_BUFFER_IPA as u32,
            REG_CTRL_RSP_PA_HIGH => (TPM_CRB_DATA_BUFFER_IPA >> 32) as u32,
            _ => 0,
        }
    }
}

enum DeferredAction {
    None,
    SetLocality(u8),
    ExecuteCommand(Vec<u8>),
}

/// TCG PC Client Platform TPM Profile (PTP) CRB MMIO device (`MSFT0101` at `0x090A_0000`).
pub struct TpmCrb {
    backend: Arc<dyn TpmBackend>,
    state: Mutex<CrbState>,
}

impl TpmCrb {
    /// Create a new TPM 2.0 CRB MMIO device backed by `backend`.
    pub fn new(backend: Arc<dyn TpmBackend>) -> Self {
        Self { backend, state: Mutex::new(CrbState::new()) }
    }

    /// Gracefully shut down the attached TPM backend.
    pub fn shutdown(&self) {
        self.backend.shutdown();
    }

    /// Short name of the active TPM backend (`"swtpm"` or `"builtin-tpm2"`).
    pub fn backend_name(&self) -> &'static str {
        self.backend.backend_name()
    }

    fn apply_reg32_write(&self, st: &mut CrbState, aligned_offset: u64, val: u32) -> DeferredAction {
        match aligned_offset {
            REG_LOC_CTRL => {
                if (val & CRB_LOC_CTRL_REQUEST_ACCESS) != 0 || (val & CRB_LOC_CTRL_SEIZE) != 0 {
                    st.loc_assigned = true;
                    st.active_locality = 0;
                    st.loc_granted = true;
                    st.been_seized = false;
                    return DeferredAction::SetLocality(0);
                } else if (val & CRB_LOC_CTRL_RELINQUISH) != 0 {
                    st.loc_assigned = false;
                    st.loc_granted = false;
                } else if (val & CRB_LOC_CTRL_RESET_ESTABLISHMENT) != 0 {
                    // Ignored for locality 0 (only localities 3 and 4 may reset establishment).
                }
            }
            REG_CTRL_EXT_LO => {
                st.ctrl_ext = (st.ctrl_ext & 0xFFFF_FFFF_0000_0000) | u64::from(val);
            }
            REG_CTRL_EXT_HI => {
                st.ctrl_ext = (st.ctrl_ext & 0x0000_0000_FFFF_FFFF) | (u64::from(val) << 32);
            }
            REG_CTRL_REQ => match val {
                CRB_CTRL_REQ_CMD_READY => {
                    st.ctrl_sts &= !CRB_CTRL_STS_TPM_IDLE;
                }
                CRB_CTRL_REQ_GO_IDLE => {
                    st.ctrl_sts |= CRB_CTRL_STS_TPM_IDLE;
                }
                _ => {}
            },
            REG_CTRL_CANCEL => {
                st.ctrl_cancel = val & 1;
            }
            REG_CTRL_START => {
                if (val & CRB_CTRL_START_INVOKE) != 0 && (st.ctrl_start & CRB_CTRL_START_INVOKE) == 0 {
                    let raw_len = u32::from_be_bytes([
                        st.data_buffer[2],
                        st.data_buffer[3],
                        st.data_buffer[4],
                        st.data_buffer[5],
                    ]);
                    let cmd_len = (raw_len as usize).clamp(TPM2_HEADER_SIZE, TPM_CRB_DATA_BUFFER_SIZE);
                    st.ctrl_start = CRB_CTRL_START_INVOKE;
                    return DeferredAction::ExecuteCommand(st.data_buffer[..cmd_len].to_vec());
                }
            }
            REG_CTRL_INT_ENABLE => {
                st.ctrl_int_enable = val;
            }
            REG_CTRL_INT_STS => {
                // Write-1-to-clear interrupt status bits.
                st.ctrl_int_sts &= !val;
            }
            _ => {}
        }
        DeferredAction::None
    }

    fn run_deferred(&self, action: DeferredAction) {
        match action {
            DeferredAction::None => {}
            DeferredAction::SetLocality(loc) => {
                self.backend.set_locality(loc);
            }
            DeferredAction::ExecuteCommand(cmd) => {
                let rsp = self.backend.execute(&cmd);
                let mut st = self.state.lock().unwrap();
                let copy_len = rsp.len().min(TPM_CRB_DATA_BUFFER_SIZE);
                st.data_buffer[..copy_len].copy_from_slice(&rsp[..copy_len]);
                st.data_buffer[copy_len..].fill(0);
                if rsp.len() < TPM2_HEADER_SIZE {
                    st.ctrl_sts |= CRB_CTRL_STS_TPM_STS;
                } else {
                    st.ctrl_sts &= !CRB_CTRL_STS_TPM_STS;
                }
                st.ctrl_start = 0;
            }
        }
    }
}

impl MmioDevice for TpmCrb {
    fn read(&self, offset: u64, size: usize) -> u64 {
        let n = size.min(8);
        if n == 0 || offset >= REG_MMIO_END {
            return 0;
        }
        let st = self.state.lock().unwrap();

        // Fast path for data buffer (`0x080..0x1000`).
        if offset >= REG_DATA_BUFFER {
            let start = (offset - REG_DATA_BUFFER) as usize;
            let avail = TPM_CRB_DATA_BUFFER_SIZE.saturating_sub(start).min(n);
            let mut out = 0u64;
            for i in 0..avail {
                out |= u64::from(st.data_buffer[start + i]) << (i * 8);
            }
            return out;
        }

        // Control register region (`0x000..0x080`): supports 1, 2, 4, and 8-byte LE reads
        // across any offset (including 64-bit reads of `CRB_INTF_ID` and `CRB_CTRL_RSP_PA`).
        let mut out = 0u64;
        for i in 0..n {
            let addr = offset + i as u64;
            if addr >= REG_MMIO_END {
                break;
            }
            let byte = if addr < REG_DATA_BUFFER {
                let reg = st.read_reg32(addr & !3);
                ((reg >> ((addr & 3) * 8)) & 0xFF) as u8
            } else {
                st.data_buffer[(addr - REG_DATA_BUFFER) as usize]
            };
            out |= u64::from(byte) << (i * 8);
        }
        out
    }

    fn write(&self, offset: u64, size: usize, value: u64) {
        let n = size.min(8);
        if n == 0 || offset >= REG_MMIO_END {
            return;
        }

        // Fast path for data buffer (`0x080..0x1000`).
        if offset >= REG_DATA_BUFFER {
            let mut st = self.state.lock().unwrap();
            let start = (offset - REG_DATA_BUFFER) as usize;
            let avail = TPM_CRB_DATA_BUFFER_SIZE.saturating_sub(start).min(n);
            for i in 0..avail {
                st.data_buffer[start + i] = ((value >> (i * 8)) & 0xFF) as u8;
            }
            return;
        }

        // Control register writes (`0x000..0x080`): handle 1/2/4-byte and split 8-byte writes.
        let mut actions = Vec::new();
        {
            let mut st = self.state.lock().unwrap();
            if n == 8 && offset.is_multiple_of(4) {
                actions.push(self.apply_reg32_write(&mut st, offset, value as u32));
                if offset + 4 < REG_DATA_BUFFER {
                    actions.push(self.apply_reg32_write(&mut st, offset + 4, (value >> 32) as u32));
                }
            } else {
                let shift = ((offset & 3) * 8) as u32;
                let mask = if n >= 4 { u32::MAX } else { (1u32 << (n * 8)) - 1 };
                let val32 = ((value as u32) & mask).wrapping_shl(shift);
                actions.push(self.apply_reg32_write(&mut st, offset & !3, val32));
            }
        }
        for action in actions {
            self.run_deferred(action);
        }
    }

    fn name(&self) -> &'static str {
        "tpm-crb"
    }
}

// ---------------------------------------------------------------------------
// Unit Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::fd::FromRawFd;
    use std::os::unix::net::UnixListener;
    use std::thread;

    fn build_tpm2_cmd(tag: u16, cc: u32, body: &[u8]) -> Vec<u8> {
        let size = (TPM2_HEADER_SIZE + body.len()) as u32;
        let mut cmd = Vec::with_capacity(size as usize);
        cmd.extend_from_slice(&tag.to_be_bytes());
        cmd.extend_from_slice(&size.to_be_bytes());
        cmd.extend_from_slice(&cc.to_be_bytes());
        cmd.extend_from_slice(body);
        cmd
    }

    fn parse_rsp_header(rsp: &[u8]) -> (u16, u32, u32) {
        assert!(rsp.len() >= TPM2_HEADER_SIZE, "response shorter than TPM2 header");
        let tag = u16::from_be_bytes([rsp[0], rsp[1]]);
        let size = u32::from_be_bytes([rsp[2], rsp[3], rsp[4], rsp[5]]);
        let rc = u32::from_be_bytes([rsp[6], rsp[7], rsp[8], rsp[9]]);
        assert_eq!(size as usize, rsp.len(), "header size mismatch");
        (tag, size, rc)
    }

    fn crb_write_buffer(crb: &TpmCrb, data: &[u8]) {
        let mut off = 0usize;
        while off + 8 <= data.len() {
            let v = u64::from_le_bytes(data[off..off + 8].try_into().unwrap());
            crb.write(REG_DATA_BUFFER + off as u64, 8, v);
            off += 8;
        }
        while off < data.len() {
            crb.write(REG_DATA_BUFFER + off as u64, 1, u64::from(data[off]));
            off += 1;
        }
    }

    fn crb_read_response(crb: &TpmCrb) -> Vec<u8> {
        let hdr_lo = crb.read(REG_DATA_BUFFER, 8).to_le_bytes();
        let size = u32::from_be_bytes([hdr_lo[2], hdr_lo[3], hdr_lo[4], hdr_lo[5]]) as usize;
        assert!((TPM2_HEADER_SIZE..=TPM_CRB_DATA_BUFFER_SIZE).contains(&size));
        let mut out = vec![0u8; size];
        let mut off = 0usize;
        while off + 4 <= size {
            let v = (crb.read(REG_DATA_BUFFER + off as u64, 4) as u32).to_le_bytes();
            out[off..off + 4].copy_from_slice(&v);
            off += 4;
        }
        while off < size {
            out[off] = crb.read(REG_DATA_BUFFER + off as u64, 1) as u8;
            off += 1;
        }
        out
    }

    fn crb_transact(crb: &TpmCrb, cmd: &[u8]) -> Vec<u8> {
        crb_write_buffer(crb, cmd);
        crb.write(REG_CTRL_START, 4, u64::from(CRB_CTRL_START_INVOKE));
        assert_eq!(crb.read(REG_CTRL_START, 4), 0, "CRB_CTRL_START must clear synchronously");
        assert_eq!(crb.read(REG_CTRL_STS, 4) & u64::from(CRB_CTRL_STS_TPM_STS), 0);
        crb_read_response(crb)
    }

    fn hex_to_bytes32(hex: &str) -> [u8; 32] {
        assert_eq!(hex.len(), 64);
        let mut out = [0u8; 32];
        for i in 0..32 {
            out[i] = u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16).unwrap();
        }
        out
    }

    #[test]
    fn sha256_matches_fips_180_4_vectors() {
        assert_eq!(
            sha256(b""),
            hex_to_bytes32("e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855")
        );
        assert_eq!(
            sha256(b"abc"),
            hex_to_bytes32("ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad")
        );
    }

    #[test]
    fn capability_tables_are_strictly_sorted() {
        for pair in FIXED_TPM_PROPERTIES.windows(2) {
            assert!(pair[0].0 < pair[1].0, "FIXED_TPM_PROPERTIES not sorted at 0x{:x}", pair[0].0);
        }
        for pair in VAR_TPM_PROPERTIES.windows(2) {
            assert!(pair[0].0 < pair[1].0, "VAR_TPM_PROPERTIES not sorted at 0x{:x}", pair[0].0);
        }
        for pair in SUPPORTED_COMMANDS.windows(2) {
            assert!(
                (pair[0] & 0xFFFF) < (pair[1] & 0xFFFF),
                "SUPPORTED_COMMANDS not sorted at 0x{:x}",
                pair[0]
            );
        }
        for pair in SUPPORTED_ALGS.windows(2) {
            assert!(pair[0].0 < pair[1].0, "SUPPORTED_ALGS not sorted at 0x{:x}", pair[0].0);
        }
        for pair in SUPPORTED_ECC_CURVES.windows(2) {
            assert!(pair[0] < pair[1], "SUPPORTED_ECC_CURVES not sorted at 0x{:x}", pair[0]);
        }
    }

    #[test]
    fn crb_registers_handshake_widths_and_command_execution() {
        let backend = Arc::new(BuiltinTpm2Backend::new());
        let crb = TpmCrb::new(backend);
        assert_eq!(crb.name(), "tpm-crb");
        assert_eq!(crb.backend_name(), "builtin-tpm2");

        // Verify CRB_INTF_ID via 4-byte, 8-byte, and 2-byte reads.
        assert_eq!(crb.read(REG_INTF_ID, 4), u64::from(CRB_INTF_ID_LOW));
        assert_eq!(crb.read(REG_INTF_ID2, 4), u64::from(CRB_INTF_ID_HIGH));
        let expected_intf64 = (u64::from(CRB_INTF_ID_HIGH) << 32) | u64::from(CRB_INTF_ID_LOW);
        assert_eq!(crb.read(REG_INTF_ID, 8), expected_intf64);
        assert_eq!(crb.read(REG_INTF_ID2, 2), 0x1014);

        // Verify command/response buffer size and physical addresses (4-byte and 8-byte reads).
        assert_eq!(crb.read(REG_CTRL_CMD_SIZE, 4), TPM_CRB_DATA_BUFFER_SIZE as u64);
        assert_eq!(crb.read(REG_CTRL_CMD_PA_LOW, 4), TPM_CRB_DATA_BUFFER_IPA);
        assert_eq!(crb.read(REG_CTRL_CMD_PA_HIGH, 4), 0);
        assert_eq!(crb.read(REG_CTRL_RSP_SIZE, 4), TPM_CRB_DATA_BUFFER_SIZE as u64);
        assert_eq!(crb.read(REG_CTRL_RSP_PA_LOW, 4), TPM_CRB_DATA_BUFFER_IPA);
        assert_eq!(crb.read(REG_CTRL_RSP_PA_HIGH, 4), 0);
        assert_eq!(crb.read(REG_CTRL_RSP_PA_LOW, 8), TPM_CRB_DATA_BUFFER_IPA);

        // Initial locality state: tpmEstablished=1, tpmRegValidSts=1, locAssigned=0.
        assert_eq!(
            crb.read(REG_LOC_STATE, 4),
            u64::from(CRB_LOC_STATE_TPM_ESTABLISHED | CRB_LOC_STATE_TPM_REG_VALID_STS)
        );
        assert_eq!(crb.read(REG_LOC_STS, 4), 0);

        // Request locality 0 access.
        crb.write(REG_LOC_CTRL, 4, u64::from(CRB_LOC_CTRL_REQUEST_ACCESS));
        assert_eq!(
            crb.read(REG_LOC_STATE, 4),
            u64::from(
                CRB_LOC_STATE_TPM_ESTABLISHED | CRB_LOC_STATE_LOC_ASSIGNED | CRB_LOC_STATE_TPM_REG_VALID_STS
            )
        );
        assert_eq!(crb.read(REG_LOC_STS, 4), u64::from(CRB_LOC_STS_GRANTED));

        // Initial power state is idle (`tpmIdle = 1`), cmdReady clears it, goIdle sets it.
        assert_eq!(crb.read(REG_CTRL_STS, 4), u64::from(CRB_CTRL_STS_TPM_IDLE));
        crb.write(REG_CTRL_REQ, 4, u64::from(CRB_CTRL_REQ_CMD_READY));
        assert_eq!(crb.read(REG_CTRL_REQ, 4), 0);
        assert_eq!(crb.read(REG_CTRL_STS, 4), 0);

        // Data buffer 1/2/4/8-byte read/write verification.
        crb.write(REG_DATA_BUFFER, 1, 0xAA);
        crb.write(REG_DATA_BUFFER + 1, 1, 0xBB);
        assert_eq!(crb.read(REG_DATA_BUFFER, 2), 0xBBAA);
        crb.write(REG_DATA_BUFFER + 4, 2, 0x1234);
        assert_eq!(crb.read(REG_DATA_BUFFER + 4, 2), 0x1234);
        crb.write(REG_DATA_BUFFER + 8, 4, 0xDEAD_BEEF);
        assert_eq!(crb.read(REG_DATA_BUFFER + 8, 4), 0xDEAD_BEEF);
        crb.write(REG_DATA_BUFFER + 16, 8, 0x0102_0304_0506_0708);
        assert_eq!(crb.read(REG_DATA_BUFFER + 16, 8), 0x0102_0304_0506_0708);

        // Execute TPM2_Startup(CLEAR) via CRB MMIO.
        let startup = build_tpm2_cmd(TPM_ST_NO_SESSIONS, TPM2_CC_STARTUP, &TPM_SU_CLEAR.to_be_bytes());
        let rsp = crb_transact(&crb, &startup);
        assert_eq!(parse_rsp_header(&rsp), (TPM_ST_NO_SESSIONS, 10, TPM_RC_SUCCESS));

        // Verify cancel, int_enable, and read-only immutability.
        crb.write(REG_CTRL_CANCEL, 4, 1);
        assert_eq!(crb.read(REG_CTRL_CANCEL, 4), 1);
        crb.write(REG_CTRL_CANCEL, 4, 0);
        assert_eq!(crb.read(REG_CTRL_CANCEL, 4), 0);
        crb.write(REG_CTRL_INT_ENABLE, 4, 0x8000_0001);
        assert_eq!(crb.read(REG_CTRL_INT_ENABLE, 4), 0x8000_0001);
        crb.write(REG_CTRL_CMD_SIZE, 4, 123);
        assert_eq!(crb.read(REG_CTRL_CMD_SIZE, 4), TPM_CRB_DATA_BUFFER_SIZE as u64);

        // Malformed command length (< 10 bytes) returns TPM_RC_COMMAND_SIZE without panicking.
        let malformed = [0x80u8, 0x01, 0x00, 0x00, 0x00, 0x04, 0x00, 0x00, 0x01, 0x44];
        let bad_len_rsp = crb_transact(&crb, &malformed);
        assert_eq!(parse_rsp_header(&bad_len_rsp), (TPM_ST_NO_SESSIONS, 10, TPM_RC_COMMAND_SIZE));

        // Transition back to idle and relinquish locality.
        crb.write(REG_CTRL_REQ, 4, u64::from(CRB_CTRL_REQ_GO_IDLE));
        assert_eq!(crb.read(REG_CTRL_STS, 4), u64::from(CRB_CTRL_STS_TPM_IDLE));
        crb.write(REG_LOC_CTRL, 4, u64::from(CRB_LOC_CTRL_RELINQUISH));
        assert_eq!(crb.read(REG_LOC_STS, 4), 0);
        assert_eq!(crb.read(REG_LOC_STATE, 4) & u64::from(CRB_LOC_STATE_LOC_ASSIGNED), 0);

        crb.shutdown();
    }

    #[test]
    fn builtin_tpm2_commands_capabilities_random_and_pcr_extend_vector() {
        let tpm = BuiltinTpm2Backend::new();

        // 1. Startup(CLEAR) succeeds first time, returns TPM_RC_INITIALIZE on repeat.
        let startup = build_tpm2_cmd(TPM_ST_NO_SESSIONS, TPM2_CC_STARTUP, &TPM_SU_CLEAR.to_be_bytes());
        assert_eq!(parse_rsp_header(&tpm.execute(&startup)), (TPM_ST_NO_SESSIONS, 10, TPM_RC_SUCCESS));
        assert_eq!(parse_rsp_header(&tpm.execute(&startup)), (TPM_ST_NO_SESSIONS, 10, TPM_RC_INITIALIZE));

        // 2. SelfTest(full=1).
        let selftest = build_tpm2_cmd(TPM_ST_NO_SESSIONS, TPM2_CC_SELF_TEST, &[1]);
        assert_eq!(parse_rsp_header(&tpm.execute(&selftest)), (TPM_ST_NO_SESSIONS, 10, TPM_RC_SUCCESS));

        // 3. GetCapability(PT_FIXED): pagination (`moreData`) & exact property values.
        let mut cap_req = Vec::new();
        cap_req.extend_from_slice(&TPM_CAP_TPM_PROPERTIES.to_be_bytes());
        cap_req.extend_from_slice(&0x100u32.to_be_bytes()); // PT_FIXED start
        cap_req.extend_from_slice(&2u32.to_be_bytes()); // request 2 properties
        let rsp = tpm.execute(&build_tpm2_cmd(TPM_ST_NO_SESSIONS, TPM2_CC_GET_CAPABILITY, &cap_req));
        let (tag, _, rc) = parse_rsp_header(&rsp);
        assert_eq!((tag, rc), (TPM_ST_NO_SESSIONS, TPM_RC_SUCCESS));
        assert_eq!(rsp[10], 1, "moreData must be 1 when requesting subset of PT_FIXED");
        assert_eq!(u32::from_be_bytes(rsp[11..15].try_into().unwrap()), TPM_CAP_TPM_PROPERTIES);
        assert_eq!(u32::from_be_bytes(rsp[15..19].try_into().unwrap()), 2);
        assert_eq!(u32::from_be_bytes(rsp[19..23].try_into().unwrap()), 0x100);
        assert_eq!(u32::from_be_bytes(rsp[23..27].try_into().unwrap()), 0x322E_3000); // "2.0\0"

        // Query PT_MANUFACTURER (0x105) and PT_MAX_COMMAND_SIZE (0x11E).
        let query_prop = |prop: u32| -> u32 {
            let mut b = Vec::new();
            b.extend_from_slice(&TPM_CAP_TPM_PROPERTIES.to_be_bytes());
            b.extend_from_slice(&prop.to_be_bytes());
            b.extend_from_slice(&1u32.to_be_bytes());
            let r = tpm.execute(&build_tpm2_cmd(TPM_ST_NO_SESSIONS, TPM2_CC_GET_CAPABILITY, &b));
            assert_eq!(parse_rsp_header(&r).2, TPM_RC_SUCCESS);
            assert_eq!(u32::from_be_bytes(r[15..19].try_into().unwrap()), 1);
            assert_eq!(u32::from_be_bytes(r[19..23].try_into().unwrap()), prop);
            u32::from_be_bytes(r[23..27].try_into().unwrap())
        };
        assert_eq!(query_prop(0x105), 0x4748_5354); // "GHST"
        assert_eq!(query_prop(0x112), 24); // PCR_COUNT
        assert_eq!(query_prop(0x11E), TPM_CRB_DATA_BUFFER_SIZE as u32);
        assert_eq!(query_prop(0x11F), TPM_CRB_DATA_BUFFER_SIZE as u32);
        assert_eq!(query_prop(0x201), 0x07); // PT_STARTUP_CLEAR (PT_VAR)
        assert_eq!(query_prop(0x207), 3); // PT_HR_TRANSIENT_AVAIL (PT_VAR)

        // 4. GetCapability(TPM_CAP_PCRS): SHA-256 bank with 24 PCRs.
        let mut pcrs_req = Vec::new();
        pcrs_req.extend_from_slice(&TPM_CAP_PCRS.to_be_bytes());
        pcrs_req.extend_from_slice(&0u32.to_be_bytes());
        pcrs_req.extend_from_slice(&1u32.to_be_bytes());
        let rsp = tpm.execute(&build_tpm2_cmd(TPM_ST_NO_SESSIONS, TPM2_CC_GET_CAPABILITY, &pcrs_req));
        assert_eq!(parse_rsp_header(&rsp).2, TPM_RC_SUCCESS);
        assert_eq!(rsp[10], 0);
        assert_eq!(u32::from_be_bytes(rsp[15..19].try_into().unwrap()), 1); // 1 bank
        assert_eq!(u16::from_be_bytes(rsp[19..21].try_into().unwrap()), TPM_ALG_SHA256);
        assert_eq!(rsp[21], 3);
        assert_eq!(&rsp[22..25], &[0xFF, 0xFF, 0xFF]);

        // 5. GetCapability(TPM_CAP_COMMANDS): matches PT_TOTAL_COMMANDS.
        let total_cmds = query_prop(0x129);
        let mut cmds_req = Vec::new();
        cmds_req.extend_from_slice(&TPM_CAP_COMMANDS.to_be_bytes());
        cmds_req.extend_from_slice(&0x11Fu32.to_be_bytes());
        cmds_req.extend_from_slice(&total_cmds.to_be_bytes());
        let rsp = tpm.execute(&build_tpm2_cmd(TPM_ST_NO_SESSIONS, TPM2_CC_GET_CAPABILITY, &cmds_req));
        assert_eq!(parse_rsp_header(&rsp).2, TPM_RC_SUCCESS);
        assert_eq!(rsp[10], 0);
        assert_eq!(u32::from_be_bytes(rsp[15..19].try_into().unwrap()), total_cmds);

        // 6. GetRandom(64) -> capped to 48 bytes, non-zero entropy.
        let rnd_rsp =
            tpm.execute(&build_tpm2_cmd(TPM_ST_NO_SESSIONS, TPM2_CC_GET_RANDOM, &64u16.to_be_bytes()));
        assert_eq!(parse_rsp_header(&rnd_rsp), (TPM_ST_NO_SESSIONS, 12 + 48, TPM_RC_SUCCESS));
        assert_eq!(u16::from_be_bytes([rnd_rsp[10], rnd_rsp[11]]), 48);
        assert!(rnd_rsp[12..60].iter().any(|&b| b != 0), "random output unexpectedly all zeros");

        // 7. PCR_Read(PCR 0) initially all zeroes.
        let read_pcr0 = || -> (u32, [u8; 32]) {
            let mut body = Vec::new();
            body.extend_from_slice(&1u32.to_be_bytes()); // count=1
            body.extend_from_slice(&TPM_ALG_SHA256.to_be_bytes());
            body.push(3);
            body.extend_from_slice(&[0x01, 0x00, 0x00]); // PCR 0
            let r = tpm.execute(&build_tpm2_cmd(TPM_ST_NO_SESSIONS, TPM2_CC_PCR_READ, &body));
            assert_eq!(parse_rsp_header(&r), (TPM_ST_NO_SESSIONS, 62, TPM_RC_SUCCESS));
            let update_ctr = u32::from_be_bytes(r[10..14].try_into().unwrap());
            assert_eq!(u32::from_be_bytes(r[24..28].try_into().unwrap()), 1); // 1 digest
            assert_eq!(u16::from_be_bytes(r[28..30].try_into().unwrap()), 32);
            let mut digest = [0u8; 32];
            digest.copy_from_slice(&r[30..62]);
            (update_ctr, digest)
        };
        assert_eq!(read_pcr0(), (0, [0u8; 32]));

        // 8. PCR_Extend(PCR 0) with `TPM_ST_SESSIONS` + standard PWAP auth + SHA-256("abc").
        let digest_abc = sha256(b"abc");
        let mut ext_body = Vec::new();
        ext_body.extend_from_slice(&0u32.to_be_bytes()); // pcrHandle = 0
        ext_body.extend_from_slice(&9u32.to_be_bytes()); // authSize = 9 (PWAP)
        ext_body.extend_from_slice(&0x4000_0009u32.to_be_bytes()); // TPM_RS_PW
        ext_body.extend_from_slice(&0u16.to_be_bytes()); // nonce = empty
        ext_body.push(0); // sessionAttributes = 0
        ext_body.extend_from_slice(&0u16.to_be_bytes()); // hmac = empty
        ext_body.extend_from_slice(&2u32.to_be_bytes()); // 2 digests (SHA-1 + SHA-256)
        ext_body.extend_from_slice(&TPM_ALG_SHA1.to_be_bytes());
        ext_body.extend_from_slice(&[0x11u8; 20]); // SHA-1 skipped cleanly
        ext_body.extend_from_slice(&TPM_ALG_SHA256.to_be_bytes());
        ext_body.extend_from_slice(&digest_abc);
        let ext_rsp = tpm.execute(&build_tpm2_cmd(TPM_ST_SESSIONS, TPM2_CC_PCR_EXTEND, &ext_body));
        assert_eq!(parse_rsp_header(&ext_rsp), (TPM_ST_SESSIONS, 19, TPM_RC_SUCCESS));

        let expected_after1 =
            hex_to_bytes32("589f9ffed4c477966bfb8d41f37895b08c69047df8f911d6f3b57fbe08faee8d");
        assert_eq!(read_pcr0(), (1, expected_after1));

        // Second extend with 0x5a * 32 -> verify chaining vector.
        let mut ext2 = Vec::new();
        ext2.extend_from_slice(&0u32.to_be_bytes());
        ext2.extend_from_slice(&1u32.to_be_bytes());
        ext2.extend_from_slice(&TPM_ALG_SHA256.to_be_bytes());
        ext2.extend_from_slice(&[0x5Au8; 32]);
        let ext2_rsp = tpm.execute(&build_tpm2_cmd(TPM_ST_NO_SESSIONS, TPM2_CC_PCR_EXTEND, &ext2));
        assert_eq!(parse_rsp_header(&ext2_rsp), (TPM_ST_NO_SESSIONS, 10, TPM_RC_SUCCESS));
        let expected_after2 =
            hex_to_bytes32("95072dfccc2af5c28278bf4ef5f78d8530167e7d32f23eaef518db9fbb13cb55");
        assert_eq!(read_pcr0(), (2, expected_after2));

        // 9. ReadClock & TestParms & unsupported command code.
        let clk_rsp = tpm.execute(&build_tpm2_cmd(TPM_ST_NO_SESSIONS, TPM2_CC_READ_CLOCK, &[]));
        assert_eq!(parse_rsp_header(&clk_rsp), (TPM_ST_NO_SESSIONS, 35, TPM_RC_SUCCESS));
        assert_eq!(clk_rsp[34], 1); // safe == YES

        let tp_rsp = tpm.execute(&build_tpm2_cmd(
            TPM_ST_NO_SESSIONS,
            TPM2_CC_TEST_PARMS,
            &TPM_ALG_SHA256.to_be_bytes(),
        ));
        assert_eq!(parse_rsp_header(&tp_rsp), (TPM_ST_NO_SESSIONS, 10, TPM_RC_SUCCESS));

        let bad_rsp = tpm.execute(&build_tpm2_cmd(TPM_ST_NO_SESSIONS, 0x0000_01FF, &[]));
        assert_eq!(parse_rsp_header(&bad_rsp), (TPM_ST_NO_SESSIONS, 10, TPM_RC_COMMAND_CODE));

        // 10. Verify TPM_CAP_ALGS, TPM_CAP_ECC_CURVES, PT_VAR pagination, and multi-PCR read.
        let mut algs_req = Vec::new();
        algs_req.extend_from_slice(&TPM_CAP_ALGS.to_be_bytes());
        algs_req.extend_from_slice(&0u32.to_be_bytes());
        algs_req.extend_from_slice(&16u32.to_be_bytes());
        let algs_rsp = tpm.execute(&build_tpm2_cmd(TPM_ST_NO_SESSIONS, TPM2_CC_GET_CAPABILITY, &algs_req));
        assert_eq!(parse_rsp_header(&algs_rsp).2, TPM_RC_SUCCESS);
        assert_eq!(algs_rsp[10], 0);
        assert_eq!(u32::from_be_bytes(algs_rsp[15..19].try_into().unwrap()) as usize, SUPPORTED_ALGS.len());
        for (i, &(expected_alg, expected_attrs)) in SUPPORTED_ALGS.iter().enumerate() {
            let off = 19 + i * 6;
            assert_eq!(u16::from_be_bytes(algs_rsp[off..off + 2].try_into().unwrap()), expected_alg);
            assert_eq!(u32::from_be_bytes(algs_rsp[off + 2..off + 6].try_into().unwrap()), expected_attrs);
        }

        let mut curves_req = Vec::new();
        curves_req.extend_from_slice(&TPM_CAP_ECC_CURVES.to_be_bytes());
        curves_req.extend_from_slice(&0u32.to_be_bytes());
        curves_req.extend_from_slice(&8u32.to_be_bytes());
        let curves_rsp =
            tpm.execute(&build_tpm2_cmd(TPM_ST_NO_SESSIONS, TPM2_CC_GET_CAPABILITY, &curves_req));
        assert_eq!(parse_rsp_header(&curves_rsp).2, TPM_RC_SUCCESS);
        assert_eq!(curves_rsp[10], 0);
        assert_eq!(u32::from_be_bytes(curves_rsp[15..19].try_into().unwrap()), 1);
        assert_eq!(u16::from_be_bytes(curves_rsp[19..21].try_into().unwrap()), TPM_ECC_NIST_P256);

        // Walk all PT_VAR entries in chunks of 5 to verify pagination termination.
        let mut next_prop = 0x200u32;
        let mut collected = Vec::new();
        loop {
            let mut req = Vec::new();
            req.extend_from_slice(&TPM_CAP_TPM_PROPERTIES.to_be_bytes());
            req.extend_from_slice(&next_prop.to_be_bytes());
            req.extend_from_slice(&5u32.to_be_bytes());
            let r = tpm.execute(&build_tpm2_cmd(TPM_ST_NO_SESSIONS, TPM2_CC_GET_CAPABILITY, &req));
            assert_eq!(parse_rsp_header(&r).2, TPM_RC_SUCCESS);
            let more = r[10];
            let cnt = u32::from_be_bytes(r[15..19].try_into().unwrap()) as usize;
            for i in 0..cnt {
                let off = 19 + i * 8;
                let id = u32::from_be_bytes(r[off..off + 4].try_into().unwrap());
                let val = u32::from_be_bytes(r[off + 4..off + 8].try_into().unwrap());
                collected.push((id, val));
                next_prop = id + 1;
            }
            if more == 0 {
                break;
            }
        }
        assert_eq!(collected.as_slice(), VAR_TPM_PROPERTIES);

        // Multi-PCR read across all 3 select bytes: PCR 0, PCR 7, PCR 23.
        let mut multi_read = Vec::new();
        multi_read.extend_from_slice(&1u32.to_be_bytes());
        multi_read.extend_from_slice(&TPM_ALG_SHA256.to_be_bytes());
        multi_read.push(3);
        multi_read.extend_from_slice(&[0x81, 0x00, 0x80]); // PCRs 0, 7, 23
        let mr_rsp = tpm.execute(&build_tpm2_cmd(TPM_ST_NO_SESSIONS, TPM2_CC_PCR_READ, &multi_read));
        assert_eq!(parse_rsp_header(&mr_rsp).2, TPM_RC_SUCCESS);
        assert_eq!(&mr_rsp[21..24], &[0x81, 0x00, 0x80]);
        assert_eq!(u32::from_be_bytes(mr_rsp[24..28].try_into().unwrap()), 3);
        assert_eq!(&mr_rsp[30..62], &expected_after2);
        assert_eq!(&mr_rsp[64..96], &[0u8; 32]);
        assert_eq!(&mr_rsp[98..130], &[0u8; 32]);

        // TestParms with KEYEDHASH + HMAC(SHA256) succeeds; KEYEDHASH + HMAC(SHA1) returns RC_HASH.
        let kh_sha256 =
            [TPM_ALG_KEYEDHASH.to_be_bytes(), TPM_ALG_HMAC.to_be_bytes(), TPM_ALG_SHA256.to_be_bytes()]
                .concat();
        assert_eq!(
            parse_rsp_header(&tpm.execute(&build_tpm2_cmd(
                TPM_ST_NO_SESSIONS,
                TPM2_CC_TEST_PARMS,
                &kh_sha256,
            ))),
            (TPM_ST_NO_SESSIONS, 10, TPM_RC_SUCCESS)
        );
        let kh_sha1 =
            [TPM_ALG_KEYEDHASH.to_be_bytes(), TPM_ALG_HMAC.to_be_bytes(), TPM_ALG_SHA1.to_be_bytes()]
                .concat();
        assert_eq!(
            parse_rsp_header(
                &tpm.execute(&build_tpm2_cmd(TPM_ST_NO_SESSIONS, TPM2_CC_TEST_PARMS, &kh_sha1,))
            ),
            (TPM_ST_NO_SESSIONS, 10, TPM_RC_HASH)
        );

        // 11. Shutdown(STATE) + Startup(STATE) preserves PCRs; Shutdown(CLEAR) + Startup(CLEAR) resets them.
        let shut_state = build_tpm2_cmd(TPM_ST_NO_SESSIONS, TPM2_CC_SHUTDOWN, &TPM_SU_STATE.to_be_bytes());
        let start_state = build_tpm2_cmd(TPM_ST_NO_SESSIONS, TPM2_CC_STARTUP, &TPM_SU_STATE.to_be_bytes());
        assert_eq!(parse_rsp_header(&tpm.execute(&shut_state)), (TPM_ST_NO_SESSIONS, 10, TPM_RC_SUCCESS));
        assert_eq!(parse_rsp_header(&tpm.execute(&start_state)), (TPM_ST_NO_SESSIONS, 10, TPM_RC_SUCCESS));
        assert_eq!(read_pcr0(), (2, expected_after2));

        let shut = build_tpm2_cmd(TPM_ST_NO_SESSIONS, TPM2_CC_SHUTDOWN, &TPM_SU_CLEAR.to_be_bytes());
        assert_eq!(parse_rsp_header(&tpm.execute(&shut)), (TPM_ST_NO_SESSIONS, 10, TPM_RC_SUCCESS));
        assert_eq!(parse_rsp_header(&tpm.execute(&startup)), (TPM_ST_NO_SESSIONS, 10, TPM_RC_SUCCESS));
        assert_eq!(read_pcr0(), (0, [0u8; 32]));
    }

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
                msg.msg_controllen = cmsg_buf.bytes.len() as libc::socklen_t;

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
            vec![
                "GET_CAPABILITY",
                "SET_DATAFD",
                "SET_BUFFERSIZE(4096)",
                "INIT",
                "SET_LOCALITY(0)",
                "SHUTDOWN",
            ]
        );
    }

    #[test]
    fn tpm_crb_routes_cleanly_at_layout_base_ipa() {
        use crate::layout::{TPM_CRB_BASE, TPM_CRB_CTRL_AREA_IPA, TPM_CRB_SIZE};
        use crate::mmio::MmioRouter;

        let crb = Arc::new(TpmCrb::new(Arc::new(BuiltinTpm2Backend::new())));
        let mut builder = MmioRouter::builder();
        builder.register(TPM_CRB_BASE, TPM_CRB_SIZE, crb);
        let router = builder.build().unwrap();

        assert_eq!(
            router.read(TPM_CRB_BASE + REG_INTF_ID, 8),
            Some((u64::from(CRB_INTF_ID_HIGH) << 32) | u64::from(CRB_INTF_ID_LOW))
        );
        assert_eq!(router.read(TPM_CRB_CTRL_AREA_IPA + 0x04, 4), Some(u64::from(CRB_CTRL_STS_TPM_IDLE)));
        assert_eq!(router.read(TPM_CRB_BASE + REG_CTRL_RSP_PA_LOW, 8), Some(TPM_CRB_DATA_BUFFER_IPA));
    }

    fn hex_to_vec(hex: &str) -> Vec<u8> {
        let clean: String = hex.chars().filter(|c| !c.is_whitespace()).collect();
        assert!(clean.len().is_multiple_of(2));
        (0..clean.len()).step_by(2).map(|i| u8::from_str_radix(&clean[i..i + 2], 16).unwrap()).collect()
    }

    #[test]
    fn hmac_sha256_matches_rfc_4231_and_kdfa_kdfe_specs() {
        // RFC 4231 Test Case 1.
        assert_eq!(
            hmac_sha256(&[0x0bu8; 20], b"Hi There"),
            hex_to_bytes32("b0344c61d8db38535ca8afceaf0bf12b881dc200c9833da726e9376c2e32cff7")
        );
        // RFC 4231 Test Case 2.
        assert_eq!(
            hmac_sha256(b"Jefe", b"what do ya want for nothing?"),
            hex_to_bytes32("5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843")
        );
        // RFC 4231 Test Case 6 (key length 131 > SHA-256 block size 64).
        assert_eq!(
            hmac_sha256(&[0xaau8; 131], b"Test Using Larger Than Block-Size Key - Hash Key First"),
            hex_to_bytes32("60e431591ee0b67f0d8a26aacbf5b77f8e0bc6213728c5140546040f0ee37f54")
        );

        // Verify KDFa matches direct TCG Part 1 formula (counter=1 || "ATH\0" || u || v || bits_be)
        // and does not double-append NUL when label already ends in '\0'.
        let key = [0x11u8; 32];
        let u = [0x22u8; 32];
        let v = [0x33u8; 32];
        let kdfa_direct =
            hmac_sha256_parts(&key, &[&1u32.to_be_bytes(), b"ATH\0", &u, &v, &256u32.to_be_bytes()]);
        assert_eq!(kdfa_sha256(&key, b"ATH", &u, &v, 256), kdfa_direct);
        assert_eq!(kdfa_sha256(&key, b"ATH\0", &u, &v, 256), kdfa_direct);

        // Multi-block KDFa (512 bits = 2 counters).
        let kdfa_64 = kdfa_sha256(&key, b"CFB", &u, &v, 512);
        let blk1 = hmac_sha256_parts(&key, &[&1u32.to_be_bytes(), b"CFB\0", &u, &v, &512u32.to_be_bytes()]);
        let blk2 = hmac_sha256_parts(&key, &[&2u32.to_be_bytes(), b"CFB\0", &u, &v, &512u32.to_be_bytes()]);
        assert_eq!(&kdfa_64[..32], &blk1);
        assert_eq!(&kdfa_64[32..64], &blk2);

        // Verify KDFe matches Linux `tpm2_KDFe` (counter=1 || Z || "SECRET\0" || pt_u || pt_v, no trailing bits).
        let mut h = Sha256::new();
        h.update(&1u32.to_be_bytes());
        h.update(&key);
        h.update(b"SECRET\0");
        h.update(&u);
        h.update(&v);
        let kdfe_direct = h.finalize();
        assert_eq!(kdfe_sha256(&key, b"SECRET", &u, &v, 256), kdfe_direct);
        assert_eq!(kdfe_sha256(&key, b"SECRET\0", &u, &v, 256), kdfe_direct);
    }

    #[test]
    fn aes128_and_cfb128_match_fips197_and_nist_sp800_38a_vectors() {
        // FIPS 197 Appendix B single-block vector.
        let key: [u8; 16] = hex_to_vec("2b7e151628aed2a6abf7158809cf4f3c").try_into().unwrap();
        let pt_blk: [u8; 16] = hex_to_vec("3243f6a8885a308d313198a2e0370734").try_into().unwrap();
        let ct_blk: [u8; 16] = hex_to_vec("3925841d02dc09fbdc118597196a0b32").try_into().unwrap();
        assert_eq!(Aes128::new(&key).encrypt_block(pt_blk), ct_blk);

        // NIST SP 800-38A Section F.3.13 (CFB128-AES128, 4 segments = 64 bytes).
        let iv: [u8; 16] = hex_to_vec("000102030405060708090a0b0c0d0e0f").try_into().unwrap();
        let plaintext = hex_to_vec(
            "6bc1bee22e409f96e93d7e117393172a \
             ae2d8a571e03ac9c9eb76fac45af8e51 \
             30c81c46a35ce411e5fbc1191a0a52ef \
             f69f2445df4f9b17ad2b417be66c3710",
        );
        let expected_ct = hex_to_vec(
            "3b3fd92eb72dad20333449f8e83cfb4a \
             c8a64537a0b3a93fcde3cdad9f1ce58b \
             26751f67a3cbb140b1808cf187a4f4df \
             c04b05357c5d1c0eeac4c66f9ff7f2e6",
        );
        let mut buf = plaintext.clone();
        aes128_cfb_encrypt(&key, iv, &mut buf);
        assert_eq!(buf, expected_ct);
        aes128_cfb_decrypt(&key, iv, &mut buf);
        assert_eq!(buf, plaintext);

        // Partial-block lengths (1, 15, 17, 32, 33, 48 bytes) roundtrip cleanly.
        for len in [0usize, 1, 7, 15, 16, 17, 31, 32, 33, 48] {
            let orig: Vec<u8> = (0..len).map(|i| (i as u8).wrapping_mul(37).wrapping_add(5)).collect();
            let mut work = orig.clone();
            aes128_cfb_encrypt(&key, iv, &mut work);
            if len > 0 {
                assert_ne!(work, orig);
            }
            aes128_cfb_decrypt(&key, iv, &mut work);
            assert_eq!(work, orig, "CFB128 roundtrip failed for len={len}");
        }
    }

    #[test]
    fn p256_matches_nist_generator_2g_and_rfc5903_ecdh_vectors() {
        // Montgomery roundtrip & Fermat inversion check.
        let gx_m = P256Fp::from_canonical(P256_GX);
        assert_eq!(gx_m.to_canonical(), P256_GX);
        assert_eq!(gx_m.mul(gx_m.inv()), P256Fp::ONE);

        // 1 * G == G, and G is on-curve.
        let mut one = [0u8; 32];
        one[31] = 1;
        let (g1x, g1y) = p256_scalar_mul(&one, P256Jacobian::generator()).to_affine().unwrap();
        assert_eq!(g1x, hex_to_bytes32("6b17d1f2e12c4247f8bce6e563a440f277037d812deb33a0f4a13945d898c296"));
        assert_eq!(g1y, hex_to_bytes32("4fe342e2fe1a7f9b8ee7eb4a7c0f9e162bce33576b315ececbb6406837bf51f5"));
        assert!(p256_point_from_be_bytes(&g1x, &g1y).is_some());

        // 2 * G matches NIST P-256 test vector.
        let mut two = [0u8; 32];
        two[31] = 2;
        let (g2x, g2y) = p256_scalar_mul(&two, P256Jacobian::generator()).to_affine().unwrap();
        assert_eq!(g2x, hex_to_bytes32("7cf27b188d034f7e8a52380304b51ac3c08969e277f21b35a60b48fc47669978"));
        assert_eq!(g2y, hex_to_bytes32("07775510db8ed040293d9ac69f7430dbba7dade63ce982299e04b79d227873d1"));

        // Group order check: n * G == INFINITY.
        let n_be = hex_to_bytes32("ffffffff00000000ffffffffffffffffbce6faada7179e84f3b9cac2fc632551");
        assert!(p256_scalar_mul(&n_be, P256Jacobian::generator()).is_infinity());

        // RFC 5903 Section 8.1 (256-bit Random ECP Group / Group 19) full ECDH vector.
        let d_i = hex_to_bytes32("c88f01f510d9ac3f70a292daa2316de544e9aab8afe84049c62a9c57862d1433");
        let d_r = hex_to_bytes32("c6ef9c5d78ae012a011164acb397ce2088685d8f06bf9be0b283ab46476bee53");
        let exp_gix = hex_to_bytes32("dad0b65394221cf9b051e1feca5787d098dfe637fc90b9ef945d0c3772581180");
        let exp_giy = hex_to_bytes32("5271a0461cdb8252d61f1c456fa3e59ab1f45b33accf5f58389e0577b8990bb3");
        let exp_grx = hex_to_bytes32("d12dfb5289c8d4f81208b70270398c342296970a0bccb74c736fc7554494bf63");
        let exp_gry = hex_to_bytes32("56fbf3ca366cc23e8157854c13c58d6aac23f046ada30f8353e74f33039872ab");
        let exp_girx = hex_to_bytes32("d6840f6b42f6edafd13116e0e12565202fef8e9ece7dce03812464d04b9442de");
        let exp_giry = hex_to_bytes32("522bde0af0d8585b8def9c183b5ae38f50235206a8674ecb5d98edb20eb153a2");

        let qi = p256_scalar_mul(&d_i, P256Jacobian::generator());
        let qr = p256_scalar_mul(&d_r, P256Jacobian::generator());
        assert_eq!(qi.to_affine().unwrap(), (exp_gix, exp_giy));
        assert_eq!(qr.to_affine().unwrap(), (exp_grx, exp_gry));

        // ECDH commutativity: d_i * Q_r == d_r * Q_i == g^(i*r).
        let z_from_i = p256_scalar_mul(&d_i, qr).to_affine().unwrap();
        let z_from_r = p256_scalar_mul(&d_r, qi).to_affine().unwrap();
        assert_eq!(z_from_i, (exp_girx, exp_giry));
        assert_eq!(z_from_r, (exp_girx, exp_giry));

        // Reject off-curve point.
        let mut bad_y = exp_giy;
        bad_y[31] ^= 1;
        assert!(p256_point_from_be_bytes(&exp_gix, &bad_y).is_none());
    }

    fn build_linux_null_primary_public_template() -> Vec<u8> {
        // Exact Linux `drivers/char/tpm/tpm2-sessions.c` `tpm2_create_primary` ECC NIST P-256 template:
        // type=ECC, nameAlg=SHA256, attrs=FIXEDTPM|FIXEDPARENT|SENSITIVEDATAORIGIN|USERWITHAUTH|DECRYPT|RESTRICTED
        // (0x0003_0072), authPolicy=empty, sym=AES-128-CFB, scheme=NULL, curve=NIST_P256, kdf=NULL, unique=(0,0).
        let mut pub_area = Vec::new();
        pub_area.extend_from_slice(&TPM_ALG_ECC.to_be_bytes());
        pub_area.extend_from_slice(&TPM_ALG_SHA256.to_be_bytes());
        pub_area.extend_from_slice(&0x0003_0072u32.to_be_bytes());
        push_tpm2b(&mut pub_area, &[]); // authPolicy
        // TPMS_ECC_PARMS:
        pub_area.extend_from_slice(&TPM_ALG_AES.to_be_bytes());
        pub_area.extend_from_slice(&128u16.to_be_bytes());
        pub_area.extend_from_slice(&TPM_ALG_CFB.to_be_bytes());
        pub_area.extend_from_slice(&TPM_ALG_NULL.to_be_bytes()); // scheme
        pub_area.extend_from_slice(&TPM_ECC_NIST_P256.to_be_bytes());
        pub_area.extend_from_slice(&TPM_ALG_NULL.to_be_bytes()); // kdf
        // TPMS_ECC_POINT unique = empty x, empty y:
        push_tpm2b(&mut pub_area, &[]);
        push_tpm2b(&mut pub_area, &[]);
        pub_area
    }

    #[test]
    fn linux_tpm2_sessions_end_to_end_ecdh_hmac_cfb_get_random_and_pcr_extend() {
        let tpm = BuiltinTpm2Backend::new();

        // 0. Startup(CLEAR) + verify CC attributes table advertises exact cHandles & rHandle bits.
        let startup = build_tpm2_cmd(TPM_ST_NO_SESSIONS, TPM2_CC_STARTUP, &TPM_SU_CLEAR.to_be_bytes());
        assert_eq!(parse_rsp_header(&tpm.execute(&startup)), (TPM_ST_NO_SESSIONS, 10, TPM_RC_SUCCESS));

        let mut cc_req = Vec::new();
        cc_req.extend_from_slice(&TPM_CAP_COMMANDS.to_be_bytes());
        cc_req.extend_from_slice(&0u32.to_be_bytes());
        cc_req.extend_from_slice(&64u32.to_be_bytes());
        let cc_rsp = tpm.execute(&build_tpm2_cmd(TPM_ST_NO_SESSIONS, TPM2_CC_GET_CAPABILITY, &cc_req));
        assert_eq!(parse_rsp_header(&cc_rsp).2, TPM_RC_SUCCESS);
        let cc_cnt = u32::from_be_bytes(cc_rsp[15..19].try_into().unwrap()) as usize;
        let mut cc_map = BTreeMap::new();
        for i in 0..cc_cnt {
            let entry = u32::from_be_bytes(cc_rsp[19 + i * 4..23 + i * 4].try_into().unwrap());
            cc_map.insert(entry & 0xFFFF, entry);
        }
        let check_cc = |cc: u32, exp_chandles: u32, exp_rhandle: bool| {
            let attr = cc_map[&cc];
            assert_eq!((attr >> TPMA_CC_CHANDLES_SHIFT) & 7, exp_chandles, "cHandles mismatch for 0x{cc:x}");
            assert_eq!(((attr & TPMA_CC_RHANDLE) != 0), exp_rhandle, "rHandle mismatch for 0x{cc:x}");
        };
        check_cc(TPM2_CC_CREATE_PRIMARY, 1, true);
        check_cc(TPM2_CC_CONTEXT_LOAD, 0, true);
        check_cc(TPM2_CC_CONTEXT_SAVE, 1, false);
        check_cc(TPM2_CC_FLUSH_CONTEXT, 0, false);
        check_cc(TPM2_CC_READ_PUBLIC, 1, false);
        check_cc(TPM2_CC_START_AUTH_SESSION, 2, true);
        check_cc(TPM2_CC_GET_RANDOM, 0, false);
        check_cc(TPM2_CC_PCR_EXTEND, 1, false);

        // 1. `tpm2_create_null_primary`: TPM2_CC_CreatePrimary(TPM_RH_NULL) with TPM_ST_SESSIONS + PWAP.
        let mut in_sens = Vec::new();
        push_tpm2b(&mut in_sens, &[]); // userAuth
        push_tpm2b(&mut in_sens, &[]); // data
        let pub_template = build_linux_null_primary_public_template();

        let mut cp_body = Vec::new();
        cp_body.extend_from_slice(&TPM_RH_NULL.to_be_bytes()); // primaryHandle
        // Auth area: 9-byte empty PWAP (`TPM_RS_PW`).
        cp_body.extend_from_slice(&9u32.to_be_bytes());
        cp_body.extend_from_slice(&TPM_RS_PW.to_be_bytes());
        cp_body.extend_from_slice(&0u16.to_be_bytes());
        cp_body.push(TPMA_SESSION_CONTINUESESSION);
        cp_body.extend_from_slice(&0u16.to_be_bytes());
        // Parameters: inSensitive, inPublic, outsideInfo, creationPCR(count=0).
        push_tpm2b(&mut cp_body, &in_sens);
        push_tpm2b(&mut cp_body, &pub_template);
        push_tpm2b(&mut cp_body, &[]); // outsideInfo
        cp_body.extend_from_slice(&0u32.to_be_bytes()); // creationPCR.count = 0

        let cp_rsp = tpm.execute(&build_tpm2_cmd(TPM_ST_SESSIONS, TPM2_CC_CREATE_PRIMARY, &cp_body));
        let (tag, _, rc) = parse_rsp_header(&cp_rsp);
        assert_eq!((tag, rc), (TPM_ST_SESSIONS, TPM_RC_SUCCESS));

        let mut cr = TpmReader::new(&cp_rsp[TPM2_HEADER_SIZE..]);
        let null_handle = cr.read_u32().unwrap();
        assert_eq!(null_handle, 0x8000_0000);
        let param_size = cr.read_u32().unwrap() as usize;
        let param_bytes = cr.read_bytes(param_size).unwrap();
        // Trailing 5-byte PWAP response auth.
        assert_eq!(cr.read_bytes(5).unwrap(), &[0x00, 0x00, TPMA_SESSION_CONTINUESESSION, 0x00, 0x00]);
        assert_eq!(cr.remaining(), 0);

        let mut pr = TpmReader::new(param_bytes);
        let out_public = pr.read_tpm2b().unwrap();
        let creation_data = pr.read_tpm2b().unwrap();
        let creation_hash = pr.read_tpm2b().unwrap();
        assert_eq!(creation_hash, sha256(creation_data));
        let tk_tag = pr.read_u16().unwrap();
        let tk_hier = pr.read_u32().unwrap();
        let tk_digest = pr.read_tpm2b().unwrap();
        assert_eq!((tk_tag, tk_hier, tk_digest.len()), (TPM_ST_CREATION, TPM_RH_NULL, 0));
        let null_name = pr.read_tpm2b().unwrap().to_vec();
        assert_eq!(pr.remaining(), 0);

        // Linux `tpm2_parse_create_primary` verifies `name == [0x00, 0x0B] || SHA256(outPublic)`
        // and extracts `(null_ec_key_x, null_ec_key_y)` on NIST P-256.
        let mut expected_name = Vec::with_capacity(34);
        expected_name.extend_from_slice(&TPM_ALG_SHA256.to_be_bytes());
        expected_name.extend_from_slice(&sha256(out_public));
        assert_eq!(null_name, expected_name);

        let mut pub_r = TpmReader::new(out_public);
        assert_eq!(pub_r.read_u16().unwrap(), TPM_ALG_ECC);
        assert_eq!(pub_r.read_u16().unwrap(), TPM_ALG_SHA256);
        assert_eq!(pub_r.read_u32().unwrap(), 0x0003_0072);
        assert_eq!(pub_r.read_tpm2b().unwrap().len(), 0);
        parse_ecc_parms(&mut pub_r).unwrap();
        let qs_x: [u8; 32] = pub_r.read_tpm2b().unwrap().try_into().unwrap();
        let qs_y: [u8; 32] = pub_r.read_tpm2b().unwrap().try_into().unwrap();
        assert_eq!(pub_r.remaining(), 0);
        let qs_point = p256_point_from_be_bytes(&qs_x, &qs_y).expect("TPM null primary key must be on P-256");

        // 1b. Verify `TPM2_ReadPublic` returns identical `outPublic`, `name`, and valid `qualifiedName`.
        let rp_rsp =
            tpm.execute(&build_tpm2_cmd(TPM_ST_NO_SESSIONS, TPM2_CC_READ_PUBLIC, &null_handle.to_be_bytes()));
        assert_eq!(parse_rsp_header(&rp_rsp).2, TPM_RC_SUCCESS);
        let mut rpr = TpmReader::new(&rp_rsp[TPM2_HEADER_SIZE..]);
        assert_eq!(rpr.read_tpm2b().unwrap(), out_public);
        assert_eq!(rpr.read_tpm2b().unwrap(), null_name.as_slice());
        let qn = rpr.read_tpm2b().unwrap();
        assert_eq!(qn.len(), 34);
        assert_eq!(&qn[..2], &TPM_ALG_SHA256.to_be_bytes());
        assert_eq!(rpr.remaining(), 0);

        // 2. `tpm2_save_context` + `tpm2_flush_context` on null_handle.
        let cs_rsp = tpm.execute(&build_tpm2_cmd(
            TPM_ST_NO_SESSIONS,
            TPM2_CC_CONTEXT_SAVE,
            &null_handle.to_be_bytes(),
        ));
        assert_eq!(parse_rsp_header(&cs_rsp).2, TPM_RC_SUCCESS);
        let saved_null_context = cs_rsp[TPM2_HEADER_SIZE..].to_vec();
        assert!(saved_null_context.len() < 1024, "context must fit within TPM_PT_MAX_OBJECT_CONTEXT");

        let fc_rsp = tpm.execute(&build_tpm2_cmd(
            TPM_ST_NO_SESSIONS,
            TPM2_CC_FLUSH_CONTEXT,
            &null_handle.to_be_bytes(),
        ));
        assert_eq!(parse_rsp_header(&fc_rsp), (TPM_ST_NO_SESSIONS, 10, TPM_RC_SUCCESS));

        // Flushing again or reading flushed object fails with handle error.
        let rp_after_flush =
            tpm.execute(&build_tpm2_cmd(TPM_ST_NO_SESSIONS, TPM2_CC_READ_PUBLIC, &null_handle.to_be_bytes()));
        assert_eq!(parse_rsp_header(&rp_after_flush).2, TPM_RC_REFERENCE_H0);

        // 3. `tpm2_start_auth_session`: ContextLoad -> StartAuthSession(ECDH salt) -> FlushContext(null).
        let cl_rsp =
            tpm.execute(&build_tpm2_cmd(TPM_ST_NO_SESSIONS, TPM2_CC_CONTEXT_LOAD, &saved_null_context));
        assert_eq!(parse_rsp_header(&cl_rsp), (TPM_ST_NO_SESSIONS, 14, TPM_RC_SUCCESS));
        let reloaded_handle = u32::from_be_bytes(cl_rsp[10..14].try_into().unwrap());
        assert_eq!(reloaded_handle, 0x8000_0000);

        // Client generates ephemeral NIST P-256 keypair `(d_e, Q_e)` and computes ECDH salt.
        let d_e = hex_to_bytes32("7a1b2c3d4e5f60718293a4b5c6d7e8f90112233445566778899aabbccddeeff1");
        let (qe_x, qe_y) = p256_scalar_mul(&d_e, P256Jacobian::generator()).to_affine().unwrap();
        let (client_z_x, _) = p256_scalar_mul(&d_e, qs_point).to_affine().unwrap();
        let client_salt = kdfe_sha256(&client_z_x, b"SECRET", &qe_x, &qs_x, 256);

        let mut enc_salt = Vec::with_capacity(68);
        push_tpm2b(&mut enc_salt, &qe_x);
        push_tpm2b(&mut enc_salt, &qe_y);
        assert_eq!(enc_salt.len(), 68);

        let nonce_caller_init =
            hex_to_bytes32("0102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f20");
        let mut sas_body = Vec::new();
        sas_body.extend_from_slice(&reloaded_handle.to_be_bytes()); // tpmKey
        sas_body.extend_from_slice(&TPM_RH_NULL.to_be_bytes()); // bind
        push_tpm2b(&mut sas_body, &nonce_caller_init);
        push_tpm2b(&mut sas_body, &enc_salt);
        sas_body.push(TPM_SE_HMAC);
        sas_body.extend_from_slice(&TPM_ALG_AES.to_be_bytes());
        sas_body.extend_from_slice(&128u16.to_be_bytes());
        sas_body.extend_from_slice(&TPM_ALG_CFB.to_be_bytes());
        sas_body.extend_from_slice(&TPM_ALG_SHA256.to_be_bytes());

        let sas_rsp = tpm.execute(&build_tpm2_cmd(TPM_ST_NO_SESSIONS, TPM2_CC_START_AUTH_SESSION, &sas_body));
        assert_eq!(parse_rsp_header(&sas_rsp), (TPM_ST_NO_SESSIONS, 10 + 4 + 2 + 32, TPM_RC_SUCCESS));
        let sess_handle = u32::from_be_bytes(sas_rsp[10..14].try_into().unwrap());
        assert_eq!(sess_handle, 0x0200_0000);
        assert_eq!(u16::from_be_bytes([sas_rsp[14], sas_rsp[15]]), 32);
        let mut tpm_nonce: [u8; 32] = sas_rsp[16..48].try_into().unwrap();

        // Client derives `sessionKey = KDFa(SHA256, salt, "ATH", nonceTPM, nonceCaller, 256)`.
        let session_key = kdfa_sha256(&client_salt, b"ATH", &tpm_nonce, &nonce_caller_init, 256);

        // Flush reloaded null key immediately (exactly as Linux `tpm2_start_auth_session` does).
        let fc2 = tpm.execute(&build_tpm2_cmd(
            TPM_ST_NO_SESSIONS,
            TPM2_CC_FLUSH_CONTEXT,
            &reloaded_handle.to_be_bytes(),
        ));
        assert_eq!(parse_rsp_header(&fc2), (TPM_ST_NO_SESSIONS, 10, TPM_RC_SUCCESS));

        // 4. `TPM2_GetRandom(32)` with HMAC session + `TPM2_SA_ENCRYPT | TPM2_SA_CONTINUE_SESSION`!
        let our_nonce_1 = hex_to_bytes32("a1a2a3a4a5a6a7a8a9aaabacadaeafb0b1b2b3b4b5b6b7b8b9babbbcbdbebfc0");
        let attrs_1 = TPMA_SESSION_ENCRYPT | TPMA_SESSION_CONTINUESESSION;
        let gr_params = 32u16.to_be_bytes();
        let mut cp_h1 = Sha256::new();
        cp_h1.update(&TPM2_CC_GET_RANDOM.to_be_bytes());
        cp_h1.update(&gr_params);
        let cp_hash_1 = cp_h1.finalize();
        let req_hmac_1 = hmac_sha256_parts(&session_key, &[&cp_hash_1, &our_nonce_1, &tpm_nonce, &[attrs_1]]);

        let mut gr_body = Vec::new();
        let mut gr_auth = Vec::new();
        gr_auth.extend_from_slice(&sess_handle.to_be_bytes());
        push_tpm2b(&mut gr_auth, &our_nonce_1);
        gr_auth.push(attrs_1);
        push_tpm2b(&mut gr_auth, &req_hmac_1);
        gr_body.extend_from_slice(&(gr_auth.len() as u32).to_be_bytes());
        gr_body.extend_from_slice(&gr_auth);
        gr_body.extend_from_slice(&gr_params);

        let gr_rsp = tpm.execute(&build_tpm2_cmd(TPM_ST_SESSIONS, TPM2_CC_GET_RANDOM, &gr_body));
        assert_eq!(parse_rsp_header(&gr_rsp), (TPM_ST_SESSIONS, 10 + 4 + 34 + 69, TPM_RC_SUCCESS));

        // Simulate Linux `tpm_buf_check_hmac_response` step-for-step!
        let mut grr = TpmReader::new(&gr_rsp[TPM2_HEADER_SIZE..]);
        let gr_parm_len = grr.read_u32().unwrap() as usize;
        assert_eq!(gr_parm_len, 34);
        let mut gr_wire_parms = grr.read_bytes(gr_parm_len).unwrap().to_vec();
        let rsp_nonce_1: [u8; 32] = grr.read_tpm2b().unwrap().try_into().unwrap();
        let rsp_attrs_1 = grr.read_u8().unwrap();
        let rsp_hmac_1 = grr.read_tpm2b().unwrap();
        assert_eq!(grr.remaining(), 0);
        assert_eq!(rsp_attrs_1, attrs_1);
        assert_ne!(rsp_nonce_1, tpm_nonce);

        // Step A (Linux): verify HMAC over encrypted wire response parameters BEFORE decrypting!
        let mut rp_h1 = Sha256::new();
        rp_h1.update(&TPM_RC_SUCCESS.to_be_bytes());
        rp_h1.update(&TPM2_CC_GET_RANDOM.to_be_bytes());
        rp_h1.update(&gr_wire_parms);
        let rp_hash_1 = rp_h1.finalize();
        let exp_rsp_hmac_1 =
            hmac_sha256_parts(&session_key, &[&rp_hash_1, &rsp_nonce_1, &our_nonce_1, &[rsp_attrs_1]]);
        assert_eq!(rsp_hmac_1, exp_rsp_hmac_1, "Linux tpm_buf_check_hmac_response HMAC verification failed");

        // Step B (Linux): AES-128-CFB decrypt response `randomBytes` payload using `KDFa("CFB", nonceTPM_new, our_nonce)`.
        let cfb_mat = kdfa_sha256(&session_key, b"CFB", &rsp_nonce_1, &our_nonce_1, 256);
        let cfb_key: [u8; 16] = cfb_mat[0..16].try_into().unwrap();
        let cfb_iv: [u8; 16] = cfb_mat[16..32].try_into().unwrap();
        assert_eq!(u16::from_be_bytes([gr_wire_parms[0], gr_wire_parms[1]]), 32);
        let ciphertext_copy = gr_wire_parms[2..34].to_vec();
        aes128_cfb_decrypt(&cfb_key, cfb_iv, &mut gr_wire_parms[2..34]);
        assert_ne!(&gr_wire_parms[2..34], ciphertext_copy.as_slice());
        assert!(gr_wire_parms[2..34].iter().any(|&b| b != 0));
        tpm_nonce = rsp_nonce_1;

        // 5. `TPM2_PCR_Extend(PCR 7)` using the SAME continued HMAC session (and terminating it with continue=0)!
        let our_nonce_2 = hex_to_bytes32("c1c2c3c4c5c6c7c8c9cacbcccdcecfd0d1d2d3d4d5d6d7d8d9dadbdcdddedfe0");
        let attrs_2 = 0u8; // continueSession = 0 -> auto-flush after command!
        let pcr7: u32 = 7;
        let digest_to_extend = sha256(b"fedora-45-ima-measurement");
        let mut ext_params = Vec::new();
        ext_params.extend_from_slice(&1u32.to_be_bytes());
        ext_params.extend_from_slice(&TPM_ALG_SHA256.to_be_bytes());
        ext_params.extend_from_slice(&digest_to_extend);

        let mut cp_h2 = Sha256::new();
        cp_h2.update(&TPM2_CC_PCR_EXTEND.to_be_bytes());
        cp_h2.update(&pcr7.to_be_bytes()); // Name of PCR handle is handle itself (4B)
        cp_h2.update(&ext_params);
        let cp_hash_2 = cp_h2.finalize();
        let req_hmac_2 = hmac_sha256_parts(&session_key, &[&cp_hash_2, &our_nonce_2, &tpm_nonce, &[attrs_2]]);

        let mut ext_body = Vec::new();
        ext_body.extend_from_slice(&pcr7.to_be_bytes());
        let mut ext_auth = Vec::new();
        ext_auth.extend_from_slice(&sess_handle.to_be_bytes());
        push_tpm2b(&mut ext_auth, &our_nonce_2);
        ext_auth.push(attrs_2);
        push_tpm2b(&mut ext_auth, &req_hmac_2);
        ext_body.extend_from_slice(&(ext_auth.len() as u32).to_be_bytes());
        ext_body.extend_from_slice(&ext_auth);
        ext_body.extend_from_slice(&ext_params);

        let ext_rsp = tpm.execute(&build_tpm2_cmd(TPM_ST_SESSIONS, TPM2_CC_PCR_EXTEND, &ext_body));
        assert_eq!(parse_rsp_header(&ext_rsp), (TPM_ST_SESSIONS, 10 + 4 + 69, TPM_RC_SUCCESS));

        let mut er = TpmReader::new(&ext_rsp[TPM2_HEADER_SIZE..]);
        assert_eq!(er.read_u32().unwrap(), 0); // parameterSize = 0
        let rsp_nonce_2: [u8; 32] = er.read_tpm2b().unwrap().try_into().unwrap();
        let rsp_attrs_2 = er.read_u8().unwrap();
        let rsp_hmac_2 = er.read_tpm2b().unwrap();
        assert_eq!(rsp_attrs_2, attrs_2);
        let mut rp_h2 = Sha256::new();
        rp_h2.update(&TPM_RC_SUCCESS.to_be_bytes());
        rp_h2.update(&TPM2_CC_PCR_EXTEND.to_be_bytes());
        let exp_rsp_hmac_2 =
            hmac_sha256_parts(&session_key, &[&rp_h2.finalize(), &rsp_nonce_2, &our_nonce_2, &[rsp_attrs_2]]);
        assert_eq!(rsp_hmac_2, exp_rsp_hmac_2);

        // Verify PCR 7 was actually extended.
        let mut pcr7_read = Vec::new();
        pcr7_read.extend_from_slice(&1u32.to_be_bytes());
        pcr7_read.extend_from_slice(&TPM_ALG_SHA256.to_be_bytes());
        pcr7_read.push(3);
        pcr7_read.extend_from_slice(&[0x80, 0x00, 0x00]); // PCR 7
        let pcr7_rsp = tpm.execute(&build_tpm2_cmd(TPM_ST_NO_SESSIONS, TPM2_CC_PCR_READ, &pcr7_read));
        assert_eq!(parse_rsp_header(&pcr7_rsp).2, TPM_RC_SUCCESS);
        let mut exp_pcr7_in = [0u8; 64];
        exp_pcr7_in[32..64].copy_from_slice(&digest_to_extend);
        assert_eq!(&pcr7_rsp[30..62], &sha256(&exp_pcr7_in));

        // Session was auto-flushed because `continueSession == 0`: reusing it fails with `TPM_RC_REFERENCE_S0`.
        let reuse_rsp = tpm.execute(&build_tpm2_cmd(TPM_ST_SESSIONS, TPM2_CC_PCR_EXTEND, &ext_body));
        assert_eq!(parse_rsp_header(&reuse_rsp), (TPM_ST_NO_SESSIONS, 10, TPM_RC_REFERENCE_S0));

        // 6. Verify null_key_context is reloadable multiple times, rejects tampering, and invalidates on Startup(CLEAR).
        let cl_again =
            tpm.execute(&build_tpm2_cmd(TPM_ST_NO_SESSIONS, TPM2_CC_CONTEXT_LOAD, &saved_null_context));
        assert_eq!(parse_rsp_header(&cl_again), (TPM_ST_NO_SESSIONS, 14, TPM_RC_SUCCESS));

        let mut tampered_ctx = saved_null_context.clone();
        *tampered_ctx.last_mut().unwrap() ^= 0xFF;
        let bad_ctx_rsp =
            tpm.execute(&build_tpm2_cmd(TPM_ST_NO_SESSIONS, TPM2_CC_CONTEXT_LOAD, &tampered_ctx));
        assert_eq!(parse_rsp_header(&bad_ctx_rsp), (TPM_ST_NO_SESSIONS, 10, TPM_RC_INTEGRITY));

        // 7. Verify command parameter decryption (`TPMA_SESSION_DECRYPT`) on `TPM2_CreatePrimary(inSensitive)`
        // AND rejection of bad request HMAC.
        let reloaded_h2 = u32::from_be_bytes(cl_again[10..14].try_into().unwrap());
        let sas2 = tpm.execute(&build_tpm2_cmd(TPM_ST_NO_SESSIONS, TPM2_CC_START_AUTH_SESSION, &sas_body));
        assert_eq!(parse_rsp_header(&sas2).2, TPM_RC_SUCCESS);
        let sess2 = u32::from_be_bytes(sas2[10..14].try_into().unwrap());
        let tpm_nonce_s2: [u8; 32] = sas2[16..48].try_into().unwrap();
        let sess2_key = kdfa_sha256(&client_salt, b"ATH", &tpm_nonce_s2, &nonce_caller_init, 256);
        let _ = tpm.execute(&build_tpm2_cmd(
            TPM_ST_NO_SESSIONS,
            TPM2_CC_FLUSH_CONTEXT,
            &reloaded_h2.to_be_bytes(),
        ));

        // Encrypt `inSensitive` containing non-empty `userAuth = b"s3cr3t"` via `TPMA_SESSION_DECRYPT`.
        let nonce_dec = hex_to_bytes32("102030405060708090a0b0c0d0e0f001112131415161718191a1b1c1d1e1f102");
        let attrs_dec = TPMA_SESSION_DECRYPT | TPMA_SESSION_CONTINUESESSION;
        let mut sens_plain = Vec::new();
        push_tpm2b(&mut sens_plain, b"s3cr3t");
        push_tpm2b(&mut sens_plain, &[]);
        let mut sens_enc = sens_plain.clone();
        let dec_kdf = kdfa_sha256(&sess2_key, b"CFB", &nonce_dec, &tpm_nonce_s2, 256);
        aes128_cfb_encrypt(
            &dec_kdf[0..16].try_into().unwrap(),
            dec_kdf[16..32].try_into().unwrap(),
            &mut sens_enc,
        );
        let mut cp2_params = Vec::new();
        push_tpm2b(&mut cp2_params, &sens_enc);
        push_tpm2b(&mut cp2_params, &pub_template);
        push_tpm2b(&mut cp2_params, &[]);
        cp2_params.extend_from_slice(&0u32.to_be_bytes());

        // Compute `cpHash` over wire params (encrypted `inSensitive`, matching Linux `tpm_buf_fill_hmac_session`).
        let mut cp_h_dec = Sha256::new();
        cp_h_dec.update(&TPM2_CC_CREATE_PRIMARY.to_be_bytes());
        cp_h_dec.update(&TPM_RH_OWNER.to_be_bytes());
        cp_h_dec.update(&cp2_params);
        let hmac_dec =
            hmac_sha256_parts(&sess2_key, &[&cp_h_dec.finalize(), &nonce_dec, &tpm_nonce_s2, &[attrs_dec]]);

        // First test corrupted HMAC is rejected without advancing session state.
        let mut bad_hmac = hmac_dec;
        bad_hmac[0] ^= 1;
        let build_cp_dec = |hmac_val: &[u8]| {
            let mut b = Vec::new();
            b.extend_from_slice(&TPM_RH_OWNER.to_be_bytes());
            let mut a = Vec::new();
            a.extend_from_slice(&sess2.to_be_bytes());
            push_tpm2b(&mut a, &nonce_dec);
            a.push(attrs_dec);
            push_tpm2b(&mut a, hmac_val);
            b.extend_from_slice(&(a.len() as u32).to_be_bytes());
            b.extend_from_slice(&a);
            b.extend_from_slice(&cp2_params);
            build_tpm2_cmd(TPM_ST_SESSIONS, TPM2_CC_CREATE_PRIMARY, &b)
        };
        let bad_auth_rsp = tpm.execute(&build_cp_dec(&bad_hmac));
        assert_eq!(
            parse_rsp_header(&bad_auth_rsp),
            (TPM_ST_NO_SESSIONS, 10, TPM_RC_BAD_AUTH | TPM_RC_S | 0x100)
        );

        // Now send with valid HMAC -> succeeds and returns owner primary key with valid response HMAC.
        let ok_dec_rsp = tpm.execute(&build_cp_dec(&hmac_dec));
        assert_eq!(parse_rsp_header(&ok_dec_rsp).2, TPM_RC_SUCCESS);

        // 8. `TestParms` accepts ECC NIST P-256 and AES-128-CFB, and `Startup(CLEAR)` invalidates old null context.
        let mut ecc_tp = Vec::new();
        ecc_tp.extend_from_slice(&TPM_ALG_ECC.to_be_bytes());
        ecc_tp.extend_from_slice(&TPM_ALG_AES.to_be_bytes());
        ecc_tp.extend_from_slice(&128u16.to_be_bytes());
        ecc_tp.extend_from_slice(&TPM_ALG_CFB.to_be_bytes());
        ecc_tp.extend_from_slice(&TPM_ALG_NULL.to_be_bytes());
        ecc_tp.extend_from_slice(&TPM_ECC_NIST_P256.to_be_bytes());
        ecc_tp.extend_from_slice(&TPM_ALG_NULL.to_be_bytes());
        assert_eq!(
            parse_rsp_header(&tpm.execute(&build_tpm2_cmd(TPM_ST_NO_SESSIONS, TPM2_CC_TEST_PARMS, &ecc_tp))),
            (TPM_ST_NO_SESSIONS, 10, TPM_RC_SUCCESS)
        );

        let shut = build_tpm2_cmd(TPM_ST_NO_SESSIONS, TPM2_CC_SHUTDOWN, &TPM_SU_CLEAR.to_be_bytes());
        assert_eq!(parse_rsp_header(&tpm.execute(&shut)).2, TPM_RC_SUCCESS);
        assert_eq!(parse_rsp_header(&tpm.execute(&startup)).2, TPM_RC_SUCCESS);
        // Old null context must fail after Startup(CLEAR) because null_seed rotated.
        let old_ctx_rsp =
            tpm.execute(&build_tpm2_cmd(TPM_ST_NO_SESSIONS, TPM2_CC_CONTEXT_LOAD, &saved_null_context));
        assert_eq!(parse_rsp_header(&old_ctx_rsp), (TPM_ST_NO_SESSIONS, 10, TPM_RC_INTEGRITY));
    }

    #[test]
    fn tpm2_session_context_save_load_cap_handles_and_deterministic_primary() {
        let tpm = BuiltinTpm2Backend::new();
        let startup = build_tpm2_cmd(TPM_ST_NO_SESSIONS, TPM2_CC_STARTUP, &TPM_SU_CLEAR.to_be_bytes());
        assert_eq!(parse_rsp_header(&tpm.execute(&startup)).2, TPM_RC_SUCCESS);

        // Create two primary objects from the exact same template -> must yield identical public key & Name.
        let mut in_sens = Vec::new();
        push_tpm2b(&mut in_sens, &[]);
        push_tpm2b(&mut in_sens, &[]);
        let pub_template = build_linux_null_primary_public_template();
        let mut cp_body = Vec::new();
        cp_body.extend_from_slice(&TPM_RH_NULL.to_be_bytes());
        push_tpm2b(&mut cp_body, &in_sens);
        push_tpm2b(&mut cp_body, &pub_template);
        push_tpm2b(&mut cp_body, &[]);
        cp_body.extend_from_slice(&0u32.to_be_bytes());

        let cp1 = tpm.execute(&build_tpm2_cmd(TPM_ST_NO_SESSIONS, TPM2_CC_CREATE_PRIMARY, &cp_body));
        let cp2 = tpm.execute(&build_tpm2_cmd(TPM_ST_NO_SESSIONS, TPM2_CC_CREATE_PRIMARY, &cp_body));
        assert_eq!(parse_rsp_header(&cp1).2, TPM_RC_SUCCESS);
        assert_eq!(parse_rsp_header(&cp2).2, TPM_RC_SUCCESS);
        let h1 = u32::from_be_bytes(cp1[10..14].try_into().unwrap());
        let h2 = u32::from_be_bytes(cp2[10..14].try_into().unwrap());
        assert_eq!((h1, h2), (0x8000_0000, 0x8000_0001));
        assert_eq!(&cp1[14..], &cp2[14..], "primary key derivation must be deterministic within a boot");

        // Verify TPM_CAP_HANDLES lists both loaded transient handles.
        let mut cap_h = Vec::new();
        cap_h.extend_from_slice(&TPM_CAP_HANDLES.to_be_bytes());
        cap_h.extend_from_slice(&0x8000_0000u32.to_be_bytes());
        cap_h.extend_from_slice(&8u32.to_be_bytes());
        let ch_rsp = tpm.execute(&build_tpm2_cmd(TPM_ST_NO_SESSIONS, TPM2_CC_GET_CAPABILITY, &cap_h));
        assert_eq!(parse_rsp_header(&ch_rsp).2, TPM_RC_SUCCESS);
        assert_eq!(u32::from_be_bytes(ch_rsp[15..19].try_into().unwrap()), 2);
        assert_eq!(u32::from_be_bytes(ch_rsp[19..23].try_into().unwrap()), 0x8000_0000);
        assert_eq!(u32::from_be_bytes(ch_rsp[23..27].try_into().unwrap()), 0x8000_0001);

        // Off-curve point in StartAuthSession encryptedSalt is rejected with TPM_RC_ECC_POINT.
        let mut bad_salt = Vec::with_capacity(68);
        push_tpm2b(&mut bad_salt, &[0x11u8; 32]);
        push_tpm2b(&mut bad_salt, &[0x22u8; 32]);
        let nonce_c = [0x42u8; 32];
        let mut bad_sas = Vec::new();
        bad_sas.extend_from_slice(&h1.to_be_bytes());
        bad_sas.extend_from_slice(&TPM_RH_NULL.to_be_bytes());
        push_tpm2b(&mut bad_sas, &nonce_c);
        push_tpm2b(&mut bad_sas, &bad_salt);
        bad_sas.push(TPM_SE_HMAC);
        bad_sas.extend_from_slice(&TPM_ALG_NULL.to_be_bytes());
        bad_sas.extend_from_slice(&TPM_ALG_SHA256.to_be_bytes());
        let bad_sas_rsp =
            tpm.execute(&build_tpm2_cmd(TPM_ST_NO_SESSIONS, TPM2_CC_START_AUTH_SESSION, &bad_sas));
        assert_eq!(parse_rsp_header(&bad_sas_rsp), (TPM_ST_NO_SESSIONS, 10, TPM_RC_ECC_POINT));

        // Start unsalted unbound HMAC session, save its context (unloads it), reload it, and use it
        // alongside `TPM_RS_PW` in a 2-session `TPM2_PCR_Extend` command.
        let mut unsalted_sas = Vec::new();
        unsalted_sas.extend_from_slice(&TPM_RH_NULL.to_be_bytes());
        unsalted_sas.extend_from_slice(&TPM_RH_NULL.to_be_bytes());
        push_tpm2b(&mut unsalted_sas, &nonce_c);
        push_tpm2b(&mut unsalted_sas, &[]); // empty salt
        unsalted_sas.push(TPM_SE_HMAC);
        unsalted_sas.extend_from_slice(&TPM_ALG_NULL.to_be_bytes());
        unsalted_sas.extend_from_slice(&TPM_ALG_SHA256.to_be_bytes());
        let sas_rsp =
            tpm.execute(&build_tpm2_cmd(TPM_ST_NO_SESSIONS, TPM2_CC_START_AUTH_SESSION, &unsalted_sas));
        assert_eq!(parse_rsp_header(&sas_rsp).2, TPM_RC_SUCCESS);
        let sh = u32::from_be_bytes(sas_rsp[10..14].try_into().unwrap());
        let tpm_nonce: [u8; 32] = sas_rsp[16..48].try_into().unwrap();

        let saved_sess =
            tpm.execute(&build_tpm2_cmd(TPM_ST_NO_SESSIONS, TPM2_CC_CONTEXT_SAVE, &sh.to_be_bytes()));
        assert_eq!(parse_rsp_header(&saved_sess).2, TPM_RC_SUCCESS);
        let sess_ctx = &saved_sess[TPM2_HEADER_SIZE..];

        let loaded_sess = tpm.execute(&build_tpm2_cmd(TPM_ST_NO_SESSIONS, TPM2_CC_CONTEXT_LOAD, sess_ctx));
        assert_eq!(parse_rsp_header(&loaded_sess), (TPM_ST_NO_SESSIONS, 14, TPM_RC_SUCCESS));
        assert_eq!(u32::from_be_bytes(loaded_sess[10..14].try_into().unwrap()), sh);

        // 2-session PCR_Extend (PWAP + audit HMAC session) with unsalted session (key = empty).
        let pcr3: u32 = 3;
        let dig = sha256(b"dual-session");
        let mut ext_params = Vec::new();
        ext_params.extend_from_slice(&1u32.to_be_bytes());
        ext_params.extend_from_slice(&TPM_ALG_SHA256.to_be_bytes());
        ext_params.extend_from_slice(&dig);
        let mut cph = Sha256::new();
        cph.update(&TPM2_CC_PCR_EXTEND.to_be_bytes());
        cph.update(&pcr3.to_be_bytes());
        cph.update(&ext_params);
        let attrs = TPMA_SESSION_AUDIT | TPMA_SESSION_CONTINUESESSION;
        let hmac = hmac_sha256_parts(&[], &[&cph.finalize(), &nonce_c, &tpm_nonce, &[attrs]]);

        let mut auths = Vec::new();
        // Session 0: PWAP
        auths.extend_from_slice(&TPM_RS_PW.to_be_bytes());
        push_tpm2b(&mut auths, &[]);
        auths.push(TPMA_SESSION_CONTINUESESSION);
        push_tpm2b(&mut auths, &[]);
        // Session 1: reloaded HMAC session
        auths.extend_from_slice(&sh.to_be_bytes());
        push_tpm2b(&mut auths, &nonce_c);
        auths.push(attrs);
        push_tpm2b(&mut auths, &hmac);

        let mut body = Vec::new();
        body.extend_from_slice(&pcr3.to_be_bytes());
        body.extend_from_slice(&(auths.len() as u32).to_be_bytes());
        body.extend_from_slice(&auths);
        body.extend_from_slice(&ext_params);

        let rsp = tpm.execute(&build_tpm2_cmd(TPM_ST_SESSIONS, TPM2_CC_PCR_EXTEND, &body));
        assert_eq!(parse_rsp_header(&rsp), (TPM_ST_SESSIONS, 10 + 4 + 5 + 69, TPM_RC_SUCCESS));
    }
}
