// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Host USB passthrough device backed by out-of-process `guesthouse-kosm-helper usb-helper`.

use std::sync::Arc;

use kosm_bus_host::{UsbControlReply, UsbHelperClient, UsbTransferReply};

use super::device::{ControlResult, REQ_SET_ADDRESS, SetupPacket, TransferResult, UsbDevice};

/// Metadata describing one attached host USB passthrough device.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AttachedUsbInfo {
    pub device_id: String,
    pub vendor_id: u16,
    pub product_id: u16,
    pub port_id: u8,
}

/// Virtual USB device proxying all EP0 control and bulk/interrupt transfers to `usb-helper`.
pub(super) struct UsbPassthroughDevice {
    client: Arc<UsbHelperClient>,
    handle: u32,
    speed: u32,
    pub(super) info: AttachedUsbInfo,
}

impl UsbPassthroughDevice {
    pub(super) fn new(client: Arc<UsbHelperClient>, handle: u32, speed: u32, info: AttachedUsbInfo) -> Self {
        Self { client, handle, speed, info }
    }
}

impl Drop for UsbPassthroughDevice {
    fn drop(&mut self) {
        self.client.close(self.handle);
    }
}

impl UsbDevice for UsbPassthroughDevice {
    fn speed(&self) -> u32 {
        self.speed
    }

    fn reset(&mut self) {
        let _ = self.client.reset(self.handle);
    }

    fn handle_control(&mut self, setup: SetupPacket, data_out: &[u8]) -> ControlResult {
        // xHCI handles device addressing internally; swallow SET_ADDRESS cleanly.
        if (setup.bm_request_type & 0x60) == 0x00 && setup.b_request == REQ_SET_ADDRESS {
            return ControlResult::Ack;
        }
        let raw_setup = [
            setup.bm_request_type,
            setup.b_request,
            (setup.w_value & 0xff) as u8,
            (setup.w_value >> 8) as u8,
            (setup.w_index & 0xff) as u8,
            (setup.w_index >> 8) as u8,
            (setup.w_length & 0xff) as u8,
            (setup.w_length >> 8) as u8,
        ];
        match self.client.control(self.handle, raw_setup, data_out) {
            Ok(UsbControlReply::DataIn(bytes)) => ControlResult::DataIn(bytes),
            Ok(UsbControlReply::Ack) => ControlResult::Ack,
            // Only the Linux helper says that a request is pending or its device gone.
            Ok(UsbControlReply::Stall | UsbControlReply::Pending | UsbControlReply::Gone) | Err(_) => {
                ControlResult::Stall
            }
        }
    }

    fn handle_transfer(&mut self, ep_addr: u8, data_out: &[u8], max_in_len: usize) -> TransferResult {
        match self.client.transfer(self.handle, ep_addr, data_out, max_in_len) {
            Ok(UsbTransferReply::Data(bytes)) => TransferResult::Complete(bytes),
            Ok(UsbTransferReply::Nak) => TransferResult::Nak,
            Ok(UsbTransferReply::Stall | UsbTransferReply::Pending | UsbTransferReply::Gone) | Err(_) => {
                TransferResult::Stall
            }
        }
    }
}
