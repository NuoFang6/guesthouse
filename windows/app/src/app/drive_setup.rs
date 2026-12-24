#![allow(dead_code)]

//! Whether the system on a drive machine's partitions can be set up to draw with the host's card,
//! as the service checks it (`DriveCheck`), and the person's way through setting it up or taking it
//! out: the changes listed first (`DriveSetupPlan`), then `DriveSetup` once they say yes.

use std::collections::HashMap;
use std::thread;

use guesthouse_control::{Answer, DriveCheck, DriveSetupPlan, DriveSource, HostDrive, Request, client};

use guesthouse_basics::words::size_as_maker_says;

use super::{About, Main, Message};
use crate::bridge::Window;

/// What the service said of a set of partitions: none while it's being asked.
pub type Said = Option<Result<DriveCheck, String>>;

/// What the service said of each set of partitions, by drive and partitions.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct DriveChecks(HashMap<DriveSource, Said>);

impl DriveChecks {
    /// What was said of `source`: not asked, being asked (`Some(None)`), or the answer.
    pub fn of(&self, source: &DriveSource) -> Option<&Said> {
        self.0.get(source)
    }
}

/// The setup, or its removal, being asked about for machine `name`, and what it would change once
/// the service has said.
#[derive(Clone, PartialEq, Eq)]
pub struct SetupAsk {
    pub name: String,
    pub remove: bool,
    pub plan: Option<Result<DriveSetupPlan, String>>,
}

/// Machine `name`'s drive being confirmed: what it would start from, once the service has listed the
/// PC's drives.
#[derive(Clone, PartialEq, Eq)]
pub struct ConfirmAsk {
    pub name: String,
    pub found: Option<Result<Shown, String>>,
}

/// The drive and partitions the person is shown, which are the ones that are confirmed.
#[derive(Clone, PartialEq, Eq)]
pub struct Shown {
    pub source: DriveSource,
    pub lines: Vec<String>,
}

#[derive(Clone)]
pub enum DriveMessage {
    /// Asks the person whether machine `name`'s drive is the one that's there.
    AskConfirm(String),
    Listed(Result<Vec<HostDrive>, String>),
    ConfirmAnswered(bool),
    Confirmed(String, Result<(), String>),
    Checked(DriveSource, Result<DriveCheck, String>),
    /// Asks about setting up machine `name`'s system, or taking the setup out.
    Ask(String, bool),
    Planned(Result<DriveSetupPlan, String>),
    Answered(bool),
    Readied(String, bool, Result<(), String>),
    /// Look at a machine's partitions again.
    CheckAgain(DriveSource),
}

/// The partitions of `drive` a machine would start from by default: its EFI partition and its Linux
/// ones, if Windows mounts none of them and there's one of each.
pub fn candidate(drive: &HostDrive) -> Option<DriveSource> {
    if drive.windows {
        return None;
    }
    let free = |part: &&guesthouse_control::HostPartition| part.mounted.is_empty();
    let partitions: Vec<u32> = drive
        .partitions
        .iter()
        .filter(free)
        .filter(|part| {
            part.kind == "EFI system" || part.kind.starts_with("Linux") && part.kind != "Linux swap"
        })
        .map(|part| part.number)
        .collect();
    let has = |kind: &str| drive.partitions.iter().filter(free).any(|part| part.kind.starts_with(kind));
    (has("EFI system") && has("Linux")).then(|| drive.source(&partitions))?
}

impl Main {
    /// Asks what is on each listed drive's default partitions, for the New machine page.
    pub(super) fn check_drives(&mut self) {
        let Some(Ok(drives)) = &self.form.drives else { return };
        let sources: Vec<DriveSource> = drives.iter().filter_map(candidate).collect();
        for source in sources {
            self.check(source, false);
        }
    }

    /// Asks what is on the shown machine's partitions, if it starts from a drive and is off.
    pub(super) fn check_machine_drive(&mut self) {
        let source = self
            .machine()
            .filter(|machine| machine.state == guesthouse_control::State::Off)
            .and_then(|machine| machine.drive.clone())
            // One that has to be confirmed first isn't looked at.
            .filter(|source| source.identity.is_some());
        if let Some(source) = source {
            self.check(source, false);
        }
    }

    fn check(&mut self, source: DriveSource, again: bool) {
        if !self.live || (!again && self.form.drive_checks.0.contains_key(&source)) {
            return;
        }
        self.form.drive_checks.0.insert(source.clone(), None);
        let window = self.window.clone();
        let spawned = thread::Builder::new().name("drive check".into()).spawn(move || {
            let said = match client::ask(&Request::DriveCheck { source: source.clone() }) {
                Ok(Answer::DriveCheck { check }) => Ok(check),
                Ok(Answer::Refused { reason }) => Err(reason),
                Ok(_) => Err("The service answered something else.".to_owned()),
                Err(unreached) => Err(unreached.words().to_owned()),
            };
            let _ = window.tell(Message::Drive(DriveMessage::Checked(source, said)));
        });
        if spawned.is_err() {
            self.form.drive_checks.0.clear();
        }
    }

    pub(super) fn drive_message(&mut self, message: DriveMessage) {
        match message {
            DriveMessage::AskConfirm(name) => {
                self.drive_confirm = Some(ConfirmAsk { name, found: None });
                if !self.live {
                    return;
                }
                ask_in_turn(self.window.clone(), Request::Drives, |answer| {
                    DriveMessage::Listed(match answer {
                        Ok(Answer::Drives { drives }) => Ok(drives),
                        Ok(Answer::Refused { reason }) => Err(reason),
                        Ok(_) => Err("The service answered something else.".into()),
                        Err(why) => Err(why),
                    })
                });
            }
            DriveMessage::Listed(drives) => {
                let Some(name) = self.drive_confirm.as_ref().map(|ask| ask.name.clone()) else { return };
                let source = self
                    .machines()
                    .iter()
                    .find(|machine| machine.name == name)
                    .and_then(|machine| machine.drive.clone());
                let found = drives.and_then(|drives| shown(&name, source.as_ref(), &drives));
                self.drive_confirm = Some(ConfirmAsk { name, found: Some(found) });
            }
            DriveMessage::ConfirmAnswered(confirmed) => {
                let Some(ConfirmAsk { name, found: Some(Ok(shown)) }) = self.drive_confirm.take() else {
                    return;
                };
                if !confirmed || !self.live {
                    return;
                }
                let request = Request::ConfirmDrive { name: name.clone(), source: shown.source };
                ask_in_turn(self.window.clone(), request, move |answer| {
                    DriveMessage::Confirmed(
                        name,
                        match answer {
                            Ok(Answer::Done { reason: None }) => Ok(()),
                            Ok(Answer::Done { reason: Some(reason) }) | Ok(Answer::Refused { reason }) => {
                                Err(reason)
                            }
                            Ok(_) => Err("The service answered something else.".into()),
                            Err(why) => Err(why),
                        },
                    )
                });
            }
            DriveMessage::Confirmed(name, Ok(())) => {
                self.went_well(&About::Drive(name.clone()));
                self.tell(format!("{name}'s drive is confirmed. Start it from here."), false);
            }
            DriveMessage::Confirmed(name, Err(reason)) => {
                let words = format!("{name}: {reason}");
                self.tell_failed(About::Drive(name), words)
            }
            DriveMessage::Checked(source, said) => {
                self.form.drive_checks.0.insert(source, Some(said));
            }
            DriveMessage::CheckAgain(source) => self.check(source, true),
            DriveMessage::Ask(name, remove) => {
                self.drive_ask = Some(SetupAsk { name: name.clone(), remove, plan: None });
                ask_in_turn(self.window.clone(), Request::DriveSetupPlan { name, remove }, |answer| {
                    DriveMessage::Planned(match answer {
                        Ok(Answer::DriveSetupPlan { plan }) => Ok(plan),
                        Ok(Answer::Refused { reason }) => Err(reason),
                        Ok(_) => Err("The service answered something else.".into()),
                        Err(why) => Err(why),
                    })
                });
            }
            DriveMessage::Planned(plan) => {
                if let Some(ask) = &mut self.drive_ask {
                    ask.plan = Some(plan);
                }
            }
            DriveMessage::Answered(confirmed) => {
                let Some(ask) = self.drive_ask.take() else { return };
                let ready = matches!(ask.plan, Some(Ok(_)));
                if !confirmed || !ready {
                    return;
                }
                let (name, remove) = (ask.name.clone(), ask.remove);
                self.tell(
                    if remove {
                        format!("Readying {name} to take Guesthouse's setup out…")
                    } else {
                        format!("Readying {name} to be set up…")
                    },
                    false,
                );
                ask_in_turn(
                    self.window.clone(),
                    Request::DriveSetup { name: name.clone(), remove },
                    move |answer| {
                        DriveMessage::Readied(
                            name,
                            remove,
                            match answer {
                                Ok(Answer::Done { reason: None }) => Ok(()),
                                Ok(Answer::Done { reason: Some(reason) })
                                | Ok(Answer::Refused { reason }) => Err(reason),
                                Ok(_) => Err("The service answered something else.".into()),
                                Err(why) => Err(why),
                            },
                        )
                    },
                );
            }
            DriveMessage::Readied(name, remove, Ok(())) => {
                let what = if remove {
                    "takes Guesthouse's setup out of its system"
                } else {
                    "sets its system up for Guesthouse"
                };
                self.went_well(&About::Drive(name.clone()));
                self.tell(format!("{name} is ready: its next start {what}, then it turns itself off. Start it from here."), false);
            }
            DriveMessage::Readied(name, _, Err(reason)) => {
                let words = format!("{name}: {reason}");
                self.tell_failed(About::Drive(name), words)
            }
        }
    }
}

/// What the person is asked to confirm for a machine that starts from `source`.
fn shown(name: &str, source: Option<&DriveSource>, drives: &[HostDrive]) -> Result<Shown, String> {
    let source = source.ok_or("The machine doesn't start from a drive any more.")?;
    let found = source.to_confirm(drives).and_then(|found| {
        let drive = drives.iter().find(|drive| drive.number == found.drive)?;
        Some((found, drive))
    });
    let (found, drive) = found.ok_or_else(|| {
        format!("This PC has no drive with {} now. Connect it, and look again.", source.words())
    })?;
    if let Some(alike) = found.alike(drives) {
        return Err(alike);
    }
    let mut lines = Vec::new();
    if let Some(had) = &source.identity {
        if !had.same_drive(drive) {
            lines.push(format!(
                "This is another drive than the one {name} started from until now, {}, which isn't here as it was.",
                had.words()
            ));
        } else if !source.same_partitions(&found) {
            lines.push(format!("These are other partitions than the ones {name} started from until now."));
        }
    }
    lines.push(format!("{} ({}), drive {} now:", drive.name, size_as_maker_says(drive.size), drive.number));
    for part in drive.partitions.iter().filter(|part| found.partitions.contains(&part.number)) {
        let named = if part.name.is_empty() { String::new() } else { format!(", {}", part.name) };
        let size = size_as_maker_says(part.size);
        lines.push(format!("• Partition {}: {}{named}, {size}", part.number, part.kind));
    }
    Ok(Shown { source: found, lines })
}

/// Asks the service `request` on a thread of its own and sends the window `said` of the answer.
fn ask_in_turn(
    window: Window,
    request: Request,
    said: impl FnOnce(Result<Answer, String>) -> DriveMessage + Send + 'static,
) {
    let failed = window.clone();
    let spawned = thread::Builder::new().name("drive setup".into()).spawn(move || {
        let answer = client::ask(&request).map_err(|unreached| unreached.words().to_owned());
        let _ = window.tell(Message::Drive(said(answer)));
    });
    if let Err(error) = spawned {
        let _ =
            failed.tell(Message::Drive(DriveMessage::Planned(Err(format!("The app couldn't ask: {error}")))));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use guesthouse_control::HostPartition;

    fn part(number: u32, kind: &str, mounted: &[&str]) -> HostPartition {
        HostPartition {
            number,
            size: 1 << 30,
            kind: kind.into(),
            name: String::new(),
            mounted: mounted.iter().map(|point| point.to_string()).collect(),
            ..Default::default()
        }
    }

    #[test]
    fn a_drives_efi_and_linux_partitions_are_looked_at_but_not_windows_own_or_its_swap() {
        let drive = HostDrive {
            number: 1,
            name: "Samsung SSD 9100 PRO 2TB".into(),
            size: 2 << 40,
            partitions: vec![
                part(1, "EFI system", &[]),
                part(2, "Linux root", &[]),
                part(3, "Windows data", &["X:\\"]),
                part(4, "Linux swap", &[]),
            ],
            ..Default::default()
        };
        assert_eq!(candidate(&drive), drive.source(&[1, 2]));
        assert_eq!(candidate(&HostDrive { windows: true, ..drive.clone() }), None);
        let no_linux =
            HostDrive { partitions: vec![part(1, "EFI system", &[]), part(3, "Windows data", &[])], ..drive };
        assert_eq!(candidate(&no_linux), None);
    }
}
