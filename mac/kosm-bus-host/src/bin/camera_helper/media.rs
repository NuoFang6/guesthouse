// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! The PC's first camera through Media Foundation. Windows says beside the clock that a program uses it, and in its
//! privacy settings which.
//!
//! It takes the pictures as the camera has them. Windows would convert them too, but with a graphics card if it
//! likes, and what the guest gets is quickly made.

use super::picture::{Format, Layout};
use super::serve::{Camera, Raw, Stream};
use std::ptr::null_mut;
use std::slice;
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::Duration;

use windows::Win32::Foundation::ERROR_MOD_NOT_FOUND;
use windows::Win32::Media::MediaFoundation::{
    IMFActivate, IMFAttributes, IMFMediaEvent, IMFMediaSource, IMFMediaType, IMFSample, IMFSourceReader,
    IMFSourceReaderCallback, IMFSourceReaderCallback_Impl, MF_DEVSOURCE_ATTRIBUTE_FRIENDLY_NAME,
    MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE, MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_GUID, MF_MT_DEFAULT_STRIDE,
    MF_MT_FRAME_RATE, MF_MT_FRAME_SIZE, MF_MT_SUBTYPE, MF_READWRITE_DISABLE_CONVERTERS,
    MF_SOURCE_READER_ASYNC_CALLBACK, MF_SOURCE_READER_FIRST_VIDEO_STREAM, MF_VERSION, MFCreateAttributes,
    MFCreateSourceReaderFromMediaSource, MFEnumDeviceSources, MFSTARTUP_LITE, MFShutdown, MFStartup,
    MFVideoFormat_NV12, MFVideoFormat_YUY2,
};
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoTaskMemFree, CoUninitialize};
use windows::Win32::System::LibraryLoader::{LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW};
use windows::core::{Error, HRESULT, PCWSTR, PWSTR, Ref, Result, w};
use windows_core::implement;

const STREAM: u32 = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;
/// No camera has so many kinds of pictures.
const MOST_KINDS: u32 = 1024;
/// `MF_SOURCE_READERF_ERROR` and `MF_SOURCE_READERF_ENDOFSTREAM`.
const OVER: u32 = 1 | 2;
/// `MF_SOURCE_READERF_NATIVEMEDIATYPECHANGED` and `MF_SOURCE_READERF_CURRENTMEDIATYPECHANGED`.
const CHANGED: u32 = 0x10 | 0x20;
/// The camera gives more pictures than the guest takes. One with fewer than these a second looks broken.
const FEWEST_A_SECOND: u32 = 10;

/// Windows' libraries for this, which an N edition has only with Microsoft's Media Feature Pack, and a Windows Server
/// only as a feature. This program starts without them (`build.rs`).
const LIBRARIES: [PCWSTR; 3] = [w!("mf.dll"), w!("mfplat.dll"), w!("mfreadwrite.dll")];

/// Loads them from Windows' own folder. A call into one that isn't there would end this program.
fn load() -> Result<()> {
    for library in LIBRARIES {
        // SAFETY: the name ends in a zero, and it's Windows' own library. It stays, as nothing gives it back.
        unsafe { LoadLibraryExW(library, None, LOAD_LIBRARY_SEARCH_SYSTEM32)? };
    }
    Ok(())
}

/// COM and Media Foundation on this thread.
struct Media;

impl Media {
    fn new() -> Result<Self> {
        load()?;
        // SAFETY: the thread is ours. The calls that undo these are in `drop`, on the same thread, as this isn't
        // `Send`.
        unsafe {
            CoInitializeEx(None, COINIT_MULTITHREADED).ok()?;
            MFStartup(MF_VERSION, MFSTARTUP_LITE).inspect_err(|_| CoUninitialize())?;
        }
        Ok(Self)
    }
}

impl Drop for Media {
    fn drop(&mut self) {
        // SAFETY: matches the calls in `new`. All that was made with them is gone before.
        unsafe {
            let _ = MFShutdown();
            CoUninitialize();
        }
    }
}

/// What Media Foundation says of a picture, with its bytes.
type Arrived = Result<(u32, Vec<u8>)>;

/// What a camera's pictures wait in, one at a time.
#[derive(Default)]
struct Inbox {
    arrived: Mutex<Option<Arrived>>,
    there: Condvar,
}

/// Hears of each picture, on a thread of Windows'.
#[implement(IMFSourceReaderCallback)]
struct Arrivals(Arc<Inbox>);

impl IMFSourceReaderCallback_Impl for Arrivals_Impl {
    fn OnReadSample(
        &self,
        status: HRESULT,
        _: u32,
        flags: u32,
        _: i64,
        sample: Ref<IMFSample>,
    ) -> Result<()> {
        let picture = status.ok().and_then(|()| Ok((flags, sample.as_ref().map_or(Ok(Vec::new()), bytes)?)));
        *self.0.arrived.lock().unwrap_or_else(PoisonError::into_inner) = Some(picture);
        self.0.there.notify_one();
        Ok(())
    }

    fn OnFlush(&self, _: u32) -> Result<()> {
        Ok(())
    }

    fn OnEvent(&self, _: u32, _: Ref<IMFMediaEvent>) -> Result<()> {
        Ok(())
    }
}

fn bytes(sample: &IMFSample) -> Result<Vec<u8>> {
    // SAFETY: the buffer is held through all of this, and between `Lock` and `Unlock` the memory has the length that
    // the first says.
    unsafe {
        let buffer = sample.ConvertToContiguousBuffer()?;
        let (mut at, mut length) = (null_mut(), 0);
        buffer.Lock(&raw mut at, None, Some(&raw mut length))?;
        let copy =
            if at.is_null() { Vec::new() } else { slice::from_raw_parts(at, length as usize).to_vec() };
        buffer.Unlock()?;
        Ok(copy)
    }
}

/// The PC's cameras. That opens none of them.
fn all() -> Result<Vec<IMFActivate>> {
    let (mut found, mut count) = (null_mut(), 0);
    // SAFETY: the places for the list and its length outlive the call. The list is Windows', which says how long it
    // is. Each entry is taken out of it once, and the memory given back after that.
    unsafe {
        let mut wanted = None;
        MFCreateAttributes(&raw mut wanted, 1)?;
        let wanted = wanted.ok_or_else(Error::empty)?;
        wanted
            .SetGUID(&MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE, &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_GUID)?;
        MFEnumDeviceSources(&wanted, &raw mut found, &raw mut count)?;
        if found.is_null() {
            return Ok(Vec::new());
        }
        let cameras = (0..count as usize).filter_map(|n| found.add(n).read()).collect();
        CoTaskMemFree(Some(found.cast()));
        Ok(cameras)
    }
}

fn name(camera: &IMFActivate) -> String {
    let (mut name, mut length) = (PWSTR::null(), 0);
    let key = &MF_DEVSOURCE_ATTRIBUTE_FRIENDLY_NAME;
    // SAFETY: the places for the name and its length outlive the call. The name is ours to give back once it's copied.
    unsafe {
        if camera.GetAllocatedString(key, &raw mut name, &raw mut length).is_err() || name.is_null() {
            return "the camera".into();
        }
        let copy = String::from_utf16_lossy(name.as_wide());
        CoTaskMemFree(Some(name.as_ptr().cast()));
        copy
    }
}

/// The names of the PC's cameras, none of which this opens.
pub fn names() -> std::result::Result<Vec<String>, String> {
    let _media = Media::new().map_err(in_words)?;
    Ok(all().map_err(in_words)?.iter().map(name).collect())
}

fn halves(kind: &IMFMediaType, key: &windows::core::GUID) -> Result<(u32, u32)> {
    // SAFETY: a plain question to an object that is held.
    let both = unsafe { kind.GetUINT64(key)? };
    Ok(((both >> 32) as u32, both as u32))
}

/// How the pictures of this kind are laid out, or nothing for a kind that can't be read here, such as a compressed
/// one.
fn format(kind: &IMFMediaType) -> Option<Format> {
    // SAFETY: a plain question to an object that is held.
    let layout = match unsafe { kind.GetGUID(&MF_MT_SUBTYPE).ok()? } {
        layout if layout == MFVideoFormat_YUY2 => Layout::Yuy2,
        layout if layout == MFVideoFormat_NV12 => Layout::Nv12,
        _ => return None,
    };
    let (width, height) = halves(kind, &MF_MT_FRAME_SIZE).ok()?;
    // SAFETY: as above.
    let stride = match unsafe { kind.GetUINT32(&MF_MT_DEFAULT_STRIDE) } {
        // A negative one is of a picture that is upside down, which neither layout ever is.
        Ok(stride) => Some(usize::try_from(stride as i32).ok()?),
        Err(_) => None,
    };
    Format::new(layout, width as usize, height as usize, stride)
}

/// What is best to take: the guest's size or the next larger one, or else the largest, and of these the one with the
/// fewest pictures a second that are enough.
fn preference(format: &Format, a_second: u32) -> impl Ord + use<> {
    let points = format.width * format.height;
    let guests = kosm_bus_host::camera::WIDTH * kosm_bus_host::camera::HEIGHT;
    let size = if points >= guests { (0, points) } else { (1, usize::MAX - points) };
    let speed = if a_second >= FEWEST_A_SECOND { (0, a_second) } else { (1, u32::MAX - a_second) };
    (speed.0, size, speed.1)
}

/// The pictures of one source, which come only as they are asked for.
struct Pictures {
    // In this order, as they end.
    reader: IMFSourceReader,
    source: Option<IMFMediaSource>,
    inbox: Arc<Inbox>,
    is_asked: bool,
    format: Format,
    _media: Media,
}

impl Pictures {
    fn attributes(inbox: &Arc<Inbox>) -> Result<IMFAttributes> {
        let callback: IMFSourceReaderCallback = Arrivals(Arc::clone(inbox)).into();
        let mut attributes = None;
        // SAFETY: the place for the new object outlives the call, and the object is held for the others.
        unsafe {
            MFCreateAttributes(&raw mut attributes, 2)?;
            let attributes = attributes.ok_or_else(Error::empty)?;
            attributes.SetUnknown(&MF_SOURCE_READER_ASYNC_CALLBACK, &callback)?;
            attributes.SetUINT32(&MF_READWRITE_DISABLE_CONVERTERS, 1)?;
            Ok(attributes)
        }
    }

    fn of(
        media: Media,
        reader: IMFSourceReader,
        source: Option<IMFMediaSource>,
        inbox: Arc<Inbox>,
    ) -> std::result::Result<Self, String> {
        // From here on its end is seen to.
        let first = Format { layout: Layout::Yuy2, width: 2, height: 2, stride: 4 };
        let mut pictures = Self { reader, source, inbox, is_asked: false, format: first, _media: media };
        let kinds = (0..MOST_KINDS).map_while(|n| {
            // SAFETY: a plain question to an object that is held.
            unsafe { pictures.reader.GetNativeMediaType(STREAM, n).ok() }
        });
        let best = kinds
            .filter_map(|kind| {
                let format = format(&kind)?;
                let (pictures, seconds) = halves(&kind, &MF_MT_FRAME_RATE).unwrap_or((30, 1));
                Some((preference(&format, pictures / seconds.max(1)), kind))
            })
            .min_by(|(one, _), (other, _)| one.cmp(other));
        let (_, kind) = best.ok_or("it has only compressed pictures, which this can't read")?;
        // SAFETY: the kind is one that this reader named.
        unsafe { pictures.reader.SetCurrentMediaType(STREAM, None, &kind) }.map_err(in_words)?;
        pictures.look_again()?;
        Ok(pictures)
    }

    /// Asks which kind of pictures come now.
    fn look_again(&mut self) -> std::result::Result<(), String> {
        // SAFETY: a plain question to an object that is held.
        let kind = unsafe { self.reader.GetCurrentMediaType(STREAM) }.map_err(in_words)?;
        self.format = format(&kind).ok_or("its pictures are of a kind that this can't read")?;
        Ok(())
    }
}

impl Stream for Pictures {
    fn next(&mut self, patience: Duration) -> std::result::Result<Option<Raw>, String> {
        if !self.is_asked {
            // SAFETY: with a callback it has no places to fill in.
            unsafe { self.reader.ReadSample(STREAM, 0, None, None, None, None) }.map_err(in_words)?;
            self.is_asked = true;
        }
        let arrived = self.inbox.arrived.lock().unwrap_or_else(PoisonError::into_inner);
        let waited = self.inbox.there.wait_timeout_while(arrived, patience, |arrived| arrived.is_none());
        let arrived = waited.unwrap_or_else(PoisonError::into_inner).0.take();
        let Some(arrived) = arrived else { return Ok(None) };
        self.is_asked = false;
        let (flags, bytes) = arrived.map_err(in_words)?;
        if flags & OVER != 0 {
            return Err("it has no more pictures".into());
        }
        if flags & CHANGED != 0 {
            self.look_again()?;
        }
        // One without a picture only says that something happened.
        Ok((!bytes.is_empty()).then_some(Raw { format: self.format, bytes }))
    }
}

impl Drop for Pictures {
    fn drop(&mut self) {
        if let Some(source) = &self.source {
            // This is what turns the camera off, whoever still holds the source.
            // SAFETY: the source is held, and nothing of it is used after this.
            let _ = unsafe { source.Shutdown() };
        }
    }
}

/// What Windows says of it, with a word on what a person can do about the most likely one.
fn in_words(error: Error) -> String {
    const ACCESS_DENIED: HRESULT = HRESULT(0x8007_0005_u32 as i32);
    if error.code() == ACCESS_DENIED {
        return "Windows doesn't let programs have it, which is in Settings, Privacy & security, Camera"
            .into();
    }
    if error.code() == ERROR_MOD_NOT_FOUND.to_hresult() {
        return "this Windows has no media features".into();
    }
    format!("{} ({:#010x})", error.message(), error.code().0)
}

/// The first camera Windows names, opened anew for each use.
pub struct First;

impl Camera for First {
    fn open(&mut self) -> std::result::Result<Box<dyn Stream>, String> {
        let media = Media::new().map_err(in_words)?;
        let cameras = all().map_err(in_words)?;
        let camera = cameras.first().ok_or("this PC has none")?;
        // SAFETY: the camera is one that Windows just named, and all objects are held while they are used.
        let source: IMFMediaSource = unsafe { camera.ActivateObject() }.map_err(in_words)?;
        let inbox = Arc::<Inbox>::default();
        let made = Pictures::attributes(&inbox)
            // SAFETY: as above.
            .and_then(|attributes| unsafe { MFCreateSourceReaderFromMediaSource(&source, &attributes) });
        let reader = made.map_err(|error| {
            // SAFETY: as in `Pictures`' own end, which it doesn't come to.
            let _ = unsafe { source.Shutdown() };
            in_words(error)
        })?;
        // Before Media Foundation ends, which it does with a source that is refused.
        drop(cameras);
        Ok(Box::new(Pictures::of(media, reader, Some(source), inbox)?))
    }
}

#[cfg(test)]
#[path = "media_tests.rs"]
mod tests;
