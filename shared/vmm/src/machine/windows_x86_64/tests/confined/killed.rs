// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! A VMM that is ended by force while its guest is busy with Hyper-V's own devices.

use super::*;

/// The case, before the handles of its net helper.
pub(super) const BUSY: &str = "busy on a VMBus, ";
/// How long Windows may take to be done with the process. In fifteen tries it took 0.15 s at most.
const GONE_WITHIN: Duration = Duration::from_secs(10);

/// The VMM's process, whose guest never ends.
pub(super) fn child(place: Place, helper: &str) {
    let mut guest = Guest::new();
    guest.listen();
    let ended = boot_in(place, over_a_helper(helper), &[guest.sends_for_ever()], |_, _| ());
    panic!("the guest ended by itself: {}", ended.unwrap().0);
}

#[test]
fn a_vmm_that_is_killed_in_the_middle_of_traffic_on_a_vmbus_is_gone_at_once() {
    if !can_run() {
        return;
    }
    let (_turn, folder) = (one_at_a_time(), tempfile::tempdir().unwrap());
    // Each a while later than the one before, on the same files, which that one has let go of then.
    for taken in [1, PART, 4 * PART, 16 * PART, 64 * PART] {
        for name in FILES {
            std::fs::write(folder.path().join(name), "").unwrap();
        }
        let console = File::open(folder.path().join("console.log")).unwrap();
        let StartedNetHelper { helper, ports, for_vmm, .. } = a_helper();
        let (handles, numbers) = for_vmm.into_parts();
        let said = tempfile::tempfile().unwrap();
        let both = [said.try_clone().unwrap(), said.try_clone().unwrap()];
        let vmm = in_a_container(machine(), handles, &format!("{BUSY}{numbers}"), folder.path(), both);
        let runs = || {
            let ended = vmm.try_wait().unwrap();
            assert_eq!(ended, None, "{}", String::from_utf8_lossy(&all_of(&said)));
        };
        while !String::from_utf8_lossy(&all_of(&console)).contains(LISTENS.trim_end()) {
            runs();
            std::thread::sleep(Duration::from_millis(20));
        }
        let mut traffic = connect(ports[0].0);
        assert_eq!(io::copy(&mut (&mut traffic).take(taken as u64), &mut io::sink()).unwrap(), taken as u64);
        runs();

        let killed = Instant::now();
        vmm.kill().unwrap();
        while vmm.try_wait().unwrap().is_none() {
            assert!(killed.elapsed() < GONE_WITHIN, "Windows doesn't let go of the VMM");
            std::thread::sleep(Duration::from_millis(1));
        }
        println!("gone {:?} after it was killed, with {taken} bytes taken", killed.elapsed());
        while helper.try_wait().unwrap().is_none() {
            assert!(killed.elapsed() < GONE_WITHIN, "the helper stays without its machine");
            std::thread::sleep(Duration::from_millis(1));
        }
    }
}
