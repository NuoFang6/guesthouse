//! What a test with a real guest needs of this PC. The service's tests ask here too.

use guesthouse_hcs::whp;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// Said past the test harness, which keeps what a test that passes says to itself. With `GUESTHOUSE_TEST_ALL=1` the
/// test fails instead, as the VMM's do.
pub fn skipped(why: &str) {
    let all = std::env::var_os("GUESTHOUSE_TEST_ALL").is_some_and(|all| all == "1");
    assert!(!all, "can't be skipped with GUESTHOUSE_TEST_ALL=1: {why}");
    let test = std::thread::current().name().unwrap_or("a test").to_owned();
    let _ = writeln!(std::io::stderr(), "{test} is skipped: {why}");
}

/// Where `cargo build` put a program of ours: a folder above this test's own.
pub fn built(program: &str) -> Option<PathBuf> {
    let test = std::env::current_exe().unwrap();
    test.ancestors().map(|folder| folder.join(program)).find(|program| program.is_file())
}

/// Lets every container read a file of the test's own, as Windows does with a program that is installed.
pub fn for_every_container(file: &Path) {
    let mut icacls = Command::new("icacls");
    let let_in = icacls.arg(file).args(["/grant", "*S-1-15-2-2:(R)"]).stdout(Stdio::null()).status();
    assert!(let_in.unwrap().success(), "{}", file.display());
}

/// Where the VMM and a kernel for its guest are: those built here and WSL's, or those that
/// `GUESTHOUSE_TEST_VMM` and `GUESTHOUSE_TEST_KERNEL` name. If anything isn't there, that is said.
pub fn vmm_and_kernel() -> Option<(PathBuf, PathBuf)> {
    let named = |variable: &str| std::env::var_os(variable).map(PathBuf::from);
    let vmm = named("GUESTHOUSE_TEST_VMM").or_else(|| built("guesthouse-vmm.exe"));
    let wsls = || Some(PathBuf::from(std::env::var_os("ProgramFiles")?).join(r"WSL\tools\kernel"));
    let kernel = named("GUESTHOUSE_TEST_KERNEL").or_else(wsls);
    let (vmm, kernel) = (vmm.filter(|vmm| vmm.is_file()), kernel.filter(|kernel| kernel.is_file()));
    let platform = whp::available().err();
    let missing: Vec<String> = [
        vmm.is_none().then(|| "guesthouse-vmm isn't built, and GUESTHOUSE_TEST_VMM names no program".into()),
        kernel.is_none().then(|| "WSL has no kernel here, and GUESTHOUSE_TEST_KERNEL names none".into()),
        platform.map(|why| format!("Windows can't run it: {why}")),
    ]
    .into_iter()
    .flatten()
    .collect();
    if !missing.is_empty() {
        skipped(&missing.join("; "));
        return None;
    }
    vmm.zip(kernel)
}
