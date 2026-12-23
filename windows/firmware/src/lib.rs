// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! The file with a machine's firmware variables, `OVMF_VARS.fd`: which ones are in it, and changing them. With
//! the Secure Boot keys in it from the start, no machine has to run a tool to get them.
//!
//! A firmware volume's header, the store's header, and then one variable after the other. The layouts are those of
//! the UEFI specification and of EDK2's `VolumeInfo` and `VariableFormat.h`, for its 4 MiB images.

pub mod change;
pub mod keys;

/// An identifier as it is in memory: the first three groups little-endian.
pub type Guid = [u8; 16];

/// `EFI_GLOBAL_VARIABLE`, 8be4df61-93ca-11d2-aa0d-00e098032b8c.
pub const GLOBAL: Guid = guid(0x8be4_df61, 0x93ca, 0x11d2, [0xaa, 0x0d, 0x00, 0xe0, 0x98, 0x03, 0x2b, 0x8c]);
/// `EFI_IMAGE_SECURITY_DATABASE_GUID`, d719b2cb-3d3a-4596-a3bc-dad00e67656f.
pub const SECURITY_DATABASE: Guid =
    guid(0xd719_b2cb, 0x3d3a, 0x4596, [0xa3, 0xbc, 0xda, 0xd0, 0x0e, 0x67, 0x65, 0x6f]);

pub const NON_VOLATILE: u32 = 1;
pub const BOOT_SERVICE: u32 = 1 << 1;
pub const RUNTIME: u32 = 1 << 2;
/// Only a newer change signed by the right key is taken.
pub const TIME_BASED_AUTHENTICATED: u32 = 1 << 5;

/// `gEfiSystemNvDataFvGuid`, the kind of volume variables are in.
const VARIABLE_VOLUME: Guid =
    guid(0xfff1_2b8d, 0x7696, 0x4c8b, [0xa9, 0x85, 0x27, 0x47, 0x07, 0x5b, 0x4f, 0x50]);
/// `gEfiAuthenticatedVariableGuid`, the format with a time for each variable.
const AUTHENTICATED_STORE: Guid =
    guid(0xaaf3_2c78, 0x947b, 0x439a, [0xa1, 0x80, 0x2e, 0x14, 0x4e, 0xc3, 0x77, 0x92]);
const VOLUME_MARK: &[u8] = b"_FVH";
const STORE_HEADER: usize = 28;
const FORMATTED_AND_HEALTHY: [u8; 2] = [0x5a, 0xfe];
const VARIABLE_HEADER: usize = 60;
const VARIABLE_MARK: u16 = 0x55aa;
/// Where a variable's state is in its header.
const STATE: usize = 2;
/// Every step of writing and deleting a variable clears one more bit.
const ADDED: u8 = 0x3f;
const BEING_REPLACED: u8 = ADDED & 0xfe;
/// Deleted, with or without the step above before it, and what OVMF began to write into a flash and didn't end.
const GONE: [u8; 4] = [ADDED & 0xfd, ADDED & 0xfc, 0x7f, 0xff];
/// Where nothing was written yet, or a change was cut off before it counted.
const EMPTY: u8 = 0xff;
/// The firmware takes no larger one: `PcdMaxAuthVariableSize` of the 4 MiB image, header and name included.
const MOST_BYTES: usize = 0x8400;

pub const fn guid(a: u32, b: u16, c: u16, d: [u8; 8]) -> Guid {
    let (a, b, c) = (a.to_le_bytes(), b.to_le_bytes(), c.to_le_bytes());
    [a[0], a[1], a[2], a[3], b[0], b[1], c[0], c[1], d[0], d[1], d[2], d[3], d[4], d[5], d[6], d[7]]
}

/// An `EFI_TIME`, in UTC.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Time(pub [u8; 16]);

impl Time {
    pub fn day(year: u16, month: u8, day: u8) -> Self {
        let mut time = [0; 16];
        time[..2].copy_from_slice(&year.to_le_bytes());
        time[2..4].copy_from_slice(&[month, day]);
        Self(time)
    }

    /// The time in an order that can be compared. `None` if it has more than whole seconds of UTC, which no
    /// signed change may have.
    pub fn seconds(&self) -> Option<(u16, [u8; 5])> {
        let [low, high, month, day, hour, minute, second, rest @ ..] = self.0;
        (rest == [0; 9]).then_some((u16::from_le_bytes([low, high]), [month, day, hour, minute, second]))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Variable {
    pub vendor: Guid,
    pub name: String,
    pub attributes: u32,
    /// Of the last change to one that takes only signed ones.
    pub time: Time,
    pub data: Vec<u8>,
}

/// A variable store, in the whole file it is in.
pub struct Store {
    file: Vec<u8>,
    /// Where the first variable is, and where the store ends.
    from: usize,
    to: usize,
}

/// What is where in a store.
struct Places {
    all: Vec<(usize, Variable)>,
    /// Older values of these, not marked as deleted. A power cut can leave them.
    replaced: Vec<usize>,
    /// The first byte after all that was ever written.
    end: usize,
}

fn take<const N: usize>(bytes: &[u8], at: usize) -> Option<[u8; N]> {
    bytes.get(at..at.checked_add(N)?)?.try_into().ok()
}

fn number(bytes: &[u8], at: usize) -> Option<usize> {
    take(bytes, at).map(|n| u32::from_le_bytes(n) as usize)
}

impl Store {
    pub fn open(file: Vec<u8>) -> Result<Self, String> {
        Self::places(&file)
            .map(|(from, to)| Self { file, from, to })
            .ok_or_else(|| "this is not a variable store of OVMF with authenticated variables".into())
    }

    fn places(file: &[u8]) -> Option<(usize, usize)> {
        let volume_header = usize::from(u16::from_le_bytes(take(file, 48)?));
        let words = file.get(..volume_header)?.as_chunks().0;
        let sum = words.iter().fold(0u16, |sum, word| sum.wrapping_add(u16::from_le_bytes(*word)));
        let volume_length = u64::from_le_bytes(take(file, 32)?);
        let format: [u8; 2] = take(file, volume_header + 20)?;
        let to = volume_header.checked_add(number(file, volume_header + 16)?)?;
        let good = take(file, 16)? == VARIABLE_VOLUME
            && file.get(40..44)? == VOLUME_MARK
            && sum == 0
            && volume_length == file.len() as u64
            && take(file, volume_header)? == AUTHENTICATED_STORE
            && format == FORMATTED_AND_HEALTHY
            && to <= file.len();
        let from = (volume_header + STORE_HEADER).next_multiple_of(4);
        (good && from <= to).then_some((from, to))
    }

    pub fn into_file(self) -> Vec<u8> {
        self.file
    }

    /// The variables there are, each with its place.
    fn places_of_all(&self) -> Result<Places, String> {
        let store = &self.file[..self.to];
        let mut places = Places { all: Vec::new(), replaced: Vec::new(), end: self.from };
        while take(store, places.end).map(u16::from_le_bytes) == Some(VARIABLE_MARK) {
            let at = places.end;
            let damaged = || format!("the variable at 0x{at:x} is damaged");
            let (state, variable, end) = Self::variable(store, at).ok_or_else(damaged)?;
            if matches!(state, ADDED | BEING_REPLACED) {
                let same = |(_, old): &(usize, Variable)| {
                    (old.vendor, &old.name) == (variable.vendor, &variable.name)
                };
                // What replaced another counts, even if a power cut left both.
                if let Some(old) = places.all.iter().position(same) {
                    places.replaced.push(places.all.remove(old).0);
                }
                places.all.push((at, variable));
            } else if !GONE.contains(&state) {
                return Err(damaged());
            }
            places.end = end.next_multiple_of(4);
        }
        // A change that was cut off lacks these bytes and nothing else does, so what is behind anything else may
        // be variables.
        let next = &store[places.end.min(store.len())..];
        if next.iter().take(change::MARK).any(|&byte| byte != EMPTY) {
            return Err(format!("the bytes at 0x{:x} are neither a variable nor empty", places.end));
        }
        Ok(places)
    }

    fn variable(store: &[u8], at: usize) -> Option<(u8, Variable, usize)> {
        let header: [u8; VARIABLE_HEADER] = take(store, at)?;
        let name_at = at + VARIABLE_HEADER;
        let data_at = name_at.checked_add(number(&header, 36)?)?;
        let end = data_at.checked_add(number(&header, 40)?)?;
        let (units, []) = store.get(name_at..data_at)?.as_chunks() else { return None };
        let units: Vec<u16> = units.iter().map(|unit| u16::from_le_bytes(*unit)).collect();
        let variable = Variable {
            vendor: take(&header, 44)?,
            name: String::from_utf16_lossy(units.strip_suffix(&[0]).filter(|name| !name.contains(&0))?),
            attributes: number(&header, 4)? as u32,
            time: Time(take(&header, 16)?),
            data: store.get(data_at..end)?.to_vec(),
        };
        Some((header[STATE], variable, end))
    }

    pub fn variables(&self) -> Result<Vec<Variable>, String> {
        Ok(self.places_of_all()?.all.into_iter().map(|(_, variable)| variable).collect())
    }

    /// Add a variable that isn't there yet.
    pub fn add(&mut self, variable: &Variable) -> Result<(), String> {
        let Places { all, end: at, .. } = self.places_of_all()?;
        let Variable { vendor, name, data, .. } = variable;
        if all.iter().any(|(_, other)| (&other.vendor, &other.name) == (vendor, name)) {
            return Err(format!("{name} is there already"));
        }
        let record = change::record(variable);
        if data.is_empty() || record.len() > MOST_BYTES {
            return Err(format!("{name} has {} bytes, and the firmware takes 1 to {MOST_BYTES}", data.len()));
        }
        let place = self.file[..self.to].get_mut(at..at + record.len()).ok_or("the store is full")?;
        // Flash that was never written, or the firmware can't write there either.
        if place.iter().any(|&byte| byte != EMPTY) {
            return Err(format!("0x{at:x} is not empty"));
        }
        place.copy_from_slice(&record);
        Ok(())
    }
}

/// An empty store of `size` bytes, of which the first `live` are for variables and the rest for the firmware's
/// own work. EDK2's build makes such a file too. This one is for tests.
pub fn empty(size: usize, live: usize) -> Vec<u8> {
    const HEADER: usize = 72;
    const BLOCK: usize = 4096;
    let mut file = vec![0xff; size];
    let mut header = [0; HEADER];
    header[16..32].copy_from_slice(&VARIABLE_VOLUME);
    header[32..40].copy_from_slice(&(size as u64).to_le_bytes());
    header[40..44].copy_from_slice(VOLUME_MARK);
    header[44..48].copy_from_slice(&0x0004_feff_u32.to_le_bytes());
    header[48..50].copy_from_slice(&(HEADER as u16).to_le_bytes());
    header[55] = 2; // The revision.
    header[56..60].copy_from_slice(&((size / BLOCK) as u32).to_le_bytes());
    header[60..64].copy_from_slice(&(BLOCK as u32).to_le_bytes());
    let sum = header.as_chunks().0.iter().fold(0u16, |sum, word| sum.wrapping_add(u16::from_le_bytes(*word)));
    header[50..52].copy_from_slice(&sum.wrapping_neg().to_le_bytes());
    file[..HEADER].copy_from_slice(&header);
    let store = &mut file[HEADER..HEADER + STORE_HEADER];
    store.fill(0);
    store[..16].copy_from_slice(&AUTHENTICATED_STORE);
    store[16..20].copy_from_slice(&((live - HEADER) as u32).to_le_bytes());
    store[20..22].copy_from_slice(&FORMATTED_AND_HEALTHY);
    file
}

#[cfg(test)]
mod tests;
