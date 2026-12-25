//! What this process may still do, for the VMM to hear before anything of the guest's gets here.
//!
//! It may make win32k calls, as those to Windows' graphics kernel are among them.

use std::ptr::null_mut;

use guesthouse_jail::windows::applied;
use windows_sys::Win32::System::JobObjects::{
    JOB_OBJECT_LIMIT, JOB_OBJECT_LIMIT_ACTIVE_PROCESS, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    JOB_OBJECT_LIMIT_PROCESS_MEMORY, JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
    QueryInformationJobObject,
};

/// Read back from Windows, and not what somebody meant to set.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Jail {
    /// It's in a container, without the user's files and the network.
    pub container: bool,
    pub no_new_code: bool,
    pub no_processes: bool,
    /// Its job ends it with the VMM.
    pub ends_with_the_vmm: bool,
    pub memory_limit: bool,
}

impl Jail {
    pub fn of_this_process() -> Self {
        let (applied, limits) = (applied(), limits_of_the_job());
        Self {
            container: applied.app_container,
            no_new_code: applied.no_dynamic_code,
            no_processes: applied.no_child_processes && limits & JOB_OBJECT_LIMIT_ACTIVE_PROCESS != 0,
            ends_with_the_vmm: limits & JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE != 0,
            memory_limit: limits & JOB_OBJECT_LIMIT_PROCESS_MEMORY != 0,
        }
    }

    /// What it should have and doesn't.
    pub fn missing(&self) -> Vec<&'static str> {
        let all = [
            (self.container, "a container"),
            (self.no_new_code, "the ban on new code"),
            (self.no_processes, "the ban on processes of its own"),
            (self.ends_with_the_vmm, "an end with the VMM"),
            (self.memory_limit, "a limit to its memory"),
        ];
        all.into_iter().filter(|(is_there, _)| !is_there).map(|(_, what)| what).collect()
    }
}

/// Zero if it's in no job.
fn limits_of_the_job() -> JOB_OBJECT_LIMIT {
    let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
    // SAFETY: without a handle it's about this process' own job. The block is of the type and size that the class
    // names, and nobody wants to know how much of it was written.
    let read = unsafe {
        QueryInformationJobObject(
            null_mut(),
            JobObjectExtendedLimitInformation,
            (&raw mut limits).cast(),
            size_of_val(&limits) as u32,
            null_mut(),
        )
    };
    if read == 0 { 0 } else { limits.BasicLimitInformation.LimitFlags }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_a_jail_lacks_is_named() {
        let whole = Jail {
            container: true,
            no_new_code: true,
            no_processes: true,
            ends_with_the_vmm: true,
            memory_limit: true,
        };
        assert_eq!(whole.missing(), [""; 0]);
        let without = Jail { container: false, memory_limit: false, ..whole };
        assert_eq!(without.missing(), ["a container", "a limit to its memory"]);
        // This one isn't in any, so a jail that isn't there is noticed.
        let own = Jail::of_this_process();
        assert!(!own.container && !own.no_new_code && !own.no_processes, "{own:?}");
    }
}
