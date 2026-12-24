// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! The copy of the screen that a Windows guest's kernel asks for, made without a guest. The process is jailed as the
//! one that copies a guest's screen is, and Direct3D 12 has to start there with the card's own driver.
//!
//! In a usual run of the tests Windows' own renderer takes it, which works in software. With
//! `GUESTHOUSE_GPU_CARD=amd` (or `nvidia`, not yet tested) it's the PC's own card, `GUESTHOUSE_GPU_STEP` says the
//! size and how many copies, as in `64x64,1`, and `GUESTHOUSE_GPU_LOG` names a file that isn't there yet. Each line
//! is on the disk before what it announces is done: the process waits until it's told so. At the first thing that
//! isn't right it's told nothing more, and then it does nothing more. If `GUESTHOUSE_GPU_SIGN` names a file, that is
//! one of those things as soon as it's there: whoever looks out for Windows' events can stop it so.

use std::fmt::Display;
use std::fs::{File, OpenOptions};
use std::io::{self, BufRead, BufReader, PipeReader, Read, Write};
use std::sync::mpsc::{RecvTimeoutError, channel};

use guesthouse_gpupv::counts::Counts;
use guesthouse_gpupv::picture::alone::{self, Alone, Screen};
use guesthouse_jail::windows::registry::with_registry;

use super::*;

/// This test program makes the copies with this argument, and behind it are the card, the size and how many.
pub const COPIER: &str = "copier=";
/// Before what it says for the log. The harness writes there too.
const MARK: &str = "copier: ";
/// How long it stays after something went wrong. The card may still be at it, and is better through before the
/// process ends.
const AFTERWARDS: Duration = Duration::from_secs(5);

/// Says a line, and waits until the disk has it. Then it may go on, or not.
fn say(what: impl Display) -> Result<(), String> {
    println!("{MARK}{what}");
    match io::stdin().read(&mut [0]) {
        Ok(1) => Ok(()),
        _ => Err("it was told to stop".into()),
    }
}

/// Is the process that makes the copies, and says what it ends with.
pub fn run(order: &str) -> i32 {
    let Err(why) = make_copies(order) else { return 0 };
    let _ = say(format_args!("wrong: {why}"));
    if !order.starts_with("fake") {
        thread::sleep(AFTERWARDS);
    }
    1
}

fn make_copies(order: &str) -> Result<(), String> {
    let mut parts = order.split(',');
    let (card, size, count) = (parts.next(), parts.next(), parts.next());
    let card = card.ok_or("which card?")?;
    let size = size.and_then(|size| size.split_once('x')).ok_or("which size?")?;
    let size = (size.0.parse().map_err(|_| "which width?")?, size.1.parse().map_err(|_| "which height?")?);
    let count: u32 = count.and_then(|count| count.parse().ok()).ok_or("how many?")?;
    let (on, name) = match card {
        "amd" | "nvidia" => {
            let vendor = if card == "amd" { Vendor::Amd } else { Vendor::Nvidia };
            say("to do: look for the card")?;
            (Screen::Card(vendor, None), alone::card(vendor, None)?.1)
        }
        "warp" => (Screen::Warp, "no card but Windows' renderer".into()),
        fake => return pretend(fake, count),
    };
    say(format_args!("to do: start Direct3D and draw a surface of {}x{} on {name}", size.0, size.1))?;
    let started = with_registry(|| alone::start(on)).map_err(|e| e.to_string())??;
    let mut alone = Alone::new(started, size)?;
    copy(count, || alone.copy())?;
    say("to do: give everything back")?;
    drop(alone);
    say(format_args!("{count} of {count} copies right, on {name}"))
}

fn copy(count: u32, mut once: impl FnMut() -> Result<Duration, String>) -> Result<(), String> {
    for number in 1..=count {
        say(format_args!("to do: copy {number}"))?;
        let took = once()?;
        say(format_args!("  every byte is right, after {} us", took.as_micros()))?;
    }
    Ok(())
}

/// For the tests of the other side: nothing is copied.
fn pretend(what: &str, count: u32) -> Result<(), String> {
    copy(count, || match what {
        "fake-right" => Ok(Duration::ZERO),
        "fake-wrong" => Err("a byte".into()),
        "fake-dead" => std::process::exit(7),
        "fake-mute" => loop {
            thread::sleep(PATIENCE);
        },
        _ => Err(format!("no card is called {what}")),
    })?;
    say(format_args!("{count} of {count} copies right, on nothing"))
}

/// How long the process may take from one line to the next, and to end by itself once it's to stop.
#[derive(Clone, Copy)]
struct Limits {
    line: Duration,
    end: Duration,
}

/// More than all that the copies themselves wait for.
const LIMITS: Limits = Limits { line: Duration::from_secs(20), end: Duration::from_secs(15) };

enum Heard {
    /// It waits for a word before it goes on.
    Line(String),
    /// What our own code or Windows' has to say besides.
    Note(String),
}

/// Has the copies made, and says what wasn't right. `resets` is how often the card had to be reset so far.
fn take(
    order: &str,
    log: &Path,
    limits: Limits,
    mut resets: impl FnMut() -> Result<u32, String>,
) -> Result<(), String> {
    let mut log = OpenOptions::new().write(true).create_new(true).open(log).unwrap();
    note(&mut log, format_args!("this is process {}", std::process::id()));
    note(&mut log, format_args!("to do: start a process as a guest's screen has one, for {order}"));
    let before = resets()?;
    let done = watch_over(order, &mut log, limits, || match resets() {
        Ok(now) if now == before => Ok(()),
        Ok(now) => Err(format!("Windows had to reset the card, {before} times before and {now} now")),
        Err(e) => Err(format!("nobody knows whether the card is well: {e}")),
    });
    match &done {
        Ok(()) => note(&mut log, "this step is done, and right"),
        Err(why) => note(&mut log, format_args!("this step is NOT RIGHT: {why}")),
    }
    done
}

fn watch_over(
    order: &str,
    log: &mut File,
    limits: Limits,
    mut is_well: impl FnMut() -> Result<(), String>,
) -> Result<(), String> {
    let (_starter, started) = start_as_copier(&format!("{COPIER}{order}"));
    let Started { process, mut to, from, errors } = started;
    let (hear, heard) = channel();
    let hears = hear.clone();
    each_line(from, move |line| {
        if let Some(line) = line.strip_prefix(MARK) {
            let _ = hears.send(Heard::Line(line.into()));
        }
    });
    each_line(errors, move |line| drop(hear.send(Heard::Note(line.into()))));
    let mut last = String::new();
    let mut result = loop {
        match heard.recv_timeout(limits.line) {
            Ok(Heard::Note(text)) => note(log, format_args!("  {text}")),
            Ok(Heard::Line(text)) => {
                note(log, &text);
                last = text;
                if last.starts_with("wrong: ") {
                    break Err(last.clone());
                }
                if let Err(why) = is_well() {
                    break Err(why);
                }
                // If it's gone, that shows next.
                let _ = to.write_all(b"\n");
            }
            Err(RecvTimeoutError::Timeout) => break Err(format!("nothing more came after \"{last}\"")),
            Err(RecvTimeoutError::Disconnected) => break Ok(()),
        }
    };
    // Its sign to stop, if it hasn't yet. It may take its time, as the card may still be at something of its.
    drop(to);
    let until = Instant::now() + limits.end;
    let code = loop {
        match process.ends_within(Duration::from_millis(20)) {
            true => break format!("{:#x}", process.code().unwrap()),
            false if Instant::now() < until => {}
            false => {
                process.kill();
                break "nothing, and was ended by force".into();
            }
        }
    };
    note(log, format_args!("the process ended with {code}"));
    if result.is_ok() && (code != "0x0" || !last.contains(" copies right, on ")) {
        result = Err(format!("it ended with {code} after \"{last}\""));
    }
    result.and_then(|()| is_well())
}

/// What it says is our own test's.
#[allow(clippy::disallowed_methods)]
fn each_line(from: PipeReader, mut hear: impl FnMut(&str) + Send + 'static) {
    thread::spawn(move || {
        for line in BufReader::new(from).lines().map_while(Result::ok) {
            hear(line.trim_end());
        }
    });
}

/// Writes a line, and waits until the disk has it.
fn note(log: &mut File, what: impl Display) {
    writeln!(log, "{what}").unwrap();
    log.sync_all().unwrap();
}

#[test]
fn the_screens_copy_comes_right_from_a_jailed_process() {
    let given = |name: &str| std::env::var(name).ok();
    let vendor = match given("GUESTHOUSE_GPU_CARD").as_deref() {
        None => {
            let folder = tempfile::tempdir().unwrap();
            for order in ["warp,64x64,1", "warp,1024x768,5"] {
                let log = folder.path().join(format!("{order}.txt"));
                let done = take(order, &log, LIMITS, || Ok(0));
                let said = std::fs::read_to_string(&log).unwrap();
                assert!(done.is_ok() && said.ends_with("this step is done, and right\n"), "{said}");
            }
            return;
        }
        Some("standin") => None,
        Some("amd") => Some(("amd", Vendor::Amd)),
        Some("nvidia") => Some(("nvidia", Vendor::Nvidia)),
        Some(other) => panic!("no card is called {other}"),
    };
    let step = given("GUESTHOUSE_GPU_STEP").expect("GUESTHOUSE_GPU_STEP: a size and how many, as 64x64,1");
    let log = given("GUESTHOUSE_GPU_LOG").expect("GUESTHOUSE_GPU_LOG: a file that isn't there yet");
    let log = Path::new(&log);
    let sign = given("GUESTHOUSE_GPU_SIGN");
    let is_stopped = || match &sign {
        Some(sign) if Path::new(sign).exists() => Err("there is a sign to stop".into()),
        _ => Ok(()),
    };
    let done = match vendor {
        None => take(&format!("warp,{step}"), log, LIMITS, || is_stopped().map(|()| 0)),
        Some((name, vendor)) => {
            let counts = Counts::of(Which { kernel: Kernel::Windows, vendor, at: None }).unwrap();
            take(&format!("{name},{step}"), log, LIMITS, || is_stopped().and_then(|()| counts.resets()))
        }
    };
    done.unwrap();
}

/// Has it taken by one that only pretends, and gives what came of it and the log.
fn pretended(what: &str, resets: impl FnMut() -> Result<u32, String>) -> (Result<(), String>, String) {
    let folder = tempfile::tempdir().unwrap();
    let log = folder.path().join("log.txt");
    let limits = Limits { line: Duration::from_secs(5), end: Duration::from_secs(1) };
    let done = take(&format!("{what},1x1,3"), &log, limits, resets);
    (done, std::fs::read_to_string(&log).unwrap())
}

fn copies_in(log: &str) -> usize {
    log.lines().filter(|line| line.starts_with("to do: copy ")).count()
}

#[test]
fn what_goes_wrong_with_the_screens_copy_ends_it() {
    let (done, log) = pretended("fake-right", || Ok(4));
    assert_eq!(done, Ok(()), "{log}");
    assert_eq!(copies_in(&log), 3);
    for (what, why) in [
        ("fake-wrong", "wrong: a byte"),
        ("fake-dead", "it ended with 0x7 after \"to do: copy 1\""),
        ("fake-mute", "nothing more came after \"to do: copy 1\""),
    ] {
        let (done, log) = pretended(what, || Ok(4));
        assert_eq!(done, Err(why.into()), "{log}");
        assert_eq!(copies_in(&log), 1, "{log}");
        assert!(log.contains(&format!("this step is NOT RIGHT: {why}")), "{log}");
        assert_eq!(log.contains("by force"), what == "fake-mute", "{log}");
    }
}

#[test]
fn after_a_reset_there_is_no_further_copy() {
    let mut looks = 0;
    let (done, log) = pretended("fake-right", || {
        looks += 1;
        // The third is after the first copy.
        Ok(4 + u32::from(looks > 2))
    });
    assert!(done.unwrap_err().contains("4 times before and 5 now"));
    assert_eq!(copies_in(&log), 1, "{log}");
    let mut looks = 0;
    let (done, log) = pretended("fake-right", || {
        looks += 1;
        if looks > 2 { Err("no answer".into()) } else { Ok(4) }
    });
    assert!(done.unwrap_err().contains("nobody knows"), "{log}");
    assert_eq!(copies_in(&log), 1, "{log}");
}
