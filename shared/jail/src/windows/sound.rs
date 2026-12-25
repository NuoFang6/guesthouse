//! What a jail gives the program that plays a machine's sound, which reads what the guest plays.
//!
//! It runs as whoever hears it, in their session, which the service that starts it isn't in. Each machine's has a
//! container of its own, as [`machine`](super::machine) has.
//!
//! The program itself has no right to Windows' audio service. It's handed a token that has, opens the speaker by
//! that, and gives it up before it reads the first byte of the guest's ([`ToPlay`]). The stream goes on without it,
//! and can be stopped and started. Another one can't be opened, so where there is another speaker the program ends
//! and is started again.
//!
//! Windows' libraries for sound need the window system, so that stays. The program puts itself in a job, as its
//! starter's session isn't its own ([`limit_itself`](super::from_inside::limit_itself)).

use super::{Container, Jail, OwnAccess, Runs, check, machine};
use std::io;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::ptr::{null, null_mut};
use std::sync::Arc;
use windows_sys::Win32::Foundation::HANDLE;
use windows_sys::Win32::Security::{
    DuplicateTokenEx, RevertToSelf, SecurityImpersonation, TOKEN_IMPERSONATE, TOKEN_QUERY, TokenImpersonation,
};
use windows_sys::Win32::System::Threading::SetThreadToken;

/// COM, which is the way to the audio service, and the registry, where COM looks its classes up.
pub(super) const CAPABILITIES: [&str; 2] = ["lpacCom", "registryRead"];
/// What the audio service lets a less privileged container in by.
const TO_OPEN: [&str; 1] = ["lpacMedia"];
/// Where the programs of the user who is signed in are, in each session.
pub(super) const DESKTOP: &str = r"winsta0\default";

impl Jail {
    /// A jail for what plays the sound of the machine `id`, see [`Jail::for_machine`]. It runs as the user of
    /// `user`, a primary token, and in that one's session, or as this process's own. Its memory limit is its own
    /// to set.
    pub fn for_sound(id: u128, user: Option<Arc<OwnedHandle>>) -> Self {
        Jail { runs: Runs::Sound, user, ..Jail::new(&format!("guesthouse.sound.{id:032x}")) }
    }

    /// The token by which the program opens the speaker, to be handed down to it and named on its command line.
    pub fn to_play(&self) -> io::Result<OwnedHandle> {
        let token = self.sounds_token(&self.container()?, &TO_OPEN, &self.own_access()?)?;
        let mut for_a_thread: HANDLE = null_mut();
        // SAFETY: the token is open, no attributes are given, and there is a place for the new one.
        check(unsafe {
            DuplicateTokenEx(
                token.as_raw_handle(),
                TOKEN_IMPERSONATE | TOKEN_QUERY,
                null(),
                SecurityImpersonation,
                TokenImpersonation,
                &mut for_a_thread,
            )
        })?;
        // SAFETY: DuplicateTokenEx gave the handle to this process, to own.
        Ok(unsafe { OwnedHandle::from_raw_handle(for_a_thread) })
    }

    pub(super) fn own_access(&self) -> io::Result<OwnAccess> {
        self.user.as_deref().map_or_else(OwnAccess::new, OwnAccess::for_user)
    }

    pub(super) fn sounds_token(
        &self,
        container: &Container,
        capabilities: &[&str],
        own_access: &OwnAccess,
    ) -> io::Result<OwnedHandle> {
        match &self.user {
            Some(user) => machine::token_of(user, container, capabilities, &[own_access]),
            None => machine::token(container, capabilities, &[own_access]),
        }
    }
}

/// The right to open the speaker, for the program that was handed it.
pub struct ToPlay(OwnedHandle);

impl ToPlay {
    pub fn new(token: OwnedHandle) -> Self {
        Self(token)
    }

    /// Does `work` on this thread with the right to, which is gone after that, for the whole process. There must be
    /// no other handle of it.
    pub fn once<T>(self, work: impl FnOnce() -> T) -> io::Result<T> {
        // SAFETY: the token is open, and null is this thread.
        check(unsafe { SetThreadToken(null(), self.0.as_raw_handle()) })?;
        let done = work();
        // SAFETY: a plain call.
        if unsafe { RevertToSelf() } == 0 {
            // It would read what the guest plays with a right that it isn't to have then.
            std::process::abort();
        }
        Ok(done)
    }
}

#[cfg(test)]
mod tests {
    use super::super::own_token;
    use super::*;
    use windows_sys::Win32::Security::{TOKEN_ASSIGN_PRIMARY, TOKEN_DUPLICATE, TokenCapabilities};

    #[test]
    fn a_machines_sound_is_in_a_container_that_is_nobody_elses() {
        let pipe = |jail: Jail| jail.pipe("x").unwrap();
        let sound = pipe(Jail::for_sound(1, None));
        assert_ne!(sound, pipe(Jail::for_sound(2, None)));
        assert_ne!(sound, pipe(Jail::for_machine(1, 0)));
        assert_ne!(sound, pipe(Jail::for_helper("tpm", 1)));
    }

    /// Whoever the user is, the program has not what opens the speaker, and what it's handed has.
    #[test]
    fn only_what_is_handed_down_opens_the_speaker() {
        let own = Arc::new(own_token(TOKEN_DUPLICATE | TOKEN_ASSIGN_PRIMARY | TOKEN_QUERY).unwrap());
        for user in [None, Some(own)] {
            let jail = Jail::for_sound(1, user);
            let of = |token: &OwnedHandle| -> Vec<String> {
                let found = machine::groups(token, TokenCapabilities).unwrap();
                found.into_iter().map(|(sid, _)| sid).collect()
            };
            let container = jail.container().unwrap();
            let own_access = jail.own_access().unwrap();
            let its = of(&jail.sounds_token(&container, &CAPABILITIES, &own_access).unwrap());
            let handed = of(&jail.to_play().unwrap());
            // As the audio service's own access list has it.
            let media = "S-1-15-3-1024-1692970155-4054893335-185714091-3362601943-3526593181-1159816984-\
                         2199008581-497492991";
            assert_eq!((its.len(), handed.len()), (3, 2), "each with the one of its start");
            assert!(!its.iter().any(|sid| sid == media) && handed.iter().any(|sid| sid == media));
        }
    }
}
