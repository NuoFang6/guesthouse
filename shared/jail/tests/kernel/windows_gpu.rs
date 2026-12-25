//! The jails of the programs that use the graphics card for those of a guest, and of the one that starts them.

use super::windows::{WITH_WIN32K, try_jail};
use super::windows_apart::{TRIES, WAITS, line, open_process, start};
use guesthouse_jail::windows::{Handles, Jail, Jailed, applied};
use std::ffi::OsStr;
use std::io::{self, Write};
use std::os::windows::io::{AsHandle, AsRawHandle, OwnedHandle};
use std::ptr::null_mut;
use windows_sys::Win32::Foundation::{ERROR_NOT_ENOUGH_QUOTA, WAIT_OBJECT_0};
use windows_sys::Win32::System::JobObjects::{
    JOBOBJECT_BASIC_UI_RESTRICTIONS, JobObjectBasicUIRestrictions, QueryInformationJobObject,
};
use windows_sys::Win32::System::Threading::{PROCESS_SYNCHRONIZE, WaitForSingleObject};

/// The first argument of a starter: it starts the program that has the number in the second, with the rest.
pub const STARTS: &str = "--starts-for-the-card";
/// Of a starter that starts as many as it can.
pub const FILLS: &str = "--starts-until-there-is-no-room";
/// Of a program that looks at its job.
pub const LOOKS: &str = "--looks-at-its-job";
const MOST: u32 = 3;
/// All of a job's limits for a desktop, as in Windows' SDK.
const ALL_LIMITS: u32 = 0x1FF;

pub fn main() {
    let machine = u128::from(std::process::id()) << 64;
    let starter = |most| Jail::for_gpu_starter(machine, most);
    try_jail(&starter(1), &[STARTS, "1"], "windows jail with a graphics card", WITH_WIN32K);

    let (looking, _input, output) = start(&starter(1), &[STARTS, "1", LOOKS]);
    let said = io::read_to_string(output).unwrap();
    assert_eq!(looking.wait().unwrap(), 0, "the one that looks said:\n{said}");

    // Neither another program of the same machine nor the starter is within reach.
    let (waiting, input, mut output) = start(&starter(1), &[STARTS, "1", WAITS]);
    let numbers = line(&mut output);
    let its_starter = waiting.id().to_string();
    for numbers in [numbers.split_whitespace().collect(), vec![its_starter.as_str()]] {
        let arguments = [&[STARTS, "2", TRIES][..], &numbers].concat();
        let (trying, _input, output) = start(&starter(1), &arguments);
        let said = io::read_to_string(output).unwrap();
        assert_eq!(trying.wait().unwrap(), 0, "the one that tries said:\n{said}");
        assert!(said.contains("tried all"), "the one that tries said:\n{said}");
    }
    drop(input);
    assert_eq!(waiting.wait().unwrap(), 0);
    println!("windows jail for two programs with a graphics card ... ok");

    // There's room for so many. All of them end with the starter, and with whoever started that.
    for only_the_starter in [true, false] {
        let (filling, _input, mut output) = start(&starter(MOST), &[FILLS]);
        let said = line(&mut output);
        let numbers: Vec<u32> = said.split_whitespace().map(|number| number.parse().expect(&said)).collect();
        assert_eq!(numbers.len(), MOST as usize);
        let programs = numbers.iter().map(|&number| open_process(number, PROCESS_SYNCHRONIZE).unwrap());
        let programs: Vec<_> = programs.collect();
        let end = |limit| {
            // SAFETY: each handle is open.
            let ends = |one: &OwnedHandle| unsafe { WaitForSingleObject(one.as_raw_handle(), limit) };
            programs.iter().filter(|one| ends(one) == WAIT_OBJECT_0).count()
        };
        assert_eq!(end(0), 0);
        let _its_job = if only_the_starter {
            filling.kill().unwrap();
            Some(filling)
        } else {
            drop(filling);
            None
        };
        assert_eq!(end(10_000), programs.len(), "by the end of the starter alone: {only_the_starter}");
    }
    println!("windows jail for as many programs as there is room for ... ok");
}

pub fn inside(arguments: &[String]) {
    match arguments[0].as_str() {
        STARTS => {
            let own = |handle: io::Result<_>| Some(handle.unwrap());
            let handles = Handles {
                stdin: own(io::stdin().as_handle().try_clone_to_owned()),
                stdout: own(io::stdout().as_handle().try_clone_to_owned()),
                stderr: own(io::stderr().as_handle().try_clone_to_owned()),
            };
            let program = program(arguments[1].parse().unwrap(), &arguments[2..], handles).unwrap();
            std::process::exit(program.wait().unwrap() as i32);
        }
        FILLS => fill(),
        _ => look(),
    }
}

/// Starts a program from in the starter's jail.
fn program(number: u32, arguments: &[String], handles: Handles) -> io::Result<Jailed> {
    let arguments: Vec<&OsStr> = arguments.iter().map(OsStr::new).collect();
    Jail::for_gpu_program(number).spawn(&std::env::current_exe().unwrap(), &arguments, handles)
}

fn fill() {
    let got = applied();
    assert!(got.contained() && got.no_dynamic_code && !got.no_child_processes, "{got:?}");
    let wait = || {
        let (input, keep) = io::pipe().unwrap();
        // Its output is a pipe that nobody reads.
        let (_, output) = io::pipe().unwrap();
        (Handles { stdin: Some(input.into()), stdout: Some(output.into()), stderr: None }, keep)
    };
    let mut programs = Vec::new();
    for number in 0..MOST {
        let (handles, keep) = wait();
        programs.push((program(number, &[super::windows_apart::STAYS.to_owned()], handles).unwrap(), keep));
    }
    let refused = program(MOST, &[super::windows_apart::STAYS.to_owned()], wait().0).unwrap_err();
    assert_eq!(refused.raw_os_error(), Some(ERROR_NOT_ENOUGH_QUOTA as i32), "{refused}");
    let numbers: Vec<String> = programs.iter().map(|(program, _)| program.id().to_string()).collect();
    println!("{}", numbers.join(" "));
    io::stdout().flush().unwrap();
    programs[0].0.wait().unwrap();
}

/// The limits of its own job, which is in the starter's.
fn look() {
    let mut limits = JOBOBJECT_BASIC_UI_RESTRICTIONS::default();
    let size = size_of_val(&limits) as u32;
    // SAFETY: with no handle it's about this process' own job, and the block is of the type that the class names.
    let read = unsafe {
        let to = (&raw mut limits).cast();
        QueryInformationJobObject(null_mut(), JobObjectBasicUIRestrictions, to, size, null_mut())
    };
    assert_ne!(read, 0, "{}", io::Error::last_os_error());
    assert_eq!(limits.UIRestrictionsClass, ALL_LIMITS);
}
