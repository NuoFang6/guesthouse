// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Bounded helper execution (`run_briefly`) and graphics process control-socket queries.

use std::io::Read;
use std::path::Path;
use std::process::Stdio;
use std::time::{Duration, Instant};

/// How long a program gets to answer. They answer at once or not at all.
const ANSWER_WAIT: Duration = Duration::from_secs(5);

/// What a program printed, and whether it ended well.
pub(crate) struct Ran {
    pub succeeded: bool,
    pub stdout: String,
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
    let [stdout, _stderr] =
        readers.map(|reader| reader.recv_timeout(deadline.saturating_duration_since(Instant::now())).ok());
    Some(Ran { succeeded: status.success(), stdout: stdout? })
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
        let leaves = script("leaves", "sleep 30 &\necho ok");
        let started = Instant::now();
        assert!(run_briefly(&leaves, &[]).is_none());
        assert!(started.elapsed() < ANSWER_WAIT + Duration::from_secs(2));
        let _ = std::fs::remove_file(leaves);
    }

    #[test]
    fn a_program_that_never_answers_is_given_up_on() {
        let slow = script("slow", "sleep 30");
        let started = Instant::now();
        assert!(run_briefly(&slow, &[]).is_none());
        assert!(started.elapsed() < ANSWER_WAIT + Duration::from_secs(2));
        let _ = std::fs::remove_file(slow);
    }
}
