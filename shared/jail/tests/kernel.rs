//! The jail on this PC's kernel. Each case runs in a child of its own, as a jail can't be undone,
//! and the child's exit says whether everything it tried went as it should.

#[cfg(target_os = "linux")]
#[path = "kernel/linux.rs"]
mod linux;
#[cfg(target_os = "macos")]
#[path = "kernel/macos.rs"]
mod macos;
#[cfg(windows)]
#[path = "kernel/windows.rs"]
mod windows;
#[cfg(windows)]
#[path = "kernel/windows_from_inside.rs"]
mod windows_from_inside;

fn main() {
    #[cfg(target_os = "linux")]
    linux::main();
    #[cfg(target_os = "macos")]
    macos::main();
    #[cfg(windows)]
    {
        let arguments: Vec<String> = std::env::args().skip(1).collect();
        match arguments.first().map(String::as_str) {
            Some(windows_from_inside::INSIDE) => windows_from_inside::inside(&arguments[1..]),
            Some("from_inside") => windows_from_inside::main(),
            // The jailed side of the other case.
            Some(_) => windows::main(),
            None => {
                windows::main();
                windows_from_inside::main();
            }
        }
    }
}
