// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Folders that are shared with a Linux guest, whose own drivers find them on a Hyper-V socket. What serves them has
//! a thread for each connection here, and is a program of its own outside of tests.

use std::os::windows::process::CommandExt;
use std::process::Command;
use std::sync::Arc;

use guesthouse_folders::windows::serve::serve_here;
use guesthouse_folders::windows::start::open_folder;
use guesthouse_folders::windows::tree::Folder;
use guesthouse_folders::windows::{name_ends, pair};

use super::*;

/// Where a Linux guest looks for them.
const PORT: u32 = 564;
const WRITE: u32 = 1;
const OPEN: u32 = 2;
const CLOSE: u32 = 3;
const SENDFILE: u32 = 40;
const SOCKET: u32 = 41;
const CONNECT: u32 = 42;
const FSYNC: u32 = 74;
const TRUNCATE: u32 = 76;
const RENAME: u32 = 82;
const MKDIR: u32 = 83;
const RMDIR: u32 = 84;
const UNLINK: u32 = 87;
const MOUNT: u32 = 165;
const UNMOUNT: u32 = 166;
const REBOOT: u32 = 169;
/// To write, made if it isn't there and emptied if it is.
const ANEW: u64 = 0o1 | 0o100 | 0o1000;
/// The first that is free after the console's three and the two disks.
const FREE: u64 = 5;

/// A guest that has its two disks as 3 and 4.
fn with_disks() -> Program {
    let mut program = Program::default();
    let (devices, folder) = (program.text("devtmpfs"), program.text("/dev"));
    let (from, to) = (program.text("/dev/vda"), program.text("/dev/nvme0n1"));
    program.call(MOUNT, &[devices, folder, devices, 0, 0]);
    program.call(OPEN, &[from, 0]);
    program.call(OPEN, &[to, 2]);
    program
}

/// Connects, and mounts `share` at `/share`. The mount keeps the connection, so `socket` is free again.
fn mount(program: &mut Program, share: &str, socket: u64) {
    const VSOCK: u64 = 40;
    const STREAM: u64 = 1;
    const HOST: u64 = 2;
    let address = program.space(&[VSOCK | u64::from(PORT) << 32, HOST]);
    let (name, folder, kind) = (program.text(share), program.text(&format!("/{share}")), program.text("9p"));
    let options =
        format!("trans=fd,rfdno={socket},wfdno={socket},version=9p2000.L,msize=65536,aname={share}");
    let options = program.text(&options);
    program.call(MKDIR, &[folder, 0o755]);
    program.call(SOCKET, &[VSOCK, STREAM, 0]);
    program.call(CONNECT, &[socket, address, 16]);
    program.call(MOUNT, &[name, folder, kind, 0, options]);
    program.call(CLOSE, &[socket]);
}

/// Copies one file to another. If the first can't be opened the other is there and empty.
fn copy(program: &mut Program, from: &str, to: &str) {
    let (from, to) = (program.text(from), program.text(to));
    program.call(OPEN, &[to, ANEW, 0o644]);
    program.call(OPEN, &[from, 0]);
    program.call(SENDFILE, &[FREE, FREE + 1, 0, DISK as u64]);
    program.call(CLOSE, &[FREE + 1]);
    program.call(CLOSE, &[FREE]);
}

fn end(mut program: Program, then: u64) -> Vec<u8> {
    let greeting = program.text(GREETING);
    program.call(WRITE, &[1, greeting, GREETING.len() as u64]);
    program.call(REBOOT, &[0xfee1_dead, 672_274_793, then]);
    program.elf()
}

/// Leaves the disk in the first share and does what else one does there, and then what it may not.
fn fill() -> Vec<u8> {
    let mut program = with_disks();
    for share in ["shared", "shared2", "shared3"] {
        mount(&mut program, share, FREE);
    }
    let all = program.text("/shared/disk");
    program.call(OPEN, &[all, ANEW, 0o644]);
    program.call(SENDFILE, &[FREE, 3, 0, DISK as u64]);
    program.call(FSYNC, &[FREE]);
    program.call(CLOSE, &[FREE]);
    copy(&mut program, "/shared2/read me", "/shared/from the second");
    copy(&mut program, "/shared/from the host", "/shared3/from the first");

    let [folder, gone] = ["/shared/folder", "/shared/gone"].map(|path| program.text(path));
    let [old, new] = ["/shared/old", "/shared/folder/new"].map(|path| program.text(path));
    program.call(MKDIR, &[folder, 0o755]);
    program.call(RENAME, &[old, new]);
    program.call(UNLINK, &[gone]);

    // One that is only to be read.
    copy(&mut program, "/shared/from the host", "/shared2/written");
    let [read_me, in_it, moved] =
        ["/shared2/read me", "/shared2/folder", "/shared2/moved"].map(|path| program.text(path));
    program.call(MKDIR, &[moved, 0o755]);
    program.call(RENAME, &[read_me, moved]);
    program.call(TRUNCATE, &[read_me, 0]);
    program.call(UNLINK, &[read_me]);
    program.call(RMDIR, &[in_it]);
    // And a way out of the one that isn't.
    copy(&mut program, "/shared/out/secret", "/shared/stolen");
    copy(&mut program, "/shared/from the host", "/shared/out/written");
    copy(&mut program, "/shared/from the host", "/shared/from the host:hidden");

    // The places of those that are over are free again.
    let third = program.text("/shared3");
    for time in 0..6 {
        program.call(UNMOUNT, &[third, 0]);
        mount(&mut program, "shared3", FREE);
        copy(&mut program, "/shared/from the host", &format!("/shared3/time {time}"));
    }
    end(program, RESTART)
}

/// The next guest, which copies what the last one has left there to the second disk.
fn bring_back() -> Vec<u8> {
    let mut program = with_disks();
    mount(&mut program, "shared", FREE);
    let all = program.text("/shared/disk");
    program.call(OPEN, &[all, 0]);
    program.call(SENDFILE, &[4, FREE, 0, DISK as u64]);
    program.call(FSYNC, &[4]);
    end(program, POWER_OFF)
}

fn names_in(folder: &Path) -> Vec<String> {
    let entries = std::fs::read_dir(folder).unwrap();
    let mut names: Vec<_> = entries.map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
    names.sort();
    names
}

#[test]
fn linux_reads_and_writes_the_folders_that_are_shared_with_it() {
    if !can_run() {
        return;
    }
    let all = tempfile::tempdir().unwrap();
    let [first, second, third, outside] = ["first", "second", "third", "outside"].map(|name| {
        let folder = all.path().join(name);
        std::fs::create_dir(&folder).unwrap();
        folder
    });
    for (folder, name) in [
        (&first, "from the host"),
        (&first, "old"),
        (&first, "gone"),
        (&second, "read me"),
        (&outside, "secret"),
    ] {
        std::fs::write(folder.join(name), format!("this is {name}")).unwrap();
    }
    std::fs::create_dir(second.join("folder")).unwrap();
    let mut link = Command::new("cmd");
    link.raw_arg(format!(r#"/c mklink /J "{}" "{}""#, first.join("out").display(), outside.display()));
    assert!(link.output().unwrap().status.success());

    let folders: Arc<[Folder]> =
        [("shared", &first, false), ("shared2", &second, true), ("shared3", &third, false)]
            .map(|(name, path, read_only)| Folder {
                name: name.into(),
                read_only,
                root: open_folder(path).unwrap(),
            })
            .into();
    let (ours, theirs): (Vec<_>, Vec<_>) = (0..5).map(|_| pair().unwrap()).unzip();
    let serving: Vec<_> = theirs
        .into_iter()
        .map(|ends| {
            let folders = Arc::clone(&folders);
            std::thread::spawn(move || serve_here(ends, &folders))
        })
        .collect();
    let change = |cfg: &mut MachineConfig| {
        plain(HypervMode::On, "")(cfg);
        let (option, handles) = name_ends(ours);
        // The machine takes them by their numbers.
        handles.into_iter().for_each(std::mem::forget);
        (cfg.share_port, cfg.share_handles) = (Some(PORT), Some(option));
    };
    let (log, took, copy) = boot_changed(change, &[fill(), bring_back()], |_, _| ()).unwrap();
    check_copy(&copy, &log);
    println!("{took:?}");

    let is = |folder: &Path, name: &str, text: &str| {
        let found = std::fs::read(folder.join(name));
        assert_eq!(
            found.map(|found| String::from_utf8_lossy(&found).into_owned()).ok().as_deref(),
            Some(text),
            "{name}\n{log}"
        );
    };
    assert!(std::fs::read(first.join("disk")).unwrap() == disk_contents(), "{log}");
    is(&first, "from the second", "this is read me");
    is(&third, "from the first", "this is from the host");
    is(&first, r"folder\new", "this is old");
    let there = ["disk", "folder", "from the host", "from the second", "out", "stolen"];
    assert_eq!(names_in(&first), there, "{log}");
    is(&first, "stolen", "");
    is(&first, "from the host", "this is from the host");
    assert_eq!(names_in(&second), ["folder", "read me"], "{log}");
    is(&second, "read me", "this is read me");
    assert_eq!(names_in(&outside), ["secret"], "{log}");
    for time in 0..6 {
        is(&third, &format!("time {time}"), "this is from the host");
    }
    // With the machine its connections are over, and so is what served them.
    for thread in serving {
        let _ = thread.join().unwrap();
    }
}
