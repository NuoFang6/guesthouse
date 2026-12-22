//! The first run's steps, in the words of the Linux app's checks.

use guesthouse_ui::areas::new_machine::{CheckMark, CheckRowVm, DriverStepVm, SetupVm};

fn row(title: &str, said: &str, fix: Option<&str>, mark: CheckMark) -> CheckRowVm {
    CheckRowVm { title: title.to_owned(), said: said.to_owned(), fix: fix.map(str::to_owned), mark }
}

pub fn check() -> SetupVm {
    SetupVm::Check {
        rows: vec![
            row("Kernel", "Linux 7.3.7, with dxgkrnl", None, CheckMark::Ok),
            row("Your Groups", "kvm and render", None, CheckMark::Ok),
            row(
                "Host NVIDIA Driver",
                "No NVIDIA driver is loaded",
                Some("Install the driver your distribution has, restart this PC, then check again."),
                CheckMark::Failed,
            ),
            row(
                "Memory for Frames",
                "udmabuf allows 64 MiB, which holds one 4K frame",
                Some(
                    "Raise it with: echo 'options udmabuf size_limit_mb=1024' | sudo tee \
                     /etc/modprobe.d/udmabuf.conf",
                ),
                CheckMark::Warning,
            ),
        ],
        line: "Fix what has a red mark, then check again.".to_owned(),
        more: Some(
            "Windows with GPU-PV cannot run yet. Fix what has a red mark, then check again. Plain VMs and Ubuntu \
             do not need any of this."
                .to_owned(),
        ),
        more_open: true,
        can_next: false,
    }
}

pub fn driver() -> SetupVm {
    SetupVm::Driver(DriverStepVm {
        line: "Download NVIDIA's Windows driver 617.42, then choose its installer.".to_owned(),
        more: "The guest runs NVIDIA's own driver for Windows, version 617.42. Download that version from NVIDIA, \
               then choose its installer. It does not run here: Guesthouse only copies its driver files to \
               /home/me/.local/share/guesthouse/setup."
            .to_owned(),
        more_open: false,
        file: "/home/me/Downloads/617.42-desktop-win10-win11-64bit-international-dch-whql.exe".to_owned(),
        can_choose: false,
        progress: Some(("Copying the Driver's Files".to_owned(), 0.62)),
        verdict: Some(row(
            "Driver Files Not Copied",
            "The last installer was not NVIDIA's for Windows 10 and 11.",
            None,
            CheckMark::Failed,
        )),
        can_next: false,
    })
}
