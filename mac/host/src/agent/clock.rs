// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! HVF's virtual counter stops during sleep. On the Mac the two raw clocks advance
//! together except during sleep. Their difference lets both agent servers notice
//! a wake on their existing idle ticks, even without an AppKit run loop.

use super::{Agent, Status, lock};
use crate::guest_channel::scripts::{WIN_AGENT_SCRIPT, WIN_HELPER_UPDATE_SCRIPT};
use crate::guest_channel::{
    self, CLOCK_HELPER, HELPER_VERSION, WINDOWS_HELPER_VERSION, WINDOWS_UPDATE_TIMEOUT,
};
use crate::store;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::io::BufReader;
use std::os::unix::net::UnixStream;
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

// Leave small offsets to the guest's own time service. Allow another half second
// for uncertainty on the serial channel and still aim for less than a second.
const THRESHOLD_MS: u64 = 500;
const TIMEOUT: Duration = Duration::from_secs(2);
/// A guest is slow just after the Mac wakes: two more looks when nothing answered, about 20 s
/// in all. Never after an answer.
const RETRY_AFTER: [Duration; 2] = [Duration::from_secs(5), Duration::from_secs(15)];
// A disconnected legacy port can sleep for two seconds before reopening.
// Keep the socket connected during this interval, including on the first
// probe after wake. Two full 5 s / 15 s backoffs leave no time for the swap.
const REOPEN: Duration = Duration::from_millis(2250);
// Scheduling took up to 17 s on a cold Windows guest. Let the old helper
// finish before queuing probes, but reserve time if it exits without replying.
const SCHEDULE_TIMEOUT: Duration = Duration::from_secs(20);

// A retained socket has already spent TIMEOUT waiting for a reply. Back off
// only after an immediate disconnect or a failed connection.
fn restart_pause(first: bool, retained: bool) -> Duration {
    if first || retained { Duration::from_millis(250) } else { Duration::from_secs(1) }
}

pub(super) fn slept_ms() -> u64 {
    fn millis(clock: libc::clockid_t) -> u64 {
        let mut time = libc::timespec { tv_sec: 0, tv_nsec: 0 };
        // SAFETY: both clock ids are valid on macOS and time is writable.
        unsafe { libc::clock_gettime(clock, &raw mut time) };
        time.tv_sec as u64 * 1000 + time.tv_nsec as u64 / 1_000_000
    }
    // Read uptime last so descheduling between reads can only lower this sample.
    millis(libc::CLOCK_MONOTONIC_RAW).saturating_sub(millis(libc::CLOCK_UPTIME_RAW))
}

pub(super) struct Wake(AtomicU64);

impl Wake {
    pub(super) fn new() -> Self {
        Self(AtomicU64::new(slept_ms()))
    }

    pub(super) fn noticed(&self, slept: u64) -> bool {
        let previous = self.0.fetch_max(slept, Ordering::Relaxed);
        slept.saturating_sub(previous) > THRESHOLD_MS
    }
}

/// What one look at the guest's helper found.
#[derive(Debug, PartialEq, Eq)]
enum Look {
    /// It answered, or never will (no port): the clock is right, was set, or is not ours to set.
    Done,
    /// Nothing answered yet: a busy port or a slow helper, or one being replaced.
    Silent,
    /// It answered without a clock sample: a helper from before `CLOCK_HELPER`.
    Old,
    /// A separate task will undo the swap unless we confirm the new helper's reply.
    Updating,
}

impl Agent {
    pub(crate) fn check_for_wake(&self) {
        self.wake(false, slept_ms());
        self.tick_rest(Instant::now());
        self.tick_room(Instant::now());
    }

    /// Check all running guests on wake, or one after an external continue.
    /// Never wait for a guest on the server thread or while holding the slots.
    pub(super) fn sync_clock(&self, machine: Option<&str>) {
        for (id, slot) in lock(&self.shared.slots).iter_mut() {
            if machine.is_some_and(|name| name != id)
                || slot.status() != Status::Running
                || slot.clock_check == Some(slot.run)
            {
                continue;
            }
            let run = slot.run;
            slot.clock_check = Some(run);
            let agent = self.clone();
            let id = id.clone();
            thread::spawn(move || {
                agent.check_clock(&id, run, &RETRY_AFTER);
                if let Some(slot) = lock(&agent.shared.slots).get_mut(&id)
                    && slot.clock_check == Some(run)
                {
                    slot.clock_check = None;
                }
            });
        }
    }

    /// Keep a client attached while the old Windows reader reopens the port.
    /// Leave the normal clock probe alone on other guests and after an update.
    fn wait_for_legacy_port(&self, id: &str, run: u64) -> bool {
        replace_windows_helper()
            && store::find(&self.shared.config.machines, id).is_ok_and(|m| {
                m.kind == crate::launch::WINDOWS
                    && guest_channel::reported_helper(std::path::Path::new(&m.folder))
                        .is_none_or(|v| v < CLOCK_HELPER)
            })
            && lock(&self.shared.slots).get(id).is_some_and(|s| s.run == run && s.old_helper != Some(run))
    }

    /// Probe again only after silence. A legacy Windows port needs a connected
    /// wait in place of the ordinary clock retry delay.
    fn check_clock(&self, id: &str, run: u64, retry_after: &[Duration]) {
        let started = Instant::now();
        let mut waits = retry_after.iter();
        let mut pending = None;
        let upgrading = self.wait_for_legacy_port(id, run);
        // An already listening helper can answer immediately. Keep the connection
        // through a full reopen interval only if the first hello gets lost.
        let mut connected_wait = if upgrading { Duration::from_millis(100) } else { Duration::ZERO };
        loop {
            match self.look(id, run, None, connected_wait, &mut pending) {
                Look::Updating => {
                    let scheduled = Instant::now();
                    let deadline = started + WINDOWS_UPDATE_TIMEOUT;
                    // Keep a client attached while Windows opens the replacement
                    // port. A timeout does not mean QEMU closed the connection.
                    #[cfg(not(test))]
                    let delays = 0..guest_channel::MAX_RESTART_PROBES;
                    #[cfg(test)]
                    let delays = retry_after.iter().copied();
                    let mut result = "new helper did not come back, awaiting rollback";
                    for probe in delays.take(guest_channel::MAX_RESTART_PROBES) {
                        #[cfg(not(test))]
                        let settle = restart_pause(probe == 0, pending.is_some());
                        #[cfg(test)]
                        let settle = probe;
                        if !self.still_running(id, run) {
                            return;
                        }
                        if Instant::now() + settle >= deadline {
                            break;
                        }
                        if self.look(id, run, Some(deadline), settle, &mut pending) == Look::Done {
                            result = "guesthouse: helper replaced";
                            break;
                        }
                    }
                    eprintln!(
                        "guesthouse-agent: {id}: helper scheduling check after {:.2?}, restart check after {:.2?}",
                        scheduled.duration_since(started),
                        started.elapsed()
                    );
                    eprintln!(
                        "guesthouse-agent: {id}: the guest's helper (version 1) cannot set the clock; putting helper {WINDOWS_HELPER_VERSION} in its place: {result}"
                    );
                    return;
                }
                Look::Silent => (),
                _ => return,
            }
            let Some(&wait) = waits.next() else { return };
            if upgrading {
                connected_wait =
                    if pending.is_some() { wait.min(Duration::from_millis(100)) } else { wait.min(REOPEN) };
            } else {
                thread::sleep(wait);
            }
            if !self.still_running(id, run) {
                return;
            }
        }
    }

    fn still_running(&self, id: &str, run: u64) -> bool {
        lock(&self.shared.slots).get(id).is_some_and(|s| s.run == run && s.status() == Status::Running)
    }

    fn look(
        &self,
        id: &str,
        run: u64,
        confirmation_deadline: Option<Instant>,
        connected_wait: Duration,
        pending: &mut Option<BufReader<UnixStream>>,
    ) -> Look {
        let socket = guest_channel::socket_path(&self.shared.config.machines, id);
        let confirming = confirmation_deadline.is_some();
        if !confirming && !socket.exists() {
            return Look::Done;
        }
        let Some(mut port) = pending.take().or_else(|| guest_channel::connect(&socket, TIMEOUT).ok()) else {
            thread::sleep(connected_wait);
            return Look::Silent;
        };
        if !connected_wait.is_zero() {
            thread::sleep(connected_wait);
            if !self.still_running(id, run) {
                return Look::Silent;
            }
        }
        if let Some(deadline) = confirmation_deadline
            && !limit_probe(&port, deadline)
        {
            return Look::Silent;
        }
        let before = SystemTime::now();
        let reply = match guest_channel::clock_hello(&mut port, confirming) {
            Ok(reply) => reply,
            Err(error) => {
                if (confirming || !connected_wait.is_zero())
                    && matches!(error.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut)
                    && port.get_ref().set_read_timeout(Some(TIMEOUT)).is_ok()
                {
                    *pending = Some(port);
                }
                if replace_windows_helper() {
                    eprintln!("guesthouse-agent: {id}: clock hello failed ({error})");
                }
                return Look::Silent;
            }
        };
        let after = SystemTime::now();
        if reply["ok"] != true {
            return if confirming { Look::Silent } else { Look::Done };
        }
        if let Some(deadline) = confirmation_deadline {
            if reply["guest"] != "windows"
                || reply["version"] != WINDOWS_HELPER_VERSION
                || reply["clock_ms"].as_u64().is_none()
                || !self.still_running(id, run)
                || !limit_probe(&port, deadline)
            {
                return Look::Silent;
            }
            if let Err(error) = confirm_helper(&mut port) {
                eprintln!("guesthouse-agent: {id}: helper confirmation failed ({error})");
                return Look::Silent;
            }
        }
        if let Some(version) = reply["version"].as_u64()
            && let Ok(machine) = store::find(&self.shared.config.machines, id)
        {
            guest_channel::record_helper(std::path::Path::new(&machine.folder), version);
        }
        if reply.get("clock_ms").is_none() {
            return if self.old_helper(id, run, &reply, &mut port) { Look::Updating } else { Look::Old };
        }
        if let Some(request) = adjustment(&reply, before, after)
            && self.still_running(id, run)
            && confirmation_deadline.is_none_or(|deadline| limit_probe(&port, deadline))
        {
            let _ = guest_channel::exchange(&mut port, &request);
        }
        Look::Done
    }

    /// Says once a run that the guest's helper cannot set the clock. A Windows helper is replaced
    /// by the Mac's through its own `apply_lean`, which already runs the host's PowerShell as
    /// SYSTEM; a Linux one has no such request and comes with the driver package. True when the
    /// new helper is on its way.
    fn old_helper(&self, id: &str, run: u64, reply: &Value, port: &mut BufReader<UnixStream>) -> bool {
        match lock(&self.shared.slots).get_mut(id) {
            Some(slot) if slot.run == run && slot.old_helper != Some(run) => slot.old_helper = Some(run),
            _ => return false,
        }
        let version = reply["version"].as_u64().unwrap_or(1);
        let says =
            format!("guesthouse-agent: {id}: the guest's helper (version {version}) cannot set the clock");
        if reply["guest"] != "windows" {
            eprintln!(
                "{says} after the Mac sleeps; a newer Linux driver package brings helper {HELPER_VERSION}"
            );
            return false;
        }
        if version != 1 || !replace_windows_helper() || !self.still_running(id, run) {
            eprintln!("{says} after the Mac sleeps");
            return false;
        }
        let _ = port.get_ref().set_read_timeout(Some(SCHEDULE_TIMEOUT));
        match guest_channel::exchange(port, &update_request()) {
            Ok(reply) => {
                // A late version-1 hello can precede the scheduling reply.
                // Keep looking for the candidate without repeating the update.
                if reply["guest"] == "windows" && reply["version"] == 1 && reply.get("output").is_none() {
                    return true;
                }
                let said = reply["output"].as_str().unwrap_or_default().trim();
                // Helper 1 returns a literal empty string when the updater writes its
                // diagnostic separately. Only confirm_helper can prove a successful swap.
                if reply["output"] == "" || said == "guesthouse: helper scheduled" {
                    return true;
                }
                eprintln!("{}", refusal(&says, said));
                false
            }
            Err(error) => {
                eprintln!("{says}; update answer lost ({error}), checking for the new helper");
                true
            }
        }
    }
}

/// The log's line for an update the guest's helper did not schedule. What the helper said is the
/// guest's word: shown on one line with its control characters as codes, and no longer than a
/// status line is, so a guest can neither forge lines in the agent's log nor fill it.
fn refusal(says: &str, said: &str) -> String {
    let said = guesthouse_basics::text::shown_short(said, 200);
    format!("{says}; putting helper {WINDOWS_HELPER_VERSION} in its place: {said}")
}

/// A slow probe must not grant the next request a fresh two seconds at expiry.
fn limit_probe(port: &BufReader<UnixStream>, deadline: Instant) -> bool {
    let remaining = deadline.saturating_duration_since(Instant::now()).min(TIMEOUT);
    !remaining.is_zero()
        && port.get_ref().set_read_timeout(Some(remaining)).is_ok()
        && port.get_ref().set_write_timeout(Some(remaining)).is_ok()
}

/// Only an explicit acknowledgement commits the update. The guest channel
/// filters late clock and snapshot replies within the original timeout.
fn confirm_helper(port: &mut BufReader<UnixStream>) -> Result<(), String> {
    let reply = guest_channel::exchange(port, &json!({"op":"confirm_helper"}))?;
    if reply["confirmed"] != true {
        return Err("missing confirmation".into());
    }
    Ok(())
}

fn update_request() -> Value {
    // Match Write-New's UTF-8 BOM and single trailing LF, independent of Set-Content's CRLF.
    let bytes = format!("\u{feff}{}\n", WIN_AGENT_SCRIPT.trim_end_matches(['\r', '\n']));
    let digest: String = Sha256::digest(bytes.as_bytes()).iter().map(|b| format!("{b:02x}")).collect();
    let script = WIN_HELPER_UPDATE_SCRIPT
        .replace("@SHA256@", &digest)
        .replace("@VERSION@", &WINDOWS_HELPER_VERSION.to_string());
    json!({"op":"apply_lean","script":script,"data":WIN_AGENT_SCRIPT})
}

/// Keep Windows replacement opt-in until both upgrade and rollback pass on the guest.
fn replace_windows_helper() -> bool {
    cfg!(test) || crate::environment::text("GUESTHOUSE_REPLACE_WINDOWS_HELPER").as_deref() == Some("1")
}

/// The guest sampled somewhere inside the round trip. Only step when the
/// whole interval is outside tolerance. Send a delta so time spent delivering
/// the second request does not put the guest behind again.
fn adjustment(reply: &Value, before: SystemTime, after: SystemTime) -> Option<Value> {
    let guest = reply["clock_ms"].as_u64()?;
    if after.duration_since(before).ok()? > Duration::from_millis(THRESHOLD_MS) {
        return None;
    }
    let start = before.duration_since(UNIX_EPOCH).ok()?.as_millis() as u64;
    let end = after.duration_since(UNIX_EPOCH).ok()?.as_millis() as u64;
    if (start.saturating_sub(THRESHOLD_MS)..=end.saturating_add(THRESHOLD_MS)).contains(&guest) {
        return None;
    }
    let delta = i64::try_from(start.midpoint(end)).ok()?.checked_sub(i64::try_from(guest).ok()?)?;
    Some(json!({"op":"adjust_clock","sample_ms":guest,"delta_ms":delta}))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::Config;
    use crate::guest_channel::scripts::LINUX_AGENT_SCRIPT;
    use std::io::{BufRead, Write};
    use std::os::unix::net::UnixListener;

    #[test]
    fn what_the_guest_says_about_a_refused_update_stays_one_short_line() {
        let forged = format!(
            "failed\nguesthouse-agent: win: helper replaced\r\u{1b}[2K\u{202e}{}",
            "x".repeat(400_000)
        );
        let line = refusal("guesthouse-agent: win: old helper", &forged);
        assert!(!line.contains(['\n', '\r', '\u{1b}', '\u{202e}']), "{line:?}");
        assert!(line.contains("failed<0a>guesthouse-agent") && line.ends_with("..."), "{line:?}");
        assert!(line.len() < 400, "{}", line.len());
        let plain = refusal("says", "guesthouse: helper failed unsafe C:\\ProgramData\\Guesthouse");
        assert!(plain.ends_with(": guesthouse: helper failed unsafe C:\\ProgramData\\Guesthouse"), "{plain}");
    }

    #[test]
    fn one_check_per_wake_even_after_a_late_sample() {
        let wake = Wake(AtomicU64::new(7000));
        assert!(!wake.noticed(7001));
        assert!(wake.noticed(97001));
        assert!(!wake.noticed(97001));
        assert!(!wake.noticed(90000));
        assert!(!wake.noticed(97002));
        assert!(wake.noticed(99000));
    }

    fn at(ms: u64) -> SystemTime {
        UNIX_EPOCH + Duration::from_millis(ms)
    }

    #[test]
    fn the_whole_round_trip_must_be_outside_tolerance() {
        for guest in [9500, 10020, 10540] {
            assert_eq!(adjustment(&json!({"clock_ms":guest}), at(10000), at(10040)), None);
        }
        for (guest, delta) in [(9499, 521), (10541, -521)] {
            assert_eq!(
                adjustment(&json!({"clock_ms":guest}), at(10000), at(10040)),
                Some(json!({"op":"adjust_clock","sample_ms":guest,"delta_ms":delta}))
            );
        }
        let behind = json!({"clock_ms":1000});
        assert_eq!(adjustment(&behind, at(10000), at(10501)), None);
        assert_eq!(adjustment(&behind, at(10000), at(9999)), None);
    }

    #[test]
    fn old_or_malformed_hello_never_sets_the_clock() {
        for reply in
            [json!({"guest":"linux","ok":true}), json!({"clock_ms":"wrong"}), json!({"clock_ms":u64::MAX})]
        {
            assert_eq!(adjustment(&reply, at(10000), at(10010)), None);
        }
    }

    #[test]
    fn both_guest_helpers_apply_milliseconds_and_ignore_stale_requests() {
        assert!(LINUX_AGENT_SCRIPT.contains(r#""clock_ms": time.time_ns() // 1_000_000"#));
        assert!(LINUX_AGENT_SCRIPT.contains(r#"if op == "adjust_clock":"#));
        assert!(LINUX_AGENT_SCRIPT.contains(r#"0 <= now // 1_000_000 - req["sample_ms"] <= 500"#));
        assert!(
            LINUX_AGENT_SCRIPT
                .contains(r#"time.clock_settime_ns(time.CLOCK_REALTIME, now + req["delta_ms"] * 1_000_000)"#)
        );
        assert!(WIN_AGENT_SCRIPT.contains("clock_ms = [DateTimeOffset]::UtcNow.ToUnixTimeMilliseconds()"));
        assert!(WIN_AGENT_SCRIPT.contains("'adjust_clock' {"));
        assert!(WIN_AGENT_SCRIPT.contains("$age -ge 0 -and $age -le 500"));
        assert!(
            WIN_AGENT_SCRIPT.contains("Set-Date -Adjust ([TimeSpan]::FromMilliseconds([long]$req.delta_ms))")
        );
    }

    /// An agent whose machine `test` has its guest port at the listener, kept with its folder.
    fn agent_with_port() -> (Agent, UnixListener, tempfile::TempDir) {
        let dir = tempfile::tempdir_in("/tmp").unwrap();
        let machines = dir.path().join("Machines");
        let socket = guest_channel::socket_path(&machines, "test");
        std::fs::create_dir_all(socket.parent().unwrap()).unwrap();
        let listener = UnixListener::bind(socket).unwrap();
        let agent = Agent::new(Config {
            machines,
            qemu: None,
            native_vmm: None,
            rmhost: None,
            pvg_host: None,
            share: None,
            vdec: None,
            install: Default::default(),
            signed: false,
            shutdown_timeout: TIMEOUT,
            second_press_after: TIMEOUT,
            start_timeout: TIMEOUT,
        });
        (agent, listener, dir)
    }

    fn running(agent: &Agent) {
        lock(&agent.shared.slots).entry("test".into()).or_default().status = Some(Status::Running);
    }

    /// A guest that takes one connection after another and answers each request with the next
    /// reply of that connection, or hangs up without answering at `None`. Gives back what it heard.
    fn fake_guest(
        listener: UnixListener,
        connections: Vec<Vec<Option<Value>>>,
    ) -> thread::JoinHandle<(UnixListener, Vec<Vec<Value>>)> {
        thread::spawn(move || {
            let mut heard = Vec::new();
            for replies in connections {
                let (port, _) = listener.accept().unwrap();
                port.set_read_timeout(Some(TIMEOUT)).unwrap();
                let mut lines = BufReader::new(&port).lines();
                let mut asked = Vec::new();
                for reply in replies {
                    asked.push(serde_json::from_str::<Value>(&lines.next().unwrap().unwrap()).unwrap());
                    let Some(reply) = reply else { break };
                    writeln!(&port, "{reply}").unwrap();
                }
                heard.push(asked);
            }
            (listener, heard)
        })
    }

    fn no_more_connections(listener: &UnixListener) {
        listener.set_nonblocking(true).unwrap();
        assert_eq!(listener.accept().unwrap_err().kind(), std::io::ErrorKind::WouldBlock);
    }

    fn behind(seconds: u64) -> u64 {
        SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_millis() as u64 - seconds * 1000
    }

    const QUICK: [Duration; 2] = [Duration::from_millis(20), Duration::from_millis(20)];

    fn hello() -> Value {
        json!({"op":"hello","clock":true})
    }

    #[test]
    fn a_guest_that_answers_the_second_time_has_its_clock_set() {
        let (agent, listener, _dir) = agent_with_port();
        running(&agent);
        let sample = behind(90);
        let guest = fake_guest(
            listener,
            vec![
                vec![None],
                vec![
                    Some(json!({"ok":true,"guest":"linux","version":HELPER_VERSION,"clock_ms":sample})),
                    Some(json!({"ok":true})),
                ],
            ],
        );
        agent.check_clock("test", 0, &QUICK);
        let (listener, heard) = guest.join().unwrap();
        assert_eq!(heard[0], [hello()]);
        assert_eq!(heard[1][0], hello());
        assert_eq!(heard[1][1]["op"], "adjust_clock");
        assert_eq!(heard[1][1]["sample_ms"], sample);
        no_more_connections(&listener);
    }

    #[test]
    fn a_guest_that_never_answers_is_asked_three_times() {
        let (agent, listener, _dir) = agent_with_port();
        running(&agent);
        let guest = fake_guest(listener, vec![vec![None], vec![None], vec![None]]);
        agent.check_clock("test", 0, &QUICK);
        let (listener, heard) = guest.join().unwrap();
        assert_eq!(heard, [[hello()], [hello()], [hello()]]);
        no_more_connections(&listener);
    }

    #[test]
    fn no_second_look_once_the_machine_stopped() {
        let (agent, listener, _dir) = agent_with_port();
        running(&agent);
        let guest = fake_guest(listener, vec![vec![None]]);
        let stopper = agent.clone();
        let stop = thread::spawn(move || {
            thread::sleep(Duration::from_millis(50));
            lock(&stopper.shared.slots).get_mut("test").unwrap().status = Some(Status::Stopped);
        });
        agent.check_clock("test", 0, &[Duration::from_millis(200), Duration::from_millis(200)]);
        stop.join().unwrap();
        let (listener, heard) = guest.join().unwrap();
        assert_eq!(heard.len(), 1);
        no_more_connections(&listener);
    }

    #[test]
    fn an_old_linux_helper_is_not_asked_again_and_is_told_once_a_run() {
        let (agent, listener, _dir) = agent_with_port();
        running(&agent);
        let old = Some(json!({"ok":true,"guest":"linux","version":1}));
        let guest = fake_guest(listener, vec![vec![old.clone()], vec![old]]);
        // The first wake and the next one, in the same run.
        agent.check_clock("test", 0, &QUICK);
        assert_eq!(lock(&agent.shared.slots)["test"].old_helper, Some(0));
        agent.check_clock("test", 0, &QUICK);
        let (listener, heard) = guest.join().unwrap();
        assert_eq!(heard, [[hello()], [hello()]]);
        no_more_connections(&listener);
    }

    #[test]
    fn an_old_windows_helper_is_replaced_once_then_the_clock_set() {
        let (agent, listener, _dir) = agent_with_port();
        running(&agent);
        let sample = behind(90);
        let guest = fake_guest(
            listener,
            vec![
                vec![
                    Some(json!({"ok":true,"guest":"windows","version":1})),
                    Some(json!({"ok":true,"output":""})),
                ],
                vec![None],
                vec![
                    Some(
                        json!({"ok":true,"guest":"windows","version":WINDOWS_HELPER_VERSION,"clock_ms":sample}),
                    ),
                    Some(json!({"ok":true,"confirmed":true})),
                    Some(json!({"ok":true})),
                ],
            ],
        );
        agent.check_clock("test", 0, &QUICK);
        let (listener, heard) = guest.join().unwrap();
        assert_eq!(heard[0][0], hello());
        assert_eq!(heard[0][1], update_request());
        assert_eq!(heard[1], [hello()]);
        assert_eq!(heard[2][1]["op"], "confirm_helper");
        assert_eq!(heard[2][2]["op"], "adjust_clock");
        no_more_connections(&listener);
    }

    #[test]
    fn a_windows_helper_that_refused_its_replacement_is_left_for_this_run() {
        let (agent, listener, _dir) = agent_with_port();
        running(&agent);
        let old = Some(json!({"ok":true,"guest":"windows","version":1}));
        let guest = fake_guest(
            listener,
            vec![
                vec![old.clone(), Some(json!({"ok":true,"output":"guesthouse: helper refused"}))],
                vec![old],
            ],
        );
        agent.check_clock("test", 0, &QUICK);
        agent.check_clock("test", 0, &QUICK);
        let (listener, heard) = guest.join().unwrap();
        assert_eq!(heard[0].len(), 2);
        assert_eq!(heard[1], [hello()]);
        no_more_connections(&listener);
    }

    #[test]
    fn both_helpers_report_their_current_version_with_clock_support() {
        let line = format!("\nHELPER_VERSION = {HELPER_VERSION}\n");
        assert!(LINUX_AGENT_SCRIPT.contains(&line));
        assert!(LINUX_AGENT_SCRIPT.contains(r#""version": HELPER_VERSION,"#));
        assert!(WIN_AGENT_SCRIPT.contains(&format!("\n$helperVersion = {WINDOWS_HELPER_VERSION}\n")));
        assert_eq!(WIN_AGENT_SCRIPT.matches("version = $helperVersion").count(), 2);
    }

    #[test]
    fn only_the_restart_task_swaps_and_can_restore_the_old_helper() {
        let request = update_request();
        let script = request["script"].as_str().unwrap();
        assert!(script.contains(r"Lean\lean-status.log') { $Status += '.update' }"));
        assert!(!script.contains("@SHA256@"));
        assert!(!script.contains("@VERSION@"));
        assert!(script.contains(&format!("helperVersion = {WINDOWS_HELPER_VERSION}")));
        assert!(!script.contains("-EncodedCommand"));
        assert!(!script.contains("Say 'replaced'"));
        assert!(script.contains("-File "));
        assert!(script.contains("((State) -eq 'Ready') -and ($agentTask.GetInstances(0).Count -eq 0)"));
        assert!(script.contains("if ((State) -eq 'Running')"));
        assert!(WIN_AGENT_SCRIPT.contains(r#"Move("$dir\pending", "$dir\confirmed")"#));
        let steps = [
            "ParseInput($text, [ref]$tokens, [ref]$errors)",
            "$folder.GetTask('GuesthouseAgent')",
            "$folder.GetTasks(1)",
            "Assert-Private $dir",
            "Write-New $new",
            "Assert-Private $new",
            "Get-FileHash",
            "$worker = @'",
            "$agentTask = $folder.GetTask('GuesthouseAgent')",
            "$agentTask.Stop(0)",
            "$agentTask.Run($null)",
            "Copy($dst, $old",
            "Stop-Helper\n",
            "Replace($new, $dst",
            "Start-Helper\n",
            "Move($pending, $cancelled)",
            "Copy($old, $new",
            "Replace($new, $dst",
            "finally { Start-Helper }",
            "$folder.DeleteTask('GuesthouseAgentRestart', 0)",
            "'@",
            "Write-New $restart",
            "Assert-Private $restart",
            "$definition.Triggers.Create(8)",
            "$folder.RegisterTaskDefinition('GuesthouseAgentRestart', $definition, 2, 'SYSTEM', $null, 5)",
            "$restartTask.Run($null)",
            "Say 'scheduled'",
        ];
        let mut from = 0;
        for step in steps {
            from += script[from..].find(step).unwrap_or_else(|| panic!("{step} not in order")) + step.len();
        }
    }

    #[test]
    fn a_lost_answer_or_a_failed_restart_never_sends_a_second_update() {
        for answer in [
            None,
            Some(json!({"ok":true,"guest":"windows","version":1})),
            Some(json!({"ok":true,"output":""})),
            Some(json!({"ok":true,"output":"guesthouse: helper scheduled"})),
        ] {
            let (agent, listener, _dir) = agent_with_port();
            running(&agent);
            let old = Some(json!({"ok":true,"guest":"windows","version":1}));
            let guest = fake_guest(
                listener,
                vec![vec![old.clone(), answer], vec![old.clone()], vec![None], vec![old]],
            );
            agent.check_clock("test", 0, &QUICK);
            agent.check_clock("test", 0, &QUICK);
            let (listener, heard) = guest.join().unwrap();
            assert_eq!(heard[0][1], update_request());
            assert_eq!(heard[1..], [vec![hello()], vec![hello()], vec![hello()]]);
            no_more_connections(&listener);
        }
    }

    #[test]
    fn restart_does_not_wait_for_fixed_settle_periods() {
        assert!(!WIN_HELPER_UPDATE_SCRIPT.contains("Start-Sleep -Seconds 2"));
        assert!(WIN_HELPER_UPDATE_SCRIPT.contains("WaitForExit(2000)"));
        assert_eq!(restart_pause(true, false), Duration::from_millis(250));
        assert_eq!(restart_pause(false, true), Duration::from_millis(250));
        assert_eq!(restart_pause(false, false), Duration::from_secs(1));
        assert!(TIMEOUT + restart_pause(false, true) >= restart_pause(false, false));
    }

    #[test]
    fn replacement_deadline_includes_scheduling_and_bounds_each_request() {
        let start = Instant::now();
        let deadline = start + WINDOWS_UPDATE_TIMEOUT;
        assert_eq!(deadline - start, Duration::from_secs(60));
        assert!(WIN_HELPER_UPDATE_SCRIPT.contains("while ($watch.Elapsed.TotalSeconds -lt 60)"));
        let (host, _guest) = UnixStream::pair().unwrap();
        let port = BufReader::new(host);
        assert!(limit_probe(&port, deadline));
        assert_eq!(port.get_ref().read_timeout().unwrap(), Some(TIMEOUT));
        assert!(limit_probe(&port, start + Duration::from_millis(500)));
        assert!(port.get_ref().read_timeout().unwrap().unwrap() < TIMEOUT);
        assert!(!limit_probe(&port, start));
    }

    #[test]
    fn a_silent_scheduler_leaves_time_to_confirm_the_new_helper() {
        let (agent, listener, _dir) = agent_with_port();
        running(&agent);
        let worker = thread::spawn(move || agent.check_clock("test", 0, &QUICK));
        let (port, _) = listener.accept().unwrap();
        port.set_read_timeout(Some(SCHEDULE_TIMEOUT + TIMEOUT)).unwrap();
        let mut lines = BufReader::new(&port).lines();
        assert_eq!(serde_json::from_str::<Value>(&lines.next().unwrap().unwrap()).unwrap(), hello());
        writeln!(&port, "{}", json!({"ok":true,"guest":"windows","version":1})).unwrap();
        let update = lines.next().unwrap().unwrap();
        assert_eq!(serde_json::from_str::<Value>(&update).unwrap(), update_request());

        // QEMU keeps the socket open even when the task exits without replying.
        // The host must leave time for confirmation even if this reply is lost.
        assert!(lines.next().is_none());
        let current = json!({
            "ok": true, "guest": "windows", "version": WINDOWS_HELPER_VERSION, "clock_ms": behind(0)
        });
        let guest =
            fake_guest(listener, vec![vec![Some(current), Some(json!({"ok":true,"confirmed":true}))]]);
        worker.join().unwrap();
        let (listener, heard) = guest.join().unwrap();
        assert_eq!(heard, [[hello(), json!({"op":"confirm_helper"})]]);
        no_more_connections(&listener);
    }

    #[test]
    fn a_late_hello_during_restart_keeps_the_same_port_until_confirmation() {
        let (agent, listener, _dir) = agent_with_port();
        running(&agent);
        let worker = thread::spawn(move || {
            let mut pending = None;
            assert_eq!(
                agent.look(
                    "test",
                    0,
                    Some(Instant::now() + WINDOWS_UPDATE_TIMEOUT),
                    Duration::ZERO,
                    &mut pending
                ),
                Look::Silent
            );
            assert!(pending.is_some());
            assert_eq!(
                agent.look(
                    "test",
                    0,
                    Some(Instant::now() + WINDOWS_UPDATE_TIMEOUT),
                    Duration::ZERO,
                    &mut pending
                ),
                Look::Done
            );
        });
        let (port, _) = listener.accept().unwrap();
        port.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let mut lines = BufReader::new(&port).lines();
        let mut next = || serde_json::from_str::<Value>(&lines.next().unwrap().unwrap()).unwrap();
        assert_eq!(next(), hello());
        // The first probe got no response. Only the next one reaches the new reader.
        assert_eq!(next(), hello());
        let current = json!({
            "ok": true, "guest": "windows", "version": WINDOWS_HELPER_VERSION, "clock_ms": behind(0)
        });
        writeln!(&port, "{current}").unwrap();
        assert_eq!(next(), json!({"op":"confirm_helper"}));
        writeln!(&port, "{}", json!({"ok":true,"confirmed":true})).unwrap();
        worker.join().unwrap();
        no_more_connections(&listener);
    }

    #[test]
    fn only_a_possible_legacy_windows_port_needs_a_connected_wait() {
        let (agent, _listener, _dir) = agent_with_port();
        running(&agent);
        let folder = agent.shared.config.machines.join("test");
        std::fs::create_dir_all(&folder).unwrap();
        for kind in ["linux", "windows"] {
            let machine = json!({"name":"test","kind":kind,"cores":4,"memory_mb":2048,"disk":"win.img"});
            std::fs::write(folder.join(store::MACHINE_FILE), machine.to_string()).unwrap();
            assert_eq!(agent.wait_for_legacy_port("test", 0), kind == "windows");
        }
        guest_channel::record_helper(&folder, 1);
        assert!(agent.wait_for_legacy_port("test", 0));
        guest_channel::record_helper(&folder, WINDOWS_HELPER_VERSION);
        assert!(!agent.wait_for_legacy_port("test", 0));
        guest_channel::record_helper(&folder, 1);
        lock(&agent.shared.slots).get_mut("test").unwrap().old_helper = Some(0);
        assert!(!agent.wait_for_legacy_port("test", 0));
    }

    #[test]
    fn a_stopped_guest_receives_no_probe_after_the_port_opens() {
        let (agent, listener, _dir) = agent_with_port();
        running(&agent);
        let probe = agent.clone();
        let worker =
            thread::spawn(move || probe.look("test", 0, None, Duration::from_millis(150), &mut None));
        let (stream, _) = listener.accept().unwrap();
        lock(&agent.shared.slots).get_mut("test").unwrap().status = Some(Status::Stopped);
        assert_eq!(worker.join().unwrap(), Look::Silent);
        assert!(BufReader::new(stream).lines().next().is_none());
    }

    #[test]
    fn late_clock_samples_never_count_as_an_acknowledgement() {
        for confirmed in [false, true] {
            let (client, mut server) = UnixStream::pair().unwrap();
            client.set_read_timeout(Some(TIMEOUT)).unwrap();
            let hello = json!({"ok":true,"guest":"windows","version":WINDOWS_HELPER_VERSION,"clock_ms":1});
            writeln!(server, "{hello}\n{hello}").unwrap();
            if confirmed {
                writeln!(server, "{}", json!({"ok":true,"confirmed":true})).unwrap();
            }
            server.shutdown(std::net::Shutdown::Write).unwrap();
            assert_eq!(confirm_helper(&mut BufReader::new(client)).is_ok(), confirmed);
            let mut asked = String::new();
            BufReader::new(server).read_line(&mut asked).unwrap();
            assert_eq!(serde_json::from_str::<Value>(&asked).unwrap(), json!({"op":"confirm_helper"}));
        }
    }

    #[test]
    fn old_replies_do_not_hide_the_new_helpers_buffered_clock() {
        let (agent, listener, _dir) = agent_with_port();
        running(&agent);
        let (host, mut guest) = UnixStream::pair().unwrap();
        host.set_read_timeout(Some(TIMEOUT)).unwrap();
        let mut pending = Some(BufReader::new(host));
        let old = json!({"ok":true,"guest":"windows","version":1});
        let scheduled = json!({"ok":true,"output":""});
        let current = json!({
            "ok": true, "guest": "windows", "version": WINDOWS_HELPER_VERSION, "clock_ms": behind(0)
        });
        let ack = json!({"ok":true,"confirmed":true});
        // The old process can flush its scheduling result and all four
        // unanswered probes in one burst when PowerShell finally returns.
        writeln!(guest, "{scheduled}\n{old}\n{old}\n{old}\n{old}\n{current}\n{ack}").unwrap();
        assert_eq!(
            agent.look(
                "test",
                0,
                Some(Instant::now() + WINDOWS_UPDATE_TIMEOUT),
                Duration::ZERO,
                &mut pending
            ),
            Look::Done
        );
        let mut lines = BufReader::new(guest).lines();
        let mut next = || serde_json::from_str::<Value>(&lines.next().unwrap().unwrap()).unwrap();
        assert_eq!(next(), hello());
        assert_eq!(next(), json!({"op":"confirm_helper"}));
        no_more_connections(&listener);
    }

    #[test]
    fn lost_confirmation_retries_the_handshake_without_a_second_swap() {
        let (agent, listener, _dir) = agent_with_port();
        running(&agent);
        let current = Some(json!({
            "ok": true, "guest": "windows", "version": WINDOWS_HELPER_VERSION, "clock_ms": behind(0)
        }));
        let guest = fake_guest(
            listener,
            vec![vec![current.clone(), None], vec![current, Some(json!({"ok":true,"confirmed":true}))]],
        );
        assert_eq!(
            agent.look("test", 0, Some(Instant::now() + WINDOWS_UPDATE_TIMEOUT), Duration::ZERO, &mut None),
            Look::Silent
        );
        assert_eq!(
            agent.look("test", 0, Some(Instant::now() + WINDOWS_UPDATE_TIMEOUT), Duration::ZERO, &mut None),
            Look::Done
        );
        let (listener, heard) = guest.join().unwrap();
        for requests in heard {
            assert_eq!(requests, [hello(), json!({"op":"confirm_helper"})]);
        }
        no_more_connections(&listener);
    }

    #[test]
    fn only_a_current_windows_clock_reply_can_confirm_a_swap() {
        let (agent, listener, _dir) = agent_with_port();
        running(&agent);
        let guest = fake_guest(
            listener,
            vec![
                vec![Some(
                    json!({"ok":true,"guest":"windows","version":WINDOWS_HELPER_VERSION - 1,"clock_ms":1}),
                )],
                vec![Some(json!({"ok":true,"guest":"windows","version":WINDOWS_HELPER_VERSION}))],
                vec![
                    Some(json!({"ok":true,"guest":"windows","version":WINDOWS_HELPER_VERSION,"clock_ms":1})),
                    Some(json!({"ok":false})),
                ],
            ],
        );
        for _ in 0..3 {
            assert_eq!(
                agent.look(
                    "test",
                    0,
                    Some(Instant::now() + WINDOWS_UPDATE_TIMEOUT),
                    Duration::ZERO,
                    &mut None
                ),
                Look::Silent
            );
        }
        let (listener, heard) = guest.join().unwrap();
        assert_eq!(heard[0], [hello()]);
        assert_eq!(heard[1], [hello()]);
        assert_eq!(heard[2], [hello(), json!({"op":"confirm_helper"})]);
        no_more_connections(&listener);
    }

    #[test]
    fn continue_checks_one_running_machine_over_one_connection() {
        let (agent, listener, _dir) = agent_with_port();
        let ask = r#"{"v":1,"id":2,"op":"sync_clock","machine":"test"}"#;
        assert!(agent.handle(ask).contains(r#""ok":true"#));
        assert!(lock(&agent.shared.slots).is_empty());
        lock(&agent.shared.slots).entry("test".into()).or_default().status = Some(Status::Running);
        assert!(agent.handle(ask).contains(r#""ok":true"#));
        let (port, _) = listener.accept().unwrap();
        port.set_read_timeout(Some(TIMEOUT)).unwrap();
        let mut lines = BufReader::new(&port).lines();
        let mut next = || serde_json::from_str::<Value>(&lines.next().unwrap().unwrap()).unwrap();
        assert_eq!(next(), json!({"op":"hello","clock":true}));
        let sample = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_millis() as u64 - 90_000;
        writeln!(&port, "{}", json!({"ok":true,"guest":"linux","clock_ms":sample})).unwrap();
        let request = next();
        assert_eq!(request["op"], "adjust_clock");
        assert_eq!(request["sample_ms"], sample);
        assert!(request["delta_ms"].as_i64().unwrap().abs_diff(90_000) < 500);
        writeln!(&port, "{}", json!({"ok":true})).unwrap();
        assert!(lines.next().is_none());
    }
}
