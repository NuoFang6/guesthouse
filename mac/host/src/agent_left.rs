// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! An agent left behind by a replaced app.
//!
//! When the app is replaced while its agent runs (an update inside the app, or a new copy put
//! over the old one), the agent keeps running from a program file that is deleted or is now
//! another file. macOS cannot check a signing requirement against such a process, so the new
//! app's connection drops everything the agent says: a request is carried out and no answer comes
//! back, and the app shows a started machine as off. Nothing can talk to that agent again.
//!
//! So before the app connects, it looks for such an agent. One with nothing to lose is stopped,
//! and launchd starts the agent of the app that is there now. One that still has a machine or an
//! install is left alone and named: it leaves by itself when its work is over and nobody listens.

use crate::install::state::{self as install_state, Phase};
use crate::process::{self, Pid};
use crate::{self_update, store};
use std::ffi::CStr;
use std::path::Path;
use std::time::{Duration, Instant};

/// The agent's program name, as the kernel keeps it for a running process.
const AGENT: &str = "guesthouse-agent";
/// How long a stopped agent gets to be gone before the app says it is still there.
const LEAVE: Duration = Duration::from_secs(3);

/// Every process id there is now.
fn all_pids() -> Vec<i32> {
    // SAFETY: the first call only counts; the second writes at most the buffer's size.
    unsafe {
        let count = libc::proc_listallpids(std::ptr::null_mut(), 0);
        if count <= 0 {
            return Vec::new();
        }
        let mut pids = vec![0i32; count as usize + 64];
        let size = (pids.len() * std::mem::size_of::<i32>()) as libc::c_int;
        let got = libc::proc_listallpids(pids.as_mut_ptr().cast(), size);
        pids.truncate(got.max(0) as usize);
        pids
    }
}

/// The name the kernel keeps for the process. It outlives the program's file.
fn name_of(pid: i32) -> Option<String> {
    let mut name = [0u8; 64];
    // SAFETY: the call writes at most the buffer's size and ends the text with a zero.
    let got = unsafe { libc::proc_name(pid, name.as_mut_ptr().cast(), name.len() as u32) };
    if got <= 0 {
        return None;
    }
    CStr::from_bytes_until_nul(&name).ok()?.to_str().ok().map(str::to_owned)
}

/// This user's running agents.
fn agents() -> Vec<Pid> {
    all_pids()
        .into_iter()
        .filter(|&pid| name_of(pid).as_deref() == Some(AGENT))
        // SAFETY: signal 0 sends nothing; it says whether this user may signal the process.
        .filter(|&pid| unsafe { libc::kill(pid, 0) } == 0)
        .filter_map(process::identify)
        .collect()
}

/// What an agent may still be busy with, read from disk as the agent cannot be asked: machines
/// whose QEMU is alive, and installs under way.
fn at_stake(machines: &Path) -> Vec<String> {
    let mut names = self_update::running_machines(machines);
    for machine in store::list(machines).map(|listing| listing.machines).unwrap_or_default() {
        let installing = install_state::load(&machines.join(&machine.id))
            .is_some_and(|install| install.state == Phase::Running);
        if installing && !names.contains(&machine.name) {
            names.push(machine.name);
        }
    }
    names
}

/// What to do about the agents that do not check out: nothing when there are none, leave them
/// when something is at stake, stop them otherwise.
#[derive(Debug, PartialEq, Eq)]
enum Verdict {
    Clear,
    Busy(String),
    Stop,
}

fn judge(left: usize, at_stake: &[String]) -> Verdict {
    if left == 0 {
        Verdict::Clear
    } else if at_stake.is_empty() {
        Verdict::Stop
    } else {
        Verdict::Busy(format!(
            "Guesthouse was replaced while its background service was working on {}. This copy \
             cannot talk to that service. Shut the machine down from inside it, or let the install \
             finish; Guesthouse connects by itself after that.",
            at_stake.join(", ")
        ))
    }
}

/// Makes way for this app's own agent. `checks_out` says whether macOS can check a process
/// against the agent's signing rule and it passes; an agent that does not is one this app would
/// never hear. `Ok` when none is in the way any more; `Err` with what to tell the person.
pub fn make_way(machines: &Path, checks_out: &dyn Fn(i32) -> bool) -> Result<(), String> {
    let left: Vec<Pid> = agents().into_iter().filter(|agent| !checks_out(agent.pid)).collect();
    match judge(left.len(), &at_stake(machines)) {
        Verdict::Clear => return Ok(()),
        Verdict::Busy(why) => return Err(why),
        Verdict::Stop => {}
    }
    for agent in &left {
        process::terminate(agent);
    }
    let deadline = Instant::now() + LEAVE;
    while left.iter().any(process::is_running) {
        if Instant::now() >= deadline {
            return Err(
                "The background service of the Guesthouse copy that was replaced has not stopped.".into()
            );
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_agent_that_cannot_be_heard_is_stopped_only_when_nothing_is_at_stake() {
        assert_eq!(judge(0, &[]), Verdict::Clear);
        assert_eq!(judge(0, &["Windows 11".into()]), Verdict::Clear, "the machine is our own agent's");
        assert_eq!(judge(1, &[]), Verdict::Stop);
        let Verdict::Busy(why) = judge(1, &["Windows 11".into(), "Ubuntu".into()]) else {
            panic!("an agent with machines is left alone");
        };
        assert!(why.contains("Windows 11, Ubuntu"), "{why}");
    }

    #[test]
    fn this_test_program_is_listed_and_named_and_is_no_agent() {
        let me = std::process::id() as i32;
        assert!(all_pids().contains(&me));
        assert!(name_of(me).is_some_and(|name| name != AGENT));
        assert!(agents().iter().all(|agent| agent.pid != me));
    }

    #[test]
    fn with_no_agent_to_fault_nothing_is_stopped_and_the_way_is_clear() {
        let machines = std::env::temp_dir().join(format!("gh-agent-left-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&machines);
        std::fs::create_dir_all(&machines).unwrap();
        assert!(at_stake(&machines).is_empty());
        // Every agent there may be checks out, so none is touched.
        assert_eq!(make_way(&machines, &|_| true), Ok(()));
        let _ = std::fs::remove_dir_all(&machines);
    }
}
