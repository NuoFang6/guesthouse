// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Who may open a file with a secret in it.

use std::ffi::c_void;
use std::fs::{File, OpenOptions};
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::{Component, Path, Prefix};
use std::ptr::null_mut;
use std::time::{Duration, Instant};

use guesthouse_jail::windows::close_to_containers;
use windows_sys::Win32::Foundation::{
    ERROR_SHARING_VIOLATION, GENERIC_READ, GENERIC_WRITE, HANDLE, INVALID_HANDLE_VALUE, LocalFree,
};
use windows_sys::Win32::Security::Authorization::{
    ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows_sys::Win32::Security::{
    ACCESS_ALLOWED_ACE, ACE_HEADER, ACL, DACL_SECURITY_INFORMATION, GetAce, GetKernelObjectSecurity,
    GetSecurityDescriptorDacl, GetSecurityDescriptorOwner, GetTokenInformation, INHERIT_ONLY_ACE,
    OWNER_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID, SECURITY_ATTRIBUTES,
    TOKEN_APPCONTAINER_INFORMATION, TOKEN_INFORMATION_CLASS, TOKEN_QUERY, TOKEN_USER, TokenAppContainerSid,
    TokenUser,
};
use windows_sys::Win32::Storage::FileSystem::{
    CREATE_NEW, CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_ATTRIBUTE_REPARSE_POINT,
    FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES, FILE_READ_EA, FILE_SHARE_READ, FILE_TYPE_DISK,
    GetFileType, READ_CONTROL, SYNCHRONIZE,
};
use windows_sys::Win32::System::SystemServices::{
    ACCESS_ALLOWED_ACE_TYPE, ACCESS_ALLOWED_CALLBACK_ACE_TYPE, ACCESS_DENIED_ACE_TYPE,
    ACCESS_DENIED_CALLBACK_ACE_TYPE,
};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

const SYSTEM: &str = "S-1-5-18";
const ADMINISTRATORS: &str = "S-1-5-32-544";
/// Whoever the owner is.
const OWNER_RIGHTS: &str = "S-1-3-4";

/// Something Windows allocated for its caller to free.
struct Local(*mut c_void);

impl Drop for Local {
    fn drop(&mut self) {
        // SAFETY: allocated by Windows with LocalAlloc for whoever made this, and not used after it.
        unsafe { LocalFree(self.0) };
    }
}

/// The system, the administrators and the file's owner may do anything with a new file at `path`, and nobody
/// else may open it, whatever its folder would allow them.
pub fn create_secret(path: &Path) -> io::Result<File> {
    create_for(path, "D:P(A;;FA;;;SY)(A;;FA;;;BA)(A;;FA;;;OW)")
}

fn create_for(path: &Path, list: &str) -> io::Result<File> {
    let list: Vec<u16> = list.encode_utf16().chain([0]).collect();
    let mut descriptor: PSECURITY_DESCRIPTOR = null_mut();
    // SAFETY: the text ends in a zero. The descriptor is written to a place for it and is ours to free.
    let made = unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            list.as_ptr(),
            SDDL_REVISION_1,
            &raw mut descriptor,
            null_mut(),
        )
    };
    if made == 0 {
        return Err(io::Error::last_os_error());
    }
    let descriptor = Local(descriptor);
    let security = SECURITY_ATTRIBUTES {
        nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: descriptor.0,
        bInheritHandle: 0,
    };
    let path = full(path)?;
    // The list comes with the file. Set afterwards, somebody could have opened the file before, and a handle
    // from then stays good. Nor does another VM of this account get in while the file isn't finished.
    // SAFETY: the path ends in a zero, and it and the descriptor outlive the call.
    let handle = unsafe {
        CreateFileW(
            path.as_ptr(),
            GENERIC_READ | GENERIC_WRITE,
            0,
            &raw const security,
            CREATE_NEW,
            FILE_ATTRIBUTE_NORMAL | FILE_FLAG_OPEN_REPARSE_POINT,
            null_mut(),
        )
    };
    if handle == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: opened just now, and nobody else has it.
    on_a_disk(unsafe { File::from_raw_handle(handle.cast()) })
}

/// The last user of a state can take a moment to go, and a virus scanner to finish.
const LAST_USER_LEAVES: Duration = Duration::from_secs(2);
const LOOK_AGAIN: Duration = Duration::from_millis(50);

/// Opens the TPM's state at `path`, if nobody else may open it, see [`keep_for_us`]. Until it is closed no other VM
/// starts with it, and nobody can write to it or remove it. A link isn't followed.
pub fn open_alone(path: &Path) -> io::Result<File> {
    let end = Instant::now() + LAST_USER_LEAVES;
    let mut options = OpenOptions::new();
    options.read(true).write(true).share_mode(FILE_SHARE_READ).custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    let file = loop {
        match options.open(path) {
            Err(error) if error.raw_os_error() == Some(ERROR_SHARING_VIOLATION as i32) => {}
            other => break on_a_disk(other?)?,
        }
        if Instant::now() >= end {
            return Err(io::Error::new(
                io::ErrorKind::ResourceBusy,
                "the file is in use: another VM or program has it open. Stop that one first",
            ));
        }
        std::thread::sleep(LOOK_AGAIN);
    };
    keep_for_us(&file, path)?;
    Ok(file)
}

/// `file`, if it is one on a disk with all its data in it.
pub fn on_a_disk(file: File) -> io::Result<File> {
    // SAFETY: a live handle. Devices such as `CON` and pipes are files by name only.
    if unsafe { GetFileType(file.as_raw_handle().cast()) } != FILE_TYPE_DISK {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "not a file on a disk"));
    }
    if file.metadata()?.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "a link, or a file Windows keeps in another form, can't be used here",
        ));
    }
    Ok(file)
}

/// `path` for Windows, which only takes a long one in this form.
fn full(path: &Path) -> io::Result<Vec<u16>> {
    let path = std::path::absolute(path)?;
    let drive = matches!(path.components().next(), Some(Component::Prefix(first))
        if matches!(first.kind(), Prefix::Disk(_)));
    let start = if drive { r"\\?\" } else { "" };
    let mut wide: Vec<u16> = start.encode_utf16().chain(path.as_os_str().encode_wide()).collect();
    if wide.contains(&0) {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "a path can't have a zero in it"));
    }
    wide.push(0);
    Ok(wide)
}

/// Refuses a file at `path`, just opened as `file`, that anybody else may read or change than the system, the
/// administrators, the account this runs as and the container it runs in. One made by [`create_secret`] passes,
/// and a copy of it has the list of the folder it was copied to, which on most drives lets every account read
/// it.
///
/// A container's line stays in the list after its machine has ended, and after the machine has another ID. So a
/// machine that starts without one takes such lines out, and isn't refused for where it ran before. Whoever
/// starts one in a container has to do the same, as it can't from in there.
pub fn keep_for_us(file: &File, path: &Path) -> io::Result<()> {
    only_for(file, true)?;
    let checked = only_for(file, false);
    if checked.is_ok() || who_we_are()?.1.is_some() {
        return checked;
    }
    // The way there may lead through a link, as it may for whoever opened the file. Should it lead to another
    // file by now, this one still has its lines, and is refused.
    path.canonicalize().and_then(|path| close_to_containers(&path)).map_err(|error| {
        io::Error::new(error.kind(), format!("a container may open it, which can't be changed: {error}"))
    })?;
    only_for(file, false)
}

/// Refuses it if others may open it. With `or_containers` it passes if those are single containers.
fn only_for(file: &File, or_containers: bool) -> io::Result<()> {
    let mut room = security_of(file)?;
    let descriptor: PSECURITY_DESCRIPTOR = room.as_mut_ptr().cast();
    let (mut owner, mut list): (PSID, *mut ACL) = (null_mut(), null_mut());
    let (mut there, mut by_default) = (0, 0);
    // SAFETY: a descriptor from Windows, and places for what is asked for, which then points into it.
    let got = unsafe {
        GetSecurityDescriptorOwner(descriptor, &raw mut owner, &raw mut by_default) != 0
            && GetSecurityDescriptorDacl(descriptor, &raw mut there, &raw mut list, &raw mut by_default) != 0
    };
    if !got {
        return Err(io::Error::last_os_error());
    }
    let (account, container) = who_we_are()?;
    let ours = [SYSTEM, ADMINISTRATORS, &account];
    // SAFETY: Windows gave it, and the room it points into is still there. A null one is refused by Windows.
    let owner = unsafe { text(owner) }?;
    let refuse = |why: String| {
        let why = format!(
            "{why}, and with what is in it the guest's disk can be opened. To keep it to the system, the \
             administrators and you, run: icacls FILE /inheritance:r /grant:r *{SYSTEM}:F *{ADMINISTRATORS}:F \
             *{account}:F"
        );
        Err(io::Error::new(io::ErrorKind::PermissionDenied, why))
    };
    if !ours.contains(&owner.as_str()) {
        return refuse(format!("it belongs to another account ({owner})"));
    }
    if there == 0 || list.is_null() {
        return refuse("everybody may open it".into());
    }
    let mut others = Vec::new();
    // SAFETY: the list is in the descriptor.
    for n in 0..u32::from(unsafe { (*list).AceCount }) {
        let mut entry: *mut c_void = null_mut();
        // SAFETY: a list from Windows, and a place for the entry's address.
        if unsafe { GetAce(list, n, &raw mut entry) } == 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: every entry begins with this.
        let header = unsafe { entry.cast::<ACE_HEADER>().read() };
        let kind = u32::from(header.AceType);
        let takes = [ACCESS_DENIED_ACE_TYPE, ACCESS_DENIED_CALLBACK_ACE_TYPE].contains(&kind);
        if takes || u32::from(header.AceFlags) & INHERIT_ONLY_ACE != 0 {
            continue;
        }
        if ![ACCESS_ALLOWED_ACE_TYPE, ACCESS_ALLOWED_CALLBACK_ACE_TYPE].contains(&kind) {
            others.push(format!("an entry of kind {kind}"));
            continue;
        }
        let entry = entry.cast::<ACCESS_ALLOWED_ACE>();
        // SAFETY: both of these kinds have the rights and then the SID at the same place.
        let (rights, who) = unsafe { ((*entry).Mask, text((&raw mut (*entry).SidStart).cast())?) };
        // To see that it is there and who may open it is no harm.
        let harmless = SYNCHRONIZE | READ_CONTROL | FILE_READ_ATTRIBUTES | FILE_READ_EA;
        let known = ours.contains(&who.as_str())
            || who == OWNER_RIGHTS
            || container.as_ref() == Some(&who)
            || or_containers && is_one_container(&who);
        if rights & !harmless != 0 && !known {
            others.push(who);
        }
    }
    if others.is_empty() { Ok(()) } else { refuse(format!("others may open it ({})", others.join(", "))) }
}

/// Whether this is the SID of a single container, and not that of all of them.
fn is_one_container(sid: &str) -> bool {
    sid.strip_prefix("S-1-15-2-").is_some_and(|numbers| numbers.split('-').count() == 7)
}

/// The owner and the access list of `file`, in room that is aligned for the structures in them. This asks the
/// kernel and loads no library, which a VMM that has given up its rights couldn't.
fn security_of(file: &File) -> io::Result<Vec<u64>> {
    let what = OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION;
    let handle = file.as_raw_handle().cast();
    let mut size = 0;
    // SAFETY: a live handle. With no room given it only says how much it needs.
    unsafe { GetKernelObjectSecurity(handle, what, null_mut(), 0, &raw mut size) };
    let mut room = vec![0u64; (size as usize).div_ceil(8)];
    // SAFETY: a live handle, and the room has the size asked for.
    let got = unsafe { GetKernelObjectSecurity(handle, what, room.as_mut_ptr().cast(), size, &raw mut size) };
    if got == 0 { Err(io::Error::last_os_error()) } else { Ok(room) }
}

/// The account of this process, and the container it is in.
fn who_we_are() -> io::Result<(String, Option<String>)> {
    let mut token: HANDLE = null_mut();
    // SAFETY: the process's own handle needs no closing, and there is a place for the token's.
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &raw mut token) } == 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: opened just now, and nobody else has it.
    let token = unsafe { OwnedHandle::from_raw_handle(token.cast()) };
    let account = about(&token, TokenUser)?;
    // SAFETY: this is what Windows answers to that, and the SID is in the same room.
    let account = unsafe { text((*account.as_ptr().cast::<TOKEN_USER>()).User.Sid) }?;
    let container = about(&token, TokenAppContainerSid)?;
    // SAFETY: as above. It is null outside a container.
    let container = unsafe {
        let sid = (*container.as_ptr().cast::<TOKEN_APPCONTAINER_INFORMATION>()).TokenAppContainer;
        if sid.is_null() { None } else { Some(text(sid)?) }
    };
    Ok((account, container))
}

fn about(token: &OwnedHandle, what: TOKEN_INFORMATION_CLASS) -> io::Result<[u64; 32]> {
    // More than a structure with a pointer and the longest SID, and aligned for both.
    let mut room = [0u64; 32];
    let mut size = 0;
    // SAFETY: a live token, and the room has the size given.
    let got = unsafe {
        GetTokenInformation(
            token.as_raw_handle().cast(),
            what,
            room.as_mut_ptr().cast(),
            size_of_val(&room) as u32,
            &raw mut size,
        )
    };
    if got == 0 { Err(io::Error::last_os_error()) } else { Ok(room) }
}

/// # Safety
///
/// `sid` points to a whole SID.
unsafe fn text(sid: PSID) -> io::Result<String> {
    let mut text = null_mut();
    // SAFETY: a whole SID by contract, and a place for the text's address.
    if unsafe { ConvertSidToStringSidW(sid, &raw mut text) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let _text = Local(text.cast());
    // SAFETY: Windows ended the text in a zero.
    Ok(unsafe { read(text) })
}

/// # Safety
///
/// `text` ends in a zero.
unsafe fn read(text: *const u16) -> String {
    // SAFETY: up to its zero, by contract.
    let length = (0..).take_while(|&n| unsafe { *text.add(n) } != 0).count();
    // SAFETY: as many as were just counted.
    String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(text, length) })
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows_sys::Win32::Foundation::ERROR_SHARING_VIOLATION;
    use windows_sys::Win32::Security::Authorization::ConvertSecurityDescriptorToStringSecurityDescriptorW;

    fn access_list(file: &File) -> String {
        let mut room = security_of(file).unwrap();
        let (mut text, mut length) = (null_mut(), 0);
        // SAFETY: a descriptor from Windows. The text is allocated for us to free.
        let made = unsafe {
            ConvertSecurityDescriptorToStringSecurityDescriptorW(
                room.as_mut_ptr().cast(),
                SDDL_REVISION_1,
                DACL_SECURITY_INFORMATION,
                &raw mut text,
                &raw mut length,
            )
        };
        assert_ne!(made, 0, "{}", io::Error::last_os_error());
        let _text = Local(text.cast());
        // SAFETY: Windows ended the text in a zero.
        unsafe { read(text) }
    }

    #[test]
    fn a_secret_file_takes_nothing_from_its_folder() {
        let folder = tempfile::tempdir().unwrap();
        let plain = File::create(folder.path().join("plain")).unwrap();
        assert!(!access_list(&plain).starts_with("D:P"), "a plain file has its folder's list");

        let path = folder.path().join("secret");
        let secret = create_secret(&path).unwrap();
        assert_eq!(access_list(&secret), "D:P(A;;FA;;;SY)(A;;FA;;;BA)(A;;FA;;;OW)");
        only_for(&secret, false).unwrap();
        // Not even its owner, as long as it is being written.
        let busy = File::open(&path).unwrap_err().raw_os_error();
        assert_eq!(busy, Some(ERROR_SHARING_VIOLATION as i32));
        drop(secret);
        File::options().read(true).write(true).open(&path).expect("its owner still can");
        assert_eq!(create_secret(&path).unwrap_err().kind(), io::ErrorKind::AlreadyExists);
    }

    #[test]
    fn a_secret_file_can_be_deep_in_folders_but_never_a_device() {
        let folder = tempfile::tempdir().unwrap();
        let mut deep = folder.path().canonicalize().unwrap();
        while deep.as_os_str().len() < 300 {
            deep.push("a folder with a long name");
        }
        std::fs::create_dir_all(&deep).unwrap();
        // Without the prefix that `canonicalize` puts there.
        let plain = deep.join("secret").to_str().unwrap().trim_start_matches(r"\\?\").to_owned();
        create_secret(Path::new(&plain)).unwrap();
        assert!(deep.join("secret").exists());
        create_secret(Path::new("NUL")).unwrap_err();
    }

    #[test]
    fn a_container_that_a_machine_no_longer_runs_in_is_let_at_its_secret_no_more() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("secret");
        const OWN: &str = "D:P(A;;FA;;;SY)(A;;FA;;;BA)(A;;FA;;;OW)";
        let containers = "(A;;FA;;;S-1-15-2-1-2-3-4-5-6-7)(A;;FR;;;S-1-15-2-7-6-5-4-3-2-1)";
        let file = create_for(&path, &format!("{OWN}{containers}")).unwrap();
        let refused = only_for(&file, false).unwrap_err().to_string();
        assert!(refused.contains("(S-1-15-2-1-2-3-4-5-6-7, S-1-15-2-7-6-5-4-3-2-1)"), "{refused}");
        // If its path leads to another file by now, this one isn't taken for it.
        let other = folder.path().join("other");
        create_secret(&other).unwrap();
        keep_for_us(&file, &other).unwrap_err();
        for _ in 0..2 {
            keep_for_us(&file, &path).unwrap();
            assert_eq!(access_list(&file), OWN);
        }
    }

    #[test]
    fn a_file_that_others_may_open_is_not_for_us_alone() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("file");
        let checked = |list: &str| {
            let file = create_for(&path, list).unwrap();
            let before = access_list(&file);
            let checked = keep_for_us(&file, &path);
            assert_eq!(access_list(&file), before);
            drop(file);
            std::fs::remove_file(&path).unwrap();
            checked.map_err(|error| {
                assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
                error.to_string()
            })
        };
        let (account, container) = who_we_are().unwrap();
        assert_eq!(container, None);
        const OWN: &str = "D:P(A;;FA;;;SY)(A;;FA;;;BA)(A;;FA;;;OW)";
        checked(&format!("{OWN}(A;;FA;;;{account})")).unwrap();
        // What takes rights away, or shows nothing of the data.
        for fine in ["(D;;FA;;;BG)", "(A;;0x120088;;;WD)"] {
            checked(&format!("{OWN}{fine}")).unwrap();
        }
        // Users, everybody and all containers.
        for (rights, who, sid) in [
            ("FR", "BU", "S-1-5-32-545"),
            ("FW", "BU", "S-1-5-32-545"),
            ("0x1", "WD", "S-1-1-0"),
            ("WD", "WD", "S-1-1-0"),
            ("GR", "AU", "S-1-5-11"),
            ("FR", "AC", "S-1-15-2-1"),
        ] {
            let why = checked(&format!("{OWN}(A;;{rights};;;{who})")).unwrap_err();
            assert!(why.contains(&format!("others may open it ({sid})")), "{rights} {who}: {why}");
        }
        // With somebody else's, a container's line stays there too.
        checked(&format!("{OWN}(A;;FR;;;BU)(A;;FA;;;S-1-15-2-1-2-3-4-5-6-7)")).unwrap_err();
        assert!(checked("D:NO_ACCESS_CONTROL").unwrap_err().contains("everybody"));
        let windows = std::env::var_os("SystemRoot").unwrap();
        let kernel = File::open(Path::new(&windows).join(r"System32\kernel32.dll")).unwrap();
        assert!(only_for(&kernel, true).unwrap_err().to_string().contains("belongs to another account"));
    }
}
