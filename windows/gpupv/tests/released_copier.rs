//! What copies the screen, and a guest's program, each in its jail and as it is in the released VMM. The crate's own
//! tests and the VMM's are built with more in them, which can load a part of Windows early that the released one loads
//! late.
//!
//! Direct3D has to start in the copier and make a buffer, on Windows' own renderer and never on a card. With
//! `GUESTHOUSE_RELEASED` it's that program, a `guesthouse-vmm.exe`, and not this one.
//!
//! Only with `GUESTHOUSE_GPU_CARD=nvidia` and `GUESTHOUSE_GPU_STEP=copier` it's the PC's own card, and
//! `GUESTHOUSE_GPU_LOG` names a file that isn't there yet. The copier makes two pictures then, and copies nothing.

#[cfg(windows)]
fn main() {
    windows::main();
}

#[cfg(not(windows))]
fn main() {}

#[cfg(windows)]
mod windows {
    use std::ffi::{OsStr, OsString};
    use std::fs::File;
    use std::io::{self, Read, Write};
    use std::os::windows::io::{AsHandle, OwnedHandle};
    use std::path::Path;
    use std::thread;

    use guesthouse_gpupv::copier::wire::{Model, Screen, Word, is_direct3ds};
    use guesthouse_gpupv::copier::{self, GPU_COPY, HELLO};
    use guesthouse_gpupv::kernel::Windows;
    use guesthouse_gpupv::pipe::{Kernel, send};
    use guesthouse_gpupv::process::{GPU_PROGRAM, wait_for_hello};
    use guesthouse_gpupv::starter::{
        Arguments, Ends, FromStarter, GPU_LAUNCHER, GPU_STARTER, ask_for_copier, launch, run, run_launcher,
    };
    use guesthouse_gpupv::{Vendor, Which, handles};
    use guesthouse_jail::windows::{Handles, Jail};
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows_sys::w;

    /// This program starts a guest's program then, as only one in such a jail can.
    const STARTS: &str = "--starts-a-program";

    pub fn main() {
        let role = std::env::args().nth(1).unwrap_or_default();
        let done = match role.as_str() {
            GPU_LAUNCHER => run_launcher(&[GPU_STARTER.into()]),
            GPU_STARTER => {
                run(Arguments { program: vec![GPU_PROGRAM.into()], copier: vec![GPU_COPY.into()] })
            }
            GPU_COPY => {
                has_no_window_system();
                copier::run()
            }
            GPU_PROGRAM => {
                has_no_window_system();
                Windows::load().map(drop)
            }
            STARTS => start_a_program(),
            _ if std::env::var_os("GUESTHOUSE_GPU_CARD").is_some() => on_the_card(),
            _ => {
                direct3d_starts_in_the_copiers_jail();
                a_guests_program_finds_windows_calls();
                Ok(())
            }
        };
        std::process::exit(done.inspect_err(|error| eprintln!("{role}: {error}")).is_err().into());
    }

    /// Without this the test would say nothing about the released program, which doesn't load it at its start.
    fn has_no_window_system() {
        for name in [w!("gdi32.dll"), w!("user32.dll"), w!("win32u.dll")] {
            // SAFETY: the name ends in a zero, and nothing is done with the handle.
            let library = unsafe { GetModuleHandleW(name) };
            assert!(library.is_null(), "this program loads Windows' window system at its start");
        }
    }

    /// The one step that a card is used for.
    fn on_the_card() -> io::Result<()> {
        let given = |name: &str| std::env::var(name).unwrap_or_default();
        assert_eq!([given("GUESTHOUSE_GPU_CARD"), given("GUESTHOUSE_GPU_STEP")], ["nvidia", "copier"]);
        let mut log = File::create_new(given("GUESTHOUSE_GPU_LOG"))?;
        let which = Which { kernel: Kernel::Windows, vendor: Vendor::Nvidia, at: None };
        writeln!(log, "to do: the copier in its jail, and Direct3D in that")?;
        log.sync_all()?;
        let (answers, errors) = ask_a_copier(which, Screen::Card(Vendor::Nvidia, None), None);
        writeln!(log, "{answers:?}\n{errors}")?;
        let Ok((Some(Word::Ready(_)), Some(Word::Modelled { number: 7, data }))) = &answers else {
            return Err(io::Error::other(format!("{answers:?}: {errors}")));
        };
        assert!(is_direct3ds(data), "{data:?}");
        writeln!(log, "this step is done")?;
        println!("this step is done");
        log.sync_all()
    }

    type Answers = io::Result<(Option<Word>, Option<Word>)>;

    /// By the program's own launcher and starter, as for a guest.
    fn direct3d_starts_in_the_copiers_jail() {
        let which = Which { kernel: Kernel::StandIn, vendor: Vendor::Amd, at: None };
        for pitch in [Some(3328), None] {
            let (answers, errors) = ask_a_copier(which, Screen::Warp, pitch);
            let Ok((Some(Word::Ready(name)), Some(Word::Modelled { number: 7, data }))) = &answers else {
                panic!("{answers:?}: {errors}")
            };
            assert!(is_direct3ds(data), "{data:?}");
            println!("the released copier starts Direct3D in its jail, on {name} ... ok");
        }
    }

    /// What it answers to its start and to being asked for a model, and what it says besides.
    fn ask_a_copier(which: Which, screen: Screen, pitch: Option<u32>) -> (Answers, String) {
        let own = std::env::current_exe().unwrap();
        let program = std::env::var_os("GUESTHOUSE_RELEASED").unwrap_or(own.into());
        let machine = u128::from(std::process::id()) << 64 | u128::from(pitch.unwrap_or(0));
        let launched = launch(Path::new(&program), &[OsString::from(GPU_LAUNCHER)], machine, which);
        let mut starter = launched.and_then(|starter| starter.once_met()).unwrap();
        send(&mut starter.asks, &ask_for_copier()).unwrap();
        let answer = FromStarter::read(&mut starter.answers).unwrap();
        let Some(FromStarter::Started(Ends { process, to, from, errors })) = answer else {
            panic!("{answer:?}")
        };
        // SAFETY: the starter put them here for this process to own, and says their numbers once.
        let [_process, to, from, errors] = [process, to, from, errors].map(|it| unsafe { handles::own(it) });
        let [mut to, mut from, mut errors] = [to, from, errors].map(File::from);
        let errors = thread::spawn(move || {
            let mut text = String::new();
            errors.read_to_string(&mut text).map(|_| text).unwrap()
        });

        let answers = (|| {
            wait_for_hello(&mut from, HELLO)?;
            Word::Start(screen).send(&mut to)?;
            let ready = Word::read(&mut from)?;
            Word::Model(Model { number: 7, size: (800, 600), pitch }).send(&mut to)?;
            io::Result::Ok((ready, Word::read(&mut from)?))
        })();
        // Its sign to end.
        drop(to);
        (answers, errors.join().unwrap())
    }

    /// Without the registry. None of the calls is made.
    fn a_guests_program_finds_windows_calls() {
        let own = std::env::current_exe().unwrap();
        let (input, _nothing) = io::pipe().unwrap();
        let (mut output, stdout) = io::pipe().unwrap();
        let stderr = Some(OwnedHandle::from(stdout.try_clone().unwrap()));
        let handles = Handles { stdin: Some(input.into()), stdout: Some(stdout.into()), stderr };
        let starter = Jail::for_gpu_starter(u128::from(std::process::id()) << 64 | 1, 1);
        let jailed = starter.spawn(&own, &[OsStr::new(STARTS)], handles).unwrap();
        let mut said = String::new();
        output.read_to_string(&mut said).unwrap();
        assert_eq!(jailed.wait().unwrap(), 0, "{said}");
        println!("a guest's program finds the graphics kernel's calls in its jail ... ok");
    }

    fn start_a_program() -> io::Result<()> {
        let handles = Handles {
            stdin: Some(io::stdin().as_handle().try_clone_to_owned()?),
            stdout: Some(io::stdout().as_handle().try_clone_to_owned()?),
            stderr: Some(io::stderr().as_handle().try_clone_to_owned()?),
        };
        let jail = Jail::for_gpu_program(1);
        let jailed = jail.spawn(&std::env::current_exe()?, &[OsStr::new(GPU_PROGRAM)], handles)?;
        std::process::exit(jailed.wait()? as i32)
    }
}
