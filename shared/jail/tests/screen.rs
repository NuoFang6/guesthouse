//! What a program that uses the graphics card for a guest sees of the user's screen. It's a test program of its own:
//! with the libraries that it needs for that, it couldn't start in the jails of `kernel.rs`.

#[cfg(windows)]
#[path = "screen/windows.rs"]
mod windows;

fn main() {
    #[cfg(windows)]
    windows::main();
}
