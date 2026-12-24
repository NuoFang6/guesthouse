// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Virtual USB 2.0 High-Speed UVC 1.0 camera (`VID=0x46f4`, `PID=0x4743`) attached to xHCI
//! Port 3 and fed by raw `640x480` YUY2 frames (`614_400` bytes) over `<run_dir>/camera.sock`, or on Windows
//! from a helper that has the PC's camera only while the guest waits for pictures.
//!
//! Uses a Bulk IN streaming endpoint (`EP 0x81`, `wMaxPacketSize = 512`) so idle guests cause
//! zero polling wakeups and never require an isochronous microframe timer.

#[cfg(windows)]
mod link;
#[cfg(unix)]
mod socket;

#[cfg(windows)]
pub use link::CameraLink;
#[cfg(unix)]
pub use socket::CameraSocketServer;

use super::device::{
    ControlResult, DESC_CONFIG, DESC_DEVICE, DESC_ENDPOINT, DESC_INTERFACE, DESC_STRING, REQ_GET_DESCRIPTOR,
    SetupPacket, TransferResult, UsbDevice, handle_common_standard_control, string_descriptor,
};
use super::regs::SPEED_HIGH;
#[cfg(windows)]
use std::thread::Thread;

pub(super) const CAMERA_WIDTH: u16 = 640;
pub(super) const CAMERA_HEIGHT: u16 = 480;
pub(super) const CAMERA_FRAME_BYTES: usize = (CAMERA_WIDTH as usize) * (CAMERA_HEIGHT as usize) * 2;
const FRAME_INTERVAL_100NS: u32 = 1_000_000; // 10 fps in 100 ns UVC units
const FRAME_BIT_RATE: u32 = (CAMERA_FRAME_BYTES as u32) * 8 * 10;
const BULK_MAX_PACKET: u16 = 512;
/// What the camera says is the most in one payload, header and all. Linux makes a transfer of each, and has at most 32
/// packets in one. With one packet in each, a picture is more than a thousand transfers, and there is about one
/// picture a second.
const PAYLOAD_BYTES: usize = 32 * BULK_MAX_PACKET as usize;
const PROBE_LEN: usize = 26; // UVC 1.0 uncompressed probe/commit struct

// UVC class-specific descriptors & requests.
const DESC_IAD: u8 = 0x0b;
const DESC_CS_INTERFACE: u8 = 0x24;

const UVC_SET_CUR: u8 = 0x01;
const UVC_GET_CUR: u8 = 0x81;
const UVC_GET_MIN: u8 = 0x82;
const UVC_GET_MAX: u8 = 0x83;
const UVC_GET_RES: u8 = 0x84;
const UVC_GET_LEN: u8 = 0x85;
const UVC_GET_INFO: u8 = 0x86;
const UVC_GET_DEF: u8 = 0x87;
const UVC_VS_PROBE: u16 = 0x0100;
const UVC_VS_COMMIT: u16 = 0x0200;
const UVC_VC_REQUEST_ERROR: u16 = 0x0200;

const CAMERA_STRINGS: &[&str] = &["Guesthouse", "Guesthouse Camera", "1"];

fn build_device_desc() -> Vec<u8> {
    vec![
        18,
        DESC_DEVICE,
        0x00,
        0x02, // bcdUSB 2.00
        0xef, // Miscellaneous Device Class
        0x02, // Common Class
        0x01, // Interface Association Descriptor
        64,   // bMaxPacketSize0
        0xf4,
        0x46, // idVendor 0x46f4
        0x43,
        0x47, // idProduct 0x4743
        0x00,
        0x01, // bcdDevice 1.00
        1,
        2,
        3,
        1, // bNumConfigurations
    ]
}

fn build_config_desc() -> Vec<u8> {
    let w = CAMERA_WIDTH.to_le_bytes();
    let h = CAMERA_HEIGHT.to_le_bytes();
    let br = FRAME_BIT_RATE.to_le_bytes();
    let fb = (CAMERA_FRAME_BYTES as u32).to_le_bytes();
    let fi = FRAME_INTERVAL_100NS.to_le_bytes();
    let clk = 48_000_000u32.to_le_bytes();
    let pkt = BULK_MAX_PACKET.to_le_bytes();
    // 9 (cfg) + 8 (IAD) + 9 (VC) + 40 (VC CS) + 9 (VS) + 77 (VS CS) + 7 (EP) = 159 bytes.
    let total_len: u16 = 9 + 8 + 9 + 40 + 9 + 77 + 7;
    let tl = total_len.to_le_bytes();

    vec![
        // Configuration Descriptor (9)
        9,
        DESC_CONFIG,
        tl[0],
        tl[1],
        2,    // bNumInterfaces
        1,    // bConfigurationValue
        0,    // iConfiguration
        0x80, // bus-powered
        50,   // bMaxPower (100 mA)
        // Interface Association Descriptor (8)
        8,
        DESC_IAD,
        0,
        2,
        0x0e, // Video
        0x03, // Video Interface Collection
        0x00,
        2,
        // Video Control Interface 0 (9)
        9,
        DESC_INTERFACE,
        0,
        0,
        0,
        0x0e,
        0x01,
        0x00,
        0,
        // VC Header (13)
        13,
        DESC_CS_INTERFACE,
        0x01,
        0x00,
        0x01, // UVC 1.00
        40,
        0, // wTotalLength (13 + 18 + 9 = 40)
        clk[0],
        clk[1],
        clk[2],
        clk[3],
        1, // bInCollection
        1, // baInterfaceNr(1) = VS interface 1
        // Camera Input Terminal 1 (18)
        18,
        DESC_CS_INTERFACE,
        0x02,
        1,
        0x01,
        0x02, // ITT_CAMERA
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        3, // bControlSize
        0,
        0,
        0,
        // Streaming Output Terminal 2 (9)
        9,
        DESC_CS_INTERFACE,
        0x03,
        2,
        0x01,
        0x01, // TT_STREAMING
        0,
        1, // bSourceID = 1
        0,
        // Video Streaming Interface 1, Alt 0, Bulk IN EP 0x81 (9)
        9,
        DESC_INTERFACE,
        1,
        0,
        1, // bNumEndpoints
        0x0e,
        0x02,
        0x00,
        0,
        // VS Input Header (14)
        14,
        DESC_CS_INTERFACE,
        0x01,
        1, // bNumFormats
        77,
        0,    // wTotalLength (14 + 27 + 30 + 6 = 77)
        0x81, // bEndpointAddress
        0,
        2, // bTerminalLink
        0,
        0,
        0,
        1,
        0,
        // VS Uncompressed Format: YUY2 (27)
        27,
        DESC_CS_INTERFACE,
        0x04,
        1, // bFormatIndex
        1, // bNumFrameDescriptors
        b'Y',
        b'U',
        b'Y',
        b'2',
        0x00,
        0x00,
        0x10,
        0x00,
        0x80,
        0x00,
        0x00,
        0xaa,
        0x00,
        0x38,
        0x9b,
        0x71,
        16, // bBitsPerPixel
        1,  // bDefaultFrameIndex
        0,
        0,
        0,
        0,
        // VS Uncompressed Frame: 640x480 @ 10 fps (30)
        30,
        DESC_CS_INTERFACE,
        0x05,
        1, // bFrameIndex
        0, // bmCapabilities
        w[0],
        w[1],
        h[0],
        h[1],
        br[0],
        br[1],
        br[2],
        br[3],
        br[0],
        br[1],
        br[2],
        br[3],
        fb[0],
        fb[1],
        fb[2],
        fb[3],
        fi[0],
        fi[1],
        fi[2],
        fi[3],
        1, // bFrameIntervalType = discrete (1)
        fi[0],
        fi[1],
        fi[2],
        fi[3],
        // VS Color Matching (6)
        6,
        DESC_CS_INTERFACE,
        0x0d,
        1,
        1,
        4,
        // Endpoint Descriptor: Bulk IN 0x81 (7)
        7,
        DESC_ENDPOINT,
        0x81,
        0x02, // Bulk
        pkt[0],
        pkt[1],
        0,
    ]
}

fn build_probe_reply() -> Vec<u8> {
    let mut reply = vec![0u8; PROBE_LEN];
    reply[0..2].copy_from_slice(&1u16.to_le_bytes()); // bmHint: frame interval fixed
    reply[2] = 1; // bFormatIndex
    reply[3] = 1; // bFrameIndex
    reply[4..8].copy_from_slice(&FRAME_INTERVAL_100NS.to_le_bytes());
    reply[18..22].copy_from_slice(&(CAMERA_FRAME_BYTES as u32).to_le_bytes());
    reply[22..26].copy_from_slice(&(PAYLOAD_BYTES as u32).to_le_bytes());
    reply
}

/// Triple-buffered virtual UVC 1.0 camera (`EP 0x81` Bulk IN).
pub(super) struct UsbUvcCamera {
    config_value: u8,
    request_error: u8,
    latest: Option<Vec<u8>>,
    sending: Vec<u8>,
    sent: usize,
    streaming: bool,
    fid: u8,
    /// Who brings the pictures, to be woken when the guest waits for one.
    #[cfg(windows)]
    brings: Option<Thread>,
    /// Whether the guest took some of a picture since somebody asked.
    #[cfg(windows)]
    took: bool,
}

impl UsbUvcCamera {
    pub(super) fn new() -> Self {
        Self {
            config_value: 0,
            request_error: 0,
            latest: None,
            sending: Vec::new(),
            sent: 0,
            streaming: false,
            fid: 0,
            #[cfg(windows)]
            brings: None,
            #[cfg(windows)]
            took: false,
        }
    }

    /// Whether the guest took some of a picture since this was asked last.
    #[cfg(windows)]
    pub(super) fn took_some(&mut self) -> bool {
        std::mem::take(&mut self.took)
    }

    /// Names the thread that brings the pictures. It outlasts resets of the guest.
    #[cfg(windows)]
    pub(super) fn wakes(&mut self, thread: Option<Thread>) {
        self.brings = thread;
    }

    /// Whether the guest has set it up, without which it means no camera.
    #[cfg(windows)]
    pub(super) fn is_configured(&self) -> bool {
        self.config_value != 0
    }

    /// Replace the pending complete YUY2 frame without interrupting an in-flight frame.
    pub(super) fn push_frame(&mut self, frame: Vec<u8>) {
        if frame.len() == CAMERA_FRAME_BYTES {
            self.latest = Some(frame);
        }
    }

    /// Reset streaming state on disconnect or configuration change.
    pub(super) fn clear_stream(&mut self) {
        self.latest = None;
        self.sending.clear();
        self.sent = 0;
        self.streaming = false;
    }

    fn handle_uvc_control(&mut self, setup: SetupPacket, data_out: &[u8]) -> ControlResult {
        if setup.w_index == 0 && setup.w_value == UVC_VC_REQUEST_ERROR {
            return match (setup.bm_request_type, setup.b_request) {
                (0xa1, UVC_GET_CUR) => {
                    let err = self.request_error;
                    self.request_error = 0;
                    ControlResult::DataIn(vec![err])
                }
                (0xa1, UVC_GET_INFO) => ControlResult::DataIn(vec![1]),
                _ => {
                    self.request_error = 0x07;
                    ControlResult::Stall
                }
            };
        }
        if setup.w_index == 1 && (setup.w_value == UVC_VS_PROBE || setup.w_value == UVC_VS_COMMIT) {
            return match (setup.bm_request_type, setup.b_request) {
                (0x21, UVC_SET_CUR) => {
                    if data_out.len() >= PROBE_LEN
                        && (setup.w_value == UVC_VS_PROBE || (data_out[2] == 1 && data_out[3] == 1))
                    {
                        ControlResult::Ack
                    } else {
                        self.request_error = 0x07;
                        ControlResult::Stall
                    }
                }
                (0xa1, UVC_GET_LEN) => ControlResult::DataIn((PROBE_LEN as u16).to_le_bytes().to_vec()),
                (0xa1, UVC_GET_INFO) => ControlResult::DataIn(vec![3]),
                (0xa1, UVC_GET_RES) => ControlResult::DataIn(vec![0u8; PROBE_LEN]),
                (0xa1, UVC_GET_MIN | UVC_GET_MAX | UVC_GET_DEF | UVC_GET_CUR) => {
                    ControlResult::DataIn(build_probe_reply())
                }
                _ => {
                    self.request_error = 0x07;
                    ControlResult::Stall
                }
            };
        }
        self.request_error = 0x07;
        ControlResult::Stall
    }
}

impl UsbDevice for UsbUvcCamera {
    fn speed(&self) -> u32 {
        SPEED_HIGH
    }

    fn reset(&mut self) {
        self.config_value = 0;
        self.request_error = 0;
        self.clear_stream();
    }

    fn handle_control(&mut self, setup: SetupPacket, data_out: &[u8]) -> ControlResult {
        if let Some(res) = handle_common_standard_control(setup, &mut self.config_value) {
            if self.config_value == 0 {
                self.clear_stream();
            }
            return res;
        }
        match (setup.bm_request_type & 0x60, setup.b_request) {
            (0x00, REQ_GET_DESCRIPTOR) => match setup.desc_type() {
                DESC_DEVICE => ControlResult::DataIn(build_device_desc()),
                DESC_CONFIG => ControlResult::DataIn(build_config_desc()),
                DESC_STRING => string_descriptor(setup.desc_index(), CAMERA_STRINGS)
                    .map_or(ControlResult::Stall, ControlResult::DataIn),
                _ => ControlResult::Stall,
            },
            (0x20, _) => self.handle_uvc_control(setup, data_out),
            _ => ControlResult::Stall,
        }
    }

    fn handle_transfer(&mut self, ep_addr: u8, _data_out: &[u8], max_in_len: usize) -> TransferResult {
        if ep_addr != 0x81 {
            return TransferResult::Stall;
        }
        if max_in_len <= 2 {
            return TransferResult::Nak;
        }
        if !self.streaming {
            let Some(frame) = self.latest.take() else {
                #[cfg(windows)]
                if let Some(thread) = &self.brings {
                    thread.unpark();
                }
                return TransferResult::Nak;
            };
            self.sending = frame;
            self.sent = 0;
            self.streaming = true;
            self.fid ^= 1;
        }
        let payload_cap = max_in_len - 2;
        let rem = self.sending.len().saturating_sub(self.sent);
        let n = rem.min(payload_cap);
        let mut flags = 0x80 | self.fid; // EOH | FID
        if self.sent + n >= self.sending.len() {
            flags |= 0x02; // EOF
            self.streaming = false;
        }
        let mut out = Vec::with_capacity(2 + n);
        out.push(2); // bHeaderLength
        out.push(flags);
        out.extend_from_slice(&self.sending[self.sent..self.sent + n]);
        self.sent += n;
        #[cfg(windows)]
        {
            self.took = true;
        }
        TransferResult::Complete(out)
    }
}
