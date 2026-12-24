// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Agent-side automatic rest after the last Osmose window closes.
//!
//! All rest decisions happen here under `Agent`'s slot lock so that a pause or shutdown can never
//! race a program opening, a user's Continue or Show Screen, a snapshot, or system sleep.

use super::shutdown::By;
use super::{Agent, Status, lock};
use crate::idle;
use crate::protocol::{AppWindowsState, ContinueFor};
use crate::rest::{self, After, STALE_AFTER};
use crate::state::{self, Event};
use crate::store;
use guesthouse_idle_core::{Verdict, describe, judge};
use std::thread;
use std::time::Instant;

impl Agent {
    /// Continues a paused machine, updating its `for_apps` ownership note and recording an opening
    /// when a program is being launched.
    pub(super) fn continue_machine(&self, id: &str, why: Option<ContinueFor>) -> Result<(), String> {
        let now = Instant::now();
        let (ticket, for_apps) = {
            let mut slots = lock(&self.shared.slots);
            let slot = slots.entry(id.to_owned()).or_default();
            let before = slot.status();
            let new = state::next(&before, &Event::Continue).map_err(|refused| refused.0)?;
            let was_paused = before == Status::Paused;
            slot.for_apps = rest::note_on_continue(slot.for_apps, was_paused, why);
            if why == Some(ContinueFor::OpenApp) {
                slot.rest.record_opening(now);
            }
            let ticket = if new != before {
                slot.ticket += 1;
                slot.resume_pending = true;
                self.set(id, slot, new);
                Some(slot.ticket)
            } else {
                None
            };
            (ticket, slot.for_apps)
        };
        rest::sync_note(&store::run_folder(&self.shared.config.machines, id), id, for_apps);
        if let Some(ticket) = ticket {
            let agent = self.clone();
            let id = id.to_owned();
            thread::spawn(move || agent.tell(&id, ticket, "cont"));
        }
        Ok(())
    }

    /// Handles Osmose viewer and program-opening reports from the viewer or app.
    pub(super) fn app_windows_state(&self, id: &str, state: AppWindowsState) -> Result<(), String> {
        let now = Instant::now();
        match state {
            AppWindowsState::Empty => {
                let mut slots = lock(&self.shared.slots);
                if let Some(slot) = slots.get_mut(id)
                    && slot.status() == Status::Running
                    && !slot.install.is_running()
                    && !slot.snapshotting
                {
                    slot.rest.report_empty(now);
                }
                Ok(())
            }
            AppWindowsState::Active => {
                let mut slots = lock(&self.shared.slots);
                if let Some(slot) = slots.get_mut(id) {
                    slot.rest.report_active();
                }
                Ok(())
            }
            AppWindowsState::Opening => {
                let resumed = {
                    let mut slots = lock(&self.shared.slots);
                    let slot = slots.entry(id.to_owned()).or_default();
                    slot.rest.record_opening(now);
                    if slot.status() == Status::Paused {
                        slot.for_apps =
                            rest::note_on_continue(slot.for_apps, true, Some(ContinueFor::OpenApp));
                        slot.ticket += 1;
                        slot.resume_pending = true;
                        let ticket = slot.ticket;
                        self.set(id, slot, Status::Running);
                        Some((ticket, slot.for_apps))
                    } else {
                        None
                    }
                };
                if let Some((ticket, for_apps)) = resumed {
                    rest::sync_note(&store::run_folder(&self.shared.config.machines, id), id, for_apps);
                    let agent = self.clone();
                    let id = id.to_owned();
                    thread::spawn(move || agent.tell(&id, ticket, "cont"));
                }
                Ok(())
            }
            AppWindowsState::Screen => {
                {
                    let mut slots = lock(&self.shared.slots);
                    if let Some(slot) = slots.get_mut(id) {
                        slot.for_apps = rest::note_on_show_screen();
                        slot.rest.clear();
                    }
                }
                rest::remove_note(&store::run_folder(&self.shared.config.machines, id));
                Ok(())
            }
            AppWindowsState::Closed => {
                let mut slots = lock(&self.shared.slots);
                if let Some(slot) = slots.get_mut(id) {
                    slot.rest.clear();
                }
                Ok(())
            }
        }
    }

    /// Checks whether any running machine with no Osmose windows is due for an idle check.
    /// Called once a second from the agent's housekeeping loop (and directly with a fake clock in tests).
    pub(super) fn tick_rest(&self, now: Instant) {
        let wait = self.shared.rest_wait;
        let due: Vec<(String, u64, u64, u64, bool)> = {
            let mut slots = lock(&self.shared.slots);
            let mut due = Vec::new();
            for (id, slot) in slots.iter_mut() {
                if slot.status() != Status::Running
                    || slot.resume_pending
                    || slot.install.is_running()
                    || slot.snapshotting
                {
                    continue;
                }
                if let Some(epoch) = slot.rest.due(now, wait, wait, STALE_AFTER) {
                    due.push((id.clone(), slot.run, slot.ticket, epoch, slot.for_apps));
                }
            }
            due
        };
        for (id, run, ticket, epoch, for_apps) in due {
            let machine = match store::find(&self.shared.config.machines, &id) {
                Ok(machine) => machine,
                Err(_) => {
                    self.abort_rest_check(&id, epoch, now);
                    continue;
                }
            };
            let after = rest::after_last_window(machine.on_close, for_apps, false, true);
            if after == After::Nothing {
                self.abort_rest_check(&id, epoch, now);
                continue;
            }
            let agent = self.clone();
            let name = machine.name;
            thread::spawn(move || agent.check_and_rest(&id, run, ticket, epoch, &name));
        }
    }

    fn abort_rest_check(&self, id: &str, epoch: u64, now: Instant) {
        let mut slots = lock(&self.shared.slots);
        if let Some(slot) = slots.get_mut(id) {
            let _ = slot.rest.finish_check(epoch, now, self.shared.rest_wait, STALE_AFTER, false);
        }
    }

    /// Runs off the slots lock: checks remote view, samples CPU and guest idle signals, then
    /// re-validates every condition atomically under the slots lock before pausing or shutting down.
    fn check_and_rest(&self, id: &str, run: u64, ticket: u64, epoch: u64, name: &str) {
        if self.has_remote_viewer(id) {
            eprintln!("guesthouse-agent: {id}: no Osmose window is open, and a remote viewer is connected");
            self.abort_rest_check(id, epoch, Instant::now());
            return;
        }
        let reading = match idle::read_idle(&self.shared.config.machines, id, self.shared.rest_cpu_window) {
            Ok((_, reading)) => reading,
            Err(why) => {
                eprintln!("guesthouse-agent: {id}: could not check if idle: {why}");
                self.abort_rest_check(id, epoch, Instant::now());
                return;
            }
        };
        let limits = rest::limits(self.shared.rest_wait);
        let verdict = judge(&reading, &limits);
        if verdict != Verdict::Idle {
            let why = rest::on_one_line(&describe(&reading, &limits, name));
            eprintln!("guesthouse-agent: {id}: no Osmose window is open, and it is not quiet yet. {why}");
            self.abort_rest_check(id, epoch, Instant::now());
            return;
        }
        let Ok(machine) = store::find(&self.shared.config.machines, id) else {
            self.abort_rest_check(id, epoch, Instant::now());
            return;
        };
        let wait = self.shared.rest_wait;
        let now = Instant::now();
        let committed = {
            let mut slots = lock(&self.shared.slots);
            let Some(slot) = slots.get_mut(id) else { return };
            let still_eligible = slot.run == run
                && slot.ticket == ticket
                && slot.status() == Status::Running
                && !slot.resume_pending
                && !slot.install.is_running()
                && !slot.snapshotting;
            let after =
                rest::after_last_window(machine.on_close, slot.for_apps, slot.install.is_running(), true);
            let may_commit = still_eligible
                && after != After::Nothing
                && slot.rest.finish_check(epoch, now, wait, STALE_AFTER, true);
            if !may_commit {
                let _ = slot.rest.finish_check(epoch, now, wait, STALE_AFTER, false);
                None
            } else {
                let event = match after {
                    After::Pause => Event::Pause,
                    After::Shutdown => Event::ShutDown,
                    After::Nothing => unreachable!(),
                };
                match state::next(&slot.status(), &event) {
                    Ok(new) if new != slot.status() => {
                        slot.ticket += 1;
                        slot.resume_pending = false;
                        if after == After::Shutdown {
                            slot.again = None;
                        }
                        self.set(id, slot, new);
                        Some((slot.ticket, after))
                    }
                    _ => None,
                }
            }
        };
        match committed {
            Some((new_ticket, After::Pause)) => {
                eprintln!("guesthouse-agent: {id}: its last Osmose window has closed, so it is paused");
                self.tell(id, new_ticket, "stop");
            }
            Some((new_ticket, After::Shutdown)) => {
                eprintln!(
                    "guesthouse-agent: {id}: its last Osmose window has closed, so it is asked to shut down"
                );
                self.begin_power_off(id, new_ticket, false, By::Button);
            }
            Some((_, After::Nothing)) | None => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::PID_FILE;
    use crate::agent::pause::tests::config;
    use crate::process;
    use crate::store::OnClose;
    use serde_json::{Value, json};
    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::net::UnixListener;
    use std::sync::mpsc::{self, Receiver};
    use std::time::Duration;

    const WAIT: Duration = Duration::from_secs(5);
    const QUIET: Duration = Duration::from_millis(250);
    const REST_WAIT: Duration = Duration::from_millis(120);
    const CPU_WINDOW: Duration = Duration::from_millis(20);
    const NOTHING_POWER: &str = "DISPLAY:\nNone.\n\nSYSTEM:\nNone.\n\nAWAYMODE:\nNone.\n\nEXECUTION:\nNone.\n\nPERFBOOST:\nNone.\n\nACTIVELOCKSCREEN:\nNone.\n";
    const VIDEO_POWER: &str = "DISPLAY:\n[PROCESS] vlc.exe\nPlaying video\n\nSYSTEM:\nNone.\n\nAWAYMODE:\nNone.\n\nEXECUTION:\nNone.\n\nPERFBOOST:\nNone.\n\nACTIVELOCKSCREEN:\nNone.\n";
    const SOUND_POWER: &str = "DISPLAY:\nNone.\n\nSYSTEM:\n[DRIVER] Kosm Audio\nAn audio stream is currently in use.\n\nAWAYMODE:\nNone.\n\nEXECUTION:\nNone.\n\nPERFBOOST:\nNone.\n\nACTIVELOCKSCREEN:\nNone.\n";

    struct Rig {
        _dir: tempfile::TempDir,
        agent: Agent,
        vmm: Receiver<String>,
        sleeper: std::process::Child,
    }

    impl Drop for Rig {
        fn drop(&mut self) {
            let _ = self.sleeper.kill();
            let _ = self.sleeper.wait();
        }
    }

    fn setup(
        status: Status,
        for_apps: bool,
        on_close: OnClose,
        refuse_vmm: &'static str,
        guest_replies: Vec<Value>,
        guest_delay: Duration,
    ) -> Rig {
        let dir = tempfile::tempdir_in("/tmp").unwrap();
        let machines = dir.path().join("Machines");
        let folder = machines.join("win");
        let run = store::run_folder(&machines, "win");
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::create_dir_all(&run).unwrap();
        std::fs::write(
            folder.join(store::MACHINE_FILE),
            json!({
                "name": "Windows 11",
                "kind": "windows",
                "cores": 4,
                "memory_mb": 4096,
                "disk": "win.img",
                "on_close": on_close.name(),
            })
            .to_string(),
        )
        .unwrap();

        let sleeper = std::process::Command::new("/bin/sleep").arg("30").spawn().unwrap();
        let pid = process::identify(sleeper.id() as i32).unwrap();

        let vmm_listener = UnixListener::bind(run.join(crate::vmm::NATIVE_CONTROL_SOCKET)).unwrap();
        let (vmm_tx, vmm_rx) = mpsc::channel();
        thread::spawn(move || {
            for stream in vmm_listener.incoming() {
                let Ok(mut stream) = stream else { return };
                let mut line = String::new();
                if BufReader::new(stream.try_clone().unwrap()).read_line(&mut line).unwrap_or(0) == 0 {
                    continue;
                }
                let req: Value = serde_json::from_str(&line).unwrap();
                let op = req["op"].as_str().unwrap_or_default().to_owned();
                let reply = match op.as_str() {
                    "status" => r#"{"ok":true,"running":true}"#.to_owned(),
                    name if name == refuse_vmm => r#"{"ok":false,"error":"refused"}"#.to_owned(),
                    _ => r#"{"ok":true}"#.to_owned(),
                };
                let _ = writeln!(stream, "{reply}");
                if op != "status" {
                    let _ = vmm_tx.send(op);
                }
            }
        });

        if !guest_replies.is_empty() {
            let guest_listener = UnixListener::bind(run.join("agent.sock")).unwrap();
            thread::spawn(move || {
                for reply in guest_replies {
                    let Ok((mut stream, _)) = guest_listener.accept() else { return };
                    let mut line = String::new();
                    let _ = BufReader::new(stream.try_clone().unwrap()).read_line(&mut line);
                    if !guest_delay.is_zero() {
                        thread::sleep(guest_delay);
                    }
                    let req: Value = serde_json::from_str(&line).unwrap_or(Value::Null);
                    let mut resp = reply;
                    if let Some(sid) = req.get("sync_id") {
                        resp["sync_id"] = sid.clone();
                    }
                    let _ = writeln!(stream, "{resp}");
                }
            });
        }

        let agent = Agent::with_rest_options(config(machines), REST_WAIT, CPU_WINDOW);
        process::write_file(&run.join(PID_FILE), &pid).unwrap();
        {
            let mut slots = lock(&agent.shared.slots);
            let slot = slots.entry("win".into()).or_default();
            slot.status = Some(status);
            slot.for_apps = for_apps;
            slot.pid = Some(pid);
        }
        rest::sync_note(&run, "win", for_apps);
        Rig { _dir: dir, agent, vmm: vmm_rx, sleeper }
    }

    fn quiet_guest() -> Value {
        json!({
            "ok": true,
            "input_seconds": 3600,
            "sessions": "0|0|services\n1|0|console\n",
            "power": NOTHING_POWER,
            "network_bytes": 1000
        })
    }

    fn state(agent: &Agent) -> Status {
        lock(&agent.shared.slots)["win"].status()
    }

    fn wait_state(agent: &Agent, want: Status) {
        let deadline = Instant::now() + WAIT;
        while state(agent) != want && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(15));
        }
        assert_eq!(state(agent), want);
    }

    fn send(agent: &Agent, req: Value) -> Value {
        serde_json::from_str(&agent.handle(&req.to_string())).unwrap()
    }

    #[test]
    fn a_for_apps_machine_pauses_after_empty_wait_when_windows_is_quiet() {
        let rig = setup(Status::Running, true, OnClose::Default, "", vec![quiet_guest()], Duration::ZERO);
        assert_eq!(
            send(&rig.agent, json!({"v":1,"id":1,"op":"app_windows","machine":"win","state":"empty"}))["ok"],
            true
        );
        // Too soon: stays running.
        rig.agent.tick_rest(Instant::now());
        assert_eq!(state(&rig.agent), Status::Running);

        // Past REST_WAIT: idleness is checked and the machine pauses.
        rig.agent.tick_rest(Instant::now() + REST_WAIT + Duration::from_millis(10));
        assert_eq!(rig.vmm.recv_timeout(WAIT).unwrap(), "stop");
        wait_state(&rig.agent, Status::Paused);
    }

    #[test]
    fn user_started_user_continued_or_show_screen_machines_stay_on_under_default() {
        // User-started machine does not pause even when empty and quiet.
        let rig = setup(Status::Running, false, OnClose::Default, "", vec![quiet_guest()], Duration::ZERO);
        send(&rig.agent, json!({"v":1,"id":1,"op":"app_windows","machine":"win","state":"empty"}));
        rig.agent.tick_rest(Instant::now() + REST_WAIT + Duration::from_millis(10));
        assert!(rig.vmm.recv_timeout(QUIET).is_err());
        assert_eq!(state(&rig.agent), Status::Running);

        // Show Screen clears for_apps on a machine that came up for apps.
        let rig = setup(Status::Running, true, OnClose::Default, "", vec![quiet_guest()], Duration::ZERO);
        send(&rig.agent, json!({"v":1,"id":1,"op":"app_windows","machine":"win","state":"screen"}));
        assert!(!lock(&rig.agent.shared.slots)["win"].for_apps);
        assert!(!rest::read_note(&store::run_folder(&rig.agent.shared.config.machines, "win"), "win"));
        send(&rig.agent, json!({"v":1,"id":2,"op":"app_windows","machine":"win","state":"empty"}));
        rig.agent.tick_rest(Instant::now() + REST_WAIT + Duration::from_millis(10));
        assert!(rig.vmm.recv_timeout(QUIET).is_err());
        assert_eq!(state(&rig.agent), Status::Running);

        // User Continue clears for_apps too.
        let rig = setup(Status::Paused, true, OnClose::Default, "", vec![quiet_guest()], Duration::ZERO);
        send(&rig.agent, json!({"v":1,"id":1,"op":"continue","machine":"win"}));
        assert_eq!(rig.vmm.recv_timeout(WAIT).unwrap(), "cont");
        wait_state(&rig.agent, Status::Running);
        assert!(!lock(&rig.agent.shared.slots)["win"].for_apps);
        send(&rig.agent, json!({"v":1,"id":2,"op":"app_windows","machine":"win","state":"empty"}));
        rig.agent.tick_rest(Instant::now() + REST_WAIT + Duration::from_millis(10));
        assert!(rig.vmm.recv_timeout(QUIET).is_err());
    }

    #[test]
    fn on_close_keep_pause_and_shutdown_act_whoever_started_the_machine() {
        // Keep never pauses even when for_apps is true.
        let rig = setup(Status::Running, true, OnClose::Keep, "", vec![quiet_guest()], Duration::ZERO);
        send(&rig.agent, json!({"v":1,"id":1,"op":"app_windows","machine":"win","state":"empty"}));
        rig.agent.tick_rest(Instant::now() + REST_WAIT + Duration::from_millis(10));
        assert!(rig.vmm.recv_timeout(QUIET).is_err());
        assert_eq!(state(&rig.agent), Status::Running);

        // Pause pauses even when the user started the machine.
        let rig = setup(Status::Running, false, OnClose::Pause, "", vec![quiet_guest()], Duration::ZERO);
        send(&rig.agent, json!({"v":1,"id":1,"op":"app_windows","machine":"win","state":"empty"}));
        rig.agent.tick_rest(Instant::now() + REST_WAIT + Duration::from_millis(10));
        assert_eq!(rig.vmm.recv_timeout(WAIT).unwrap(), "stop");
        wait_state(&rig.agent, Status::Paused);

        // Shutdown asks the guest to power off via the button.
        let rig = setup(Status::Running, false, OnClose::Shutdown, "", vec![quiet_guest()], Duration::ZERO);
        send(&rig.agent, json!({"v":1,"id":1,"op":"app_windows","machine":"win","state":"empty"}));
        rig.agent.tick_rest(Instant::now() + REST_WAIT + Duration::from_millis(10));
        assert_eq!(rig.vmm.recv_timeout(WAIT).unwrap(), "powerdown");
        assert!(matches!(state(&rig.agent), Status::ShuttingDown { .. }));
    }

    #[test]
    fn download_video_sound_rdp_or_unanswered_idle_keep_the_machine_running_and_recheck() {
        // Busy download, video, sound, RDP, then finally quiet on the fifth look.
        let replies = vec![
            json!({"ok":true,"input_seconds":3600,"sessions":"0|0|services\n1|0|console\n","power":NOTHING_POWER,"network_bytes":5_000_000}),
            json!({"ok":true,"input_seconds":3600,"sessions":"0|0|services\n1|0|console\n","power":VIDEO_POWER,"network_bytes":1000}),
            json!({"ok":true,"input_seconds":3600,"sessions":"0|0|services\n1|0|console\n","power":SOUND_POWER,"network_bytes":1000}),
            json!({"ok":true,"input_seconds":3600,"sessions":"0|0|services\n2|0|rdp-tcp#0\n","power":NOTHING_POWER,"network_bytes":1000}),
            quiet_guest(),
        ];
        let rig = setup(Status::Running, true, OnClose::Default, "", replies, Duration::ZERO);
        send(&rig.agent, json!({"v":1,"id":1,"op":"app_windows","machine":"win","state":"empty"}));
        let mut fake_now = Instant::now() + REST_WAIT + Duration::from_millis(10);
        for _ in 0..4 {
            rig.agent.tick_rest(fake_now);
            let deadline = Instant::now() + WAIT;
            while lock(&rig.agent.shared.slots)["win"].rest.is_checking() && Instant::now() < deadline {
                thread::sleep(Duration::from_millis(10));
            }
            assert!(!lock(&rig.agent.shared.slots)["win"].rest.is_checking());
            assert_eq!(state(&rig.agent), Status::Running);
            assert!(rig.vmm.try_recv().is_err());
            send(&rig.agent, json!({"v":1,"id":2,"op":"app_windows","machine":"win","state":"empty"}));
            fake_now += REST_WAIT + Duration::from_millis(10);
        }
        rig.agent.tick_rest(fake_now);
        assert_eq!(rig.vmm.recv_timeout(WAIT).unwrap(), "stop");
        wait_state(&rig.agent, Status::Paused);

        // Missing guest agent (cannot tell) keeps the machine running.
        let rig = setup(Status::Running, true, OnClose::Default, "", vec![], Duration::ZERO);
        send(&rig.agent, json!({"v":1,"id":1,"op":"app_windows","machine":"win","state":"empty"}));
        rig.agent.tick_rest(Instant::now() + REST_WAIT + Duration::from_millis(10));
        assert!(rig.vmm.recv_timeout(QUIET).is_err());
        assert_eq!(state(&rig.agent), Status::Running);
    }

    #[test]
    fn opening_during_an_idle_check_aborts_the_pause_and_opening_after_pause_continues_it() {
        // Race 1: Opening arrives while the idle check is in flight -> pause is aborted.
        let rig = setup(
            Status::Running,
            true,
            OnClose::Default,
            "",
            vec![quiet_guest()],
            Duration::from_millis(150),
        );
        send(&rig.agent, json!({"v":1,"id":1,"op":"app_windows","machine":"win","state":"empty"}));
        rig.agent.tick_rest(Instant::now() + REST_WAIT + Duration::from_millis(10));
        thread::sleep(Duration::from_millis(50));
        assert_eq!(
            send(&rig.agent, json!({"v":1,"id":2,"op":"app_windows","machine":"win","state":"opening"}))["ok"],
            true
        );
        assert!(rig.vmm.recv_timeout(QUIET).is_err(), "pause must be aborted");
        assert_eq!(state(&rig.agent), Status::Running);

        // Race 2: Pause already won -> Opening immediately continues the machine for apps.
        let rig = setup(Status::Paused, false, OnClose::Default, "", vec![], Duration::ZERO);
        assert_eq!(
            send(&rig.agent, json!({"v":1,"id":1,"op":"app_windows","machine":"win","state":"opening"}))["ok"],
            true
        );
        assert_eq!(rig.vmm.recv_timeout(WAIT).unwrap(), "cont");
        wait_state(&rig.agent, Status::Running);
        assert!(lock(&rig.agent.shared.slots)["win"].for_apps);
    }

    #[test]
    fn continue_wake_window_preserves_note_and_open_app_only_marks_paused_machines() {
        // WakeWindow keeps for_apps=true.
        let rig = setup(Status::Paused, true, OnClose::Default, "", vec![], Duration::ZERO);
        send(&rig.agent, json!({"v":1,"id":1,"op":"continue","machine":"win","for_apps":"wake_window"}));
        assert_eq!(rig.vmm.recv_timeout(WAIT).unwrap(), "cont");
        assert!(lock(&rig.agent.shared.slots)["win"].for_apps);

        // WakeWindow keeps for_apps=false.
        let rig = setup(Status::Paused, false, OnClose::Default, "", vec![], Duration::ZERO);
        send(&rig.agent, json!({"v":1,"id":1,"op":"continue","machine":"win","for_apps":"wake_window"}));
        assert_eq!(rig.vmm.recv_timeout(WAIT).unwrap(), "cont");
        assert!(!lock(&rig.agent.shared.slots)["win"].for_apps);

        // OpenApp on an already-running user-started machine does not turn on for_apps.
        let rig = setup(Status::Running, false, OnClose::Default, "", vec![], Duration::ZERO);
        send(&rig.agent, json!({"v":1,"id":1,"op":"continue","machine":"win","for_apps":"open_app"}));
        assert!(!lock(&rig.agent.shared.slots)["win"].for_apps);
        assert!(rig.vmm.recv_timeout(QUIET).is_err());
    }

    #[test]
    fn a_refused_stop_rolls_back_to_running_and_adopted_run_keeps_its_for_apps_note() {
        let rig = setup(Status::Running, true, OnClose::Default, "stop", vec![quiet_guest()], Duration::ZERO);
        send(&rig.agent, json!({"v":1,"id":1,"op":"app_windows","machine":"win","state":"empty"}));
        rig.agent.tick_rest(Instant::now() + REST_WAIT + Duration::from_millis(10));
        assert_eq!(rig.vmm.recv_timeout(WAIT).unwrap(), "stop");
        wait_state(&rig.agent, Status::Running);

        // Adoption reads the persisted `for-apps` note from the run folder.
        let dir = tempfile::tempdir_in("/tmp").unwrap();
        let machines = dir.path().join("Machines");
        let run = store::run_folder(&machines, "adopted");
        std::fs::create_dir_all(&run).unwrap();
        let me = process::identify(std::process::id() as i32).unwrap();
        process::write_file(&run.join(PID_FILE), &me).unwrap();
        rest::write_note(&run, "adopted").unwrap();
        let listener = UnixListener::bind(run.join(crate::vmm::NATIVE_CONTROL_SOCKET)).unwrap();
        thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                let mut line = String::new();
                let _ = BufReader::new(stream.try_clone().unwrap()).read_line(&mut line);
                let _ = writeln!(stream, r#"{{"ok":true,"running":false}}"#);
            }
        });
        let agent = Agent::new(config(machines));
        let slots = lock(&agent.shared.slots);
        assert_eq!(slots["adopted"].status(), Status::Paused);
        assert!(slots["adopted"].for_apps);
    }

    #[test]
    fn remote_viewer_keeps_machine_running_and_sleep_preserves_for_apps() {
        // Remote viewer connected keeps the machine running.
        let rig = setup(Status::Running, true, OnClose::Default, "", vec![quiet_guest()], Duration::ZERO);
        let mut info = crate::protocol::ShareInfo::off("win");
        info.state = crate::protocol::ShareState::Listening;
        info.viewer = Some("iPad".into());
        rig.agent.set_share_info("win", info);
        send(&rig.agent, json!({"v":1,"id":1,"op":"app_windows","machine":"win","state":"empty"}));
        rig.agent.tick_rest(Instant::now() + REST_WAIT + Duration::from_millis(10));
        assert!(rig.vmm.recv_timeout(QUIET).is_err());
        assert_eq!(state(&rig.agent), Status::Running);

        // Pause-on-sleep holds and resumes without clearing for_apps, and leaves an already-rested
        // machine paused across sleep/wake.
        let dir = tempfile::tempdir_in("/tmp").unwrap();
        let machines = dir.path().join("Machines");
        let folder = machines.join("win");
        let run = store::run_folder(&machines, "win");
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::create_dir_all(&run).unwrap();
        std::fs::write(
            folder.join(store::MACHINE_FILE),
            json!({
                "name": "Windows 11",
                "kind": "windows",
                "cores": 4,
                "memory_mb": 4096,
                "disk": "win.img",
                "pause_on_sleep": true,
            })
            .to_string(),
        )
        .unwrap();
        let sleeper = std::process::Command::new("/bin/sleep").arg("30").spawn().unwrap();
        let pid = process::identify(sleeper.id() as i32).unwrap();
        let vmm_listener = UnixListener::bind(run.join(crate::vmm::NATIVE_CONTROL_SOCKET)).unwrap();
        let (vmm_tx, vmm_rx) = mpsc::channel();
        thread::spawn(move || {
            let mut running = true;
            for stream in vmm_listener.incoming() {
                let Ok(mut stream) = stream else { return };
                let mut line = String::new();
                if BufReader::new(stream.try_clone().unwrap()).read_line(&mut line).unwrap_or(0) == 0 {
                    continue;
                }
                let req: Value = serde_json::from_str(&line).unwrap();
                let op = req["op"].as_str().unwrap_or_default().to_owned();
                let reply = match op.as_str() {
                    "status" => json!({"ok": true, "running": running}),
                    "stop" => {
                        running = false;
                        json!({"ok": true})
                    }
                    "cont" => {
                        running = true;
                        json!({"ok": true})
                    }
                    _ => json!({"ok": true}),
                };
                let _ = writeln!(stream, "{reply}");
                if op != "status" {
                    let _ = vmm_tx.send(op);
                }
            }
        });
        let guest_listener = UnixListener::bind(run.join("agent.sock")).unwrap();
        thread::spawn(move || {
            for stream in guest_listener.incoming() {
                let Ok(mut stream) = stream else { return };
                let mut line = String::new();
                if BufReader::new(stream.try_clone().unwrap()).read_line(&mut line).unwrap_or(0) == 0 {
                    continue;
                }
                let req: Value = serde_json::from_str(&line).unwrap_or(Value::Null);
                let mut resp = if req["op"] == "idle" {
                    quiet_guest()
                } else {
                    json!({"ok": true, "guest": "windows", "version": 4})
                };
                if let Some(sid) = req.get("sync_id") {
                    resp["sync_id"] = sid.clone();
                }
                let _ = writeln!(stream, "{resp}");
            }
        });
        let agent = Agent::with_all(config(machines), Some("1"), None, false, REST_WAIT, CPU_WINDOW);
        process::write_file(&run.join(PID_FILE), &pid).unwrap();
        {
            let mut slots = lock(&agent.shared.slots);
            let slot = slots.entry("win".into()).or_default();
            slot.status = Some(Status::Running);
            slot.for_apps = true;
            slot.pid = Some(pid);
        }
        // Sleep and wake keep for_apps = true.
        assert_eq!(send(&agent, json!({"v":1,"id":1,"op":"debug_power","event":"will_sleep"}))["ok"], true);
        assert_eq!(vmm_rx.recv_timeout(WAIT).unwrap(), "stop");
        assert_eq!(state(&agent), Status::Paused);
        assert_eq!(send(&agent, json!({"v":1,"id":2,"op":"debug_power","event":"did_wake"}))["ok"], true);
        assert_eq!(vmm_rx.recv_timeout(WAIT).unwrap(), "cont");
        wait_state(&agent, Status::Running);
        let deadline = Instant::now() + WAIT;
        while lock(&agent.shared.slots)["win"].resume_pending && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(5));
        }
        assert!(lock(&agent.shared.slots)["win"].for_apps);

        // After auto-rest pauses it, a subsequent sleep + wake leaves it paused.
        send(&agent, json!({"v":1,"id":3,"op":"app_windows","machine":"win","state":"empty"}));
        agent.tick_rest(Instant::now() + REST_WAIT + Duration::from_millis(10));
        assert_eq!(vmm_rx.recv_timeout(WAIT).unwrap(), "stop");
        wait_state(&agent, Status::Paused);
        assert_eq!(send(&agent, json!({"v":1,"id":4,"op":"debug_power","event":"will_sleep"}))["ok"], true);
        assert_eq!(send(&agent, json!({"v":1,"id":5,"op":"debug_power","event":"did_wake"}))["ok"], true);
        assert!(vmm_rx.recv_timeout(QUIET).is_err());
        assert_eq!(state(&agent), Status::Paused);
        let mut sleeper = sleeper;
        let _ = sleeper.kill();
        let _ = sleeper.wait();
    }
}
