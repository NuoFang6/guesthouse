//! A machine's port forwards: while it runs, and its guest has said its address, each of the
//! machine's forwards is a portproxy entry and a firewall rule on this PC, and both are taken away
//! when the machine stops. A forward that can't be made is a line in the machine's log, and never a
//! boot that fails. Everything that touches Windows is [`Network`], so all of it is tested with a
//! double.

use super::{Service, Work, vm_id};
use crate::store::Settings;
use guesthouse_control::{Event, Forward, NetworkMode, VmmBackend};
use guesthouse_host_windows::network::{Protocol, parse_rule_name, rule_name, usable_guest_address};
use guesthouse_host_windows::ssh::HAS_THE_PORT;
use std::net::Ipv4Addr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::Duration;

/// How often a running machine is looked at for an address to forward to, and for having stopped.
const POLL: Duration = Duration::from_millis(100);

/// What a running machine should have made now.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Wanted {
    /// Each of the forwards, to the guest's address.
    Forwards(Ipv4Addr, Vec<Forward>),
    /// A rule for each of these ports of this PC, which Guesthouse's own VMM forwards itself.
    Rules(Vec<u16>),
}

/// What was made for a machine.
struct Made {
    /// What it was made for, so a change of that is known.
    wanted: Wanted,
    /// The ports of this PC with a rule now, and an entry if Windows forwards them.
    ports: Vec<u16>,
}

/// The forwards that Guesthouse's own VMM is to make itself for a machine with these `settings`. Its start
/// says which of them it makes, and the firewall gets a rule for each of those here.
pub(super) fn forwards_of_its_vmm(settings: &Settings) -> Vec<Forward> {
    let makes_them = settings.vmm_backend == VmmBackend::Native
        && settings.network
        && settings.network_mode == NetworkMode::Shared;
    if makes_them { settings.forwards.clone() } else { Vec::new() }
}

impl<W: Work> Service<W> {
    /// Keeps `name`'s forwards as its settings and its guest's address say, until `over` is set, and
    /// takes them away then. It runs on a thread of its own for as long as the machine does, so a
    /// slow `netsh` holds up nothing.
    pub(super) fn keep_forwards(&self, name: &str, over: &AtomicBool) {
        let mut made: Option<Made> = None;
        let mut refused_address: Option<String> = None;
        loop {
            let finished = over.load(Ordering::SeqCst);
            // The app shows it, for a machine without forwards too.
            if !finished {
                self.look_after_address(name);
            }
            let wanted = if finished || !self.cleaned.load(Ordering::SeqCst) {
                None
            } else {
                self.wanted_forwards(name, &mut refused_address)
            };
            if made.as_ref().map(|made| &made.wanted) != wanted.as_ref() {
                if let Some(made) = made.take() {
                    self.unmake_forwards(name, &made);
                }
                made = wanted.map(|wanted| match &wanted {
                    Wanted::Forwards(address, forwards) => {
                        let ports = self.make_forwards(name, *address, forwards);
                        Made { wanted, ports }
                    }
                    Wanted::Rules(ports) => {
                        let ports = self.make_rules(name, ports);
                        Made { wanted, ports }
                    }
                });
            }
            if finished {
                return;
            }
            thread::sleep(POLL);
        }
    }

    /// What `name` should have made now, if anything: it runs on the shared network and has forwards,
    /// and its guest has said an address this run that a forward can lead to. Guesthouse's own VMM needs
    /// no address of its guest's, and listens itself, so only the rules are left to make.
    fn wanted_forwards(&self, name: &str, refused_address: &mut Option<String>) -> Option<Wanted> {
        let (forwards, said) = {
            let entries = self.machines.lock();
            let entry = entries.get(name)?;
            let settings = &entry.settings;
            if !settings.network
                || settings.network_mode != NetworkMode::Shared
                || settings.forwards.is_empty()
            {
                return None;
            }
            if settings.vmm_backend == VmmBackend::Native {
                drop(entries);
                let ports = self.work.ports_of_its_vmm(&vm_id(name));
                return (!ports.is_empty()).then_some(Wanted::Rules(ports));
            }
            (settings.forwards.clone(), entry.run_address.clone()?)
        };
        match self.guest_address(name, &said) {
            Ok(address) => Some(Wanted::Forwards(address, forwards)),
            Err(reason) => {
                if refused_address.as_deref() != Some(said.as_str()) {
                    self.machines.tell(name, Event::Problem(format!("No port forwards are made: {reason}.")));
                    *refused_address = Some(said);
                }
                None
            }
        }
    }

    /// Has the firewall let other devices reach `ports`, on which the machine's own VMM listens already.
    /// Without its rule a port still works from this PC. Gives the ports that have one.
    fn make_rules(&self, name: &str, ports: &[u16]) -> Vec<u16> {
        let _one_at_a_time = self.forwarding.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut made = Vec::new();
        for &port in ports {
            let event = match self.work.network().add_rule(&rule_name(name, port), port, Protocol::Tcp) {
                Ok(()) => {
                    made.push(port);
                    Event::Note(format!("Other devices on this PC's network reach its port {port} too."))
                }
                Err(error) => Event::Problem(format!(
                    "Only this PC reaches its port {port}, as the firewall rule couldn't be made: {error}"
                )),
            };
            self.machines.tell(name, event);
        }
        made
    }

    /// Makes each of the forwards that can be made, saying in the machine's log why the others can't, and
    /// gives the ports of those made. A rule is made before its entry, so a rule is there whenever an
    /// entry is, which is how a crash's leftovers are known as Guesthouse's own.
    fn make_forwards(&self, name: &str, address: Ipv4Addr, forwards: &[Forward]) -> Vec<u16> {
        let _one_at_a_time = self.forwarding.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let network = self.work.network();
        let ssh = self.machines.lock().get(name).and_then(|entry| entry.settings.ssh_port);
        let mut made = Vec::new();
        if !network.ip_helper_running() {
            self.machines.tell(
                name,
                Event::Problem(
                    "IP Helper (the iphlpsvc service) isn't running, and port forwards need it: nothing \
                     listens for them until it's started."
                        .into(),
                ),
            );
        }
        let present = match network.proxies() {
            Ok(present) => present,
            Err(error) => {
                self.machines.tell(
                    name,
                    Event::Problem(format!(
                        "The port forwards couldn't be made, as the existing ones can't be listed: {error}"
                    )),
                );
                return made;
            }
        };
        for forward in forwards {
            let port = forward.host_port;
            let why_not = |reason: String| {
                self.machines.tell(
                    name,
                    Event::Problem(format!("Port {port} of this PC isn't forwarded to the guest: {reason}")),
                );
            };
            if ssh == Some(port) {
                why_not(HAS_THE_PORT.into());
                continue;
            }
            if present.iter().any(|proxy| proxy.listen_port == port) {
                // An entry of Guesthouse's own that an earlier run couldn't take away is cleared. One
                // that no rule of Guesthouse's marks is someone else's.
                let ours = network.rules().is_ok_and(|rules| rules.contains(&rule_name(name, port)));
                if !ours {
                    why_not("something else forwards this port already.".into());
                    continue;
                }
                if let Err(error) = network.delete_proxy(port) {
                    why_not(format!("an old forward of this machine's couldn't be cleared: {error}"));
                    continue;
                }
            }
            if !network.port_free(port) {
                why_not("another program is using it.".into());
                continue;
            }
            let rule = rule_name(name, port);
            if let Err(error) = network.add_rule(&rule, port, Protocol::Tcp) {
                why_not(format!("the firewall rule couldn't be made: {error}"));
                continue;
            }
            if let Err(error) = network.add_proxy(port, address, forward.guest_port) {
                // Without its entry the rule marks nothing, so it goes.
                let _ = network.delete_rule(&rule);
                why_not(format!("the forward couldn't be made: {error}"));
                continue;
            }
            made.push(port);
            self.machines.tell(
                name,
                Event::Note(format!(
                    "Port {port} of this PC is forwarded to port {} of the guest, {address}.",
                    forward.guest_port
                )),
            );
        }
        made
    }

    /// Takes away what was made: each entry, if Windows forwards the port, then its rule.
    fn unmake_forwards(&self, name: &str, made: &Made) {
        if made.ports.is_empty() {
            return;
        }
        let _one_at_a_time = self.forwarding.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let network = self.work.network();
        let has_entries = matches!(made.wanted, Wanted::Forwards(..));
        for &port in &made.ports {
            let mut left = false;
            if has_entries && let Err(error) = network.delete_proxy(port) {
                left = true;
                self.machines.tell(
                    name,
                    Event::Problem(format!("The forward of port {port} couldn't be taken away: {error}")),
                );
            }
            // A rule is kept while its entry is, as it's what says the entry is Guesthouse's.
            if !left && let Err(error) = network.delete_rule(&rule_name(name, port)) {
                self.machines.tell(
                    name,
                    Event::Problem(format!("The firewall rule for port {port} couldn't be deleted: {error}")),
                );
            }
        }
        self.machines.tell(name, Event::Note("Its port forwards are taken away.".into()));
    }

    /// Takes away what a service that stopped without its machines' stopping left: each firewall rule
    /// of Guesthouse's, and the entry beside it. Entries are only Guesthouse's when a rule of its
    /// name is there, or when a stored machine has a forward to the very address the entry leads to,
    /// as other programs, WSL's setups among them, use portproxy too.
    pub(super) fn clear_leftover_forwards(&self) {
        let network = self.work.network();
        let stored: Vec<(String, Forward, Option<Ipv4Addr>)> = self
            .machines
            .lock()
            .iter()
            .flat_map(|(name, entry)| {
                let address = entry.settings.address.as_deref().and_then(usable_guest_address);
                entry.settings.forwards.iter().map(move |forward| (name.clone(), *forward, address))
            })
            .collect();
        let rules = match network.rules() {
            Ok(rules) => rules,
            Err(error) => {
                eprintln!(
                    "The firewall's rules couldn't be listed, so no forwards left behind were looked for: {error}"
                );
                return;
            }
        };
        let proxies = match network.proxies() {
            Ok(proxies) => proxies,
            Err(error) => {
                eprintln!(
                    "The port forwards couldn't be listed, so none left behind were looked for: {error}"
                );
                return;
            }
        };
        let told = |name: &str, text: String| {
            eprintln!("{text}");
            if self.machines.find(name).is_some() {
                self.machines.tell(name, Event::Note(text));
            }
        };
        let named: Vec<(String, u16)> = rules
            .iter()
            .filter_map(|rule| parse_rule_name(rule).map(|(machine, port)| (machine.to_owned(), port)))
            .collect();
        for (name, port) in &named {
            if proxies.iter().any(|proxy| proxy.listen_port == *port && proxy.listen_address.is_unspecified())
            {
                let _ = network.delete_proxy(*port);
            }
            if network.delete_rule(&rule_name(name, *port)).is_ok() {
                told(name, format!("A port forward left behind, from this PC's port {port}, is taken away."));
            }
        }
        // The stored machines' forwards are looked for by their own names too, in case the firewall's
        // list was in a shape this didn't read: an entry on the port that leads where the machine's
        // guest last was is Guesthouse's, and goes with its rule. Nothing is run for a forward with
        // no such entry.
        for (name, forward, address) in &stored {
            let port = forward.host_port;
            if named.iter().any(|(machine, other)| machine == name && *other == port) {
                continue;
            }
            let ours = proxies.iter().any(|proxy| {
                proxy.listen_port == port
                    && proxy.listen_address.is_unspecified()
                    && Some(proxy.connect_address) == *address
            });
            if ours {
                let _ = network.delete_proxy(port);
                let _ = network.delete_rule(&rule_name(name, port));
                told(name, format!("A port forward left behind, from this PC's port {port}, is taken away."));
            }
        }
    }
}
