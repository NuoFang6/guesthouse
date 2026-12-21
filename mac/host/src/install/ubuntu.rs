// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Ubuntu for ARM: the official installer and its published checksums, and the answers its
//! installer reads (cloud-init's autoinstall), in the shape the other hosts use
//! (`windows/host/guest/linux/user-data` of the public repo).
//!
//! The installer is Ubuntu's own: the live server image for arm64 from `cdimage.ubuntu.com`, with
//! the `SHA256SUMS` beside it. The firmware starts its kernel from the image with the kernel line
//! the installer needs to run on its own (`INSTALLER_COMMAND_LINE`), as the public repo's Windows
//! host does with a boot menu of its own.
//!
//! The graphics driver comes as a package (`driver::LINUX`) on a small disk labelled `RUXN`, as
//! the Windows driver does. The answers put a service into the installed system that installs it
//! from that disk when it is there, once for each version (`DRIVER_RULES`, `DRIVER_SERVICE`, `DRIVER_RUNNER`).
//! When the package cannot be fetched, the driver step says why (`driver_download_failed`), fetches
//! again on Try Again, and offers to open Ubuntu without it.

/// Ubuntu's release folder for arm64 and its checksum list.
pub const RELEASE_URL: &str = "https://cdimage.ubuntu.com/ubuntu/releases/26.04/release/";
pub const SUMS_FILE: &str = "SHA256SUMS";
/// The list's detached signature by Ubuntu's CD image key, which signs the ARM64 list on
/// cdimage.ubuntu.com as it does the x86-64 one the other hosts check.
pub const SUMS_SIGNATURE_FILE: &str = "SHA256SUMS.gpg";
/// The server image's name begins and ends so; the `+largemem` kernel's image shares the ending
/// and is left out.
const PREFIX: &str = "ubuntu-26.04";
const SUFFIX: &str = "-live-server-arm64.iso";

/// What the guest says on the serial port, as the other hosts' autoinstall does.
pub const FINISHED: &str = "guesthouse-install-finished";
pub const FAILED: &str = "guesthouse-install-failed";

/// The installer's kernel and initrd, by their paths in Ubuntu's image.
pub const INSTALLER_KERNEL: &str = "casper/vmlinuz";
pub const INSTALLER_INITRD: &str = "casper/initrd";

/// The installer's kernel line. `autoinstall`, because the installer asks before it writes the
/// disk when it found its answers only on a seed (subiquity's install controller, read
/// 2026-11-27); `ds=nocloud` for the seed disc; its console on the screen (the image runs a copy
/// of the installer on the serial port as well, which prints each late command into
/// `serial.log`, so no late command holds the password). What follows `---` the installed system
/// keeps: its console on the serial port as well, so its starts can be followed in `serial.log`.
pub const INSTALLER_COMMAND_LINE: &str =
    "autoinstall ds=nocloud console=tty0 --- console=ttyAMA0,115200 console=tty0";

/// The answer disc's file with the account's name and password, as `chpasswd` reads them. The
/// late commands copy it into the installed system for `chpasswd` and remove it, so the password
/// is neither in `user-data` (which the installer keeps in the installed system's logs) nor in a
/// command the installer prints, as the public repo's Linux host keeps it out.
pub const ACCOUNT_FILE: &str = "guesthouse-account";

/// The account file's text.
pub fn account_file(account: &str, password: &str) -> String {
    format!("{account}:{password}\n")
}

/// What the guest says about the driver and its first start: the same words as Windows'.
pub use super::windows::marker;

/// The answer disc's files that the installed system gets, by their names on the disc.
pub const DRIVER_SERVICE_FILE: &str = "guesthouse-driver.service";
pub const DRIVER_RUNNER_FILE: &str = "guesthouse-driver.sh";
pub const DRIVER_RULES_FILE: &str = "90-guesthouse-driver.rules";
pub const SHARE_SERVICE_FILE: &str = "guesthouse-share.service";
pub const SHARE_RUNNER_FILE: &str = "guesthouse-share.sh";
pub use crate::guest_channel::scripts::{
    LINUX_AGENT_FILE as AGENT_RUNNER_FILE, LINUX_SERVICE_FILE as AGENT_SERVICE_FILE,
};

/// The service that mounts the shared folder at `/mnt/Guesthouse` when present.
pub const SHARE_SERVICE: &str = include_str!("guesthouse-share.service");

/// Ubuntu, Debian and Fedora use the same runner. The Mac selects the transport with
/// the mount tag in `fw_cfg` (`launch::SHARE_FILE`), even when both devices are present.
pub const SHARE_RUNNER: &str = include_str!("guesthouse-share.sh");

/// The Mac presents the Linux driver disk as virtio-blk with serial "stick". After udev
/// identifies the volume, give it its own link (another disk can have the same label) and
/// start the service. This works even if the partition appears well after boot.
pub const DRIVER_RULES: &str = r#"ACTION=="add|change", SUBSYSTEM=="block", KERNEL=="vd*", \
    ENV{ID_FS_LABEL}=="RUXN", ATTRS{serial}=="stick", \
    SYMLINK+="guesthouse-driver", TAG+="systemd", ENV{SYSTEMD_WANTS}+="guesthouse-driver.service"
"#;

/// Only the driver disk pulls in this service and its network dependency. Stay active
/// through further change events for the same disk during this boot.
pub const DRIVER_SERVICE: &str = "\
[Unit]
Description=Guesthouse graphics driver, from the disk labelled RUXN
Wants=network-online.target
After=network-online.target

[Service]
Type=oneshot
RemainAfterExit=yes
ExecStart=/bin/sh /usr/local/sbin/guesthouse-driver
TimeoutStartSec=30min
";

/// What the service runs: the package copied off its disk, its `install.sh` run as root (which
/// says on the serial port how it went), then a restart into the desktop. A version already
/// installed is not installed again, unless the disk carries a request (`GHRUN.TXT`,
/// `driver_update::carrier`) this machine has not carried out. Without the disk it does nothing.
///
/// It says `guesthouse: start task 1` when it finds the disk, and the result in the words
/// `driver_update::report` reads. A failure during the install turns the machine off, so that Try
/// Again is the next start with the disk; a failed update leaves the machine running on the
/// driver it had, and says which version that is.
pub const DRIVER_RUNNER: &str = r#"#!/bin/sh
# Guesthouse: installs the graphics driver from the disk labelled RUXN, once for each version,
# or again for each request the Mac puts on the disk.
disk=/dev/guesthouse-driver
[ -e "$disk" ] || exit 0
mnt=/run/guesthouse-driver
state=/var/lib/guesthouse
manifest=guesthouse-linux-driver-latest.json
say() { echo "guesthouse: $*" > /dev/ttyAMA0; }
mkdir -p "$mnt" "$state"
if ! mount -o ro "$disk" "$mnt"; then
    say "driver failed mount"
    systemctl --no-block poweroff
    exit 1
fi
say "start task 1"
version=$(sed -n 's/.*"version" *: *"\([^"]*\)".*/\1/p' "$mnt/$manifest")
request=$(tr -d '\r' 2>/dev/null < "$mnt/GHRUN.TXT" | sed -n 's/^request \([0-9a-z-]\{1,40\}\)$/\1/p')
had=$(cat "$state/driver-version" 2>/dev/null)
if [ -n "$request" ]; then
    # An update the Mac asked for: carried out once, whatever the version.
    if [ "$(cat "$state/driver-request" 2>/dev/null)" = "$request" ]; then
        umount "$mnt"
        exit 0
    fi
    echo "$request" > "$state/driver-request"
elif [ -n "$version" ] && [ "$had" = "$version" ]; then
    umount "$mnt"
    exit 0
fi
work="$state/driver/${version:-unknown}"
rm -rf "$work"
mkdir -p "$work"
cp -R "$mnt/." "$work/"
umount "$mnt"
(cd "$work" && sh ./install.sh)
code=$?
if [ "$code" -eq 0 ]; then
    echo "$version" > "$state/driver-version"
    say "graphics-driver ok $version"
    systemctl --no-block reboot
elif [ -n "$request" ]; then
    # The driver it had stays: install.sh records a version only when it worked.
    say "graphics-driver failed exit-$code $had"
else
    # Only read when install.sh said nothing itself: the first line said counts.
    say "driver failed exit-$code"
    systemctl --no-block poweroff
fi
"#;

/// Said at the driver step when there is no package for Ubuntu: none published, none named.
/// What the driver step says when the package could not be fetched: the reason, so a person can
/// tell a connection that dropped from a site that is down.
pub fn driver_download_failed(reason: &str) -> String {
    format!(
        "The Guesthouse graphics driver for Ubuntu could not be downloaded: {reason} Try again, or open Ubuntu without it for now."
    )
}

/// The image to fetch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Image {
    pub name: String,
    pub sha256: String,
    pub url: String,
}

/// The server image for arm64 named in Ubuntu's checksum list, with the checksum it publishes: the
/// newest point release in the list. The folder lists a release and its point releases together
/// (`ubuntu-26.04-...` and `ubuntu-26.04.1-...`, and a `.2` when it comes), so the highest point
/// number wins, and the `+largemem` image and every other architecture are left out. A line is
/// `SHA256 *NAME` (binary) or `SHA256  NAME`.
/// Whether Ubuntu's pinned CD image key signed this list of checksums. HTTPS says which server
/// sent the list; only the signature says Ubuntu made it, whatever mirror or proxy it came through.
pub fn check_sums_signature(sums: &str, signature: &str) -> Result<(), String> {
    use guesthouse_catalog_core::ubuntu_amd64::{UBUNTU_SIGNING_FINGERPRINT, UBUNTU_SIGNING_KEY};
    guesthouse_update_check::openpgp::verify(
        UBUNTU_SIGNING_KEY,
        UBUNTU_SIGNING_FINGERPRINT,
        sums.as_bytes(),
        signature.as_bytes(),
    )
    .map_err(|_| {
        "Ubuntu's list of checksums is not signed by Ubuntu's image key, so nothing was downloaded. Try again later, or choose an installer you downloaded yourself.".to_owned()
    })
}

pub fn pick_image(sums: &str) -> Result<Image, String> {
    let mut best: Option<(u32, Image)> = None;
    for line in sums.lines() {
        let Some((sum, name)) = line.split_once(' ') else {
            continue;
        };
        let name = name.trim_start_matches([' ', '*']).trim();
        let Some(point) = point_release(name) else {
            continue;
        };
        if sum.len() != 64 || !sum.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(format!("Ubuntu's checksum for {name} is not a SHA-256."));
        }
        if best.as_ref().is_none_or(|(known, _)| point > *known) {
            best = Some((
                point,
                Image {
                    name: name.to_string(),
                    sha256: sum.to_ascii_lowercase(),
                    url: format!("{RELEASE_URL}{name}"),
                },
            ));
        }
    }
    best.map(|(_, image)| image)
        .ok_or_else(|| "Ubuntu's list of checksums has no arm64 server image in it.".into())
}

/// The point release of a plain arm64 server image's name: 0 for `ubuntu-26.04-live-server-arm64.iso`,
/// 1 for `ubuntu-26.04.1-...`. Nothing for any other name (another image, another release).
fn point_release(name: &str) -> Option<u32> {
    let middle = name.strip_prefix(PREFIX)?.strip_suffix(SUFFIX)?;
    if middle.is_empty() {
        return Some(0);
    }
    let digits = middle.strip_prefix('.')?;
    (!digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit())).then(|| digits.parse().ok()).flatten()
}

fn yaml(text: &str) -> String {
    format!("'{}'", text.replace('\'', "''"))
}

/// The Mac's time zone as Ubuntu names it (`Europe/Berlin`): where `/etc/localtime` points,
/// after `zoneinfo/`. `Etc/UTC` when it points nowhere a zone's name can be read from.
pub fn mac_time_zone() -> String {
    time_zone_of(std::fs::read_link("/etc/localtime").ok().as_deref())
}

/// The zone a link to the zone database names, or `Etc/UTC`.
fn time_zone_of(link: Option<&std::path::Path>) -> String {
    let text = link.and_then(|link| link.to_str()).unwrap_or_default();
    let name = text.rsplit_once("zoneinfo/").map_or("", |(_, name)| name);
    let plain = name.split('/').all(|part| !part.is_empty() && !part.starts_with('.'))
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || b"/_+-".contains(&b));
    if plain { name } else { "Etc/UTC" }.to_string()
}

/// The desktop an Ubuntu machine starts to: weston (the driver package's own), Ubuntu's GNOME, or
/// KDE Plasma. The driver package's `install.sh` reads the choice from `/etc/guesthouse/desktop`,
/// which the answers write; weston needs no file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Desktop {
    #[default]
    Weston,
    Gnome,
    Plasma,
}

impl Desktop {
    /// The word the app sends and the file holds.
    pub fn parse(word: &str) -> Option<Desktop> {
        match word {
            "weston" => Some(Desktop::Weston),
            "gnome" => Some(Desktop::Gnome),
            "plasma" => Some(Desktop::Plasma),
            _ => None,
        }
    }

    pub fn word(self) -> &'static str {
        match self {
            Desktop::Weston => "weston",
            Desktop::Gnome => "gnome",
            Desktop::Plasma => "plasma",
        }
    }
}

/// The autoinstall answers: no questions, the largest disk, an account named after the Mac's user
/// whose password is set at the end from the answer disc's account file (`ACCOUNT_FILE`), so the
/// first console sign-in uses it, the clock in `time_zone` (the Mac's, `mac_time_zone`), the
/// driver's service from the answer disc, the desktop the driver package is to install, the
/// keyboard's layout (the Mac's, `keyboard_layout::mac_layout`, else `us`) for the console and
/// the sign-in screen, and what is said on the serial port when it ends.
pub fn user_data(
    account: &str,
    hostname: &str,
    time_zone: &str,
    desktop: Desktop,
    keyboard: Option<crate::keyboard_layout::Xkb>,
) -> String {
    user_data_with_ssh(account, hostname, time_zone, desktop, keyboard, false)
}

pub fn user_data_with_ssh(
    account: &str,
    hostname: &str,
    time_zone: &str,
    desktop: Desktop,
    keyboard: Option<crate::keyboard_layout::Xkb>,
    ssh: bool,
) -> String {
    let (layout, variant) = keyboard.map_or(("us", ""), |xkb| (xkb.layout, xkb.variant));
    let mut keyboard = format!("    layout: {}\n", yaml(layout));
    if !variant.is_empty() {
        keyboard.push_str(&format!("    variant: {}\n", yaml(variant)));
    }
    let desktop_lines = match desktop {
        Desktop::Weston => String::new(),
        chosen => format!(
            "    - mkdir -p /target/etc/guesthouse\n    - echo {} > /target/etc/guesthouse/desktop\n",
            chosen.word()
        ),
    };
    format!(
        "#cloud-config
autoinstall:
  version: 1
  locale: C.UTF-8
  keyboard:
{keyboard}  storage:
    layout:
      name: direct
      match:
        size: largest
  identity:
    hostname: {host}
    username: {user}
    # The installer needs a hash here; the real password is set in the late commands, where it
    # needs no hash.
    password: '$6$guesthouse$invalid'
  ssh:
    install-server: {ssh_install}
    allow-pw: {ssh_allow}
  updates: security
  refresh-installer:
    update: false
  drivers:
    install: false
  user-data:
    timezone: {zone}
  shutdown: poweroff
  error-commands:
    - tail -n 100 /var/log/installer/subiquity-server-debug.log > /dev/ttyAMA0 || true
    - echo {failed} > /dev/ttyAMA0
  late-commands:
    - mkdir -p /run/guesthouse-answers
    - mount -o ro LABEL=CIDATA /run/guesthouse-answers
    - install -m 0600 /run/guesthouse-answers/{account_file} /target/root/{account_file}
    - 'curtin in-target --target=/target -- sh -c \"chpasswd < /root/{account_file} && rm -f /root/{account_file}\"'
    - install -D -m 0755 /run/guesthouse-answers/{runner} /target/usr/local/sbin/guesthouse-driver
    - install -D -m 0644 /run/guesthouse-answers/{service} /target/etc/systemd/system/{service}
    - install -D -m 0644 /run/guesthouse-answers/{rules} /target/etc/udev/rules.d/{rules}
    - install -D -m 0755 /run/guesthouse-answers/{share_runner} /target/usr/local/sbin/guesthouse-share
    - install -D -m 0644 /run/guesthouse-answers/{share_service} /target/etc/systemd/system/{share_service}
    - curtin in-target --target=/target -- systemctl enable {share_service}
    - install -D -m 0755 /run/guesthouse-answers/{agent_runner} /target/usr/local/sbin/{agent_runner}
    - install -D -m 0644 /run/guesthouse-answers/{agent_service} /target/etc/systemd/system/{agent_service}
    - curtin in-target --target=/target -- systemctl enable {agent_service}
    - umount /run/guesthouse-answers
{desktop_lines}    - echo {finished} > /dev/ttyAMA0
",
        host = yaml(hostname),
        user = yaml(account),
        zone = yaml(time_zone),
        account_file = ACCOUNT_FILE,
        failed = FAILED,
        finished = FINISHED,
        runner = DRIVER_RUNNER_FILE,
        service = DRIVER_SERVICE_FILE,
        rules = DRIVER_RULES_FILE,
        share_runner = SHARE_RUNNER_FILE,
        share_service = SHARE_SERVICE_FILE,
        agent_runner = AGENT_RUNNER_FILE,
        agent_service = AGENT_SERVICE_FILE,
        ssh_install = if ssh { "true" } else { "false" },
        ssh_allow = if ssh { "true" } else { "false" },
    )
}

/// The seed disc's second file: it names the instance.
pub fn meta_data(machine: &str) -> String {
    format!("instance-id: guesthouse-{}\nlocal-hostname: {}\n", machine, yaml(machine))
}

#[cfg(test)]
mod tests;
