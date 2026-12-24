//! `guesthouse-hcs-boot`: Guesthouse on a Windows host from the command line. It makes a Windows or
//! Ubuntu guest's disk from an ISO and boots it with GPU-PV through HCS, with only Virtual Machine
//! Platform on, so it runs on Windows 11 Home, and with no Hyper-V and none of its tools. The work
//! is `guesthouse-host-windows`, which the Guesthouse service uses too; this is its options and
//! its printing.
//!
//! The guest has no screen anyone can see yet, so it tells the host over its serial port what it
//! sees of its card, and the program prints that.

// Elsewhere it only says it runs on Windows, and builds so the workspace does, so the parts the
// Windows commands use go unused there.
#![cfg_attr(not(windows), allow(dead_code))]

#[cfg(windows)]
mod windows;

use guesthouse_host_windows::settings::{BootSettings, GpuChoice, PrepareSettings};
use std::path::PathBuf;
use std::process::ExitCode;

const USAGE: &str = "\
usage: guesthouse-hcs-boot COMMAND [OPTIONS]

  gpus                     Lists the cards that can be shared with a guest.
  document --disk VHDX     Prints the machine document boot would send, without sending it.
  prepare --image FILE --disk VHDX
                           Makes VHDX from a Windows ISO, or its install.wim or install.esd,
                           and puts the card's driver on it. Needs an elevated prompt.
  boot --disk VHDX         Copies the card's driver to the disk again if it changed, boots the
                           machine, gives it the card, and prints what the guest says on COM1
                           until it stops. Ctrl+C asks the guest to shut down, and a second
                           Ctrl+C stops it at once. Needs an elevated prompt.
  drive-boot --drive N --partitions A,B --state-folder DIR
                           Boots a Linux machine from partitions A and B of the host's drive N
                           (Windows' numbers, as Get-Partition shows them), which Windows mustn't
                           have mounted, with no card and no network, as a disk made around them;
                           the drive's other partitions stay the host's. Prints COM1. Its firmware
                           settings are kept in DIR. Needs an elevated prompt. --console SID
                           (again for more) lets that account open its console, whose pipe it
                           prints; --no-network leaves its network card out.

options:
  --name NAME              The machine's name in HCS (guesthouse-windows).
  --memory-mb N            Its memory (8192).
  --cpus N                 Its processors (4).
  --gpu TEXT               The card whose name or ID holds TEXT. Without it, the card with the most memory of its own.
  --no-gpu                 No card, and no driver copy.
  --no-network             No network card.
  --no-tpm                 No TPM.
  --no-nvapi-wrapper       boot: NVIDIA's own NVAPI in System32, not Guesthouse's wrapper.
  --for-minutes N          boot: asks the guest to shut down after N minutes, and stops it
                           three minutes later if it hasn't.
  --until-report           boot: asks the guest to shut down once it has said what it sees of its
                           card, as its report's last line. A first boot that's still setting
                           up runs on until then.
  --no-jail                Reads the guest's serial port in this process, not in the jailed
                           relay beside it.
  --size-gb N              prepare: the disk's largest size (128).
  --edition NAME           prepare: the edition in the image (Pro if it has it, else its first).
  --user NAME              prepare: the guest's administrator (guesthouse). Its password goes in a file
                           beside the disk.
  --desktop WORD           prepare: a Linux guest's desktop: gnome, plasma, sway or hyprland.
  --ssh-port N             boot: an installed Linux guest's SSH on 127.0.0.1:N, through its socket.";

#[derive(Debug, Clone, PartialEq)]
pub struct Options {
    pub command: Command,
    pub disk: Option<PathBuf>,
    pub image: Option<PathBuf>,
    pub name: String,
    pub memory_mb: u64,
    pub processors: u32,
    pub gpu: Option<String>,
    pub no_gpu: bool,
    pub network: bool,
    pub tpm: bool,
    pub nvapi_wrapper: bool,
    pub jail: bool,
    pub for_minutes: Option<u64>,
    pub until_report: bool,
    pub size_gb: u64,
    pub edition: String,
    pub user: String,
    /// prepare: a Linux guest's desktop, by its word (gnome, plasma, sway, hyprland).
    pub desktop: Option<guesthouse_host_windows::machine::Desktop>,
    pub ssh_port: Option<u16>,
    pub drive: Option<u32>,
    pub partitions: Vec<u32>,
    pub state_folder: Option<PathBuf>,
    /// Accounts, by SID, that may open a drive-boot machine's console.
    pub console: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Command {
    Gpus,
    Document,
    Prepare,
    Boot,
    DriveBoot,
}

impl Default for Options {
    fn default() -> Self {
        Options {
            command: Command::Gpus,
            disk: None,
            image: None,
            name: "guesthouse-windows".into(),
            memory_mb: 8192,
            processors: 4,
            gpu: None,
            no_gpu: false,
            network: true,
            tpm: true,
            nvapi_wrapper: true,
            jail: true,
            for_minutes: None,
            until_report: false,
            size_gb: 128,
            edition: String::new(),
            user: "guesthouse".into(),
            desktop: None,
            ssh_port: None,
            drive: None,
            partitions: Vec::new(),
            state_folder: None,
            console: Vec::new(),
        }
    }
}

impl Options {
    pub fn gpu_choice(&self) -> GpuChoice {
        match (&self.gpu, self.no_gpu) {
            (_, true) => GpuChoice::None,
            (Some(text), false) => GpuChoice::Matching(text.clone()),
            (None, false) => GpuChoice::Default,
        }
    }

    fn prepare_settings(&self) -> PrepareSettings {
        PrepareSettings {
            disk: self.disk.clone().unwrap_or_default(),
            image: self.image.clone().unwrap_or_default(),
            user: self.user.clone(),
            edition: self.edition.clone(),
            size_gb: self.size_gb,
            gpu: self.gpu_choice(),
            desktop: self.desktop,
        }
    }

    fn boot_settings(&self) -> BootSettings {
        BootSettings {
            name: self.name.clone(),
            disk: self.disk.clone().unwrap_or_default(),
            memory_mb: self.memory_mb,
            processors: self.processors,
            tpm: self.tpm,
            // Nesting and Guesthouse's own VMM are settings of the app's, through the service.
            nested_virtualization: false,
            camera: false,
            vmm_backend: Default::default(),
            network: self.network,
            jail: self.jail,
            gpu: self.gpu_choice(),
            for_minutes: self.for_minutes,
            until_report: self.until_report,
            // The console is the service's, for the app; from the command line there's the serial
            // port and the report.
            console_access: Vec::new(),
            owner: None,
            nvapi_wrapper: self.nvapi_wrapper,
            // Sharing a folder or the screen, forwarding a port, and bridging are the app's, through the service.
            shares: Vec::new(),
            forwards: Vec::new(),
            remote_view: false,
            bridge: None,
            // The loopback's port for SSH is the service's, as it keeps each machine's.
            ssh_port: self.ssh_port,
            // A machine booted by hand keeps its guest's rules as they are.
            host_addresses: None,
            // drive-boot runs apart, with its own settings.
            drive: None,
        }
    }
}

fn parse(arguments: impl IntoIterator<Item = String>) -> Result<Options, String> {
    let mut arguments = arguments.into_iter();
    let command = match arguments.next().as_deref() {
        Some("gpus") => Command::Gpus,
        Some("document") => Command::Document,
        Some("prepare") => Command::Prepare,
        Some("boot") => Command::Boot,
        Some("drive-boot") => Command::DriveBoot,
        Some(other) => return Err(format!("{other} is not a command")),
        None => return Err("no command".into()),
    };
    let mut options = Options { command, ..Options::default() };
    while let Some(flag) = arguments.next() {
        let mut value = || arguments.next().ok_or_else(|| format!("{flag} needs a value"));
        match flag.as_str() {
            "--disk" => options.disk = Some(PathBuf::from(value()?)),
            "--image" => options.image = Some(PathBuf::from(value()?)),
            "--name" => options.name = value()?,
            "--memory-mb" => options.memory_mb = number(&flag, &value()?)?,
            "--cpus" => options.processors = number(&flag, &value()?)?,
            "--gpu" => options.gpu = Some(value()?),
            "--size-gb" => options.size_gb = number(&flag, &value()?)?,
            "--edition" => options.edition = value()?,
            "--user" => options.user = value()?,
            "--desktop" => options.desktop = Some(desktop(&value()?)?),
            "--ssh-port" => {
                options.ssh_port = Some(value()?.parse().map_err(|_| "--ssh-port takes a port number")?)
            }
            "--no-gpu" => options.no_gpu = true,
            "--no-network" => options.network = false,
            "--no-tpm" => options.tpm = false,
            "--no-nvapi-wrapper" => options.nvapi_wrapper = false,
            "--no-jail" => options.jail = false,
            "--for-minutes" => options.for_minutes = Some(number(&flag, &value()?)?),
            "--until-report" => options.until_report = true,
            "--drive" => options.drive = Some(number(&flag, &value()?)?),
            "--partitions" => {
                options.partitions =
                    value()?.split(',').map(|part| number(&flag, part)).collect::<Result<_, _>>()?
            }
            "--state-folder" => options.state_folder = Some(PathBuf::from(value()?)),
            "--console" => options.console.push(value()?),
            _ => return Err(format!("{flag} is not an option")),
        }
    }
    if command == Command::DriveBoot
        && (options.drive.is_none() || options.partitions.is_empty() || options.state_folder.is_none())
    {
        return Err("drive-boot needs --drive, --partitions and --state-folder".into());
    }
    let needs_disk = !matches!(command, Command::Gpus | Command::DriveBoot);
    if needs_disk && options.disk.is_none() {
        return Err("--disk is needed".into());
    }
    if command == Command::Prepare && options.image.is_none() {
        return Err("--image is needed".into());
    }
    if options.name.is_empty()
        || !options.name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        return Err("--name takes letters, digits, - and _".into());
    }
    Ok(options)
}

fn number<T: std::str::FromStr>(flag: &str, text: &str) -> Result<T, String> {
    text.parse().map_err(|_| format!("{flag} takes a number, not {text}"))
}

fn main() -> ExitCode {
    let options = match parse(std::env::args().skip(1)) {
        Ok(options) => options,
        Err(reason) => {
            eprintln!("{reason}\n\n{USAGE}");
            return ExitCode::from(2);
        }
    };
    run(&options)
}

#[cfg(windows)]
fn run(options: &Options) -> ExitCode {
    match windows::run(options) {
        Ok(()) => ExitCode::SUCCESS,
        Err(reason) => {
            eprintln!("{reason}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(not(windows))]
fn run(_options: &Options) -> ExitCode {
    eprintln!("guesthouse-hcs-boot runs on a Windows host only.");
    ExitCode::FAILURE
}

/// A desktop by the word the guest's scripts take.
fn desktop(word: &str) -> Result<guesthouse_host_windows::machine::Desktop, String> {
    use guesthouse_host_windows::machine::Desktop;
    [Desktop::Gnome, Desktop::Plasma, Desktop::Sway, Desktop::Hyprland]
        .into_iter()
        .find(|desktop| desktop.word() == word)
        .ok_or_else(|| format!("--desktop takes gnome, plasma, sway or hyprland, not {word}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parsed(text: &str) -> Result<Options, String> {
        parse(text.split_whitespace().map(str::to_owned))
    }

    #[test]
    fn drive_boot_takes_a_drive_and_its_partitions() {
        let options =
            parsed("drive-boot --drive 1 --partitions 1,2 --state-folder C:/s --name arch").unwrap();
        assert_eq!(options.command, Command::DriveBoot);
        assert_eq!((options.drive, options.partitions.clone()), (Some(1), vec![1, 2]));
        assert!(parsed("drive-boot --drive 1 --state-folder C:/s").is_err());
    }

    #[test]
    fn boot_takes_its_disk_and_settings() {
        let options =
            parsed("boot --disk D:\\a.vhdx --memory-mb 16384 --cpus 8 --gpu 5090 --no-tpm").unwrap();
        assert_eq!(options.command, Command::Boot);
        assert_eq!(options.disk, Some(PathBuf::from("D:\\a.vhdx")));
        assert_eq!((options.memory_mb, options.processors), (16384, 8));
        assert_eq!(options.gpu.as_deref(), Some("5090"));
        assert!(!options.tpm && options.network);
    }

    #[test]
    fn options_become_the_librarys_settings() {
        let boot =
            parsed("boot --disk a.vhdx --gpu 5090 --until-report --for-minutes 30").unwrap().boot_settings();
        assert_eq!(boot.gpu, GpuChoice::Matching("5090".into()));
        assert_eq!((boot.until_report, boot.for_minutes), (true, Some(30)));
        let none = parsed("boot --disk a.vhdx --gpu 5090 --no-gpu").unwrap().boot_settings();
        assert_eq!(none.gpu, GpuChoice::None, "--no-gpu wins");
        let prepare = parsed("prepare --image u.iso --disk a.vhdx").unwrap().prepare_settings();
        assert_eq!((prepare.user.as_str(), prepare.gpu), ("guesthouse", GpuChoice::Default));
    }

    #[test]
    fn a_command_without_what_it_needs_is_refused() {
        assert!(parsed("boot").is_err());
        assert!(parsed("prepare --disk a.vhdx").is_err());
        assert!(parsed("boot --disk a.vhdx --cpus many").is_err());
        assert!(parsed("boot --disk a.vhdx --name a/b").is_err());
        assert!(parsed("start").is_err());
        assert!(parsed("gpus").is_ok());
    }
}
