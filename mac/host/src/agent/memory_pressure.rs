// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.0
//! Host-to-guest memory-pressure controller.
//!
//! macOS delivers edge-triggered `.warning`/`.critical` pressure transitions from
//! `DispatchSource.makeMemoryPressureSource` and periodic 30 s sustained-pressure polls into
//! `guesthouse_agent_memory_pressure`. The callback returns immediately; background threads send
//! bounded (`<= 2 s`) non-blocking `trim_caches` requests (never synchronous `compact_memory`)
//! to running Linux VMs with `memory_give_back: true`, enforcing per-VM cooldowns and skipping
//! older helpers gracefully without error.

use super::{Agent, Slot, Status, lock};
use crate::guest_channel::{self, TrimAsk, TrimLevel, TrimReport};
use crate::{launch, store};
use std::collections::BTreeMap;
use std::thread;
use std::time::{Duration, Instant};

/// FFI pressure level matching `GUESTHOUSE_MEMORY_PRESSURE_WARNING`.
pub const PRESSURE_WARNING: u32 = 1;
/// FFI pressure level matching `GUESTHOUSE_MEMORY_PRESSURE_CRITICAL`.
pub const PRESSURE_CRITICAL: u32 = 2;

/// Hard upper bound for a single host-to-guest `trim_caches` exchange (`hello` + request).
pub const TRIM_TIMEOUT: Duration = Duration::from_secs(2);
/// Default host-side per-VM cooldown between `warn` dispatches (aligned with sustained 30 s poll).
pub const WARN_COOLDOWN: Duration = Duration::from_secs(25);
/// Default host-side per-VM cooldown between `critical` dispatches.
pub const CRITICAL_COOLDOWN: Duration = Duration::from_secs(5);

#[derive(Default)]
struct VmPressureState {
    last_any: Option<Instant>,
    last_critical: Option<Instant>,
    in_flight: bool,
    unsupported_run: Option<u64>,
}

/// Per-VM rate limiter and compatibility tracker for host-initiated cache trims.
pub(super) struct Controller {
    warn_cooldown: Duration,
    critical_cooldown: Duration,
    vms: BTreeMap<String, VmPressureState>,
}

impl Controller {
    pub(super) fn new() -> Self {
        Self::with_cooldowns(WARN_COOLDOWN, CRITICAL_COOLDOWN)
    }

    pub(super) fn with_cooldowns(warn_cooldown: Duration, critical_cooldown: Duration) -> Self {
        Self { warn_cooldown, critical_cooldown, vms: BTreeMap::new() }
    }

    /// Reserves a dispatch slot for `(id, run)` if none is already in flight, this run's helper
    /// has not already reported unsupported, and the per-VM cooldown has elapsed.
    /// Escalating from `Warn` to `Critical` is allowed without waiting for `warn_cooldown`.
    pub(super) fn try_acquire(&mut self, id: &str, run: u64, level: TrimLevel, now: Instant) -> bool {
        let state = self.vms.entry(id.to_owned()).or_default();
        if state.in_flight || state.unsupported_run == Some(run) {
            return false;
        }
        let blocked = match level {
            TrimLevel::Warn => {
                state.last_any.is_some_and(|t| now.saturating_duration_since(t) < self.warn_cooldown)
            }
            TrimLevel::Critical => {
                state.last_critical.is_some_and(|t| now.saturating_duration_since(t) < self.critical_cooldown)
            }
        };
        if blocked {
            return false;
        }
        state.in_flight = true;
        true
    }

    /// Completes an in-flight dispatch. Returns `true` if `unsupported` was newly recorded for
    /// `(id, run)` so the caller can log the compatibility notice once per run.
    pub(super) fn finish(
        &mut self,
        id: &str,
        run: u64,
        level: TrimLevel,
        now: Instant,
        unsupported: bool,
    ) -> bool {
        let state = self.vms.entry(id.to_owned()).or_default();
        state.in_flight = false;
        state.last_any = Some(now);
        if level == TrimLevel::Critical {
            state.last_critical = Some(now);
        }
        if unsupported {
            let first = state.unsupported_run != Some(run);
            state.unsupported_run = Some(run);
            return first;
        }
        false
    }

    fn release_aborted(&mut self, id: &str) {
        if let Some(state) = self.vms.get_mut(id) {
            state.in_flight = false;
        }
    }
}

struct InFlightGuard<'a> {
    agent: &'a Agent,
    id: &'a str,
    completed: bool,
}

impl Drop for InFlightGuard<'_> {
    fn drop(&mut self) {
        if !self.completed {
            lock(&self.agent.shared.pressure).release_aborted(self.id);
        }
    }
}

/// Delivers a macOS memory-pressure notification (`PRESSURE_WARNING` or `PRESSURE_CRITICAL`).
///
/// # Safety
/// `agent` came from `guesthouse_agent_new` and lives for the lifetime of the process.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn guesthouse_agent_memory_pressure(agent: *const Agent, level: u32) {
    // SAFETY: the agent shell keeps the agent alive for the lifetime of the listener.
    let Some(agent) = (unsafe { agent.as_ref() }) else { return };
    let level = match level {
        PRESSURE_WARNING => TrimLevel::Warn,
        PRESSURE_CRITICAL => TrimLevel::Critical,
        _ => return,
    };
    agent.handle_memory_pressure(level);
}

impl Agent {
    /// Non-blocking entry point for macOS memory-pressure notifications. Dispatches `trim_caches`
    /// on background threads to every eligible running Linux VM with `memory_give_back: true`.
    pub fn handle_memory_pressure(&self, level: TrimLevel) {
        let agent = self.clone();
        let _ = thread::Builder::new().name("gh-mempress".into()).spawn(move || {
            let _ = agent.dispatch_memory_pressure(level, TRIM_TIMEOUT);
        });
    }

    pub(super) fn debug_pressure(&self, level: &str) -> Result<(), String> {
        if !self.shared.debug_pressure {
            return Err("debug_pressure is disabled".into());
        }
        let Some(level) = TrimLevel::parse(level) else {
            return Err("expected warn or critical".into());
        };
        for handle in self.dispatch_memory_pressure(level, TRIM_TIMEOUT) {
            let _ = handle.join();
        }
        Ok(())
    }

    pub(super) fn trim_caches_request(
        &self,
        id: &str,
        level: &str,
        force: bool,
        compact: bool,
    ) -> Result<TrimReport, String> {
        let Some(level) = TrimLevel::parse(level) else {
            return Err("expected warn or critical".into());
        };
        let machine = store::find(&self.shared.config.machines, id)?;
        if machine.kind != launch::LINUX {
            return Err("trim_caches is only supported for Linux machines.".into());
        }
        let status = lock(&self.shared.slots).get(id).map(Slot::status).unwrap_or(Status::Stopped);
        if status != Status::Running {
            return Err(format!("machine {id} is not running"));
        }
        match guest_channel::ask_trim_caches_with_compact(
            &self.shared.config.machines,
            id,
            level,
            force,
            compact,
            TRIM_TIMEOUT,
        ) {
            TrimAsk::Done(report) => {
                log_trim_report(id, &report);
                Ok(report)
            }
            TrimAsk::Unsupported { version } => Err(match version {
                Some(v) => format!("guest helper (version {v}) does not support trim_caches"),
                None => "guest helper does not support trim_caches".into(),
            }),
            TrimAsk::Refused(reason) => Err(guesthouse_basics::text::shown_short(&reason, 200)),
            TrimAsk::Absent => Err("guest agent did not answer trim_caches in time".into()),
        }
    }

    fn dispatch_memory_pressure(&self, level: TrimLevel, timeout: Duration) -> Vec<thread::JoinHandle<()>> {
        let candidates: Vec<(String, u64)> = {
            let slots = lock(&self.shared.slots);
            slots
                .iter()
                .filter(|(_, slot)| slot.status() == Status::Running && !slot.install.is_running())
                .map(|(id, slot)| (id.clone(), slot.run))
                .collect()
        };
        let mut handles = Vec::new();
        for (id, run) in candidates {
            let eligible = store::find(&self.shared.config.machines, &id)
                .is_ok_and(|m| m.kind == launch::LINUX && m.memory_give_back);
            if !eligible {
                continue;
            }
            if !lock(&self.shared.pressure).try_acquire(&id, run, level, Instant::now()) {
                continue;
            }
            let agent = self.clone();
            let vm_id = id.clone();
            if let Ok(handle) = thread::Builder::new().name(format!("gh-trim-{id}")).spawn(move || {
                agent.trim_one(&vm_id, run, level, timeout);
            }) {
                handles.push(handle);
            } else {
                lock(&self.shared.pressure).release_aborted(&id);
            }
        }
        handles
    }

    fn trim_one(&self, id: &str, run: u64, level: TrimLevel, timeout: Duration) {
        let mut guard = InFlightGuard { agent: self, id, completed: false };
        let outcome = guest_channel::ask_trim_caches(&self.shared.config.machines, id, level, false, timeout);
        let unsupported = matches!(outcome, TrimAsk::Unsupported { .. });
        let first_unsupported =
            lock(&self.shared.pressure).finish(id, run, level, Instant::now(), unsupported);
        guard.completed = true;
        match outcome {
            TrimAsk::Done(report) => log_trim_report(id, &report),
            TrimAsk::Unsupported { version } => {
                if first_unsupported {
                    match version {
                        Some(v) => eprintln!(
                            "guesthouse-agent: {id}: memory_pressure skipped: guest helper (version {v}) does not support trim_caches"
                        ),
                        None => eprintln!(
                            "guesthouse-agent: {id}: memory_pressure skipped: guest helper does not support trim_caches"
                        ),
                    }
                }
            }
            TrimAsk::Refused(reason) => {
                let safe = guesthouse_basics::text::shown_short(&reason, 200);
                eprintln!("guesthouse-agent: {id}: memory_pressure level={} refused: {safe}", level.word());
            }
            TrimAsk::Absent => {
                eprintln!(
                    "guesthouse-agent: {id}: memory_pressure level={} absent (timeout or no guest agent)",
                    level.word()
                );
            }
        }
    }
}

fn log_trim_report(id: &str, report: &TrimReport) {
    if report.throttled {
        eprintln!(
            "guesthouse-agent: {id}: memory_pressure level={} throttled=true freed_kib=0 mem_available_kib={} cached_kib={}",
            report.level.word(),
            report.mem_available_kib,
            report.cached_kib,
        );
    } else {
        eprintln!(
            "guesthouse-agent: {id}: memory_pressure level={} freed_kib={} mem_available_kib={} cached_kib={} compacted={}",
            report.level.word(),
            report.freed_kib,
            report.mem_available_kib,
            report.cached_kib,
            report.compacted,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::pause::tests::config;
    use crate::protocol::Response;
    use serde_json::{Value, json};
    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::net::UnixListener;
    use std::path::Path;
    use std::process::{Child, Command, Stdio};

    fn world(debug_pressure: Option<&str>) -> (tempfile::TempDir, Agent) {
        let dir = tempfile::tempdir_in("/tmp").unwrap();
        let agent = Agent::with_debug_options(config(dir.path().join("Machines")), None, debug_pressure);
        (dir, agent)
    }

    fn add_vm(agent: &Agent, id: &str, kind: &str, status: Status, memory_give_back: bool) -> UnixListener {
        let folder = agent.shared.config.machines.join(id);
        std::fs::create_dir_all(&folder).unwrap();
        let settings = json!({
            "name": id,
            "kind": kind,
            "disk": "disk.img",
            "cores": 2,
            "memory_mb": 4096,
            "memory_give_back": memory_give_back,
        });
        std::fs::write(folder.join(store::MACHINE_FILE), settings.to_string()).unwrap();
        let socket = guest_channel::socket_path(&agent.shared.config.machines, id);
        std::fs::create_dir_all(socket.parent().unwrap()).unwrap();
        let mut slots = lock(&agent.shared.slots);
        let slot = slots.entry(id.into()).or_default();
        slot.status = Some(status);
        slot.run = 1;
        UnixListener::bind(socket).unwrap()
    }

    fn untouched(listener: &UnixListener) {
        listener.set_nonblocking(true).unwrap();
        assert_eq!(listener.accept().unwrap_err().kind(), std::io::ErrorKind::WouldBlock);
    }

    #[test]
    fn rate_limiter_enforces_per_vm_cooldowns_escalation_in_flight_and_unsupported_runs() {
        let mut ctrl = Controller::new();
        let t0 = Instant::now();

        // First warn acquires; concurrent warn or critical while in-flight is rejected.
        assert!(ctrl.try_acquire("fed", 1, TrimLevel::Warn, t0));
        assert!(!ctrl.try_acquire("fed", 1, TrimLevel::Warn, t0));
        assert!(!ctrl.try_acquire("fed", 1, TrimLevel::Critical, t0));
        // Another VM is independent.
        assert!(ctrl.try_acquire("deb", 1, TrimLevel::Warn, t0));
        ctrl.finish("deb", 1, TrimLevel::Warn, t0, false);

        ctrl.finish("fed", 1, TrimLevel::Warn, t0, false);
        // Sustained warn within 25 s is blocked; escalating to critical is allowed immediately.
        assert!(!ctrl.try_acquire("fed", 1, TrimLevel::Warn, t0 + Duration::from_secs(10)));
        assert!(!ctrl.try_acquire("fed", 1, TrimLevel::Warn, t0 + Duration::from_secs(24)));
        assert!(ctrl.try_acquire("fed", 1, TrimLevel::Critical, t0 + Duration::from_secs(1)));
        ctrl.finish("fed", 1, TrimLevel::Critical, t0 + Duration::from_secs(1), false);

        // Repeat critical within 5 s is blocked, then allowed at +6 s.
        assert!(!ctrl.try_acquire("fed", 1, TrimLevel::Critical, t0 + Duration::from_secs(5)));
        assert!(ctrl.try_acquire("fed", 1, TrimLevel::Critical, t0 + Duration::from_secs(6)));
        ctrl.finish("fed", 1, TrimLevel::Critical, t0 + Duration::from_secs(6), false);

        // Sustained warn after critical waits 25 s (blocked at +30 s, allowed at +31 s).
        assert!(!ctrl.try_acquire("fed", 1, TrimLevel::Warn, t0 + Duration::from_secs(30)));
        assert!(ctrl.try_acquire("fed", 1, TrimLevel::Warn, t0 + Duration::from_secs(31)));
        // Marking run 1 unsupported suppresses future tries for run 1, logged once.
        assert!(ctrl.finish("fed", 1, TrimLevel::Warn, t0 + Duration::from_secs(31), true));
        assert!(!ctrl.try_acquire("fed", 1, TrimLevel::Critical, t0 + Duration::from_secs(90)));
        // A new run (run 2) is probed fresh.
        assert!(ctrl.try_acquire("fed", 2, TrimLevel::Warn, t0 + Duration::from_secs(90)));
        assert!(ctrl.finish("fed", 2, TrimLevel::Warn, t0 + Duration::from_secs(90), true));
        assert!(!ctrl.finish("fed", 2, TrimLevel::Warn, t0 + Duration::from_secs(90), true));
    }

    #[test]
    fn dispatcher_targets_only_running_linux_vms_with_memory_give_back() {
        let (_dir, agent) = world(Some("1"));
        let eligible = add_vm(&agent, "lin-on", "linux", Status::Running, true);
        let no_balloon = add_vm(&agent, "lin-off", "linux", Status::Running, false);
        let paused = add_vm(&agent, "lin-paused", "linux", Status::Paused, true);
        let windows = add_vm(&agent, "win", "windows", Status::Running, true);

        let guest = thread::spawn(move || {
            let (mut stream, _) = eligible.accept().unwrap();
            let mut lines = BufReader::new(stream.try_clone().unwrap()).lines();
            let hello: Value = serde_json::from_str(&lines.next().unwrap().unwrap()).unwrap();
            assert_eq!(hello["op"], "hello");
            writeln!(stream, r#"{{"ok":true,"guest":"linux","version":6,"drop_stream":1}}"#).unwrap();
            let trim: Value = serde_json::from_str(&lines.next().unwrap().unwrap()).unwrap();
            assert_eq!(trim, json!({ "op": "trim_caches", "level": "warn" }));
            writeln!(
                stream,
                r#"{{"ok":true,"level":"warn","throttled":false,"compacted":false,"freed_kib":524288,"mem_available_kib":3145728,"cached_kib":262144}}"#
            )
            .unwrap();
        });

        let reply: Response =
            serde_json::from_str(&agent.handle(r#"{"v":1,"id":1,"op":"debug_pressure","level":"warn"}"#))
                .unwrap();
        assert!(reply.ok, "{reply:?}");
        guest.join().unwrap();

        for listener in [no_balloon, paused, windows] {
            untouched(&listener);
        }
    }

    #[test]
    fn ffi_entry_point_ignores_null_or_unknown_level_and_dispatches_asynchronously() {
        // SAFETY: null pointer is explicitly tolerated.
        unsafe { guesthouse_agent_memory_pressure(std::ptr::null(), PRESSURE_WARNING) };

        let (_dir, agent) = world(None);
        let listener = add_vm(&agent, "ffi-lin", "linux", Status::Running, true);

        // Unknown level does nothing.
        // SAFETY: `agent` outlives the non-blocking dispatch call.
        unsafe { guesthouse_agent_memory_pressure(&raw const agent, 99) };
        thread::sleep(Duration::from_millis(50));

        let guest = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut lines = BufReader::new(stream.try_clone().unwrap()).lines();
            assert_eq!(
                serde_json::from_str::<Value>(&lines.next().unwrap().unwrap()).unwrap()["op"],
                "hello"
            );
            writeln!(stream, r#"{{"ok":true,"guest":"linux","version":6,"drop_stream":1}}"#).unwrap();
            let req: Value = serde_json::from_str(&lines.next().unwrap().unwrap()).unwrap();
            writeln!(
                stream,
                r#"{{"ok":true,"level":"critical","throttled":false,"compacted":false,"freed_kib":1024,"mem_available_kib":2048,"cached_kib":512}}"#
            )
            .unwrap();
            req
        });

        let started = Instant::now();
        // SAFETY: `agent` stays alive while the call returns asynchronously.
        unsafe { guesthouse_agent_memory_pressure(&raw const agent, PRESSURE_CRITICAL) };
        assert!(started.elapsed() < Duration::from_millis(200));
        assert_eq!(guest.join().unwrap(), json!({ "op": "trim_caches", "level": "critical" }));
    }

    #[test]
    fn old_v4_or_unknown_helpers_are_skipped_gracefully_without_repeating_in_the_same_run() {
        let (_dir, agent) = world(Some("1"));
        let old_v4 = add_vm(&agent, "v4", "linux", Status::Running, true);
        let unknown_op = add_vm(&agent, "unk", "linux", Status::Running, true);

        let g_v4 = thread::spawn(move || {
            let (mut stream, _) = old_v4.accept().unwrap();
            let mut lines = BufReader::new(stream.try_clone().unwrap()).lines();
            assert_eq!(
                serde_json::from_str::<Value>(&lines.next().unwrap().unwrap()).unwrap()["op"],
                "hello"
            );
            writeln!(stream, r#"{{"ok":true,"guest":"linux","version":4,"drop_stream":1}}"#).unwrap();
            old_v4
        });
        let g_unk = thread::spawn(move || {
            let (mut stream, _) = unknown_op.accept().unwrap();
            let mut lines = BufReader::new(stream.try_clone().unwrap()).lines();
            assert_eq!(
                serde_json::from_str::<Value>(&lines.next().unwrap().unwrap()).unwrap()["op"],
                "hello"
            );
            writeln!(stream, r#"{{"ok":true,"guest":"linux","version":6,"drop_stream":1}}"#).unwrap();
            let req: Value = serde_json::from_str(&lines.next().unwrap().unwrap()).unwrap();
            assert_eq!(req["op"], "trim_caches");
            writeln!(stream, r#"{{"ok":false,"error":"Unknown operation: trim_caches"}}"#).unwrap();
            unknown_op
        });

        let first = agent.handle(r#"{"v":1,"id":1,"op":"debug_pressure","level":"warn"}"#);
        assert!(first.contains(r#""ok":true"#), "{first}");
        let old_v4 = g_v4.join().unwrap();
        let unknown_op = g_unk.join().unwrap();

        // A second critical pressure event in the same run skips both unsupported helpers.
        let second = agent.handle(r#"{"v":1,"id":2,"op":"debug_pressure","level":"critical"}"#);
        assert!(second.contains(r#""ok":true"#), "{second}");
        untouched(&old_v4);
        untouched(&unknown_op);
    }

    #[test]
    fn debug_pressure_requires_opt_in_on_unsigned_agent_and_trim_op_validates_machine() {
        let (dir, _) = world(None);
        let req = r#"{"v":1,"id":1,"op":"debug_pressure","level":"warn"}"#;
        for (signed, opt) in [(false, None), (false, Some("0")), (true, Some("1"))] {
            let mut cfg = config(dir.path().join("Machines"));
            cfg.signed = signed;
            let denied = Agent::with_debug_options(cfg, None, opt);
            assert!(denied.handle(req).contains("debug_pressure is disabled"));
        }

        let (_dir, agent) = world(Some("1"));
        let _stopped = add_vm(&agent, "off", "linux", Status::Stopped, true);
        let _win = add_vm(&agent, "win", "windows", Status::Running, false);
        assert!(
            agent
                .handle(r#"{"v":1,"id":2,"op":"trim_caches","machine":"off","level":"warn"}"#)
                .contains("not running")
        );
        assert!(
            agent
                .handle(r#"{"v":1,"id":3,"op":"trim_caches","machine":"win","level":"warn"}"#)
                .contains("Linux")
        );
        assert!(
            agent
                .handle(r#"{"v":1,"id":4,"op":"trim_caches","machine":"off","level":"normal"}"#)
                .contains("expected warn or critical")
        );
    }

    struct ChildGuard(Child);
    impl Drop for ChildGuard {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    /// End-to-end test over a real Unix domain socket between the Rust `Agent` host dispatcher
    /// (`debug_pressure` and `trim_caches` JSON ops) and the real `guesthouse-guest-agent.py`
    /// daemon (`serve` + `handle` + `trim_caches`) with mocked `/proc/meminfo` and `/proc/sys/vm/*`.
    #[test]
    fn end_to_end_host_dispatcher_talks_to_real_python_guest_agent_over_unix_socket() {
        let (dir, agent) = world(Some("1"));
        let id = "fedora";
        let folder = agent.shared.config.machines.join(id);
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(
            folder.join(store::MACHINE_FILE),
            json!({
                "name": "Fedora",
                "kind": "linux",
                "disk": "disk.img",
                "cores": 4,
                "memory_mb": 8192,
                "memory_give_back": true
            })
            .to_string(),
        )
        .unwrap();
        let socket = guest_channel::socket_path(&agent.shared.config.machines, id);
        std::fs::create_dir_all(socket.parent().unwrap()).unwrap();
        {
            let mut slots = lock(&agent.shared.slots);
            let slot = slots.entry(id.into()).or_default();
            slot.status = Some(Status::Running);
            slot.run = 1;
        }

        let mock_proc = dir.path().join("proc");
        std::fs::create_dir_all(&mock_proc).unwrap();
        let helper_py =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("src/guest_channel/guesthouse-guest-agent.py");
        assert!(helper_py.is_file(), "missing {}", helper_py.display());

        let harness = r#"
import os, runpy, socket, sys

helper_path, sock_path, proc_dir = sys.argv[1:4]
h = runpy.run_path(helper_path)
g = h["trim_caches"].__globals__

meminfo = os.path.join(proc_dir, "meminfo")
drop_caches = os.path.join(proc_dir, "drop_caches")
compact = os.path.join(proc_dir, "compact_memory")
log_path = os.path.join(proc_dir, "writes.log")

def write_mem(free_kib, avail_kib, cached_kib):
    with open(meminfo, "w", encoding="ascii") as f:
        f.write(
            f"MemTotal:       8388608 kB\n"
            f"MemFree:        {free_kib} kB\n"
            f"MemAvailable:   {avail_kib} kB\n"
            f"Cached:         {cached_kib} kB\n"
        )

write_mem(1048576, 4194304, 2621440)
open(drop_caches, "w").close()
open(compact, "w").close()

def fake_write(path, value):
    with open(path, "w", encoding="ascii") as f:
        f.write(value)
    with open(log_path, "a", encoding="ascii") as f:
        f.write(f"{os.path.basename(path)}={value.strip()}\n")
    if path == drop_caches:
        if value.strip() == "1":
            write_mem(2621440, 4456448, 1048576)
        elif value.strip() == "3":
            write_mem(3670016, 4718592, 524288)

g["PORT"] = os.path.join(proc_dir, "absent-virtio-port")
g["PROC_MEMINFO"] = meminfo
g["PROC_DROP_CACHES"] = drop_caches
g["PROC_COMPACT_MEMORY"] = compact
g["write_sysctl"] = fake_write

class SocketPort:
    def __init__(self, conn):
        self.conn = conn
    def read(self, n):
        return self.conn.recv(n)
    def write(self, data):
        self.conn.sendall(data)

srv = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
srv.bind(sock_path)
srv.listen(4)
print("READY", flush=True)
drops = h["Drops"]()
try:
    while True:
        conn, _ = srv.accept()
        with conn:
            h["serve"](SocketPort(conn), drops)
finally:
    drops.close()
    srv.close()
"#;

        let mut child = Command::new("python3")
            .args(["-I", "-c", harness])
            .arg(&helper_py)
            .arg(&socket)
            .arg(&mock_proc)
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .expect("spawn python3 guest agent harness");

        let mut ready_line = String::new();
        BufReader::new(child.stdout.take().unwrap()).read_line(&mut ready_line).unwrap();
        assert_eq!(ready_line.trim(), "READY");
        let _guard = ChildGuard(child);

        // 1. Trigger host-side warn pressure via debug_pressure -> writes drop_caches=1.
        let r1: Response =
            serde_json::from_str(&agent.handle(r#"{"v":1,"id":1,"op":"debug_pressure","level":"warn"}"#))
                .unwrap();
        assert!(r1.ok, "{r1:?}");
        assert_eq!(std::fs::read_to_string(mock_proc.join("writes.log")).unwrap(), "drop_caches=1\n");

        // 2. Immediate second warn is suppressed by host rate limiter -> no additional writes.
        let r2: Response =
            serde_json::from_str(&agent.handle(r#"{"v":1,"id":2,"op":"debug_pressure","level":"warn"}"#))
                .unwrap();
        assert!(r2.ok, "{r2:?}");
        assert_eq!(std::fs::read_to_string(mock_proc.join("writes.log")).unwrap(), "drop_caches=1\n");

        // 3. Escalation to critical proceeds immediately -> writes drop_caches=3 ONLY (no compact_memory).
        let r3: Response =
            serde_json::from_str(&agent.handle(r#"{"v":1,"id":3,"op":"debug_pressure","level":"critical"}"#))
                .unwrap();
        assert!(r3.ok, "{r3:?}");
        assert_eq!(
            std::fs::read_to_string(mock_proc.join("writes.log")).unwrap(),
            "drop_caches=1\ndrop_caches=3\n"
        );

        // 4. Direct agent trim_caches without force hits guest-side cooldown -> throttled=true.
        let r4: Response = serde_json::from_str(
            &agent.handle(r#"{"v":1,"id":4,"op":"trim_caches","machine":"fedora","level":"critical"}"#),
        )
        .unwrap();
        assert!(r4.ok, "{r4:?}");
        let throttled = r4.trim.unwrap();
        assert!(throttled.throttled);
        assert!(!throttled.compacted);
        assert_eq!(throttled.freed_kib, 0);
        assert_eq!(throttled.mem_available_kib, 4_718_592);

        // 5. Simulate fresh pagecache growth, then direct agent trim_caches with force=true
        // bypasses cooldown and returns live reclaim counters without compaction.
        std::fs::write(
            mock_proc.join("meminfo"),
            "MemTotal:       8388608 kB\nMemFree:        1048576 kB\nMemAvailable:   4194304 kB\nCached:         2621440 kB\n",
        )
        .unwrap();
        let r5: Response =
            serde_json::from_str(&agent.handle(
                r#"{"v":1,"id":5,"op":"trim_caches","machine":"fedora","level":"warn","force":true}"#,
            ))
            .unwrap();
        assert!(r5.ok, "{r5:?}");
        let forced = r5.trim.unwrap();
        assert!(!forced.throttled);
        assert!(!forced.compacted);
        assert_eq!(forced.level, TrimLevel::Warn);
        assert_eq!(forced.freed_kib, 1_572_864);
        assert_eq!(forced.mem_available_kib, 4_456_448);
        assert_eq!(forced.cached_kib, 1_048_576);
        assert_eq!(
            std::fs::read_to_string(mock_proc.join("writes.log")).unwrap(),
            "drop_caches=1\ndrop_caches=3\ndrop_caches=1\n"
        );

        // 6. Direct agent trim_caches with critical + force + compact=true explicitly compacts.
        std::fs::write(
            mock_proc.join("meminfo"),
            "MemTotal:       8388608 kB\nMemFree:        1048576 kB\nMemAvailable:   4194304 kB\nCached:         2621440 kB\n",
        )
        .unwrap();
        let r6: Response = serde_json::from_str(&agent.handle(
            r#"{"v":1,"id":6,"op":"trim_caches","machine":"fedora","level":"critical","force":true,"compact":true}"#,
        ))
        .unwrap();
        assert!(r6.ok, "{r6:?}");
        let compacted = r6.trim.unwrap();
        assert!(!compacted.throttled);
        assert!(compacted.compacted);
        assert_eq!(compacted.level, TrimLevel::Critical);
        assert_eq!(compacted.freed_kib, 2_621_440);
        assert_eq!(
            std::fs::read_to_string(mock_proc.join("writes.log")).unwrap(),
            "drop_caches=1\ndrop_caches=3\ndrop_caches=1\ndrop_caches=3\ncompact_memory=1\n"
        );
    }
}
