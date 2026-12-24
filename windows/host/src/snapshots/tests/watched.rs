//! Whether anybody opens a file while something is done to a machine's disks.

use guesthouse_hcs::disk::{Kind, VirtualDisk, create_differencing_vhdx, create_vhdx};
use std::fs::{File, OpenOptions};
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::ptr::{null, null_mut};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use windows_sys::Win32::Foundation::{
    ERROR_IO_PENDING, ERROR_PIPE_LISTENING, GetLastError, INVALID_HANDLE_VALUE, WAIT_OBJECT_0,
};
use windows_sys::Win32::Storage::FileSystem::{FILE_FLAG_OVERLAPPED, PIPE_ACCESS_DUPLEX};
use windows_sys::Win32::System::IO::{CancelIoEx, DeviceIoControl, GetOverlappedResult, OVERLAPPED};
use windows_sys::Win32::System::Ioctl::FSCTL_REQUEST_OPLOCK_LEVEL_1;
use windows_sys::Win32::System::Pipes::{ConnectNamedPipe, CreateNamedPipeW, PIPE_NOWAIT};
use windows_sys::Win32::System::Threading::{CreateEventW, INFINITE, SetEvent, WaitForMultipleObjects};

use super::*;
use crate::windows::{RealDisks, disk_size_gb};

fn event() -> OwnedHandle {
    // SAFETY: no security attributes and no name. The handle is new and nobody else's.
    unsafe {
        let event = CreateEventW(null(), 1, 0, null());
        assert!(!event.is_null());
        OwnedHandle::from_raw_handle(event)
    }
}

/// Windows tells whoever has this lock on a file before anybody else opens it, and holds the other up until then.
struct Watched {
    was_opened: Arc<AtomicBool>,
    done: Arc<OwnedHandle>,
    watcher: Option<JoinHandle<()>>,
}

impl Watched {
    fn new(path: &Path) -> Self {
        let file = OpenOptions::new()
            .read(true)
            .share_mode(7)
            .custom_flags(FILE_FLAG_OVERLAPPED)
            .open(path)
            .unwrap();
        let (was_opened, done) = (Arc::new(AtomicBool::new(false)), Arc::new(event()));
        let (told, end, asked) = (was_opened.clone(), done.clone(), Arc::new(event()));
        let ready = asked.clone();
        let watcher = std::thread::spawn(move || Self::watch(file, &told, &end, &ready));
        wait_for(&[&asked]);
        Watched { was_opened, done, watcher: Some(watcher) }
    }

    fn watch(file: File, was_opened: &AtomicBool, done: &OwnedHandle, asked: &OwnedHandle) {
        let (broken, handle) = (event(), file.as_raw_handle());
        let mut request = OVERLAPPED { hEvent: broken.as_raw_handle(), ..Default::default() };
        let mut length = 0;
        // SAFETY: the request takes and gives no data, and stays here until it's over.
        unsafe {
            let code = FSCTL_REQUEST_OPLOCK_LEVEL_1;
            let given = DeviceIoControl(handle, code, null(), 0, null_mut(), 0, &mut length, &mut request);
            assert_eq!((given, GetLastError()), (0, ERROR_IO_PENDING), "somebody has it open");
            SetEvent(asked.as_raw_handle());
            if wait_for(&[&broken, done]) == 0 {
                was_opened.store(true, Ordering::SeqCst);
            } else {
                CancelIoEx(handle, &request);
                GetOverlappedResult(handle, &request, &mut length, 1);
            }
        }
        // Closing the file lets the other go on.
        drop(file);
    }

    fn was_opened(mut self) -> bool {
        self.end();
        self.was_opened.load(Ordering::SeqCst)
    }

    fn end(&mut self) {
        // SAFETY: our own event.
        unsafe { SetEvent(self.done.as_raw_handle()) };
        if let Some(watcher) = self.watcher.take() {
            watcher.join().unwrap();
        }
    }
}

impl Drop for Watched {
    fn drop(&mut self) {
        self.end();
    }
}

/// Waits for one of them, and says which.
fn wait_for(events: &[&OwnedHandle]) -> u32 {
    let handles: Vec<_> = events.iter().map(|event| event.as_raw_handle()).collect();
    // SAFETY: all of them are open for as long as this waits.
    unsafe { WaitForMultipleObjects(handles.len() as u32, handles.as_ptr(), 0, INFINITE) - WAIT_OBJECT_0 }
}

/// A pipe of ours, which knows whether anybody opened it.
struct Pipe {
    end: OwnedHandle,
}

impl Pipe {
    fn new(path: &str) -> Self {
        let own = path.replace(r"\\localhost\", r"\\.\");
        let text: Vec<u16> = own.encode_utf16().chain([0]).collect();
        // SAFETY: the name ends in a zero, and there are no security attributes. The handle is new.
        unsafe {
            let end =
                CreateNamedPipeW(text.as_ptr(), PIPE_ACCESS_DUPLEX, PIPE_NOWAIT, 1, 512, 512, 0, null());
            assert_ne!(end, INVALID_HANDLE_VALUE);
            Pipe { end: OwnedHandle::from_raw_handle(end) }
        }
    }

    fn was_opened(&self) -> bool {
        // SAFETY: the pipe is open and doesn't wait. The second only reads what the first left.
        unsafe {
            ConnectNamedPipe(self.end.as_raw_handle(), null_mut()) != 0
                || GetLastError() != ERROR_PIPE_LISTENING
        }
    }
}

/// A machine whose disk is on its second snapshot and has something of its own.
struct Real {
    root: PathBuf,
    disk: PathBuf,
}

impl Real {
    fn new(test: &str) -> Self {
        let root = std::env::temp_dir().join(format!("gh-real-watched-{test}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("machine")).unwrap();
        fs::create_dir_all(root.join("others")).unwrap();
        let disk = root.join("machine").join("win.vhdx");
        create_vhdx(&disk, 1 << 30).unwrap();
        take(&disk, "one", 1, &RealDisks).unwrap();
        take(&disk, "two", 2, &RealDisks).unwrap();
        Real { root, disk }
    }

    fn snapshot(&self, id: u64) -> PathBuf {
        snapshot_disk(&self.disk, id)
    }

    /// Has `file` be a disk made on `other`.
    fn put_on(&self, file: &Path, other: &Path) {
        fs::remove_file(file).unwrap();
        create_differencing_vhdx(file, other).unwrap();
    }
}

impl Drop for Real {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn reads_from(disk: &Path) -> PathBuf {
    VirtualDisk::open(disk, Kind::Vhdx).unwrap().parent().unwrap()
}

/// All that has to do with a machine's disk as the service starts, and then before the machine does.
fn starts(disk: &Path) -> [Result<(), String>; 4] {
    [
        repair(disk, &RealDisks).map(drop),
        disk_size_gb(disk).map(drop),
        repair(disk, &RealDisks).map(drop),
        hold_to_index(disk, &RealDisks),
    ]
}

#[test]
fn a_copy_that_a_disk_names_is_not_opened_and_the_right_one_is() {
    let m = Real::new("copy");
    let copy = m.root.join("others").join("copy.vhdx");
    for (file, on) in [(m.disk.clone(), m.snapshot(2)), (m.snapshot(2), m.snapshot(1))] {
        fs::copy(&on, &copy).unwrap();
        m.put_on(&file, &copy);
        let watched = Watched::new(&copy);
        assert_eq!(starts(&m.disk), [const { Ok(()) }; 4]);
        assert!(!watched.was_opened(), "{}", file.display());
        assert!(same_path(&reads_from(&file), &on));

        // Which is seen when it's as it was.
        m.put_on(&file, &copy);
        let watched = Watched::new(&copy);
        drop(VirtualDisk::open(&m.disk, Kind::Vhdx));
        assert!(watched.was_opened(), "{}", file.display());
        assert_eq!(starts(&m.disk), [const { Ok(()) }; 4]);
    }
}

/// It isn't one of the machine's by its identity, so the disk isn't told anything else, and isn't used.
#[test]
fn another_disk_that_a_disk_names_is_not_opened() {
    let m = Real::new("other");
    let other = m.root.join("others").join("other.vhdx");
    create_vhdx(&other, 1 << 30).unwrap();
    for file in [m.disk.clone(), m.snapshot(2)] {
        let good = fs::read(&file).unwrap();
        m.put_on(&file, &other);
        let bad = fs::read(&file).unwrap();
        let watched = Watched::new(&other);
        let [at_start, size, before, held] = starts(&m.disk);
        let done = [take(&m.disk, "three", 3, &RealDisks).map(drop), delete(&m.disk, 2, &RealDisks)];
        assert!(!watched.was_opened(), "{}", file.display());
        assert_eq!((at_start, before), (Ok(()), Ok(())), "{}", file.display());
        for refused in [size, held].into_iter().chain(done) {
            let said = refused.unwrap_err();
            assert!(said.contains("made on another disk"), "{said}");
        }
        assert!(fs::read(&file).unwrap() == bad, "{} was changed", file.display());
        fs::write(&file, good).unwrap();
    }
}

#[test]
fn nothing_else_that_a_disk_names_is_opened() {
    let m = Real::new("pipe");
    let near = m.root.join("others").join("near.vhdx");
    let near = near.to_str().unwrap();
    // As long as the path that is there, so that it fits in its place.
    let far = format!(r"\\localhost\pipe\gh{:0>1$}", std::process::id(), near.len() - 19);
    let pipe = Pipe::new(&far);
    let name = |file: &Path, on: &Path| {
        fs::copy(on, near).unwrap();
        m.put_on(file, Path::new(near));
        // Then only the path to the pipe leads anywhere.
        fs::remove_file(near).unwrap();
        let units = |text: &str| text.encode_utf16().flat_map(u16::to_le_bytes).collect::<Vec<u8>>();
        let (near, far) = (units(near), units(&far));
        let mut bytes = fs::read(file).unwrap();
        let places: Vec<usize> =
            (0..bytes.len() - near.len()).step_by(2).filter(|at| bytes[*at..].starts_with(&near)).collect();
        assert!(!places.is_empty());
        places.iter().for_each(|at| bytes[*at..][..far.len()].copy_from_slice(&far));
        fs::write(file, bytes).unwrap();
    };
    for (file, on) in [(m.disk.clone(), m.snapshot(2)), (m.snapshot(2), m.snapshot(1))] {
        name(&file, &on);
        assert_eq!(starts(&m.disk), [const { Ok(()) }; 4]);
        assert!(!pipe.was_opened(), "{}", file.display());
        assert!(same_path(&reads_from(&file), &on));
    }
    // Which is seen when it's as it was.
    name(&m.disk, &m.snapshot(2));
    drop(VirtualDisk::open(&m.disk, Kind::Vhdx));
    if !pipe.was_opened() {
        eprintln!("this Windows doesn't open it, so this shows nothing here");
    }
}
