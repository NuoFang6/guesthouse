// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
use super::super::*;

#[test]
fn shared_folders_need_a_port_and_pipes_and_the_vmbus() {
    let parse = |more: &[&str]| {
        let args = ["--run-dir", "/tmp/r", "--kernel", "/vmlinuz"];
        MachineConfig::parse_args(args.iter().chain(more).copied())
    };
    let (port, pipes, bus) =
        (["--share-port", "564"], ["--share-handles", "from=4,to=8;from=12,to=16"], ["--hyperv", "on"]);
    for wrong in ["0", "-1", "4294967296", "p"] {
        let refused = parse(&["--share-port", wrong]).err().unwrap();
        assert!(refused.contains(&format!("invalid --share-port '{wrong}'")), "{refused}");
    }
    let all = [port, pipes, bus].concat();
    if !cfg!(windows) {
        assert!(parse(&all).err().unwrap().contains("only taken on Windows"));
        return;
    }
    let CliParseOutcome::Run(cfg) = parse(&all).unwrap() else { panic!("expected Run") };
    assert_eq!((cfg.share_port, cfg.share_handles.as_deref()), (Some(564), Some(pipes[1])));
    for (some, why) in [
        ([port, bus].concat(), "need each other"),
        ([pipes, bus].concat(), "need each other"),
        ([port, pipes].concat(), "needs --hyperv on"),
        ([port, pipes, ["--hyperv", "off"]].concat(), "needs --hyperv on"),
    ] {
        let refused = parse(&some).err().unwrap();
        assert!(refused.contains(why), "{refused}");
    }
}
