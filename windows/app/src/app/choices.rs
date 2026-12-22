#![allow(dead_code)]

//! What a new machine is made from, the form's first choice, and what each choice starts the rest
//! of the form with: a name no other machine has, and the memory, processors and disk it suits.

use guesthouse_control::{Desktop, Distro};

/// What a new machine is made from.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Choice {
    /// A Linux the service downloads, checks against the distribution's signed list, and installs
    /// with no questions.
    Distro(Distro),
    /// Windows 11, from the person's ISO, or its install.wim or install.esd.
    Windows,
    /// An Ubuntu or Fedora installer ISO the person picks.
    LinuxIso,
    /// The system on some of this PC's own partitions, started in place. Experimental.
    Drive,
}

/// The choices, in the order the form shows them.
pub const CHOICES: [Choice; 7] = [
    Choice::Distro(Distro::Ubuntu),
    Choice::Distro(Distro::Fedora),
    Choice::Distro(Distro::Debian),
    Choice::Distro(Distro::Arch),
    Choice::Windows,
    Choice::LinuxIso,
    Choice::Drive,
];

impl Choice {
    /// Its name in the row of choices.
    pub fn title(self) -> &'static str {
        match self {
            Choice::Distro(distro) => release(distro),
            Choice::Windows => "Windows 11",
            Choice::LinuxIso => "Another Linux ISO",
            Choice::Drive => "Start from a drive (experimental)",
        }
    }

    /// The line under its name.
    pub fn line(self) -> &'static str {
        match self {
            Choice::Distro(_) => "Downloaded and checked by Guesthouse",
            Choice::Windows => "From your ISO, or its install.wim or install.esd",
            Choice::LinuxIso => "An Ubuntu or Fedora installer ISO you pick",
            Choice::Drive => "A system on this PC's own partitions",
        }
    }

    /// Whether the guest is a Linux the form installs, which has a desktop to choose.
    pub fn linux(self) -> bool {
        matches!(self, Choice::Distro(_) | Choice::LinuxIso)
    }

    /// Whether it's made from an image the person gives.
    pub fn takes_image(self) -> bool {
        matches!(self, Choice::Windows | Choice::LinuxIso)
    }

    /// What its name starts from.
    fn stem(self) -> &'static str {
        match self {
            Choice::Distro(Distro::Ubuntu) => "ubuntu",
            Choice::Distro(Distro::Fedora) => "fedora",
            Choice::Distro(Distro::Debian) => "debian",
            Choice::Distro(Distro::Arch) => "arch",
            Choice::Windows => "win11",
            Choice::LinuxIso => "linux",
            Choice::Drive => "drive",
        }
    }
}

/// A distribution's release, as the service downloads it.
pub fn release(distro: Distro) -> &'static str {
    match distro {
        Distro::Ubuntu => "Ubuntu 26.04",
        Distro::Fedora => "Fedora 45",
        Distro::Debian => "Debian 13",
        Distro::Arch => "Arch Linux",
    }
}

/// A name for a machine of `choice` that none of `taken` has: "debian", then "debian-2" and on.
pub fn suggested_name<S: AsRef<str>>(choice: Choice, taken: &[S]) -> String {
    let free = |name: &str| !taken.iter().any(|other| other.as_ref().eq_ignore_ascii_case(name));
    let stem = choice.stem();
    if free(stem) {
        return stem.to_owned();
    }
    (2..).map(|n| format!("{stem}-{n}")).find(|name| free(name)).unwrap_or_default()
}

/// The memory (MB), processors and disk (GB) a new machine of `choice` starts with: a server takes
/// less than a desktop, and Windows as much as a desktop.
pub fn sizes(choice: Choice, desktop: Option<Desktop>) -> (f64, f64, f64) {
    match (choice.linux(), desktop) {
        (true, None) => (4096.0, 4.0, 64.0),
        _ => (8192.0, 4.0, 128.0),
    }
}
