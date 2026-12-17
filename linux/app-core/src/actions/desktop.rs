//! The guest's desktop once it's up: the boots seen so far, its size on the basic display and its shared
//! folder.

use super::Task;
use super::display::set_up_display;
use crate::agent::guest_script;
use crate::context::Context;
use crate::failure::{Failure, Result};
use crate::text::base64_encode;
use guesthouse_daemon::slot::Slot;
use std::fs;
use std::path::Path;
use std::time::Duration;

/// The firmware writes one of these to the serial log each boot.
pub(super) const BOOT_LINE: &[u8] = b"BdsDxe: starting";
pub(super) const BOOTS_FILE: &str = "guesthouse-boots";
pub(super) const SERIAL_FILE: &str = "serial.log";
const SHARE_SCRIPT_SECONDS: u64 = 40;
/// Where `share-start.ps1` has the share's address, which holds the key it is served under.
const ADDRESS_MARK: &str = "@SHARE_ADDRESS@";
/// Where the guest keeps the app's programs and scripts. Only SYSTEM and administrators may change
/// either folder.
const GUEST_PROGRAM: &str = r"C:\Program Files\Guesthouse";
/// Where it keeps what they read and write: the token, logs, results and files on their way in.
const GUEST_DATA: &str = r"C:\ProgramData\Guesthouse";
const UPLOAD_SECONDS: u64 = 60;
const PUT_MARK: &str = "file placed";

/// A program or script of the app's, by its name in the guest's program folder.
pub(super) fn in_program(name: &str) -> String {
    format!("{GUEST_PROGRAM}\\{name}")
}

/// What the guest keeps, by its name in the guest's data folder.
pub(super) fn in_data(name: &str) -> String {
    format!("{GUEST_DATA}\\{name}")
}

/// A script for the user's session: its name, and how many seconds it gets.
#[derive(Clone, Copy)]
pub(super) struct SessionScript {
    pub name: &'static str,
    pub patience: u32,
    pub answer_seconds: u64,
}

/// What the agent's scripts reach the users' sessions by, in the guest's program folder.
pub(super) const SESSION_CLIENT: &str = "session.ps1";
/// What the guest says when no session has a helper to run a script in.
const NO_SESSION: &str = "no session to run it in";
const DISPLAY_SCRIPT: SessionScript = SessionScript { name: "display", patience: 25, answer_seconds: 40 };
const SET_MODE_SCRIPT: SessionScript = SessionScript { name: "setmode", patience: 40, answer_seconds: 55 };
const DESKTOP_ATTEMPTS: u32 = 60;
const DESKTOP_POLL: Duration = Duration::from_secs(4);
const DESKTOP_SETTLE: Duration = Duration::from_secs(8);
const DESKTOP_ANSWER_SECONDS: u64 = 6;
/// The processes that mean a user's session is really up.
pub(super) const DESKTOP_SCRIPT: &str =
    "(Get-Process explorer,ctfmon,RuntimeBroker -ea 0 | Select -Unique Name).Count";
const DESKTOP_PROCESSES: u32 = 3;
/// Says so when nobody is signed in at Windows' console. A guest that can't say isn't taken to be
/// waiting for anyone.
const SIGNED_OUT_SCRIPT: &str =
    "$s=Get-CimInstance Win32_ComputerSystem -ea 0; if($s -and -not $s.UserName){'nobody signed in'}";
const SIGNED_OUT_MARK: &str = "nobody signed in";
const SIGNED_OUT_ANSWER_SECONDS: u64 = 20;
/// What a start that found nobody signed in tells the user.
pub(super) const START_SIGN_IN_NOTE: &str = "Windows is waiting for someone to sign in, so the VM was left \
     on. Sign in on its screen or by Remote Desktop. Its display and shared folder are set up once someone has.";
/// The same, after Windows restarted by itself.
pub(super) const RESTART_SIGN_IN_NOTE: &str = "Windows restarted and is waiting for someone to sign in. Its \
     display and shared folder are set up once someone has.";

/// Whether a machine's note says Windows is up and waits for someone to sign in, as a start or a
/// restart leaves it until someone has.
pub fn waits_for_sign_in(note: &str) -> bool {
    note.contains(START_SIGN_IN_NOTE) || note.contains(RESTART_SIGN_IN_NOTE)
}

/// How many times the guest has booted in this VM run.
pub fn boots(context: &Context, slot: Option<Slot>) -> usize {
    let data = fs::read(context.run_folder(slot).join(SERIAL_FILE)).unwrap_or_default();
    count(&data, BOOT_LINE)
}

pub(super) use guesthouse_serial_words_core::linux_host::count;

/// Whether Windows has restarted since the app last set the rate, which only lasts one boot. A VM
/// the app never set up has no record here, and is left as it is.
pub fn rebooted(context: &Context, slot: Option<Slot>) -> bool {
    let noted = fs::read_to_string(context.run_folder(slot).join(BOOTS_FILE)).unwrap_or_default();
    noted.trim().parse::<usize>().is_ok_and(|noted| boots(context, slot) > noted)
}

pub(super) fn note_boot(task: &Task) -> Result<()> {
    fs::write(task.run_file(BOOTS_FILE), boots(task.context, None).to_string())?;
    Ok(())
}

/// Copies a file into the guest, and says whether it got there.
pub(super) fn put_file(task: &Task, local: &Path, guest: &str) -> Result<bool> {
    let data = base64_encode(&fs::read(local)?);
    let script =
        format!("[IO.File]::WriteAllBytes('{guest}', [Convert]::FromBase64String('{data}')); '{PUT_MARK}'");
    Ok(task.ask_guest(&script, UPLOAD_SECONDS).contains(PUT_MARK))
}

/// Copies a file from the program folder into the guest.
pub(super) fn put_guest_file(task: &Task, local: &str, guest: &str) -> Result<()> {
    put_file(task, &task.context.paths.guest_files().join(local), guest)?;
    Ok(())
}

/// Runs a script this app holds as the logged-in user.
pub(super) fn run_in_session_text(task: &Task, script: SessionScript, text: &str) -> Result<String> {
    let data = base64_encode(text.as_bytes());
    let file = in_program(&format!("{}.ps1", script.name));
    task.ask_guest(
        &format!("[IO.File]::WriteAllBytes('{file}', [Convert]::FromBase64String('{data}'))"),
        UPLOAD_SECONDS,
    );
    run_placed_script(task, script)
}

/// Runs one of the app's scripts as the logged-in user, as session 0 has no display, and returns what
/// it wrote. The helper Windows starts in each session runs it, which the agent reaches through its
/// service (`session.ps1`).
fn run_in_session(task: &Task, script: SessionScript) -> Result<String> {
    let file = in_program(&format!("{}.ps1", script.name));
    put_guest_file(task, &format!("{}.ps1", script.name), &file)?;
    run_placed_script(task, script)
}

/// The script is in the guest's folder by now. It runs in the session at Windows' console, or with
/// nobody there in one signed in by Remote Desktop, and the guest says whose it was, for the log.
fn run_placed_script(task: &Task, script: SessionScript) -> Result<String> {
    let SessionScript { name, patience, answer_seconds } = script;
    Ok(task.ask_guest(&session_run(&in_program(&format!("{name}.ps1")), patience), answer_seconds))
}

/// What has the session's helper run `file`, for up to `patience` seconds.
fn session_run(file: &str, patience: u32) -> String {
    format!(
        ". '{}'\n$r = Invoke-SessionScript -File '{file}' -Seconds {patience}\n\
         if ($r.Ran) {{ \"session user $($r.User)\"; $r.Output }} elseif ($r.Nobody) {{ '{NO_SESSION}' }} \
         else {{ \"not run: $($r.Trouble)\" }}",
        in_program(SESSION_CLIENT)
    )
}

/// Asks the logged-in session, because Windows can stretch an old size over the screen.
fn desktop_size(task: &Task) -> Result<Option<String>> {
    let said = run_in_session(task, DISPLAY_SCRIPT)?;
    let rest = said.split("screen ").nth(1).unwrap_or("");
    let size: String = rest.chars().take_while(|letter| letter.is_ascii_digit() || *letter == 'x').collect();
    Ok(size.contains('x').then_some(size))
}

/// For the basic display, whose size comes from the VGA memory.
pub(super) fn apply_screen(task: &mut Task) -> Result<()> {
    let wanted = task.machine.basic_screen().to_owned();
    task.step("Checking the desktop size");
    if desktop_size(task)?.as_deref() == Some(&wanted) {
        return Ok(());
    }
    task.step(&format!("Setting the desktop to {wanted}"));
    run_in_session(task, SET_MODE_SCRIPT)?;
    let size = desktop_size(task)?;
    if size.as_deref() != Some(&wanted) {
        let said = size.as_deref().unwrap_or("an unknown size");
        task.error = format!("The desktop is {said}, not {wanted}.");
    }
    Ok(())
}

pub fn apply_share(task: &mut Task) -> Result<()> {
    if !task.machine.share.is_empty() {
        task.step("Connecting the shared folder");
        let key = crate::agent::share_key(task.context, &task.machine)?;
        let address = crate::agent::share_address(&key);
        let script = guest_script(task.context, "share-start.ps1")?.replace(ADDRESS_MARK, &address);
        if !task.ask_guest(&script, SHARE_SCRIPT_SECONDS).replace("not mapped", "").contains("mapped") {
            task.error = "The shared folder did not reach the guest.".to_owned();
        }
    }
    Ok(())
}

/// Waits until the guest's desktop is really up: its processes running and a screen in the session.
pub(super) fn wait_for_desktop(task: &Task) -> bool {
    (0..DESKTOP_ATTEMPTS).any(|_| desktop_up(task))
}

/// One look, after a pause, at whether the desktop is up. One that is gets a moment to settle.
pub(super) fn desktop_up(task: &Task) -> bool {
    task.sleep(DESKTOP_POLL);
    let said = task.ask_guest(DESKTOP_SCRIPT, DESKTOP_ANSWER_SECONDS);
    let count = said.lines().find_map(|line| line.trim().parse::<u32>().ok());
    let up = count.is_some_and(|count| count >= DESKTOP_PROCESSES);
    if up {
        task.sleep(DESKTOP_SETTLE);
    }
    up
}

/// Whether Windows answers and says nobody is signed in at its console.
fn nobody_signed_in(task: &Task) -> bool {
    let said = task.ask_guest(SIGNED_OUT_SCRIPT, SIGNED_OUT_ANSWER_SECONDS);
    said.lines().any(|line| line.trim() == SIGNED_OUT_MARK)
}

/// The wait for the desktop in a start, or after a restart of Windows. A Windows that answers with
/// nobody signed in is up, only waiting for a password or PIN: the work that needs no session goes on,
/// and the desktop's own setup waits for someone to sign in (see [`super::sign_in`]). A guest that
/// doesn't answer, or has someone signed in and still no desktop, fails with `never_came`.
pub(super) fn wait_for_windows(task: &mut Task, never_came: &str) -> Result<()> {
    wait_for_windows_watching(task, never_came, false).map(|_| ())
}

/// As [`wait_for_windows`], for the wait after Windows restarted by itself: a VM that goes away
/// (turned off at the recovery screen, or shut down before its desktop came) ends the wait at once.
/// Says whether the VM is still on.
pub(super) fn wait_for_windows_while_on(task: &mut Task, never_came: &str) -> Result<bool> {
    wait_for_windows_watching(task, never_came, true)
}

fn wait_for_windows_watching(task: &mut Task, never_came: &str, watch: bool) -> Result<bool> {
    let on = |task: &Task| !watch || task.pid().is_some();
    if (0..DESKTOP_ATTEMPTS).any(|_| !on(task) || desktop_up(task)) && on(task) {
        task.desktop_owed = false;
        return Ok(true);
    }
    if !on(task) {
        let _ = crate::log::write_log(task.context, "desktop: the VM went off while its desktop was awaited");
        return Ok(false);
    }
    if nobody_signed_in(task) {
        task.desktop_owed = true;
        let _ = crate::log::write_log(task.context, "desktop: Windows is up, and nobody has signed in");
        return Ok(true);
    }
    Err(Failure::new(never_came))
}

pub(super) fn set_up_desktop(task: &mut Task) -> Result<()> {
    note_boot(task)?;
    set_up_display(task);
    apply_share(task)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_session_script_goes_to_the_sessions_helper_and_says_whose_session_it_ran_in() {
        assert_eq!(
            session_run(r"C:\Program Files\Guesthouse\display.ps1", 25),
            ". 'C:\\Program Files\\Guesthouse\\session.ps1'\n\
             $r = Invoke-SessionScript -File 'C:\\Program Files\\Guesthouse\\display.ps1' -Seconds 25\n\
             if ($r.Ran) { \"session user $($r.User)\"; $r.Output } elseif ($r.Nobody) { 'no session to run it in' } \
             else { \"not run: $($r.Trouble)\" }"
        );
    }
}
