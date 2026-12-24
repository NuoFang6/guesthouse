//! What a jail gives a program that opens a user's own files for another, such as those in the folders that the user
//! shares with a guest. What the guest says is for that other one to read, in a container.
//!
//! No container can hold it: a file lets a container in only if its access list names it, and these are the user's
//! files, whose lists are nobody's to change. So it runs as the user, and Windows refuses it what it refuses the
//! user. It's less of the user than that: it has no privileges but the one to pass through folders, it's in the
//! Administrators group only for what that group is denied, and it's of no higher integrity than a program that
//! wasn't elevated. It starts nothing itself, has no windows, and runs no code but its own. Beside that Windows
//! takes it for the user, so it should be small and be told little.
//!
//! It's never the system. Whoever starts it for a user has that user's token, and it runs in the session of whoever
//! starts it: all that is in one job has to be in one session.

use super::{Handles, Jail, Jailed, Runs, check, machine, token_information};
use std::ffi::OsStr;
use std::io::{self, ErrorKind};
use std::mem::size_of;
use std::os::windows::io::{AsRawHandle, BorrowedHandle, FromRawHandle, OwnedHandle};
use std::path::Path;
use std::ptr::{null, null_mut};
use windows_sys::Win32::Foundation::HANDLE;
use windows_sys::Win32::Security::{
    CreateWellKnownSid, DuplicateTokenEx, GetSidSubAuthority, GetSidSubAuthorityCount, IsWellKnownSid,
    SECURITY_MAX_SID_SIZE, SID_AND_ATTRIBUTES, SecurityImpersonation, SetTokenInformation,
    TOKEN_ADJUST_DEFAULT, TOKEN_ADJUST_SESSIONID, TOKEN_ASSIGN_PRIMARY, TOKEN_DUPLICATE,
    TOKEN_MANDATORY_LABEL, TOKEN_QUERY, TOKEN_USER, TokenIntegrityLevel, TokenPrimary, TokenSessionId,
    TokenUser, WinBuiltinAdministratorsSid, WinLocalServiceSid, WinLocalSystemSid, WinMediumLabelSid,
    WinNetworkServiceSid,
};

/// The integrity of a program that wasn't elevated, as in Windows' SDK.
const MEDIUM: u32 = 0x2000;
/// In `SID_AND_ATTRIBUTES`, for an integrity level, as in Windows' SDK.
const SE_GROUP_INTEGRITY: u32 = 0x20;

/// Whose files a program is to serve.
#[derive(Debug, Clone, Copy)]
pub enum User<'a> {
    /// Whoever runs this process.
    Own,
    /// Whoever has this token, which has to be open to be queried and duplicated. Only a service may start programs
    /// for others.
    Of(BorrowedHandle<'a>),
}

impl Jail {
    /// A jail for a program that serves a user's files, see [`Jail::memory_limit`] for the limit. It's started with
    /// [`Jail::spawn_as`].
    pub fn for_users_files(memory_limit: usize) -> Self {
        // The name is of no container. There is none.
        Jail { runs: Runs::UsersFiles, ..Jail::new("guesthouse.files").memory_limit(memory_limit) }
    }

    /// Starts a program as `user`. As with [`Jail::spawn_with`], each of `more` keeps its number.
    pub fn spawn_as(
        &self,
        user: User<'_>,
        program: &Path,
        arguments: &[&OsStr],
        handles: Handles,
        more: Vec<OwnedHandle>,
    ) -> io::Result<Jailed> {
        if self.runs != Runs::UsersFiles {
            return Err(io::Error::new(ErrorKind::InvalidInput, "this jail is of no user"));
        }
        self.start(Some(token(user)?), program, arguments, handles, more)
    }
}

/// The user's token with as little left of the user as their files need.
fn token(user: User<'_>) -> io::Result<OwnedHandle> {
    const RIGHTS: u32 =
        TOKEN_DUPLICATE | TOKEN_ASSIGN_PRIMARY | TOKEN_QUERY | TOKEN_ADJUST_DEFAULT | TOKEN_ADJUST_SESSIONID;
    let whole = match user {
        // Windows lets one that isn't a service start a program with a token made of its own in a single step.
        User::Own => super::own_token(RIGHTS)?,
        User::Of(token) => {
            let mut primary: HANDLE = null_mut();
            // SAFETY: the token is open, no attributes are given, and `primary` is a place for a handle.
            check(unsafe {
                let (raw, level) = (token.as_raw_handle(), SecurityImpersonation);
                DuplicateTokenEx(raw, RIGHTS, null(), level, TokenPrimary, &mut primary)
            })?;
            // SAFETY: DuplicateTokenEx gave the handle to this process, to own.
            unsafe { OwnedHandle::from_raw_handle(primary) }
        }
    };
    if is_a_service(&whole)? {
        return Err(io::Error::new(ErrorKind::PermissionDenied, "the system's own accounts share no files"));
    }
    let less = machine::less_of(&whole, WinBuiltinAdministratorsSid)?;
    if integrity(&less)? > MEDIUM {
        lower(&less)?;
    }
    let here = session(&super::own_token(TOKEN_QUERY)?)?;
    // Only the system may change it, and only for the system is it ever another.
    if session(&less)? != here {
        // SAFETY: the token is open, and what it's given is a session's number.
        check(unsafe {
            let size = size_of::<u32>() as u32;
            SetTokenInformation(less.as_raw_handle(), TokenSessionId, (&raw const here).cast(), size)
        })?;
    }
    Ok(less)
}

fn session(token: &OwnedHandle) -> io::Result<u32> {
    // The buffer is of longer numbers, and this one comes first in it.
    Ok(token_information(token, TokenSessionId)?[0] as u32)
}

fn is_a_service(token: &OwnedHandle) -> io::Result<bool> {
    let found = token_information(token, TokenUser)?;
    // SAFETY: Windows filled the buffer with this structure, and the SID that it leads to is behind it there.
    Ok(unsafe {
        let sid = (*found.as_ptr().cast::<TOKEN_USER>()).User.Sid;
        [WinLocalSystemSid, WinLocalServiceSid, WinNetworkServiceSid]
            .into_iter()
            .any(|which| IsWellKnownSid(sid, which) != 0)
    })
}

fn integrity(token: &OwnedHandle) -> io::Result<u32> {
    let found = token_information(token, TokenIntegrityLevel)?;
    // SAFETY: as in `is_a_service`. The level is the last part of the SID, of which it has one at least.
    Ok(unsafe {
        let sid = (*found.as_ptr().cast::<TOKEN_MANDATORY_LABEL>()).Label.Sid;
        *GetSidSubAuthority(sid, u32::from(*GetSidSubAuthorityCount(sid)).saturating_sub(1))
    })
}

fn lower(token: &OwnedHandle) -> io::Result<()> {
    let mut medium = [0u32; SECURITY_MAX_SID_SIZE as usize / size_of::<u32>()];
    let mut size = SECURITY_MAX_SID_SIZE;
    // SAFETY: the buffer is as long as said, which is enough for any SID.
    check(unsafe {
        CreateWellKnownSid(WinMediumLabelSid, null_mut(), medium.as_mut_ptr().cast(), &mut size)
    })?;
    let label = TOKEN_MANDATORY_LABEL {
        Label: SID_AND_ATTRIBUTES { Sid: medium.as_mut_ptr().cast(), Attributes: SE_GROUP_INTEGRITY },
    };
    let size = (size_of_val(&label) + size_of_val(&medium)) as u32;
    // SAFETY: the token is open, and the label and the SID that it points to are readable.
    check(unsafe {
        SetTokenInformation(token.as_raw_handle(), TokenIntegrityLevel, (&raw const label).cast(), size)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::windows::io::AsHandle;
    use windows_sys::Win32::Security::{TokenGroups, TokenPrivileges};

    const ADMINISTRATORS: &str = "S-1-5-32-544";
    /// `SE_GROUP_USE_FOR_DENY_ONLY`, as in Windows' SDK.
    const FOR_DENY_ONLY: u32 = 0x10;

    /// Both ways the user is the one who runs this. Another one's token takes the system's rights to get.
    #[test]
    fn it_is_the_user_with_nothing_of_an_administrator() {
        let own = super::super::own_token(TOKEN_QUERY | TOKEN_DUPLICATE).unwrap();
        for user in [User::Own, User::Of(own.as_handle())] {
            let less = token(user).unwrap();
            let name = |token| {
                let found = token_information(token, TokenUser).unwrap();
                // SAFETY: as in `is_a_service`.
                machine::text(unsafe { (*found.as_ptr().cast::<TOKEN_USER>()).User.Sid }).unwrap()
            };
            assert_eq!(name(&less), name(&own));
            let groups = machine::groups(&less, TokenGroups).unwrap();
            let administrators = groups.iter().find(|(group, _)| group == ADMINISTRATORS);
            assert!(administrators.is_none_or(|(_, good_for)| good_for & FOR_DENY_ONLY != 0));
            assert!(integrity(&less).unwrap() <= MEDIUM);
            assert_eq!(session(&less).unwrap(), session(&own).unwrap());
            // The one is that to pass through folders. The count comes first.
            assert_eq!(token_information(&less, TokenPrivileges).unwrap()[0] as u32, 1);
        }
    }

    #[test]
    fn a_jail_for_files_starts_nothing_without_a_user_and_no_other_with_one() {
        let program = std::env::current_exe().unwrap();
        let kind = |started: io::Result<Jailed>| started.unwrap_err().kind();
        let files = Jail::for_users_files(1 << 20);
        assert_eq!(kind(files.spawn(&program, &[], Handles::default())), ErrorKind::InvalidInput);
        let machine = Jail::for_machine(1, 1 << 20);
        let started = machine.spawn_as(User::Own, &program, &[], Handles::default(), Vec::new());
        assert_eq!(kind(started), ErrorKind::InvalidInput);
    }
}
