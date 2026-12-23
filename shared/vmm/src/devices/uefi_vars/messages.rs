// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! The messages the firmware sends about variables. EDK2 made them for a handler in System Management Mode, and
//! `SmmVariableCommon.h` and `VarCheckPolicyMmi.h` describe them. This is that handler, outside of the guest.

use guesthouse_firmware_store::change::Medium;
use guesthouse_firmware_store::{Guid, guid};

use super::policy::name;
use super::service::{
    DENIED, INVALID, MOST_BYTES, Phase, Refused, Service, TOO_SMALL, UNSUPPORTED, WRITE_PROTECTED,
};

/// Whom a message is for, and its length.
pub(super) const HEADER: usize = 24;

/// `gEfiSmmVariableProtocolGuid`.
const VARIABLES: Guid = guid(0xed32_d533, 0x99e6, 0x4209, [0x9c, 0xc0, 0x2d, 0x72, 0xcd, 0xd9, 0x98, 0xa7]);
/// `gVarCheckPolicyLibMmiHandlerGuid`.
const POLICIES: Guid = guid(0xda1b_0d11, 0xd1a7, 0x46c4, [0x9d, 0xc9, 0xf3, 0x71, 0x48, 0x75, 0xc6, 0xeb]);
/// `gEfiEndOfDxeEventGroupGuid`.
const END_OF_DXE: Guid = guid(0x02ce_967a, 0xdd7e, 0x4ffc, [0x9e, 0xe7, 0x81, 0x0c, 0xf0, 0x47, 0x08, 0x80]);
/// `gEfiEventReadyToBootGuid`.
const READY_TO_BOOT: Guid =
    guid(0x7ce8_8fb3, 0x4bd7, 0x4679, [0x87, 0xa8, 0xa8, 0xd8, 0xde, 0xe5, 0x0d, 0x2b]);
/// `gEfiEventExitBootServicesGuid`.
const EXIT_BOOT_SERVICES: Guid =
    guid(0x27ab_f055, 0xb1b8, 0x4c26, [0x80, 0x48, 0x74, 0x8f, 0x37, 0xba, 0xa2, 0xdf]);

/// A function's number and its result, before what it is about.
const FUNCTION_HEADER: usize = 16;
/// Where the name is in a message about one variable: after the vendor, the sizes of the data and of the name,
/// and the attributes.
const NAME: usize = 36;
/// The same in the messages that ask for the next name or lock a variable.
const SHORT_NAME: usize = 24;
/// How much the firmware may put behind [`FUNCTION_HEADER`]. All of it fits into its buffer.
const PAYLOAD: usize = MOST_BYTES + NAME;
/// `VCPC`.
const POLICY_MARK: [u8; 4] = *b"VCPC";
/// The mark, a revision, a command and its result.
const POLICY_HEADER: usize = 20;

fn long(bytes: &[u8], at: usize) -> Option<usize> {
    let value = u64::from_le_bytes(bytes.get(at..at.checked_add(8)?)?.try_into().ok()?);
    usize::try_from(value).ok()
}

fn put_long(bytes: &mut [u8], at: usize, value: u64) {
    bytes[at..at + 8].copy_from_slice(&value.to_le_bytes());
}

fn number(bytes: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(bytes.get(at..at + 4)?.try_into().ok()?))
}

fn vendor(bytes: &[u8]) -> Option<Guid> {
    bytes.get(..16)?.try_into().ok()
}

/// The length of what follows the header.
pub(super) fn length(header: &[u8; HEADER]) -> Option<usize> {
    long(header, 16)
}

/// Answer a message in its place. `false` if it is for nobody here.
pub(super) fn answer(service: &mut Service<impl Medium>, message: &mut [u8]) -> bool {
    let Some((header, body)) = message.split_at_mut_checked(HEADER) else { return false };
    match vendor(header) {
        Some(VARIABLES) if body.len() >= FUNCTION_HEADER => {
            let function = long(body, 0).unwrap_or(0);
            let done = variables(service, function, &mut body[FUNCTION_HEADER..]);
            put_long(body, 8, status(done));
        }
        Some(POLICIES) if body.len() >= POLICY_HEADER => {
            let done = policies(service, body);
            put_long(body, 12, status(done));
        }
        // The last moment before a program that isn't the firmware's could run, one on a card for example.
        Some(END_OF_DXE) => service.policies.lock(),
        Some(READY_TO_BOOT) => service.reach(Phase::Programs),
        Some(EXIT_BOOT_SERVICES) => service.reach(Phase::System),
        _ => return false,
    }
    true
}

fn status(done: Result<(), Refused>) -> u64 {
    done.map_or_else(|Refused(code)| code, |()| 0)
}

/// What is asked about one variable: whose, its name, and the place of its data.
struct One {
    vendor: Guid,
    name: String,
    data: std::ops::Range<usize>,
}

fn one(body: &[u8]) -> Option<One> {
    let data_at = NAME.checked_add(long(body, 24)?)?;
    let data = data_at..data_at.checked_add(long(body, 16)?)?;
    body.get(data.clone())?;
    Some(One { vendor: vendor(body)?, name: name(&body[NAME..data_at])?, data })
}

fn variables(service: &mut Service<impl Medium>, function: usize, body: &mut [u8]) -> Result<(), Refused> {
    match function {
        1 => get(service, body),
        2 => next(service, body),
        3 => {
            let One { vendor, name, data } = one(body).ok_or(DENIED)?;
            let attributes = number(body, 32).ok_or(DENIED)?;
            service.set(vendor, &name, attributes, &body[data])
        }
        4 => {
            let room = service.room(number(body, 24).ok_or(DENIED)?)?;
            for (index, value) in room.into_iter().enumerate() {
                put_long(body, index * 8, value);
            }
            Ok(())
        }
        5 => {
            service.reach(Phase::Programs);
            Ok(())
        }
        6 => {
            service.reach(Phase::System);
            Ok(())
        }
        8 => {
            let end = long(body, 16).and_then(|length| SHORT_NAME.checked_add(length)).ok_or(DENIED)?;
            let name = body.get(SHORT_NAME..end).and_then(name).ok_or(DENIED)?;
            service.policies.lock_variable(vendor(body).ok_or(DENIED)?, name)
        }
        11 if body.len() >= 8 => {
            put_long(body, 0, PAYLOAD as u64);
            Ok(())
        }
        // Statistics, a cache in the guest, and limits in an older form than the policies.
        _ => Err(UNSUPPORTED),
    }
}

fn get(service: &Service<impl Medium>, body: &mut [u8]) -> Result<(), Refused> {
    let One { vendor, name, data } = one(body).ok_or(DENIED)?;
    let variable = service.get(&vendor, &name)?;
    put_long(body, 16, variable.data.len() as u64);
    body[32..36].copy_from_slice(&variable.attributes.to_le_bytes());
    body[data].get_mut(..variable.data.len()).ok_or(TOO_SMALL)?.copy_from_slice(&variable.data);
    Ok(())
}

fn next(service: &Service<impl Medium>, body: &mut [u8]) -> Result<(), Refused> {
    let most = long(body, 16).ok_or(DENIED)?;
    // The name ends at its terminator. The firmware's buffer for the next one goes on behind it.
    let units = body.get(SHORT_NAME..).ok_or(DENIED)?.as_chunks::<2>().0;
    let end = units.iter().position(|unit| *unit == [0, 0]).ok_or(DENIED)?;
    let last = name(&body[SHORT_NAME..][..2 * (end + 1)]).ok_or(INVALID)?;
    let variable = service.next(&vendor(body).ok_or(DENIED)?, &last)?;
    let bytes: Vec<u8> = variable.name.encode_utf16().chain([0]).flat_map(u16::to_le_bytes).collect();
    let new_vendor = variable.vendor;
    put_long(body, 16, bytes.len() as u64);
    let place = body[SHORT_NAME..].get_mut(..bytes.len()).filter(|_| bytes.len() <= most);
    place.ok_or(TOO_SMALL)?.copy_from_slice(&bytes);
    body[..16].copy_from_slice(&new_vendor);
    Ok(())
}

fn policies(service: &mut Service<impl Medium>, body: &mut [u8]) -> Result<(), Refused> {
    if body[..4] != POLICY_MARK || number(body, 4) != Some(1) {
        return Err(INVALID);
    }
    match number(body, 8) {
        // Nobody turns them off.
        Some(1) => Err(WRITE_PROTECTED),
        Some(2) => {
            *body.get_mut(POLICY_HEADER).ok_or(INVALID)? = 1;
            Ok(())
        }
        Some(3) => service.policies.register(&body[POLICY_HEADER..]),
        Some(5) => {
            service.policies.lock();
            Ok(())
        }
        // Showing them, which only a test program of EDK2 asks for.
        _ => Err(UNSUPPORTED),
    }
}
