//! A real distribution on Guesthouse's own VMM, from its installer to a start from its own disk, as New Machine makes
//! it. `windows/host/try-distro.sh` runs these three tests, one after the other, and says what they need.
//!
//! The service's own code makes the machine, starts it and stops it. Two things are the test's: the files disk is
//! packed by [`files_disk`](super::files_disk), as only an administrator may attach a disk, and the guest's serial port
//! is read here and not in a jail. The guest's screen is looked at in the VMM's memory, with no window and no
//! graphics card.

use super::files_disk::pack;
use super::pictures::Viewer;
use super::shares::hold;
use super::*;
use crate::guest::linux::Distro;
use crate::machine::Desktop;
use crate::settings::{PrepareSettings, Share};
use crate::windows::linux::{bring_up_to_date, fill, second_stage};
use guesthouse_hcs::guest_volume::GuestVolume;
use std::fs::OpenOptions;
use std::io::Write;
use std::net::{Ipv4Addr, TcpListener};
use std::process::{Command, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

const GB: u64 = 1 << 30;
const MEMORY_MB: u64 = 2048;
const PROCESSORS: u32 = 2;
/// How long a guest that is set up may take until it reports, and until it has shut down.
const START: Duration = Duration::from_secs(600);
const SHUT_DOWN: Duration = Duration::from_secs(150);
const REPORTED: &str = "guesthouse: report done";
/// SSH without a network reaches it from this line on, which comes before its wait for an address.
const SSH_LISTENS: &str = "guesthouse: ssh: listening on vsock port 22";
const NAME: &str = "guesthouse-trial";
/// Linux' numbers of the key that each desktop opens its menu or its windows with, and of Enter.
const SUPER: u32 = 125;
const ENTER: u32 = 28;

/// Writes all that happens to a file at once, with the time, so that a run can be followed.
struct Told {
    kept: Arc<Kept>,
    log: Mutex<fs::File>,
    started: Instant,
}

impl Told {
    fn say(&self, what: &str) {
        let line = format!("{:>5} {what}\n", self.started.elapsed().as_secs());
        self.log.lock().unwrap().write_all(line.as_bytes()).unwrap();
    }
}

impl Sink for Told {
    fn event(&self, event: Event) {
        self.say(&match &event {
            Event::Guest(said) => format!("  | {said}"),
            other => format!("{other:?}"),
        });
        self.kept.event(event);
    }
}

struct Trial {
    folder: PathBuf,
    disk: PathBuf,
    told: Arc<Told>,
    running: Running,
    port: u16,
    /// With it off, SSH comes in over Hyper-V's sockets.
    network: bool,
    shares: Vec<Share>,
}

fn named(variable: &str) -> Option<PathBuf> {
    std::env::var_os(variable).map(PathBuf::from)
}

impl Trial {
    /// The one in the folder that `GUESTHOUSE_TRIAL` names. All of its files stay there.
    fn new() -> Self {
        let folder = named("GUESTHOUSE_TRIAL").expect("GUESTHOUSE_TRIAL names no folder");
        fs::create_dir_all(&folder).unwrap();
        let log = OpenOptions::new().create(true).append(true).open(folder.join("trial.log")).unwrap();
        let told = Told { kept: Arc::default(), log: Mutex::new(log), started: Instant::now() };
        let installed = folder.join("installed");
        let parts = Parts { sound_helper: None, tpm: installed.join("none"), ..Parts::in_folder(&installed) };
        let port = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap().local_addr().unwrap().port();
        let disk = folder.join("machine.vhdx");
        let (told, running) = (Arc::new(told), Running::with(parts));
        Trial { folder, disk, told, running, port, network: true, shares: Vec::new() }
    }

    fn settings(&self) -> BootSettings {
        BootSettings {
            memory_mb: MEMORY_MB,
            processors: PROCESSORS,
            gpu: GpuChoice::None,
            jail: false,
            vmm_backend: VmmBackend::Native,
            ssh_port: Some(self.port),
            network: self.network,
            shares: self.shares.clone(),
            host_addresses: Some(Vec::new()),
            ..BootSettings::new(NAME, self.disk.clone())
        }
    }

    /// The VMM and its firmware, where every container may read them, as the installer puts them.
    fn install_parts(&self) {
        let installed = self.folder.join("installed");
        fs::create_dir_all(installed.join(FIRMWARE)).unwrap();
        let vmm = named("GUESTHOUSE_TEST_VMM").or_else(|| built(VMM)).expect("guesthouse-vmm isn't built");
        let firmware = named("GUESTHOUSE_TEST_FIRMWARE").expect("GUESTHOUSE_TEST_FIRMWARE names no folder");
        let firmware = |name: &str| (firmware.join(name), installed.join(FIRMWARE).join(name));
        let files = ["OVMF_CODE.fd", "OVMF_VARS.fd", "OVMF_VARS.secboot.fd"].map(firmware);
        let folders = built(FOLDERS).expect("guesthouse-folders isn't built");
        let programs = [(vmm, installed.join(VMM)), (folders, installed.join(FOLDERS))];
        for (from, to) in files.into_iter().chain(programs) {
            fs::copy(from, &to).unwrap();
            for_every_container(&to);
        }
    }

    /// The files disk as the service has it before each start.
    fn refresh_files(&self) {
        let record = Record::load(&self.disk).unwrap();
        let guest = GuestVolume::open(&self.folder.join("files")).unwrap();
        let sink: &dyn Sink = self.told.as_ref();
        bring_up_to_date(&guest, None, &self.shares, &record, Some(&hosts_file(false, &[])), sink).unwrap();
        let disk = files_disk(&self.disk);
        if disk.exists() {
            fs::remove_file(&disk).unwrap();
        }
        pack(&self.folder.join("files"), &disk, 2 * GB);
    }

    /// Starts the machine and does `meanwhile` until that is over or the guest is off. If the guest isn't off
    /// `SHUT_DOWN` after `limit`, it's ended.
    fn run(&self, limit: Duration, meanwhile: impl FnOnce(&dyn Fn() -> bool, &AtomicBool)) {
        self.refresh_files();
        let (stop, over) = (Arc::new(AtomicBool::new(false)), AtomicBool::new(false));
        let ran = thread::scope(|scope| {
            let ran = scope.spawn(|| {
                let sink = Arc::<Told>::clone(&self.told);
                let (settings, stop) = (self.settings(), Arc::clone(&stop));
                let ran = boot(&settings, &hold(&self.shares), sink, stop, GuestCtl::new(), &self.running);
                if let Err(error) = &ran {
                    self.told.say(error);
                }
                over.store(true, Ordering::SeqCst);
                ran
            });
            scope.spawn(|| {
                let started = Instant::now();
                while !over.load(Ordering::SeqCst) {
                    if started.elapsed() > limit + SHUT_DOWN {
                        self.told.say("It took too long, so it's ended.");
                        self.running.end(NAME);
                    }
                    thread::sleep(POLL);
                }
            });
            // Ended too if this fails.
            let ends = EndsIfItFails(&self.running);
            meanwhile(&|| over.load(Ordering::SeqCst), &stop);
            std::mem::forget(ends);
            ran.join().unwrap()
        });
        assert_eq!(ran, Ok(()));
        assert_eq!(self.all().last(), Some(&Event::State(State::Off)));
        let problems = self.all().into_iter().filter(|event| matches!(event, Event::Problem(_)));
        // That this PC has no DXCore is no fault of the VMM's.
        let problems: Vec<_> = problems.filter(|event| !format!("{event:?}").contains("DXCore")).collect();
        assert_eq!(problems, []);
        assert!(!self.said("It took too long"), "it was ended");
    }

    fn all(&self) -> Vec<Event> {
        self.told.kept.0.lock().unwrap().clone()
    }

    fn said(&self, line: &str) -> bool {
        self.count(line) > 0
    }

    /// How many lines of the guest's start so.
    fn count(&self, line: &str) -> usize {
        self.all()
            .iter()
            .filter(|event| matches!(event, Event::Guest(said) if said.starts_with(line)))
            .count()
    }

    fn wait_for(&self, what: &str, is_off: &dyn Fn() -> bool, is_there: impl Fn() -> bool) {
        let started = Instant::now();
        while !is_there() {
            assert!(!is_off(), "the machine is off before {what}");
            assert!(started.elapsed() < START, "{what} took too long");
            thread::sleep(POLL);
        }
    }

    /// Runs `script` in the guest as its administrator, who signs in as a person would.
    fn ssh(&self, script: &str) -> String {
        let account = fs::read_to_string(self.disk.with_extension("account.txt")).unwrap();
        let word =
            |name: &str| account.lines().find_map(|line| line.strip_prefix(name)).unwrap().trim().to_owned();
        let asks = self.folder.join("askpass.cmd");
        fs::write(&asks, "@echo %GUESTHOUSE_TRIAL_PASSWORD%\r\n").unwrap();
        let windows = PathBuf::from(std::env::var_os("SystemRoot").unwrap());
        let known = format!("UserKnownHostsFile={}", self.folder.join("known_hosts").display());
        let mut ssh = Command::new(windows.join(r"System32\OpenSSH\ssh.exe"));
        ssh.args([
            "-F",
            "none",
            "-p",
            &self.port.to_string(),
            "-o",
            "StrictHostKeyChecking=no",
            "-o",
            &known,
        ]);
        ssh.args(["-o", "PreferredAuthentications=password", "-o", "NumberOfPasswordPrompts=1"]);
        ssh.args(["-o", "ConnectTimeout=20", "-o", "ServerAliveInterval=10"]);
        ssh.args([&format!("{}@127.0.0.1", word("user:")), "sh -s"]);
        ssh.env("SSH_ASKPASS", asks).env("SSH_ASKPASS_REQUIRE", "force").env("DISPLAY", "none");
        ssh.env("GUESTHOUSE_TRIAL_PASSWORD", word("password:"));
        let ssh = ssh.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
        let mut ssh = ssh.spawn().unwrap();
        // `sudo -S` takes the password from what the script reads.
        let script = format!(
            "password='{}'\nroot() {{ echo \"$password\" | sudo -S -p '' \"$@\"; }}\n{script}\n",
            word("password:")
        );
        ssh.stdin.take().unwrap().write_all(script.as_bytes()).unwrap();
        let output = ssh.wait_with_output().unwrap();
        let [said, errors] = [&output.stdout, &output.stderr].map(|bytes| String::from_utf8_lossy(bytes));
        for line in said.lines().chain(errors.lines()) {
            self.told.say(&format!("ssh | {line}"));
        }
        said.into_owned()
    }

    /// Looks at the guest's screen and types at it. The pictures of before and after stay in the folder, and what
    /// `GUESTHOUSE_TRIAL_ASKS` names is run after them, whatever they show.
    fn look(&self) {
        let desktop = Record::load(&self.disk).unwrap().desktop;
        let is_up = desktop.is_none()
            || self
                .ssh(
                    // Its program is there well before it has drawn anything, as the processor does the drawing.
                    "for _ in $(seq 60); do if pgrep -l -u \"$(id -u)\" -x 'gnome-shell|plasmashell|sway|Hyprland'; \
                     then echo 'desktop: up'; break; fi; sleep 5; done; sleep 45; free -m; uptime",
                )
                .contains("desktop: up");
        let mut viewer = Viewer::open(&self.running.reach(NAME).unwrap());
        let before = viewer.watch(Duration::from_secs(5));
        before.save(&self.folder.join("screen.png"));
        viewer.types(&[if desktop.is_some() { SUPER } else { ENTER }]);
        let after = viewer.watch(Duration::from_secs(20));
        after.save(&self.folder.join("typed.png"));
        let (colours, unlike) = (before.colours(), after.unlike(&before));
        self.told.say(&format!("Its screen had {colours} colours, and a key changed {unlike} pixels of it."));
        if let Some(asks) = named("GUESTHOUSE_TRIAL_ASKS") {
            self.ssh(&fs::read_to_string(asks).unwrap().replace('\r', ""));
        }
        assert!(is_up, "no desktop came");
        // A text console has a few colours, and gets one more line.
        let (least_colours, least_changed) =
            if desktop.is_some() { (100, before.size() / 20) } else { (2, 1) };
        assert!(colours >= least_colours, "there is nothing on its screen");
        assert!(unlike >= least_changed, "its screen took no key");
    }
}

struct EndsIfItFails<'a>(&'a Running);

impl Drop for EndsIfItFails<'_> {
    fn drop(&mut self) {
        self.0.end(NAME);
    }
}

/// What a desktop on Hyper-V needs of Guesthouse's is only put in there, so here it's nothing but its names.
fn put_desktop_files_beside() {
    let test = std::env::current_exe().unwrap();
    let source = test.with_file_name("guest").join("linux-desktop").join("source");
    fs::create_dir_all(source.join("mesa-patches")).unwrap();
    for name in ["guesthouse-presenter", "build.sh"] {
        fs::write(source.join(name), "exit 1\n").unwrap();
    }
}

fn seconds() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs()
}

/// `GUESTHOUSE_TRIAL_IMAGE` is the installer, and `GUESTHOUSE_TRIAL_ISO` a folder with what is in it, as much as the
/// files disk takes. `GUESTHOUSE_TRIAL_MINUTES` is how long it may take.
#[test]
#[ignore = "needs a distribution's installer, and downloads from its servers"]
fn a_distribution_is_set_up_on_the_own_vmm() {
    let trial = Trial::new();
    let (image, root) = (named("GUESTHOUSE_TRIAL_IMAGE").unwrap(), named("GUESTHOUSE_TRIAL_ISO").unwrap());
    let minutes: u64 = std::env::var("GUESTHOUSE_TRIAL_MINUTES").unwrap().parse().unwrap();
    trial.install_parts();
    let sink: &dyn Sink = trial.told.as_ref();
    // In the machine's folder, where the service keeps its copy, as the VMM is let at no other.
    let installer = trial.folder.join("installer.iso");
    fs::copy(image, &installer).unwrap();
    let distro = Distro::of(&root).expect("no distribution's installer");
    let stage2 = second_stage(&installer, &root, distro).unwrap();
    assert!(!trial.disk.exists(), "there is a machine already");
    guesthouse_hcs::disk::create_vhdx(&trial.disk, 64 * GB).unwrap();
    let files = trial.folder.join("files");
    fs::create_dir_all(&files).unwrap();
    let guest = GuestVolume::open(&files).unwrap();
    let desktop = std::env::var("GUESTHOUSE_TRIAL_DESKTOP").ok().map(|desktop| {
        put_desktop_files_beside();
        let all = [Desktop::Gnome, Desktop::Plasma, Desktop::Sway, Desktop::Hyprland];
        all.into_iter().find(|known| known.word() == desktop).expect("GUESTHOUSE_TRIAL_DESKTOP is none")
    });
    let settings = PrepareSettings {
        desktop,
        gpu: GpuChoice::None,
        ..PrepareSettings::new(trial.disk.clone(), installer.clone())
    };
    fill(&guest, &settings, &trial.disk, (&installer, &root), (distro, stage2.as_deref()), None, sink)
        .unwrap();

    let limit = Duration::from_secs(minutes * 60);
    trial.run(limit, |is_off, stop| {
        let started = Instant::now();
        while !is_off() && started.elapsed() < limit {
            thread::sleep(POLL);
        }
        if !is_off() {
            trial.told.say("The time is up.");
            stop.store(true, Ordering::SeqCst);
        }
    });
    assert!(trial.said("guesthouse-install-finished"));
    let record = Record::load(&trial.disk).unwrap();
    assert!(record.installed);
    assert_eq!(held(&trial.disk, &record), Ok(Held::Own));
}

/// The machine that the test above set up. It starts twice, and restarts itself in between. With
/// `GUESTHOUSE_TRIAL_SNAPSHOT` a snapshot is taken first, so that it can be had again as it was.
#[test]
#[ignore = "needs the machine of the test above"]
fn a_distribution_that_was_set_up_starts_from_its_own_disk() {
    let trial = Trial::new();
    assert!(Record::load(&trial.disk).unwrap().installed);
    // The VMM may be a newer one than the one that set it up.
    trial.install_parts();
    if named("GUESTHOUSE_TRIAL_SNAPSHOT").is_some() {
        crate::snapshots::take(&trial.disk, "as it was", 1, &crate::windows::RealDisks).unwrap();
    }
    trial.run(START * 4, |is_off, stop| {
        trial.wait_for("its report", is_off, || trial.said(REPORTED));
        assert!(trial.said("guesthouse: address: "));
        let said = trial.ssh(
            ". /etc/os-release; echo \"system: $PRETTY_NAME, $(uname -r)\"\n\
             echo \"state: $(systemctl is-system-running --wait)\"; systemctl --failed --no-legend --plain\n\
             echo \"root: $(findmnt -no SOURCE,FSTYPE,SIZE,USED /)\"; lsblk -o NAME,SIZE,TYPE,RO,LABEL,MOUNTPOINTS\n\
             ip -br address; ip route; ls /sys/class/net/*/device/driver -ld | sed 's/.*-> //'\n\
             echo \"clock: $(date +%s)\"; echo \"secrets: $(root find /run/guesthouse/files -name account -o -name user-data -o -name ks.cfg | wc -l)\"\n\
             root efibootmgr 2>&1 | head -n 20; free -m; root dmesg --level=err,crit,alert,emerg | head -n 40",
        );
        let clock = said.lines().find_map(|line| line.strip_prefix("clock: ")).expect("no SSH to it");
        assert!(seconds().abs_diff(clock.parse().unwrap()) < 60, "its clock is wrong: {clock}");
        assert!(said.contains("secrets: 0"), "the account's password is still on the files disk");
        trial.look();
        // What the installer says that it downloaded, for whoever pays for it.
        trial.ssh("root grep -rhoE 'Fetched [0-9.]+ .?B.*|Total download size: .*' /var/log/installer /var/log/anaconda | sort | uniq -c");
        let packages = trial.ssh(
            "if command -v apt-get > /dev/null; then root apt-get update; elif command -v dnf > /dev/null; then root dnf makecache; \
             else root pacman -Sy; fi > /tmp/packages 2>&1 && echo 'packages: reached'; tail -n 5 /tmp/packages\n\
             for card in /sys/class/net/*/device; do echo \"received: $(cat \"${card%/device}/statistics/rx_bytes\")\"; done",
        );
        assert!(packages.contains("packages: reached"), "{packages}");

        trial.told.say("It restarts itself.");
        let reports = trial.count(REPORTED);
        trial.ssh("root systemctl reboot");
        trial.wait_for("its report after a restart", is_off, || trial.count(REPORTED) > reports);
        assert!(trial.ssh("echo \"up: $(cut -d' ' -f1 /proc/uptime)\"").contains("up: "));
        trial.told.say("It's asked to shut down.");
        stop.store(true, Ordering::SeqCst);
    });
    let reports = trial.count(REPORTED);
    trial.run(START * 2, |is_off, stop| {
        trial.wait_for("its report", is_off, || trial.count(REPORTED) > reports);
        assert!(
            trial
                .ssh("echo \"last end: $(root journalctl -b -1 -n 1 --no-pager -o cat)\"")
                .contains("last end: ")
        );
        stop.store(true, Ordering::SeqCst);
    });
    assert_eq!(trial.count("guesthouse-install-"), 0, "its installer ran again");
}

/// The machine of the tests above, first with Network off, where SSH comes in over Hyper-V's sockets, and again after
/// a restart. Then with a network and a shared folder, which is over the same sockets. Another module of the guest's
/// may have those before.
#[test]
#[ignore = "needs the machine of the tests above"]
fn a_distribution_that_was_set_up_has_ssh_without_a_network_and_a_shared_folder() {
    let mut trial = Trial::new();
    trial.install_parts();
    let asks = "echo \"routes: $(ip route | wc -l)\"; lsmod | grep -E 'vsock|hv_sock'; systemctl is-system-running; \
                systemctl --failed --no-legend --plain; root journalctl -b --no-pager -o cat | grep -E 'guesthouse: (ssh|share|sockets)'; \
                echo reached";
    trial.network = false;
    trial.run(START * 2, |is_off, stop| {
        // Its sshd may still be starting when it listens.
        let answers = || trial.ssh("echo reached").contains("reached");
        trial.wait_for("its SSH", is_off, || trial.said(SSH_LISTENS) && answers());
        assert!(!trial.said(REPORTED), "SSH answered only after the wait for an address");
        let said = trial.ssh(asks);
        assert!(said.contains("routes: 0\n") && said.contains("reached"), "{said}");
        let starts = trial.count(SSH_LISTENS);
        trial.ssh("root systemctl reboot");
        trial.wait_for("its SSH after a restart", is_off, || trial.count(SSH_LISTENS) > starts && answers());
        assert!(trial.ssh(asks).contains("reached"), "no SSH after a restart");
        stop.store(true, Ordering::SeqCst);
    });

    let folder = trial.folder.join("shared");
    fs::create_dir_all(&folder).unwrap();
    fs::write(folder.join("there"), "from this PC\n").unwrap();
    (trial.network, trial.shares) = (true, vec![Share { folder: folder.clone(), read_only: false, slot: 0 }]);
    let reports = trial.count(REPORTED);
    trial.run(START * 2, |is_off, stop| {
        trial.wait_for("its report", is_off, || trial.count(REPORTED) > reports);
        let said = trial.ssh(
            "cat /mnt/shared/there; root sh -c 'echo from the guest > /mnt/shared/new; sync'; findmnt -t 9p",
        );
        assert!(said.contains("from this PC"), "{said}");
        assert_eq!(fs::read_to_string(folder.join("new")).ok().as_deref(), Some("from the guest\n"));
        stop.store(true, Ordering::SeqCst);
    });
}
