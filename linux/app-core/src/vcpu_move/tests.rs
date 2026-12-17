use super::*;
use crate::log::read_log;
use crate::monitor::stand_in::RecordingMonitor;
use crate::processes::stand_in::fake_process;
use crate::testing::{Scratch, scratch_context};
use serde_json::json;
use std::path::PathBuf;
use std::sync::Arc;

/// QEMU's pid, its main thread and one worker, as this PC numbers them.
const QEMU: u32 = 40;
const OWN: [u64; 2] = [40, 41];
/// The first vCPU's thread: this PC numbers it 50, and QEMU, in its jail, 10.
const FIRST_VCPU: u64 = 50;
const FIRST_VCPU_INSIDE: u64 = 10;

/// Sixteen cores of two threads, CPU `n` and `n + 16` being one core, the first eight with the
/// V-Cache, as a Ryzen 9 9950X3D has them.
fn x3d(scratch: &Scratch) -> PathBuf {
    for cpu in 0..32u32 {
        let core = cpu % 16;
        let folder = format!("cpu/cpu{cpu}");
        scratch.write(&format!("{folder}/topology/core_cpus_list"), format!("{core},{}\n", core + 16));
        let size = if core < 8 { "98304K" } else { "32768K" };
        scratch.write(&format!("{folder}/cache/index3/size"), format!("{size}\n"));
    }
    scratch.path("cpu")
}

/// A machine that runs, with this many vCPUs and `-smp` as QEMU was given it.
fn rig(scratch: &Scratch, vcpus: u64, smp: &str) -> (Context, Machine) {
    let mut context = scratch_context(scratch);
    context.cpus = x3d(scratch);
    let machine = Machine::new("w11", "W11", "/d/w11", "/v");
    fs::create_dir_all(machine.folder(&context)).unwrap();
    machine.save(&context).unwrap();
    let qemu = context.paths.qemu.display().to_string();
    let monitor = format!("unix:{}/qmp.sock,server=on", context.run_folder(None).display());
    let disk = format!("file={},format=qcow2", machine.disk);
    fake_process(&context, QEMU, &[&qemu, "-qmp", &monitor, &disk, "-smp", smp], &[], "");
    let tasks = context.processes.join(QEMU.to_string()).join("task");
    let thread = |host: u64, inside: u64, name: &str| {
        let folder = tasks.join(host.to_string());
        fs::create_dir_all(&folder).unwrap();
        let status = format!("Name:\t{name}\nCpus_allowed_list:\t0-31\nNSpid:\t{host}\t{inside}\n");
        fs::write(folder.join("status"), status).unwrap();
    };
    thread(OWN[0], 1, "qemu");
    thread(OWN[1], 2, "worker");
    let mut answer = Vec::new();
    for index in 0..vcpus {
        thread(FIRST_VCPU + index, FIRST_VCPU_INSIDE + index, &format!("CPU {index}/KVM"));
        answer.push(json!({"cpu-index": index, "thread-id": FIRST_VCPU_INSIDE + index}));
    }
    context.monitor = Arc::new(RecordingMonitor::answering(Some(json!({"return": answer}))));
    (context, machine)
}

const WHOLE_CORES: &str = "8,sockets=1,cores=8";

/// Each move asked for, as the thread and the CPUs, with each one done.
fn moves_of(context: &Context, machine: &Machine, target: &Target) -> (Result<String>, Vec<(u64, String)>) {
    let mut asked = Vec::new();
    let said = move_vcpus_with(context, machine, target, &mut |thread, cpus| {
        asked.push((thread, cpus.to_owned()));
        true
    });
    (said, asked)
}

/// The moves of eight vCPUs to these CPUs, and QEMU's own threads to `rest`.
fn expected(vcpus: &[u32], rest: &str) -> Vec<(u64, String)> {
    let vcpus = vcpus.iter().zip(FIRST_VCPU..).map(|(cpu, thread)| (thread, cpu.to_string()));
    vcpus.chain(OWN.iter().map(|thread| (*thread, rest.to_owned()))).collect()
}

#[test]
fn the_v_cache_gives_each_vcpu_a_core_and_qemu_the_other_cores() {
    let scratch = Scratch::new();
    let (context, machine) = rig(&scratch, 8, WHOLE_CORES);
    let (said, asked) = moves_of(&context, &machine, &Target::VCache);
    let said = said.unwrap();
    assert_eq!(asked, expected(&[0, 1, 2, 3, 4, 5, 6, 7], "8-15,24-31"));
    assert_eq!(
        said,
        "each of 8 vCPUs of W11 has a CPU of its own (0-7), one to a core; QEMU's own threads are on 8-15,24-31"
    );
    assert!(read_log(&context).contains(&format!("pin: {said}")));
}

#[test]
fn the_other_cores_are_every_one_without_the_v_cache() {
    let scratch = Scratch::new();
    let (context, machine) = rig(&scratch, 8, WHOLE_CORES);
    let asked = moves_of(&context, &machine, &Target::Other).1;
    assert_eq!(asked, expected(&[8, 9, 10, 11, 12, 13, 14, 15], "0-7,16-23"));
}

#[test]
fn all_puts_an_unpinned_machine_back_on_every_cpu_and_a_pinned_one_on_its_cores() {
    let scratch = Scratch::new();
    let (context, mut machine) = rig(&scratch, 8, WHOLE_CORES);
    let (said, asked) = moves_of(&context, &machine, &Target::All);
    let every: Vec<(u64, String)> =
        (FIRST_VCPU..FIRST_VCPU + 8).chain(OWN).map(|thread| (thread, "0-31".to_owned())).collect();
    assert_eq!(asked, every);
    assert_eq!(said.unwrap(), "the 8 vCPUs of W11 and QEMU's own threads may run on every CPU again (0-31)");

    machine.vcache_pin = true;
    let asked = moves_of(&context, &machine, &Target::All).1;
    assert_eq!(asked, expected(&[0, 1, 2, 3, 4, 5, 6, 7], "8-15,24-31"), "as its start pins it");
}

#[test]
fn a_guest_told_of_two_threads_a_core_keeps_them_in_pairs() {
    let scratch = Scratch::new();
    let (context, machine) = rig(&scratch, 4, "4,sockets=1,cores=2,threads=2");
    let (said, asked) = moves_of(&context, &machine, &Target::VCache);
    // Four cores would have fitted, but the guest thinks vCPUs 0 and 1 share one.
    let vcpus: Vec<(u64, String)> =
        [0, 16, 1, 17].iter().zip(FIRST_VCPU..).map(|(cpu, thread)| (thread, cpu.to_string())).collect();
    assert_eq!(asked[..4], vcpus[..]);
    assert_eq!(asked[4..], [(40, "2-7,18-23".to_owned()), (41, "2-7,18-23".to_owned())]);
    assert!(said.unwrap().contains("(0,16,1,17), two to a core"));
}

#[test]
fn cpus_the_vcpus_dont_fit_on_are_shared_with_qemu_s_own_threads() {
    let scratch = Scratch::new();
    let (context, machine) = rig(&scratch, 8, WHOLE_CORES);
    let (said, asked) = moves_of(&context, &machine, &Target::Cpus(vec![0, 1, 2, 3]));
    let shared: Vec<(u64, String)> =
        (FIRST_VCPU..FIRST_VCPU + 8).chain(OWN).map(|thread| (thread, "0-3".to_owned())).collect();
    assert_eq!(asked, shared);
    assert_eq!(
        said.unwrap(),
        "the 8 vCPUs of W11 and QEMU's own threads share CPUs 0-3, as they don't fit one to a core there"
    );
}

#[test]
fn cores_another_machine_has_are_not_given_out() {
    let scratch = Scratch::new();
    let (context, machine) = rig(&scratch, 8, WHOLE_CORES);
    let taken = BTreeSet::from([0, 1]);
    let found = placement(&context.cpus, &machine, &Target::VCache, 6, false, &taken).unwrap();
    assert_eq!(found.vcpus, [2, 3, 4, 5, 6, 7]);
    let found = placement(&context.cpus, &machine, &Target::VCache, 8, false, &taken).unwrap();
    assert_eq!((found.vcpus.len(), cpu_list(&found.rest)), (0, "0-7,16-23".to_owned()), "two cores short");
}

#[test]
fn a_machine_that_is_off_is_refused_and_nothing_moves() {
    let scratch = Scratch::new();
    let mut context = scratch_context(&scratch);
    context.cpus = x3d(&scratch);
    let machine = Machine::new("w11", "W11", "/d/w11", "/v");
    fs::create_dir_all(machine.folder(&context)).unwrap();
    machine.save(&context).unwrap();
    let (said, asked) = moves_of(&context, &machine, &Target::VCache);
    assert_eq!(said.unwrap_err().0, "W11 is off, so it has no vCPUs to move.");
    assert!(asked.is_empty());
}

#[test]
fn what_cannot_be_done_is_said_and_logged_and_nothing_moves() {
    let scratch = Scratch::new();
    let (mut context, machine) = rig(&scratch, 8, WHOLE_CORES);
    let refused = |context: &Context, target: &Target| {
        let (said, asked) = moves_of(context, &machine, target);
        assert!(asked.is_empty(), "{target:?}");
        said.unwrap_err().0
    };
    assert_eq!(
        refused(&context, &Target::Cpus(vec![7, 40])),
        "The vCPUs of W11 were not moved: this PC has no CPU 40; its CPUs are 0-31."
    );
    assert!(read_log(&context).contains("pin: the vCPUs of W11 were not moved: this PC has no CPU 40"));

    fs::remove_dir_all(context.processes.join("40/task/57")).unwrap();
    assert_eq!(
        refused(&context, &Target::VCache),
        "The vCPUs of W11 were not moved: 7 of 8 vCPU threads were found."
    );

    context.monitor = Arc::new(RecordingMonitor::answering(None));
    assert_eq!(refused(&context, &Target::All), format!("The vCPUs of W11 were not moved: {NO_THREADS}."));

    let plain = Scratch::new();
    for cpu in 0..4 {
        plain.write(&format!("cpu/cpu{cpu}/cache/index3/size"), "32768K\n");
    }
    context.cpus = plain.path("cpu");
    context.monitor =
        Arc::new(RecordingMonitor::answering(Some(json!({"return": [{"cpu-index": 0, "thread-id": 10}]}))));
    for target in [Target::VCache, Target::Other] {
        let said = refused(&context, &target);
        assert_eq!(said, "The vCPUs of W11 were not moved: this PC's CPU has no V-Cache cores.");
    }
}

#[test]
fn a_thread_that_will_not_move_stops_the_move_unless_it_has_ended() {
    let scratch = Scratch::new();
    let (context, machine) = rig(&scratch, 8, WHOLE_CORES);
    let stuck =
        move_vcpus_with(&context, &machine, &Target::VCache, &mut |thread, _| thread != FIRST_VCPU + 3);
    assert_eq!(
        stuck.unwrap_err().0,
        "The vCPUs of W11 were not moved: taskset could not move vCPU 3's thread 53 to CPU 3; \
         the threads moved before it are back where they were."
    );
    // A worker that is gone by the time it is moved.
    fs::remove_dir_all(context.processes.join("40/task/41")).unwrap();
    let ended = move_vcpus_with(&context, &machine, &Target::VCache, &mut |thread, _| thread != 41);
    assert!(ended.is_ok());
    let stuck = move_vcpus_with(&context, &machine, &Target::VCache, &mut |thread, _| thread != 40);
    assert_eq!(
        stuck.unwrap_err().0,
        "The vCPUs of W11 were not moved: taskset could not move QEMU's thread 40 to CPUs 8-15,24-31; \
         the threads moved before it are back where they were."
    );
}

#[test]
fn the_threads_moved_before_a_failure_go_back_where_they_were() {
    let scratch = Scratch::new();
    let (context, machine) = rig(&scratch, 8, WHOLE_CORES);
    let tasks = context.processes.join("40/task");
    let status = fs::read_to_string(tasks.join("51/status")).unwrap();
    fs::write(tasks.join("51/status"), status.replace("0-31", "2-5")).unwrap();
    let mut asked = Vec::new();
    let stuck = move_vcpus_with(&context, &machine, &Target::VCache, &mut |thread, cpus| {
        asked.push((thread, cpus.to_owned()));
        thread != FIRST_VCPU + 3
    });
    assert!(stuck.is_err());
    let back = [(52, "0-31"), (51, "2-5"), (50, "0-31")].map(|(thread, cpus)| (thread, cpus.to_owned()));
    assert_eq!(asked[4..], back, "the last moved first, each to what its status said");
}

#[test]
fn a_move_that_cannot_be_undone_says_the_machine_is_partly_moved() {
    let scratch = Scratch::new();
    let (context, machine) = rig(&scratch, 8, WHOLE_CORES);
    let stuck = move_vcpus_with(&context, &machine, &Target::VCache, &mut |thread, cpus| {
        thread != FIRST_VCPU + 3 && !(thread == FIRST_VCPU + 1 && cpus == "0-31")
    });
    assert_eq!(
        stuck.unwrap_err().0,
        "The vCPUs of W11 are partly moved: taskset could not move vCPU 3's thread 53 to CPU 3, and thread 51, \
         moved before it, could not be put back, so it stays where it was moved. Use move-vcpus with target all to restore placement."
    );
    assert!(read_log(&context).contains("pin: the vCPUs of W11 are partly moved: "));
    assert!(read_log(&context).contains("move-vcpus with target all restores placement"));

    // A thread moved before the failure that has ended since needs nothing.
    let gone = context.processes.join("40/task/51");
    let stuck = move_vcpus_with(&context, &machine, &Target::VCache, &mut |thread, cpus| {
        if thread == FIRST_VCPU + 3 {
            fs::remove_dir_all(&gone).unwrap();
        }
        thread != FIRST_VCPU + 3 && !(thread == FIRST_VCPU + 1 && cpus == "0-31")
    });
    assert!(stuck.unwrap_err().0.contains("are back where they were"));
}

#[test]
fn where_to_is_a_word_or_a_list_of_cpus() {
    assert_eq!(Target::parse("vcache"), Some(Target::VCache));
    assert_eq!(Target::parse("other"), Some(Target::Other));
    assert_eq!(Target::parse("all"), Some(Target::All));
    assert_eq!(Target::parse("0-3,16-17"), Some(Target::Cpus(vec![0, 1, 2, 3, 16, 17])));
    assert_eq!(Target::parse("5,1,5"), Some(Target::Cpus(vec![1, 5])));
    for word in ["", "x", "7-3", "0-", "1,,2", "2,x", "V-Cache", "0-4000000000", "8192", "0-8192"] {
        assert_eq!(Target::parse(word), None, "{word:?}");
    }
    assert_eq!(Target::parse("8191"), Some(Target::Cpus(vec![8191])), "the kernel's last CPU number");
}

#[test]
fn the_shape_is_read_from_qemu_s_smp() {
    let scratch = Scratch::new();
    let context = scratch_context(&scratch);
    for (pid, smp, pairs) in [
        (1, "8,sockets=1,cores=8", false),
        (2, "8,sockets=1,cores=4,threads=2", true),
        (3, "6,threads=1", false),
    ] {
        fake_process(&context, pid, &["qemu", "-name", "x", "-smp", smp], &[], "");
        assert_eq!(told_pairs(&context.processes, pid), pairs, "{smp}");
    }
    assert!(!told_pairs(&context.processes, 9), "a QEMU that is gone");
}
