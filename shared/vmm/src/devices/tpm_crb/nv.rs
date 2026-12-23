// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! NV indexes of the built-in TPM: small pieces of data a guest leaves in it under a number.
//!
//! They are only there with a file to keep them in, see `kept`. An index is plain data that its own password,
//! the owner or the platform opens. What this TPM can't enforce is refused when the index is defined, rather
//! than taken and not done: policies, locks, counters, and a password that needs the lockout against guessing.

use std::collections::BTreeMap;

use super::builtin::BuiltinTpm2State;
use super::crypto::{constant_time_eq, sha256};
use super::proto::*;
use super::storage::{CommandMeta, TPMA_CC_CHANDLES_SHIFT, TPMA_CC_NV, TpmReader, push_tpm2b};

const PP_WRITE: u32 = 1 << 0;
const OWNER_WRITE: u32 = 1 << 1;
const AUTH_WRITE: u32 = 1 << 2;
const PP_READ: u32 = 1 << 16;
const OWNER_READ: u32 = 1 << 17;
const AUTH_READ: u32 = 1 << 18;
/// Wrong passwords for this index don't count towards a lockout.
const NO_DA: u32 = 1 << 25;
const WRITTEN: u32 = 1 << 29;
const PLATFORM_CREATE: u32 = 1 << 30;
const READERS: u32 = PP_READ | OWNER_READ | AUTH_READ;
const WRITERS: u32 = PP_WRITE | OWNER_WRITE | AUTH_WRITE;

pub(super) const MAX_INDEX: usize = 2048;
/// What one command can carry, with room for the rest of it.
pub(super) const MAX_BUFFER: usize = 1024;
/// Together with [`MAX_INDEXES`] this fits into the file, see the test.
pub(super) const MAX_DATA: usize = 16 << 10;
pub(super) const MAX_INDEXES: usize = 64;

/// Sorted by their numbers, as `GetCapability` lists them.
pub(super) const COMMANDS: &[u32] = &[
    TPM2_CC_NV_UNDEFINE_SPACE | TPMA_CC_NV | 2 << TPMA_CC_CHANDLES_SHIFT,
    TPM2_CC_NV_DEFINE_SPACE | TPMA_CC_NV | 1 << TPMA_CC_CHANDLES_SHIFT,
    TPM2_CC_NV_WRITE | TPMA_CC_NV | 2 << TPMA_CC_CHANDLES_SHIFT,
    TPM2_CC_NV_READ | 2 << TPMA_CC_CHANDLES_SHIFT,
    TPM2_CC_NV_READ_PUBLIC | 1 << TPMA_CC_CHANDLES_SHIFT,
];

#[derive(Clone, PartialEq)]
pub(super) struct NvIndex {
    pub(super) attributes: u32,
    pub(super) auth: Vec<u8>,
    pub(super) data: Vec<u8>,
}

impl NvIndex {
    fn public_area(&self, handle: u32) -> Vec<u8> {
        let mut out = handle.to_be_bytes().to_vec();
        out.extend_from_slice(&TPM_ALG_SHA256.to_be_bytes());
        out.extend_from_slice(&self.attributes.to_be_bytes());
        push_tpm2b(&mut out, &[]); // No policy.
        out.extend_from_slice(&(self.data.len() as u16).to_be_bytes());
        out
    }

    fn name(&self, handle: u32) -> Vec<u8> {
        let mut out = TPM_ALG_SHA256.to_be_bytes().to_vec();
        out.extend_from_slice(&sha256(&self.public_area(handle)));
        out
    }

    /// Whether this TPM has such an index. It holds for one in the state file too, which somebody may have made
    /// by hand.
    pub(super) fn check(&self) -> Result<(), u32> {
        let attributes = self.attributes & !WRITTEN;
        if self.auth.len() > TPM_SHA256_DIGEST_SIZE {
            return Err(parameter(TPM_RC_SIZE, 1));
        }
        if self.data.len() > MAX_INDEX {
            return Err(parameter(TPM_RC_SIZE, 2));
        }
        let known = attributes & !(READERS | WRITERS | NO_DA | PLATFORM_CREATE) == 0;
        let of_use = attributes & READERS != 0 && attributes & WRITERS != 0;
        let guessable = !self.auth.is_empty() && attributes & NO_DA == 0;
        if known && of_use && !guessable { Ok(()) } else { Err(parameter(TPM_RC_ATTRIBUTES, 2)) }
    }
}

/// Whether one more index with `size` bytes of data fits.
pub(super) fn has_room(nv: &BTreeMap<u32, NvIndex>, size: usize) -> bool {
    let used: usize = nv.values().map(|index| index.data.len()).sum();
    nv.len() < MAX_INDEXES && used + size <= MAX_DATA
}

/// Zeros at the end of a password don't count.
fn without_zeros(auth: &[u8]) -> &[u8] {
    let end = auth.iter().rposition(|&byte| byte != 0).map_or(0, |last| last + 1);
    &auth[..end]
}

pub(super) fn command_meta(cc: u32) -> Option<CommandMeta> {
    let (c_handles, auth_handles, decrypt, encrypt) = match cc {
        TPM2_CC_NV_DEFINE_SPACE => (1, 1, true, false),
        TPM2_CC_NV_UNDEFINE_SPACE => (2, 1, false, false),
        TPM2_CC_NV_WRITE => (2, 1, true, false),
        TPM2_CC_NV_READ => (2, 1, false, true),
        TPM2_CC_NV_READ_PUBLIC => (1, 0, false, true),
        _ => return None,
    };
    Some(CommandMeta {
        c_handles,
        r_handle: false,
        auth_handles,
        can_decrypt_first_param: decrypt,
        can_encrypt_first_rsp_param: encrypt,
    })
}

const fn parameter(rc: u32, number: u32) -> u32 {
    rc | TPM_RC_P | number << 8
}

const fn handle(rc: u32, number: u32) -> u32 {
    rc | number << 8
}

impl BuiltinTpm2State {
    fn nv_index(&self, handle: u32) -> Option<&NvIndex> {
        self.keeper.as_ref()?.kept.nv.get(&handle)
    }

    pub(super) fn nv_handles(&self) -> Vec<u32> {
        self.keeper.iter().flat_map(|keeper| keeper.kept.nv.keys().copied()).collect()
    }

    pub(super) fn nv_name(&self, handle: u32) -> Option<Vec<u8>> {
        self.nv_index(handle).map(|index| index.name(handle))
    }

    pub(super) fn nv_auth(&self, handle: u32) -> Option<&[u8]> {
        self.nv_index(handle).map(|index| index.auth.as_slice())
    }

    pub(super) fn password_fits(&self, handle: u32, given: &[u8]) -> bool {
        match self.nv_auth(handle) {
            Some(auth) => constant_time_eq(without_zeros(given), auth),
            None => constant_time_eq(given, &self.entity_auth_value(handle)),
        }
    }

    pub(super) fn nv_command(
        &mut self,
        cc: u32,
        handles: &[u32],
        params: &[u8],
    ) -> Result<(Option<u32>, Vec<u8>), u32> {
        let mut r = TpmReader::new(params);
        let out = match cc {
            TPM2_CC_NV_DEFINE_SPACE => self.nv_define(handles[0], &mut r)?,
            // Before anything is changed, as in the others.
            TPM2_CC_NV_UNDEFINE_SPACE if !params.is_empty() => return Err(TPM_RC_SIZE),
            TPM2_CC_NV_UNDEFINE_SPACE => self.nv_undefine(handles[0], handles[1])?,
            TPM2_CC_NV_WRITE => self.nv_write(handles[0], handles[1], &mut r)?,
            TPM2_CC_NV_READ => self.nv_read(handles[0], handles[1], &mut r)?,
            _ => {
                let index = self.nv_index(handles[0]).ok_or(handle(TPM_RC_HANDLE, 1))?;
                let mut out = Vec::new();
                push_tpm2b(&mut out, &index.public_area(handles[0]));
                push_tpm2b(&mut out, &index.name(handles[0]));
                out
            }
        };
        if r.remaining() != 0 { Err(TPM_RC_SIZE) } else { Ok((None, out)) }
    }

    fn nv_define(&mut self, by: u32, r: &mut TpmReader<'_>) -> Result<Vec<u8>, u32> {
        let auth = without_zeros(r.read_tpm2b()?).to_vec();
        let mut public = TpmReader::new(r.read_tpm2b()?);
        let number = public.read_u32()?;
        let name_alg = public.read_u16()?;
        let attributes = public.read_u32()?;
        let policy = public.read_tpm2b()?;
        let size = usize::from(public.read_u16()?);
        if public.remaining() != 0 || r.remaining() != 0 {
            return Err(parameter(TPM_RC_SIZE, 2));
        }
        if number >> 24 != TPM_HT_NV_INDEX {
            return Err(parameter(TPM_RC_HANDLE, 2));
        }
        if name_alg != TPM_ALG_SHA256 {
            return Err(parameter(TPM_RC_HASH, 2));
        }
        if !policy.is_empty() {
            return Err(parameter(TPM_RC_SIZE, 2));
        }
        if attributes & WRITTEN != 0 {
            return Err(parameter(TPM_RC_ATTRIBUTES, 2));
        }
        // What was never written reads as ones, as in flash.
        let index = NvIndex { attributes, auth, data: vec![0xff; size] };
        index.check()?;
        // Whoever makes it has to be able to remove it.
        let creator = if attributes & PLATFORM_CREATE != 0 { TPM_RH_PLATFORM } else { TPM_RH_OWNER };
        if by != creator {
            return Err(handle(TPM_RC_ATTRIBUTES, 1));
        }
        let nv = &mut self.keeper.as_mut().ok_or(TPM_RC_COMMAND_CODE)?.kept.nv;
        if nv.contains_key(&number) {
            return Err(TPM_RC_NV_DEFINED);
        }
        if !has_room(nv, size) {
            return Err(TPM_RC_NV_SPACE);
        }
        nv.insert(number, index);
        Ok(Vec::new())
    }

    fn nv_undefine(&mut self, by: u32, number: u32) -> Result<Vec<u8>, u32> {
        let nv = &mut self.keeper.as_mut().ok_or(TPM_RC_COMMAND_CODE)?.kept.nv;
        let index = nv.get(&number).ok_or(handle(TPM_RC_HANDLE, 2))?;
        // The platform may remove the owner's, but not the other way round.
        if by != TPM_RH_PLATFORM && (by != TPM_RH_OWNER || index.attributes & PLATFORM_CREATE != 0) {
            return Err(TPM_RC_NV_AUTHORIZATION);
        }
        nv.remove(&number);
        Ok(Vec::new())
    }

    /// The index, if `by`, whose password was right, may do what one of the `rights` is needed for.
    fn nv_for(&mut self, by: u32, number: u32, rights: u32) -> Result<&mut NvIndex, u32> {
        let nv = &mut self.keeper.as_mut().ok_or(TPM_RC_COMMAND_CODE)?.kept.nv;
        let index = nv.get_mut(&number).ok_or(handle(TPM_RC_HANDLE, 2))?;
        let right = match by {
            TPM_RH_OWNER => rights & (OWNER_READ | OWNER_WRITE),
            TPM_RH_PLATFORM => rights & (PP_READ | PP_WRITE),
            _ if by == number => rights & (AUTH_READ | AUTH_WRITE),
            _ => 0,
        };
        if index.attributes & right == 0 { Err(TPM_RC_NV_AUTHORIZATION) } else { Ok(index) }
    }

    fn nv_write(&mut self, by: u32, number: u32, r: &mut TpmReader<'_>) -> Result<Vec<u8>, u32> {
        let data = r.read_tpm2b()?;
        let offset = usize::from(r.read_u16()?);
        let index = self.nv_for(by, number, WRITERS)?;
        if data.len() > MAX_BUFFER || r.remaining() != 0 {
            return Err(parameter(TPM_RC_SIZE, 1));
        }
        index.data.get_mut(offset..offset + data.len()).ok_or(TPM_RC_NV_RANGE)?.copy_from_slice(data);
        index.attributes |= WRITTEN;
        Ok(Vec::new())
    }

    fn nv_read(&mut self, by: u32, number: u32, r: &mut TpmReader<'_>) -> Result<Vec<u8>, u32> {
        let (size, offset) = (usize::from(r.read_u16()?), usize::from(r.read_u16()?));
        let index = self.nv_for(by, number, READERS)?;
        if index.attributes & WRITTEN == 0 {
            return Err(TPM_RC_NV_UNINITIALIZED);
        }
        if size > MAX_BUFFER {
            return Err(parameter(TPM_RC_VALUE, 1));
        }
        let mut out = Vec::new();
        push_tpm2b(&mut out, index.data.get(offset..offset + size).ok_or(TPM_RC_NV_RANGE)?);
        Ok(out)
    }
}
