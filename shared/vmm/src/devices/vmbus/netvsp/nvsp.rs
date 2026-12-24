// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! NVSP, the messages on the channel itself. Numbers and layouts follow OpenVMM's `netvsp_protocol`.

use super::{Broken, word};

pub(super) const V1: u32 = 0x0000_0002;
pub(super) const V2: u32 = 0x0003_0002;
pub(super) const V4: u32 = 0x0004_0000;
pub(super) const V5: u32 = 0x0005_0000;
pub(super) const V6: u32 = 0x0006_0000;
pub(super) const V6_1: u32 = 0x0006_0001;
const VERSIONS: [u32; 6] = [V1, V2, V4, V5, V6, V6_1];

pub(super) const INIT: u32 = 1;
pub(super) const INIT_COMPLETE: u32 = 2;
pub(super) const NDIS_VERSION: u32 = 100;
pub(super) const RECEIVE_BUFFER: u32 = 101;
pub(super) const RECEIVE_BUFFER_COMPLETE: u32 = 102;
pub(super) const REVOKE_RECEIVE_BUFFER: u32 = 103;
pub(super) const SEND_BUFFER: u32 = 104;
pub(super) const SEND_BUFFER_COMPLETE: u32 = 105;
pub(super) const REVOKE_SEND_BUFFER: u32 = 106;
pub(super) const RNDIS: u32 = 107;
pub(super) const RNDIS_COMPLETE: u32 = 108;
pub(super) const NDIS_CONFIG: u32 = 125;
pub(super) const SWITCH_DATA_PATH: u32 = 129;
pub(super) const OID_QUERY_EX: u32 = 131;
pub(super) const OID_QUERY_EX_COMPLETE: u32 = 132;
/// The answer has the same number.
pub(super) const SUBCHANNELS: u32 = 133;

pub(super) const STATUS_NONE: u32 = 0;
pub(super) const SUCCESS: u32 = 1;
pub(super) const FAILURE: u32 = 2;

/// Where an RNDIS message names no section of the send buffer.
pub(super) const NO_SECTION: u32 = 0xffff_ffff;
pub(super) const DATA: u32 = 0;
pub(super) const CONTROL: u32 = 1;

/// What a guest's packet asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Request {
    Init { version: u32 },
    NdisVersion { major: u32, minor: u32 },
    NdisConfig { longest_frame: u32, takes_joined: bool },
    ReceiveBuffer { gpadl: u32, id: u16 },
    RevokeReceiveBuffer,
    SendBuffer { gpadl: u32 },
    RevokeSendBuffer,
    Rndis { section: Option<u32>, section_len: u32 },
    KeepSyntheticPath,
    OidQueryEx,
    Subchannels,
}

pub(super) fn is_known(version: u32) -> bool {
    VERSIONS.contains(&version)
}

/// Reads a packet of a guest that has agreed on `version`.
pub(super) fn request(payload: &[u8], version: Option<u32>) -> Result<Request, Broken> {
    let field = |at| word(payload, at).ok_or(Broken("sent an NVSP message that is too short"));
    let since = |first: u32| version.is_some_and(|version| version >= first);
    Ok(match field(0)? {
        INIT if version.is_none() => Request::Init { version: field(4)? },
        NDIS_VERSION if since(V1) => Request::NdisVersion { major: field(4)?, minor: field(8)? },
        NDIS_CONFIG if since(V2) => {
            // Hyper-V calls it RSC over VMBus, and has it since this version.
            const TAKES_JOINED: u32 = 1 << 7;
            let takes = word(payload, 12).unwrap_or(0) & TAKES_JOINED != 0;
            Request::NdisConfig { longest_frame: field(4)?, takes_joined: takes && since(V6_1) }
        }
        RECEIVE_BUFFER if since(V1) => Request::ReceiveBuffer { gpadl: field(4)?, id: field(8)? as u16 },
        REVOKE_RECEIVE_BUFFER if since(V1) => Request::RevokeReceiveBuffer,
        SEND_BUFFER if since(V1) => Request::SendBuffer { gpadl: field(4)? },
        REVOKE_SEND_BUFFER if since(V1) => Request::RevokeSendBuffer,
        RNDIS if since(V1) => {
            let section = field(8)?;
            Request::Rndis { section: (section != NO_SECTION).then_some(section), section_len: field(12)? }
        }
        // The other path is a card that is passed through. There is none, so whichever it wants, it stays on this
        // one, and hears no more than that the message was read.
        SWITCH_DATA_PATH if since(V4) => Request::KeepSyntheticPath,
        OID_QUERY_EX if since(V5) => Request::OidQueryEx,
        SUBCHANNELS if since(V5) => Request::Subchannels,
        _ => return Err(Broken("sent an NVSP message that has no place here")),
    })
}

/// A message of `kind`, as long as they all are with this version.
pub(super) fn message(version: Option<u32>, kind: u32, fields: &[u32]) -> Vec<u8> {
    let len = if version >= Some(V6_1) { 40 } else { 28 };
    let mut message: Vec<u8> = [kind].iter().chain(fields).flat_map(|field| field.to_le_bytes()).collect();
    debug_assert!(message.len() <= len);
    message.resize(len, 0);
    message
}
