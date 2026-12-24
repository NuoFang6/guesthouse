//! What a machine keeps for its TPM.

use super::*;
use crate::native_vmm::tpm_state;
use crate::snapshots;
use crate::windows::RealDisks;
use guesthouse_tpm::windows::open_alone;
use std::process::Command;

/// In a folder that everybody may read, where Windows gives every new file the same rights.
#[test]
fn a_snapshot_of_a_tpm_is_as_secret_as_the_tpm() {
    let folder = Folder::new("secret");
    let mut icacls = Command::new("icacls");
    let let_in = icacls.arg(&folder.0).args(["/grant", "*S-1-1-0:(OI)(CI)(R)"]).output().unwrap();
    assert!(let_in.status.success());
    let disk = folder.path("m.vhdx");
    guesthouse_hcs::disk::create_vhdx(&disk, 1 << 30).unwrap();
    tpm::make_state_at(&tpm_state(&disk), Kind::Full);
    let first = fs::read(tpm_state(&disk)).unwrap();
    fs::copy(tpm_state(&disk), folder.path("plain")).unwrap();
    open_alone(&folder.path("plain")).expect_err("Windows' own copy is everybody's to read");

    let id = snapshots::take(&disk, "", 1, &RealDisks).unwrap();
    let kept = tpm_state(&snapshots::chain(&disk).unwrap()[0]);
    fs::remove_file(tpm_state(&disk)).unwrap();
    tpm::make_state_at(&tpm_state(&disk), Kind::Full);
    assert!(fs::read(tpm_state(&disk)).unwrap() != first);
    snapshots::revert(&disk, id, &RealDisks).unwrap();
    for file in [&kept, &tpm_state(&disk)] {
        drop(open_alone(file).unwrap());
        assert!(fs::read(file).unwrap() == first);
    }
    // One that a TPM has open could be written to in the middle of it.
    let open = open_alone(&tpm_state(&disk)).unwrap();
    assert!(snapshots::take(&disk, "", 2, &RealDisks).unwrap_err().contains("in use"));
    drop(open);
    snapshots::take(&disk, "", 3, &RealDisks).unwrap();
}
