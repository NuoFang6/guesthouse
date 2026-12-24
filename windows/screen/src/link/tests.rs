//! The test serves the VMM's pipes itself, and shares textures as the VMM does.

use super::*;
use std::fs::File;
use std::io::BufReader;
use std::os::windows::io::{AsHandle, FromRawHandle};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc::Sender;

use guesthouse_basics::capped_line::read_capped_line;
use guesthouse_frames_core::guest_view::{Change, GuestView};
use guesthouse_frames_core::input::{BUTTON_LEFT, Input};
use guesthouse_frames_core::memory::PLACE;
use guesthouse_frames_core::wire::Handles;
use guesthouse_frames_core::{Colour, Descriptor, Format, Frame, Ring};
use guesthouse_hcs::handles::{Rights, give};
use serde_json::{Value, json};
use windows::Win32::Foundation::GetHandleInformation;
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_SHADER_RESOURCE, D3D11_RESOURCE_MISC_SHARED, D3D11_RESOURCE_MISC_SHARED_NTHANDLE,
    D3D11_SUBRESOURCE_DATA, D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT, ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};
use windows::Win32::Graphics::Dxgi::{DXGI_SHARED_RESOURCE_READ, IDXGIResource1};
use windows::Win32::Storage::FileSystem::PIPE_ACCESS_DUPLEX;
use windows::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE,
};
use windows::core::{HSTRING, Interface};

use crate::d3d::Device;
use crate::frame_memory::tests::{Painter, rows};

pub(crate) const LIMIT: Duration = Duration::from_secs(10);
const XRGB: Format = Format { fourcc: u32::from_le_bytes(*b"XR24"), modifier: 0 };

/// A pipe of this process with one place, under a name that no other test has. Its client is waited for with
/// [`Served::client`].
pub(crate) struct Served {
    pub(crate) name: String,
    pipe: File,
}

impl Served {
    pub(crate) fn new() -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let tag = format!("{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::SeqCst));
        let name = format!(r"\\.\pipe\guesthouse-link-test-{tag}");
        // SAFETY: the name ends in a zero, and the pipe gets the default security.
        let pipe = unsafe {
            CreateNamedPipeW(
                &HSTRING::from(name.as_str()),
                PIPE_ACCESS_DUPLEX,
                PIPE_TYPE_BYTE | PIPE_REJECT_REMOTE_CLIENTS,
                1,
                4096,
                4096,
                0,
                None,
            )
        };
        assert!(!pipe.is_invalid(), "{}", io::Error::last_os_error());
        // SAFETY: Windows just gave the handle, and nothing else owns it.
        Self { name, pipe: unsafe { File::from_raw_handle(pipe.0) } }
    }

    pub(crate) fn client(self) -> File {
        use std::os::windows::io::AsRawHandle;
        // SAFETY: the pipe is this one's, without overlapped I/O. One that came first is an error that is a
        // client all the same.
        let _ = unsafe { ConnectNamedPipe(HANDLE(self.pipe.as_raw_handle()), None) };
        self.pipe
    }
}

/// Answers every command of the client as the VMM does, and passes each on.
pub(crate) fn answer_all(pipe: File, commands: &Sender<Value>) {
    let mut to = pipe.try_clone().unwrap();
    to.write_all(b"{\"QMP\": {}}\r\n").unwrap();
    let mut from = BufReader::new(pipe);
    while let Ok(Some(line)) = read_capped_line(&mut from, 1 << 16) {
        let _ = commands.send(serde_json::from_str(&line).unwrap());
        // An event comes whenever it likes, and is no answer.
        let _ = to.write_all(b"{\"event\": \"RESET\"}\n{\"return\": {}}\n");
    }
}

fn vmm(frames: &Served, input: &str) -> OwnVmm {
    OwnVmm::Named { process: std::process::id(), frames: frames.name.clone(), input: input.into() }
}

fn picture(slot: u32, width: u32, height: u32) -> Packet {
    let colour = Colour { primaries: 1, transfer: 13, matrix: 0, full_range: true };
    let descriptor = Descriptor { width, height, stride: width * 4, offset: 0, format: XRGB, colour };
    Packet::Message(Message::Frame(Frame { generation: 1, slot, sequence: 1, descriptor }))
}

/// What the link has got, as soon as it's something.
fn next(link: &Link) -> Vec<Result<Packet, String>> {
    let started = Instant::now();
    loop {
        let packets = link.take();
        if !packets.is_empty() {
            return packets;
        }
        assert!(started.elapsed() < LIMIT, "nothing came");
        thread::sleep(Duration::from_millis(1));
    }
}

/// A texture of one colour and the handle it's shared by.
fn shared(device: &Device, colour: u32) -> (ID3D11Texture2D, u64) {
    let (width, height) = (64u32, 32u32);
    let pixels = vec![colour; (width * height) as usize];
    let description = D3D11_TEXTURE2D_DESC {
        Width: width,
        Height: height,
        MipLevels: 1,
        ArraySize: 1,
        Format: DXGI_FORMAT_B8G8R8A8_UNORM,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Usage: D3D11_USAGE_DEFAULT,
        BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
        CPUAccessFlags: 0,
        MiscFlags: (D3D11_RESOURCE_MISC_SHARED_NTHANDLE.0 | D3D11_RESOURCE_MISC_SHARED.0) as u32,
    };
    let data = D3D11_SUBRESOURCE_DATA {
        pSysMem: pixels.as_ptr().cast(),
        SysMemPitch: width * 4,
        SysMemSlicePitch: 0,
    };
    let mut texture: Option<ID3D11Texture2D> = None;
    // SAFETY: the pixels are as many as the description says, and outlive the call.
    unsafe {
        device.device.CreateTexture2D(&description, Some(&data), Some(&mut texture)).unwrap();
        device.context.Flush();
        let texture = texture.unwrap();
        let resource: IDXGIResource1 = texture.cast().unwrap();
        let handle = resource.CreateSharedHandle(None, DXGI_SHARED_RESOURCE_READ.0, None).unwrap();
        (texture, handle.0 as u64)
    }
}

fn is_open(handle: u64) -> bool {
    let mut flags = 0;
    // SAFETY: Windows checks the handle, and `flags` is a place for the answer.
    unsafe { GetHandleInformation(HANDLE(handle as _), &mut flags) }.is_ok()
}

#[test]
fn the_vmms_pictures_are_shown_and_their_handles_do_not_pile_up() {
    let device = Device::for_tests();
    let frames = Served::new();
    let mut link = Link::open_vmm(vmm(&frames, ""), true).unwrap();
    let mut server = frames.client();
    let mut view = GuestView::new(vec![XRGB], 60_000, None);
    link.send(view.outgoing()).unwrap();
    let mut said = [0; 4096];
    let length = server.read(&mut said).unwrap();
    let mut heard = Reassembly::default();
    heard.feed(&said[..length]);
    assert!(matches!(heard.take(), Ok(Some(Packet::Message(Message::Hello(_))))));

    let (red, green) = (shared(&device, 0xffff_0000), shared(&device, 0xff00_ff00));
    // Of this program's own, which a VMM that lies could name.
    let not_a_texture = File::open(std::env::current_exe().unwrap()).unwrap();
    let not_a_texture_handle = std::os::windows::io::AsRawHandle::as_raw_handle(&not_a_texture) as u64;
    let handles = [red.1, green.1, not_a_texture_handle];
    let ring = Ring { generation: 1, slots: 3, size: 64 * 4 * 32 };
    for packet in [
        Packet::Message(Message::Ring(ring)),
        Packet::Handles(Handles { generation: 1, handles: handles.to_vec() }),
        picture(1, 64, 32),
    ] {
        server.write_all(&packet.encode()).unwrap();
    }
    let mut pictures = Vec::new();
    let started = Instant::now();
    let frame = loop {
        assert!(started.elapsed() < LIMIT, "no picture came");
        for packet in link.take() {
            if let Ok(Change::Buffers { handles, .. }) = view.take(packet.unwrap()) {
                pictures = handles.iter().map(|handle| device.open(*handle).ok()).collect();
                let opened = handles.iter().zip(&pictures).filter(|(_, picture)| picture.is_some());
                link.close_opened(opened.map(|(&handle, _)| handle));
            }
        }
        if let Some(frame) = view.next_frame() {
            break frame;
        }
    };
    assert_eq!(handles.map(is_open), [false, false, true]);
    let shown = device.pixels(pictures[frame.slot as usize].as_ref().unwrap()).unwrap();
    assert!(shown.0.chunks(4).all(|pixel| pixel[..3] == [0, 0xff, 0]), "the slot named is the green one");
    assert_eq!((shown.1, shown.2), (64, 32));
}

#[test]
fn the_keyboard_and_the_pointer_go_to_the_input_pipe_and_the_rest_to_the_other() {
    let (frames, input) = (Served::new(), Served::new());
    let mut link = Link::open_vmm(vmm(&frames, &input.name), false).unwrap();
    let mut server = frames.client();
    let (sender, commands) = channel();
    let serving = thread::spawn(move || answer_all(input.client(), &sender));
    assert_eq!(commands.recv_timeout(LIMIT).unwrap(), json!({"execute": "qmp_capabilities"}));
    assert_eq!(commands.recv_timeout(LIMIT).unwrap(), json!({"execute": "query-mice"}));
    // Of a picture that is 200 wide and 100 high.
    server.write_all(&picture(0, 200, 100).encode()).unwrap();
    next(&link);
    let mut view = GuestView::new(vec![XRGB], 60_000, None);
    // A press before the answer to the greeting is read is dropped.
    let started = Instant::now();
    let pressed = loop {
        assert!(started.elapsed() < LIMIT, "it never answered");
        view.input(Input::Button { code: BUTTON_LEFT, down: true });
        link.send(view.outgoing()).unwrap();
        if let Ok(command) = commands.recv_timeout(Duration::from_millis(20)) {
            break command;
        }
    };
    let left = json!({"type": "btn", "data": {"button": "left", "down": true}});
    assert_eq!(pressed, json!({"execute": "input-send-event", "arguments": {"events": [left]}}));

    view.input(Input::MoveTo { x: 100.0, y: 0.0 });
    link.send(view.outgoing()).unwrap();
    let moved = commands.recv_timeout(LIMIT).unwrap();
    let axis = |axis: &str, value: u32| json!({"type": "abs", "data": {"axis": axis, "value": value}});
    assert_eq!(moved["arguments"]["events"], json!([axis("x", 16465), axis("y", 164)]));

    // The other pipe got what the view says besides, and no word of the input.
    let mut heard = Reassembly::default();
    let mut said = [0; 4096];
    let length = server.read(&mut said).unwrap();
    heard.feed(&said[..length]);
    let said: Vec<_> = std::iter::from_fn(|| heard.take().unwrap()).collect();
    assert!(matches!(said[0], Packet::Message(Message::Hello(_))), "{said:?}");
    assert!(!said.iter().any(|packet| matches!(packet, Packet::Input(_))), "{said:?}");
    drop(link);
    serving.join().unwrap();
}

#[test]
fn a_link_ends_while_the_vmm_says_nothing_and_a_pipe_of_another_process_is_let_go() {
    let (frames, input) = (Served::new(), Served::new());
    let link = Link::open_vmm(vmm(&frames, &input.name), false).unwrap();
    let ends = [frames.client(), input.client()];
    let (sender, over) = channel();
    thread::spawn(move || {
        drop(link);
        // A thread that went on would hold its pipe, and the VMM would go on serving it.
        for mut end in ends {
            let _ = end.read_to_end(&mut Vec::new());
        }
        sender.send(()).unwrap();
    });
    over.recv_timeout(LIMIT).expect("the link's threads go on");

    let frames = Served::new();
    let other = OwnVmm::Named { process: 4, frames: frames.name.clone(), input: String::new() };
    let refused = Link::open_vmm(other, true).err().expect("it took the pipe of another");
    assert!(refused.contains("picture") && refused.contains("process 4"), "{refused}");
}

/// As the service does it for a VMM in its container: it opens both pipes, and puts them and the memory into the
/// viewer's process, which is this one here.
#[test]
fn pictures_come_from_memory_over_a_pipe_that_the_service_opened() {
    let (frames, input) = (Served::new(), Served::new());
    let painter = Painter::new();
    let this = std::process::id();
    let given = |pipe: &str| {
        let pipe = SerialPort::open(pipe, &[Server::Process(this)]).unwrap();
        give(pipe.as_handle(), this, Rights::Same).unwrap()
    };
    let memory = give(painter.for_viewer().as_handle(), this, Rights::Same).unwrap();
    let (frames_there, input_there) = (given(&frames.name), given(&input.name));
    let vmm = OwnVmm::Open {
        frames: frames_there,
        input: Some(input_there),
        memory,
        clipboard: None,
        machine: None,
        helper: None,
    };
    let mut link = Link::open_vmm(vmm, true).unwrap();
    // It only looks, so nothing holds the other pipe.
    assert_eq!(input.client().read(&mut [0]).unwrap_or(0), 0);

    let mut server = frames.client();
    let mut view = GuestView::new(vec![XRGB], 60_000, None);
    link.send(view.outgoing()).unwrap();
    let places = [PLACE as u64, 0, 2 * PLACE as u64];
    let rows = rows(5, 32, 64 * 4);
    painter.paint(places[2], &rows);
    let ring = Ring { generation: 1, slots: 3, size: 64 * 4 * 32 };
    for packet in [
        Packet::Message(Message::Ring(ring)),
        Packet::Handles(Handles { generation: 1, handles: places.to_vec() }),
        picture(2, 64, 32),
    ] {
        server.write_all(&packet.encode()).unwrap();
    }
    let started = Instant::now();
    let mut told = Vec::new();
    let frame = loop {
        assert!(started.elapsed() < LIMIT, "no picture came");
        for packet in link.take() {
            if let Ok(Change::Buffers { handles, .. }) = view.take(packet.unwrap()) {
                told = handles;
            }
        }
        if let Some(frame) = view.next_frame() {
            break frame;
        }
    };
    assert_eq!(told, places);
    // They are no handles of this program, whatever has the same number.
    let own = File::open(std::env::current_exe().unwrap()).unwrap();
    let number = std::os::windows::io::AsRawHandle::as_raw_handle(&own) as u64;
    link.close_opened([number].into_iter());
    assert!(is_open(number));
    let seen = link.memory().unwrap().copy(told[frame.slot as usize], &frame.descriptor).unwrap();
    assert!(seen == rows, "another picture");
}

fn wait_until(mut is_so: impl FnMut() -> bool) {
    let started = Instant::now();
    while !is_so() {
        assert!(started.elapsed() < LIMIT, "it never happened");
        thread::sleep(Duration::from_millis(1));
    }
}

fn press(link: &mut Link) {
    link.send(vec![Packet::Input(Input::Key { code: 30, down: true })]).unwrap();
}

/// Answers what the link says first, and has a key come out of the pipe.
fn type_on(link: &mut Link, mut pipe: &File) {
    pipe.write_all(b"{\"QMP\": {}}\n").unwrap();
    let mut from = BufReader::new(pipe);
    for wanted in ["qmp_capabilities", "query-mice", "input-send-event"] {
        if wanted == "input-send-event" {
            link.vmm_input().unwrap().ready(LIMIT).unwrap();
            press(link);
        }
        let line = read_capped_line(&mut from, 1 << 16).unwrap().unwrap();
        assert!(line.contains(wanted), "{line}");
        pipe.write_all(b"{\"return\": {}}\n").unwrap();
    }
}

#[test]
fn the_input_goes_on_over_another_pipe_once_the_vmm_has_let_go_of_the_first() {
    let (frames, first) = (Served::new(), Served::new());
    let name = first.name.clone();
    let mut link = Link::open_vmm(vmm(&frames, &name), false).unwrap();
    let pipe = first.client();
    type_on(&mut link, &pipe);
    assert!(!link.mend_input(), "nothing is wrong with it");
    // SAFETY: the pipe is this test's.
    unsafe { DisconnectNamedPipe(HANDLE(std::os::windows::io::AsRawHandle::as_raw_handle(&pipe))) }.unwrap();
    // It notices with the next key.
    wait_until(|| {
        press(&mut link);
        link.vmm_input().unwrap().is_gone()
    });
    // By its name, where this program may open it.
    let again = thread::spawn(move || Served { name, pipe }.client());
    wait_until(|| link.mend_input());
    type_on(&mut link, &again.join().unwrap());
    // And one that the service opened.
    let third = Served::new();
    let this = std::process::id();
    let port = SerialPort::open(&third.name, &[Server::Process(this)]).unwrap();
    let given = give(port.as_handle(), this, Rights::Same).unwrap();
    drop(port);
    assert!(link.take_input(OwnVmm::Input(given)));
    type_on(&mut link, &third.client());
    // A record of another kind changes nothing.
    assert!(!link.take_input(vmm(&frames, "")));
}

#[test]
fn a_vmm_that_goes_is_the_end_of_the_link() {
    let frames = Served::new();
    let link = Link::open_vmm(vmm(&frames, ""), true).unwrap();
    assert!(!link.may_have_a_next());
    drop(frames.client());
    assert_eq!(next(&link), [Err("the guest closed the stream".to_owned())]);
    assert!(link.may_have_a_next());
}

/// What the VMM still said comes first, and a word to it meanwhile isn't what ends the window.
#[test]
fn a_word_to_a_vmm_that_has_gone_is_no_error_and_its_last_packets_are_there() {
    let frames = Served::new();
    let mut link = Link::open_vmm(vmm(&frames, ""), true).unwrap();
    let mut server = frames.client();
    server.write_all(&picture(0, 64, 32).encode()).unwrap();
    let mut packets = next(&link);
    drop(server);
    let mut view = GuestView::new(vec![XRGB], 60_000, None);
    link.send(view.outgoing()).unwrap();
    while packets.last().is_some_and(Result::is_ok) {
        packets.extend(next(&link));
    }
    assert!(matches!(packets[..], [Ok(Packet::Message(Message::Frame(_))), Err(_)]), "{packets:?}");
    link.send(view.outgoing()).unwrap();
}

#[test]
fn a_vmm_that_says_what_cannot_be_understood_gets_no_next() {
    let frames = Served::new();
    let link = Link::open_vmm(vmm(&frames, ""), true).unwrap();
    let mut server = frames.client();
    server.write_all(&[0xff; 64]).unwrap();
    let said = next(&link);
    assert!(matches!(&said[..], [Err(error)] if error.starts_with("the stream: ")), "{said:?}");
    assert!(!link.may_have_a_next());
}
