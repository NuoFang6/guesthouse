//! What a process that already runs can take from itself, for one that has to open what it works with
//! before it can do without. It is less than [`super::Jail`] gives. The process stays its user's, so it can
//! still read what the user can, and nothing here changes that: Windows settles who a process is when it
//! starts. Whoever says that a process is confined this way has to say that too.
//!
//! Each part is read back from Windows after it is set, and none can be taken back from inside.

use std::io;
use std::mem::size_of;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::ptr::{null, null_mut};
use windows_sys::Win32::Foundation::HANDLE;
use windows_sys::Win32::Security::{
    AdjustTokenPrivileges, CreateWellKnownSid, GetSidSubAuthority, GetTokenInformation, LUID_AND_ATTRIBUTES,
    SE_PRIVILEGE_REMOVED, SECURITY_MAX_SID_SIZE, SID_AND_ATTRIBUTES, SetTokenInformation, TOKEN_ACCESS_MASK,
    TOKEN_ADJUST_DEFAULT, TOKEN_ADJUST_PRIVILEGES, TOKEN_INFORMATION_CLASS, TOKEN_MANDATORY_LABEL,
    TOKEN_PRIVILEGES, TOKEN_QUERY, TokenIntegrityLevel, TokenPrivileges, WinUntrustedLabelSid,
};
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, IsProcessInJob, JOB_OBJECT_LIMIT_ACTIVE_PROCESS,
    JOB_OBJECT_NET_RATE_CONTROL_ENABLE, JOB_OBJECT_NET_RATE_CONTROL_MAX_BANDWIDTH,
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JOBOBJECT_NET_RATE_CONTROL_INFORMATION, JOBOBJECTINFOCLASS,
    JobObjectExtendedLimitInformation, JobObjectNetRateControlInformation, SetInformationJobObject,
};
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, GetProcessMitigationPolicy, OpenProcessToken, PROCESS_MITIGATION_POLICY,
    ProcessChildProcessPolicy, ProcessDynamicCodePolicy, ProcessExtensionPointDisablePolicy,
    ProcessImageLoadPolicy, ProcessSignaturePolicy, ProcessStrictHandleCheckPolicy,
    ProcessSystemCallDisablePolicy, SetProcessMitigationPolicy,
};

/// The first flag of most policies is the policy itself, as in Windows' SDK.
const ON: u32 = 1;
/// No libraries from a share or from a file of low integrity, and System32's before others of their name.
const IMAGE_LOADS: u32 = 0b111;
/// The process stops when it uses a handle that isn't valid, and that can't be turned off again.
const RAISE_AND_STAY: u32 = 0b11;
/// The least a job can be held to, in bytes a second. 0 is no limit.
const NEXT_TO_NOTHING: u64 = 1;
/// The integrity level that has none below it.
const UNTRUSTED: u32 = 0;
/// In `SID_AND_ATTRIBUTES`, for a token's integrity level, as in Windows' SDK.
const SE_GROUP_INTEGRITY: u32 = 0x20;

/// One thing a process gives up.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Part {
    /// It starts no other program, by policy and by a job with room for one process.
    Programs,
    /// It makes no memory executable, and changes none that is.
    NewCode,
    /// It loads no library but those Microsoft signed, from this PC's own disks.
    OthersLibraries,
    /// Nothing is loaded into it for the sake of a window, a keyboard or a network provider.
    Extensions,
    /// It makes no win32k calls. Windows refuses this one once `user32.dll` is loaded.
    WindowSystem,
    /// Using a handle that isn't valid stops it. Closing one doesn't.
    BadHandles,
    /// It has no privileges, not even those every user has.
    Privileges,
    /// Windows' packet scheduler lets one byte a second through from it to other computers, so no new
    /// connection comes about. It isn't a wall: this PC itself stays in reach, and so does what a UDP socket
    /// made before this talks to. A network card without the scheduler isn't held to it.
    OtherComputers,
    /// It is of untrusted integrity, so it can change nothing it hasn't opened yet: no file, no registry
    /// key, no other process's memory, no pipe.
    Changes,
}

impl Part {
    /// In the order in which they are given up. The last is last because the process can't change itself
    /// after it either.
    pub const ALL: [Part; 9] = [
        Part::Programs,
        Part::NewCode,
        Part::OthersLibraries,
        Part::Extensions,
        Part::WindowSystem,
        Part::BadHandles,
        Part::Privileges,
        Part::OtherComputers,
        Part::Changes,
    ];

    /// What the process can't do without it, for a log.
    pub fn name(self) -> &'static str {
        match self {
            Part::Programs => "start programs",
            Part::NewCode => "make code",
            Part::OthersLibraries => "load others' libraries",
            Part::Extensions => "take extensions",
            Part::WindowSystem => "call the window system",
            Part::BadHandles => "use bad handles",
            Part::Privileges => "use privileges",
            Part::OtherComputers => "connect to other computers",
            Part::Changes => "change files, the registry or other processes",
        }
    }

    fn give_up(self) -> io::Result<()> {
        match self {
            Part::Programs => {
                policy(ProcessChildProcessPolicy, ON)?;
                let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
                limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_ACTIVE_PROCESS;
                limits.BasicLimitInformation.ActiveProcessLimit = 1;
                // SAFETY: the class goes with the structure.
                unsafe { enter_job(JobObjectExtendedLimitInformation, &limits) }
            }
            Part::NewCode => policy(ProcessDynamicCodePolicy, ON),
            Part::OthersLibraries => {
                policy(ProcessSignaturePolicy, ON)?;
                policy(ProcessImageLoadPolicy, IMAGE_LOADS)
            }
            Part::Extensions => policy(ProcessExtensionPointDisablePolicy, ON),
            Part::WindowSystem => policy(ProcessSystemCallDisablePolicy, ON),
            Part::BadHandles => policy(ProcessStrictHandleCheckPolicy, RAISE_AND_STAY),
            Part::Privileges => remove_privileges(),
            Part::OtherComputers => {
                let limit = JOBOBJECT_NET_RATE_CONTROL_INFORMATION {
                    MaxBandwidth: NEXT_TO_NOTHING,
                    ControlFlags: JOB_OBJECT_NET_RATE_CONTROL_ENABLE
                        | JOB_OBJECT_NET_RATE_CONTROL_MAX_BANDWIDTH,
                    DscpTag: 0,
                };
                // SAFETY: the class goes with the structure.
                unsafe { enter_job(JobObjectNetRateControlInformation, &limit) }
            }
            Part::Changes => distrust(),
        }
    }
}

/// Gives up `parts`, for good and for the whole process, whichever of its threads asks. Goes on when one
/// fails, and returns those that did.
pub fn give_up(parts: &[Part]) -> Vec<(Part, io::Error)> {
    let wanted = Part::ALL.into_iter().filter(|part| parts.contains(part));
    wanted.filter_map(|part| part.give_up().err().map(|error| (part, error))).collect()
}

/// Turns the policy's `flags` on, and makes sure that they are.
fn policy(policy: PROCESS_MITIGATION_POLICY, flags: u32) -> io::Result<()> {
    let mut now: u32 = 0;
    // SAFETY: each of these policies is one 32-bit word of flags, which is what both buffers are, and the
    // pseudo-handle for this process needs no closing.
    unsafe {
        super::check(SetProcessMitigationPolicy(policy, (&raw const flags).cast(), size_of::<u32>()))?;
        let process = GetCurrentProcess();
        super::check(GetProcessMitigationPolicy(process, policy, (&raw mut now).cast(), size_of::<u32>()))?;
    }
    took(now & flags == flags)
}

fn took(is_so: bool) -> io::Result<()> {
    if is_so { Ok(()) } else { Err(io::Error::other("Windows said yes and didn't do it")) }
}

/// Puts this process in a new job with this one limit, inside of any it is in. The job lasts as long as the
/// process, and with its only handle closed nothing can change it.
///
/// # Safety
/// `T` must be the structure that `class` is described with.
unsafe fn enter_job<T>(class: JOBOBJECTINFOCLASS, limit: &T) -> io::Result<()> {
    // SAFETY: no security attributes and no name.
    let job = unsafe { CreateJobObjectW(null(), null()) };
    if job.is_null() {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: CreateJobObjectW gave the handle to this process, to own.
    let job = unsafe { OwnedHandle::from_raw_handle(job) };
    let (raw, limit) = (job.as_raw_handle(), std::ptr::from_ref(limit).cast());
    let mut inside = 0;
    // SAFETY: the job is open, the limit is what the caller promised, and `inside` is a place for the answer.
    unsafe {
        super::check(SetInformationJobObject(raw, class, limit, size_of::<T>() as u32))?;
        super::check(AssignProcessToJobObject(raw, GetCurrentProcess()))?;
        super::check(IsProcessInJob(GetCurrentProcess(), raw, &mut inside))?;
    }
    took(inside != 0)
}

fn own_token(access: TOKEN_ACCESS_MASK) -> io::Result<OwnedHandle> {
    let mut token: HANDLE = null_mut();
    // SAFETY: the pseudo-handle for this process needs no closing, and `token` is a place for one.
    super::check(unsafe { OpenProcessToken(GetCurrentProcess(), access, &mut token) })?;
    // SAFETY: OpenProcessToken gave the handle to this process, to own.
    Ok(unsafe { OwnedHandle::from_raw_handle(token) })
}

/// What Windows says of the token. In words, so that each of its structures is aligned in them.
fn token_information(token: &OwnedHandle, class: TOKEN_INFORMATION_CLASS) -> io::Result<Vec<u64>> {
    let mut size = 0;
    // SAFETY: asking only for the size, with no buffer. It fails, as it should, saying how much.
    unsafe { GetTokenInformation(token.as_raw_handle(), class, null_mut(), 0, &mut size) };
    let mut buffer = vec![0u64; (size as usize).div_ceil(size_of::<u64>())];
    // SAFETY: the buffer is at least `size` bytes.
    super::check(unsafe {
        GetTokenInformation(token.as_raw_handle(), class, buffer.as_mut_ptr().cast(), size, &mut size)
    })?;
    Ok(buffer)
}

fn remove_privileges() -> io::Result<()> {
    let token = own_token(TOKEN_ADJUST_PRIVILEGES | TOKEN_QUERY)?;
    let mut held = token_information(&token, TokenPrivileges)?;
    let list: *mut TOKEN_PRIVILEGES = held.as_mut_ptr().cast();
    // SAFETY: Windows filled the buffer with this structure, and as many entries in it as it counts. The
    // call only reads them, as nothing is asked for in return.
    super::check(unsafe {
        let entries = (&raw mut (*list).Privileges).cast::<LUID_AND_ATTRIBUTES>();
        for index in 0..(*list).PrivilegeCount as usize {
            (*entries.add(index)).Attributes = SE_PRIVILEGE_REMOVED;
        }
        AdjustTokenPrivileges(token.as_raw_handle(), 0, list, 0, null_mut(), null_mut())
    })?;
    let left = token_information(&token, TokenPrivileges)?;
    // SAFETY: as above.
    took(unsafe { (*left.as_ptr().cast::<TOKEN_PRIVILEGES>()).PrivilegeCount } == 0)
}

fn distrust() -> io::Result<()> {
    let token = own_token(TOKEN_ADJUST_DEFAULT | TOKEN_QUERY)?;
    let mut size = SECURITY_MAX_SID_SIZE;
    let mut sid = [0u32; SECURITY_MAX_SID_SIZE as usize / size_of::<u32>()];
    let sid = sid.as_mut_ptr().cast();
    // SAFETY: the buffer is as long as said, which is enough for any SID.
    super::check(unsafe { CreateWellKnownSid(WinUntrustedLabelSid, null_mut(), sid, &mut size) })?;
    let label =
        TOKEN_MANDATORY_LABEL { Label: SID_AND_ATTRIBUTES { Sid: sid, Attributes: SE_GROUP_INTEGRITY } };
    // SAFETY: the class goes with the structure, and the SID that it names is still there.
    super::check(unsafe {
        SetTokenInformation(
            token.as_raw_handle(),
            TokenIntegrityLevel,
            (&raw const label).cast(),
            size_of::<TOKEN_MANDATORY_LABEL>() as u32,
        )
    })?;
    let now = token_information(&token, TokenIntegrityLevel)?;
    // SAFETY: Windows filled the buffer with this structure and the SID that it names. An integrity level's
    // SID has one number after its authority, the level.
    let level = unsafe {
        let label = now.as_ptr().cast::<TOKEN_MANDATORY_LABEL>();
        *GetSidSubAuthority((*label).Label.Sid, 0)
    };
    took(level == UNTRUSTED)
}
