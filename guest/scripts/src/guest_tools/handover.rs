//! A guest from before, brought to the program a start sends: its service hands over to the new copy,
//! or its `gpupv-agent` task to the service, and the script that was the agent goes once nothing can
//! fall back to it.

use super::*;

const SCRIPT_AGENT: &str = "agent.ps1";

fn has_script(said: &Said, step: usize) -> bool {
    told(said, step, "file").contains(&SCRIPT_AGENT)
}

/// 0.20.0 to 0.22.0 kept agent.ps1 beside the program, for a service whose program doesn't run. It stays
/// while that service can still be the one that runs, and goes at the first start after.
#[test]
fn a_guest_of_0_22_0_loses_the_script_once_its_service_is_the_new_one() {
    if shell().is_none() {
        return;
    }
    let tools = Tools::of_0_22("program 0");
    let steps = [Step::Start(&FIRST), Step::HandOver, Step::Start(&FIRST), Step::Start(&FIRST)];
    let said = tools.story(&Guest { service: true, ..Guest::default() }, &steps);
    let copy = &made(&tools, "guesthouse-agent")[0];

    assert!(told(&said, 0, "answer")[0].starts_with("handing over (agent "), "{said}");
    assert!(has_script(&said, 0), "{said}");
    let before = "GuesthouseAgent guesthouse-agent-000000000000.exe Automatic Running";
    assert_eq!(told(&said, 0, "service"), [before], "{said}");

    assert!(told(&said, 1, "answer")[0].ends_with(" handed over"), "{said}");
    assert!(has_script(&said, 1), "{said}");
    let now = format!("GuesthouseAgent {copy} Automatic Running");
    assert_eq!(told(&said, 1, "service"), [now.as_str()], "{said}");
    assert!(!told(&said, 1, "file").contains(&"guesthouse-agent-000000000000.exe"), "{said}");
    // After a power cut the service has the program the disk says, so where the hand-over has Windows
    // write that out, it is the new one, and the one before is still there.
    for line in told(&said, 1, "did").into_iter().filter(|line| line.contains(" on the disk beside ")) {
        assert!(line.starts_with(copy.as_str()), "{said}");
        assert!(line.contains("guesthouse-agent-000000000000.exe"), "{said}");
    }

    let third = told(&said, 2, "answer")[0];
    assert!(third.starts_with("tools current; took away agent.ps1; the session helper is new"), "{said}");
    assert!(!has_script(&said, 2), "{said}");
    assert_eq!(told(&said, 2, "service"), [now.as_str()], "{said}");

    assert!(told(&said, 3, "answer")[0].starts_with("tools current (agent "), "{said}");
}

/// The service that a failed hand-over goes back to still has its script to fall back to.
#[test]
fn a_program_that_does_not_run_leaves_the_guest_as_it_was() {
    if shell().is_none() {
        return;
    }
    let tools = Tools::of_0_22("program 0");
    let mut broken = FIRST;
    broken[0].1 = "a broken program";
    let steps = [
        Step::Start(&broken),
        Step::HandOver,
        Step::Start(&broken),
        Step::HandOver,
        Step::Start(&FIRST),
        Step::HandOver,
    ];
    let said = tools.story(&Guest { service: true, ..Guest::default() }, &steps);
    let before = "GuesthouseAgent guesthouse-agent-000000000000.exe Automatic Running";
    for step in 0..4 {
        assert_eq!(told(&said, step, "service"), [before], "step {step}: {said}");
        assert!(has_script(&said, step), "step {step}: {said}");
    }
    for step in [1, 3] {
        let why =
            "FAILED: the new program's agent did not listen within 1 s; the service runs the program it had";
        assert!(told(&said, step, "answer")[0].ends_with(why), "step {step}: {said}");
    }
    assert!(told(&said, 5, "answer")[0].ends_with(" handed over"), "a good one is taken after all: {said}");
}

/// A guest from before the service runs the script from a task, which nothing sends it anew.
#[test]
fn a_task_s_script_is_the_agent_until_the_service_is() {
    if shell().is_none() {
        return;
    }
    let tools = Tools::new();
    fs::create_dir_all(tools.program()).unwrap();
    fs::write(tools.program().join(SCRIPT_AGENT), "the agent as a script").unwrap();
    let guest = Guest {
        task: Some(("powershell.exe", r#"-NoProfile -ExecutionPolicy Bypass -File "PROGRAM/agent.ps1""#)),
        ..Guest::default()
    };
    let mut broken = FIRST;
    broken[0].1 = "a broken program";
    let steps =
        [Step::Start(&broken), Step::HandOver, Step::Start(&FIRST), Step::HandOver, Step::Start(&FIRST)];
    let said = tools.story(&guest, &steps);
    assert!(told(&said, 0, "answer")[0].starts_with("handing over (agent "), "{said}");
    assert!(has_script(&said, 0), "{said}");

    // One that fails goes back to it, by a task that gives way once the service starts with Windows.
    assert!(told(&said, 1, "answer")[0].ends_with("; the task runs the agent"), "{said}");
    let task = told(&said, 1, "task");
    assert!(task[0].contains("StartType -eq 'Automatic') { exit }; & '"), "{said}");
    assert!(task[0].ends_with("/agent.ps1'\""), "{said}");
    assert!(told(&said, 1, "runs").iter().any(|line| line.contains("agent.ps1")), "{said}");
    assert!(has_script(&said, 1), "{said}");

    assert!(told(&said, 3, "answer")[0].ends_with(" handed over"), "{said}");
    assert!(told(&said, 3, "task").is_empty(), "{said}");
    assert!(!told(&said, 3, "runs").iter().any(|line| line.contains("agent.ps1")), "{said}");
    let copy = &made(&tools, "guesthouse-agent")[0];
    assert_eq!(told(&said, 3, "service"), [format!("GuesthouseAgent {copy} Automatic Running")], "{said}");

    assert!(told(&said, 4, "answer")[0].contains("took away agent.ps1"), "{said}");
    assert!(!has_script(&said, 4), "{said}");
}

/// setup.ps1 makes a task that runs the program itself where Guesthouse Tools' setup failed.
#[test]
fn a_task_that_runs_the_program_hands_over_too() {
    if shell().is_none() {
        return;
    }
    let setup = fs::read_to_string(guest_script("setup.ps1")).unwrap();
    assert!(setup.contains("New-ScheduledTaskAction -Execute $agent -Argument 'agent'"));
    let guest = Guest { task: Some(("PROGRAM\\guesthouse-guest.exe", "agent")), ..Guest::default() };
    for (program, handed) in [("program 1", true), ("a broken program", false)] {
        let tools = Tools::new();
        fs::create_dir_all(tools.program()).unwrap();
        fs::write(tools.program().join("guesthouse-guest.exe"), "program 1").unwrap();
        let mut files = FIRST;
        files[0].1 = program;
        let said = tools.story(&guest, &[Step::Start(&files), Step::HandOver]);
        assert!(told(&said, 0, "answer")[0].starts_with("handing over (agent "), "{said}");
        assert_eq!(told(&said, 0, "runs").len(), 1, "the task's agent serves until then: {said}");
        let agents =
            told(&said, 1, "runs").into_iter().filter(|line| line.contains("guesthouse-guest.exe")).count();
        assert_eq!(agents, 1, "one agent runs: {said}");
        assert_eq!(told(&said, 1, "answer")[0].ends_with(" handed over"), handed, "{said}");
        let task = told(&said, 1, "task");
        if handed {
            assert!(task.is_empty(), "{said}");
        } else {
            // PowerShell waits for it only by reading what it says.
            assert!(task[0].ends_with("guesthouse-guest.exe' agent | Out-Null\""), "{said}");
        }
    }
}
