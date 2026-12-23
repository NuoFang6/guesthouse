// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! What the UEFI specification says about the variables it names itself, in chapters 3.3 and 32. The firmware believes
//! them, so once other programs run they have to be as the specification has them. The list is the one that EDK2's
//! `VarCheckUefiLib` holds to.

use guesthouse_firmware_store::{BOOT_SERVICE, GLOBAL, Guid, NON_VOLATILE, RUNTIME, SECURITY_DATABASE, guid};

use super::service::{INVALID, Refused};

/// `EFI_HARDWARE_ERROR_VARIABLE`.
const HARDWARE_ERRORS: Guid =
    guid(0x414e_6bdd, 0xe47b, 0x47cc, [0xb2, 0x44, 0xbb, 0x61, 0x02, 0x0c, 0xf5, 0x16]);

/// What this device reports, or what the firmware would report if it had it. Nobody in the guest writes them, not even
/// the firmware. The setup screen puts the `Default` ones in as keys when it is asked to reset those.
pub(super) fn is_only_read(vendor: &Guid, name: &str) -> bool {
    *vendor == GLOBAL
        && matches!(
            name,
            "SecureBoot"
                | "SetupMode"
                | "AuditMode"
                | "DeployedMode"
                | "SignatureSupport"
                | "VendorKeys"
                | "PKDefault"
                | "KEKDefault"
                | "dbDefault"
                | "dbxDefault"
                | "dbtDefault"
                | "dbrDefault"
        )
}

/// Whether a program or the system may set this variable to that. The keys have rules of their own.
pub(super) fn allow(vendor: &Guid, name: &str, attributes: u32, data: &[u8]) -> Result<(), Refused> {
    const PASSING: u32 = BOOT_SERVICE | RUNTIME;
    const KEPT: u32 = NON_VOLATILE | PASSING;
    const ANY: usize = usize::MAX;
    match *vendor {
        GLOBAL => {}
        SECURITY_DATABASE if matches!(name, "db" | "dbx" | "dbt" | "dbr") => return Ok(()),
        // The specification keeps all other names here for itself.
        SECURITY_DATABASE | HARDWARE_ERRORS => return Err(INVALID),
        _ => return Ok(()),
    }
    let digit = |c: u8| c.is_ascii_digit() || (b'A'..=b'F').contains(&c);
    let numbered = name.split_at_checked(name.len().saturating_sub(4));
    let numbered = numbered.filter(|(_, number)| number.len() == 4 && number.bytes().all(digit));
    // The attributes, the least and the most bytes, and in which steps they grow.
    let (needed, least, most, step) = match numbered {
        Some(("Boot" | "Driver" | "SysPrep", _)) => (KEPT, 6, ANY, 1),
        Some(("PlatformRecovery", _)) => (PASSING, 6, ANY, 1),
        Some(("Key", _)) => (KEPT, 10, 22, 4),
        _ => match name {
            "PK" | "KEK" => return Ok(()),
            "OsIndications" => (KEPT, 8, 8, 1),
            "BootOrder" | "DriverOrder" | "SysPrepOrder" => (KEPT, 2, ANY, 2),
            "BootNext" | "Timeout" | "HwErrRecSupport" => (KEPT, 2, 2, 1),
            "Lang" | "PlatformLang" => (KEPT, 1, ANY, 1),
            "ConIn" | "ConOut" | "ErrOut" => (KEPT, 4, ANY, 1),
            "BootCurrent" => (PASSING, 2, 2, 1),
            "BootOptionSupport" => (PASSING, 4, 4, 1),
            "LangCodes" | "PlatformLangCodes" => (PASSING, 1, ANY, 1),
            "ConInDev" | "ConOutDev" | "ErrOutDev" => (PASSING, 4, ANY, 1),
            _ => return Err(INVALID),
        },
    };
    let fits = (least..=most).contains(&data.len()) && (data.len() - least).is_multiple_of(step);
    if attributes == needed && fits { Ok(()) } else { Err(INVALID) }
}
