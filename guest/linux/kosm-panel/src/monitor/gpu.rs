//! The Mac's GPU, as far as it works for this machine: Kosmodrom's device page, which every guest
//! can map read-only, carries a word the Mac's graphics process writes about once a second (the
//! protocol's "optional GPU usage": the share of the last second in which Metal worked on this
//! machine's submissions), and Metal's GPU name in `kosm_caps.name`. Nothing here is made up: when
//! a measurement or name is missing, the reason is said in words.

use super::model::Gpu;
use std::time::{Duration, Instant};

const PAGE_MAGIC: u32 = 0x3152_4b4b;
const GPU_TAG: u64 = 0x3155_5047;
const GPU_WORD_AT: usize = 272;
/// The bytes `sample` needs: up to the end of the GPU word.
const GPU_BYTES: usize = GPU_WORD_AT + 8;
/// `kosm_caps.name`: 64 bytes, NUL padded, at byte 512 of `kosm_device_page`.
const CHIP_NAME_AT: usize = 512;
const CHIP_NAME_BYTES: usize = 64;
/// The device page's bytes the page readers copy: up to the end of `kosm_caps.name`.
pub const PAGE_BYTES: usize = CHIP_NAME_AT + CHIP_NAME_BYTES;
const UNAVAILABLE: u64 = 0xffff;
/// A sample older than this is no longer the Mac's present state.
const STALE: Duration = Duration::from_secs(3);

fn word32(page: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(page[at..at + 4].try_into().expect("four bytes"))
}

fn check_header(page: &[u8]) -> Result<(), &'static str> {
    if word32(page, 0) != PAGE_MAGIC || word32(page, 4) >> 16 != 1 {
        return Err("the Kosmodrom device is not up");
    }
    if word32(page, 12) != 1 {
        return Err("the Mac's graphics process is not running");
    }
    Ok(())
}

/// What a copy of the device page says: the helper's start count, the sample's number, and the
/// share in percent. `Err` says why there is none.
pub fn sample(page: &[u8]) -> Result<(u32, u16, f32), &'static str> {
    if page.len() < GPU_BYTES {
        return Err("the Kosmodrom device page could not be read");
    }
    check_header(page)?;
    let word = u64::from_le_bytes(page[GPU_WORD_AT..GPU_WORD_AT + 8].try_into().expect("eight bytes"));
    if word >> 32 != GPU_TAG {
        return Err("this Guesthouse on the Mac is older than the GPU report");
    }
    let hundredths = word & 0xffff;
    if hundredths == UNAVAILABLE {
        return Err("the Mac has no measurement yet");
    }
    if hundredths > 10000 {
        return Err("the Mac's report is not a share");
    }
    Ok((word32(page, 8), (word >> 16) as u16, hundredths as f32 / 100.0))
}

/// Metal's name of the Mac's GPU (`kosm_caps.name`), read from a copy of the device page.
pub fn chip(page: &[u8]) -> Result<String, &'static str> {
    if page.len() < PAGE_BYTES {
        return Err("the Kosmodrom device page is too short for the chip name");
    }
    check_header(page)?;
    let field = &page[CHIP_NAME_AT..CHIP_NAME_AT + CHIP_NAME_BYTES];
    let end = field.iter().position(|b| *b == 0).unwrap_or(field.len());
    let text = std::str::from_utf8(&field[..end])
        .map_err(|_| "the Kosmodrom device page has a chip name that is not UTF-8")?;
    let clean: String = text.chars().filter(|c| !c.is_control()).collect();
    let trimmed = clean.trim();
    if trimmed.is_empty() {
        return Err("the Kosmodrom device page has no chip name");
    }
    Ok(trimmed.to_owned())
}

/// Metal's name of the Mac's GPU, read once from this guest's Kosmodrom device page.
#[cfg(unix)]
pub fn read_chip() -> Result<String, &'static str> {
    let page = linux::DevicePage::open().ok_or("no Kosmodrom device page could be mapped")?;
    chip(&page.read())
}

/// Metal's name of the Mac's GPU, read once from this guest's Kosmodrom device page.
#[cfg(windows)]
pub fn read_chip() -> Result<String, &'static str> {
    let page = match super::win_gpu::DevicePage::open() {
        Some(Ok(page)) => page,
        Some(Err(why)) => return Err(why),
        None => return Err("no Kosmodrom graphics adapter was found"),
    };
    let copy = page.read().ok_or("the Kosmodrom device page could not be read")?;
    chip(&copy)
}

/// Follows the samples: a number is only good while new ones keep coming.
#[derive(Debug, Default)]
pub struct Follower {
    last: Option<(u32, u16, Instant)>,
}

impl Follower {
    pub fn take(&mut self, page: &[u8], now: Instant) -> Gpu {
        let (epoch, sequence, percent) = match sample(page) {
            Ok(sample) => sample,
            Err(why) => {
                self.last = None;
                return Gpu::Unreported(why.to_owned());
            }
        };
        match self.last {
            Some((e, s, since)) if (e, s) == (epoch, sequence) => {
                if now.duration_since(since) > STALE {
                    return Gpu::Unreported(
                        "the Mac has sent no new measurement for some seconds".to_owned(),
                    );
                }
            }
            _ => self.last = Some((epoch, sequence, now)),
        }
        Gpu::Busy(percent)
    }
}

/// The device page of a Linux guest's Kosmodrom device, mapped read-only through its render node.
#[cfg(unix)]
pub mod linux {
    use super::PAGE_BYTES;
    use std::ffi::c_void;
    use std::fs::{self, File};
    use std::os::fd::AsRawFd;
    use std::path::Path;

    /// Where the pvg driver maps the device page for any file of the device.
    const DEVICE_PAGE_OFFSET: i64 = 1 << 44;
    const MAPPED: usize = 4096;
    const PROT_READ: i32 = 1;
    const MAP_SHARED: i32 = 1;

    unsafe extern "C" {
        fn mmap(addr: *mut c_void, len: usize, prot: i32, flags: i32, fd: i32, offset: i64) -> *mut c_void;
        fn munmap(addr: *mut c_void, len: usize) -> i32;
    }

    pub struct DevicePage {
        page: *const u8,
    }

    // SAFETY: The mapping is read-only memory that lives until `drop`; nothing in it is tied to a thread.
    unsafe impl Send for DevicePage {}

    impl DevicePage {
        /// The page of the first render node the pvg driver has. `None` where there is none, or it
        /// cannot be mapped: no Kosmodrom device, or a driver from before the page could be mapped so.
        pub fn open() -> Option<DevicePage> {
            let nodes = fs::read_dir("/sys/class/drm").ok()?;
            let mut names: Vec<String> = nodes
                .filter_map(|entry| entry.ok()?.file_name().into_string().ok())
                .filter(|name| name.starts_with("renderD"))
                .collect();
            names.sort();
            names.iter().find_map(|name| {
                let driver =
                    fs::canonicalize(Path::new("/sys/class/drm").join(name).join("device/driver")).ok()?;
                (driver.file_name()? == "pvg").then_some(())?;
                let file = File::open(Path::new("/dev/dri").join(name)).ok()?;
                // SAFETY: A new read-only shared mapping of the open file; the kernel picks the address,
                // and the mapping stays after the file is closed.
                let page = unsafe {
                    mmap(
                        std::ptr::null_mut(),
                        MAPPED,
                        PROT_READ,
                        MAP_SHARED,
                        file.as_raw_fd(),
                        DEVICE_PAGE_OFFSET,
                    )
                };
                (page as isize != -1 && !page.is_null()).then_some(DevicePage { page: page.cast() })
            })
        }

        /// A copy of the page's first bytes, as they are now.
        pub fn read(&self) -> [u8; PAGE_BYTES] {
            let mut copy = [0u8; PAGE_BYTES];
            for (at, byte) in copy.iter_mut().enumerate() {
                // SAFETY: `at` is inside the 4096 mapped bytes; the Mac writes them while we read, so
                // each byte is read as it is, with no reference into the page.
                *byte = unsafe { self.page.add(at).read_volatile() };
            }
            copy
        }
    }

    impl Drop for DevicePage {
        fn drop(&mut self) {
            // SAFETY: The mapping `open` made, unmapped once.
            unsafe { munmap(self.page.cast_mut().cast(), MAPPED) };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn page(tag: u64, sequence: u16, hundredths: u16, state: u32) -> Vec<u8> {
        let mut page = vec![0u8; 4096];
        page[0..4].copy_from_slice(&PAGE_MAGIC.to_le_bytes());
        page[4..8].copy_from_slice(&0x0001_000cu32.to_le_bytes());
        page[8..12].copy_from_slice(&7u32.to_le_bytes());
        page[12..16].copy_from_slice(&state.to_le_bytes());
        let word = tag << 32 | u64::from(sequence) << 16 | u64::from(hundredths);
        page[GPU_WORD_AT..GPU_WORD_AT + 8].copy_from_slice(&word.to_le_bytes());
        page
    }

    #[test]
    fn the_word_is_read_as_the_protocol_has_it() {
        assert_eq!(sample(&page(GPU_TAG, 3, 4250, 1)), Ok((7, 3, 42.5)));
        assert!(sample(&page(0, 3, 4250, 1)).unwrap_err().contains("older"));
        assert!(sample(&page(GPU_TAG, 3, 0xffff, 1)).unwrap_err().contains("no measurement"));
        assert!(sample(&page(GPU_TAG, 3, 10001, 1)).is_err());
        assert!(sample(&page(GPU_TAG, 3, 4250, 2)).unwrap_err().contains("not running"));
        assert!(sample(&[0u8; 16]).is_err());
    }

    #[test]
    fn a_number_is_only_good_while_samples_come() {
        let mut follower = Follower::default();
        let start = Instant::now();
        assert_eq!(follower.take(&page(GPU_TAG, 1, 1000, 1), start), Gpu::Busy(10.0));
        let later = start + Duration::from_secs(2);
        assert_eq!(follower.take(&page(GPU_TAG, 1, 1000, 1), later), Gpu::Busy(10.0));
        let stale = start + Duration::from_secs(4);
        assert!(matches!(follower.take(&page(GPU_TAG, 1, 1000, 1), stale), Gpu::Unreported(_)));
        assert_eq!(follower.take(&page(GPU_TAG, 2, 2000, 1), stale), Gpu::Busy(20.0));
    }

    #[test]
    fn the_chip_name_is_read_and_checked() {
        // Made-up device pages for testing the parser.
        let mut p = page(GPU_TAG, 1, 2500, 1);
        let name = b"Apple M5";
        p[CHIP_NAME_AT..CHIP_NAME_AT + name.len()].copy_from_slice(name);
        assert_eq!(chip(&p), Ok("Apple M5".to_owned()));

        // Control characters inside the name are dropped.
        let mut ctrl = page(GPU_TAG, 1, 2500, 1);
        let dirty = b"Apple\x07 M5\n";
        ctrl[CHIP_NAME_AT..CHIP_NAME_AT + dirty.len()].copy_from_slice(dirty);
        assert_eq!(chip(&ctrl), Ok("Apple M5".to_owned()));

        // Empty name (all NULs) and control-only name are refused.
        let empty = page(GPU_TAG, 1, 2500, 1);
        assert!(chip(&empty).unwrap_err().contains("no chip name"));
        let mut only_ctrl = page(GPU_TAG, 1, 2500, 1);
        only_ctrl[CHIP_NAME_AT..CHIP_NAME_AT + 3].copy_from_slice(b"\x01\t ");
        assert!(chip(&only_ctrl).unwrap_err().contains("no chip name"));

        // 64 bytes with no NUL terminator reads all 64 bytes safely.
        let mut full = page(GPU_TAG, 1, 2500, 1);
        full[CHIP_NAME_AT..CHIP_NAME_AT + CHIP_NAME_BYTES].fill(b'M');
        assert_eq!(chip(&full), Ok("M".repeat(CHIP_NAME_BYTES)));

        // Non-UTF-8 bytes are refused.
        let mut bad_utf8 = page(GPU_TAG, 1, 2500, 1);
        bad_utf8[CHIP_NAME_AT..CHIP_NAME_AT + 2].copy_from_slice(&[0xff, 0xfe]);
        assert!(chip(&bad_utf8).unwrap_err().contains("UTF-8"));

        // Helper gone or wrong magic is refused as in `sample`.
        let mut gone = page(GPU_TAG, 1, 2500, 2);
        gone[CHIP_NAME_AT..CHIP_NAME_AT + name.len()].copy_from_slice(name);
        assert!(chip(&gone).unwrap_err().contains("not running"));
        let mut bad_magic = p.clone();
        bad_magic[0..4].fill(0);
        assert!(chip(&bad_magic).unwrap_err().contains("not up"));

        // A page that only reaches the GPU word fails `chip` in words, while `sample` keeps working.
        let short = &p[..GPU_BYTES];
        assert!(chip(short).unwrap_err().contains("too short"));
        assert_eq!(sample(short), Ok((7, 1, 25.0)));
    }
}
