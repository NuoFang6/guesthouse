#![allow(dead_code)]

//! What the New machine form says will happen, in plain words, before Create Machine; and how far a
//! download has got, read from the service's notes while it makes the machine.

use guesthouse_control::{Card, DEFAULT_USER, Desktop, Distro};

use super::choices::{Choice, release};
use super::{DESKTOPS, EDITIONS, Form, Kind, Line};
use crate::log::Log;

/// The installer the service downloads for `distro`: about how large it is, and where from.
fn installer(distro: Distro) -> (&'static str, &'static str) {
    match distro {
        Distro::Ubuntu => ("3 GB", "releases.ubuntu.com"),
        Distro::Fedora => ("2.7 GB", "Fedora's mirrors"),
        Distro::Debian => ("0.8 GB", "cdimage.debian.org"),
        Distro::Arch => ("1.4 GB", "Arch's mirrors"),
    }
}

/// How the download is checked before anything is installed from it.
fn check(distro: Distro) -> String {
    let by = match distro {
        Distro::Arch => "Arch's signature, by its release key".to_owned(),
        distro => format!("{}'s signed list of checksums", distro.name()),
    };
    format!("Checks it against {by}, and stops if it doesn't match.")
}

/// A desktop's name, as the form's choices say it.
pub fn desktop_name(desktop: Desktop) -> &'static str {
    DESKTOPS.iter().find(|(_, of)| *of == Some(desktop)).map_or("", |(name, _)| name)
}

/// What happens once Create Machine is pressed, a step a line, as the form is filled in now.
pub fn plan(form: &Form) -> Vec<String> {
    let Some(choice) = form.choice else {
        return vec!["Choose what to make, and this says what happens.".to_owned()];
    };
    let user = match form.user.trim() {
        "" => DEFAULT_USER,
        user => user,
    };
    let disk = super::whole(form.size_gb).map_or(String::new(), |gb| format!(" on a {gb} GB disk"));
    let mut steps: Vec<String> = Vec::new();
    match choice {
        Choice::Distro(distro) => {
            let (size, from) = installer(distro);
            steps.push(format!("Downloads {}'s installer, about {size}, from {from}.", release(distro)));
            steps.push(check(distro));
            steps.push(format!("Installs it{disk} with no questions, with {user} as its administrator."));
        }
        Choice::Windows => {
            let edition = match EDITIONS.get(form.edition).copied().unwrap_or_default() {
                "" => "Windows 11 Pro, or the image's first edition",
                edition => edition,
            };
            steps.push(format!(
                "Reads your image and installs {edition}{disk} with no questions, with {user} as its administrator."
            ));
        }
        Choice::LinuxIso => steps.push(format!(
            "Installs Ubuntu or Fedora from your ISO{disk} with no questions, with {user} as its administrator."
        )),
        Choice::Drive => {
            return vec![
                "Starts the system on the partitions you choose as a guest, in place. Nothing is installed or copied."
                    .to_owned(),
                "Windows can't use those partitions while it runs.".to_owned(),
                "It draws with the card only if the system has Guesthouse's guest drivers.".to_owned(),
            ];
        }
    }
    if choice.linux() {
        steps.push(desktop_step(choice, form.desktop()));
    }
    steps.push(
        match form.given_card() {
            Card::None => "Its first boot sets it up.",
            _ => "Its first boot sets it up without the card, and it has its card from the next boot on.",
        }
        .to_owned(),
    );
    steps.push(minutes(choice, form.desktop()).to_owned());
    steps
}

fn desktop_step(choice: Choice, desktop: Option<Desktop>) -> String {
    let Some(desktop) = desktop else {
        return "No desktop: a server, reached by SSH.".to_owned();
    };
    let packages = match choice {
        Choice::Distro(distro) => format!("{}'s packages", distro.name()),
        _ => "the distribution's own packages".to_owned(),
    };
    format!(
        "Then {} from {packages}, and Guesthouse's Mesa, which draws it with this PC's card. Mesa is built on \
         the guest when Guesthouse has no build of it for that release.",
        desktop_name(desktop)
    )
}

/// About how long it takes, as rough as it can only be: the network and the packages decide.
fn minutes(choice: Choice, desktop: Option<Desktop>) -> &'static str {
    match (choice, desktop) {
        (Choice::Windows, _) => "About 15 minutes.",
        (Choice::Distro(_), None) => "About 15 minutes, most of it the download.",
        (_, None) => "About 10 minutes.",
        (_, Some(_)) => "About 30 minutes, longer when Mesa is built on the guest.",
    }
}

/// A download the service says it's making, as a note "Downloading Debian 13.8.0: 312 of 794 MB".
#[derive(Clone, Debug, PartialEq)]
pub struct Download {
    /// What's being downloaded, as the note names it.
    pub what: String,
    /// How much of it has come, from 0 to 1.
    pub done: f64,
    /// The note's own words.
    pub words: String,
}

/// The download a note says, if it's one in that shape. Anything else, or numbers that aren't
/// any, is no download.
pub fn download_of(text: &str) -> Option<Download> {
    let rest = text.trim().strip_prefix("Downloading ")?;
    let (what, amounts) = rest.rsplit_once(": ")?;
    let mut words = amounts.split_whitespace();
    let number = |word: Option<&str>| -> Option<f64> {
        let value: f64 = word?.replace(',', "").parse().ok()?;
        value.is_finite().then_some(value).filter(|value| *value >= 0.0)
    };
    let got = number(words.next())?;
    words.next().filter(|word| *word == "of")?;
    let of = number(words.next())?;
    let unit = words.next()?.trim_end_matches(|c: char| !c.is_ascii_alphabetic());
    if !matches!(unit, "B" | "bytes" | "KB" | "kB" | "MB" | "GB" | "KiB" | "MiB" | "GiB") || of <= 0.0 {
        return None;
    }
    Some(Download {
        what: what.trim().to_owned(),
        done: (got / of).clamp(0.0, 1.0),
        words: text.trim().to_owned(),
    })
}

/// The download going on now, if the newest of the service's notes says one.
pub fn downloading(lines: &Log<Line>) -> Option<Download> {
    let newest = lines.iter().last()?;
    (newest.kind == Kind::Note).then(|| download_of(&newest.text)).flatten()
}
