// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Pre-launch validation and host file inventory for `Launch`.

use super::{LINUX, Launch, MAX_SOCKET_PATH, ShareWay, WINDOWS, has_clipboard_port};
use crate::extra_disks::DiskController;
use std::path::{Path, PathBuf};

/// Why a socket cannot live at one of `sockets`, if one is too long for a socket address.
pub fn socket_problem(sockets: &[&Path]) -> Option<String> {
    sockets.iter().find(|socket| socket.as_os_str().len() > MAX_SOCKET_PATH).map(|socket| {
        format!("{} is too long for a socket; give the machine's folder a shorter name", socket.display())
    })
}

impl Launch {
    /// Every file of the Mac this start hands to QEMU for the guest to read, write or run:
    /// disks, discs, firmware and an installer's kernel. A new field that names one belongs here,
    /// since importing a machine checks this list (`carry::import`).
    pub fn host_files(&self) -> Vec<&Path> {
        let mut files = vec![self.disk.as_path(), &self.firmware_code, &self.firmware_vars];
        files.extend(
            [&self.stick, &self.installer, &self.disc, &self.answer_disc, &self.kosm_rom]
                .into_iter()
                .flatten()
                .map(PathBuf::as_path),
        );
        if let Some(boot) = &self.installer_boot {
            files.extend([boot.kernel.as_path(), &boot.initrd]);
        }
        files.extend(self.extra_disks.iter().map(|disk| disk.path.as_path()));
        files
    }

    /// Why this cannot be started as it stands, if it cannot.
    pub fn problem(&self) -> Option<String> {
        let mut sockets = vec![&self.control_socket, &self.input_socket, &self.remote_socket];
        let serial = self.run_dir.join("serial.sock");
        if self.manual_linux {
            sockets.push(&serial);
            if let Some(iso) = &self.installer
                && !iso.is_file()
            {
                return Some(format!(
                    "The installer ISO {} is missing. Restore it or eject it in Storage.",
                    iso.display()
                ));
            }
        }
        if has_clipboard_port(&self.kind) {
            sockets.push(&self.clipboard_socket);
            sockets.push(&self.guest_agent_socket);
            if self.kind == WINDOWS {
                sockets.extend(self.app_windows_socket.iter());
            }
        }
        sockets.extend([&self.host_socket, &self.host_control]);
        if let Some(tpm_socket) = &self.tpm_socket {
            sockets.push(tpm_socket);
        }
        let sockets: Vec<&Path> = sockets.into_iter().map(PathBuf::as_path).collect();
        if let Some(problem) = socket_problem(&sockets) {
            return Some(problem);
        }
        if let Some(share) = &self.shared_folder {
            if !share.path.is_dir() {
                return Some(format!("the shared folder {} is not there", share.path.display()));
            }
            if matches!(share.way, ShareWay::VirtioFs { .. }) && self.kind != LINUX {
                return Some("VirtIO-FS requires a Linux guest.".into());
            }
            if let ShareWay::WebDav { program, key, .. } = &share.way {
                if self.network.mode != crate::network::NetworkMode::Nat {
                    return Some("Windows shared folders require NAT networking.".into());
                }
                if !program.is_file() {
                    return Some(format!("the share helper {} is not there", program.display()));
                }
                if !crate::share::is_valid_key(key) {
                    return Some("the shared folder key is not valid".into());
                }
            }
        }
        if let Some(mac) = self.network.mac.as_deref().filter(|s| !s.is_empty())
            && let Some(problem) = crate::network::mac_problem(mac)
        {
            return Some(problem);
        }
        if self.network.mode == crate::network::NetworkMode::Bridged {
            match self.network.bridge_interface.as_deref().filter(|s| !s.is_empty()) {
                None => return Some("bridged networking needs a host interface".into()),
                Some(iface) => {
                    if let Some(problem) = crate::network::interface_name_problem(iface) {
                        return Some(problem);
                    }
                }
            }
        }
        for (what, file) in [
            ("disk image", &self.disk),
            ("firmware code", &self.firmware_code),
            ("firmware variables", &self.firmware_vars),
        ] {
            if !file.exists() {
                return Some(format!("the {what} {} is not there", file.display()));
            }
        }
        if let Some(path) = &self.disc
            && !path.is_file()
        {
            return Some(format!(
                "ISO not found: {}. Eject it in Storage or choose another.",
                path.display()
            ));
        }
        for (idx, disk) in self.extra_disks.iter().enumerate() {
            if self.kind != LINUX && disk.controller != DiskController::Nvme {
                return Some(format!("Extra disk {} requires a Linux guest for VirtIO block.", idx + 1));
            }
            if !disk.path.is_file() {
                return Some(format!("extra disk {} is not there: {}", idx + 1, disk.path.display()));
            }
        }
        None
    }
}
