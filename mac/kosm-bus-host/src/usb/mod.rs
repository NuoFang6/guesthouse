// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Out-of-process USB host passthrough (`guesthouse-kosm-helper usb-helper`) isolating
//! macOS `IOKit` `IOUSBHostDevice` access outside `guesthouse-vmm`'s strict Seatbelt sandbox.

pub mod client;
pub mod helper;
pub mod iokit;
pub mod proto;

#[cfg(test)]
mod tests;

pub use client::UsbHelperClient;
pub use helper::{BoundUsbHelper, UsbHelperConfig, UsbHelperServer, UsbHelperStop};
pub use iokit::IokitUsbBackend;

/// USB device speed reported by `IOKit` / helper backend, mapped to xHCI Table 7-13 values.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum UsbDeviceSpeed {
    Low = 2,
    Full = 1,
    High = 3,
    Super = 4,
}

impl UsbDeviceSpeed {
    pub fn from_wire(v: u8) -> Self {
        match v {
            1 => Self::Full,
            2 => Self::Low,
            4 => Self::Super,
            _ => Self::High,
        }
    }

    pub fn from_iokit(v: u8) -> Self {
        match v {
            0 => Self::Low,
            1 => Self::Full,
            3 | 4 => Self::Super,
            _ => Self::High,
        }
    }

    pub fn xhci_speed_id(self) -> u32 {
        u32::from(self as u8)
    }
}

/// Outcome of a forwarded USB EP0 control transfer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UsbControlReply {
    DataIn(Vec<u8>),
    Ack,
    Stall,
}

/// Outcome of a forwarded non-EP0 bulk/interrupt transfer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UsbTransferReply {
    Data(Vec<u8>),
    Nak,
    Stall,
}

/// Pluggable host USB backend implemented by [`IokitUsbBackend`] in production and mock backends
/// in unit tests.
pub trait UsbHostBackend: Send + Sync {
    fn open(&self, device_id: &str, vendor_id: u16, product_id: u16)
    -> Result<(u32, UsbDeviceSpeed), String>;
    fn close(&self, handle: u32);
    fn reset(&self, handle: u32) -> Result<(), String>;
    fn control(&self, handle: u32, setup: [u8; 8], data_out: &[u8]) -> Result<UsbControlReply, String>;
    fn transfer(
        &self,
        handle: u32,
        ep_addr: u8,
        data_out: &[u8],
        max_in_len: usize,
    ) -> Result<UsbTransferReply, String>;
}
