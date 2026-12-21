// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.0
//! The process's work: Kosmodrom's device for one guest (QEMU's `pvg-fwd` with `kosm-only=on`).
//!
//! What a guest of such a machine needs of this process is all Kosmodrom's (Mesa's
//! `bridge/remote/PROTOCOL.md`, protocol 1.9): its programs' contexts, its surfaces, which the
//! library keeps itself, and its whole display, frames, cursor and mode list. So there are no
//! registers to serve: QEMU sends the greeting, the doorbell, SETUP and CLOCK, a reset, and where
//! the firmware's framebuffer is, and gets interrupts on Kosmodrom's vector back. The frames go to
//! the frame export (`--frames`), which is the only way such a machine's picture leaves this
//! process: there is no window.
//!
//! The control socket takes `frame PATH`, `modes ...`, `status`, and `gpu-busy` for Metal's
//! execution time.

use crate::bypass::{self, Bypass, Taker, memory, transport};
use crate::display::Mode;
use crate::export::{self, Shown, early};
use crate::guest_memory::GuestMemory;
use crate::guest_ram::{self, HostMem, Shared};
use crate::keep;
use crate::process::{Exporter, Options, bind_private, modes, modes_asked, modes_text, save_pixels, send};
use crate::sandbox;
use crate::vdec_import::{self, VdecImporter};
use crate::wire::{self, Answer, MESSAGE_BYTES, Request};
use guesthouse_basics::capped_line::read_capped_line;
use std::fs;
use std::io::{self, BufReader, Write};
use std::os::fd::AsRawFd;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const CONTROL_PATIENCE: Duration = Duration::from_millis(250);
const LONGEST_REQUEST: usize = 64 * 1024;

/// What `greet` hands back: QEMU's connection, the guest's memory, Kosmodrom, and with
/// `--resume` what QEMU told the processes before this one, with the line to the keeper.
struct Greeted {
    from_qemu: UnixStream,
    to_qemu: Arc<Mutex<UnixStream>>,
    memory: GuestMemory,
    kosm: Bypass,
    later: Vec<[u8; MESSAGE_BYTES]>,
    feed: keep::Feed,
}

/// Waits for QEMU, takes the guest's memory from it and says that Kosmodrom alone is served. With
/// `--resume` the keeper hands over what a process before this one was given (`keep`), and QEMU
/// hears nothing.
fn greet(
    options: &Options,
    taker: Taker,
    to_show: Sender<Shown>,
    interrupts: &Arc<AtomicU64>,
) -> io::Result<Greeted> {
    let (from_qemu, shared, doorbell, hostmem, later, feed) = match &options.resume {
        Some(keeper) => {
            let keep::Resumed { qemu, ranges, doorbell, hostmem, later, feed } = keep::resume(keeper)?;
            eprintln!(
                "pvg-host: taking the place of a process that ended: QEMU's connection and {} ranges of guest memory from {}",
                ranges.len(),
                keeper.display()
            );
            (qemu, ranges, doorbell, hostmem, later, feed)
        }
        None => {
            let listener = bind_private(&options.socket)?;
            eprintln!("pvg-host: waiting for QEMU on {}", options.socket.display());
            let (mut from_qemu, _) = listener.accept()?;
            drop(listener);
            let _ = fs::remove_file(&options.socket);

            let (message, _) = guest_ram::receive(&mut from_qemu)?;
            let Some(Request::Hello { protocol: wire::PROTOCOL, ranges }) = Request::read(&message) else {
                return Err(io::Error::other("QEMU's first message is no greeting this process knows"));
            };
            if ranges == 0 || ranges > wire::MOST_RANGES {
                return Err(io::Error::other(format!("QEMU names {ranges} ranges of guest memory")));
            }
            // What QEMU says once, for the keeper.
            let mut said = vec![(message, None)];
            let mut shared = Vec::new();
            for _ in 0..ranges {
                let (message, file) = guest_ram::receive(&mut from_qemu)?;
                let (Some(Request::Range { guest_address, length, file_offset }), Some(file)) =
                    (Request::read(&message), file)
                else {
                    return Err(io::Error::other(
                        "a range of guest memory came without its numbers or its file",
                    ));
                };
                said.push((message, file.try_clone().ok()));
                shared.push(Shared { guest_address, length, file_offset, file });
            }
            // The firmware may show a picture of the first mode's size.
            let (width, height) = options.modes.first().map_or((0, 0), |&(width, height, _)| (width, height));
            (&from_qemu).write_all(&transport::ready_alone(width.into(), height.into()))?;
            let (message, file) = guest_ram::receive(&mut from_qemu)?;
            let (true, Some(file)) = (transport::is_doorbell(&message), file) else {
                return Err(io::Error::other(
                    "QEMU's answer to READY is no doorbell: its device was not made with kosm-only=on",
                ));
            };
            said.push((message, file.try_clone().ok()));
            let feed = keep::Feed::start(&options.socket.with_extension(keep::EXTENSION), &from_qemu, &said);
            (from_qemu, shared, file, None, Vec::new(), feed)
        }
    };
    for range in &shared {
        eprintln!("pvg-host: guest memory at {:#x}, {:#x} bytes", range.guest_address, range.length);
    }
    let memory = guest_ram::map(shared)?;
    let to_qemu = Arc::new(Mutex::new(from_qemu.try_clone()?));
    let (raising, raised) = (Arc::clone(&to_qemu), Arc::clone(interrupts));
    let mut kosm = Bypass::new(
        taker,
        memory.clone(),
        Arc::new(move || {
            raised.fetch_add(1, Ordering::Relaxed);
            let _ = send(&raising, Answer::Interrupt(transport::VECTOR));
        }),
        Some(to_show),
    );
    kosm.doorbell(doorbell);
    if let Some((file, bytes)) = hostmem {
        let mapped = HostMem::map(file, bytes)?;
        eprintln!("pvg-host: hostmem BAR 2 resumed, {bytes:#x} bytes");
        kosm.set_hostmem(mapped);
    }
    Ok(Greeted { from_qemu, to_qemu, memory, kosm, later, feed })
}

/// The firmware's framebuffer as the guest named it, if all of it is guest memory.
fn early_picture(memory: &GuestMemory, fb: transport::EarlyFb) -> Option<early::Picture> {
    let bytes = u64::from(fb.width) * u64::from(fb.height) * 4;
    if !export::Publisher::takes(fb.width, fb.height) || bytes > fb.bytes {
        return None;
    }
    let base = memory::host_pointer(memory, fb.address, bytes)?;
    Some(early::Picture { base, width: fb.width, height: fb.height, _memory: memory.clone() })
}

/// Hands the guest a mode list through the kernel block if it has taken the display, and keeps
/// it as the one wanted either way: a guest that takes the display later is handed it then.
fn tell_modes(kosm: &Bypass, list: Vec<Mode>, wanted: &mut Vec<Mode>) -> String {
    let text = format!("{} modes: {}", list.len(), modes_text(&list));
    let told = kosm.modes(&list);
    *wanted = list;
    if told { format!("ok {text}, through Kosmodrom") } else { format!("ok {text}, kept for the guest") }
}

struct Control<'a> {
    listener: &'a UnixListener,
    export: &'a export::Counts,
    to_export: &'a Sender<Shown>,
    interrupts: &'a AtomicU64,
    started: &'a [crate::picture::ModeText],
    vdec: Option<&'a VdecImporter>,
}

fn serve_control(control: &Control, kosm: &Bypass, wanted: &mut Vec<Mode>) {
    let Ok((stream, _)) = control.listener.accept() else { return };
    let _ = stream.set_read_timeout(Some(CONTROL_PATIENCE));
    let _ = stream.set_write_timeout(Some(CONTROL_PATIENCE));
    let Ok(Some(line)) = read_capped_line(&mut BufReader::new(&stream), LONGEST_REQUEST) else { return };
    let (word, rest) = line.trim().split_once(' ').unwrap_or((line.trim(), ""));
    let answer = match word {
        "" => return,
        "frame" if !rest.is_empty() => {
            let (answer, copied) = mpsc::channel();
            match control
                .to_export
                .send(Shown::Copy(answer))
                .ok()
                .and_then(|()| copied.recv_timeout(CONTROL_PATIENCE).ok())
            {
                Some(Some((width, height, pixels)))
                    if pixels.len() == width as usize * height as usize * 8 =>
                {
                    save_halves(Path::new(rest), width, height, &pixels).map_or_else(
                        |why| format!("error {why}"),
                        |()| format!("ok {width} {height} RGhA {}", halves_text(width, height, &pixels)),
                    )
                }
                Some(Some((width, height, pixels))) => save_pixels(Path::new(rest), width, height, &pixels)
                    .map_or_else(|why| format!("error {why}"), |()| format!("ok {width} {height}")),
                _ => "none: the guest has shown no picture yet".to_owned(),
            }
        }
        "modes" => match modes_asked(rest, control.started) {
            Ok(list) => tell_modes(kosm, list, wanted),
            Err(why) => format!("error {why}"),
        },
        "gpu-busy" if rest.is_empty() => bypass::gpu_busy_reply(Some(kosm)),
        "copy-stats" if rest.is_empty() => control.export.copy_stats_line(),
        "vdec-status" if rest.is_empty() => control
            .vdec
            .map_or_else(|| "unavailable".to_owned(), VdecImporter::status_line),
        "status" => {
            let size = control.export.size.load(Ordering::Relaxed);
            format!(
                "ok picture {}x{} presented 0 read 0 frames {} drawn 0 interrupts {} refused 0 spoiled false{} device none",
                size >> 32,
                size & u64::from(u32::MAX),
                control.export.shown.load(Ordering::Relaxed),
                control.interrupts.load(Ordering::Relaxed),
                control.export.line(),
            )
        }
        _ => "error the commands are: frame PATH, modes WxH@R[,WxH@R...], status, copy-stats, gpu-busy, vdec-status"
            .to_owned(),
    };
    let _ = writeln!(&stream, "{answer}");
}

/// An RGhA slot's copy as it is: a line `RGhA WIDTH HEIGHT`, then four little-endian halves a
/// pixel (red, green, blue, alpha), rows from the top. Whole or not at all.
fn save_halves(path: &Path, width: u32, height: u32, pixels: &[u8]) -> Result<(), String> {
    let partial = path.with_extension("partial");
    let written = fs::File::create(&partial).and_then(|mut file| {
        writeln!(file, "RGhA {width} {height}")?;
        file.write_all(pixels)?;
        fs::rename(&partial, path)
    });
    written.map_err(|error| format!("{}: {error}", path.display()))
}

/// IEEE 754 binary16 to f32, for the control socket's words.
fn half(bits: u16) -> f32 {
    let sign = if bits & 0x8000 != 0 { -1.0 } else { 1.0 };
    let exponent = i32::from((bits >> 10) & 0x1f);
    let fraction = f32::from(bits & 0x3ff);
    sign * match exponent {
        0 => fraction * 2f32.powi(-24),
        31 if fraction == 0.0 => f32::INFINITY,
        31 => f32::NAN,
        _ => (1.0 + fraction / 1024.0) * 2f32.powi(exponent - 15),
    }
}

/// The first pixel's and the middle pixel's four values, `x,y=r,g,b,a`.
fn halves_text(width: u32, height: u32, pixels: &[u8]) -> String {
    let at = |x: u32, y: u32| {
        let offset = (y as usize * width as usize + x as usize) * 8;
        let value: Vec<String> = pixels[offset..offset + 8]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|pair| format!("{}", half(u16::from_le_bytes(*pair))))
            .collect();
        format!("{x},{y}={}", value.join(","))
    };
    format!("{} {}", at(0, 0), at(width / 2, height / 2))
}

/// EARLY_FB: where the firmware's picture is, or that it is over. `false` for another message.
fn show_early(message: &[u8; MESSAGE_BYTES], memory: &GuestMemory, to_export: &Sender<Shown>) -> bool {
    let Some(fb) = transport::early_fb(message) else { return false };
    // The guest's words: a framebuffer that is not all guest memory is none.
    let picture = fb.and_then(|fb| early_picture(memory, fb));
    eprintln!(
        "pvg-host: the firmware's picture: {}",
        match (&picture, fb) {
            (Some(picture), _) => format!("{} by {}", picture.width, picture.height),
            (None, Some(fb)) => format!("{fb:?} is not taken"),
            (None, None) => "over".to_owned(),
        }
    );
    let _ = to_export.send(Shown::Early(picture));
    true
}

/// Runs until QEMU goes, which is a guest's ordinary end.
pub fn run(options: &Options) -> io::Result<()> {
    // The name first: one another process has already is a mistake to hear of before QEMU starts.
    let Some(name) = options.frames.as_deref() else {
        return Err(io::Error::other("--kosm-only wants --frames: the frames are its only picture"));
    };
    let publisher = export::Publisher::open(name).map_err(io::Error::other)?;
    eprintln!("pvg-host: frames are published as {name}");
    let taker = bypass::offered()
        .ok_or_else(|| io::Error::other("--kosm-only, but no libkosm_host.dylib that could be offered"))?;
    let vdec_hooks = bypass::vdec_hooks(&taker);
    let vdec_service = vdec_import::service_name_for_frames(name);
    let vdec = match VdecImporter::open(&vdec_service, vdec_hooks) {
        Ok(importer) => {
            eprintln!(
                "pvg-host: zero-copy vdec IOSurface receiver listening on {vdec_service} (kosm_bind={})",
                vdec_hooks.is_some()
            );
            Some(importer)
        }
        Err(why) => {
            eprintln!("pvg-host: vdec receiver not started on {vdec_service}: {why}");
            None
        }
    };
    let (to_export, exported) = mpsc::channel();
    let interrupts = Arc::new(AtomicU64::new(0));
    let Greeted { mut from_qemu, to_qemu, memory, kosm, later, mut feed } =
        greet(options, taker.clone(), to_export.clone(), &interrupts)?;
    let control_listener = match &options.control {
        Some(path) => Some(bind_private(path)?),
        None => None,
    };
    // Redirect Metal's shader/modules/gpuarchiver caches into this VM's private archive folder
    // strictly BEFORE `MTLCreateSystemDefaultDevice()` (`warm_up_metal`) initializes cache paths.
    let prepared = sandbox::prepare(&taker, options);
    let own_queue = sandbox::warm_up_metal();
    // Enter Seatbelt after all startup/dlopen/socket-bind/keeper-spawn/Metal-init work and
    // strictly before processing any untrusted guest command streams.
    sandbox::enter(prepared)?;
    // Drop order on exit: `kosm` stops first (signaling any pending `show_event` in `ctx_finish`
    // and shutting the gate), then `_exporter` drains and drops all Metal textures, and `memory`
    // stays mapped until the export thread has joined.
    let (counts, thread) = export::start(publisher, own_queue, to_export.clone(), exported);
    let _exporter = Exporter::new(to_export.clone(), thread);
    let mut kosm = kosm;
    let mut wanted = modes(&options.modes);
    // What QEMU told the processes before this one: the firmware's picture is shown again, and
    // the guest's kernel is told that its helper has gone, which is its cue to set up anew.
    for message in &later {
        if !show_early(message, &memory, &to_export) && !kosm.left(message) {
            kosm.message(message);
        }
    }
    let mut waiting = [
        libc::pollfd { fd: from_qemu.as_raw_fd(), events: libc::POLLIN, revents: 0 },
        libc::pollfd {
            fd: control_listener.as_ref().map_or(-1, |listener| listener.as_raw_fd()),
            events: libc::POLLIN,
            revents: 0,
        },
        libc::pollfd { fd: kosm.display_fd(), events: libc::POLLIN, revents: 0 },
    ];
    loop {
        // SAFETY: the array holds its entries for as long as the call runs, and a descriptor of
        // -1 is one `poll` skips.
        let ready = unsafe { libc::poll(waiting.as_mut_ptr(), waiting.len() as _, -1) };
        if ready < 0 {
            let error = io::Error::last_os_error();
            if error.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(error);
        }
        if waiting[1].revents != 0
            && let Some(listener) = &control_listener
        {
            let control = Control {
                listener,
                export: &counts,
                to_export: &to_export,
                interrupts: &interrupts,
                started: &options.modes,
                vdec: vdec.as_ref(),
            };
            serve_control(&control, &kosm, &mut wanted);
        }
        if waiting[2].revents != 0 && kosm.display_taken() {
            let told = kosm.modes(&wanted);
            eprintln!(
                "pvg-host: kosm: the guest's display is all Kosmodrom's: {} modes {}",
                wanted.len(),
                if told { "written for it" } else { "NOT written" }
            );
        }
        if waiting[0].revents == 0 {
            continue;
        }
        let (message, file) = match guest_ram::receive(&mut from_qemu) {
            Ok(received) => received,
            Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => {
                eprintln!("pvg-host: QEMU has gone");
                return Ok(());
            }
            Err(error) => return Err(error),
        };
        if let Some(bytes) = transport::hostmem(&message) {
            let Some(file) = file else {
                return Err(io::Error::other("QEMU sent HOSTMEM without its shared memory descriptor"));
            };
            feed.note_fd(&message, file.try_clone().ok());
            let mapped = HostMem::map(file, bytes)?;
            eprintln!("pvg-host: hostmem BAR 2 mapped, {bytes:#x} bytes");
            kosm.set_hostmem(mapped);
            continue;
        }
        feed.note(&message);
        if show_early(&message, &memory, &to_export) {
            continue;
        }
        match Request::read(&message) {
            Some(Request::Reset) => {
                kosm.reset();
                let _ = to_export.send(Shown::Early(None));
                send(&to_qemu, Answer::Reply(0))?;
            }
            // This device has no registers of its own to read or write.
            Some(Request::Read(_) | Request::Write(..)) => send(&to_qemu, Answer::Reply(0))?,
            None if kosm.message(&message) => {}
            _ => return Err(io::Error::other("QEMU sent a message this process doesn't know")),
        }
    }
}

#[cfg(test)]
mod halves_tests {
    use super::{half, halves_text};

    #[test]
    fn halves_read_as_numbers() {
        assert_eq!(half(0x4000), 2.0);
        assert_eq!(half(0x3c00), 1.0);
        assert_eq!(half(0xb400), -0.25);
        assert_eq!(half(0x0000), 0.0);
        let mut pixels = Vec::new();
        for _ in 0..2 {
            for bits in [0x4000u16, 0x3800, 0xb400, 0x3c00] {
                pixels.extend_from_slice(&bits.to_le_bytes());
            }
        }
        assert_eq!(halves_text(2, 1, &pixels), "0,0=2,0.5,-0.25,1 1,0=2,0.5,-0.25,1");
    }
}
