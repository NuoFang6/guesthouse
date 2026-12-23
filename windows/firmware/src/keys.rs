// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! The four variables of Secure Boot: whose key may change the others, and what may start and what not.

use super::{
    BOOT_SERVICE, GLOBAL, Guid, NON_VOLATILE, RUNTIME, SECURITY_DATABASE, Store, TIME_BASED_AUTHENTICATED,
    Time, Variable, guid, number, take,
};

/// `EFI_CERT_X509_GUID`, a5c059a1-94e4-4aa7-87b5-ab155c2bf072.
pub const CERTIFICATE: Guid =
    guid(0xa5c0_59a1, 0x94e4, 0x4aa7, [0x87, 0xb5, 0xab, 0x15, 0x5c, 0x2b, 0xf0, 0x72]);
/// `EFI_CERT_SHA256_GUID`, c1c41626-504c-4092-aca9-41f936934328.
pub const SHA256: Guid = guid(0xc1c4_1626, 0x504c, 0x4092, [0xac, 0xa9, 0x41, 0xf9, 0x36, 0x93, 0x43, 0x28]);
/// `EFI_CERT_RSA2048_GUID`, 3c5766e8-269c-4e34-aa14-ed776e85b3b6.
const RSA2048: Guid = guid(0x3c57_66e8, 0x269c, 0x4e34, [0xaa, 0x14, 0xed, 0x77, 0x6e, 0x85, 0xb3, 0xb6]);
/// `EFI_CERT_X509_SHA256_GUID`, 3bd2a492-96c0-4079-b420-fcf98ef103ed.
const CERTIFICATE_SHA256: Guid =
    guid(0x3bd2_a492, 0x96c0, 0x4079, [0xb4, 0x20, 0xfc, 0xf9, 0x8e, 0xf1, 0x03, 0xed]);
/// `EFI_CERT_TYPE_PKCS7_GUID`, 4aafd29d-68df-49ee-8aa9-347d375665a7.
const SIGNED: Guid = guid(0x4aaf_d29d, 0x68df, 0x49ee, [0x8a, 0xa9, 0x34, 0x7d, 0x37, 0x56, 0x65, 0xa7]);
/// The owner Microsoft asks to have beside its certificates.
pub const MICROSOFT: Guid =
    guid(0x77fa_9abd, 0x0359, 0x4d32, [0xbd, 0x60, 0x28, 0xf4, 0xe7, 0x8f, 0x78, 0x4b]);
/// Ours, drawn once: 32d2ca51-0bbf-4759-8e5c-39c560359687.
pub const GUESTHOUSE: Guid =
    guid(0x32d2_ca51, 0x0bbf, 0x4759, [0x8e, 0x5c, 0x39, 0xc5, 0x60, 0x35, 0x96, 0x87]);

/// A list's kind, its size, the size of its header and of each entry. An entry starts with its owner.
const LIST_HEADER: usize = 28;
const OWNER: usize = size_of::<Guid>();
/// A `WIN_CERTIFICATE_UEFI_GUID` up to its data: a length, a revision, a kind and a GUID.
const SIGNATURE_HEADER: usize = 24;
/// Revision 2.0 and `WIN_CERT_TYPE_EFI_GUID`.
const SIGNATURE_KIND: [u8; 4] = [0x00, 0x02, 0xf1, 0x0e];

/// The entries of one list.
pub struct List {
    pub kind: Guid,
    /// Each one's owner and what it is.
    pub entries: Vec<(Guid, Vec<u8>)>,
}

/// What a machine's Secure Boot starts with. Certificates are X.509 ones in DER.
pub struct Keys {
    /// Has the last word on the others.
    pub platform: Vec<u8>,
    /// May change what may start and what not.
    pub exchange: Vec<Vec<u8>>,
    /// What is signed by one of these may start.
    pub allowed: Vec<Vec<u8>>,
    /// What may not start even so, as Microsoft publishes it: its `dbx_x64.efiauth2`.
    pub revoked: Option<Vec<u8>>,
}

/// Whether `der` is one certificate from its first byte to its last, as far as its outermost length says.
fn is_certificate(der: &[u8]) -> bool {
    matches!(der, [0x30, 0x82, high, low, rest @ ..] if usize::from(u16::from_be_bytes([*high, *low])) == rest.len())
}

/// A list for each certificate, as they differ in size.
fn certificate_lists(owner: Guid, certificates: &[Vec<u8>]) -> Result<Vec<u8>, String> {
    let mut lists = Vec::new();
    for der in certificates {
        if !is_certificate(der) {
            return Err("a certificate has to be X.509 in DER".into());
        }
        let entry = (OWNER + der.len()) as u32;
        lists.extend(CERTIFICATE);
        lists.extend([LIST_HEADER as u32 + entry, 0, entry].iter().flat_map(|size| size.to_le_bytes()));
        lists.extend(owner);
        lists.extend(der);
    }
    Ok(lists)
}

/// Take a variable of keys apart.
pub fn lists(mut data: &[u8]) -> Result<Vec<List>, String> {
    let mut all = Vec::new();
    while !data.is_empty() {
        let (list, rest) = first_list(data).ok_or("a list of keys is damaged")?;
        all.push(list);
        data = rest;
    }
    Ok(all)
}

fn first_list(data: &[u8]) -> Option<(List, &[u8])> {
    let kind = take(data, 0)?;
    let [size, header, entry] = [16, 20, 24].map(|at| number(data, at));
    let (list, rest) = data.split_at_checked(size?)?;
    // No kind the firmware knows has a header of its own.
    let entries = list.get(LIST_HEADER..).filter(|_| header == Some(0))?;
    let entry = entry.filter(|&entry| entry > OWNER && entries.len().is_multiple_of(entry))?;
    let entries = entries.chunks_exact(entry).map(|e| Some((take(e, 0)?, e[OWNER..].to_vec())));
    Some((List { kind, entries: entries.collect::<Option<_>>()? }, rest))
}

/// A signed change to a variable. Taking it apart checks nothing about its signature.
pub struct Signed<'a> {
    pub time: Time,
    /// PKCS #7 signed data, without the content.
    pub signature: &'a [u8],
    /// The new value.
    pub value: &'a [u8],
}

impl<'a> Signed<'a> {
    pub fn read(change: &'a [u8]) -> Option<Self> {
        let time = Time(take(change, 0)?);
        let signature = change.get(size_of::<Time>()..)?;
        let good = take(signature, 4)? == SIGNATURE_KIND && take(signature, 8)? == SIGNED;
        let length = number(signature, 0).filter(|&length| good && length >= SIGNATURE_HEADER)?;
        let (signature, value) = signature.split_at_checked(length)?;
        Some(Self { time, signature: &signature[SIGNATURE_HEADER..], value })
    }
}

impl List {
    /// Whether its entries are what its kind says. The kinds are those the firmware knows.
    fn is_good(&self) -> bool {
        let sizes = |size: usize| self.entries.iter().all(|(_, entry)| entry.len() == size);
        match self.kind {
            CERTIFICATE => self.entries.iter().all(|(_, entry)| is_certificate(entry)),
            SHA256 => sizes(32),
            RSA2048 => sizes(256),
            // A hash of a certificate's signed part, and since when it is revoked.
            CERTIFICATE_SHA256 => sizes(32 + 16),
            _ => false,
        }
    }

    fn write(&self, to: &mut Vec<u8>) {
        let entry = self.entries.first().map_or(0, |(_, entry)| OWNER + entry.len());
        let size = LIST_HEADER + entry * self.entries.len();
        to.extend(self.kind);
        to.extend([size as u32, 0, entry as u32].iter().flat_map(|size| size.to_le_bytes()));
        for (owner, entry) in &self.entries {
            to.extend(owner);
            to.extend(entry);
        }
    }
}

/// Whether this may be the value of a variable of keys. Of a platform key there is only one.
pub fn are_good(value: &[u8], platform: bool) -> bool {
    let Ok(lists) = lists(value) else { return false };
    let count: usize = lists.iter().map(|list| list.entries.len()).sum();
    lists.iter().all(|list| !list.entries.is_empty() && list.is_good())
        && (!platform || (count == 1 && lists[0].kind == CERTIFICATE))
}

/// `old` and what `new` has besides.
pub fn append(old: &[u8], new: &[u8]) -> Result<Vec<u8>, String> {
    let there = lists(old)?;
    let mut all = old.to_vec();
    for mut list in lists(new)? {
        list.entries.retain(|entry| {
            !there.iter().any(|other| other.kind == list.kind && other.entries.contains(entry))
        });
        if !list.entries.is_empty() {
            list.write(&mut all);
        }
    }
    Ok(all)
}

/// The certificates in a variable of keys.
pub fn certificates(value: &[u8]) -> Vec<Vec<u8>> {
    let lists = lists(value).unwrap_or_default();
    let certificates = lists.into_iter().filter(|list| list.kind == CERTIFICATE);
    certificates.flat_map(|list| list.entries).map(|(_, der)| der).collect()
}

impl Keys {
    /// Put them into a store that has none. Secure Boot is on from the machine's first start then.
    pub fn enroll(&self, store: &mut Store, time: Time) -> Result<(), String> {
        let mut add = |vendor, name: &str, time, data| {
            let attributes = NON_VOLATILE | BOOT_SERVICE | RUNTIME | TIME_BASED_AUTHENTICATED;
            store.add(&Variable { vendor, name: name.into(), attributes, time, data })
        };
        if self.exchange.is_empty() || self.allowed.is_empty() {
            return Err("without a key exchange key and an allowed one nothing could start".into());
        }
        if let Some(update) = &self.revoked {
            let Signed { time, value: revoked, .. } = Signed::read(update)
                .ok_or("the revocations have to be a signed update, as dbx_x64.efiauth2 is")?;
            if !lists(revoked)?.iter().any(|list| list.kind == SHA256 && !list.entries.is_empty()) {
                return Err("the revocations name no program".into());
            }
            add(SECURITY_DATABASE, "dbx", time, revoked.to_vec())?;
        }
        add(SECURITY_DATABASE, "db", time, certificate_lists(MICROSOFT, &self.allowed)?)?;
        add(GLOBAL, "KEK", time, certificate_lists(MICROSOFT, &self.exchange)?)?;
        // The last one, as it turns Secure Boot on.
        add(GLOBAL, "PK", time, certificate_lists(GUESTHOUSE, std::slice::from_ref(&self.platform))?)
    }
}
