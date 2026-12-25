//! The connection to a guest's screen, in the shared wire's packets: a thread of its own reads
//! and parses them and wakes the window's thread with an event; the window's thread writes.
//!
//! It's a Hyper-V socket to the guest, or the pipes of Guesthouse's own VMM. That one takes the keyboard and
//! the pointer on a second pipe, which `vmm_input` writes.

use std::cell::Cell;
use std::io::{self, Read, Write};
use std::os::windows::io::{FromRawHandle, OwnedHandle};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, channel};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use guesthouse_frames_core::Message;
use guesthouse_frames_core::wire::{GUEST_PORT, Packet, Reassembly};
use guesthouse_hcs::hvsock::HvStream;
use guesthouse_hcs::hvsock::handoff::OwnVmm;
use guesthouse_hcs::serial::{SerialPort, Server};
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::System::Threading::{CreateEventW, SetEvent};

use crate::frame_memory::FrameMemory;
use crate::vmm_input::{VmmInput, stop};

/// How long a pipe whose places are all taken is tried.
const PLACE_PATIENCE: Duration = Duration::from_secs(3);
/// How long the VMM may leave a few bytes unread. A window that waited longer would hang with it.
const WRITE_PATIENCE: Duration = Duration::from_secs(2);
/// What Windows says of a pipe whose other end has gone: `ERROR_BROKEN_PIPE`, `ERROR_NO_DATA` and
/// `ERROR_PIPE_NOT_CONNECTED`.
const GONE: [i32; 3] = [109, 232, 233];

/// How long after one try a pipe for the input is tried again.
const BETWEEN_TRIES: Duration = Duration::from_secs(1);

/// An event both threads hold, closed when the last lets go.
pub(crate) struct Event(pub(crate) HANDLE);

// SAFETY: an event handle may be set and waited on from any thread.
unsafe impl Send for Event {}
// SAFETY: as above; nothing here changes the handle.
unsafe impl Sync for Event {}

impl Drop for Event {
    fn drop(&mut self) {
        // SAFETY: the handle is this one's own.
        let _ = unsafe { CloseHandle(self.0) };
    }
}

enum Stream {
    Guest(HvStream),
    Vmm(VmmPipes),
}

struct VmmPipes {
    frames: Arc<SerialPort>,
    reader: Option<JoinHandle<()>>,
    /// Not there for a viewer that only looks.
    input: Option<VmmInput>,
    /// Where another pipe for the input is found, if this program may open it.
    again: Option<Again>,
    /// Where the pictures are, if they aren't textures.
    memory: Option<FrameMemory>,
    /// The size of the last picture, which the pointer's place is in.
    picture: Cell<Option<(u32, u32)>>,
    /// Until a window takes it.
    clipboard: Option<ToClipboard>,
}

/// The way to the guest's clipboard helper.
pub(crate) struct ToClipboard {
    pub(crate) port: SerialPort,
    /// The machine's own ID.
    pub(crate) machine: Option<u128>,
}

struct Again {
    process: u32,
    pipe: String,
    tried: Instant,
}

/// What the service put into this process for nothing but this program, and says so once.
fn own(handle: u64) -> OwnedHandle {
    // SAFETY: nothing else in here has it, as it's in the service's record alone.
    unsafe { OwnedHandle::from_raw_handle(handle as _) }
}

pub struct Link {
    stream: Stream,
    packets: Receiver<Result<Packet, String>>,
    arrived: Arc<Event>,
    /// Whether the other end has gone, and not only said what can't be understood.
    gone: Arc<AtomicBool>,
}

impl Link {
    /// Connects to the guest's screen and starts reading it.
    pub fn connect(vm: u128) -> Result<Self, String> {
        Self::connect_to(vm, GUEST_PORT, Duration::from_secs(5))
    }

    /// Connects to another of the guest's ports, as a Windows guest's session helper's.
    pub fn connect_to(vm: u128, port: u32, patience: Duration) -> Result<Self, String> {
        let stream = HvStream::connect(vm, port, patience)
            .map_err(|error| format!("connecting to the guest's port {port}: {error}"))?;
        Self::from_stream(stream)
    }

    /// A connection made elsewhere: the service connects the guest's sockets and hands them to
    /// the viewer, which may not connect to a VM itself.
    pub fn from_stream(stream: HvStream) -> Result<Self, String> {
        let mut reader = stream.clone();
        let Reading { packets, arrived, gone, .. } = read_packets(move |bytes| reader.read(bytes))?;
        Ok(Self { stream: Stream::Guest(stream), packets, arrived, gone })
    }

    /// The pipes of Guesthouse's own VMM, those that the service opened or by their names. A VMM without a
    /// container puts the pictures into the process that opened them, so it's the viewer that calls this. One that
    /// `only_looks` leaves the input to another.
    pub fn open_vmm(vmm: OwnVmm, only_looks: bool) -> Result<Self, String> {
        let (frames, input, memory, again, clipboard) = match vmm {
            OwnVmm::Open { frames, input, memory, clipboard, machine, helper: _ } => {
                let port = |pipe| SerialPort::from_opened(own(pipe));
                let (frames, input, clipboard) = (port(frames), input.map(port), clipboard.map(port));
                let input = input.filter(|_| !only_looks);
                let clipboard = clipboard.map(|port| ToClipboard { port, machine });
                (frames, input, Some(FrameMemory::map(&own(memory))?), None, clipboard)
            }
            OwnVmm::Input(input) => {
                drop(own(input));
                return Err("the service gave the VMM's keyboard without its screen".into());
            }
            OwnVmm::Named { process, frames, input } => {
                let end = Instant::now() + PLACE_PATIENCE;
                let open = |pipe: &str, what: &str| {
                    SerialPort::open_by(pipe, &[Server::Process(process)], end)
                        .map_err(|error| format!("the VMM's pipe for the {what}: {error}"))
                };
                let frames = open(&frames, "picture")?;
                let port = (!only_looks).then(|| open(&input, "keyboard and the pointer")).transpose()?;
                (frames, port, None, Some(Again { process, pipe: input, tried: Instant::now() }), None)
            }
        };
        let frames = Arc::new(frames);
        let input = input.map(VmmInput::start).transpose().map_err(|error| error.to_string())?;
        let port = Arc::clone(&frames);
        let Reading { packets, arrived, gone, reader } = read_packets(move |bytes| port.read(bytes))?;
        let picture = Cell::new(None);
        let pipes = VmmPipes { frames, reader: Some(reader), input, again, memory, picture, clipboard };
        Ok(Self { stream: Stream::Vmm(pipes), packets, arrived, gone })
    }

    /// Whether this has ended as the pipes of a VMM do whose guest restarts and gets another. A guest on Hyper-V keeps
    /// its VMM.
    pub fn may_have_a_next(&self) -> bool {
        matches!(self.stream, Stream::Vmm(_)) && self.gone.load(Ordering::SeqCst)
    }

    /// The way to the guest's clipboard helper, for the one window that has it.
    pub(crate) fn take_clipboard(&mut self) -> Option<ToClipboard> {
        match &mut self.stream {
            Stream::Guest(_) => None,
            Stream::Vmm(pipes) => pipes.clipboard.take(),
        }
    }

    /// Goes on with another pipe for the input that the service opened, as the VMM let go of the one before.
    /// Says whether it's in use.
    pub(crate) fn take_input(&mut self, vmm: OwnVmm) -> bool {
        // Any other is what the link was made of.
        let OwnVmm::Input(input) = vmm else { return false };
        let port = SerialPort::from_opened(own(input));
        let Stream::Vmm(pipes) = &mut self.stream else { return false };
        // One that only looks has none.
        if pipes.input.is_some() {
            pipes.input = VmmInput::start(port).ok().or(pipes.input.take());
        }
        pipes.input.as_ref().is_some_and(|input| !input.is_gone())
    }

    /// The same where this program opens it by itself, tried now and then without waiting.
    pub(crate) fn mend_input(&mut self) -> bool {
        let Stream::Vmm(VmmPipes { input: Some(input), again: Some(again), .. }) = &mut self.stream else {
            return false;
        };
        if !input.is_gone() || again.tried.elapsed() < BETWEEN_TRIES {
            return false;
        }
        again.tried = Instant::now();
        let port = SerialPort::open(&again.pipe, &[Server::Process(again.process)]);
        let Some(new) = port.ok().and_then(|port| VmmInput::start(port).ok()) else { return false };
        *input = new;
        true
    }

    /// Where the VMM puts the pictures, if that's no texture. A ring's handles are places in there then, and no
    /// handles of this process.
    pub fn memory(&self) -> Option<&FrameMemory> {
        match &self.stream {
            Stream::Guest(_) => None,
            Stream::Vmm(pipes) => pipes.memory.as_ref(),
        }
    }

    /// The own VMM's keyboard and pointer, for what a guest's session has no word for.
    pub(crate) fn vmm_input(&self) -> Option<&VmmInput> {
        match &self.stream {
            Stream::Guest(_) => None,
            Stream::Vmm(pipes) => pipes.input.as_ref(),
        }
    }

    /// Set when packets have come; [`Link::take`] then has them.
    pub fn arrived(&self) -> HANDLE {
        self.arrived.0
    }

    /// The packets that have come, and an `Err` once the stream has ended.
    pub fn take(&self) -> Vec<Result<Packet, String>> {
        let packets: Vec<_> = self.packets.try_iter().collect();
        if let Stream::Vmm(pipes) = &self.stream {
            let size = packets.iter().rev().find_map(|packet| match packet {
                Ok(Packet::Message(Message::Frame(frame))) => {
                    Some((frame.descriptor.width, frame.descriptor.height))
                }
                _ => None,
            });
            pipes.picture.set(size.or(pipes.picture.get()));
        }
        packets
    }

    /// To a VMM that has gone this sends nothing and is no error: what it still said comes first, and then its end
    /// ([`Link::take`]).
    pub fn send(&mut self, packets: Vec<Packet>) -> io::Result<()> {
        for packet in packets {
            match (&mut self.stream, packet) {
                (Stream::Guest(stream), packet) => stream.write_all(&packet.encode())?,
                (Stream::Vmm(pipes), Packet::Input(input)) => {
                    if let Some(to) = &pipes.input {
                        to.send(input, pipes.picture.get());
                    }
                }
                (Stream::Vmm(pipes), packet) => {
                    match pipes.frames.write_all_until(&packet.encode(), Instant::now() + WRITE_PATIENCE) {
                        Err(error) if error.raw_os_error().is_some_and(|code| GONE.contains(&code)) => {}
                        written => written?,
                    }
                }
            }
        }
        Ok(())
    }

    /// Closes a ring's handles once its textures are open, as the VMM makes new ones for each ring and leaves
    /// them to the viewer. A guest on Hyper-V keeps its own. Only those that `opened` may be given: the
    /// numbers come from the VMM, and another could be a handle of this program's.
    pub fn close_opened(&self, opened: impl Iterator<Item = u64>) {
        if matches!(&self.stream, Stream::Vmm(pipes) if pipes.memory.is_none()) {
            let mut handles: Vec<u64> = opened.collect();
            handles.sort_unstable();
            handles.dedup();
            for handle in handles {
                // SAFETY: a shared texture's handle, which nothing in this program keeps once it is opened.
                let _ = unsafe { CloseHandle(HANDLE(handle as _)) };
            }
        }
    }
}

impl Drop for Link {
    fn drop(&mut self) {
        match &mut self.stream {
            // Ends the reader's blocking read; it then finds the channel gone and returns.
            Stream::Guest(stream) => stream.close(),
            Stream::Vmm(pipes) => {
                if let Some(reader) = pipes.reader.take() {
                    stop(&pipes.frames, reader);
                }
            }
        }
    }
}

struct Reading {
    packets: Receiver<Result<Packet, String>>,
    arrived: Arc<Event>,
    gone: Arc<AtomicBool>,
    reader: JoinHandle<()>,
}

/// Starts the thread that takes packets out of what `read` gives.
fn read_packets(
    mut read: impl FnMut(&mut [u8]) -> io::Result<usize> + Send + 'static,
) -> Result<Reading, String> {
    // SAFETY: a new auto-reset event, owned by `Event`.
    let event = unsafe { CreateEventW(None, false, false, None) }.map_err(|error| error.to_string())?;
    let arrived = Arc::new(Event(event));
    let (sender, packets) = channel();
    let gone = Arc::new(AtomicBool::new(false));
    let (wake, has_gone) = (Arc::clone(&arrived), Arc::clone(&gone));
    let reader = thread::Builder::new()
        .name("guest screen reader".into())
        .spawn(move || {
            let mut incoming = Reassembly::default();
            let mut bytes = vec![0u8; 64 * 1024];
            let ended = loop {
                let read = match read(&mut bytes) {
                    Ok(read) if read > 0 => read,
                    end => {
                        // Before the word of it, for who takes that.
                        has_gone.store(true, Ordering::SeqCst);
                        break match end {
                            Ok(_) => "the guest closed the stream".to_owned(),
                            Err(error) => format!("reading: {error}"),
                        };
                    }
                };
                incoming.feed(&bytes[..read]);
                let mut broken = None;
                loop {
                    match incoming.take() {
                        Ok(Some(packet)) => {
                            if sender.send(Ok(packet)).is_err() {
                                return;
                            }
                        }
                        Ok(None) => break,
                        Err(error) => {
                            broken = Some(format!("the stream: {error}"));
                            break;
                        }
                    }
                }
                // SAFETY: the event lives while `wake` does.
                let _ = unsafe { SetEvent(wake.0) };
                if let Some(broken) = broken {
                    break broken;
                }
            };
            let _ = sender.send(Err(ended));
            // SAFETY: as above.
            let _ = unsafe { SetEvent(wake.0) };
        })
        .map_err(|error| error.to_string())?;
    Ok(Reading { packets, arrived, gone, reader })
}

#[cfg(test)]
pub(crate) mod tests;
