//! What a process that already runs can take from itself, for one that has to open what it works with
//! before it can do without. It is less than [`super::Jail`] gives. The process stays its user's, so it can
//! still read what the user can, and nothing here changes that: Windows settles who a process is when it
//! starts. It can also put a reparse point, which is what Windows' links are, on each file that it has open
//! to write, and have Windows ask other computers for the address of a name. Whoever says that a process is
//! confined this way has to say that too. In a container of [`super::Jail::for_machine`] it can do none of it.
//!
//! Each part is read back from Windows after it is set, and none can be taken back from inside.

use std::io;
use std::mem::size_of;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicBool, Ordering};
use windows_sys::Win32::Security::{
    AdjustTokenPrivileges, CreateWellKnownSid, GetSidSubAuthority, LUID_AND_ATTRIBUTES, SE_PRIVILEGE_REMOVED,
    SECURITY_MAX_SID_SIZE, SID_AND_ATTRIBUTES, SetTokenInformation, TOKEN_ADJUST_DEFAULT,
    TOKEN_ADJUST_PRIVILEGES, TOKEN_MANDATORY_LABEL, TOKEN_PRIVILEGES, TOKEN_QUERY, TokenIntegrityLevel,
    TokenPrivileges, WinUntrustedLabelSid,
};
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, IsProcessInJob, JOB_OBJECT_LIMIT_ACTIVE_PROCESS,
    JOB_OBJECT_NET_RATE_CONTROL_ENABLE, JOB_OBJECT_NET_RATE_CONTROL_MAX_BANDWIDTH,
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JOBOBJECT_NET_RATE_CONTROL_INFORMATION, JOBOBJECTINFOCLASS,
    JobObjectExtendedLimitInformation, JobObjectNetRateControlInformation, SetInformationJobObject,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, GetProcessMitigationPolicy, PROCESS_MITIGATION_POLICY, ProcessChildProcessPolicy,
    ProcessDynamicCodePolicy, ProcessExtensionPointDisablePolicy, ProcessImageLoadPolicy,
    ProcessSignaturePolicy, ProcessStrictHandleCheckPolicy, ProcessSystemCallDisablePolicy,
    SetProcessMitigationPolicy,
};
use windows_sys::core::w;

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
    /// It makes no win32k calls. It has to be asked for before `user32.dll` is loaded: a thread that has made
    /// one can go on with them.
    WindowSystem,
    /// Using a handle that isn't valid stops it. Closing one doesn't.
    BadHandles,
    /// It has no privileges, not even those every user has.
    Privileges,
    /// Windows' packet scheduler lets one byte a second through from it to other computers, so no new
    /// connection comes about. It isn't a wall: this PC itself stays in reach, and so does what a UDP socket
    /// made before this talks to. So does Windows' DNS service, which asks other computers whatever name it is
    /// asked for. A network card without the scheduler isn't held to it.
    OtherComputers,
    /// It is of untrusted integrity, so it can change nothing it hasn't opened yet: no file, no registry
    /// key, no other process's memory, and it can write to no pipe. It can still read a pipe that the user
    /// may, and change the files that it has open, their being files included.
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

    /// What the process can't do without it, for a log that has them in one line with commas between them.
    pub fn name(self) -> &'static str {
        match self {
            Part::Programs => "start programs",
            Part::NewCode => "make code",
            Part::OthersLibraries => "load others' libraries",
            Part::Extensions => "take extensions",
            Part::WindowSystem => "call the window system",
            Part::BadHandles => "use bad handles",
            Part::Privileges => "use privileges",
            Part::OtherComputers => "connect to other computers by itself",
            Part::Changes => "change what it has not opened",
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
            Part::WindowSystem => no_window_system(),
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

/// Turns the policy's `flags` on, unless whoever started this process did, and makes sure that they are.
fn policy(policy: PROCESS_MITIGATION_POLICY, flags: u32) -> io::Result<()> {
    if policy_flags(policy)? & flags == flags {
        return Ok(());
    }
    // SAFETY: each of these policies is one 32-bit word of flags, which is what the buffer is.
    super::check(unsafe { SetProcessMitigationPolicy(policy, (&raw const flags).cast(), size_of::<u32>()) })?;
    took(policy_flags(policy)? & flags == flags)
}

/// Windows refuses the policy only to a thread that has called win32k itself. Asked from another one it says
/// yes, and the first still makes windows. A library that calls it does so on whichever thread loads it, so
/// one that is there counts as a call. The policy is still asked for then, for the threads to come. It is on from
/// then on, so that the process has to remember that it came too late.
fn no_window_system() -> io::Result<()> {
    static TOO_LATE: AtomicBool = AtomicBool::new(false);
    let already = policy_flags(ProcessSystemCallDisablePolicy)? & ON != 0;
    // SAFETY: names of libraries that end in a zero, which are only looked for.
    let used = [w!("user32.dll"), w!("win32u.dll")]
        .into_iter()
        .any(|name| !unsafe { GetModuleHandleW(name) }.is_null());
    // Before the policy is on, for another thread that finds it so.
    if used && !already {
        TOO_LATE.store(true, Ordering::SeqCst);
    }
    policy(ProcessSystemCallDisablePolicy, ON)?;
    if TOO_LATE.load(Ordering::SeqCst) { Err(io::Error::other("it has used it already")) } else { Ok(()) }
}

fn policy_flags(policy: PROCESS_MITIGATION_POLICY) -> io::Result<u32> {
    let mut now: u32 = 0;
    // SAFETY: as above, and the pseudo-handle for this process needs no closing.
    super::check(unsafe {
        GetProcessMitigationPolicy(GetCurrentProcess(), policy, (&raw mut now).cast(), size_of::<u32>())
    })?;
    Ok(now)
}

fn took(is_so: bool) -> io::Result<()> {
    if is_so { Ok(()) } else { Err(io::Error::other("Windows said yes and didn't do it")) }
}

/// Puts this process in a job with the limits of [`super::Jail`]'s, for one that is started into another session than
/// its starter's: it starts no program, gets at no clipboard and no other program's windows, and may allocate no more
/// than `memory` bytes.
pub fn limit_itself(memory: usize) -> io::Result<()> {
    enter(&super::job(memory, 1, 0)?)
}

/// Puts this process in `job`, for as long as it runs.
fn enter(job: &OwnedHandle) -> io::Result<()> {
    let mut inside = 0;
    // SAFETY: the job is open, the pseudo-handle needs no closing, and `inside` is a place for the answer.
    unsafe {
        super::check(AssignProcessToJobObject(job.as_raw_handle(), GetCurrentProcess()))?;
        super::check(IsProcessInJob(GetCurrentProcess(), job.as_raw_handle(), &mut inside))?;
    }
    took(inside != 0)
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
    let limit = std::ptr::from_ref(limit).cast();
    // SAFETY: the job is open, and the limit is what the caller promised.
    super::check(unsafe {
        SetInformationJobObject(job.as_raw_handle(), class, limit, size_of::<T>() as u32)
    })?;
    enter(&job)
}

fn remove_privileges() -> io::Result<()> {
    let token = super::own_token(TOKEN_ADJUST_PRIVILEGES | TOKEN_QUERY)?;
    let mut held = super::token_information(&token, TokenPrivileges)?;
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
    let left = super::token_information(&token, TokenPrivileges)?;
    // SAFETY: as above.
    took(unsafe { (*left.as_ptr().cast::<TOKEN_PRIVILEGES>()).PrivilegeCount } == 0)
}

fn distrust() -> io::Result<()> {
    let token = super::own_token(TOKEN_ADJUST_DEFAULT | TOKEN_QUERY)?;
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
    let now = super::token_information(&token, TokenIntegrityLevel)?;
    // SAFETY: Windows filled the buffer with this structure and the SID that it names. An integrity level's
    // SID has one number after its authority, the level.
    let level = unsafe {
        let label = now.as_ptr().cast::<TOKEN_MANDATORY_LABEL>();
        *GetSidSubAuthority((*label).Label.Sid, 0)
    };
    took(level == UNTRUSTED)
}
