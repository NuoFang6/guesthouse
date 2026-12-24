//! Turning on Windows' Hyper-V feature, which bridging needs, or Windows Hypervisor Platform, which Guesthouse's own
//! VMM needs, for a user who isn't an administrator: the service runs as the system, so it does it with DISM, through
//! [`Network::enable_hyper_v`] or [`Work::enable_platform`], and never restarts the PC. It's done only while no
//! machine runs, is being made or has work going on, as what turning it on does to a running machine before the
//! restart hasn't been seen, and the restart that finishes it stops every machine anyway; and no machine starts or is
//! made while it's being done. While it's done, and after it failed, `Status` says so, from any window.
//!
//! [`Network::enable_hyper_v`]: guesthouse_host_windows::network::Network::enable_hyper_v

use super::own_vmm::not_ready;
use super::{Asker, Connection, Service, Work};
use guesthouse_control::{Answer, Bridging, Event, HyperV, NativeVmm, State};
use guesthouse_host_windows::hyper_v::{Enabled, WindowsFeature, platform_refusal};
use guesthouse_host_windows::network::not_offered;
use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::mpsc::{self, RecvTimeoutError};
use std::thread;

use super::CHECK;

/// How turning a feature on stands in the service, beside what Windows says of it.
#[derive(Debug, Default)]
pub(super) struct Turning {
    /// The one being turned on now, and how far DISM last said it had got.
    pub on: Option<(WindowsFeature, Option<u8>)>,
    /// Why the last try of each failed, and DISM's log, until another try or a restart of the service.
    pub failed: BTreeMap<WindowsFeature, (String, String)>,
}

impl Turning {
    /// Where `feature` stands, if that isn't what Windows says of it: being turned on now, or failed last time while
    /// it's still off.
    fn laid_over(&self, feature: WindowsFeature, stands: &HyperV) -> Option<HyperV> {
        match (&self.on, self.failed.get(&feature), stands) {
            (Some((on, percent)), _, _) if *on == feature => Some(HyperV::TurningOn { percent: *percent }),
            (_, Some((reason, log)), HyperV::Off | HyperV::Unknown { .. }) => {
                Some(HyperV::Failed { reason: reason.clone(), log: Some(log.clone()) })
            }
            _ => None,
        }
    }
}

/// Why turning a feature on waits for the machines, in words.
fn why_stopped(feature: WindowsFeature) -> String {
    format!(
        "{} is turned on only while no machine is running or being worked on: what turning it on does to a running \
         machine hasn't been tried, and the restart that finishes it stops every machine anyway.",
        feature.name()
    )
}

/// `names` as a list in words: `a`, `a and b`, `a, b and c`.
fn listed(names: &[String]) -> String {
    match names {
        [] => String::new(),
        [one] => one.clone(),
        [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
    }
}

/// Why turning a feature on waits for the machines that are at work: `theirs`, by name, and how many of other users'.
fn waits_for(theirs: Vec<String>, others: usize, why_stopped: &str) -> String {
    let one = theirs.len() + others == 1;
    let mut names = theirs;
    match others {
        0 => {}
        1 => names.push("another machine".into()),
        _ => names.push("other machines".into()),
    }
    let (are, them) = if one { ("is", "it") } else { ("are", "them") };
    let what_helps = match others {
        0 => format!("Stop {them} first."),
        // Only an administrator can stop another user's.
        _ if one => "It has to be stopped first.".to_owned(),
        _ => "They have to be stopped first.".to_owned(),
    };
    let mut who = listed(&names);
    if names.len() == 1 && others > 0 {
        who.replace_range(..1, &who[..1].to_uppercase());
    }
    format!("{who} {are} running or being worked on. {why_stopped} {what_helps}")
}

impl<W: Work> Service<W> {
    /// What bridging offers, with where turning Hyper-V on stands in the service laid over what
    /// Windows says: being turned on now, or failed last time while it's still off.
    pub(super) fn with_turning(&self, mut bridging: Bridging) -> Bridging {
        let turning = self.turning.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(hyper_v) = turning.laid_over(WindowsFeature::HyperV, &bridging.hyper_v) {
            bridging.available = false;
            bridging.adapters.clear();
            bridging.reason = Some(not_offered(&hyper_v));
            bridging.hyper_v = hyper_v;
        }
        bridging
    }

    /// Whether this PC can run machines on Guesthouse's own VMM, with the same laid over it. Nothing is where the
    /// service says nothing of the feature.
    pub(super) fn native_vmm(&self) -> NativeVmm {
        let native = self.work.native_vmm();
        if native.platform == HyperV::Unsaid {
            return native;
        }
        let turning = self.turning.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        match turning.laid_over(WindowsFeature::HypervisorPlatform, &native.platform) {
            Some(platform) => NativeVmm { available: false, reason: platform_refusal(&platform), platform },
            None => native,
        }
    }

    /// The feature that is being turned on now, when no machine may start or be made.
    pub(super) fn turning_on(&self) -> Option<WindowsFeature> {
        self.turning.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).on.map(|(feature, _)| feature)
    }

    /// Why `feature` can't be turned on now for the machines, if it can't: the ones that are running
    /// or being worked on, or the one being made, by name where they're `asker`'s. Marks it as being
    /// turned on otherwise, with the machines held, so none starts between the look and the mark.
    fn hold_for_turning(&self, feature: WindowsFeature, asker: &Asker) -> Result<(), String> {
        let why_stopped = why_stopped(feature);
        // Held to the end, as a machine being made checks for this under it. It's held before the machines, in the
        // order that making one holds them.
        let making = self.making.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let entries = self.machines.lock();
        if let Some(making) = &*making {
            let is_theirs = entries.get(making).is_some_and(|entry| asker.may_use(entry));
            let making = if is_theirs { making } else { "Another machine" };
            return Err(format!("{making} is being made. {why_stopped} Turn it on once it's made."));
        }
        let busy = entries.iter().filter(|(_, entry)| {
            entry.stop.is_some() || entry.busy.is_some() || !matches!(entry.state, State::Off | State::Failed)
        });
        let (theirs, others): (Vec<_>, Vec<_>) = busy.partition(|(_, entry)| asker.may_use(entry));
        if theirs.len() + others.len() > 0 {
            let theirs = theirs.into_iter().map(|(name, _)| name.clone()).collect();
            return Err(waits_for(theirs, others.len(), &why_stopped));
        }
        let mut turning = self.turning.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        // One at a time, whichever it is, as Windows changes its features one after the other.
        if let Some((on, _)) = turning.on {
            return Err(format!("{} is being turned on already.", on.name()));
        }
        turning.on = Some((feature, None));
        turning.failed.remove(&feature);
        Ok(())
    }

    /// Turns `feature` on, answering with how far it has got as it goes and then `Done`. Asked when
    /// it's on already or waits for a restart, it answers `Done` at once and runs nothing.
    pub(super) fn enable(self: &Arc<Self>, feature: WindowsFeature, connection: &mut dyn Connection) {
        let name = feature.name();
        let refuse = |connection: &mut dyn Connection, reason: String| {
            let _ = connection.send(&Answer::Refused { reason });
        };
        let stands = match feature {
            WindowsFeature::HyperV => self.bridging().hyper_v,
            WindowsFeature::HypervisorPlatform => {
                let native = self.native_vmm();
                if native.platform == HyperV::Unsaid {
                    return refuse(connection, not_ready(native));
                }
                native.platform
            }
        };
        match stands {
            HyperV::On => {
                let event = Event::Note(format!("{name} is on already."));
                let _ = connection.send(&Answer::Event { event });
                let _ = connection.send(&Answer::Done { reason: None });
                return;
            }
            HyperV::RestartPending => {
                let note = format!("{name} is turned on already. Windows has to restart to finish it.");
                let _ = connection.send(&Answer::Event { event: Event::Note(note) });
                let _ = connection.send(&Answer::Done { reason: None });
                return;
            }
            HyperV::NotInEdition => {
                return refuse(connection, feature.not_in_edition().into());
            }
            HyperV::NoVirtualization => {
                return refuse(
                    connection,
                    format!(
                        "This PC's processor says virtualization is off in its firmware, or it has none, so {name} \
                         wouldn't run. Turn virtualization on in the firmware's settings first."
                    ),
                );
            }
            HyperV::TurningOn { .. } => {
                return refuse(connection, format!("{name} is being turned on already."));
            }
            HyperV::Off | HyperV::Failed { .. } | HyperV::Unknown { .. } | HyperV::Unsaid => {}
        }
        if let Err(reason) = self.hold_for_turning(feature, &connection.asker()) {
            return refuse(connection, reason);
        }
        self.work.log(&format!("Turning on Windows' feature {name}, as the app asked."));
        let (told, heard) = mpsc::channel::<u8>();
        let service = Arc::clone(self);
        let work = thread::spawn(move || {
            let mut progress = |percent| {
                service.turning.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).on =
                    Some((feature, Some(percent)));
                let _ = told.send(percent);
            };
            match feature {
                WindowsFeature::HyperV => service.work.network().enable_hyper_v(&mut progress),
                WindowsFeature::HypervisorPlatform => service.work.enable_platform(&mut progress),
            }
        });
        let mut window_gone = false;
        let mut pass_on = |percent: u8, connection: &mut dyn Connection| {
            let event = Event::Note(format!("Turning on {name}: {percent}%"));
            if !window_gone && connection.send(&Answer::Event { event }).is_err() {
                window_gone = true;
            }
        };
        loop {
            match heard.recv_timeout(CHECK) {
                Ok(percent) => pass_on(percent, connection),
                Err(RecvTimeoutError::Timeout) if work.is_finished() => break,
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => break,
            }
        }
        let enabled = work.join().unwrap_or_else(|_| Enabled::Failed {
            reason: format!("Turning on {name} failed unexpectedly."),
            log: String::new(),
        });
        let reason = {
            let mut turning = self.turning.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            turning.on = None;
            match enabled {
                Enabled::Done | Enabled::Already => None,
                Enabled::NotInEdition => Some(feature.not_in_edition().to_owned()),
                Enabled::Failed { reason, log } => {
                    let said = if log.is_empty() {
                        reason.clone()
                    } else {
                        format!("{reason} DISM's log is {log}.")
                    };
                    turning.failed.insert(feature, (reason, log));
                    Some(said)
                }
            }
        };
        // Windows says something new of the feature now, so it's read again at the next look.
        self.forget_bridging();
        match &reason {
            None => self.work.log(&format!("{name} is turned on. Windows has to restart to finish it.")),
            Some(why) => self.work.log(&format!("{name} wasn't turned on: {why}")),
        }
        let _ = connection.send(&Answer::Done { reason });
    }
}

#[cfg(test)]
mod tests {
    use super::{listed, waits_for};

    #[test]
    fn names_are_listed_as_words() {
        let names = |list: &[&str]| list.iter().map(|name| (*name).to_owned()).collect::<Vec<_>>();
        assert_eq!(listed(&names(&[])), "");
        assert_eq!(listed(&names(&["win11"])), "win11");
        assert_eq!(listed(&names(&["win11", "ubuntu"])), "win11 and ubuntu");
        assert_eq!(listed(&names(&["a", "b", "c"])), "a, b and c");
    }

    #[test]
    fn machines_at_work_are_named_where_they_are_the_askers() {
        let said = |theirs: &[&str], others| {
            waits_for(theirs.iter().map(|name| (*name).to_owned()).collect(), others, "Why.")
        };
        let at_work = "running or being worked on. Why.";
        assert_eq!(said(&["win"], 0), format!("win is {at_work} Stop it first."));
        assert_eq!(said(&["ubuntu", "win"], 0), format!("ubuntu and win are {at_work} Stop them first."));
        assert_eq!(said(&[], 1), format!("Another machine is {at_work} It has to be stopped first."));
        assert_eq!(said(&[], 2), format!("Other machines are {at_work} They have to be stopped first."));
        assert_eq!(
            said(&["win"], 1),
            format!("win and another machine are {at_work} They have to be stopped first.")
        );
        assert_eq!(
            said(&["ubuntu", "win"], 3),
            format!("ubuntu, win and other machines are {at_work} They have to be stopped first.")
        );
    }
}
