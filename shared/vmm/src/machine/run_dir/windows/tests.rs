// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1

use std::process::Command;
use std::sync::Barrier;
use std::thread;

use super::*;
use crate::os::security::access_text_of;
use crate::os::test_link;

/// Make a folder with these entries in its access list beside the user's own.
fn folder(path: &Path, others: &str) {
    let user = own_user().unwrap();
    let access = format!("O:{user}D:P(A;OICI;FA;;;{user}){others}");
    create_folder(path, &Descriptor::from_text(&access).unwrap()).unwrap();
}

#[test]
fn a_new_run_folder_is_the_users_alone() {
    let temp = tempfile::tempdir().unwrap();
    let run = temp.path().join("not").join("there");
    validate_or_create(&run).unwrap();
    let user = own_user().unwrap();
    let wanted = format!("O:{user}D:P(A;OICI;FA;;;{user})(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)");
    assert_eq!(access_text_of(&open_itself(&run).unwrap()).unwrap(), wanted);
    // What is made in it is so too, and it is good for the next run.
    fs::write(run.join("console.log"), "hello").unwrap();
    let file = access_of(&File::open(run.join("console.log")).unwrap()).unwrap();
    let who: Vec<&str> = file.allowed.iter().map(|entry| entry.who.as_str()).collect();
    assert_eq!(who, [&user, SYSTEM, ADMINISTRATORS]);
    validate_or_create(&run).unwrap();
    assert_eq!(fs::read(run.join("console.log")).unwrap(), b"hello");
}

#[test]
fn several_that_make_the_same_folder_at_once_all_get_it() {
    const VMMS: usize = 4;
    let temp = tempfile::tempdir().unwrap();
    for round in 0..100 {
        let run = temp.path().join(format!("not-{round}")).join("there");
        let all = Barrier::new(VMMS);
        thread::scope(|scope| {
            for _ in 0..VMMS {
                scope.spawn(|| {
                    all.wait();
                    validate_or_create(&run).unwrap();
                });
            }
        });
    }
}

#[test]
fn a_folder_that_others_can_change_is_refused() {
    let temp = tempfile::tempdir().unwrap();
    // As Windows makes a user's own folders.
    validate_or_create(temp.path()).unwrap();
    // Everyone, all users, those who signed in, and what a folder hands on only.
    let refused = [
        "(A;OICI;FA;;;WD)",
        "(A;;0x2;;;BU)",
        "(A;;0x40;;;AU)",
        "(A;;WD;;;AU)",
        "(A;;SD;;;BU)",
        "(A;OICIIO;GW;;;BU)",
        "(A;OICIIO;GA;;;WD)",
        "(XA;;FA;;;WD;(1 == 1))",
    ];
    for (index, others) in refused.iter().enumerate() {
        let path = temp.path().join(format!("refused-{index}"));
        folder(&path, others);
        let err = validate_or_create(&path).unwrap_err();
        assert!(err.contains("can be changed by others"), "{others}: {err}");
    }
    let accepted = ["", "(A;OICI;FR;;;BU)", "(A;OICIIO;GA;;;CO)(A;OICI;0x1200a9;;;WD)", "(D;OICI;FA;;;WD)"];
    for (index, others) in accepted.iter().enumerate() {
        let path = temp.path().join(format!("accepted-{index}"));
        folder(&path, others);
        validate_or_create(&path).unwrap();
    }
    // No list at all keeps nobody out.
    let open = temp.path().join("open");
    let access = format!("O:{}D:NO_ACCESS_CONTROL", own_user().unwrap());
    create_folder(&open, &Descriptor::from_text(&access).unwrap()).unwrap();
    assert!(validate_or_create(&open).unwrap_err().contains("can be changed by others"));
}

#[test]
fn a_folder_of_another_user_is_refused() {
    let temp = tempfile::tempdir().unwrap();
    // There is no other user here, so ask for one that isn't us.
    let err = check(&open_itself(temp.path()).unwrap(), "S-1-5-21-1-2-3-1001").unwrap_err();
    assert!(err.contains("belongs to another user"), "{err}");
}

#[test]
fn only_a_folder_itself_is_accepted() {
    let temp = tempfile::tempdir().unwrap();
    let (run, junction, link) =
        (temp.path().join("run"), temp.path().join("junction"), temp.path().join("link"));
    validate_or_create(&run).unwrap();
    let made = Command::new("cmd").args(["/c", "mklink", "/J"]).args([&junction, &run]).output().unwrap();
    assert!(made.status.success(), "{made:?}");
    let err = validate_or_create(&junction).unwrap_err();
    assert!(err.contains("must not be a link or a junction"), "{err}");
    if test_link(&run, &link) {
        let err = validate_or_create(&link).unwrap_err();
        assert!(err.contains("must not be a link or a junction"), "{err}");
    }
    let file = temp.path().join("file");
    fs::write(&file, "").unwrap();
    let err = validate_or_create(&file).unwrap_err();
    assert!(err.contains("is not a directory"), "{err}");
}
