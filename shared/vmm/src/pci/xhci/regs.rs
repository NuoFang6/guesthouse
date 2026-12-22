// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! xHCI 1.1 (`qemu-xhci`, `1b36:000d`, class `0C:03:30`) PCI configuration, BAR 0 register
//! layout, port status bits, TRB types, and completion codes.

// ---------------------------------------------------------------------------
// PCIe Identity, BAR 0, and Capability Layout
// ---------------------------------------------------------------------------

pub(super) const PCI_VENDOR_REDHAT: u16 = 0x1b36;
pub(super) const PCI_DEVICE_XHCI: u16 = 0x000d;
pub(super) const PCI_REVISION_XHCI: u8 = 0x01;
pub(super) const PCI_CLASS_SERIAL_BUS: u8 = 0x0c;
pub(super) const PCI_SUBCLASS_USB: u8 = 0x03;
pub(super) const PCI_PROGIF_XHCI: u8 = 0x30;
pub(super) const PCI_SUBSYS_VENDOR_QEMU: u16 = 0x1af4;
pub(super) const PCI_SUBSYS_DEVICE_QEMU: u16 = 0x1100;

pub(super) const PCI_STATUS_INTERRUPT: u16 = 1 << 3;
pub(super) const PCI_STATUS_CAP_LIST: u16 = 1 << 4;

pub(super) const PCI_CAP_ID_PM: u8 = 0x01;
pub(super) const PCI_PM_CAP_VER_1_2: u16 = 0x0003;
pub(super) const PCI_PM_CTRL_NO_SOFT_RESET: u16 = 1 << 3;
pub(super) const PCI_PM_CTRL_STATE_MASK: u16 = 0x0003;

pub(super) const CAP_PM_OFF: u16 = 0x40;
pub(super) const CAP_MSIX_OFF: u16 = 0x50;
/// Serial Bus Release Number (`0x30` = USB 3.0) at PCI config offset `0x60`.
pub(super) const PCI_SBRN_USB3: u8 = 0x30;

pub(super) const BAR0_SIZE: u64 = 0x4000; // 16 KiB
pub(super) const MSIX_VECTORS: u16 = 1;
pub(super) const MSIX_TABLE_OFF: u32 = 0x3000;
pub(super) const MSIX_PBA_OFF: u32 = 0x3800;

// ---------------------------------------------------------------------------
// xHCI Geometry & BAR 0 Section Offsets
// ---------------------------------------------------------------------------

pub(super) const MAX_SLOTS: usize = 16;
/// Ports 1..=4 are USB 2.0 (HS); Ports 5..=9 are USB 3.0 (SS).
pub(super) const MAX_PORTS: usize = 9;
pub(super) const USB2_PORT_START: usize = 1; // 1-based
pub(super) const USB2_PORT_COUNT: usize = 4;
pub(super) const USB3_PORT_START: usize = 5; // 1-based
pub(super) const USB3_PORT_COUNT: usize = 5;

pub(super) const PORT_HID_KEYBOARD: usize = 1; // USB 2.0
pub(super) const PORT_HID_TABLET: usize = 2; // USB 2.0
pub(super) const PORT_CAMERA: usize = 3; // USB 2.0 (hot-plugged on camera.sock)
pub(super) const PORT_PASSTHROUGH_USB2: usize = 4; // USB 2.0 (FS/HS passthrough)
pub(super) const PORT_CDROM: usize = 5; // USB 3.0
pub(super) const PORT_ANSWER_DISC: usize = 6; // USB 3.0
pub(super) const PORT_PASSTHROUGH_USB3_A: usize = 7; // USB 3.0 (SS passthrough)
pub(super) const PORT_PASSTHROUGH_USB3_B: usize = 8; // USB 3.0 (SS passthrough)
pub(super) const PORT_USB_STICK: usize = 9; // USB 3.0 (removable RW stick)

pub(super) const CAPLENGTH: u64 = 0x40;
pub(super) const HCIVERSION_1_1: u32 = 0x0110;
pub(super) const XECP_OFFSET: u64 = 0x0800;
pub(super) const RTSOFF: u64 = 0x1000;
pub(super) const DBOFF: u64 = 0x2000;

// Capability registers (0x00..0x3F).
pub(super) const CAP_CAPLENGTH: u64 = 0x00;
pub(super) const CAP_HCSPARAMS1: u64 = 0x04;
pub(super) const CAP_HCSPARAMS2: u64 = 0x08;
pub(super) const CAP_HCSPARAMS3: u64 = 0x0c;
pub(super) const CAP_HCCPARAMS1: u64 = 0x10;
pub(super) const CAP_DBOFF: u64 = 0x14;
pub(super) const CAP_RTSOFF: u64 = 0x18;
pub(super) const CAP_HCCPARAMS2: u64 = 0x1c;

// Operational registers (CAPLENGTH + off).
pub(super) const OP_BASE: u64 = CAPLENGTH;
pub(super) const OP_USBCMD: u64 = OP_BASE;
pub(super) const OP_USBSTS: u64 = OP_BASE + 0x04;
pub(super) const OP_PAGESIZE: u64 = OP_BASE + 0x08;
pub(super) const OP_DNCTRL: u64 = OP_BASE + 0x14;
pub(super) const OP_CRCR_LO: u64 = OP_BASE + 0x18;
pub(super) const OP_CRCR_HI: u64 = OP_BASE + 0x1c;
pub(super) const OP_DCBAAP_LO: u64 = OP_BASE + 0x30;
pub(super) const OP_DCBAAP_HI: u64 = OP_BASE + 0x34;
pub(super) const OP_CONFIG: u64 = OP_BASE + 0x38;

pub(super) const PORT_REGS_BASE: u64 = OP_BASE + 0x400; // 0x440
pub(super) const PORT_REGS_STRIDE: u64 = 0x10;

pub(super) const PORT_OFF_PORTSC: u64 = 0x00;
pub(super) const PORT_OFF_PORTPMSC: u64 = 0x04;
pub(super) const PORT_OFF_PORTLI: u64 = 0x08;
pub(super) const PORT_OFF_PORTHLPMC: u64 = 0x0c;

// Runtime registers (RTSOFF + off).
pub(super) const RT_MFINDEX: u64 = RTSOFF;
pub(super) const RT_IR0_BASE: u64 = RTSOFF + 0x20;
pub(super) const IR_IMAN: u64 = 0x00;
pub(super) const IR_IMOD: u64 = 0x04;
pub(super) const IR_ERSTSZ: u64 = 0x08;
pub(super) const IR_ERSTBA_LO: u64 = 0x10;
pub(super) const IR_ERSTBA_HI: u64 = 0x14;
pub(super) const IR_ERDP_LO: u64 = 0x18;
pub(super) const IR_ERDP_HI: u64 = 0x1c;

// USBCMD bits.
pub(super) const USBCMD_RS: u32 = 1 << 0;
pub(super) const USBCMD_HCRST: u32 = 1 << 1;
pub(super) const USBCMD_INTE: u32 = 1 << 2;
pub(super) const USBCMD_HSEE: u32 = 1 << 3;
pub(super) const USBCMD_CSS: u32 = 1 << 8;
pub(super) const USBCMD_CRS: u32 = 1 << 9;
pub(super) const USBCMD_EWE: u32 = 1 << 10;

// USBSTS bits.
pub(super) const USBSTS_HCH: u32 = 1 << 0;
pub(super) const USBSTS_HSE: u32 = 1 << 2;
pub(super) const USBSTS_EINT: u32 = 1 << 3;
pub(super) const USBSTS_PCD: u32 = 1 << 4;
pub(super) const USBSTS_SRE: u32 = 1 << 10;
pub(super) const USBSTS_W1C_MASK: u32 = USBSTS_HSE | USBSTS_EINT | USBSTS_PCD | USBSTS_SRE;

// CRCR bits.
pub(super) const CRCR_RCS: u64 = 1 << 0;
pub(super) const CRCR_CS: u64 = 1 << 1;
pub(super) const CRCR_CA: u64 = 1 << 2;
pub(super) const CRCR_CRR: u64 = 1 << 3;
pub(super) const CRCR_PTR_MASK: u64 = !0x3f;

// IMAN / ERDP bits.
pub(super) const IMAN_IP: u32 = 1 << 0;
pub(super) const IMAN_IE: u32 = 1 << 1;
pub(super) const ERDP_EHB: u64 = 1 << 3;
pub(super) const ERDP_PTR_MASK: u64 = !0xf;

// PORTSC bits.
pub(super) const PORTSC_CCS: u32 = 1 << 0;
pub(super) const PORTSC_PED: u32 = 1 << 1;
pub(super) const PORTSC_PR: u32 = 1 << 4;
pub(super) const PORTSC_PLS_SHIFT: u32 = 5;
pub(super) const PORTSC_PLS_MASK: u32 = 0xf << PORTSC_PLS_SHIFT;
pub(super) const PORTSC_PLS_U0: u32 = 0 << PORTSC_PLS_SHIFT;
pub(super) const PORTSC_PLS_RXDETECT: u32 = 5 << PORTSC_PLS_SHIFT;
pub(super) const PORTSC_PLS_POLLING: u32 = 7 << PORTSC_PLS_SHIFT;
pub(super) const PORTSC_PP: u32 = 1 << 9;
pub(super) const PORTSC_SPEED_SHIFT: u32 = 10;
pub(super) const PORTSC_LWS: u32 = 1 << 16;
pub(super) const PORTSC_CSC: u32 = 1 << 17;
pub(super) const PORTSC_PEC: u32 = 1 << 18;
pub(super) const PORTSC_WRC: u32 = 1 << 19;
pub(super) const PORTSC_OCC: u32 = 1 << 20;
pub(super) const PORTSC_PRC: u32 = 1 << 21;
pub(super) const PORTSC_PLC: u32 = 1 << 22;
pub(super) const PORTSC_CEC: u32 = 1 << 23;
pub(super) const PORTSC_WPR: u32 = 1 << 31;
pub(super) const PORTSC_W1C_MASK: u32 =
    PORTSC_CSC | PORTSC_PEC | PORTSC_WRC | PORTSC_OCC | PORTSC_PRC | PORTSC_PLC | PORTSC_CEC;

// Speed IDs (xHCI Table 7-13).
pub(super) const SPEED_HIGH: u32 = 3;
pub(super) const SPEED_SUPER: u32 = 4;

// ---------------------------------------------------------------------------
// TRB Types & Completion Codes (xHCI 1.1 Tables 6-91 & 6-90)
// ---------------------------------------------------------------------------

pub(super) const TRB_NORMAL: u32 = 1;
pub(super) const TRB_SETUP_STAGE: u32 = 2;
pub(super) const TRB_DATA_STAGE: u32 = 3;
pub(super) const TRB_STATUS_STAGE: u32 = 4;
pub(super) const TRB_LINK: u32 = 6;
pub(super) const TRB_EVENT_DATA: u32 = 7;
pub(super) const TRB_NOOP: u32 = 8;
pub(super) const TRB_ENABLE_SLOT: u32 = 9;
pub(super) const TRB_DISABLE_SLOT: u32 = 10;
pub(super) const TRB_ADDRESS_DEVICE: u32 = 11;
pub(super) const TRB_CONFIGURE_ENDPOINT: u32 = 12;
pub(super) const TRB_EVALUATE_CONTEXT: u32 = 13;
pub(super) const TRB_RESET_ENDPOINT: u32 = 14;
pub(super) const TRB_STOP_ENDPOINT: u32 = 15;
pub(super) const TRB_SET_TR_DEQUEUE: u32 = 16;
pub(super) const TRB_RESET_DEVICE: u32 = 17;
pub(super) const TRB_NOOP_CMD: u32 = 23;
pub(super) const TRB_TRANSFER_EVENT: u32 = 32;
pub(super) const TRB_CMD_COMPLETION: u32 = 33;
pub(super) const TRB_PORT_STATUS_CHANGE: u32 = 34;

pub(super) const CC_SUCCESS: u32 = 1;
pub(super) const CC_TRB_ERROR: u32 = 5;
pub(super) const CC_STALL_ERROR: u32 = 6;
pub(super) const CC_NO_SLOTS_AVAILABLE: u32 = 9;
pub(super) const CC_SLOT_NOT_ENABLED: u32 = 11;
pub(super) const CC_SHORT_PACKET: u32 = 13;
pub(super) const CC_PARAMETER_ERROR: u32 = 17;
pub(super) const CC_CONTEXT_STATE_ERROR: u32 = 19;

// Endpoint Context states.
pub(super) const EP_STATE_DISABLED: u32 = 0;
pub(super) const EP_STATE_RUNNING: u32 = 1;
pub(super) const EP_STATE_HALTED: u32 = 2;
pub(super) const EP_STATE_STOPPED: u32 = 3;

// Slot Context states.
pub(super) const SLOT_STATE_DISABLED: u32 = 0;
pub(super) const SLOT_STATE_DEFAULT: u32 = 1;
pub(super) const SLOT_STATE_ADDRESSED: u32 = 2;
pub(super) const SLOT_STATE_CONFIGURED: u32 = 3;

/// Max Link TRB hops allowed per dequeue scan to guard against cyclic rings.
pub(super) const MAX_LINK_HOPS: usize = 16;
/// Max TRBs processed per TD / ring drain to bound work per MMIO trap.
pub(super) const MAX_RING_STEPS: usize = 4096;

/// PCI config registers retained across reads.
#[derive(Copy, Clone, Debug)]
pub(super) struct PciConfigRegs {
    pub(super) interrupt_line: u8,
    pub(super) pm_csr: u16,
}

impl Default for PciConfigRegs {
    fn default() -> Self {
        Self { interrupt_line: 0, pm_csr: PCI_PM_CTRL_NO_SOFT_RESET }
    }
}

/// Convert an xHCI Device Context Index (`1..=31`) to a USB endpoint address (`0x00`, `0x81`, `0x02`, ...).
#[inline]
pub(super) const fn dci_to_ep_addr(dci: usize) -> u8 {
    if dci <= 1 {
        0x00
    } else {
        let ep_num = (dci / 2) as u8;
        if (dci & 1) != 0 { 0x80 | ep_num } else { ep_num }
    }
}

/// Read Extended Capability MMIO registers starting at `XECP_OFFSET` (`0x0800`).
pub(super) fn read_ext_caps(rel: u64) -> u32 {
    match rel {
        // Supported Protocol Capability #1: USB 2.0 (Ports 1..=4).
        // Next cap pointer = 4 DWORDs (0x10 bytes) forward -> 0x0810.
        0x00 => 0x0200_0402, // rev 2.00, next=4, cap_id=2
        0x04 => u32::from_le_bytes(*b"USB "),
        0x08 => (USB2_PORT_START as u32) | ((USB2_PORT_COUNT as u32) << 8),
        0x0c => 0,
        // Supported Protocol Capability #2: USB 3.0 (Ports 5..=9).
        0x10 => 0x0300_0002, // rev 3.00, next=0, cap_id=2
        0x14 => u32::from_le_bytes(*b"USB "),
        0x18 => (USB3_PORT_START as u32) | ((USB3_PORT_COUNT as u32) << 8),
        0x1c => 0,
        _ => 0,
    }
}
