//! Whether a surface is as large as it's said to be, before Direct3D has anything to do with it.
//!
//! What a shared surface says of itself comes from the guest's side: Direct3D's data, and that of the card's driver. So
//! the driver's data is read here first, by our own code, and then Windows is asked how much memory the surface really
//! has, and that has to be enough for such a picture. Windows' kernel counts what each process has of the card's
//! memory, from what the card's driver set aside, so a surface is as large as the count grows with it.
//!
//! The count goes by what is set aside, which can be more than was asked for. By Windows' documentation each process
//! has addresses of its own on the card, and what lies outside of what is mapped there ends its work. So this process
//! can't come to another one's memory.

use std::os::windows::io::BorrowedHandle;
use std::time::{Duration, Instant};

use guesthouse_messages::Status;
use guesthouse_messages::standard::StandardRecord;
use guesthouse_surface_data_core::{amd, nvidia};
use windows_sys::Wdk::Graphics::Direct3D::{
    D3DKMT_MEMORY_SEGMENT_GROUP_LOCAL, D3DKMT_MEMORY_SEGMENT_GROUP_NON_LOCAL,
};

use crate::Vendor;
use crate::copier::wire::{bytes_in_rows, is_direct3ds};
use crate::driver::{Driver, OpenedResource, PagingQueue, Share, SharedKind};
use crate::late;
use crate::picture::bounds::Size;
use crate::picture::describe::{InRows, described, in_rows, layout_in_words, row_length};
use crate::picture::events::{Event, wait_for_any};
use crate::picture::pages::PIXEL;

/// Windows does what it was asked for, and says later when it's done.
const PENDING: Status = Status(0x103);
/// How long it may take to measure a surface, with all tries. A copy has to be over soon after.
const PATIENCE: Duration = Duration::from_millis(1200);
/// How often a surface is measured at most, how often in a row it has to be the same, and how long to wait between.
const TRIES: u32 = 40;
const ENOUGH: u32 = 5;
const BETWEEN: Duration = Duration::from_millis(5);

/// A device of Windows' graphics kernel, which nothing is ever drawn with.
pub struct Measure {
    driver: Driver,
    adapter: u32,
    device: u32,
    paging: PagingQueue,
    /// Whose data the surfaces have. `None` for those of Windows' own renderer in a test.
    vendor: Option<Vendor>,
    /// Nothing else in this process makes or drops anything on the card meanwhile. The unit tests share theirs, so
    /// only the one that is about this counts there.
    is_alone: bool,
    /// What the count grew by in each try with the last surface, and what it dropped by after that. For the log.
    tries: Vec<(i64, i64)>,
    /// What the driver's data says of the last surface. For the log too.
    said: String,
}

/// Why Direct3D doesn't get a surface.
#[derive(Debug, PartialEq, Eq)]
pub enum Not {
    /// It isn't what it's said to be, and never will be.
    Ever(String),
    /// It can't be measured now, as on a card that is full or busy.
    Now(String),
    /// Windows fails at it.
    Failed(String),
}

fn failed(what: &str, status: Status) -> Not {
    Not::Failed(format!("{what}: {:#x}", status.0))
}

/// In bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Measured {
    pub there: u64,
    pub needed: u64,
    /// What it would need if the row length in the driver's data counted pixels. For the log.
    pub by_pixels: u64,
}

impl Measure {
    pub fn new(driver: Driver, adapter: u32, vendor: Option<Vendor>) -> Result<Self, String> {
        let why = |status: Status| format!("nothing to measure surfaces with: {:#x}", status.0);
        let device = driver.create_device(adapter, 0).map_err(why)?;
        let paging = driver.create_paging_queue(device, 0).map_err(why)?;
        Ok(Self {
            driver,
            adapter,
            device,
            paging,
            vendor,
            is_alone: !cfg!(test),
            tries: Vec::new(),
            said: String::new(),
        })
    }

    /// On Windows' own renderer. It's opened by its number, as a list of the adapters opens the PC's cards too.
    pub fn of_warp(luid: crate::Luid) -> Result<Self, String> {
        let (driver, adapter) = software(luid)?;
        Self::new(driver, adapter, None)
    }

    /// And not of Windows' renderer.
    pub fn is_of_a_card(&self) -> bool {
        self.vendor.is_some()
    }

    /// What it saw at the last surface.
    pub fn tries(&self) -> String {
        let signed = |bytes: i64| format!("{}{:#x}", if bytes < 0 { "-" } else { "" }, bytes.unsigned_abs());
        let tries =
            self.tries.iter().map(|(grown, dropped)| format!("{}/{}", signed(*grown), signed(*dropped)));
        tries.collect::<Vec<_>>().join(", ")
    }

    pub fn said(&self) -> &str {
        &self.said
    }

    fn open(&self, surface: BorrowedHandle<'_>) -> Result<OpenedResource, Not> {
        let surface = surface.try_clone_to_owned().map_err(|e| Not::Failed(e.to_string()))?;
        let opened =
            self.driver.open_resource(self.device, &Share { handle: surface, kind: SharedKind::Resource }, 1);
        opened.map_err(|status| match status {
            // A screen's surface is one piece, and Windows knows of how many this is.
            Status::INVALID_PARAMETER => {
                Not::Ever(format!("the surface doesn't open as one piece: {:#x}", status.0))
            }
            _ => failed("the surface doesn't open", status),
        })
    }

    fn close(&self, opened: &OpenedResource) -> Result<(), Not> {
        let closed = self.driver.destroy_allocations(self.device, opened.resource, &[]);
        closed.map(drop).map_err(|status| failed("the surface can't be closed again", status))
    }

    /// What Direct3D wrote about a surface of our own.
    pub fn direct3ds_data(&self, surface: BorrowedHandle<'_>) -> Result<Vec<u8>, Not> {
        let opened = self.open(surface)?;
        self.close(&opened)?;
        Ok(opened.runtime_data)
    }

    /// An error says why Direct3D had better not get it. Otherwise it's told how much memory there is. That goes for
    /// this size only, and for rows that are so far apart, if it's to have its rows in order. It's over by `until`, and
    /// sooner if that is far off.
    pub fn check(
        &mut self,
        surface: BorrowedHandle<'_>,
        size: Size,
        pitch: Option<u32>,
        until: Instant,
    ) -> Result<Measured, Not> {
        let until = until.min(Instant::now() + PATIENCE);
        self.tries.clear();
        self.said.clear();
        let opened = self.open(surface)?;
        let (allocation, data) = &opened.each[0];
        self.said = said(self.vendor, data);
        let wrong = |why| Not::Ever(format!("the surface isn't what it's said to be: {why}"));
        // The guest's kernel can have a screen's surface that no Direct3D made. That isn't for Direct3D to open.
        let is_known = if opened.runtime_data.is_empty() {
            Err(Not::Ever("the surface doesn't open: Direct3D didn't make it".into()))
        } else if !is_direct3ds(&opened.runtime_data) {
            Err(wrong("its data isn't Direct3D's".into()))
        } else {
            Ok(())
        };
        let needed = is_known.and_then(|()| match pitch {
            None => needed(self.vendor, data, size).map_err(wrong),
            Some(pitch) => needed_in_rows(self.vendor, data, size, pitch).map_err(wrong),
        });
        let measured = needed.and_then(|needed| {
            let there = self.memory_of(*allocation, until)?;
            if there < needed && self.is_alone {
                return Err(wrong(format!("it has {there:#x} bytes of memory and needs {needed:#x}")));
            }
            Ok(Measured { there, needed, by_pixels: by_pixels(self.vendor, data, size) })
        });
        self.close(&opened)?;
        measured
    }

    /// By how much this process' share of the card's memory grows with it, and shrinks again without it. Direct3D and
    /// the card's driver have threads of their own here, and what they make or drop meanwhile counts too. So a number
    /// is only good if both ways give it, and if that happens a few times in a row. Nothing at all isn't a number: a
    /// card may give the memory back later than it's told to, and then the surface is still there in the next try.
    fn memory_of(&mut self, allocation: u32, until: Instant) -> Result<u64, Not> {
        let mut seen = None;
        let mut in_a_row = 0;
        for _ in 0..TRIES {
            if Instant::now() >= until {
                return Err(Not::Now("the card takes too long to say how large the surface is".into()));
            }
            let before = self.in_use()?;
            let (status, value, _) = self.driver.make_resident(self.paging.handle, &[allocation], 0);
            match status {
                Status::SUCCESS => {}
                PENDING => self.wait(value, until)?,
                _ => return Err(Not::Now(format!("the card has no room for the surface: {:#x}", status.0))),
            }
            let with_it = self.in_use()?;
            let gone = self.driver.evict(self.device, &[allocation], 0);
            gone.map_err(|status| failed("the surface doesn't leave the card's memory", status))?;
            let after = self.in_use()?;
            let (grown, dropped) = (with_it as i64 - before as i64, with_it as i64 - after as i64);
            self.tries.push((grown, dropped));
            let amount = u64::try_from(grown).ok().filter(|bytes| *bytes > 0 && grown == dropped);
            in_a_row = if amount.is_some() && amount == seen { in_a_row + 1 } else { 1 };
            seen = amount;
            if let Some(bytes) = amount.filter(|_| in_a_row == ENOUGH) {
                return Ok(bytes);
            }
            // A pause between the tries, so that they don't depend on each other.
            std::thread::sleep(BETWEEN);
        }
        Err(Not::Now("the surface's memory can't be told from what others here have".into()))
    }

    /// How much of the card's memory this process has, of its own and of the PC's.
    fn in_use(&self) -> Result<u64, Not> {
        let of = |kind| self.driver.memory_use(self.adapter, kind).map(|it| it.used);
        let both = of(D3DKMT_MEMORY_SEGMENT_GROUP_LOCAL)
            .and_then(|own| Ok(own + of(D3DKMT_MEMORY_SEGMENT_GROUP_NON_LOCAL)?));
        both.map_err(|status| failed("Windows doesn't count the card's memory", status))
    }

    fn wait(&self, value: u64, until: Instant) -> Result<(), Not> {
        let windows = |e: std::io::Error| Not::Failed(e.to_string());
        let done = Event::new().map_err(windows)?;
        let asked =
            self.driver.wait_on_cpu(self.device, &[self.paging.sync_object], &[value], false, done.handle());
        asked.map_err(|status| failed("Windows doesn't say when a surface is measured", status))?;
        while !done.is_signaled() && Instant::now() < until {
            wait_for_any([&done].into_iter(), Some(until)).map_err(windows)?;
        }
        if done.is_signaled() {
            Ok(())
        } else {
            Err(Not::Now("the card takes too long to make room for the surface".into()))
        }
    }
}

impl Drop for Measure {
    fn drop(&mut self) {
        // The process ends soon after this anyway.
        let _ = self.driver.destroy_paging_queue(self.paging.handle);
        let _ = self.driver.destroy_device(self.device);
        self.driver.close_adapter(self.adapter);
    }
}

fn software(luid: crate::Luid) -> Result<(Driver, u32), String> {
    use windows_sys::Wdk::Graphics::Direct3D as d3d;
    use windows_sys::Win32::Foundation::{LUID, NTSTATUS};
    type Open = unsafe extern "system" fn(*mut d3d::D3DKMT_OPENADAPTERFROMLUID) -> NTSTATUS;
    let number = LUID { LowPart: luid.low, HighPart: luid.high };
    let mut block = d3d::D3DKMT_OPENADAPTERFROMLUID { AdapterLuid: number, hAdapter: 0 };
    // Looked up only now, as the VMM's program would load the window system with it, which its jail doesn't have.
    // SAFETY: the function is of this type in Windows' header, and takes a block without pointers.
    let opened = unsafe {
        let open =
            late::function(windows::core::w!("gdi32.dll"), windows::core::s!("D3DKMTOpenAdapterFromLuid"));
        let open: Open = std::mem::transmute(open.map_err(|e| e.to_string())?);
        open(&mut block)
    };
    if opened < 0 {
        return Err(format!("Windows' renderer doesn't open: {opened:#x}"));
    }
    let windows = crate::kernel::Windows::load().map_err(|e| e.to_string())?;
    Ok((Driver::new(std::sync::Arc::new(windows)), block.hAdapter))
}

fn by_pixels(vendor: Option<Vendor>, data: &[u8], (_, height): Size) -> u64 {
    let pitch = vendor.and_then(|vendor| row_length(vendor, data)).unwrap_or(0);
    u64::from(pitch) * PIXEL as u64 * u64::from(height)
}

fn said(vendor: Option<Vendor>, data: &[u8]) -> String {
    if StandardRecord::parse(data).is_some() {
        return "nothing more".into();
    }
    match vendor {
        None => return "nothing more".into(),
        Some(Vendor::Nvidia) => {
            let layout = layout_in_words(Vendor::Nvidia, data);
            return layout.unwrap_or_else(|| "nothing that can be read".into());
        }
        Some(Vendor::Amd) => {}
    }
    match amd::allocation::parse(data) {
        Ok(read) => {
            let first = read.surfaces.first();
            let layout = first.map(|it| (it.pitch, it.format, it.swizzle_mode, it.width, it.height));
            format!("{:#x} bytes, and pitch, format, tiling, width and height {layout:?}", read.size)
        }
        Err(refused) => format!("nothing that can be read: {}", refused.0),
    }
}

/// How many rows of a picture with four bytes a pixel are in a tile. A tiled picture has whole tiles, so its last ones
/// may go on below it. The numbers are those of Linux' `dc_hw_types.h`, and a square of so many pixels is a tile's size.
fn rows_of_a_tile(tiling: u32) -> Option<u64> {
    Some(match tiling {
        0 => 1,
        1 => 8,
        // Up to RDNA 3 these are tiles of 256 bytes. From RDNA 4 on they are of 4, 64 and 256 KiB, which is not yet
        // tested. The larger ones count here, as the data doesn't say which card it's for.
        2 => 32,
        3 => 128,
        4 => 256,
        5..=7 | 21..=23 => 32,
        9..=11 | 17..=18 | 25..=27 => 128,
        // Of 256 KiB, or on RDNA 2 of a size that depends on the card and has no more rows.
        29..=31 => 256,
        _ => return None,
    })
}

/// How long the memory has to be for a picture of that size, by the driver's data, which has to say the same size.
fn needed(vendor: Option<Vendor>, data: &[u8], size: Size) -> Result<u64, String> {
    let (width, height) = size;
    let of_pixels = u64::from(width) * u64::from(height) * PIXEL as u64;
    let Some(vendor) = vendor else { return Ok(of_pixels) };
    let read = described(vendor, data).ok_or("the driver's data makes no sense")?;
    if (read.width, read.height) != size {
        let (there, high) = (read.width, read.height);
        return Err(format!("it's said to be {width}x{height}, and the driver's data says {there}x{high}"));
    }
    if let Some(record) = StandardRecord::parse(data) {
        return Ok(record.exact_size().max(of_pixels));
    }
    if vendor == Vendor::Nvidia {
        let rows = nvidia::allocation::rows(data).ok_or("the driver's data has a form that isn't known")?;
        return Ok(rows.bytes(u64::from(width) * PIXEL as u64)?.max(of_pixels));
    }
    let read = amd::allocation::parse(data).map_err(|refused| refused.0.to_owned())?;
    let surface = read.surfaces.first().ok_or("the driver's data has no surface")?;
    // The row length is in bytes.
    let (pitch, least_row) = (u64::from(surface.pitch), u64::from(width) * PIXEL as u64);
    if pitch < least_row {
        return Err(format!("the driver's data says {pitch:#x} bytes for a row of {least_row:#x}"));
    }
    let tiling = surface.swizzle_mode;
    let tile = rows_of_a_tile(tiling).ok_or_else(|| format!("tiling {tiling} isn't known"))?;
    let laid_out = pitch * u64::from(height).next_multiple_of(tile);
    if read.size < laid_out {
        return Err(format!("the driver's data says {:#x} bytes for one of {laid_out:#x}", read.size));
    }
    Ok(laid_out.max(of_pixels))
}

/// The same for one that has to have its rows in order and so far apart. Its driver's data says so for itself, and has to
/// agree. Windows' own renderer has none.
fn needed_in_rows(vendor: Option<Vendor>, data: &[u8], size: Size, pitch: u32) -> Result<u64, String> {
    let (width, height) = size;
    let wanted = InRows { size, pitch };
    if let Some(vendor) = vendor
        && in_rows(vendor, data) != Some(wanted)
    {
        let said = said(Some(vendor), data);
        return Err(format!(
            "it's said to be {width}x{height} in rows of {pitch} bytes, and its driver says {said}"
        ));
    }
    let bytes = bytes_in_rows(size, pitch);
    bytes.ok_or_else(|| format!("no card copies {width}x{height} in rows of {pitch} bytes"))
}

#[cfg(test)]
mod tests;
