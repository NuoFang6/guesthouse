// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! PKCS #7 signatures of changes to the firmware's variables, checked with Windows' own cryptography. What is
//! checked comes from the guest.
//!
//! Only the keys of the machine count here, and none that Windows trusts. A certificate's dates don't count
//! either, as the UEFI specification has it: a firmware can't know the time.

use std::ptr::{null, null_mut};

use windows_sys::Win32::Security::Cryptography::{
    CERT_CONTEXT, CERT_FIND_SUBJECT_NAME, CERT_INFO, CERT_QUERY_ENCODING_TYPE, CERT_STORE_PROV_MSG,
    CMSG_CTRL_VERIFY_SIGNATURE, CMSG_DETACHED_FLAG, CMSG_SIGNER_CERT_INFO_PARAM, CMSG_SIGNER_COUNT_PARAM,
    CMSG_SIGNER_HASH_ALGORITHM_PARAM, CRYPT_ALGORITHM_IDENTIFIER, CRYPT_VERIFY_CERT_SIGN_ISSUER_CERT,
    CRYPT_VERIFY_CERT_SIGN_SUBJECT_CERT, CertCloseStore, CertCompareCertificate,
    CertCreateCertificateContext, CertFindCertificateInStore, CertFindExtension, CertFreeCertificateContext,
    CertGetSubjectCertificateFromStore, CertOpenStore, CryptMsgClose, CryptMsgControl, CryptMsgGetParam,
    CryptMsgOpenToDecode, CryptMsgUpdate, CryptVerifyCertificateSignatureEx, HCERTSTORE, PKCS_7_ASN_ENCODING,
    X509_ASN_ENCODING,
};

const ENCODING: CERT_QUERY_ENCODING_TYPE = X509_ASN_ENCODING | PKCS_7_ASN_ENCODING;
/// SHA-256, SHA-384 and SHA-512, the only ones the firmware takes too.
const HASHES: [&[u8]; 3] = [b"2.16.840.1.101.3.4.2.1", b"2.16.840.1.101.3.4.2.2", b"2.16.840.1.101.3.4.2.3"];
/// `id-ce-basicConstraints`, which says whether a certificate may sign others.
const BASIC_CONSTRAINTS: &[u8] = b"2.5.29.19\0";
/// The object identifier of PKCS #7 signed data, in DER.
const SIGNED_DATA: [u8; 11] = [0x06, 0x09, 0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x07, 0x02];
/// What names the signed content where it isn't part of the signature: a sequence with the identifier of PKCS #7 data
/// and nothing after that.
const DETACHED: [u8; 13] = [0x30, 0x0b, 0x06, 0x09, 0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x07, 0x01];
/// More certificates between a signer and a key are not followed.
const MOST_ISSUERS: usize = 8;

struct Message(*mut core::ffi::c_void);

impl Drop for Message {
    fn drop(&mut self) {
        // SAFETY: opened in `Message::read`, and closed once.
        unsafe { CryptMsgClose(self.0) };
    }
}

struct Certificates(HCERTSTORE);

impl Drop for Certificates {
    fn drop(&mut self) {
        // SAFETY: opened in `Message::certificates`, and closed once. Contexts out of it keep what they need.
        unsafe { CertCloseStore(self.0, 0) };
    }
}

struct Certificate(*const CERT_CONTEXT);

impl Drop for Certificate {
    fn drop(&mut self) {
        // SAFETY: each one holds a reference of its own.
        unsafe { CertFreeCertificateContext(self.0) };
    }
}

/// An element of DER around `content`.
fn der(tag: u8, content: &[u8]) -> Vec<u8> {
    let length = (content.len() as u32).to_be_bytes();
    let used = &length[length.iter().position(|&byte| byte != 0).unwrap_or(3)..];
    let mut all = vec![tag];
    if content.len() >= 0x80 {
        all.push(0x80 | used.len() as u8);
    }
    all.extend(used);
    all.extend(content);
    all
}

/// The tag and the content of the element of DER at the beginning, and what is behind it.
fn element(bytes: &[u8]) -> Option<(u8, &[u8], &[u8])> {
    let (length, rest) = match *bytes.get(1..)? {
        [length @ ..=0x7f, ref rest @ ..] => (usize::from(length), rest),
        [0x81, length, ref rest @ ..] => (usize::from(length), rest),
        [0x82, high, low, ref rest @ ..] => (usize::from(u16::from_be_bytes([high, low])), rest),
        _ => return None,
    };
    let (content, rest) = rest.split_at_checked(length)?;
    Some((bytes[0], content, rest))
}

/// Whether the signed data in `sequence` has none of the content with it, as the specification wants it. Windows would
/// take that first and what it is given behind it, so a signature could be moved to other content that ends the
/// same.
fn is_detached(sequence: &[u8]) -> Option<bool> {
    let (0x02, _version, rest) = element(sequence)? else { return None };
    let (0x31, _hashes, rest) = element(rest)? else { return None };
    Some(rest.starts_with(&DETACHED))
}

impl Message {
    fn read(signature: &[u8], content: &[u8]) -> Option<Self> {
        // The specification has the signed data without the name of its kind around it. Windows wants that, and
        // some tools write it.
        let (0x30, inner, _) = element(signature)? else { return None };
        let (whole, sequence) = match inner.strip_prefix(&SIGNED_DATA) {
            Some(rest) => {
                let (0xa0, data, _) = element(rest)? else { return None };
                let (0x30, sequence, _) = element(data)? else { return None };
                (signature.to_vec(), sequence)
            }
            None => (der(0x30, &[&SIGNED_DATA[..], &der(0xa0, signature)].concat()), inner),
        };
        is_detached(sequence)?.then_some(())?;
        // SAFETY: no provider, no recipient and no stream, all of which may be null.
        let raw = unsafe { CryptMsgOpenToDecode(ENCODING, CMSG_DETACHED_FLAG, 0, 0, null_mut(), null_mut()) };
        let message = (!raw.is_null()).then_some(Self(raw))?;
        for part in [whole.as_slice(), content] {
            let length = u32::try_from(part.len()).ok()?;
            // SAFETY: the message is open, and `part` has `length` bytes. Each part is given at once and whole.
            (unsafe { CryptMsgUpdate(message.0, part.as_ptr(), length, 1) } != 0).then_some(())?;
        }
        Some(message)
    }

    /// A parameter of the only signer, or of the message, in memory that is aligned for any structure.
    fn parameter(&self, kind: u32) -> Option<Vec<u64>> {
        let mut size = 0;
        // SAFETY: asks only for the size.
        (unsafe { CryptMsgGetParam(self.0, kind, 0, null_mut(), &mut size) } != 0).then_some(())?;
        // Never empty, so that reading a structure out of it is refused by its size and not by luck.
        let mut value = vec![0u64; (size as usize).div_ceil(8) + 1];
        // SAFETY: `value` has at least `size` bytes.
        let read = unsafe { CryptMsgGetParam(self.0, kind, 0, value.as_mut_ptr().cast(), &mut size) };
        (read != 0).then_some(value)
    }

    fn has_one_signer(&self) -> bool {
        self.parameter(CMSG_SIGNER_COUNT_PARAM).is_some_and(|count| count[0] as u32 == 1)
    }

    fn has_a_good_hash(&self) -> bool {
        let Some(value) = self.parameter(CMSG_SIGNER_HASH_ALGORITHM_PARAM) else { return false };
        if size_of_val(value.as_slice()) < size_of::<CRYPT_ALGORITHM_IDENTIFIER>() {
            return false;
        }
        // SAFETY: Windows has written this structure there, and its pointers are into the same memory, which
        // `value` keeps. The name ends with a zero byte.
        let name = unsafe {
            let algorithm = &*value.as_ptr().cast::<CRYPT_ALGORITHM_IDENTIFIER>();
            (!algorithm.pszObjId.is_null()).then(|| std::ffi::CStr::from_ptr(algorithm.pszObjId.cast()))
        };
        name.is_some_and(|name| HASHES.contains(&name.to_bytes()))
    }

    /// The certificates that came with the signature.
    fn certificates(&self) -> Option<Certificates> {
        // SAFETY: the provider takes an open message as its parameter, and copies what it needs of it.
        let store = unsafe { CertOpenStore(CERT_STORE_PROV_MSG, ENCODING, 0, 0, self.0) };
        (!store.is_null()).then_some(Certificates(store))
    }

    /// The signer's certificate, out of the message or because it is `key` itself.
    fn signer(&self, certificates: &Certificates, key: &Certificate) -> Option<Certificate> {
        let info = self.parameter(CMSG_SIGNER_CERT_INFO_PARAM)?;
        let info: *const CERT_INFO = info.as_ptr().cast();
        // SAFETY: Windows has written the signer's issuer and serial number into that structure, and the rest of
        // it is not looked at. It lives until the end of this function.
        let found = unsafe { CertGetSubjectCertificateFromStore(certificates.0, ENCODING, info) };
        if !found.is_null() {
            return Some(Certificate(found));
        }
        // SAFETY: both structures are whole, the second as part of a context.
        let is_key = unsafe { CertCompareCertificate(ENCODING, info, (*key.0).pCertInfo) } != 0;
        is_key.then(|| key.again())
    }

    fn is_signed_by(&self, signer: &Certificate) -> bool {
        // SAFETY: the parameter of this check is the certificate's `CERT_INFO`, which its context keeps.
        unsafe { CryptMsgControl(self.0, 0, CMSG_CTRL_VERIFY_SIGNATURE, (*signer.0).pCertInfo.cast()) != 0 }
    }
}

impl Certificate {
    fn read(der: &[u8]) -> Option<Self> {
        let length = u32::try_from(der.len()).ok()?;
        // SAFETY: `der` has `length` bytes, which are copied.
        let context = unsafe { CertCreateCertificateContext(ENCODING, der.as_ptr(), length) };
        (!context.is_null()).then_some(Self(context))
    }

    fn again(&self) -> Self {
        // SAFETY: a live context. The result is the same one with one more reference.
        Self(unsafe { windows_sys::Win32::Security::Cryptography::CertDuplicateCertificateContext(self.0) })
    }

    fn der(&self) -> &[u8] {
        // SAFETY: the context keeps its encoded certificate as long as it lives.
        unsafe { std::slice::from_raw_parts((*self.0).pbCertEncoded, (*self.0).cbCertEncoded as usize) }
    }

    fn may_sign_others(&self) -> bool {
        // SAFETY: the context keeps its extensions, and the result is one of them or null.
        let value = unsafe {
            let info = &*(*self.0).pCertInfo;
            let found = CertFindExtension(BASIC_CONSTRAINTS.as_ptr(), info.cExtension, info.rgExtension);
            if found.is_null() || (*found).Value.pbData.is_null() {
                return false;
            }
            std::slice::from_raw_parts((*found).Value.pbData, (*found).Value.cbData as usize)
        };
        // A sequence that begins with the boolean "true".
        matches!(value, [0x30, _, 0x01, 0x01, 0xff, ..])
    }

    /// Whether this certificate signed `subject`, and may.
    fn signed(&self, subject: &Self) -> bool {
        // SAFETY: both contexts are live, and the two kinds say that both pointers are to contexts.
        let good = unsafe {
            CryptVerifyCertificateSignatureEx(
                0,
                ENCODING,
                CRYPT_VERIFY_CERT_SIGN_SUBJECT_CERT,
                subject.0.cast(),
                CRYPT_VERIFY_CERT_SIGN_ISSUER_CERT,
                self.0.cast(),
                0,
                null_mut(),
            )
        };
        good != 0 && self.may_sign_others()
    }

    /// Who signed this one, out of the message.
    fn issuer(&self, certificates: &Certificates) -> Option<Self> {
        let mut last = null();
        loop {
            // SAFETY: the name is the live context's. The last result is given back here, which frees it.
            let found = unsafe {
                let name = &raw const (*(*self.0).pCertInfo).Issuer;
                CertFindCertificateInStore(
                    certificates.0,
                    ENCODING,
                    0,
                    CERT_FIND_SUBJECT_NAME,
                    name.cast(),
                    last,
                )
            };
            if found.is_null() {
                return None;
            }
            let candidate = Self(found);
            if candidate.der() != self.der() && candidate.signed(self) {
                return Some(candidate);
            }
            last = candidate.0;
            std::mem::forget(candidate);
        }
    }
}

/// Whether `signature` is one of `content` by the holder of the certificate `key`, or with `issued` also by the
/// holder of one that `key` signed, directly or through others that came with the signature.
pub fn is_signed_by(signature: &[u8], content: &[u8], key: &[u8], issued: bool) -> bool {
    let check = || {
        let key = Certificate::read(key)?;
        let message = Message::read(signature, content)?;
        (message.has_one_signer() && message.has_a_good_hash()).then_some(())?;
        let certificates = message.certificates()?;
        let mut holder = message.signer(&certificates, &key)?;
        message.is_signed_by(&holder).then_some(())?;
        for _ in 0..=MOST_ISSUERS {
            if holder.der() == key.der() {
                return Some(());
            }
            if !issued {
                return None;
            }
            if key.signed(&holder) {
                return Some(());
            }
            holder = holder.issuer(&certificates)?;
        }
        None
    };
    check().is_some()
}

#[cfg(test)]
mod tests;
