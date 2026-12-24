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
    use guesthouse_tpm::state::{Kind, write_new};
    use guesthouse_tpm::windows::{Started, create_secret, start};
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

    /// Tries to open each process whose number it reads with each of [`RIGHTS`], and says Windows' answers. It stays
    /// until its input is closed.
    pub fn inside() {
        let mut other = [0; 4];
        while io::stdin().read_exact(&mut other).is_ok() {
            try_to_open(u32::from_le_bytes(other));
        }
    }

    fn try_to_open(process: u32) {
        for right in RIGHTS {
            // SAFETY: the call takes no pointers.
            let opened = unsafe { OpenProcess(right, 0, process) };
            let error = if opened.is_null() {
                io::Error::last_os_error().raw_os_error().unwrap()
            } else {
                // SAFETY: it was opened just now, and nothing else has it.
                unsafe { CloseHandle(opened) };
                0
            };
            io::stdout().write_all(&error.to_le_bytes()).unwrap();
        }
        io::stdout().flush().unwrap();
    }

    /// What Windows says to `from` when it tries to open `to`.
    fn answers(from: &Started, to: &Started) -> [u32; RIGHTS.len()] {
        (&from.requests).write_all(&to.process.id().to_le_bytes()).unwrap();
        RIGHTS.map(|_| {
            let mut answer = [0; 4];
            (&from.replies).read_exact(&mut answer).unwrap();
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
            assert_eq!(answers(from, to), [ERROR_ACCESS_DENIED; RIGHTS.len()]);
            // Its own process it may open, so the question is the right one. One of the rights is enough to say so.
            let its_own = answers(from, from);
            let read = RIGHTS.iter().position(|right| *right == PROCESS_VM_READ).unwrap();
            assert_eq!(its_own[read], 0, "{its_own:?}");
        }
        // The jail keeps them apart in one container too, which is no reason to put them in one.
        assert_ne!(one.process.container().unwrap(), copy.process.container().unwrap());
        println!("two TPMs with one id are apart ... ok");

        let other = folder.path().join("something else");
        fs::write(&other, [0; 99]).unwrap();
        let refused = start(Path::new("none"), File::open(&other).unwrap()).unwrap_err();
        assert!(refused.to_string().contains("isn't the state of a TPM"), "{refused}");
        println!("a file that is no state starts nothing ... ok");
    }
}
