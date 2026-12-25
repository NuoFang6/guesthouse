// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! The graphics card of a VMM in a container. Whoever starts the VMM starts what starts the guest's programs before,
//! which is this test here and otherwise the service.

use std::os::windows::io::{AsHandle, AsRawHandle};

use guesthouse_gpupv::pipe::Kernel;
use guesthouse_gpupv::process::GPU_PROGRAM;
use guesthouse_gpupv::starter::{GPU_STARTER, start};
use guesthouse_gpupv::{ProgramId, Vendor, Which};
use guesthouse_jail::windows::Jailed;
use windows_sys::Win32::Foundation::WAIT_OBJECT_0;
use windows_sys::Win32::System::Threading::WaitForSingleObject;

use super::*;
use crate::devices::gpupv_windows::one_that_starts;

/// What the VMM is told of the starter.
const HANDLES: &str = "GH_VMM_TEST_STARTER_HANDLES";
/// What the VMM's process does.
pub(super) const USES_IT: &str = "handed starter";
pub(super) const LOSES_IT: &str = "handed starter, loses the card";
const WHICH: Which = Which { kernel: Kernel::StandIn, vendor: Vendor::Amd, at: None };

/// The VMM's process.
pub(super) fn child(place: Place) {
    let handles = std::env::var(HANDLES).unwrap();
    gpu_card::uses_the_card_twice(place, |cfg| {
        gpu_card::with_the_stand_in(cfg);
        cfg.gpu_starter_handles = Some(handles.clone());
    });
    // The numbers may be other handles' by now.
    assert!(crate::os::gpu_starter_handles(&handles).is_err());
}

/// The same for a guest that loses the card while its program is at it. Before that, the number that the stand-in gives
/// for the memory of the program's process has come through the starter.
pub(super) fn child_that_loses_the_card(place: Place) {
    let handles = std::env::var(HANDLES).unwrap();
    let with_the_starter = |cfg: &mut MachineConfig| {
        gpu_card::with_the_stand_in(cfg);
        cfg.gpu_starter_handles = Some(handles);
    };
    let programs = [gpu_card_gone::at_it_until_it_is_gone()];
    let ended = boot_in(place, with_the_starter, &programs, |machine, console| {
        let greeted = || String::from_utf8_lossy(&all_of(console)).contains(GREETING.trim_end());
        gpu_card::wait_until(machine, greeted);
        let card = machine.gpu_card.as_ref().unwrap();
        assert_eq!(card.shown(), 2, "the fence and the allocation");
        let counted = || card.counted(ProgramId(0x4000_0100)).filter(|&bytes| bytes > 0);
        gpu_card::wait_until(machine, || counted().is_some());
        println!("The program has {:#x} bytes for the card.", counted().unwrap());
        card.take_away();
        // The guest may be through before all of this is.
        let since = Instant::now();
        while card.shown() > 0 || !card.starter_has_ended() {
            assert!(since.elapsed() < LIMIT, "{} pieces are still shown", card.shown());
            std::thread::sleep(Duration::from_millis(5));
        }
    });
    let (log, ..) = ended.expect("nothing was booted");
    assert!(!log.contains("Kernel panic"), "{log}");
}

struct Started {
    vmm: Jailed,
    starter: OwnedHandle,
    said: File,
}

impl Started {
    fn in_folder(folder: &Path, case: &str) -> Self {
        for name in FILES {
            std::fs::write(folder.join(name), "").unwrap();
        }
        let program = std::env::current_exe().unwrap();
        let arguments = one_that_starts(GPU_STARTER, GPU_PROGRAM);
        let arguments: Vec<&OsStr> = arguments.iter().map(|one| one.as_os_str()).collect();
        let (to_meet, vmms) = start(&program, &arguments, machine()).unwrap().for_vmm().unwrap();
        let (handles, option) = vmms.into_parts();
        let starter = handles[3].try_clone().unwrap();

        let mut jail = Jail::for_machine(machine(), MEMORY).variable(HANDLES, option);
        for file in std::fs::read_dir(folder).unwrap() {
            jail = jail.changes_alone(&file.unwrap().path());
        }
        for name in ["ProgramFiles", "GUESTHOUSE_TEST_KERNEL"] {
            if let Some(value) = std::env::var_os(name) {
                jail = jail.variable(name, value);
            }
        }
        let (said, [out, err]) = for_its_words();
        let standard = Handles { stdin: None, stdout: Some(out.into()), stderr: Some(err.into()) };
        let arguments = for_child(case, folder);
        let arguments = arguments.each_ref().map(OsStr::new);
        let vmm = jail.spawn_with(&program, &arguments, standard, handles).unwrap();
        to_meet.meet(vmm.as_handle(), WHICH).unwrap();
        Self { vmm, starter, said }
    }

    fn words(&self) -> String {
        String::from_utf8_lossy(&all_of(&self.said)).into_owned()
    }

    fn until(&self, what: &str, is_so: impl Fn() -> bool) {
        let since = Instant::now();
        while !is_so() {
            assert!(since.elapsed() < LIMIT, "{what}:\n{}", self.words());
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn end_well(&self) {
        self.until("the VMM goes on", || self.vmm.try_wait().unwrap().is_some());
        let words = self.words();
        assert_eq!(self.vmm.wait().unwrap(), 0, "{words}");
        assert!(words.contains("container=yes"), "{words}");
        self.until("the starter goes on without its VMM", || self.starter_has_ended());
    }

    fn starter_has_ended(&self) -> bool {
        // SAFETY: the handle is open, and no memory is passed.
        unsafe { WaitForSingleObject(self.starter.as_raw_handle(), 0) == WAIT_OBJECT_0 }
    }
}

#[test]
fn a_vmm_in_its_container_has_the_graphics_card_by_a_starter_that_it_was_handed() {
    if !can_run() || kernel().is_none() {
        return;
    }
    in_a_folder(|place| Started::in_folder(place.folder, USES_IT).end_well());
}

/// All of the programs' memory is taken out of the guest, and their processes end.
#[test]
fn a_vmm_in_its_container_takes_the_card_from_its_guest_and_that_goes_on() {
    if !can_run() || kernel().is_none() {
        return;
    }
    in_a_folder(|place| {
        let started = Started::in_folder(place.folder, LOSES_IT);
        started.end_well();
        assert!(started.words().contains("bytes for the card."), "{}", started.words());
    });
}

#[test]
fn a_killed_vmm_leaves_no_starter_behind() {
    if !can_run() || kernel().is_none() {
        return;
    }
    in_a_folder(|place| {
        let started = Started::in_folder(place.folder, USES_IT);
        started.until("the guest doesn't start", || {
            !std::fs::read(place.folder.join("console.log")).unwrap().is_empty()
        });
        assert!(!started.starter_has_ended());
        started.vmm.kill().unwrap();
        started.until("the starter goes on without its VMM", || started.starter_has_ended());
    });
}
