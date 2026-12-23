// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Removing a file through the handle that has it open. A process that has confined itself can't do it by the
//! file's name any more, as that opens the file once more.

use std::fs::{File, OpenOptions};
use std::io;
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::AsRawHandle;

use windows_sys::Win32::Foundation::GENERIC_WRITE;
use windows_sys::Win32::Storage::FileSystem::{
    DELETE, FILE_DISPOSITION_FLAG_DELETE, FILE_DISPOSITION_FLAG_POSIX_SEMANTICS, FILE_DISPOSITION_INFO,
    FILE_DISPOSITION_INFO_EX, FILE_INFO_BY_HANDLE_CLASS, FileDispositionInfo, FileDispositionInfoEx,
    SetFileInformationByHandle,
};

/// Have a file that these options open be one to write to and to remove.
pub fn make_removable(options: &mut OpenOptions) -> &mut OpenOptions {
    options.access_mode(GENERIC_WRITE | DELETE)
}

/// Closes a file that was opened as [`make_removable`] says, and takes it away. Its name is free at once, also
/// while somebody still reads it, where the file system has that.
pub fn remove_opened(file: File) -> io::Result<()> {
    let flags = FILE_DISPOSITION_FLAG_DELETE | FILE_DISPOSITION_FLAG_POSIX_SEMANTICS;
    let at_once = FILE_DISPOSITION_INFO_EX { Flags: flags };
    // FAT hasn't, and removes it once nobody has it open.
    set(&file, FileDispositionInfoEx, &at_once)
        .or_else(|_| set(&file, FileDispositionInfo, &FILE_DISPOSITION_INFO { DeleteFile: true }))
}

fn set<T>(file: &File, class: FILE_INFO_BY_HANDLE_CLASS, information: &T) -> io::Result<()> {
    let size = size_of::<T>() as u32;
    // SAFETY: a live handle, and Windows reads as many bytes as the structure has, which both callers give for its
    // class.
    let ok = unsafe {
        SetFileInformationByHandle(
            file.as_raw_handle().cast(),
            class,
            std::ptr::from_ref(information).cast(),
            size,
        )
    };
    if ok == 0 { Err(io::Error::last_os_error()) } else { Ok(()) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_goes_by_its_handle_also_while_it_is_read() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("file");
        let open = || make_removable(File::options().create(true).write(true).truncate(false)).open(&path);
        let first = open().unwrap();
        let _reader = File::open(&path).unwrap();
        remove_opened(first).unwrap();
        assert!(!path.exists());
        // Another one of its name has nothing to do with it.
        drop(open().unwrap());
        assert!(path.exists());
        // Without the right to it, nothing goes.
        assert!(remove_opened(File::open(&path).unwrap()).is_err() && path.exists());
    }
}
