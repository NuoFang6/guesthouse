//! The sound helper's end, and whose its pipe is.

use super::*;

/// Whoever serves the pipe then, it isn't the helper.
#[test]
fn a_sound_helper_that_has_ended_is_not_there_though_its_pipe_is() {
    let watched = Watched::default();
    let listed = watched.running.begin("guesthouse-test").unwrap();
    let cmd = PathBuf::from(std::env::var_os("ComSpec").unwrap());
    let (process, _errors) = start_in(&listed.vmm, &cmd, &["/d", "/c", "exit 3"]).unwrap();
    assert!(process.ended_within(Duration::from_secs(20)).unwrap().is_some());
    let pipe = Pipes::new(PIPES, "guesthouse-test", &serial::pipe_tag().unwrap()).sound;
    let _others = guesthouse_vmm::os::serve_pipe(pipe.as_ref(), 1).unwrap();
    assert!(named_pipe::has_place(&pipe));
    let refused = SoundHelper(process).wait_for_place(&pipe).unwrap_err();
    assert!(refused.contains("exit code: 3"), "{refused}");
}
