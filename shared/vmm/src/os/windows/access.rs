// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Who may open a file with a secret in it.

use std::fs::{File, OpenOptions};
use std::io;
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::AsRawHandle;
use std::path::Path;
use std::ptr::null_mut;

use windows_sys::Win32::Foundation::{GENERIC_READ, GENERIC_WRITE, LocalFree};
use windows_sys::Win32::Security::Authorization::{
    ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows_sys::Win32::Security::{
    DACL_SECURITY_INFORMATION, PROTECTED_DACL_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR,
    SetKernelObjectSecurity,
};
use windows_sys::Win32::Storage::FileSystem::WRITE_DAC;
use windows_sys::core::w;

use crate::os::open_nofollow;

/// The system, the administrators and the file's owner may do anything with a new file at `path`, and nobody
/// else may open it, whatever its folder would allow them.
pub fn create_secret(path: &Path) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true).access_mode(GENERIC_READ | GENERIC_WRITE | WRITE_DAC);
    // Nobody gets in before the access list is there. A handle from then would stay good.
    options.share_mode(0);
    let file = open_nofollow(&mut options, path)?;
    if let Err(error) = keep_others_out(&file) {
        drop(file);
        // Made just now, by this call, and still empty.
        let _ = std::fs::remove_file(path);
        return Err(error);
    }
    Ok(file)
}

fn keep_others_out(file: &File) -> io::Result<()> {
    let mut descriptor: PSECURITY_DESCRIPTOR = null_mut();
    // SAFETY: the text ends in a zero. The descriptor is written to a place for it and is ours to free.
    let made = unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            w!("D:P(A;;FA;;;SY)(A;;FA;;;BA)(A;;FA;;;OW)"),
            SDDL_REVISION_1,
            &raw mut descriptor,
            null_mut(),
        )
    };
    if made == 0 {
        return Err(io::Error::last_os_error());
    }
    let what = DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION;
    // SAFETY: a live handle that may change the access list, and a descriptor Windows has just made.
    let set = unsafe { SetKernelObjectSecurity(file.as_raw_handle().cast(), what, descriptor) };
    let error = (set == 0).then(io::Error::last_os_error);
    // SAFETY: allocated by the call above, and not used after this.
    unsafe { LocalFree(descriptor) };
    error.map_or(Ok(()), Err)
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows_sys::Win32::Security::Authorization::ConvertSecurityDescriptorToStringSecurityDescriptorW;
    use windows_sys::Win32::Security::GetKernelObjectSecurity;

    fn access_list(file: &File) -> String {
        let handle = file.as_raw_handle().cast();
        let mut size = 0;
        // SAFETY: with no room given it only says how much it needs.
        unsafe {
            GetKernelObjectSecurity(handle, DACL_SECURITY_INFORMATION, null_mut(), 0, &raw mut size);
        }
        // Aligned for the structures in it.
        let mut room = vec![0u64; (size as usize).div_ceil(8)];
        let descriptor: PSECURITY_DESCRIPTOR = room.as_mut_ptr().cast();
        // SAFETY: the room is of the size asked for.
        let got = unsafe {
            GetKernelObjectSecurity(handle, DACL_SECURITY_INFORMATION, descriptor, size, &raw mut size)
        };
        assert_ne!(got, 0, "{}", io::Error::last_os_error());
        let (mut text, mut length) = (null_mut(), 0);
        // SAFETY: a descriptor from Windows. The text is allocated for us to free.
        let made = unsafe {
            ConvertSecurityDescriptorToStringSecurityDescriptorW(
                descriptor,
                SDDL_REVISION_1,
                DACL_SECURITY_INFORMATION,
                &raw mut text,
                &raw mut length,
            )
        };
        assert_ne!(made, 0, "{}", io::Error::last_os_error());
        // SAFETY: `length` is how many characters Windows wrote there.
        let list = String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(text, length as usize) });
        // SAFETY: allocated by the call above, and not used after this.
        unsafe { LocalFree(text.cast()) };
        list.trim_end_matches('\0').to_owned()
    }

    #[test]
    fn a_secret_file_takes_nothing_from_its_folder() {
        let folder = tempfile::tempdir().unwrap();
        let plain = File::create(folder.path().join("plain")).unwrap();
        assert!(!access_list(&plain).starts_with("D:P"), "a plain file has its folder's list");

        let path = folder.path().join("secret");
        let secret = create_secret(&path).unwrap();
        assert_eq!(access_list(&secret), "D:P(A;;FA;;;SY)(A;;FA;;;BA)(A;;FA;;;OW)");
        drop(secret);
        File::options().read(true).write(true).open(&path).expect("its owner still can");
        assert_eq!(create_secret(&path).unwrap_err().kind(), io::ErrorKind::AlreadyExists);
    }
}
