//! The machine's list of snapshots says what its disks are made on, whatever they say themselves.

use super::*;

/// The disk names a copy of the one it's made on. All that is done to the machine goes by the right one.
#[test]
fn a_disk_that_names_a_copy_is_told_the_right_one_each_time() {
    use crate::windows::{RealDisks, disk_size_gb};
    use guesthouse_hcs::disk::{Kind, VirtualDisk, create_differencing_vhdx, create_vhdx};
    let root = std::env::temp_dir().join(format!("gh-real-names-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    let others = root.join("others");
    let copied = others.join("copied.vhdx");
    let disk = root.join("machine").join("win.vhdx");
    // Has `file`, which is made on `on`, name a copy of that.
    let on_a_copy = |file: &Path, on: &Path| {
        let _ = fs::remove_file(&copied);
        let _ = fs::remove_file(file);
        fs::copy(on, &copied).unwrap();
        create_differencing_vhdx(file, &copied).unwrap();
        assert!(same_path(&parent_of(file), &copied));
        fs::read(&copied).unwrap()
    };
    fn parent_of(file: &Path) -> PathBuf {
        VirtualDisk::open(file, Kind::Vhdx).unwrap().parent().unwrap()
    }
    let unchanged =
        |before: &[u8]| assert!(before == fs::read(&copied).unwrap(), "the other file was written to");
    fs::create_dir_all(&others).unwrap();
    fs::create_dir_all(disk.parent().unwrap()).unwrap();
    create_vhdx(&disk, 1 << 30).unwrap();
    let first = take(&disk, "one", 1, &RealDisks).unwrap();
    let one = snapshot_disk(&disk, first);

    // Its size is asked for, a snapshot is taken, and the machine goes back to that.
    let before = on_a_copy(&disk, &one);
    assert_eq!(disk_size_gb(&disk).unwrap(), 1);
    assert!(same_path(&parent_of(&disk), &one));
    unchanged(&before);
    let before_two = on_a_copy(&disk, &one);
    let second = take(&disk, "two", 2, &RealDisks).unwrap();
    let two = snapshot_disk(&disk, second);
    assert!(same_path(&parent_of(&two), &one));
    unchanged(&before_two);
    let _ = fs::remove_file(&disk);
    let before_three = on_a_copy(&two, &one);
    revert(&disk, second, &RealDisks).unwrap();
    assert!(same_path(&parent_of(&two), &one) && same_path(&parent_of(&disk), &two));
    unchanged(&before_three);

    // Deleting a snapshot merges the machine's disk into it.
    let before_four = on_a_copy(&disk, &two);
    let whole = fs::read(&two).unwrap();
    delete(&disk, second, &RealDisks).unwrap();
    unchanged(&before_four);
    assert!(!two.exists() && same_path(&parent_of(&disk), &one));
    assert!(whole != fs::read(&disk).unwrap(), "it was merged into the right one");

    // Nor does a copy of the machine lead there.
    let copy = root.join("copy");
    let before_five = on_a_copy(&disk, &one);
    copy_all(disk.parent().unwrap(), &copy);
    relocate(&disk, &copy.join("win.vhdx"), &RealDisks).unwrap();
    assert!(same_path(&parent_of(&copy.join("win.vhdx")), &snapshot_disk(&copy.join("win.vhdx"), first)));
    unchanged(&before_five);

    // The disk below all is made on nothing, whatever it says.
    let other = others.join("other.vhdx");
    create_vhdx(&other, 1 << 30).unwrap();
    fs::remove_file(&one).unwrap();
    create_differencing_vhdx(&one, &other).unwrap();
    let (whole, machines) = (fs::read(&other).unwrap(), fs::read(&disk).unwrap());
    fs::remove_dir_all(&copy).unwrap();
    copy_all(disk.parent().unwrap(), &copy);
    for refused in [
        disk_size_gb(&disk).map(drop),
        take(&disk, "three", 3, &RealDisks).map(drop),
        revert(&disk, first, &RealDisks),
        relocate(&disk, &copy.join("win.vhdx"), &RealDisks),
        delete(&disk, first, &RealDisks),
    ] {
        let refused = refused.unwrap_err();
        assert!(refused.contains("made on another disk"), "{refused}");
    }
    assert!(whole == fs::read(&other).unwrap() && machines == fs::read(&disk).unwrap());
    fs::remove_dir_all(&root).unwrap();
}
