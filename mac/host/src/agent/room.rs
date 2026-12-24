// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Gives Windows its screen size back when an Osmose viewer ended without doing so: it crashed, or
//! the graphics process answered later than a quit waits. Here and not in the app, which may be
//! closed while the machine runs on.

use super::{Agent, Status, lock};
use crate::screen_size::{self, Room, Told};
use crate::store;
use std::thread;
use std::time::{Duration, Instant};

/// Between two tries for a machine whose graphics process did not take the size.
const AGAIN: Duration = Duration::from_secs(5);

impl Agent {
    /// Called once a second, like `tick_rest`. A viewer that is still there holds the `Room`.
    pub(super) fn tick_room(&self, now: Instant) {
        let running: Vec<String> = lock(&self.shared.slots)
            .iter()
            .filter(|(_, slot)| {
                slot.status() == Status::Running
                    && !slot.resume_pending
                    && slot.size_back.is_none_or(|last| now.saturating_duration_since(last) >= AGAIN)
            })
            .map(|(id, _)| id.clone())
            .collect();
        for id in running {
            let run_dir = store::run_folder(&self.shared.config.machines, &id);
            if !screen_size::is_large(&run_dir) {
                continue;
            }
            let Ok(Some(room)) = Room::take(&run_dir, Duration::ZERO) else { continue };
            // It may have been given back just before the lock came free.
            if !room.is_large() {
                continue;
            }
            if let Some(slot) = lock(&self.shared.slots).get_mut(&id) {
                slot.size_back = Some(now);
            }
            let machines = self.shared.config.machines.clone();
            thread::spawn(move || {
                let told = store::find(&machines, &id).and_then(|machine| room.put_back(&machine));
                match told {
                    Ok(Told::Applied(mode)) => {
                        eprintln!("guesthouse-agent: {id}: Osmose ended, the screen is {mode} again");
                    }
                    Ok(_) => {}
                    Err(why) => {
                        eprintln!("guesthouse-agent: {id}: could not give the screen its size back: {why}");
                    }
                }
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::pause::tests::config;
    use super::*;
    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::net::UnixListener;
    use std::sync::mpsc;

    const WAIT: Duration = Duration::from_secs(5);
    const QUIET: Duration = Duration::from_millis(250);

    #[test]
    fn a_size_an_ended_viewer_left_is_given_back_and_a_living_viewers_is_not() {
        let dir = tempfile::tempdir_in("/tmp").unwrap();
        let machines = dir.path().join("Machines");
        let source = |file: &str| {
            let path = dir.path().join(file);
            std::fs::write(&path, file).unwrap();
            path
        };
        let request = crate::create::NewMachine {
            name: "roomy".into(),
            cores: 2,
            memory_mb: 4096,
            disk: source("disk"),
            firmware_code: source("code"),
            firmware_vars: source("vars"),
            disk_folder: None,
            host_memory_mb: 16384,
            host_cores: 8,
        };
        std::fs::create_dir_all(&machines).unwrap();
        crate::create::create(&machines, &request).unwrap();
        let machine = store::find(&machines, "roomy").unwrap();
        let launch = machine.launch.as_ref().unwrap();
        let run = store::run_folder(&machines, "roomy");
        assert_eq!(launch.run_dir, run, "the viewer and the agent mean one folder");
        std::fs::create_dir_all(&run).unwrap();
        std::fs::create_dir_all(launch.host_control.parent().unwrap()).unwrap();
        let graphics = UnixListener::bind(&launch.host_control).unwrap();
        let (tx, heard) = mpsc::channel();
        thread::spawn(move || {
            // Refuses once, then takes every size.
            for (n, stream) in graphics.incoming().flatten().enumerate() {
                let mut line = String::new();
                BufReader::new(&stream).read_line(&mut line).unwrap();
                writeln!(&stream, "{}", if n == 1 { "error busy" } else { "ok 1 modes" }).unwrap();
                let _ = tx.send(line);
            }
        });
        let agent = Agent::new(config(machines.clone()));
        lock(&agent.shared.slots).entry("roomy".into()).or_default().status = Some(Status::Running);
        let now = Instant::now();

        // Nothing was left.
        agent.tick_room(now);
        assert!(heard.recv_timeout(QUIET).is_err());

        // A viewer has the large screen: it stays, however often the agent looks.
        let viewer = Room::take(&run, Duration::ZERO).unwrap().unwrap();
        viewer.make_large(&machine).unwrap();
        assert!(heard.recv_timeout(WAIT).unwrap().starts_with("modes 5120x2880@"));
        agent.tick_room(now);
        agent.tick_room(now + AGAIN);
        assert!(heard.recv_timeout(QUIET).is_err());

        // It is gone, and the first try is refused.
        drop(viewer);
        agent.tick_room(now);
        assert!(!heard.recv_timeout(WAIT).unwrap().starts_with("modes 5120x2880@"));
        // Until that try let go of it.
        drop(Room::take(&run, WAIT).unwrap().unwrap());
        assert!(screen_size::is_large(&run));
        agent.tick_room(now + AGAIN / 2);
        assert!(heard.recv_timeout(QUIET).is_err(), "not every second");

        // A new viewer waits for a try that is under way, then has the large screen for good.
        agent.tick_room(now + AGAIN);
        let viewer = Room::take(&run, WAIT).unwrap().unwrap();
        assert!(!heard.recv_timeout(WAIT).unwrap().starts_with("modes 5120x2880@"));
        assert!(!viewer.is_large(), "given back before the new viewer had its turn");
        viewer.make_large(&machine).unwrap();
        assert!(heard.recv_timeout(WAIT).unwrap().starts_with("modes 5120x2880@"));
        agent.tick_room(now + AGAIN * 3);
        assert!(heard.recv_timeout(QUIET).is_err());
        assert!(viewer.is_large());

        // The machine goes off under it: its next run is not given a size for that.
        agent.clear_up("roomy", 0, &run, false, || {});
        assert!(!screen_size::is_large(&run));
        assert!(Room::take(&run, Duration::ZERO).unwrap().is_none(), "the lock is still the viewer's");
    }
}
