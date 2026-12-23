// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
use super::*;

fn sums() -> String {
    format!(
        "{}  debian-13-generic-arm64.json\n{}  debian-13-generic-arm64.qcow2\n{}  debian-13-generic-arm64.tar.xz\n{}  debian-13-genericcloud-arm64.tar.xz\n",
        "1".repeat(128),
        "2".repeat(128),
        "3".repeat(128),
        "4".repeat(128)
    )
}

#[test]
fn the_image_is_the_packed_generic_one_for_arm64_with_its_published_sha512() {
    let image = pick_image(&sums()).unwrap();
    assert_eq!(image.name, "debian-13-generic-arm64.tar.xz");
    assert_eq!(image.sha512, "3".repeat(128));
    assert_eq!(
        image.url,
        "https://cloud.debian.org/images/cloud/trixie/latest/debian-13-generic-arm64.tar.xz"
    );
}

#[test]
fn a_list_without_the_image_or_with_a_short_checksum_is_said_not_guessed() {
    assert!(pick_image("").unwrap_err().contains("no debian-13-generic-arm64.tar.xz"));
    let short = format!("{}  debian-13-generic-arm64.tar.xz", "a".repeat(64));
    assert!(pick_image(&short).unwrap_err().contains("not a SHA-512"));
    // Only the name itself counts, not one that ends the same.
    let cloud = format!("{}  debian-13-genericcloud-arm64.tar.xz", "a".repeat(128));
    assert!(pick_image(&cloud).is_err());
}

#[test]
fn the_answers_make_the_account_and_run_the_setup_from_the_seed_and_turn_the_machine_off() {
    use crate::keyboard_layout::Xkb;
    let text = user_data(
        "nick",
        "debian",
        "Europe/Berlin",
        Desktop::Plasma,
        Some(Xkb { layout: "ch", variant: "fr" }),
    );
    assert!(text.starts_with("#cloud-config\n"));
    assert!(text.contains("  - name: 'nick'\n"));
    assert!(text.contains("timezone: 'Europe/Berlin'"));
    assert!(text.contains("ssh_pwauth: false"));
    assert!(text.contains(&format!("sh /run/guesthouse-answers/{SETUP_FILE} nick plasma ch fr;")));
    assert!(text.contains("power_state:\n  mode: poweroff\n  delay: now\n  condition: true\n"));
    // No password in what cloud-init keeps: it is set from the account file by the setup.
    for word in ["plain_text_passwd", "hashed_passwd", "chpasswd", "password"] {
        assert!(!text.contains(word), "{word} in the answers");
    }
    let plain = user_data("nick", "debian", "Etc/UTC", Desktop::Weston, None);
    assert!(plain.contains(&format!("{SETUP_FILE} nick weston us ;")));
}

#[test]
fn each_start_of_the_answers_is_a_new_instance_for_cloud_init() {
    assert_eq!(meta_data("debian", 7), "instance-id: guesthouse-debian-7\nlocal-hostname: 'debian'\n");
    assert_ne!(meta_data("debian", 7), meta_data("debian", 8));
}

#[test]
fn the_setup_sets_the_password_the_service_and_the_backports_kernel_then_says_finished() {
    let script = setup_script();
    assert!(!script.contains('@'), "every name is filled in");
    assert!(script.contains(&format!("chpasswd < \"$here/{ACCOUNT_FILE}\"")));
    assert!(script.contains("/etc/systemd/system/guesthouse-driver.service || fail service"));
    assert!(script.contains("/etc/udev/rules.d/90-guesthouse-driver.rules || fail service"));
    assert!(script.contains("install -t trixie-backports linux-image-arm64"));
    assert!(script.contains("echo \"$account\" > /etc/guesthouse/desktop-user"));
    assert!(script.contains("/etc/cloud/cloud-init.disabled"));
    let finished = script.find(&format!("say {FINISHED}")).unwrap();
    assert!(script.find("linux-image-arm64").unwrap() < finished);
    assert!(script.contains(&format!("say {FAILED}")));
}

#[test]
fn the_driver_step_names_debian_when_the_download_failed() {
    let text = driver_download_failed("The site did not answer.");
    assert!(text.contains("for Debian could not be downloaded: The site did not answer."));
    assert!(text.contains("open Debian without it"));
}

#[test]
fn ssh_is_enabled_only_when_requested() {
    let off = user_data_with_ssh("nick", "debian", "Etc/UTC", Desktop::Weston, None, false);
    assert!(off.contains("ssh_pwauth: false"));
    assert!(!off.contains("systemctl enable --now ssh"));
    let on = user_data_with_ssh("nick", "debian", "Etc/UTC", Desktop::Weston, None, true);
    assert!(on.contains("ssh_pwauth: true"));
    assert!(on.contains("systemctl enable --now ssh"));
}
