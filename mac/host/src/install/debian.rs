// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Debian 13 for ARM: Debian's own cloud image for arm64 (`generic`: Debian's full kernel and
//! cloud-init), the SHA-512 sums Debian publishes beside it, and the answers cloud-init reads at
//! the machine's first start.
//!
//! There is no installer to run. The image is unpacked into the machine's disk, which is then made
//! as large as the person chose; cloud-init grows the root partition at the first start. At that
//! start it makes the account and sets the clock's zone, then runs the setup script from the seed
//! disc (`SETUP`): the password from the account file (so it is in no file cloud-init keeps), the
//! Mac's keyboard for the console, the driver's service (Ubuntu's, `ubuntu::DRIVER_SERVICE` and
//! `ubuntu::DRIVER_RUNNER`, which know nothing of the system), the desktop chosen, and the kernel
//! of trixie-backports: our driver needs Linux 7.0 or later and trixie's own is 6.12. It says
//! `ubuntu::FINISHED` or `ubuntu::FAILED` on the serial port as Ubuntu's installer does, and
//! cloud-init turns the machine off. The driver step's start is the first on the new kernel.
//!
//! The graphics driver is a package of its own (`driver::LINUX_DEBIAN`), made on Debian 13, since
//! its Mesa is built against Debian's libraries.

use super::ubuntu::{Desktop, FAILED, FINISHED};

/// Debian's folder for the newest build of trixie's cloud images, and its checksum list.
pub const RELEASE_URL: &str = "https://cloud.debian.org/images/cloud/trixie/latest/";
pub const SUMS_FILE: &str = "SHA512SUMS";
/// The image: the generic one for arm64, packed. Its one file is `DISK_IN_IMAGE`, 3 GiB raw.
pub const IMAGE_NAME: &str = "debian-13-generic-arm64.tar.xz";
pub const DISK_IN_IMAGE: &str = "disk.raw";

/// The seed disc's files beside `user-data` and `meta-data`: the script cloud-init runs, and the
/// account's name and password as `chpasswd` reads them (`ubuntu::account_file`).
pub const SETUP_FILE: &str = "guesthouse-setup.sh";
pub use super::ubuntu::ACCOUNT_FILE;

/// What the driver step says when Debian's package could not be fetched.
pub fn driver_download_failed(reason: &str) -> String {
    format!(
        "The Guesthouse graphics driver for Debian could not be downloaded: {reason} Try again, or open Debian without it for now."
    )
}

/// The image to fetch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Image {
    pub name: String,
    pub sha512: String,
    pub url: String,
}

/// The image in Debian's checksum list, with the SHA-512 it publishes. A line is `SHA512  NAME`.
pub fn pick_image(sums: &str) -> Result<Image, String> {
    for line in sums.lines() {
        let Some((sum, name)) = line.split_once(' ') else {
            continue;
        };
        if name.trim_start_matches([' ', '*']).trim() != IMAGE_NAME {
            continue;
        }
        if sum.len() != 128 || !sum.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(format!("Debian's checksum for {IMAGE_NAME} is not a SHA-512."));
        }
        return Ok(Image {
            name: IMAGE_NAME.to_string(),
            sha512: sum.to_ascii_lowercase(),
            url: format!("{RELEASE_URL}{IMAGE_NAME}"),
        });
    }
    Err(format!("Debian's list of checksums has no {IMAGE_NAME} in it."))
}

fn yaml(text: &str) -> String {
    format!("'{}'", text.replace('\'', "''"))
}

/// The answers cloud-init reads: the account named after the Mac's user, with no password until
/// the setup script sets it from the account file; no password for ssh; the clock in `time_zone`
/// (the Mac's, `ubuntu::mac_time_zone`); the setup script run from the seed disc with the
/// account, the desktop and the keyboard (the Mac's, else `us`); the machine turned off when it
/// is done, whether it worked or not, so Try Again is a start of its own.
pub fn user_data(
    account: &str,
    hostname: &str,
    time_zone: &str,
    desktop: Desktop,
    keyboard: Option<crate::keyboard_layout::Xkb>,
) -> String {
    cloud_config(GROUPS, account, hostname, time_zone, desktop, keyboard, false)
}

pub fn user_data_with_ssh(
    account: &str,
    hostname: &str,
    time_zone: &str,
    desktop: Desktop,
    keyboard: Option<crate::keyboard_layout::Xkb>,
    ssh: bool,
) -> String {
    cloud_config(GROUPS, account, hostname, time_zone, desktop, keyboard, ssh)
}

/// The account's groups on Debian: its own default user's, which has `sudo` for root's rights.
const GROUPS: &str = "adm, audio, cdrom, dip, plugdev, sudo, video";

/// The answers for a guest set up from a cloud image by `SETUP_FILE` from its seed disc, with the
/// account in `groups` (which must all be there: a group the system lacks makes no account).
pub(super) fn cloud_config(
    groups: &str,
    account: &str,
    hostname: &str,
    time_zone: &str,
    desktop: Desktop,
    keyboard: Option<crate::keyboard_layout::Xkb>,
    ssh: bool,
) -> String {
    let (layout, variant) = keyboard.map_or(("us", ""), |xkb| (xkb.layout, xkb.variant));
    let ssh_runcmd = if ssh {
        "\n  - [sh, -c, 'if command -v systemctl >/dev/null 2>&1; then systemctl enable --now ssh || systemctl enable --now sshd || true; fi']"
    } else {
        ""
    };
    format!(
        "#cloud-config
hostname: {host}
users:
  - name: {yaml_user}
    groups: [{groups}]
    shell: /bin/bash
    lock_passwd: false
ssh_pwauth: {ssh_pwauth}
disable_root: true
timezone: {zone}
runcmd:
  - [sh, -c, 'mkdir -p /run/guesthouse-answers && mount -o ro LABEL=CIDATA /run/guesthouse-answers && sh /run/guesthouse-answers/{setup} {user} {desktop} {layout} {variant}; umount /run/guesthouse-answers']{ssh_runcmd}
power_state:
  mode: poweroff
  delay: now
  condition: true
",
        host = yaml(hostname),
        yaml_user = yaml(account),
        user = account,
        ssh_pwauth = if ssh { "true" } else { "false" },
        zone = yaml(time_zone),
        setup = SETUP_FILE,
        desktop = desktop.word(),
        layout = layout,
        variant = variant,
        ssh_runcmd = ssh_runcmd,
    )
}

/// The seed disc's second file. Each start of the installer makes its answers again with a new
/// `attempt`, so that cloud-init takes them for a new instance and runs the setup script once
/// more after a Try Again.
pub fn meta_data(machine: &str, attempt: u64) -> String {
    format!("instance-id: guesthouse-{machine}-{attempt}\nlocal-hostname: {}\n", yaml(machine))
}

/// The script cloud-init runs at the first start, from the seed disc, as root: `ACCOUNT DESKTOP
/// LAYOUT [VARIANT]`. Its log is `/var/log/guesthouse/setup.log`. It says `FINISHED` or, with
/// the reason on the line before, `FAILED` on the serial port.
pub const SETUP: &str = r#"#!/bin/sh
# Guesthouse: Debian's first start, run by cloud-init from the seed disc.
set -u
here=$(cd "$(dirname "$0")" && pwd)
account=$1 desktop=$2 layout=$3 variant=${4:-}
log=/var/log/guesthouse/setup.log
mkdir -p /var/log/guesthouse /var/lib/guesthouse /etc/guesthouse
exec >> "$log" 2>&1
say() { echo "$*" > /dev/ttyAMA0 2>/dev/null || true; }
fail() {
	echo "setup: failed: $1"
	say "guesthouse: setup failed $1"
	say @FAILED@
	exit 1
}
echo "setup: $(date -u '+%Y-%m-%d %H:%M:%S') for $account, desktop $desktop, keyboard $layout $variant"
chpasswd < "$here/@ACCOUNT_FILE@" || fail password
install -D -m 0755 "$here/@RUNNER@" /usr/local/sbin/guesthouse-driver || fail service
install -D -m 0644 "$here/@SERVICE@" /etc/systemd/system/@SERVICE@ || fail service
install -D -m 0644 "$here/@DRIVER_RULES@" /etc/udev/rules.d/@DRIVER_RULES@ || fail service
install -D -m 0755 "$here/@SHARE_RUNNER@" /usr/local/sbin/guesthouse-share || fail service
install -D -m 0644 "$here/@SHARE_SERVICE@" /etc/systemd/system/@SHARE_SERVICE@ || fail service
systemctl enable @SHARE_SERVICE@ || fail service
install -D -m 0755 "$here/@AGENT_RUNNER@" /usr/local/sbin/@AGENT_RUNNER@ || fail service
install -D -m 0644 "$here/@AGENT_SERVICE@" /etc/systemd/system/@AGENT_SERVICE@ || fail service
systemctl enable @AGENT_SERVICE@ || fail service
echo "$account" > /etc/guesthouse/desktop-user
case $desktop in gnome | plasma) echo "$desktop" > /etc/guesthouse/desktop ;; esac
cat > /etc/default/keyboard <<EOF
XKBMODEL="pc105"
XKBLAYOUT="$layout"
XKBVARIANT="$variant"
XKBOPTIONS=""
BACKSPACE="guess"
EOF
export DEBIAN_FRONTEND=noninteractive
apt="apt-get -q -o DPkg::Lock::Timeout=600"
# The image names trixie-backports already; a system without it gets it.
if ! grep -rqs trixie-backports /etc/apt/sources.list /etc/apt/sources.list.d; then
	printf 'Types: deb\nURIs: http://deb.debian.org/debian\nSuites: trixie-backports\nComponents: main\nSigned-By: /usr/share/keyrings/debian-archive-keyring.gpg\n' \
		> /etc/apt/sources.list.d/guesthouse-backports.sources
fi
tries=0
until $apt update; do
	tries=$((tries + 1))
	[ $tries -ge 18 ] && fail network
	sleep 10
done
$apt -y install -t trixie-backports linux-image-arm64 || fail kernel
# Nothing is left for cloud-init to do, and with the seed disc gone it would look for others.
touch /etc/cloud/cloud-init.disabled
echo "setup: done, kernels $(ls /boot | sed -n 's/^vmlinuz-//p' | tr '\n' ' ')"
say @FINISHED@
"#;

/// `SETUP` with the names it refers to filled in.
pub fn setup_script() -> String {
    fill(SETUP)
}

/// A setup script with the seed disc's names and the serial port's words filled in.
pub(super) fn fill(script: &str) -> String {
    script
        .replace("@FAILED@", FAILED)
        .replace("@FINISHED@", FINISHED)
        .replace("@ACCOUNT_FILE@", ACCOUNT_FILE)
        .replace("@RUNNER@", super::ubuntu::DRIVER_RUNNER_FILE)
        .replace("@SERVICE@", super::ubuntu::DRIVER_SERVICE_FILE)
        .replace("@DRIVER_RULES@", super::ubuntu::DRIVER_RULES_FILE)
        .replace("@SHARE_RUNNER@", super::ubuntu::SHARE_RUNNER_FILE)
        .replace("@SHARE_SERVICE@", super::ubuntu::SHARE_SERVICE_FILE)
        .replace("@AGENT_RUNNER@", super::ubuntu::AGENT_RUNNER_FILE)
        .replace("@AGENT_SERVICE@", super::ubuntu::AGENT_SERVICE_FILE)
}

#[cfg(test)]
mod tests;
