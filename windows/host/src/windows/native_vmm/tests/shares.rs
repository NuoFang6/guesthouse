//! Shared folders, by the real programs: the VMM in its container and what serves the folders in its own jail.

use super::*;
use crate::native_vmm::share_port;
use crate::settings::Share;
use guest::{DATA_AT, calls, program};
use guesthouse_folders::windows::start::open_folder;
use std::any::Any;
use std::fs::File;

const TEXT: &str = "guesthouse: from this PC\n";
const ANSWER: &str = "guesthouse: from the guest";

/// Mounts both shares as a Linux guest does, says what is in a file of each, and writes one to each.
fn uses_both() -> Vec<u8> {
    let [read, write, open, socket, connect] = [0, 1, 2, 41, 42];
    let [sync, mkdir, mount, reboot] = [74, 83, 165, 169];
    const POWER_OFF: u64 = 0x4321_fedc;
    let [vsock, stream, host] = [40u64, 1, 2];
    // For writing, and made if it isn't there.
    const NEW: u64 = 0o101;
    let mut data = Vec::new();
    let mut put = |bytes: &[u8]| {
        data.resize(data.len().next_multiple_of(8), 0);
        let at = DATA_AT + data.len() as u64;
        data.extend(bytes);
        data.push(0);
        at
    };
    let port = u64::from(share_port(Guest::Linux));
    let address = put(&[(vsock | port << 32).to_le_bytes(), host.to_le_bytes()].concat());
    let (kind, room, answer) = (put(b"9p"), put(TEXT.as_bytes()), put(ANSWER.as_bytes()));
    let mut code = Vec::new();
    // 0 to 2 are the console, and each share takes three more.
    for (share, first) in [("shared", 3), ("shared2", 6)] {
        let folder = put(format!("/{share}").as_bytes());
        let options =
            format!("trans=fd,rfdno={first},wfdno={first},version=9p2000.L,msize=65536,aname={share}");
        let options = put(options.as_bytes());
        let (there, new) =
            (put(format!("/{share}/there").as_bytes()), put(format!("/{share}/new").as_bytes()));
        code.extend(calls(&[
            (mkdir, &[folder, 0o755]),
            (socket, &[vsock, stream, 0]),
            (connect, &[first, address, 16]),
            (mount, &[folder, folder, kind, 0, options]),
            (open, &[there, 0]),
            (read, &[first + 1, room, TEXT.len() as u64]),
            (write, &[1, room, TEXT.len() as u64]),
            // Of no use in the second.
            (open, &[new, NEW, 0o644]),
            (write, &[first + 2, answer, ANSWER.len() as u64]),
            (sync, &[first + 2]),
        ]));
    }
    code.extend(calls(&[(reboot, &[0xfee1_dead, 672_274_793, POWER_OFF])]));
    program(&code, &data)
}

/// Both of them, the second only to be read, and as the one who runs this holds them.
fn two(folder: &Folder) -> (Vec<Share>, HeldShares) {
    let shares: Vec<_> = [("one", false), ("two", true)]
        .into_iter()
        .enumerate()
        .map(|(slot, (name, read_only))| Share { folder: folder.path(name), read_only, slot })
        .collect();
    for share in &shares {
        fs::create_dir(&share.folder).unwrap();
        fs::write(share.folder.join("there"), TEXT).unwrap();
    }
    let held = hold(&shares);
    (shares, held)
}

/// As the service holds them for the user who starts the machine.
pub fn hold(shares: &[Share]) -> HeldShares {
    let open =
        |share: &Share| -> Box<dyn Any + Send> { Box::new(File::from(open_folder(&share.folder).unwrap())) };
    HeldShares { folders: shares.iter().map(open).collect(), user: None }
}

#[test]
fn a_guest_of_the_real_vmm_uses_the_folders_that_its_machine_shares() {
    if built(FOLDERS).is_none() {
        skipped("guesthouse-folders isn't built");
        return;
    }
    let folder = Folder::new("shares");
    let (shares, held) = two(&folder);
    let settings = BootSettings { shares, ..real_settings(&folder) };
    let Some(ready) = real_holding(&folder, uses_both(), settings, &held, None, None) else { return };
    let watched = Watched::default();
    run_for_a_while(&watched, &ready, || ());
    let said = watched.log();
    let texts = said.iter().filter(|event| **event == Event::Guest(TEXT.trim_end().into())).count();
    assert_eq!(texts, 2, "{said:?}");
    assert_eq!(fs::read_to_string(folder.path(r"one\new")).ok().as_deref(), Some(ANSWER), "{said:?}");
    assert!(!folder.path(r"two\new").exists());
    assert!(!said.iter().any(|event| matches!(event, Event::Problem(_))), "{said:?}");
    // Nobody has them any more once these are gone, the folders' server least of all.
    drop((ready, held));
    until("a folder is still held", || fs::rename(folder.path("one"), folder.path("moved")).is_ok());
}

/// The machine starts without it, and the others keep their names.
#[test]
fn a_folder_that_nobody_holds_is_not_shared() {
    let folder = Folder::new("not-held");
    let (shares, mut held) = two(&folder);
    let settings = BootSettings { shares: shares.clone(), ..real_settings(&folder) };
    let of = |held: &HeldShares| Shares::of(&settings, held, &folder.path("none.exe"), Guest::Linux);
    let names = |shares: &Shares| shares.list().iter().map(Share::name).collect::<Vec<_>>();
    let (all, told) = of(&held);
    assert_eq!((names(all.as_ref().unwrap()), told), (vec!["shared".to_owned(), "shared2".into()], vec![]));
    assert!(all.unwrap().has_program().unwrap_err().contains("none.exe"));
    held.folders[0] = Box::new(());
    let (one, told) = of(&held);
    assert_eq!(names(&one.unwrap()), ["shared2"]);
    let [Event::Problem(told)] = &told[..] else { panic!("{told:?}") };
    assert!(told.contains(&shares[0].folder.display().to_string()), "{told}");
    let (none, told) = of(&HeldShares::default());
    assert!(none.is_none() && told.len() == 2, "{told:?}");
}
