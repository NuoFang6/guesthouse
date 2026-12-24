//! What this kernel can do for a jail, asked without changing anything.

use crate::landlock;
use std::fs;
use std::io;

const OWN_THREADS: &str = "/proc/self/task";
const APPARMOR_RESTRICT_USERNS: &str = "/proc/sys/kernel/apparmor_restrict_unprivileged_userns";
const APPARMOR_CURRENT: &str = "/proc/self/attr/apparmor/current";

/// What the running kernel offers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Support {
    pub landlock_abi: u32,
    pub seccomp: bool,
}

impl Support {
    pub fn probe() -> Self {
        // SAFETY: this only reads this thread's seccomp mode. A kernel without seccomp says EINVAL.
        let seccomp = unsafe { libc::prctl(libc::PR_GET_SECCOMP, 0, 0, 0, 0) } >= 0;
        Self { landlock_abi: landlock::abi(), seccomp }
    }

    /// Why a jail can't be had here, if it can't. These are the parts that need no namespaces.
    pub fn refusal(&self) -> Option<&'static str> {
        if self.landlock_abi == 0 {
            return Some(
                "this kernel has no Landlock, or it's turned off. Landlock is in the kernels of Fedora, Ubuntu \
                 24.04 and Debian 13, and lsm= on the kernel's command line can leave it out.",
            );
        }
        (!self.seccomp).then_some("this kernel has no seccomp filters.")
    }
}

/// Landlock covers only the thread that applies it and what that thread starts later. This says
/// whether this process has just the one thread, so a jail can't leave one out.
pub fn only_thread() -> io::Result<bool> {
    Ok(fs::read_dir(OWN_THREADS)?.count() == 1)
}

/// Whether an unconfined process on this host can create unprivileged user, network, IPC, and UTS
/// namespaces directly via `unshare` and configure `/proc/self/setgroups`.
pub fn unprivileged_namespaces() -> bool {
    // Ubuntu 24.04+ allows `unshare(CLONE_NEWUSER)` for unconfined binaries but moves them into a
    // profile that denies `/proc/self/setgroups`. Skip the fork when that policy is active.
    if fs::read_to_string(APPARMOR_RESTRICT_USERNS).is_ok_and(|s| s.trim() == "1")
        && fs::read_to_string(APPARMOR_CURRENT).is_ok_and(|s| s.trim() == "unconfined")
    {
        return false;
    }
    // SAFETY: the child performs only async-signal-safe syscalls (`unshare`, `open`, `write`,
    // `close`, `_exit`) without touching heap or locks.
    let pid = unsafe { libc::fork() };
    if pid < 0 {
        return false;
    }
    if pid == 0 {
        let flags = libc::CLONE_NEWUSER | libc::CLONE_NEWNET | libc::CLONE_NEWIPC | libc::CLONE_NEWUTS;
        let ok = unsafe {
            if libc::unshare(flags) != 0 {
                false
            } else {
                let fd = libc::open(c"/proc/self/setgroups".as_ptr(), libc::O_WRONLY | libc::O_CLOEXEC);
                if fd < 0 {
                    false
                } else {
                    let wrote = libc::write(fd, b"deny\n".as_ptr().cast(), 5);
                    let _ = libc::close(fd);
                    wrote == 5
                }
            }
        };
        unsafe { libc::_exit(i32::from(!ok)) };
    }
    let mut status: libc::c_int = 0;
    loop {
        // SAFETY: waits for the child just forked and stores its exit status in `status`.
        let rc = unsafe { libc::waitpid(pid, &raw mut status, 0) };
        if rc == pid {
            return libc::WIFEXITED(status) && libc::WEXITSTATUS(status) == 0;
        }
        if rc < 0 && io::Error::last_os_error().raw_os_error() == Some(libc::EINTR) {
            continue;
        }
        return false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_landlock_is_a_refusal_and_its_reason_says_so() {
        let support = Support { landlock_abi: 0, seccomp: true };
        assert!(support.refusal().unwrap().contains("Landlock"));
        assert_eq!(Support { landlock_abi: 4, seccomp: true }.refusal(), None);
        assert!(Support { landlock_abi: 4, seccomp: false }.refusal().is_some());
    }

    #[test]
    fn unprivileged_namespaces_probe_leaves_the_caller_in_its_own_namespaces() {
        let user_before = fs::read_link("/proc/self/ns/user").unwrap();
        let net_before = fs::read_link("/proc/self/ns/net").unwrap();
        let _ = unprivileged_namespaces();
        assert_eq!(fs::read_link("/proc/self/ns/user").unwrap(), user_before);
        assert_eq!(fs::read_link("/proc/self/ns/net").unwrap(), net_before);
    }
}
