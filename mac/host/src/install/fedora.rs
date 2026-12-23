// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Fedora 45 for ARM: Fedora's generic cloud image for aarch64 (cloud-init, Fedora's own kernel),
//! the SHA-256 Fedora publishes in its checksum file, and the answers cloud-init reads at the
//! machine's first start.
//!
//! As with Debian there is no installer. Fedora publishes the generic image only as qcow2, so the
//! make-disk step has QEMU copy it into the machine's raw disk (`convert`), which is then made as
//! large as the person chose; cloud-init grows the root partition (btrfs) at the first start. The
//! answers are Debian's (`debian::cloud_config`) with Fedora's groups, and the setup script
//! (`SETUP`) is Debian's less the kernel: Fedora's own is new enough for our driver. The driver
//! is a package of its own, made on Fedora as RPMs (`driver::LINUX_FEDORA`).

use super::debian;
use super::ubuntu::Desktop;

/// Fedora's folder of the release's cloud images for aarch64. It is the release's and does not
/// change; its checksum file is named for the compose, which the folder's listing gives.
pub const RELEASE_URL: &str =
    "https://dl.fedoraproject.org/pub/fedora/linux/releases/45/Cloud/aarch64/images/";
const SUMS_PREFIX: &str = "Fedora-Cloud-45-";
const SUMS_SUFFIX: &str = "-aarch64-CHECKSUM";
const IMAGE_PREFIX: &str = "Fedora-Cloud-Base-Generic-45-";
const IMAGE_SUFFIX: &str = ".aarch64.qcow2";

pub use debian::SETUP_FILE;

/// What the driver step says when Fedora's package could not be fetched.
pub fn driver_download_failed(reason: &str) -> String {
    format!(
        "The Guesthouse graphics driver for Fedora could not be downloaded: {reason} Try again, or open Fedora without it for now."
    )
}

/// The checksum file's name in the folder's listing (an HTML page): `Fedora-Cloud-45-1.4-aarch64-CHECKSUM`.
pub fn sums_name(listing: &str) -> Result<String, String> {
    listing
        .split(['"', '\'', '>', '<', ' '])
        .find(|word| {
            word.strip_prefix(SUMS_PREFIX).and_then(|rest| rest.strip_suffix(SUMS_SUFFIX)).is_some_and(
                |compose| !compose.is_empty() && compose.bytes().all(|b| b.is_ascii_digit() || b == b'.'),
            )
        })
        .map(str::to_string)
        .ok_or_else(|| "Fedora's folder of cloud images lists no checksum file for aarch64.".into())
}

/// The image to fetch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Image {
    pub name: String,
    pub sha256: String,
    pub url: String,
}

/// The generic qcow2 image in Fedora's checksum file, a line `SHA256 (NAME) = SUM` among others
/// (other images, comments, the signature around them).
/// The text of Fedora's clearsigned checksum file, if Fedora's pinned key for this release signed
/// it. Only what is inside the signature comes back, so a line added around it names no image.
pub fn signed_sums(message: &str) -> Result<String, String> {
    use guesthouse_catalog_core::fedora_x86_64::{FEDORA_SIGNING_FINGERPRINT, FEDORA_SIGNING_KEY};
    guesthouse_update_check::openpgp::verify_clearsigned(
        FEDORA_SIGNING_KEY,
        FEDORA_SIGNING_FINGERPRINT,
        message.as_bytes(),
    )
    .map_err(|_| {
        "Fedora's checksum file is not signed by Fedora's key for this release, so nothing was downloaded. Try again later, or choose an image you downloaded yourself.".to_owned()
    })
}

pub fn pick_image(sums: &str) -> Result<Image, String> {
    for line in sums.lines() {
        let Some(rest) = line.trim().strip_prefix("SHA256 (") else {
            continue;
        };
        let Some((name, sum)) = rest.split_once(") = ") else {
            continue;
        };
        let generic = name
            .strip_prefix(IMAGE_PREFIX)
            .and_then(|rest| rest.strip_suffix(IMAGE_SUFFIX))
            .is_some_and(|compose| compose.bytes().all(|b| b.is_ascii_digit() || b == b'.'));
        if !generic {
            continue;
        }
        let sum = sum.trim();
        if sum.len() != 64 || !sum.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(format!("Fedora's checksum for {name} is not a SHA-256."));
        }
        return Ok(Image {
            name: name.to_string(),
            sha256: sum.to_ascii_lowercase(),
            url: format!("{RELEASE_URL}{name}"),
        });
    }
    Err("Fedora's checksum file has no generic cloud image for aarch64 in it.".into())
}

/// The account's groups on Fedora, which has `wheel` for root's rights and no `sudo`, `dip` or
/// `plugdev`.
const GROUPS: &str = "adm, audio, video, wheel";

/// The answers cloud-init reads: Debian's, with Fedora's groups.
pub fn user_data(
    account: &str,
    hostname: &str,
    time_zone: &str,
    desktop: Desktop,
    keyboard: Option<crate::keyboard_layout::Xkb>,
) -> String {
    debian::cloud_config(GROUPS, account, hostname, time_zone, desktop, keyboard, false)
}

pub fn user_data_with_ssh(
    account: &str,
    hostname: &str,
    time_zone: &str,
    desktop: Desktop,
    keyboard: Option<crate::keyboard_layout::Xkb>,
    ssh: bool,
) -> String {
    debian::cloud_config(GROUPS, account, hostname, time_zone, desktop, keyboard, ssh)
}

pub use debian::meta_data;

/// The script cloud-init runs at the first start, as Debian's does, with what Fedora has instead:
/// the keyboard through `localectl` (which sets the console's as well), and no kernel to add.
/// SELinux gives what it installs the contexts of the folders they go in, and the password goes
/// to `chpasswd` through a pipe, since SELinux lets it read no file of the seed disc.
pub const SETUP: &str = r#"#!/bin/sh
# Guesthouse: Fedora's first start, run by cloud-init from the seed disc.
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
# SELinux keeps chpasswd from reading a file on the seed disc, and chpasswd then sets nothing
# and still succeeds; a pipe it may read, as cloud-init's own chpasswd does. The account then
# has to have a password (a hash), not the lock cloud-init left.
cat "$here/@ACCOUNT_FILE@" | chpasswd || fail password
case $(getent shadow "$account" | cut -d: -f2) in '$'*) ;; *) fail password ;; esac
install -D -m 0755 "$here/@RUNNER@" /usr/local/sbin/guesthouse-driver || fail service
install -D -m 0644 "$here/@SERVICE@" /etc/systemd/system/@SERVICE@ || fail service
install -D -m 0644 "$here/@DRIVER_RULES@" /etc/udev/rules.d/@DRIVER_RULES@ || fail service
install -D -m 0755 "$here/@SHARE_RUNNER@" /usr/local/sbin/guesthouse-share || fail service
install -D -m 0644 "$here/@SHARE_SERVICE@" /etc/systemd/system/@SHARE_SERVICE@ || fail service
install -D -m 0755 "$here/@AGENT_RUNNER@" /usr/local/sbin/@AGENT_RUNNER@ || fail service
install -D -m 0644 "$here/@AGENT_SERVICE@" /etc/systemd/system/@AGENT_SERVICE@ || fail service
restorecon -F /usr/local/sbin/guesthouse-driver /etc/systemd/system/@SERVICE@ /etc/udev/rules.d/@DRIVER_RULES@ \
	/usr/local/sbin/guesthouse-share /etc/systemd/system/@SHARE_SERVICE@ \
	/usr/local/sbin/@AGENT_RUNNER@ /etc/systemd/system/@AGENT_SERVICE@ 2> /dev/null || true
systemctl enable @SHARE_SERVICE@ || fail service
systemctl enable @AGENT_SERVICE@ || fail service
echo "$account" > /etc/guesthouse/desktop-user
case $desktop in gnome | plasma) echo "$desktop" > /etc/guesthouse/desktop ;; esac
localectl set-x11-keymap "$layout" "" "$variant" || echo "setup: localectl did not take $layout $variant"
# Nothing is left for cloud-init to do, and with the seed disc gone it would look for others.
touch /etc/cloud/cloud-init.disabled
echo "setup: done, kernel $(uname -r)"
say @FINISHED@
"#;

/// `SETUP` with the names it refers to filled in.
pub fn setup_script() -> String {
    debian::fill(SETUP)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SUMS: &str = "\
-----BEGIN PGP SIGNED MESSAGE-----
Hash: SHA256

# Fedora-Cloud-Base-AmazonEC2-45-1.4.aarch64.raw.xz: 400000000 bytes
SHA256 (Fedora-Cloud-Base-AmazonEC2-45-1.4.aarch64.raw.xz) = 1111111111111111111111111111111111111111111111111111111111111111
# Fedora-Cloud-Base-Generic-45-1.4.aarch64.qcow2: 596705280 bytes
SHA256 (Fedora-Cloud-Base-Generic-45-1.4.aarch64.qcow2) = 1632ACC8BC14D45B6C9596A0ACC71B070D3748D1ABDCF1A519BE5C983BB0286C
SHA256 (Fedora-Cloud-Base-UEFI-UKI-45-1.4.aarch64.qcow2) = 2222222222222222222222222222222222222222222222222222222222222222
-----BEGIN PGP SIGNATURE-----
";

    #[test]
    fn the_checksum_file_is_found_in_the_folder_s_listing() {
        let listing = r#"<a href="Fedora-Cloud-45-1.4-aarch64-CHECKSUM">Fedora-Cloud-45-1.4-aarch64-CHECKSUM</a>
            <a href="Fedora-Cloud-Base-Generic-45-1.4.aarch64.qcow2">x</a>"#;
        assert_eq!(sums_name(listing).unwrap(), "Fedora-Cloud-45-1.4-aarch64-CHECKSUM");
        assert!(sums_name("<a href=\"Fedora-Cloud-45-x-aarch64-CHECKSUM\">").is_err());
    }

    #[test]
    fn the_image_is_the_generic_qcow2_with_its_published_sha256() {
        let image = pick_image(SUMS).unwrap();
        assert_eq!(image.name, "Fedora-Cloud-Base-Generic-45-1.4.aarch64.qcow2");
        assert_eq!(image.sha256, "1632acc8bc14d45b6c9596a0acc71b070d3748d1abdcf1a519be5c983bb0286c");
        assert_eq!(image.url, format!("{RELEASE_URL}Fedora-Cloud-Base-Generic-45-1.4.aarch64.qcow2"));
        assert!(pick_image("SHA256 (Fedora-Cloud-Base-Generic-45-1.4.aarch64.qcow2) = abc").is_err());
        assert!(pick_image("").unwrap_err().contains("no generic cloud image"));
    }

    #[test]
    fn the_account_gets_fedora_s_groups_and_the_setup_adds_no_kernel() {
        let text = user_data("nick", "fedora", "Europe/Berlin", Desktop::Gnome, None);
        assert!(text.contains("groups: [adm, audio, video, wheel]"));
        assert!(text.contains(&format!("{SETUP_FILE} nick gnome us ;")));
        let script = setup_script();
        assert!(!script.contains('@'), "every name is filled in");
        assert!(script.contains("cat \"$here/guesthouse-account\" | chpasswd || fail password"));
        assert!(script.contains("getent shadow \"$account\""));
        assert!(script.contains("/etc/systemd/system/guesthouse-driver.service || fail service"));
        assert!(script.lines().any(|line| line.starts_with("restorecon ")
            && line.contains("/etc/udev/rules.d/90-guesthouse-driver.rules")));
        assert!(!script.contains("linux-image") && !script.contains("dnf"));
        assert!(script.find("say guesthouse-install-finished").unwrap() > script.find("localectl").unwrap());
    }

    /// Fedora 45's checksum file for the aarch64 cloud images, as fetched on 2026-12-15.
    const PUBLISHED: &str = include_str!("testdata/fedora-45-aarch64-CHECKSUM");

    #[test]
    fn the_checksum_file_counts_only_with_fedoras_own_signature() {
        let signed = signed_sums(PUBLISHED).unwrap();
        let image = pick_image(&signed).unwrap();
        assert!(
            image.name.starts_with("Fedora-Cloud-Base-Generic-45-") && image.name.ends_with(".aarch64.qcow2")
        );
        // One digit of the image's checksum is another.
        let other = if image.sha256.starts_with('0') { "1" } else { "0" };
        let changed = PUBLISHED.replace(&image.sha256, &format!("{other}{}", &image.sha256[1..]));
        assert_ne!(changed, PUBLISHED);
        assert!(signed_sums(&changed).unwrap_err().contains("not signed by Fedora"));
        // A line put before the signed text names no image: only what was signed comes back.
        let planted =
            format!("SHA256 (Fedora-Cloud-Base-Generic-45-9.9.aarch64.qcow2) = {}\n", "0".repeat(64));
        let around = format!("{planted}{PUBLISHED}{planted}");
        match signed_sums(&around) {
            Ok(text) => assert!(!text.contains("45-9.9"), "{text}"),
            Err(why) => assert!(why.contains("not signed"), "{why}"),
        }
        // A list with no signature at all, as the stand-in's is.
        assert!(signed_sums("SHA256 (Fedora-Cloud-Base-Generic-45-1.4.aarch64.qcow2) = abc\n").is_err());
    }
}
