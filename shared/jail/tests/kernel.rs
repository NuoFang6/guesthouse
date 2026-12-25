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
#[path = "kernel/windows_apart.rs"]
mod windows_apart;
#[cfg(windows)]
#[path = "kernel/windows_attempts.rs"]
mod windows_attempts;
#[cfg(windows)]
#[path = "kernel/windows_from_inside.rs"]
mod windows_from_inside;
#[cfg(windows)]
#[path = "kernel/windows_gpu.rs"]
mod windows_gpu;
#[cfg(windows)]
#[path = "kernel/windows_gpu_copier.rs"]
mod windows_gpu_copier;
#[cfg(windows)]
#[path = "kernel/windows_helper.rs"]
mod windows_helper;
#[cfg(windows)]
#[path = "kernel/windows_machine.rs"]
mod windows_machine;
#[cfg(windows)]
#[path = "kernel/windows_network.rs"]
mod windows_network;
#[cfg(windows)]
#[path = "kernel/windows_no_console.rs"]
mod windows_no_console;
#[cfg(windows)]
#[path = "kernel/windows_sound.rs"]
mod windows_sound;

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
            Some(windows_machine::INSIDE) => windows_machine::inside(&arguments[1..]),
            Some(windows_network::INSIDE) => windows_network::inside(&arguments[1..]),
            Some(windows_apart::WAITS | windows_apart::TRIES | windows_apart::STAYS) => {
                windows_apart::inside(&arguments);
            }
            Some(windows_gpu::STARTS | windows_gpu::FILLS | windows_gpu::LOOKS) => {
                windows_gpu::inside(&arguments);
            }
            Some(windows_gpu_copier::STARTS | windows_gpu_copier::INSIDE) => {
                windows_gpu_copier::inside(&arguments);
            }
            Some("apart") => windows_apart::main(),
            Some("gpu") => windows_gpu::main(),
            Some("from_inside") => windows_from_inside::main(),
            Some("machine") => windows_machine::main(),
            Some("network") => windows_network::main(),
            Some(windows_helper::INSIDE) => windows_helper::inside(&arguments[1..]),
            Some("helper") => windows_helper::main(),
            Some(windows_no_console::INSIDE) => windows_no_console::inside(),
            Some("no_console") => windows_no_console::main(),
            Some("gpu_copier") => windows_gpu_copier::main(),
            Some(windows_sound::INSIDE) => windows_sound::inside(&arguments[1..]),
            Some("sound") => windows_sound::main(),
            // The jailed side of the other case.
            Some(_) => windows::main(),
            None => {
                windows::main();
                windows_apart::main();
                windows_gpu::main();
                windows_from_inside::main();
                windows_machine::main();
                windows_network::main();
                windows_helper::main();
                windows_no_console::main();
                windows_gpu_copier::main();
                windows_sound::main();
            }
        }
    }
}
