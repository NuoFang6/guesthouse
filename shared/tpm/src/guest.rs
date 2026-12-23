// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! A guest that writes TPM commands, for tests. The numbers are from part 2 of TCG's TPM 2.0 library.

pub const OWNER: u32 = 0x4000_0001;
pub const NULL: u32 = 0x4000_0007;
pub const LOCKOUT: u32 = 0x4000_000a;
pub const ENDORSEMENT: u32 = 0x4000_000b;
pub const PLATFORM: u32 = 0x4000_000c;
pub const PASSWORD: u32 = 0x4000_0009;

pub const CLEAR: u16 = 0;
pub const STATE: u16 = 1;

/// Response codes. Those about a handle, a parameter or a session come with which one it was.
pub const FAILURE: u32 = 0x101;
pub const INITIALIZE: u32 = 0x100;
pub const CANCELED: u32 = 0x909;
pub const LOCKED_OUT: u32 = 0x921;
/// Every guest's driver sends the command again then.
pub const RETRY: u32 = 0x922;
pub const AUTH_FAIL: u32 = 0x08e;
pub const POLICY_FAIL: u32 = 0x09d;

/// `code` without the part that says which handle, parameter or session it is about.
pub fn plain(code: u32) -> u32 {
    if code & 0x80 == 0 { code } else { code & !0xf40 }
}

/// Puts together bytes as the TPM reads them.
#[derive(Clone, Default)]
pub struct Bytes(pub Vec<u8>);

impl Bytes {
    pub fn u8(mut self, value: u8) -> Self {
        self.0.push(value);
        self
    }

    pub fn u16(mut self, value: u16) -> Self {
        self.0.extend(value.to_be_bytes());
        self
    }

    pub fn u32(mut self, value: u32) -> Self {
        self.0.extend(value.to_be_bytes());
        self
    }

    /// As they are.
    pub fn raw(mut self, bytes: &[u8]) -> Self {
        self.0.extend(bytes);
        self
    }

    /// With their length before them.
    pub fn sized(self, bytes: &[u8]) -> Self {
        self.u16(bytes.len() as u16).raw(bytes)
    }
}

pub fn bytes() -> Bytes {
    Bytes::default()
}

/// Takes an answer apart.
pub struct Answer<'a>(pub &'a [u8]);

impl<'a> Answer<'a> {
    pub fn raw(&mut self, length: usize) -> &'a [u8] {
        let (bytes, rest) = self.0.split_at(length);
        self.0 = rest;
        bytes
    }

    pub fn u8(&mut self) -> u8 {
        self.raw(1)[0]
    }

    pub fn u16(&mut self) -> u16 {
        u16::from_be_bytes(self.raw(2).try_into().unwrap())
    }

    pub fn u32(&mut self) -> u32 {
        u32::from_be_bytes(self.raw(4).try_into().unwrap())
    }

    pub fn u64(&mut self) -> u64 {
        u64::from_be_bytes(self.raw(8).try_into().unwrap())
    }

    pub fn sized(&mut self) -> &'a [u8] {
        let length = self.u16();
        self.raw(length.into())
    }
}

/// Who a command is from: a password, or a session that has a policy.
#[derive(Clone, Copy)]
pub enum By<'a> {
    Password(&'a [u8]),
    Policy(u32),
}

/// Nobody has set a password.
pub const ANYBODY: By<'static> = By::Password(b"");

pub fn command(code: u32, handles: &[u32], by: &[By<'_>], parameters: &[u8]) -> Vec<u8> {
    let mut body = bytes();
    for handle in handles {
        body = body.u32(*handle);
    }
    if !by.is_empty() {
        let mut area = bytes();
        for by in by {
            // Keep the session after this command.
            let (session, password): (_, &[u8]) = match by {
                By::Password(password) => (PASSWORD, password),
                By::Policy(session) => (*session, b""),
            };
            area = area.u32(session).sized(b"").u8(1).sized(password);
        }
        body = body.u32(area.0.len() as u32).raw(&area.0);
    }
    body = body.raw(parameters);
    let tag = if by.is_empty() { 0x8001 } else { 0x8002 };
    bytes().u16(tag).u32(10 + body.0.len() as u32).u32(code).raw(&body.0).0
}

/// The response code and what comes after it.
pub fn answered(answer: &[u8]) -> (u32, &[u8]) {
    let mut head = Answer(answer);
    head.u16();
    assert_eq!(head.u32() as usize, answer.len());
    (head.u32(), head.0)
}

/// A guest with its TPM, however its commands get there.
pub trait Guest {
    /// The whole answer to a command.
    fn send(&mut self, command: &[u8]) -> Vec<u8>;

    fn ask(&mut self, code: u32, handles: &[u32], by: &[By<'_>], parameters: Bytes) -> Result<Vec<u8>, u32> {
        let command = command(code, handles, by, &parameters.0);
        let mut answer = self.send(&command);
        if answered(&answer).0 == RETRY {
            answer = self.send(&command);
        }
        match answered(&answer) {
            (0, rest) => Ok(rest.to_vec()),
            (code, _) => Err(code),
        }
    }

    /// The parameters of an answer to a command that somebody was asked to show a password or policy for.
    fn ask_as(
        &mut self,
        code: u32,
        handles: &[u32],
        by: &[By<'_>],
        parameters: Bytes,
    ) -> Result<Vec<u8>, u32> {
        let answer = self.ask(code, handles, by, parameters)?;
        let mut answer = Answer(&answer);
        let length = answer.u32();
        Ok(answer.raw(length as usize).to_vec())
    }

    fn startup(&mut self, how: u16) -> Result<(), u32> {
        self.ask(0x144, &[], &[], bytes().u16(how)).map(drop)
    }

    fn shutdown(&mut self, how: u16) -> Result<(), u32> {
        self.ask(0x145, &[], &[], bytes().u16(how)).map(drop)
    }

    /// What TPM2_GetCapability says, after whether there is more and what it is about.
    fn capability(&mut self, about: u32, first: u32, count: u32) -> Vec<u8> {
        let answer = self.ask(0x17a, &[], &[], bytes().u32(about).u32(first).u32(count)).unwrap();
        assert_eq!(Answer(&answer[1..]).u32(), about);
        answer[5..].to_vec()
    }

    /// A fixed or changing property of the TPM.
    fn property(&mut self, which: u32) -> Option<u32> {
        let answer = self.capability(6, which, 1);
        let mut answer = Answer(&answer);
        (answer.u32() == 1 && answer.u32() == which).then(|| answer.u32())
    }

    fn extend(&mut self, pcr: u32, digest: &[u8; 32]) -> Result<(), u32> {
        self.ask(0x182, &[pcr], &[ANYBODY], bytes().u32(1).u16(0x0b).raw(digest)).map(drop)
    }

    fn pcr(&mut self, pcr: u32) -> [u8; 32] {
        let answer = self.ask(0x17e, &[], &[], bytes().raw(&selection(pcr))).unwrap();
        let mut answer = Answer(&answer);
        answer.raw(4 + 4 + 6);
        assert_eq!(answer.u32(), 1);
        answer.sized().try_into().unwrap()
    }

    /// A primary key from `template`, and its public part.
    fn primary(&mut self, hierarchy: u32, template: &[u8]) -> Result<(u32, Vec<u8>), u32> {
        let nothing = bytes().sized(b"").sized(b"").0;
        let parameters = bytes().sized(&nothing).sized(template).sized(b"").u32(0);
        let answer = self.ask(0x131, &[hierarchy], &[ANYBODY], parameters)?;
        let mut answer = Answer(&answer);
        let handle = answer.u32();
        answer.u32();
        Ok((handle, answer.sized().to_vec()))
    }

    /// The key that Windows and Linux keep others under.
    fn storage_key(&mut self) -> u32 {
        self.primary(OWNER, &storage_template()).unwrap().0
    }

    /// `secret` under `parent`, for whoever knows `password` or meets `policy`.
    fn seal(&mut self, parent: u32, secret: &[u8], password: &[u8], policy: &[u8]) -> Sealed {
        let sensitive = bytes().sized(password).sized(secret).0;
        // Stays in this TPM and under this key. Without a policy the password opens it.
        let attributes = if policy.is_empty() { 0x52 } else { 0x12 };
        let public = bytes().u16(8).u16(0x0b).u32(attributes).sized(policy).u16(0x10).sized(b"").0;
        let parameters = bytes().sized(&sensitive).sized(&public).sized(b"").u32(0);
        let answer = self.ask_as(0x153, &[parent], &[ANYBODY], parameters).unwrap();
        let mut answer = Answer(&answer);
        Sealed { private: answer.sized().to_vec(), public: answer.sized().to_vec() }
    }

    fn load(&mut self, parent: u32, sealed: &Sealed) -> Result<u32, u32> {
        let parameters = bytes().sized(&sealed.private).sized(&sealed.public);
        self.ask(0x157, &[parent], &[ANYBODY], parameters).map(|answer| Answer(&answer).u32())
    }

    fn unseal(&mut self, object: u32, by: By<'_>) -> Result<Vec<u8>, u32> {
        self.ask_as(0x15e, &[object], &[by], bytes()).map(|answer| Answer(&answer).sized().to_vec())
    }

    fn flush(&mut self, handle: u32) {
        self.ask(0x165, &[], &[], bytes().u32(handle)).unwrap();
    }

    /// A session with a policy, or one that only finds out what its digest is.
    fn policy(&mut self, real: bool) -> u32 {
        let kind = if real { 1 } else { 3 };
        let parameters = bytes().sized(&[7; 16]).sized(b"").u8(kind).u16(0x10).u16(0x0b);
        Answer(&self.ask(0x176, &[NULL, NULL], &[], parameters).unwrap()).u32()
    }

    /// The PCR has to be as it is now.
    fn policy_pcr(&mut self, session: u32, pcr: u32) -> Result<(), u32> {
        self.ask(0x17f, &[session], &[], bytes().sized(b"").raw(&selection(pcr))).map(drop)
    }

    fn policy_digest(&mut self, session: u32) -> Vec<u8> {
        Answer(&self.ask(0x189, &[session], &[], bytes()).unwrap()).sized().to_vec()
    }

    fn clear(&mut self, by: u32) -> Result<(), u32> {
        self.ask(0x126, &[by], &[ANYBODY], bytes()).map(drop)
    }

    fn nv_define(&mut self, index: u32, attributes: u32, size: u16) -> Result<(), u32> {
        let public = bytes().u32(index).u16(0x0b).u32(attributes).sized(b"").u16(size).0;
        self.ask(0x12a, &[OWNER], &[ANYBODY], bytes().sized(b"").sized(&public)).map(drop)
    }

    fn nv_write(&mut self, index: u32, data: &[u8]) -> Result<(), u32> {
        self.ask(0x137, &[index, index], &[ANYBODY], bytes().sized(data).u16(0)).map(drop)
    }

    fn nv_read(&mut self, index: u32, size: u16) -> Result<Vec<u8>, u32> {
        let answer = self.ask_as(0x14e, &[index, index], &[ANYBODY], bytes().u16(size).u16(0))?;
        Ok(Answer(&answer).sized().to_vec())
    }

    fn nv_increment(&mut self, index: u32) -> Result<(), u32> {
        self.ask(0x134, &[index, index], &[ANYBODY], bytes()).map(drop)
    }

    /// Up to how many handles of a kind there are, from `first` on.
    fn handles(&mut self, first: u32) -> Vec<u32> {
        let answer = self.capability(1, first, 100);
        let mut answer = Answer(&answer);
        (0..answer.u32()).map(|_| answer.u32()).collect()
    }

    fn clock(&mut self) -> Clock {
        let answer = self.ask(0x181, &[], &[], bytes()).unwrap();
        let mut answer = Answer(&answer);
        Clock { time: answer.u64(), clock: answer.u64(), resets: answer.u32(), safe: answer.raw(5)[4] == 1 }
    }
}

/// One SHA-256 PCR as a list of selections.
pub fn selection(pcr: u32) -> Vec<u8> {
    let bits = 1u32 << pcr;
    bytes().u32(1).u16(0x0b).u8(3).raw(&bits.to_le_bytes()[..3]).0
}

/// An index that its password, which is empty, lets read and write, and which no wrong guess locks.
pub const ORDINARY: u32 = 0x0204_0004 | 1 << 25;
/// The same, but it only counts up.
pub const COUNTER: u32 = ORDINARY | 1 << 4;

#[derive(Clone)]
pub struct Sealed {
    pub private: Vec<u8>,
    pub public: Vec<u8>,
}

#[derive(Debug)]
pub struct Clock {
    pub time: u64,
    pub clock: u64,
    pub resets: u32,
    pub safe: bool,
}

/// TCG's storage key on P-256.
pub fn storage_template() -> Vec<u8> {
    let symmetric = bytes().u16(6).u16(128).u16(0x43).0;
    let head = bytes().u16(0x23).u16(0x0b).u32(0x0003_0472).sized(b"").raw(&symmetric);
    head.u16(0x10).u16(3).u16(0x10).sized(b"").sized(b"").0
}

/// TCG's endorsement key with RSA 2048, whose policy is TPM2_PolicySecret for the endorsement hierarchy.
pub fn endorsement_template() -> Vec<u8> {
    const POLICY: [u8; 32] = [
        0x83, 0x71, 0x97, 0x67, 0x44, 0x84, 0xb3, 0xf8, 0x1a, 0x90, 0xcc, 0x8d, 0x46, 0xa5, 0xd7, 0x24, 0xfd,
        0x52, 0xd7, 0x6e, 0x06, 0x52, 0x0b, 0x64, 0xf2, 0xa1, 0xda, 0x1b, 0x33, 0x14, 0x69, 0xaa,
    ];
    let head = bytes().u16(1).u16(0x0b).u32(0x0003_00b2).sized(&POLICY).u16(6).u16(128).u16(0x43);
    head.u16(0x10).u16(2048).u32(0).sized(&[0; 256]).0
}
