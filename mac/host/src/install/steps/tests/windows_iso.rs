// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
use super::*;
use crate::install::{
    fake::{FakeGuest, FakeNetwork},
    state,
};

#[test]
fn a_retry_after_restart_still_checks_the_approved_bytes_before_boot() {
    let world = World::new("iso-approval");
    let path = world.root.join("mine.iso");
    fs::write(&path, b"mine").unwrap();
    let folder = world.machines.join("m");
    let name = path.to_str().unwrap();
    let mut info =
        InstallInfo::new("m", &Plan::for_guest(Guest::Windows), Source::File { path: name.to_owned() });
    info.windows_express = true;
    info.windows_sha256 = Some(fetch::sha256_of(&path).unwrap());
    state::save(&folder, &info).unwrap();
    let info = state::load(&folder).unwrap();
    let mut control = FakeGuest::quick(Guest::Windows);
    let mut steps = RealSteps {
        setup: world.setup(Guest::Windows, false),
        transport: &mut FakeNetwork,
        control: &mut control,
    };
    let approved = info.windows_sha256.as_deref().unwrap();
    assert!(steps.verify_windows_iso(Step::Fetch, &info, approved, &mut |_| true).unwrap());
    assert!(!steps.verify_windows_iso(Step::Fetch, &info, approved, &mut |_| false).unwrap());
    set_keys(&folder, &[("installer", Some(name))]).unwrap();
    fs::write(&path, b"edit").unwrap();
    for step in [Step::Fetch, Step::InstallSystem] {
        assert!(steps.run(step, &info, &mut |_| true).unwrap_err().message.contains("changed"));
    }
    assert!(control.started.is_empty());
    fs::remove_dir_all(world.root).unwrap();
}
