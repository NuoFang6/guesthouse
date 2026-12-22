// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Mock-backend tests for `usb-helper` wire framing, lifecycle, and handle cleanup.

use std::sync::{Arc, Mutex};

use super::helper::{UsbHelperConfig, UsbHelperServer};
use super::proto::{MAX_USB_MSG_BYTES, UsbRequest, UsbResponse, read_frame};
use super::{UsbControlReply, UsbDeviceSpeed, UsbHelperClient, UsbHostBackend, UsbTransferReply};

#[derive(Default)]
struct MockState {
    opened: Vec<(u32, String, u16, u16)>,
    closed: Vec<u32>,
    reset_count: usize,
    nak_once: bool,
}

struct MockBackend {
    st: Mutex<MockState>,
}

impl MockBackend {
    fn new() -> Self {
        Self { st: Mutex::new(MockState { nak_once: true, ..Default::default() }) }
    }
}

impl UsbHostBackend for MockBackend {
    fn open(
        &self,
        device_id: &str,
        vendor_id: u16,
        product_id: u16,
    ) -> Result<(u32, UsbDeviceSpeed), String> {
        let mut st = self.st.lock().unwrap();
        let handle = (st.opened.len() as u32) + 1;
        st.opened.push((handle, device_id.to_owned(), vendor_id, product_id));
        Ok((handle, UsbDeviceSpeed::Super))
    }

    fn close(&self, handle: u32) {
        self.st.lock().unwrap().closed.push(handle);
    }

    fn reset(&self, _handle: u32) -> Result<(), String> {
        self.st.lock().unwrap().reset_count += 1;
        Ok(())
    }

    fn control(&self, _handle: u32, setup: [u8; 8], _data_out: &[u8]) -> Result<UsbControlReply, String> {
        if setup[1] == 0x06 {
            Ok(UsbControlReply::DataIn(vec![18, 0x01, 0x00, 0x03]))
        } else if setup[1] == 0xff {
            Ok(UsbControlReply::Stall)
        } else {
            Ok(UsbControlReply::Ack)
        }
    }

    fn transfer(
        &self,
        _handle: u32,
        ep_addr: u8,
        data_out: &[u8],
        _max_in_len: usize,
    ) -> Result<UsbTransferReply, String> {
        if ep_addr == 0x81 {
            let mut st = self.st.lock().unwrap();
            if st.nak_once {
                st.nak_once = false;
                return Ok(UsbTransferReply::Nak);
            }
            return Ok(UsbTransferReply::Data(vec![0xde, 0xad, 0xbe, 0xef]));
        }
        if ep_addr == 0x02 && !data_out.is_empty() {
            return Ok(UsbTransferReply::Data(Vec::new()));
        }
        Ok(UsbTransferReply::Stall)
    }
}

#[test]
fn proto_roundtrip_and_oversize_frame_rejection() {
    let req = UsbRequest::Control { handle: 7, setup: [0x80, 6, 0, 1, 0, 0, 18, 0], data_out: vec![1, 2, 3] };
    let enc = req.encode().unwrap();
    assert_eq!(UsbRequest::decode(&enc).unwrap(), req);

    let rsp = UsbResponse::Opened { handle: 9, speed: UsbDeviceSpeed::Super };
    assert_eq!(UsbResponse::decode(&rsp.encode().unwrap()).unwrap(), rsp);

    let oversized_len = ((MAX_USB_MSG_BYTES + 1) as u32).to_le_bytes();
    let mut cur = std::io::Cursor::new(oversized_len);
    assert!(read_frame(&mut cur).is_err());
}

#[test]
fn usb_helper_server_and_client_roundtrip_and_auto_close_on_disconnect() {
    let dir = std::env::temp_dir().join(format!("gh-usb-helper-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let sock = dir.join("usb-sup.sock");
    let backend = Arc::new(MockBackend::new());
    let mut srv =
        UsbHelperServer::start(UsbHelperConfig { socket_path: sock.clone(), backend: backend.clone() })
            .unwrap();

    let client = UsbHelperClient::connect(&sock).unwrap();
    let (h, speed) = client.open("usb-0781-5581-0x01210000", 0x0781, 0x5581).unwrap();
    assert_eq!(h, 1);
    assert_eq!(speed, UsbDeviceSpeed::Super);

    assert_eq!(
        client.control(h, [0x80, 6, 0, 1, 0, 0, 4, 0], &[]).unwrap(),
        UsbControlReply::DataIn(vec![18, 0x01, 0x00, 0x03])
    );
    assert_eq!(client.control(h, [0x80, 0xff, 0, 0, 0, 0, 0, 0], &[]).unwrap(), UsbControlReply::Stall);
    assert_eq!(client.control(h, [0x00, 0x09, 1, 0, 0, 0, 0, 0], &[]).unwrap(), UsbControlReply::Ack);

    assert_eq!(client.transfer(h, 0x81, &[], 4).unwrap(), UsbTransferReply::Nak);
    assert_eq!(
        client.transfer(h, 0x81, &[], 4).unwrap(),
        UsbTransferReply::Data(vec![0xde, 0xad, 0xbe, 0xef])
    );
    assert_eq!(client.transfer(h, 0x02, b"hi", 0).unwrap(), UsbTransferReply::Data(Vec::new()));
    client.reset(h).unwrap();

    // Dropping the client without explicit Close still releases the backend handle.
    drop(client);
    srv.shutdown();
    let _ = std::fs::remove_dir_all(&dir);

    let st = backend.st.lock().unwrap();
    assert_eq!(st.reset_count, 1);
    assert_eq!(st.closed, vec![1]);
}
