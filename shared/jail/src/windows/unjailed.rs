//! Starting a program that has no jail, for what can't work in one. The standard library's way hands down
//! every handle of this process that may be inherited, whoever made it.

use super::*;

/// Starts `program` with `arguments`, and with `handles` as the only ones it gets of this process. There
/// has to be one at least. Gives the process, which nothing ends when this is dropped.
pub fn start_unjailed(program: &Path, arguments: &[&OsStr], handles: Handles) -> io::Result<OwnedHandle> {
    let inherited: Vec<RawHandle> =
        unique([&handles.stdin, &handles.stdout, &handles.stderr].into_iter().flatten());
    for &handle in &inherited {
        // SAFETY: the handle is open, as an OwnedHandle the caller moved in.
        check(unsafe { SetHandleInformation(handle, HANDLE_FLAG_INHERIT, HANDLE_FLAG_INHERIT) })?;
    }
    let attributes = AttributeList::new(1)?;
    attributes.set(
        PROC_THREAD_ATTRIBUTE_HANDLE_LIST,
        inherited.as_ptr(),
        size_of_val(inherited.as_slice()),
    )?;

    // SAFETY: an all-zero STARTUPINFOEXW is valid, and the fields used are set below.
    let mut startup: STARTUPINFOEXW = unsafe { zeroed() };
    startup.StartupInfo.cb = size_of::<STARTUPINFOEXW>() as u32;
    startup.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
    startup.StartupInfo.hStdInput = raw(&handles.stdin);
    startup.StartupInfo.hStdOutput = raw(&handles.stdout);
    startup.StartupInfo.hStdError = raw(&handles.stderr);
    startup.lpAttributeList = attributes.list;

    let application = wide(program.as_os_str())?;
    let mut command_line = wide(&command_line(program.as_os_str(), arguments))?;
    // SAFETY: an all-zero PROCESS_INFORMATION is valid for the call to fill.
    let mut started: PROCESS_INFORMATION = unsafe { zeroed() };
    // SAFETY: both strings end in a zero and outlive the call, the command line is writable as the call
    // needs, and the startup information and its attribute list are filled above.
    check(unsafe {
        CreateProcessW(
            application.as_ptr(),
            command_line.as_mut_ptr(),
            null(),
            null(),
            1,
            EXTENDED_STARTUPINFO_PRESENT | DETACHED_PROCESS,
            null(),
            null(),
            &raw const startup.StartupInfo,
            &mut started,
        )
    })?;
    // SAFETY: CreateProcessW gave both handles to this process, to own.
    let (process, _thread) = unsafe {
        (OwnedHandle::from_raw_handle(started.hProcess), OwnedHandle::from_raw_handle(started.hThread))
    };
    Ok(process)
}
