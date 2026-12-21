// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.0
//! Asking a program what it can do before it is trusted with a machine: a QEMU without `pvg-fwd`
//! would fail with a message nobody can act on. Each check runs the program for a moment with
//! a harmless argument and reads what it says.

use std::io::Read;
use std::path::Path;
use std::process::Stdio;
use std::time::{Duration, Instant};

/// How long a program gets to answer. They answer at once or not at all.
const ANSWER_WAIT: Duration = Duration::from_secs(5);

/// What was learned about each program, by its path, size and time of change: a program
/// answers the same until it is replaced, and asking runs it, which must not happen every
/// time a window is drawn.
fn cached(program: &Path, question: &str, ask: impl FnOnce() -> bool) -> bool {
    use std::collections::HashMap;
    use std::sync::{Mutex, OnceLock};
    static ANSWERS: OnceLock<Mutex<HashMap<String, bool>>> = OnceLock::new();
    let version = std::fs::metadata(program)
        .map(|m| format!("{}:{:?}", m.len(), m.modified().ok()))
        .unwrap_or_default();
    let key = format!("{}|{question}|{version}", program.display());
    let answers = ANSWERS.get_or_init(Mutex::default);
    if let Some(known) = answers.lock().unwrap_or_else(|e| e.into_inner()).get(&key) {
        return *known;
    }
    let answer = ask();
    answers.lock().unwrap_or_else(|e| e.into_inner()).insert(key, answer);
    answer
}

/// What a program printed, and whether it ended well.
pub(crate) struct Ran {
    pub succeeded: bool,
    pub stdout: String,
    pub stderr: String,
}

/// What `program args` prints on both outputs, or `None` if it would not run or did not answer.
fn say(program: &Path, args: &[&str]) -> Option<String> {
    let ran = run_briefly(program, args)?;
    Some(ran.stdout + &ran.stderr)
}

/// Runs `program args` and waits for it, but never longer than `ANSWER_WAIT` in all: `None` if
/// it would not run or was still going then (it is killed). Every program the agent runs to
/// answer a request goes through here, so that a request cannot wait on a program for good.
///
/// The pipes are read on their own threads: a read that ends only at end of file can wait for
/// good when some other process holds the pipe's write end. That can happen: a pipe made just
/// before another thread starts a program, on macOS, may be inherited by that program, which
/// may live for hours. The program's own output is complete once it has exited, so a read
/// that is still going at the deadline is given up on and its thread left to end alone.
pub(crate) fn run_briefly(program: impl AsRef<std::ffi::OsStr>, args: &[&str]) -> Option<Ran> {
    let mut child = crate::environment::Child::Tool
        .command(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .ok()?;
    let readers = [reader_of(child.stdout.take()?), reader_of(child.stderr.take()?)];
    let deadline = Instant::now() + ANSWER_WAIT;
    let mut exit = crate::watch::Watch::exit(child.id() as i32).ok();
    let status = loop {
        if let Some(status) = child.try_wait().ok()? {
            break status;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            return None;
        }
        let left = deadline.saturating_duration_since(Instant::now());
        if let Some(watch) = exit.take() {
            let _ = watch.wait(left);
        } else {
            std::thread::sleep(left.min(Duration::from_millis(20)));
        }
    };
    let [stdout, stderr] =
        readers.map(|reader| reader.recv_timeout(deadline.saturating_duration_since(Instant::now())).ok());
    Some(Ran { succeeded: status.success(), stdout: stdout?, stderr: stderr? })
}

/// Reads `pipe` to its end on a thread of its own and sends what it read.
fn reader_of(mut pipe: impl Read + Send + 'static) -> std::sync::mpsc::Receiver<String> {
    let (sender, receiver) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut text = String::new();
        let _ = pipe.read_to_string(&mut text);
        let _ = sender.send(text);
    });
    receiver
}

/// Whether QEMU has a device called `device`, from its own list (`-device help`).
pub fn qemu_has_device(program: &Path, device: &str) -> bool {
    cached(program, device, || say(program, &["-device", "help"]).is_some_and(|text| text.contains(device)))
}

/// Older file devices may lack either the writable or the project property.
pub fn qemu_has_virtiofs_property(program: &Path, property: &str) -> bool {
    cached(program, &format!("guesthouse-fs-pci {property}"), || {
        say(program, &["-device", "guesthouse-fs-pci,help"]).is_some_and(|text| {
            text.lines().any(|line| line.split_once('=').is_some_and(|(key, _)| key.trim() == property))
        })
    })
}

/// Whether QEMU's `pvg-fwd` can be made with Kosmodrom's part alone, from the device's own list of
/// properties (`kosm-only`, qemu/mac/patches/0015-pvg-fwd-kosmodrom-alone.patch).
pub fn qemu_has_kosm_only(program: &Path) -> bool {
    cached(program, "pvg-fwd kosm-only", || {
        say(program, &["-device", "pvg-fwd,help"]).is_some_and(|text| text.contains("kosm-only"))
    })
}

/// Whether QEMU's `pvg-fwd` supports a BAR 2 host-backed shared memory aperture
/// (`hostmem-size=`, qemu/mac/patches/0029-pvg-fwd-hostmem.patch).
pub fn qemu_has_hostmem(program: &Path) -> bool {
    cached(program, "pvg-fwd hostmem-size", || {
        say(program, &["-device", "pvg-fwd,help"]).is_some_and(|text| text.contains("hostmem-size="))
    })
}

/// Whether QEMU was built with virtio-9p support (`--enable-virtfs`).
pub fn qemu_has_virtfs(program: &Path) -> bool {
    qemu_has_device(program, "virtio-9p-pci")
}

/// Older QEMU builds only forward to a command or a single shared chardev.
/// Probe both ends so an older helper can still serve one connection on stdio.
pub(crate) fn webdav_socket(qemu: &Path, helper: &Path) -> bool {
    cached(qemu, "guestfwd unix-connect", || {
        say(qemu, &["-help"]).is_some_and(|text| text.contains("guestfwd=tcp:server:port-unix-connect:path"))
    }) && cached(helper, "share socket", || {
        say(helper, &["--help"]).is_some_and(|text| text.contains("guesthouse-share --socket"))
    })
}

/// Whether QEMU supports network backend `backend` from `-netdev help`.
pub fn qemu_has_netdev(program: &Path, backend: &str) -> bool {
    cached(program, &format!("netdev {backend}"), || {
        say(program, &["-netdev", "help"]).is_some_and(|text| text.lines().any(|line| line.trim() == backend))
    })
}

/// Only the user backend's own help counts. Other backends also have an MTU.
pub fn qemu_has_user_mtu(program: &Path) -> bool {
    cached(program, "netdev user mtu", || {
        say(program, &["-help"]).is_some_and(|text| text.contains("-netdev user,id=str[,mtu=bytes]"))
    })
}

/// Whether QEMU was built with macOS `vmnet-bridged` support (`--enable-vmnet`).
pub fn qemu_has_vmnet(program: &Path) -> bool {
    qemu_has_netdev(program, "vmnet-bridged")
}

/// Whether QEMU can play through `backend`, from its own list of them (`-audiodev help`), which
/// has one to a line.
pub fn qemu_has_audio(program: &Path, backend: &str) -> bool {
    cached(program, &format!("audio {backend}"), || {
        say(program, &["-audiodev", "help"])
            .is_some_and(|text| text.lines().any(|line| line.trim() == backend))
    })
}

/// Whether QEMU supports the `ram-swap` block driver (`-blockdev help`,
/// qemu/mac/patches/0030-block-ram-swap.patch).
pub fn qemu_has_ram_swap(program: &Path) -> bool {
    cached(program, "blockdev ram-swap", || {
        say(program, &["-blockdev", "help"])
            .is_some_and(|text| text.lines().any(|line| line.trim() == "ram-swap"))
    })
}

/// Whether QEMU has a user-creatable QOM object called `object` (`-object help`).
pub fn qemu_has_object(program: &Path, object: &str) -> bool {
    cached(program, &format!("object {object}"), || {
        say(program, &["-object", "help"]).is_some_and(|text| text.lines().any(|line| line.trim() == object))
    })
}

/// Whether QEMU supports Kosm-Input: the zero-JSON binary shared-memory input ring
/// (`guesthouse-input-ring`, qemu/mac/patches/0031-kosm-input.patch) plus VirtIO input devices.
pub fn qemu_has_kosm_input(program: &Path) -> bool {
    qemu_has_object(program, "guesthouse-input-ring")
        && qemu_has_device(program, "virtio-keyboard-pci")
        && qemu_has_device(program, "virtio-mouse-pci")
        && qemu_has_device(program, "virtio-tablet-pci")
}

/// Whether QEMU supports the Kosm-Bus Profil B paravirtual PCIe hub (`kosm-bus-pci`).
pub fn qemu_has_kosm_bus(program: &Path) -> bool {
    cached(program, "device kosm-bus-pci", || {
        say(program, &["-device", "kosm-bus-pci,help"])
            .is_some_and(|text| text.contains("kosm-bus-pci options:") || text.contains("run-dir="))
    })
}

/// Whether QEMU's `kosm-bus-pci` advertises `property=` (such as `fs-path`, `net-mac`, `audio-rate`).
pub fn qemu_has_kosm_bus_property(program: &Path, property: &str) -> bool {
    cached(program, &format!("kosm-bus-pci {property}"), || {
        say(program, &["-device", "kosm-bus-pci,help"]).is_some_and(|text| {
            text.lines().any(|line| line.split_once('=').is_some_and(|(key, _)| key.trim() == property))
        })
    })
}

/// Whether QEMU can run a machine's processors in x86's memory ordering (`-accel hvf,tso=on`,
/// qemu/mac/patches/0013-hvf-tso.patch). It is asked with a value the option does not take, so
/// that it ends before it makes a machine either way: a QEMU with the option says what it
/// expects, one without says it has no such property.
pub fn qemu_has_tso(program: &Path) -> bool {
    cached(program, "accel tso", || {
        say(program, &["-M", "none", "-accel", "hvf,tso=ask"])
            .is_some_and(|text| text.contains("'tso' expects"))
    })
}

/// Cap the text accepted from the running graphics helper.
const LONGEST_STATUS: usize = 64 * 1024;

fn graphics_reply(control: &Path, command: &[u8]) -> Result<String, String> {
    use guesthouse_basics::capped_line::read_capped_line;
    use std::io::{BufReader, Write};
    let mut stream = std::os::unix::net::UnixStream::connect(control)
        .map_err(|e| format!("the graphics process is not answering: {e}"))?;
    let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));
    stream.write_all(command).map_err(|e| e.to_string())?;
    read_capped_line(&mut BufReader::new(stream), LONGEST_STATUS)
        .map(Option::unwrap_or_default)
        .map_err(|e| e.to_string())
}

pub fn graphics_status(control: &Path) -> Result<serde_json::Value, String> {
    graphics_reply(control, b"status\n").map(|line| parse_status(&line))
}

/// GPU time spent executing this VM's Kosmodrom submissions on the Mac.
pub fn graphics_gpu_busy_percent(control: &Path) -> Option<f64> {
    let line = graphics_reply(control, b"gpu-busy\n").ok()?;
    let percent: f64 = line.trim().strip_prefix("gpu_busy_percent ")?.parse().ok()?;
    (0.0..=100.0).contains(&percent).then_some(percent)
}

fn parse_status(line: &str) -> serde_json::Value {
    let mut numbers = serde_json::Map::new();
    let words: Vec<&str> = line.split_whitespace().collect();
    for pair in words.windows(2) {
        if let Ok(n) = pair[1].parse::<u64>() {
            numbers.insert(pair[0].to_string(), n.into());
        } else if let Ok(flag) = pair[1].parse::<bool>() {
            numbers.insert(pair[0].to_string(), flag.into());
        } else if pair[0] == "kosm" && matches!(pair[1], "on" | "off") {
            numbers.insert("kosm".into(), (pair[1] == "on").into());
        } else if pair[0] == "picture" {
            numbers.insert("picture".into(), pair[1].into());
        }
    }
    numbers.into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn script(name: &str, body: &str) -> std::path::PathBuf {
        let path = std::env::temp_dir().join(format!("gh-probe-{name}-{}", std::process::id()));
        std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    #[test]
    fn a_qemu_is_asked_for_its_devices() {
        let has = script("has", r#"printf 'Misc devices:\nname "pvg-fwd", bus PCI\n'"#);
        let hasnt = script("hasnt", r#"printf 'Misc devices:\nname "virtio-gpu-pci"\n'"#);
        assert!(qemu_has_device(&has, "pvg-fwd"));
        assert!(!qemu_has_device(&hasnt, "pvg-fwd"));
        assert!(!qemu_has_virtfs(&hasnt));
        let _ = (std::fs::remove_file(has), std::fs::remove_file(hasnt));
    }

    #[test]
    fn a_qemu_is_asked_whether_pvg_fwd_makes_kosmodroms_device() {
        let knows = script("kosm", r#"printf 'pvg-fwd options:\n  kosm-only=<bool>\n  socket=<str>\n'"#);
        let doesnt = script("nokosm", r#"printf 'pvg-fwd options:\n  socket=<str>\n'"#);
        assert!(qemu_has_kosm_only(&knows));
        assert!(!qemu_has_kosm_only(&doesnt));
        assert!(!qemu_has_kosm_only(Path::new("/no/such/program")));
        let _ = (std::fs::remove_file(knows), std::fs::remove_file(doesnt));
    }

    #[test]
    fn a_qemu_is_asked_whether_pvg_fwd_supports_hostmem() {
        let knows = script(
            "hostmem",
            r#"printf 'pvg-fwd options:\n  hostmem-size=<size>\n  kosm-only=<bool>\n  socket=<str>\n'"#,
        );
        let doesnt =
            script("nohostmem", r#"printf 'pvg-fwd options:\n  kosm-only=<bool>\n  socket=<str>\n'"#);
        assert!(qemu_has_hostmem(&knows));
        assert!(!qemu_has_hostmem(&doesnt));
        assert!(!qemu_has_hostmem(Path::new("/no/such/program")));
        let _ = (std::fs::remove_file(knows), std::fs::remove_file(doesnt));
    }

    #[test]
    fn a_qemu_is_asked_what_it_plays_sound_through() {
        let plays = script("plays", r#"printf 'Available audio drivers:\nnone\ncoreaudio\nwav\n'"#);
        let silent = script("silent", r#"printf 'Available audio drivers:\nnone\nwav\n'"#);
        assert!(qemu_has_audio(&plays, "coreaudio"));
        assert!(!qemu_has_audio(&silent, "coreaudio"));
        // A word of the list's heading is not a backend.
        assert!(!qemu_has_audio(&plays, "audio"));
        assert!(!qemu_has_audio(Path::new("/no/such/program"), "coreaudio"));
        let _ = (std::fs::remove_file(plays), std::fs::remove_file(silent));
    }

    #[test]
    fn only_a_user_network_mtu_enables_large_mtu() {
        let with = script("mtu", r#"echo '-netdev user,id=str[,mtu=bytes][,ipv4=on|off]'"#);
        let without =
            script("nomtu", r#"echo '-netdev passt,id=str[,mtu=bytes]'; echo '-netdev user,id=str'"#);
        assert!(qemu_has_user_mtu(&with));
        assert!(!qemu_has_user_mtu(&without));
        assert!(!qemu_has_user_mtu(Path::new("/no/such/program")));
        let _ = (std::fs::remove_file(with), std::fs::remove_file(without));
    }

    #[test]
    fn a_qemu_is_asked_whether_it_supports_vmnet_bridged() {
        let with = script("vmnet", r#"printf 'Available netdev backend types:\nuser\nvmnet-bridged\n'"#);
        let without = script("novmnet", r#"printf 'Available netdev backend types:\nuser\nsocket\n'"#);
        assert!(qemu_has_vmnet(&with));
        assert!(!qemu_has_vmnet(&without));
        assert!(!qemu_has_vmnet(Path::new("/no/such/program")));
        let _ = (std::fs::remove_file(with), std::fs::remove_file(without));
    }

    #[test]
    fn a_qemu_is_asked_whether_it_supports_ram_swap() {
        let with = script("ramswap", r#"printf 'Available blockdev drivers:\nfile\nram-swap\nraw\n'"#);
        let without = script("noramswap", r#"printf 'Available blockdev drivers:\nfile\nraw\n'"#);
        assert!(qemu_has_ram_swap(&with));
        assert!(!qemu_has_ram_swap(&without));
        assert!(!qemu_has_ram_swap(Path::new("/no/such/program")));
        let _ = (std::fs::remove_file(with), std::fs::remove_file(without));
    }

    #[test]
    fn a_qemu_is_asked_whether_it_supports_kosm_input() {
        let with = script(
            "kosminput",
            r#"case "$1" in
  -object) printf 'List of user creatable objects:\n  guesthouse-input-ring\n  iothread\n' ;;
  -device) printf 'name "virtio-keyboard-pci"\nname "virtio-mouse-pci"\nname "virtio-tablet-pci"\n' ;;
esac"#,
        );
        let without = script(
            "nokosminput",
            r#"case "$1" in
  -object) printf 'List of user creatable objects:\n  iothread\n' ;;
  -device) printf 'name "virtio-keyboard-pci"\nname "virtio-mouse-pci"\nname "virtio-tablet-pci"\n' ;;
esac"#,
        );
        assert!(qemu_has_kosm_input(&with));
        assert!(!qemu_has_kosm_input(&without));
        assert!(!qemu_has_kosm_input(Path::new("/no/such/program")));
        let _ = (std::fs::remove_file(with), std::fs::remove_file(without));
    }

    #[test]
    fn a_qemu_is_asked_whether_it_supports_kosm_bus() {
        let with = script(
            "kosmbus",
            r#"printf 'kosm-bus-pci options:\n  run-dir=<str>\n  services=<str>\n  fs-path=<str>\n  net-mac=<str>\n  audio-rate=<uint32>\n'"#,
        );
        let without = script(
            "nokosmbus",
            r#"echo "qemu-system-aarch64: 'kosm-bus-pci' is not a valid device model name" >&2; exit 1"#,
        );
        assert!(qemu_has_kosm_bus(&with));
        assert!(qemu_has_kosm_bus_property(&with, "fs-path"));
        assert!(qemu_has_kosm_bus_property(&with, "net-mac"));
        assert!(qemu_has_kosm_bus_property(&with, "audio-rate"));
        assert!(!qemu_has_kosm_bus_property(&with, "no-such-prop"));
        assert!(!qemu_has_kosm_bus(&without));
        assert!(!qemu_has_kosm_bus_property(&without, "fs-path"));
        assert!(!qemu_has_kosm_bus(Path::new("/no/such/program")));
        let _ = (std::fs::remove_file(with), std::fs::remove_file(without));
    }

    #[test]
    fn a_qemu_is_asked_whether_it_knows_x86_ordering() {
        // What the patched QEMU and the one before it answer to `-accel hvf,tso=ask`.
        let knows = script(
            "tso",
            r#"echo "qemu-system-aarch64: -accel hvf,tso=ask: Parameter 'tso' expects 'on' or 'off'" >&2; exit 1"#,
        );
        let doesnt = script(
            "notso",
            r#"echo "qemu-system-aarch64: -accel hvf,tso=ask: Property 'hvf-accel.tso' not found" >&2; exit 1"#,
        );
        assert!(qemu_has_tso(&knows));
        assert!(!qemu_has_tso(&doesnt));
        assert!(!qemu_has_tso(Path::new("/no/such/program")));
        let _ = (std::fs::remove_file(knows), std::fs::remove_file(doesnt));
    }

    #[test]
    fn the_status_line_becomes_numbers() {
        let line = "ok picture 1024x768 presented 9 read 3 frames 803 interrupts 4 refused 0 spoiled false published 803 skipped 0 dropped 2 failed 0";
        let status = parse_status(line);
        assert_eq!(status["published"], 803);
        assert_eq!(status["dropped"], 2);
        assert_eq!(status["refused"], 0);
        assert_eq!(status["picture"], "1024x768");
        assert_eq!(status["spoiled"], false);
        assert_eq!(parse_status("ok spoiled true")["spoiled"], true);
        let desktop = parse_status("ok published 10 kosm on shown 42 cursor 5");
        assert_eq!(desktop["kosm"], true);
        assert_eq!(desktop["shown"], 42);
        assert_eq!(parse_status("ok kosm off shown 42")["kosm"], false);
    }

    #[test]
    fn a_pipe_another_process_keeps_open_does_not_hold_the_answer_up() {
        // The program is done at once; a process it left behind still holds its output.
        let leaves = script("leaves", "sleep 30 &\necho pvg-fwd");
        let started = Instant::now();
        assert!(!qemu_has_device(&leaves, "pvg-fwd"));
        assert!(started.elapsed() < ANSWER_WAIT + Duration::from_secs(2));
        let _ = std::fs::remove_file(leaves);
    }

    #[test]
    fn a_program_that_never_answers_is_given_up_on() {
        let slow = script("slow", "sleep 30");
        let started = Instant::now();
        assert!(!qemu_has_device(&slow, "pvg-fwd"));
        assert!(started.elapsed() < ANSWER_WAIT + Duration::from_secs(2));
        let _ = std::fs::remove_file(slow);
    }
}
