//! An automatic start's size is chosen for that start alone and is what the GPU plan gets.

use super::tests::{machine, plain_task_context};
use super::{Boot, Task, plan_for, start};
use crate::machine::Machine;
use crate::testing::Scratch;
use crate::vm_host::stand_in::RecordingHost;

#[test]
fn automatic_windows_ram_is_per_start_and_reaches_the_gpu_plan() {
    let scratch = Scratch::new();
    let context = plain_task_context(&scratch);
    let vm = Machine { automatic_ram: true, ram_gib: 12, ..machine(&context) };
    let host = RecordingHost::default();
    let mut task = Task::new(&context, &host, "start", vm);
    for (available, expected) in [(14, "8G"), (11, "5G")] {
        std::fs::write(
            &context.meminfo,
            format!("MemTotal: 16777216 kB\nMemAvailable: {} kB\n", available << 20),
        )
        .unwrap();
        // The fixture has no GPU setup. The size is chosen before those checks.
        assert!(start(&mut task).is_err());
        let plan = plan_for(&context, &task.machine_this_run(), Boot::Gpu);
        assert_eq!(plan.ram, expected);
        assert_eq!(task.machine.ram_gib, 12);
    }
}
