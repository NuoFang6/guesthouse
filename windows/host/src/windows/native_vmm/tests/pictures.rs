//! What a guest shows, as a viewer gets it from the VMM's memory, and keys typed at it. There is no window, and
//! no graphics card is opened: the pictures are read by the processor.

use super::super::Reach;
use super::*;
use guesthouse_frames_core::Format;
use guesthouse_frames_core::guest_view::{Change, GuestView};
use guesthouse_frames_core::input::Input;
use guesthouse_hcs::handles::{Rights, give};
use guesthouse_hcs::hvsock::handoff::OwnVmm;
use guesthouse_hcs::serial::{SerialPort, Server};
use guesthouse_mcp_core::encode::{EncodeOptions, FrameView, PixelFormat, encode_screenshot};
use guesthouse_screen_windows::link::Link;
use std::os::windows::io::AsHandle;

/// How long the first picture may take to come.
const FIRST: Duration = Duration::from_secs(20);

pub struct Picture {
    width: u32,
    height: u32,
    /// Four bytes for each pixel, and nothing between the rows.
    pixels: Vec<u8>,
}

impl Picture {
    pub fn save(&self, file: &Path) {
        let Self { width, height, ref pixels } = *self;
        let stride = width as usize * 4;
        let frame = FrameView { pixels, width, height, stride, format: PixelFormat::Bgrx8 };
        let options = EncodeOptions { format: "png", quality: 100, max_width: None };
        fs::write(file, encode_screenshot(frame, options).unwrap().bytes).unwrap();
    }

    pub fn size(&self) -> usize {
        self.width as usize * self.height as usize
    }

    /// How many pixels aren't what they are in `other`.
    pub fn unlike(&self, other: &Self) -> usize {
        if (self.width, self.height) != (other.width, other.height) {
            return self.size();
        }
        let both = self.pixels.chunks(4).zip(other.pixels.chunks(4));
        both.filter(|(one, two)| one[..3] != two[..3]).count()
    }

    /// How many colours it has, as an empty screen has one.
    pub fn colours(&self) -> usize {
        self.pixels.chunks(4).map(|pixel| &pixel[..3]).collect::<std::collections::HashSet<_>>().len()
    }
}

/// The viewer without its window.
pub struct Viewer {
    link: Link,
    view: GuestView,
    /// Where the VMM's pictures are in its memory.
    places: Vec<u64>,
}

impl Viewer {
    pub fn open(reach: &Reach) -> Self {
        let end = Instant::now() + FIRST;
        let this = std::process::id();
        let open = |pipe: &str| {
            let port = SerialPort::open_by(pipe, &[Server::Process(reach.process)], end).unwrap();
            give(port.as_handle(), this, Rights::Same).unwrap()
        };
        let memory = reach.memory.as_ref().expect("the VMM is in no container");
        let memory = give(memory.as_handle(), this, Rights::Read).unwrap();
        let input = Some(open(&reach.pipes.input));
        let vmm = OwnVmm::Open {
            frames: open(&reach.pipes.frames),
            input,
            memory,
            clipboard: None,
            helper: None,
            machine: None,
        };
        let format = Format { fourcc: u32::from_le_bytes(*b"XR24"), modifier: 0 };
        Self {
            link: Link::open_vmm(vmm, false).unwrap(),
            view: GuestView::new(vec![format], 60_000, None),
            places: Vec::new(),
        }
    }

    /// Watches for `time`, and longer if nothing has come yet, and has the last picture then.
    pub fn watch(&mut self, time: Duration) -> Picture {
        let (started, mut last) = (Instant::now(), None);
        loop {
            for packet in self.link.take() {
                if let Change::Buffers { handles, .. } = self.view.take(packet.unwrap()).unwrap() {
                    self.places = handles;
                }
            }
            if let Some(frame) = self.view.next_frame() {
                let shape = frame.descriptor;
                let place = self.places[frame.slot as usize];
                let copy = self.link.memory().unwrap().copy(place, &shape).unwrap();
                self.view.shown(frame);
                let row = shape.width as usize * 4;
                let rows = copy.chunks(shape.stride as usize).take(shape.height as usize);
                let pixels = rows.flat_map(|there| &there[..row]).copied().collect();
                last = Some(Picture { width: shape.width, height: shape.height, pixels });
            }
            self.link.send(self.view.outgoing()).unwrap();
            if started.elapsed() > time
                && let Some(last) = last.take()
            {
                return last;
            }
            assert!(started.elapsed() < time + FIRST, "no picture came");
            thread::sleep(Duration::from_millis(10));
        }
    }

    /// Presses the keys one after the other, by Linux' numbers for them.
    pub fn types(&mut self, keys: &[u32]) {
        for &code in keys {
            for down in [true, false] {
                self.view.input(Input::Key { code, down });
            }
        }
        self.link.send(self.view.outgoing()).unwrap();
    }
}
