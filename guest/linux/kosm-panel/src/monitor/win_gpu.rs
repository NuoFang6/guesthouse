//! The Kosmodrom device page in a Windows guest. ruxnwddm, the display driver, maps it read-only
//! for a Kosmodrom context of a kernel device of this process's (escape KOSM_OPEN); `gpu` reads the
//! Mac's GPU word and chip name from it. This context never draws and never submits anything. The escapes' private
//! data are filled and read here as bytes, at the offsets of `ruxnwddm_escape.h`, so that they are
//! tested on any system; `DevicePage` sends them on Windows.

use super::gpu::PAGE_BYTES;

/// "RXWD", the escapes' magic; a driver that is not ruxnwddm does not answer with it.
const ESCAPE_MAGIC: u32 = 0x4457_5852;
const ESCAPE_VERSION: u32 = 1;
const KOSM_INFO: u32 = 13;
const KOSM_OPEN: u32 = 14;
const KOSM_CLOSE: u32 = 19;
/// struct ruxnwddm_escape_header: magic, version, command, the driver's status.
const HEADER_BYTES: usize = 16;
const STATUS_AT: usize = 12;
/// Left in the status before sending, so that an escape no driver answered is not taken as done.
const NOT_ANSWERED: u32 = u32::MAX;

/// struct ruxnwddm_escape_kosm_info as the driver has it now; an older one fills its first part.
const INFO_BYTES: usize = 296;
const INFO_READY_AT: usize = 16;
const INFO_HELPER_GONE_AT: usize = 20;

/// struct ruxnwddm_escape_kosm_open.
const OPEN_BYTES: usize = 88;
const OPEN_VERSION_AT: usize = 16;
const OPEN_QUEUES_AT: usize = 24;
const OPEN_RING_AT: usize = 28;
const OPEN_VALUES_AT: usize = 32;
const OPEN_EVENTS_AT: usize = 36;
const OPEN_COMPL_AT: usize = 40;
const OPEN_DEVICE_VA_AT: usize = 64;
const OPEN_DEVICE_SIZE_AT: usize = 72;
/// The smallest context the driver makes: KOSM_VERSION 1.11 (it agrees on the lower minor), one
/// queue with the smallest ring, one value, its 64 reserved gates and one event, one completion.
const OPEN_VERSION: u32 = 0x0001_000b;
const OPEN_RING: u32 = 4096;
const OPEN_EVENTS: u32 = 65;

/// struct kosm_device_page: KOSM_MAGIC and the major version in the upper half of the next word.
const DEVICE_PAGE_MAGIC: u32 = 0x3152_4b4b;
const DEVICE_PAGE_MAJOR: u32 = 1;

// The driver's NTSTATUS answers to KOSM_OPEN that say more than "refused".
const STATUS_REVISION_MISMATCH: u32 = 0xc000_0059;
const STATUS_DEVICE_DOES_NOT_EXIST: u32 = 0xc000_00c0;
const STATUS_TOO_MANY_OPENED_FILES: u32 = 0xc000_011f;
const STATUS_DEVICE_REMOVED: u32 = 0xc000_02b6;

fn word32(data: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(data[at..at + 4].try_into().expect("four bytes"))
}

fn word64(data: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(data[at..at + 8].try_into().expect("eight bytes"))
}

fn set32(data: &mut [u8], at: usize, value: u32) {
    data[at..at + 4].copy_from_slice(&value.to_le_bytes());
}

/// An escape's private data of `N` bytes, with its header for `command` and the rest 0.
fn escape<const N: usize>(command: u32) -> [u8; N] {
    let mut data = [0u8; N];
    set32(&mut data, 0, ESCAPE_MAGIC);
    set32(&mut data, 4, ESCAPE_VERSION);
    set32(&mut data, 8, command);
    set32(&mut data, STATUS_AT, NOT_ANSWERED);
    data
}

/// Whether ruxnwddm answered the escape and did what it asked; `Err` holds its status.
fn answer(data: &[u8]) -> Result<(), u32> {
    let status = word32(data, STATUS_AT);
    if word32(data, 0) == ESCAPE_MAGIC && status == 0 { Ok(()) } else { Err(status) }
}

/// What a Kosmodrom adapter's KOSM_INFO answer says about opening a context on it.
fn info_says(info: &[u8; INFO_BYTES]) -> Result<(), &'static str> {
    if word32(info, INFO_READY_AT) != 1 {
        return Err("the Kosmodrom device is not up");
    }
    if word32(info, INFO_HELPER_GONE_AT) != 0 {
        return Err("the Mac's graphics process is not running");
    }
    Ok(())
}

fn open_request() -> [u8; OPEN_BYTES] {
    let mut open = escape(KOSM_OPEN);
    set32(&mut open, OPEN_VERSION_AT, OPEN_VERSION);
    set32(&mut open, OPEN_QUEUES_AT, 1);
    set32(&mut open, OPEN_RING_AT, OPEN_RING);
    set32(&mut open, OPEN_VALUES_AT, 1);
    set32(&mut open, OPEN_EVENTS_AT, OPEN_EVENTS);
    set32(&mut open, OPEN_COMPL_AT, 1);
    open
}

/// Why the driver did not open the context, in its status's words.
fn refusal(status: u32) -> &'static str {
    match status {
        STATUS_DEVICE_REMOVED => "the Mac's graphics process is not running",
        STATUS_DEVICE_DOES_NOT_EXIST => "the Kosmodrom device is not up",
        STATUS_REVISION_MISMATCH => "this guest's driver speaks another Kosmodrom version",
        STATUS_TOO_MANY_OPENED_FILES => "every Kosmodrom context of this machine is taken",
        _ => "the Kosmodrom driver did not share its device page",
    }
}

/// Where KOSM_OPEN's answer has the device page mapped.
fn mapped(open: &[u8; OPEN_BYTES]) -> Result<u64, &'static str> {
    answer(open).map_err(refusal)?;
    let (address, size) = (word64(open, OPEN_DEVICE_VA_AT), word64(open, OPEN_DEVICE_SIZE_AT));
    if address == 0 || size < PAGE_BYTES as u64 {
        return Err("this guest's driver is older than the GPU report");
    }
    Ok(address)
}

/// Whether a copy is still the device's page: a driver that stopped the adapter may leave a page
/// that no longer is one.
fn still_device_page(copy: &[u8]) -> bool {
    word32(copy, 0) == DEVICE_PAGE_MAGIC && word32(copy, 4) >> 16 == DEVICE_PAGE_MAJOR
}

#[cfg(windows)]
pub use device::DevicePage;

#[cfg(windows)]
mod device {
    use super::*;
    use std::ffi::c_void;
    use windows_sys::Wdk::Graphics::Direct3D::{
        D3DKMT_ADAPTERINFO, D3DKMT_CLOSEADAPTER, D3DKMT_CREATEDEVICE, D3DKMT_DESTROYDEVICE,
        D3DKMT_ENUMADAPTERS2, D3DKMT_ESCAPE, D3DKMT_ESCAPE_DRIVERPRIVATE, D3DKMTCloseAdapter,
        D3DKMTCreateDevice, D3DKMTDestroyDevice, D3DKMTEnumAdapters2, D3DKMTEscape,
    };
    use windows_sys::Win32::System::Diagnostics::Debug::ReadProcessMemory;
    use windows_sys::Win32::System::Threading::GetCurrentProcess;

    /// As many adapters as pvg_kmt.c looks at.
    const MOST_ADAPTERS: usize = 16;

    /// An adapter handle of this process's, closed when dropped.
    struct Adapter(u32);

    impl Drop for Adapter {
        fn drop(&mut self) {
            let close = D3DKMT_CLOSEADAPTER { hAdapter: self.0 };
            // SAFETY: the handle is this value's own and closed once.
            unsafe { D3DKMTCloseAdapter(&close) };
        }
    }

    /// Sends a driver-private escape; whether the graphics kernel took it (the driver's own answer
    /// is in the data's header).
    fn send(adapter: u32, device: u32, data: &mut [u8]) -> bool {
        let escape = D3DKMT_ESCAPE {
            hAdapter: adapter,
            hDevice: device,
            Type: D3DKMT_ESCAPE_DRIVERPRIVATE,
            pPrivateDriverData: data.as_mut_ptr().cast(),
            PrivateDriverDataSize: data.len() as u32,
            ..Default::default()
        };
        // SAFETY: the data and its length are `data`'s, alive for the call; the driver answers in it.
        unsafe { D3DKMTEscape(&escape) >= 0 }
    }

    /// The first adapter whose driver answers KOSM_INFO, with the answer; the others are closed.
    fn kosmodrom() -> Option<(Adapter, [u8; INFO_BYTES])> {
        let mut entries = [D3DKMT_ADAPTERINFO::default(); MOST_ADAPTERS];
        let mut list =
            D3DKMT_ENUMADAPTERS2 { NumAdapters: MOST_ADAPTERS as u32, pAdapters: entries.as_mut_ptr() };
        // SAFETY: `NumAdapters` is the length of the array `pAdapters` points to; Windows opens a
        // handle for each entry it fills.
        if unsafe { D3DKMTEnumAdapters2(&mut list) } < 0 {
            return None;
        }
        let count = (list.NumAdapters as usize).min(MOST_ADAPTERS);
        // Every handle is held from here on, so that each one not kept is closed.
        let adapters: Vec<Adapter> = entries[..count].iter().map(|entry| Adapter(entry.hAdapter)).collect();
        adapters.into_iter().find_map(|adapter| {
            let mut info = escape::<INFO_BYTES>(KOSM_INFO);
            (send(adapter.0, 0, &mut info) && answer(&info).is_ok()).then_some((adapter, info))
        })
    }

    /// The device page, mapped for a context of a kernel device of this process's own.
    pub struct DevicePage {
        adapter: Adapter,
        device: u32,
        page: usize,
    }

    impl DevicePage {
        /// `None` where no adapter is Kosmodrom's; `Err` says why its page is not to be had.
        pub fn open() -> Option<Result<DevicePage, &'static str>> {
            let (adapter, info) = kosmodrom()?;
            Some(Self::open_on(adapter, &info))
        }

        fn open_on(adapter: Adapter, info: &[u8; INFO_BYTES]) -> Result<DevicePage, &'static str> {
            info_says(info)?;
            let mut create = D3DKMT_CREATEDEVICE::default();
            create.Anonymous.hAdapter = adapter.0;
            // SAFETY: a structure with the adapter's handle and no buffers; Windows fills `hDevice`.
            if unsafe { D3DKMTCreateDevice(&mut create) } < 0 || create.hDevice == 0 {
                return Err("Windows made no device on the Kosmodrom adapter");
            }
            // From here on a failure drops the device page, which closes what was opened.
            let mut opened = DevicePage { adapter, device: create.hDevice, page: 0 };
            let mut request = open_request();
            if !send(opened.adapter.0, opened.device, &mut request) {
                return Err(refusal(NOT_ANSWERED));
            }
            let address = mapped(&request)?;
            opened.page = usize::try_from(address).map_err(|_| refusal(NOT_ANSWERED))?;
            Ok(opened)
        }

        /// A copy of the page's first bytes, as they are now; `None` once the driver has taken the
        /// page away or it is no longer the device's. The copy is a checked read of this process's
        /// own memory, so that a mapping torn down meanwhile is a failed call and not a fault.
        pub fn read(&self) -> Option<[u8; PAGE_BYTES]> {
            let mut copy = [0u8; PAGE_BYTES];
            let mut copied = 0;
            // SAFETY: the pseudo handle of this process needs no closing; `copy` takes PAGE_BYTES bytes.
            let ok = unsafe {
                ReadProcessMemory(
                    GetCurrentProcess(),
                    self.page as *const c_void,
                    copy.as_mut_ptr().cast(),
                    PAGE_BYTES,
                    &mut copied,
                )
            };
            (ok != 0 && copied == PAGE_BYTES && still_device_page(&copy)).then_some(copy)
        }
    }

    impl Drop for DevicePage {
        fn drop(&mut self) {
            // The context goes with the device too; closing it first is what the driver's own callers do.
            let mut close = escape::<HEADER_BYTES>(KOSM_CLOSE);
            send(self.adapter.0, self.device, &mut close);
            let destroy = D3DKMT_DESTROYDEVICE { hDevice: self.device };
            // SAFETY: the device is this value's own and destroyed once; the adapter closes after it.
            unsafe { D3DKMTDestroyDevice(&destroy) };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_escapes_are_laid_out_as_the_driver_has_them() {
        let open = open_request();
        assert_eq!(word32(&open, 0), 0x4457_5852);
        assert_eq!(word32(&open, 8), 14);
        assert_eq!(word32(&open, STATUS_AT), NOT_ANSWERED);
        // version, flags, queues, ring_size, values_count, events_count, compl_count.
        let fields: Vec<u32> = (16..44).step_by(4).map(|at| word32(&open, at)).collect();
        assert_eq!(fields, [0x0001_000b, 0, 1, 4096, 1, 65, 1]);
        assert!(open[44..].iter().all(|byte| *byte == 0));
        // An escape no driver answered is not done.
        assert_eq!(answer(&open), Err(NOT_ANSWERED));
        let close = escape::<HEADER_BYTES>(KOSM_CLOSE);
        assert_eq!((close.len(), word32(&close, 8)), (16, 19));
    }

    #[test]
    fn the_answers_say_where_the_page_is_or_why_not() {
        let mut open = open_request();
        set32(&mut open, STATUS_AT, 0);
        open[OPEN_DEVICE_VA_AT..OPEN_DEVICE_VA_AT + 8].copy_from_slice(&0x7ff0_0000_0000u64.to_le_bytes());
        open[OPEN_DEVICE_SIZE_AT..OPEN_DEVICE_SIZE_AT + 8].copy_from_slice(&16384u64.to_le_bytes());
        assert_eq!(mapped(&open), Ok(0x7ff0_0000_0000));
        open[OPEN_DEVICE_VA_AT..OPEN_DEVICE_VA_AT + 8].fill(0);
        assert!(mapped(&open).unwrap_err().contains("older"));
        set32(&mut open, STATUS_AT, STATUS_DEVICE_REMOVED);
        assert!(mapped(&open).unwrap_err().contains("not running"));

        let mut info = escape::<INFO_BYTES>(KOSM_INFO);
        assert!(info_says(&info).unwrap_err().contains("not up"));
        set32(&mut info, INFO_READY_AT, 1);
        assert_eq!(info_says(&info), Ok(()));
        set32(&mut info, INFO_HELPER_GONE_AT, 1);
        assert!(info_says(&info).is_err());

        let mut page = [0u8; 8];
        page[..4].copy_from_slice(&DEVICE_PAGE_MAGIC.to_le_bytes());
        page[4..].copy_from_slice(&0x0001_000cu32.to_le_bytes());
        assert!(still_device_page(&page));
        assert!(!still_device_page(&[0u8; 8]));
    }
}
