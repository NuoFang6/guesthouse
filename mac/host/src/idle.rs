// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Idle detection for running guests: samples the running VMM host process (`guesthouse-vmm` or
//! QEMU) CPU via `proc_pid_rusage` and queries Windows user/session/power signals over the
//! virtio-serial guest channel, judged by `guesthouse-idle-core`.

use crate::guest_channel::{self, RPC_TIMEOUT};
use crate::launch::WINDOWS;
use crate::store;
use guesthouse_idle_core::{
    GuestKind, IdleReading, Input, Limits, PowerRequest, Signal, Unread, Verdict, describe, judge,
    limits_text, parse_power, parse_sessions,
};
use serde::Serialize;
use serde_json::{Value, json};
use std::path::Path;
use std::thread;
use std::time::{Duration, Instant};

pub const DEFAULT_SAMPLE_WINDOW: Duration = Duration::from_millis(500);

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct IdleSummary {
    pub state: String,
    pub headline: String,
    pub lines: Vec<String>,
    pub limits: String,
}

#[repr(C)]
struct MachTimebaseInfo {
    numer: u32,
    denom: u32,
}

unsafe extern "C" {
    fn mach_timebase_info(info: *mut MachTimebaseInfo) -> libc::c_int;
}

fn read_pid_cpu_ns(pid: i32) -> Result<u64, String> {
    let mut info: libc::rusage_info_v2 = unsafe { std::mem::zeroed() };
    let ret = unsafe {
        libc::proc_pid_rusage(
            pid as libc::c_int,
            libc::RUSAGE_INFO_V2,
            (&mut info as *mut libc::rusage_info_v2).cast::<libc::rusage_info_t>(),
        )
    };
    if ret != 0 {
        return Err(format!("could not read process CPU time for pid {pid}"));
    }
    let mut tb = MachTimebaseInfo { numer: 1, denom: 1 };
    let _ = unsafe { mach_timebase_info(&mut tb) };
    let denom = u128::from(tb.denom.max(1));
    let total_ticks = u128::from(info.ri_user_time) + u128::from(info.ri_system_time);
    let ns = total_ticks * u128::from(tb.numer) / denom;
    Ok(ns.min(u64::MAX as u128) as u64)
}

/// Samples the running VMM process (`guesthouse-vmm` or QEMU) CPU usage in units of one core over
/// `window`.
pub fn sample_vmm_cpu_cores(machines: &Path, id: &str, window: Duration) -> Signal<f64> {
    let run_dir = store::run_folder(machines, id);
    let Some(pid) = crate::vmm::live_pid(&run_dir) else {
        return Err(Unread::new("the machine is not running"));
    };
    let start_cpu = read_pid_cpu_ns(pid.pid).map_err(|why| Unread::new(&why))?;
    let start_wall = Instant::now();
    if !window.is_zero() {
        thread::sleep(window);
    }
    if !crate::process::is_running(&pid) {
        return Err(Unread::new("the machine stopped while sampling CPU"));
    }
    let elapsed_ns = start_wall.elapsed().as_nanos().max(1);
    let end_cpu = read_pid_cpu_ns(pid.pid).map_err(|why| Unread::new(&why))?;
    let delta_cpu = end_cpu.saturating_sub(start_cpu) as f64;
    Ok(delta_cpu / (elapsed_ns as f64))
}

/// Backward-compatible alias for [`sample_vmm_cpu_cores`].
pub fn sample_qemu_cpu_cores(machines: &Path, id: &str, window: Duration) -> Signal<f64> {
    sample_vmm_cpu_cores(machines, id, window)
}

fn parse_guest_idle(socket: &Path) -> (Signal<Input>, Signal<u32>, Signal<Vec<PowerRequest>>) {
    match guest_channel::call(socket, &json!({ "op": "idle" }), RPC_TIMEOUT) {
        Ok(reply) => parse_guest_reply(&reply),
        Err(why) => (Err(Unread::new(&why)), Err(Unread::new(&why)), Err(Unread::new(&why))),
    }
}

fn parse_guest_reply(reply: &Value) -> (Signal<Input>, Signal<u32>, Signal<Vec<PowerRequest>>) {
    let input = if reply.get("nobody_logged_in").and_then(Value::as_bool) == Some(true) {
        Ok(Input::NobodyLoggedIn)
    } else if let Some(secs) = reply.get("input_seconds").and_then(Value::as_i64) {
        if secs < 0 {
            Err(Unread::new("nobody is logged into the desktop session"))
        } else {
            Ok(Input::Seconds(secs as u64))
        }
    } else {
        Err(Unread::new("the guest agent did not report last input time"))
    };

    let sessions_text = reply.get("sessions").and_then(Value::as_str).unwrap_or("");
    let session_lines: Vec<&str> = sessions_text.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
    let sessions = parse_sessions(&session_lines);

    let power_text = reply.get("power").and_then(Value::as_str).unwrap_or("");
    let power_lines: Vec<&str> = power_text.lines().collect();
    let power = parse_power(&power_lines);

    (input, sessions, power)
}

/// Checks whether `id` is currently idle, sampling VMM CPU over `sample_window`.
pub fn check_idle(machines: &Path, id: &str, sample_window: Duration) -> Result<IdleSummary, String> {
    let machine = store::find(machines, id)?;
    let (guest_kind, guest_label) = if machine.kind == WINDOWS {
        (GuestKind::Windows, "a Windows guest")
    } else {
        (GuestKind::Other, "a Linux guest")
    };
    let limits = Limits::default();
    let vcpu_cores = sample_vmm_cpu_cores(machines, id, sample_window);
    let socket = guest_channel::socket_path(machines, id);
    let (input, remote_sessions, power_requests) = if guest_kind == GuestKind::Windows {
        parse_guest_idle(&socket)
    } else {
        (
            Err(Unread::new("not applicable")),
            Err(Unread::new("not applicable")),
            Err(Unread::new("not applicable")),
        )
    };

    let reading = IdleReading {
        kind: guest_kind,
        input,
        remote_sessions,
        power_requests,
        network: None,
        vcpu_cores,
        vcpu_window_seconds: sample_window.as_secs_f64().max(0.1),
    };
    let verdict = judge(&reading, &limits);
    let state = match &verdict {
        Verdict::Idle => "idle",
        Verdict::Busy(_) => "busy",
        Verdict::CannotTell(_) => "cannot_tell",
    }
    .to_owned();
    let lines = describe(&reading, &limits, guest_label);
    let headline = match &verdict {
        Verdict::Idle => "Idle".to_owned(),
        Verdict::Busy(_) => "Busy".to_owned(),
        Verdict::CannotTell(_) => "Cannot tell if idle".to_owned(),
    };
    Ok(IdleSummary { state, headline, lines, limits: limits_text(&limits) })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::PID_FILE;
    use crate::process;
    use std::fs;
    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::net::UnixListener;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    struct Scratch(PathBuf);

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn scratch() -> Scratch {
        static N: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "gh-idle-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Scratch(dir)
    }

    const NOTHING_POWER: &str = "DISPLAY:\nNone.\n\nSYSTEM:\nNone.\n\nAWAYMODE:\nNone.\n\nEXECUTION:\nNone.\n\nPERFBOOST:\nNone.\n\nACTIVELOCKSCREEN:\nNone.\n";

    #[test]
    fn samples_current_process_cpu_and_judges_windows_idle_and_busy_signals() {
        let dir = scratch();
        let machines = dir.0.join("Machines");
        let run = store::run_folder(&machines, "win");
        fs::create_dir_all(machines.join("win")).unwrap();
        fs::create_dir_all(&run).unwrap();
        fs::write(
            machines.join("win/machine.json"),
            r#"{"name":"Windows 11","kind":"windows","cores":4,"memory_mb":4096,"disk":"win.img"}"#,
        )
        .unwrap();
        let mut sleeper = std::process::Command::new("/bin/sleep").arg("5").spawn().unwrap();
        let child_pid = process::identify(sleeper.id() as i32).unwrap();
        process::write_file(&run.join(PID_FILE), &child_pid).unwrap();

        let sock = run.join("agent.sock");
        let listener = UnixListener::bind(&sock).unwrap();
        let reply_idle = json!({
            "ok": true,
            "input_seconds": 3600,
            "sessions": "0|0|services\n1|0|console\n",
            "power": NOTHING_POWER
        });
        let reply_busy = json!({
            "ok": true,
            "input_seconds": 12,
            "sessions": "0|0|services\n2|0|rdp-tcp#0\n",
            "power": NOTHING_POWER
        });
        let server = thread::spawn(move || {
            for response in [reply_idle, reply_busy] {
                let (stream, _) = listener.accept().unwrap();
                let mut line = String::new();
                let mut reader = BufReader::new(stream);
                reader.read_line(&mut line).unwrap();
                writeln!(reader.get_mut(), "{response}").unwrap();
                // macOS rejects a new read timeout once the peer has closed.
                assert!(reader.fill_buf().unwrap().is_empty());
            }
        });

        let summary1 = check_idle(&machines, "win", Duration::from_millis(50)).unwrap();
        assert_eq!(summary1.state, "idle", "{summary1:?}");

        let summary2 = check_idle(&machines, "win", Duration::from_millis(10)).unwrap();
        assert_eq!(summary2.state, "busy", "{summary2:?}");
        assert!(summary2.lines.iter().any(|l| l.contains("keyboard or mouse")));
        assert!(summary2.lines.iter().any(|l| l.contains("remote desktop")));
        server.join().unwrap();
        let _ = sleeper.kill();
        let _ = sleeper.wait();
    }

    #[test]
    fn linux_machine_judges_host_cpu_only_as_cannot_tell_when_quiet() {
        let dir = scratch();
        let machines = dir.0.join("Machines");
        let run = store::run_folder(&machines, "lin");
        fs::create_dir_all(machines.join("lin")).unwrap();
        fs::create_dir_all(&run).unwrap();
        fs::write(
            machines.join("lin/machine.json"),
            r#"{"name":"Ubuntu","kind":"ubuntu","cores":4,"memory_mb":4096,"disk":"lin.img"}"#,
        )
        .unwrap();
        let mut sleeper = std::process::Command::new("/bin/sleep").arg("5").spawn().unwrap();
        let child_pid = process::identify(sleeper.id() as i32).unwrap();
        process::write_file(&run.join(PID_FILE), &child_pid).unwrap();

        let summary = check_idle(&machines, "lin", Duration::from_millis(30)).unwrap();
        assert!(summary.state == "cannot_tell" || summary.state == "busy", "{summary:?}");
        assert!(!summary.limits.is_empty());
        let _ = sleeper.kill();
        let _ = sleeper.wait();
    }

    #[test]
    fn samples_standalone_native_vmm_process_via_vmm_pid_and_socket() {
        let dir = scratch();
        let machines = dir.0.join("Machines");
        let run = store::run_folder(&machines, "native");
        fs::create_dir_all(machines.join("native")).unwrap();
        fs::create_dir_all(&run).unwrap();
        fs::write(
            machines.join("native/machine.json"),
            r#"{"name":"Fedora","kind":"linux","cores":4,"memory_mb":4096,"disk":"fed.img"}"#,
        )
        .unwrap();
        let mut sleeper = std::process::Command::new("/bin/sleep").arg("5").spawn().unwrap();
        fs::write(run.join(crate::vmm::BACKEND_MARKER_FILE), "guesthouse-vmm\n").unwrap();
        fs::write(run.join(crate::vmm::NATIVE_PID_FILE), format!("{}\n", sleeper.id())).unwrap();

        let listener = UnixListener::bind(run.join(crate::vmm::NATIVE_CONTROL_SOCKET)).unwrap();
        let server = thread::spawn(move || {
            for _ in 0..2 {
                let (stream, _) = listener.accept().unwrap();
                let mut line = String::new();
                let mut reader = BufReader::new(stream);
                reader.read_line(&mut line).unwrap();
                writeln!(reader.get_mut(), r#"{{"ok":true,"running":true}}"#).unwrap();
            }
        });

        let cores_vmm = sample_vmm_cpu_cores(&machines, "native", Duration::from_millis(20)).unwrap();
        let cores_alias = sample_qemu_cpu_cores(&machines, "native", Duration::from_millis(20)).unwrap();
        assert!(cores_vmm >= 0.0);
        assert!(cores_alias >= 0.0);
        server.join().unwrap();
        let _ = sleeper.kill();
        let _ = sleeper.wait();
    }
}
