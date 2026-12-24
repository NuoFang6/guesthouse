//! One of the host's drives, asked what it is, and its offline switch. A drive's number, as in
//! `\\.\PhysicalDrive3`, may be another drive's a moment later, but an open handle stays with its
//! drive. So what is to be changed is asked through the same handle first.

use crate::error::{Error, Result};
use crate::partitions::{Owned, ask, open};
use std::ptr::null_mut;
use windows_sys::Win32::Foundation::{
    ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND, GENERIC_READ, GENERIC_WRITE, HANDLE,
};
use windows_sys::Win32::Storage::FileSystem::{BusTypeiScsi, STORAGE_BUS_TYPE};
use windows_sys::Win32::System::IO::DeviceIoControl;
use windows_sys::Win32::System::Ioctl::{
    DISK_ATTRIBUTE_OFFLINE, DISK_GEOMETRY_EX, IOCTL_DISK_GET_DRIVE_GEOMETRY_EX,
    IOCTL_DISK_SET_DISK_ATTRIBUTES, IOCTL_STORAGE_QUERY_PROPERTY, PropertyStandardQuery, SET_DISK_ATTRIBUTES,
    STORAGE_DEVICE_DESCRIPTOR, STORAGE_PROPERTY_ID, STORAGE_PROPERTY_QUERY, StorageDeviceIdProperty,
    StorageDeviceProperty, StorageIdCodeSetBinary, StorageIdTypeFCPHName,
};

/// Room for what a drive says of itself, with all its names.
const ANSWER_ROOM: usize = 4096;

/// What a drive says of itself, which none of it can be told by its number.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Says {
    pub iscsi: bool,
    /// Its serial number, empty if it has none.
    pub serial: String,
    /// Its names as NAA identifiers, which are 8 or 16 bytes.
    pub naa: Vec<Vec<u8>>,
    pub bytes: u64,
}

/// A drive of the host's, open.
pub struct HostDrive {
    handle: Owned,
    number: u32,
}

impl HostDrive {
    /// The drive that has `number` now, if there is one, only to be asked: nothing can be read from
    /// it or written to it.
    pub fn to_ask(number: u32) -> Result<Option<HostDrive>> {
        Self::open(number, 0)
    }

    /// The same, so that it can be set offline or online.
    pub fn to_set(number: u32) -> Result<Option<HostDrive>> {
        Self::open(number, GENERIC_READ | GENERIC_WRITE)
    }

    fn open(number: u32, access: u32) -> Result<Option<HostDrive>> {
        match open(&format!(r"\\.\PhysicalDrive{number}"), access, 0) {
            Ok(handle) => Ok(Some(HostDrive { handle: Owned(handle), number })),
            Err(error) if error.is_win32(ERROR_FILE_NOT_FOUND) || error.is_win32(ERROR_PATH_NOT_FOUND) => {
                Ok(None)
            }
            Err(error) => Err(error),
        }
    }

    pub fn says(&self) -> Result<Says> {
        let doing = |what: &str| format!("Asking drive {} for {what}", self.number);
        let answer = property(self.handle.0, StorageDeviceProperty)
            .ok_or_else(|| Error::last(doing("its bus and serial number")))?;
        let device = Descriptor::read(&answer)
            .ok_or_else(|| Error::new(doing("its bus and serial number"), -1, None))?;
        // SAFETY: an all-zero geometry is valid, and the call fills it.
        let mut geometry: DISK_GEOMETRY_EX = unsafe { std::mem::zeroed() };
        // SAFETY: IOCTL_DISK_GET_DRIVE_GEOMETRY_EX writes a DISK_GEOMETRY_EX.
        unsafe { ask(self.handle.0, IOCTL_DISK_GET_DRIVE_GEOMETRY_EX, &mut geometry, &doing("its size")) }?;
        Ok(Says {
            iscsi: device.bus == BusTypeiScsi,
            serial: device.serial,
            // Not every drive has names.
            naa: property(self.handle.0, StorageDeviceIdProperty).map_or(Vec::new(), |ids| naa_names(&ids)),
            bytes: geometry.DiskSize as u64,
        })
    }

    /// Sets the drive offline, so Windows leaves it to whoever passes it through, or online again.
    /// Not kept over a restart.
    pub fn set_offline(&self, offline: bool) -> Result<()> {
        let attributes = SET_DISK_ATTRIBUTES {
            Version: size_of::<SET_DISK_ATTRIBUTES>() as u32,
            Persist: false,
            Attributes: if offline { DISK_ATTRIBUTE_OFFLINE } else { 0 },
            AttributesMask: DISK_ATTRIBUTE_OFFLINE,
            ..Default::default()
        };
        let mut written = 0;
        // SAFETY: the input is a SET_DISK_ATTRIBUTES of the size given; nothing comes back.
        let asked = unsafe {
            DeviceIoControl(
                self.handle.0,
                IOCTL_DISK_SET_DISK_ATTRIBUTES,
                (&raw const attributes).cast(),
                size_of::<SET_DISK_ATTRIBUTES>() as u32,
                null_mut(),
                0,
                &mut written,
                null_mut(),
            )
        };
        if asked == 0 {
            let how = if offline { "offline" } else { "online" };
            return Err(Error::last(format!("Setting drive {} {how}", self.number)));
        }
        Ok(())
    }
}

/// What Windows knows of the drive behind `handle` under `property`, or None if it says nothing.
pub(crate) fn property(handle: HANDLE, property: STORAGE_PROPERTY_ID) -> Option<Vec<u8>> {
    let query = STORAGE_PROPERTY_QUERY {
        PropertyId: property,
        QueryType: PropertyStandardQuery,
        AdditionalParameters: [0],
    };
    let mut answer = vec![0u8; ANSWER_ROOM];
    let mut written = 0;
    // SAFETY: the input is a STORAGE_PROPERTY_QUERY; the output is a buffer of the size given, which
    // the call fills with the property's descriptor and what that points into.
    let asked = unsafe {
        DeviceIoControl(
            handle,
            IOCTL_STORAGE_QUERY_PROPERTY,
            (&raw const query).cast(),
            size_of::<STORAGE_PROPERTY_QUERY>() as u32,
            answer.as_mut_ptr().cast(),
            answer.len() as u32,
            &mut written,
            null_mut(),
        )
    };
    answer.truncate(written as usize);
    (asked != 0).then_some(answer)
}

/// A STORAGE_DEVICE_DESCRIPTOR with the texts that it points to.
pub(crate) struct Descriptor {
    bus: STORAGE_BUS_TYPE,
    pub vendor: String,
    pub product: String,
    pub serial: String,
}

impl Descriptor {
    pub(crate) fn read(answer: &[u8]) -> Option<Self> {
        if answer.len() < size_of::<STORAGE_DEVICE_DESCRIPTOR>() {
            return None;
        }
        // SAFETY: the answer holds a descriptor at its start, read unaligned.
        let device: STORAGE_DEVICE_DESCRIPTOR = unsafe { std::ptr::read_unaligned(answer.as_ptr().cast()) };
        let text = |offset: u32| match answer.get(offset as usize..) {
            Some(rest) if offset != 0 => {
                let end = rest.iter().position(|&byte| byte == 0).unwrap_or(rest.len());
                String::from_utf8_lossy(&rest[..end]).trim().to_owned()
            }
            _ => String::new(),
        };
        Some(Descriptor {
            bus: device.BusType,
            vendor: text(device.VendorIdOffset),
            product: text(device.ProductIdOffset),
            serial: text(device.SerialNumberOffset),
        })
    }
}

/// The NAA identifiers in a STORAGE_DEVICE_ID_DESCRIPTOR: three numbers, the last of them how many
/// there are, and then a STORAGE_IDENTIFIER for each, which says how far the next one is.
fn naa_names(answer: &[u8]) -> Vec<Vec<u8>> {
    const HEAD: usize = 12;
    /// Of an identifier, before its own bytes.
    const BEFORE: usize = 16;
    let long = |at: usize| Some(u32::from_le_bytes(answer.get(at..at + 4)?.try_into().ok()?));
    let short = |at: usize| Some(usize::from(u16::from_le_bytes(answer.get(at..at + 2)?.try_into().ok()?)));
    let mut names = Vec::new();
    let mut at = HEAD;
    for _ in 0..long(8).unwrap_or(0) {
        let (Some(code), Some(kind), Some(size), Some(next)) =
            (long(at), long(at + 4), short(at + 8), short(at + 10))
        else {
            break;
        };
        if code == StorageIdCodeSetBinary as u32
            && kind == StorageIdTypeFCPHName as u32
            && let Some(name) = answer.get(at + BEFORE..at + BEFORE + size)
        {
            names.push(name.to_vec());
        }
        if next == 0 {
            break;
        }
        at += next;
    }
    names
}

#[cfg(test)]
mod tests {
    use super::*;

    fn identifier(code: u32, kind: u32, name: &[u8], next: u16) -> Vec<u8> {
        let mut bytes = [code, kind].map(u32::to_le_bytes).concat();
        bytes.extend([name.len() as u16, next].map(u16::to_le_bytes).concat());
        bytes.extend([0; 4]);
        bytes.extend(name);
        bytes.resize(bytes.len().next_multiple_of(4).max(usize::from(next)), 0);
        bytes
    }

    #[test]
    fn a_drives_naa_names_are_found_among_its_others() {
        let mut answer = [1u32, 200, 3].map(u32::to_le_bytes).concat();
        answer.extend(identifier(2, 1, b"ruxn    gh12", 32));
        answer.extend(identifier(1, 3, &[0x31, 2, 3, 4, 5, 6, 7, 8], 24));
        answer.extend(identifier(1, 3, &[0x60; 16], 0));
        let both = [vec![0x31, 2, 3, 4, 5, 6, 7, 8], vec![0x60; 16]];
        assert_eq!(naa_names(&answer), both);
        // Cut off anywhere, it's no more than what is whole.
        for len in 0..answer.len() {
            assert!(both.starts_with(&naa_names(&answer[..len])), "{len}");
        }
        assert!(naa_names(&[0xff; 64]).is_empty());
    }

    #[test]
    fn a_descriptors_texts_are_read_as_far_as_they_go() {
        let head = size_of::<STORAGE_DEVICE_DESCRIPTOR>();
        let device = STORAGE_DEVICE_DESCRIPTOR {
            BusType: BusTypeiScsi,
            VendorIdOffset: head as u32,
            SerialNumberOffset: head as u32 + 9,
            ProductIdOffset: 9000,
            ..Default::default()
        };
        // SAFETY: a descriptor is plain numbers, and is read as many bytes as it has.
        let mut answer =
            unsafe { std::slice::from_raw_parts((&raw const device).cast::<u8>(), head) }.to_vec();
        assert!(Descriptor::read(&answer[1..]).is_none());
        answer.extend(b"ruxn    \0  gh12 ");
        let read = Descriptor::read(&answer).unwrap();
        assert_eq!((read.vendor.as_str(), read.product.as_str(), read.serial.as_str()), ("ruxn", "", "gh12"));
        assert_eq!(read.bus, BusTypeiScsi);
    }

    /// They're only asked, which needs no rights: nothing on them is read.
    #[test]
    fn the_hosts_own_drives_say_what_they_are() {
        for number in 0..32 {
            let Ok(Some(drive)) = HostDrive::to_ask(number) else { continue };
            // A card reader with nothing in it has no size.
            let Ok(says) = drive.says() else { continue };
            assert!(says.bytes > 0, "drive {number}");
        }
        assert!(HostDrive::to_ask(9999).unwrap().is_none());
    }
}
