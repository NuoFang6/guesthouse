// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Two TPMs whose states have the same id, as a machine and its copy have. Neither may open the other's process, or it
//! could take the handle for the other's state from there. This program is in the place of both.

#[cfg(windows)]
fn main() {
    match std::env::args().nth(1) {
        // The number of the state's handle, which is all that a TPM is told.
        Some(number) if number.parse::<usize>().is_ok() => windows::inside(),
        _ => windows::main(),
    }
}

#[cfg(not(windows))]
fn main() {}

#[cfg(windows)]
mod windows {
    use guesthouse_jail::windows::{Handles, Jail, Jailed};
    use guesthouse_tpm::state::{Kind, write_new};
    use guesthouse_tpm::windows::{Started, create_secret, start};
    use std::ffi::OsStr;
    use std::fs::{self, File};
    use std::io::{self, Read, Write};
    use std::os::windows::fs::OpenOptionsExt;
    use std::path::Path;
    use windows_sys::Win32::Foundation::{CloseHandle, ERROR_ACCESS_DENIED};
    use windows_sys::Win32::System::Threading::{
        OpenProcess, PROCESS_ALL_ACCESS, PROCESS_DUP_HANDLE, PROCESS_QUERY_LIMITED_INFORMATION,
        PROCESS_TERMINATE, PROCESS_VM_READ, PROCESS_VM_WRITE,
    };

    const RIGHTS: [u32; 6] = [
        PROCESS_ALL_ACCESS,
        PROCESS_DUP_HANDLE,
        PROCESS_VM_READ,
        PROCESS_VM_WRITE,
        PROCESS_TERMINATE,
        PROCESS_QUERY_LIMITED_INFORMATION,
    ];

    /// Tries to open the process whose number it reads with each of [`RIGHTS`], and says Windows' answers. Then it
    /// stays until its input is closed.
    pub fn inside() {
        let mut other = [0; 4];
        if io::stdin().read_exact(&mut other).is_err() {
            return;
        }
        for right in RIGHTS {
            // SAFETY: the call takes no pointers.
            let process = unsafe { OpenProcess(right, 0, u32::from_le_bytes(other)) };
            let error = if process.is_null() {
                io::Error::last_os_error().raw_os_error().unwrap()
            } else {
                // SAFETY: it was opened just now, and nothing else has it.
                unsafe { CloseHandle(process) };
                0
            };
            io::stdout().write_all(&error.to_le_bytes()).unwrap();
        }
        io::stdout().flush().unwrap();
        let _ = io::stdin().read(&mut other);
    }

    /// What Windows says to the program behind these pipes when it tries to open `other`.
    fn answers(mut requests: impl Write, mut replies: impl Read, other: &Jailed) -> [u32; RIGHTS.len()] {
        requests.write_all(&other.id().to_le_bytes()).unwrap();
        RIGHTS.map(|_| {
            let mut answer = [0; 4];
            replies.read_exact(&mut answer).unwrap();
            u32::from_le_bytes(answer)
        })
    }

    pub fn main() {
        let us = std::env::current_exe().unwrap();
        let folder = tempfile::tempdir().unwrap();
        let start_with = |name: &str| {
            let path = folder.path().join(name);
            write_new(&create_secret(&path).unwrap(), Kind::Full, &[7; 16], b"").unwrap();
            start(&us, File::options().read(true).write(true).share_mode(0).open(&path).unwrap()).unwrap()
        };
        let (one, copy) = (start_with("one"), start_with("copy"));
        for (from, to) in [(&one, &copy), (&copy, &one)] {
            let Started { requests, replies, .. } = from;
            assert_eq!(answers(requests, replies, &to.process), [ERROR_ACCESS_DENIED; RIGHTS.len()]);
        }
        assert_ne!(one.process.container().unwrap(), copy.process.container().unwrap());
        println!("two TPMs with one id are apart ... ok");

        // In one container Windows lets them, so the question is the right one. An ordinary account's processes give all
        // of these rights there, and an administrator's give fewer. Both let the other read their memory, and so the
        // TPM's keys.
        let (ours, theirs) = (in_one_container(&us), in_one_container(&us));
        let answers = answers(&ours.1, &ours.2, &theirs.0);
        let read = RIGHTS.iter().position(|right| *right == PROCESS_VM_READ).unwrap();
        assert_eq!(answers[read], 0, "{answers:?}");
        println!("in one container they are not ... ok");

        let other = folder.path().join("something else");
        fs::write(&other, [0; 99]).unwrap();
        let refused = start(Path::new("none"), File::open(&other).unwrap()).unwrap_err();
        assert!(refused.to_string().contains("isn't the state of a TPM"), "{refused}");
        println!("a file that is no state starts nothing ... ok");
    }

    fn in_one_container(program: &Path) -> (Jailed, io::PipeWriter, io::PipeReader) {
        let (stdin, requests) = io::pipe().unwrap();
        let (replies, stdout) = io::pipe().unwrap();
        let handles = Handles { stdin: Some(stdin.into()), stdout: Some(stdout.into()), stderr: None };
        let jail = Jail::for_helper("tpm", 7);
        (jail.spawn(program, &[OsStr::new("0")], handles).unwrap(), requests, replies)
    }
}
