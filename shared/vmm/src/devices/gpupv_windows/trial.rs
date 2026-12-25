// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Whether a guest's programs will have the card, found out before the guest runs. A process that is jailed as theirs
//! opens it as they do. It makes nothing on it.

use std::io::{self, ErrorKind, PipeReader, PipeWriter};
use std::sync::Arc;
use std::sync::mpsc::channel;
use std::thread;
use std::time::Duration;

use guesthouse_gpupv::pipe::{self, FromProgram, ToProgram};
use guesthouse_gpupv::process::wait_for_jail;
use guesthouse_gpupv::{ProgramId, Which};

use super::log::each_line;
use super::program::Common;
use super::starter::Started;

/// How long the driver may take. Whoever waits for the machine sees nothing meanwhile.
pub const LIMIT: Duration = Duration::from_secs(10);
/// How long the process may take to end once it has answered, or has been killed.
const PATIENCE: Duration = Duration::from_secs(5);

pub fn try_card(common: &Common, limit: Duration) -> Result<(), String> {
    // No program has this number yet: the guest's kernel gets it once the guest runs.
    let started = common.starter.start(ProgramId::KERNEL);
    let Started { process, to, from, errors } = started.map_err(|e| match e.kind() {
        // The starter has looked for the card first, and says of it what the process would have said.
        ErrorKind::NotFound => e.to_string(),
        _ => format!("no process can be started for it: {e}"),
    })?;
    let (which, log) = (common.which, Arc::clone(&common.log));
    let (say, said) = channel();
    let threads = thread::Builder::new()
        .name("gpu-trial-log".into())
        .spawn(move || each_line(errors, |line| log.say_of_all(line)))
        .and_then(|_| {
            // Both end with the process, as its pipes do.
            let ask = move || _ = say.send(ask(to, from, which));
            thread::Builder::new().name("gpu-trial".into()).spawn(ask)
        });
    let answer = match threads {
        Ok(_) => said
            .recv_timeout(limit)
            .unwrap_or_else(|_| Err(format!("its driver hasn't answered for {} seconds", limit.as_secs()))),
        Err(e) => Err(e.to_string()),
    };
    if answer.is_err() || !process.ends_within(PATIENCE) {
        process.kill();
    }
    // Its end is waited for too, and only for so long.
    if !process.ends_within(PATIENCE) {
        return answer.and(Err("the process that tried it doesn't end".into()));
    }
    let card = answer?;
    common.log.say_of_all(format_args!("a process like the guest's programs' has opened {card}"));
    Ok(())
}

/// Says which card it is, or why there is none.
fn ask(mut to: PipeWriter, mut from: PipeReader, which: Which) -> Result<String, String> {
    let mut answer = || -> io::Result<Option<FromProgram>> {
        let missing = wait_for_jail(&mut from)?.missing();
        if !missing.is_empty() {
            return Err(io::Error::other(format!("its jail lacks {}", missing.join(", "))));
        }
        pipe::send(&mut to, &ToProgram::Try(which).encode())?;
        FromProgram::read(&mut from)
    };
    match answer() {
        Ok(Some(FromProgram::Ready { card, .. })) => Ok(card),
        Ok(Some(FromProgram::Failed(why))) => Err(why),
        Ok(_) => Err("the process that tried it has ended without an answer".into()),
        Err(e) => Err(format!("the process that tried it: {e}")),
    }
}
