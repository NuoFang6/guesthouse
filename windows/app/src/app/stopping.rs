//! Shut Down and Force Stop. The service takes a machine's first Stop as asking its guest to shut
//! down, and a second as turning it off at once, which can lose the guest's work. So the app sends one
//! Stop a run, whatever is pressed again, and another only as the answer to a question.

use super::*;

/// A run of a machine, from its start until it's off.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Run {
    pub machine: String,
    /// The pipe of the run's console, whose name is new each boot. `None` until the service says it.
    pipe: Option<String>,
}

/// The pipe of the run a machine is in. While it starts, the service can still say the pipe of the boot
/// before: a new Windows machine restarts by itself once, to get its card.
fn pipe_of(machine: &Machine) -> Option<String> {
    machine.console_pipe.clone().filter(|_| machine.state != State::Starting)
}

impl Run {
    fn of(machine: &Machine) -> Run {
        Run { machine: machine.name.clone(), pipe: pipe_of(machine) }
    }

    /// The machine, if this run of it still goes on: it may have ended and been started again between
    /// two looks at it.
    fn going_on<'a>(&mut self, machines: &'a [Machine]) -> Option<&'a Machine> {
        let machine = machines.iter().find(|machine| machine.name == self.machine)?;
        let pipe = pipe_of(machine);
        if self.pipe.is_none() {
            self.pipe.clone_from(&pipe);
        }
        let on = palette::can_ask_to_stop(machine) || palette::can_force_stop(machine);
        (on && self.pipe == pipe).then_some(machine)
    }
}

impl Main {
    /// Starts a machine. It runs anew, so a Stop from before was another run's.
    pub(super) fn start_machine(&mut self, name: String) {
        self.forget_stop(&name);
        // One of whose drive only the number was kept: the person says first that it's the right one.
        let unconfirmed = |machine: &Machine| {
            machine.name == name && machine.drive.as_ref().is_some_and(|drive| drive.identity.is_none())
        };
        if self.machines().iter().any(unconfirmed) {
            return self.drive_message(DriveMessage::AskConfirm(name));
        }
        self.ask_of(name, Job::Start);
    }

    /// Does what the machine's stop button says now, and only what it says: Shut Down asks its guest,
    /// once, and Force Stop asks the person first.
    pub(super) fn stop_machine(&mut self, name: &str) {
        let Some(machine) = self.machines().iter().find(|machine| machine.name == name) else { return };
        let run = Run::of(machine);
        if palette::can_force_stop(machine) {
            if !self.asking() {
                self.force_ask = Some(run);
            }
            return;
        }
        let asked = self.stops_sent.iter().any(|sent| sent.machine == name);
        if palette::can_ask_to_stop(machine)
            && !asked
            && self.live
            && self.jobs.send(Job::Stop(name.to_owned())).is_ok()
        {
            self.stops_sent.push(run);
        }
    }

    /// Turns a machine off at once, if the question about that was answered with yes and still stands.
    pub(super) fn force_stop_answered(&mut self, confirmed: bool) {
        self.follow_force_ask();
        if let Some(run) = self.force_ask.take()
            && confirmed
        {
            self.ask_of(run.machine, Job::Stop);
        }
    }

    /// Lets a machine be asked to shut down again: the service didn't take the Stop, or a new run
    /// begins.
    pub(super) fn forget_stop(&mut self, name: &str) {
        self.stops_sent.retain(|sent| sent.machine != name);
    }

    /// Forgets the Stops of the runs that are over, by how the service says things stand.
    pub(super) fn follow_stops(&mut self) {
        let Ok(status) = &self.seen else { return };
        self.stops_sent.retain_mut(|sent| sent.going_on(&status.machines).is_some());
    }

    /// Takes the question about Force Stop away once there is nothing left to force: the machine is
    /// off, or was started again, or can't be asked about.
    pub(super) fn follow_force_ask(&mut self) {
        let machines = self.seen.as_ref().map(|status| status.machines.as_slice()).unwrap_or_default();
        if let Some(run) = &mut self.force_ask
            && !run.going_on(machines).is_some_and(palette::can_force_stop)
        {
            self.force_ask = None;
        }
    }
}
