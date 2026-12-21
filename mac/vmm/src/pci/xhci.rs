// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.0
//! xHCI 1.1 (`qemu-xhci`, `1b36:000d`, class `0C:03:30`) PCIe controller with:
//! - Ports 1–2: USB 2.0 HID Boot Keyboard and Absolute Tablet (pre-OS, WinPE, pre-`0.4.0` Windows)
//! - Ports 5–6: USB 3.0 BOT Mass Storage CD-ROM (`--cdrom` and `--answer-disc`)
//! - Port 9: Removable USB 3.0 BOT read-write disk (`--usb-stick`)
//!
//! Enables stock EDK2 `edk2-aarch64-code.fd` and Windows 11 ARM64 WinPE to boot ISOs directly
//! over `guesthouse-vmm` with zero QEMU and working USB keyboard/tablet input.

mod camera;
mod device;
mod hid;
mod passthrough;
mod regs;
mod ring_exec;
mod storage;
#[cfg(test)]
mod storage_tests;
mod trb;
mod usb_stick;

pub use camera::CameraSocketServer;
pub use passthrough::AttachedUsbInfo;

use std::io;
use std::os::fd::OwnedFd;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use camera::UsbUvcCamera;
use device::UsbDevice;
use hid::{UsbHidKeyboard, UsbHidTablet};
use passthrough::UsbPassthroughDevice;
use regs::*;
use ring_exec::{complete_transfer_td, process_command, wake_ep};
use storage::UsbMassStorageCdrom;
use trb::{EventRing, RingCursor, Trb};
use usb_stick::UsbMassStorageStick;

use crate::layout::INTID_PCIE_INTA;
use crate::mem::GuestMemory;
use crate::pci::ahci::media::CdromMedia;
use crate::pci::bus::{BarDef, BarKind, PCI_COMMAND_INTX_DISABLE, PciBdf, PciDevice};
use crate::pci::msix::{MSIX_CAP_SIZE, MsixState};
use crate::traits::{DiscError, IrqSink, VmmInputEvent};

/// Configuration for creating an [`XhciPci`] controller.
#[derive(Clone, Debug)]
pub struct XhciConfig {
    pub bdf: PciBdf,
    pub intx_intid: u32,
    pub cdrom: Option<PathBuf>,
    pub answer_disc: Option<PathBuf>,
    pub usb_stick: Option<PathBuf>,
}

impl Default for XhciConfig {
    fn default() -> Self {
        let bdf = PciBdf::new(0, 6, 0);
        Self {
            bdf,
            intx_intid: INTID_PCIE_INTA + (u32::from(bdf.dev) % 4),
            cdrom: None,
            answer_disc: None,
            usb_stick: None,
        }
    }
}

struct PortState {
    portsc: u32,
    portpmsc: u32,
    portli: u32,
    connected_speed: Option<u32>,
}

impl PortState {
    fn disconnected() -> Self {
        Self { portsc: PORTSC_PP | PORTSC_PLS_RXDETECT, portpmsc: 0, portli: 0, connected_speed: None }
    }

    fn connected(speed: u32) -> Self {
        let portsc = if speed == SPEED_SUPER {
            PORTSC_PP | PORTSC_CCS | PORTSC_PED | PORTSC_CSC | PORTSC_PLS_U0 | (speed << PORTSC_SPEED_SHIFT)
        } else {
            PORTSC_PP | PORTSC_CCS | PORTSC_CSC | PORTSC_PLS_POLLING | (speed << PORTSC_SPEED_SHIFT)
        };
        Self { portsc, portpmsc: 0, portli: 0, connected_speed: Some(speed) }
    }

    fn reset_keep_device(&mut self) {
        if let Some(speed) = self.connected_speed {
            self.portsc = if speed == SPEED_SUPER {
                PORTSC_PP
                    | PORTSC_CCS
                    | PORTSC_PED
                    | PORTSC_CSC
                    | PORTSC_PLS_U0
                    | (speed << PORTSC_SPEED_SHIFT)
            } else {
                PORTSC_PP | PORTSC_CCS | PORTSC_CSC | PORTSC_PLS_POLLING | (speed << PORTSC_SPEED_SHIFT)
            };
        } else {
            self.portsc = PORTSC_PP | PORTSC_PLS_RXDETECT;
        }
        self.portpmsc = 0;
        self.portli = 0;
    }
}

#[derive(Clone, Debug, Default)]
struct EndpointState {
    state: u32,
    cursor: RingCursor,
    max_packet: u16,
    ep_type: u8,
}

struct SlotState {
    enabled: bool,
    port_id: u8, // 1-based
    dev_ctx_gpa: u64,
    slot_state: u32,
    eps: [EndpointState; 32], // indexed by DCI 1..=31
}

impl Default for SlotState {
    fn default() -> Self {
        Self {
            enabled: false,
            port_id: 0,
            dev_ctx_gpa: 0,
            slot_state: SLOT_STATE_DISABLED,
            eps: std::array::from_fn(|_| EndpointState::default()),
        }
    }
}

struct XhciState {
    usbcmd: u32,
    usbsts: u32,
    dnctrl: u32,
    crcr: u64,
    cmd_cursor: RingCursor,
    dcbaap: u64,
    config: u32,
    ports: [PortState; MAX_PORTS],
    slots: [SlotState; MAX_SLOTS],
    event_ring: EventRing,
    keyboard: UsbHidKeyboard,
    tablet: UsbHidTablet,
    camera: UsbUvcCamera,
    cdrom: Option<UsbMassStorageCdrom>,
    answer_disc: Option<UsbMassStorageCdrom>,
    usb_stick: Option<UsbMassStorageStick>,
    passthrough: [Option<UsbPassthroughDevice>; 3], // Ports 4 (USB2), 7 (USB3), 8 (USB3)
}

impl XhciState {
    fn new(
        cdrom: Option<UsbMassStorageCdrom>,
        answer_disc: Option<UsbMassStorageCdrom>,
        usb_stick: Option<UsbMassStorageStick>,
    ) -> Self {
        let mut ports = std::array::from_fn(|_| PortState::disconnected());
        ports[PORT_HID_KEYBOARD - 1] = PortState::connected(SPEED_HIGH);
        ports[PORT_HID_TABLET - 1] = PortState::connected(SPEED_HIGH);
        if cdrom.is_some() {
            ports[PORT_CDROM - 1] = PortState::connected(SPEED_SUPER);
        }
        if answer_disc.is_some() {
            ports[PORT_ANSWER_DISC - 1] = PortState::connected(SPEED_SUPER);
        }
        if usb_stick.is_some() {
            ports[PORT_USB_STICK - 1] = PortState::connected(SPEED_SUPER);
        }
        Self {
            usbcmd: 0,
            usbsts: USBSTS_HCH,
            dnctrl: 0,
            crcr: 0,
            cmd_cursor: RingCursor::default(),
            dcbaap: 0,
            config: MAX_SLOTS as u32,
            ports,
            slots: std::array::from_fn(|_| SlotState::default()),
            event_ring: EventRing::default(),
            keyboard: UsbHidKeyboard::new(),
            tablet: UsbHidTablet::new(),
            camera: UsbUvcCamera::new(),
            cdrom,
            answer_disc,
            usb_stick,
            passthrough: [None, None, None],
        }
    }

    fn hard_reset(&mut self) {
        self.usbcmd = 0;
        self.usbsts = USBSTS_HCH;
        self.dnctrl = 0;
        self.crcr = 0;
        self.cmd_cursor = RingCursor::default();
        self.dcbaap = 0;
        self.config = MAX_SLOTS as u32;
        self.event_ring.reset();
        for p in &mut self.ports {
            p.reset_keep_device();
        }
        for s in &mut self.slots {
            *s = SlotState::default();
        }
        self.keyboard.reset();
        self.tablet.reset();
        self.camera.reset();
        if let Some(ref mut cd) = self.cdrom {
            cd.reset();
        }
        if let Some(ref mut ad) = self.answer_disc {
            ad.reset();
        }
        if let Some(ref mut stick) = self.usb_stick {
            stick.reset();
        }
        for dev in self.passthrough.iter_mut().flatten() {
            dev.reset();
        }
    }

    fn device_mut(&mut self, port_id: u8) -> Option<&mut dyn UsbDevice> {
        match usize::from(port_id) {
            PORT_HID_KEYBOARD => Some(&mut self.keyboard),
            PORT_HID_TABLET => Some(&mut self.tablet),
            PORT_CAMERA => Some(&mut self.camera),
            PORT_PASSTHROUGH_USB2 => self.passthrough[0].as_mut().map(|d| d as &mut dyn UsbDevice),
            PORT_CDROM => self.cdrom.as_mut().map(|d| d as &mut dyn UsbDevice),
            PORT_ANSWER_DISC => self.answer_disc.as_mut().map(|d| d as &mut dyn UsbDevice),
            PORT_PASSTHROUGH_USB3_A => self.passthrough[1].as_mut().map(|d| d as &mut dyn UsbDevice),
            PORT_PASSTHROUGH_USB3_B => self.passthrough[2].as_mut().map(|d| d as &mut dyn UsbDevice),
            PORT_USB_STICK => self.usb_stick.as_mut().map(|d| d as &mut dyn UsbDevice),
            _ => None,
        }
    }

    fn enqueue_event(&mut self, mem: &GuestMemory, trb: Trb) -> bool {
        let want_irq = self.event_ring.push(mem, trb);
        if want_irq {
            self.usbsts |= USBSTS_EINT;
            (self.usbcmd & USBCMD_INTE) != 0
        } else {
            false
        }
    }
}

/// PCIe xHCI 1.1 controller (`qemu-xhci`).
pub struct XhciPci {
    bdf: PciBdf,
    intx_intid: u32,
    bars: [BarDef; 1],
    mem: Arc<GuestMemory>,
    irq_sink: Arc<dyn IrqSink>,
    msix: Arc<MsixState>,
    intx_disabled: AtomicBool,
    pci_intx_pending: AtomicBool,
    cd_rd_bytes: Arc<AtomicU64>,
    pci_cfg: Mutex<PciConfigRegs>,
    state: Mutex<XhciState>,
}

impl XhciPci {
    /// Construct a new xHCI 1.1 controller with USB HID Keyboard/Tablet and optional CD-ROMs.
    pub fn new(cfg: XhciConfig, mem: Arc<GuestMemory>, irq_sink: Arc<dyn IrqSink>) -> io::Result<Self> {
        let cd_rd_bytes = Arc::new(AtomicU64::new(0));
        let answer_rd_bytes = Arc::new(AtomicU64::new(0));
        let cdrom = match cfg.cdrom {
            Some(ref path) => {
                Some(UsbMassStorageCdrom::new(0, Some(CdromMedia::open(path)?), Arc::clone(&cd_rd_bytes)))
            }
            None => None,
        };
        let answer_disc = match cfg.answer_disc {
            Some(ref path) => {
                Some(UsbMassStorageCdrom::new(1, Some(CdromMedia::open(path)?), Arc::clone(&answer_rd_bytes)))
            }
            None => None,
        };
        let usb_stick = match cfg.usb_stick {
            Some(ref path) => Some(UsbMassStorageStick::open(path)?),
            None => None,
        };
        let msix = Arc::new(MsixState::new(MSIX_VECTORS, 0, MSIX_TABLE_OFF, 0, MSIX_PBA_OFF));
        let bars = [BarDef { index: 0, size: BAR0_SIZE, kind: BarKind::Mem64 { prefetchable: false } }];
        Ok(Self {
            bdf: cfg.bdf,
            intx_intid: cfg.intx_intid,
            bars,
            mem,
            irq_sink,
            msix,
            intx_disabled: AtomicBool::new(false),
            pci_intx_pending: AtomicBool::new(false),
            cd_rd_bytes,
            pci_cfg: Mutex::new(PciConfigRegs::default()),
            state: Mutex::new(XhciState::new(cdrom, answer_disc, usb_stick)),
        })
    }

    pub const fn name(&self) -> &'static str {
        "qemu-xhci"
    }

    pub fn has_cdrom(&self) -> bool {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).cdrom.is_some()
    }

    pub fn cd_rd_bytes(&self) -> u64 {
        self.cd_rd_bytes.load(Ordering::Relaxed)
    }

    /// True once the guest OS/firmware has configured the USB HID keyboard.
    pub fn has_keyboard_ready(&self) -> bool {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).keyboard.is_configured()
    }

    /// True once the guest OS/firmware has configured the USB HID tablet.
    pub fn has_tablet_ready(&self) -> bool {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).tablet.is_configured()
    }

    /// Inject a single evdev key press + release into the USB HID keyboard.
    pub fn inject_key(&self, evdev: u16) {
        let notify = {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            st.keyboard.push_evdev(evdev, true);
            st.keyboard.push_evdev(evdev, false);
            wake_ep(&mut st, &self.mem, PORT_HID_KEYBOARD as u8, 3)
        };
        if notify {
            self.signal_irq();
        }
    }

    /// Inject input events into USB HID keyboard and/or tablet.
    /// Returns `true` if at least one HID event was queued on a configured device.
    pub fn inject_input(&self, events: &[VmmInputEvent]) -> bool {
        let (handled, notify) = {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let mut kbd_dirty = false;
            let mut tab_dirty = false;
            let mut tab_evt = false;
            let mut handled = false;
            for &ev in events {
                match ev {
                    VmmInputEvent::Key { code, down } => {
                        if st.keyboard.is_configured() {
                            st.keyboard.push_evdev(code, down);
                            kbd_dirty = true;
                            handled = true;
                        }
                    }
                    VmmInputEvent::Abs { axis, value } => {
                        if st.tablet.is_configured() {
                            st.tablet.set_abs(axis, value);
                            tab_dirty = true;
                            tab_evt = true;
                            handled = true;
                        }
                    }
                    VmmInputEvent::Button { code, down } => {
                        if st.tablet.is_configured() {
                            st.tablet.set_button(code, down);
                            tab_dirty = true;
                            tab_evt = true;
                            handled = true;
                        }
                    }
                    VmmInputEvent::Wheel { axis: _, value } => {
                        if st.tablet.is_configured() {
                            st.tablet.push_wheel(value);
                            tab_evt = true;
                            handled = true;
                        }
                    }
                    VmmInputEvent::Sync => {
                        if tab_dirty {
                            st.tablet.sync();
                            tab_dirty = false;
                        }
                    }
                    VmmInputEvent::Rel { .. } => {}
                }
            }
            if tab_dirty {
                st.tablet.sync();
            }
            let mut irq = false;
            if kbd_dirty {
                irq |= wake_ep(&mut st, &self.mem, PORT_HID_KEYBOARD as u8, 3);
            }
            if tab_evt {
                irq |= wake_ep(&mut st, &self.mem, PORT_HID_TABLET as u8, 3);
            }
            (handled, irq)
        };
        if notify {
            self.signal_irq();
        }
        handled
    }

    /// Release any held keys, modifiers, and tablet buttons on xHCI HID devices.
    /// Called when input routing hands off to `kosm-input.shm` so keys pressed on xHCI
    /// before the guest driver probed do not remain stuck.
    pub fn release_all_input(&self) {
        let notify = {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let mut irq = false;
            if st.keyboard.release_all() {
                irq |= wake_ep(&mut st, &self.mem, PORT_HID_KEYBOARD as u8, 3);
            }
            if st.tablet.release_all() {
                irq |= wake_ep(&mut st, &self.mem, PORT_HID_TABLET as u8, 3);
            }
            irq
        };
        if notify {
            self.signal_irq();
        }
    }

    pub fn change_disc(&self, path: Option<&Path>, force: bool) -> Result<(), DiscError> {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let Some(ref mut cd) = st.cdrom else {
            return Err(DiscError::Unsupported("disc drive is not attached".to_string()));
        };
        cd.change_disc(path, force)
    }

    pub fn change_disc_fd(&self, fd: OwnedFd, force: bool) -> Result<(), DiscError> {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let Some(ref mut cd) = st.cdrom else {
            return Err(DiscError::Unsupported("disc drive is not attached".to_string()));
        };
        cd.change_disc_fd(fd, force)
    }

    pub fn eject_disc(&self, force: bool) -> Result<(), DiscError> {
        self.change_disc(None, force)
    }

    /// Hot-plug or unplug a root hub port (`speed = Some(...)` connects, `None` disconnects)
    /// and emit a `TRB_PORT_STATUS_CHANGE` event + IRQ when the controller is running.
    pub fn set_port_connected(&self, port_id: u8, speed: Option<u32>) {
        if port_id == 0 || usize::from(port_id) > MAX_PORTS {
            return;
        }
        let notify = {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let idx = usize::from(port_id) - 1;
            let prev = st.ports[idx].connected_speed;
            if prev == speed {
                return;
            }
            st.ports[idx] = match speed {
                Some(sp) => PortState::connected(sp),
                None => PortState {
                    portsc: PORTSC_PP | PORTSC_CSC | PORTSC_PLS_RXDETECT,
                    portpmsc: 0,
                    portli: 0,
                    connected_speed: None,
                },
            };
            if speed.is_none()
                && let Some(dev) = st.device_mut(port_id)
            {
                dev.reset();
            }
            if (st.usbsts & USBSTS_HCH) == 0 {
                st.usbsts |= USBSTS_PCD;
                st.enqueue_event(&self.mem, Trb::port_status_change(port_id))
            } else {
                false
            }
        };
        if notify {
            self.signal_irq();
        }
    }

    /// Publish a completed `640x480` YUY2 frame into the virtual UVC camera and wake any parked
    /// Bulk IN transfer on Port 3.
    pub fn push_camera_frame(&self, frame: Vec<u8>) {
        let notify = {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            st.camera.push_frame(frame);
            wake_ep(&mut st, &self.mem, PORT_CAMERA as u8, 3)
        };
        if notify {
            self.signal_irq();
        }
    }

    /// Clear buffered virtual UVC camera state when the viewer disconnects.
    pub fn clear_camera_stream(&self) {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).camera.clear_stream();
    }

    /// Return the IDs of all host USB passthrough devices currently attached.
    pub fn usb_list(&self) -> Vec<String> {
        let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        st.passthrough.iter().flatten().map(|d| d.info.device_id.clone()).collect()
    }

    /// Attach a host USB device opened via `client` onto an available USB 2.0 or USB 3.0 port.
    pub fn attach_passthrough(
        &self,
        client: &Arc<kosm_bus_host::UsbHelperClient>,
        device_id: &str,
        vendor_id: u16,
        product_id: u16,
    ) -> Result<u8, String> {
        {
            let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if st.passthrough.iter().flatten().any(|d| d.info.device_id == device_id) {
                return Err(format!("USB device {device_id} is already attached."));
            }
        }
        let (handle, speed) = client.open(device_id, vendor_id, product_id)?;
        let xhci_speed = speed.xhci_speed_id();
        let (slot_idx, port_id, notify) = {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let candidates: &[(usize, usize)] = if xhci_speed == SPEED_SUPER {
                &[(1, PORT_PASSTHROUGH_USB3_A), (2, PORT_PASSTHROUGH_USB3_B)]
            } else {
                &[(0, PORT_PASSTHROUGH_USB2)]
            };
            let Some(&(pi, port_id)) = candidates.iter().find(|&&(i, _)| st.passthrough[i].is_none()) else {
                client.close(handle);
                return Err("No free USB passthrough port on xHCI controller.".to_owned());
            };
            let info = AttachedUsbInfo {
                device_id: device_id.to_owned(),
                vendor_id,
                product_id,
                port_id: port_id as u8,
            };
            st.passthrough[pi] =
                Some(UsbPassthroughDevice::new(Arc::clone(client), handle, xhci_speed, info));
            st.ports[port_id - 1] = PortState::connected(xhci_speed);
            let irq = if (st.usbsts & USBSTS_HCH) == 0 {
                st.usbsts |= USBSTS_PCD;
                st.enqueue_event(&self.mem, Trb::port_status_change(port_id as u8))
            } else {
                false
            };
            (pi, port_id as u8, irq)
        };
        let _ = slot_idx;
        if notify {
            self.signal_irq();
        }
        Ok(port_id)
    }

    /// Detach a previously attached host USB passthrough device and emit a disconnect PSC event.
    pub fn detach_passthrough(&self, device_id: &str) -> Result<(), String> {
        let (removed, port_id, notify) = {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let Some((pi, port_id)) =
                [(0, PORT_PASSTHROUGH_USB2), (1, PORT_PASSTHROUGH_USB3_A), (2, PORT_PASSTHROUGH_USB3_B)]
                    .into_iter()
                    .find(|&(i, _)| {
                        st.passthrough[i].as_ref().is_some_and(|d| d.info.device_id == device_id)
                    })
            else {
                return Err(format!("USB device {device_id} is not attached."));
            };
            let dev = st.passthrough[pi].take();
            st.ports[port_id - 1] = PortState {
                portsc: PORTSC_PP | PORTSC_CSC | PORTSC_PLS_RXDETECT,
                portpmsc: 0,
                portli: 0,
                connected_speed: None,
            };
            let irq = if (st.usbsts & USBSTS_HCH) == 0 {
                st.usbsts |= USBSTS_PCD;
                st.enqueue_event(&self.mem, Trb::port_status_change(port_id as u8))
            } else {
                false
            };
            (dev, port_id, irq)
        };
        // Drop device (which calls `client.close(handle)`) outside the xHCI state lock.
        drop(removed);
        let _ = port_id;
        if notify {
            self.signal_irq();
        }
        Ok(())
    }

    fn signal_irq(&self) {
        if self.msix.is_enabled() {
            let _ = self.msix.raise(0, self.irq_sink.as_ref());
        } else if !self.intx_disabled.load(Ordering::Acquire) {
            self.pci_intx_pending.store(true, Ordering::Release);
            let _ = self.irq_sink.set_spi(self.intx_intid, true);
        }
    }

    fn deassert_intx(&self) {
        if self.pci_intx_pending.swap(false, Ordering::AcqRel) {
            let _ = self.irq_sink.set_spi(self.intx_intid, false);
        }
    }

    fn emit_initial_port_events(&self) {
        let notify = {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let mut irq = false;
            for i in 0..MAX_PORTS {
                if st.ports[i].connected_speed.is_some() {
                    st.usbsts |= USBSTS_PCD;
                    irq |= st.enqueue_event(&self.mem, Trb::port_status_change((i + 1) as u8));
                }
            }
            irq
        };
        if notify {
            self.signal_irq();
        }
    }

    fn ring_doorbell(&self, target_slot: usize, db_val: u32) {
        let notify = {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if (st.usbsts & USBSTS_HCH) != 0 {
                false
            } else if target_slot == 0 {
                let mut irq = false;
                st.crcr |= CRCR_CRR;
                for _ in 0..MAX_RING_STEPS {
                    let Some((gpa, trb)) = st.cmd_cursor.next(&self.mem) else { break };
                    irq |= process_command(&mut st, &self.mem, gpa, trb);
                }
                st.crcr &= !CRCR_CRR;
                irq
            } else if target_slot <= MAX_SLOTS {
                let dci = (db_val & 0x1f) as usize;
                if (1..=31).contains(&dci) {
                    complete_transfer_td(&mut st, &self.mem, target_slot - 1, dci)
                } else {
                    false
                }
            } else {
                false
            }
        };
        if notify {
            self.signal_irq();
        }
    }
}

impl PciDevice for XhciPci {
    fn bdf(&self) -> PciBdf {
        self.bdf
    }

    fn config_read(&self, offset: u16, size: usize) -> u64 {
        let cfg = self.pci_cfg.lock().unwrap_or_else(|e| e.into_inner());
        let mut reg = [0u8; 4];
        let aligned = offset & !3;
        let word: u32 = match aligned {
            0x00 => u32::from(PCI_VENDOR_REDHAT) | (u32::from(PCI_DEVICE_XHCI) << 16),
            0x04 => {
                let mut status = PCI_STATUS_CAP_LIST;
                if self.pci_intx_pending.load(Ordering::Acquire) {
                    status |= PCI_STATUS_INTERRUPT;
                }
                u32::from(status) << 16
            }
            0x08 => {
                u32::from(PCI_REVISION_XHCI)
                    | (u32::from(PCI_PROGIF_XHCI) << 8)
                    | (u32::from(PCI_SUBCLASS_USB) << 16)
                    | (u32::from(PCI_CLASS_SERIAL_BUS) << 24)
            }
            0x2c => u32::from(PCI_SUBSYS_VENDOR_QEMU) | (u32::from(PCI_SUBSYS_DEVICE_QEMU) << 16),
            0x34 => u32::from(CAP_PM_OFF),
            0x3c => u32::from(cfg.interrupt_line) | (1u32 << 8), // INTA#
            CAP_PM_OFF => {
                u32::from(PCI_CAP_ID_PM)
                    | (u32::from(CAP_MSIX_OFF) << 8)
                    | (u32::from(PCI_PM_CAP_VER_1_2) << 16)
            }
            0x44 => u32::from(cfg.pm_csr),
            CAP_MSIX_OFF..=0x5b => return self.msix.cap_read(offset - CAP_MSIX_OFF, size, 0),
            0x60 => u32::from(PCI_SBRN_USB3),
            _ => 0,
        };
        reg.copy_from_slice(&word.to_le_bytes());
        crate::pci::read_le_bytes(&reg, usize::from(offset - aligned), size)
    }

    fn config_write(&self, offset: u16, size: usize, val: u64) {
        if (CAP_MSIX_OFF..CAP_MSIX_OFF + MSIX_CAP_SIZE).contains(&offset) {
            self.msix.cap_write(offset - CAP_MSIX_OFF, size, val, self.irq_sink.as_ref());
            if self.msix.is_enabled() {
                self.deassert_intx();
            }
            return;
        }
        let mut cfg = self.pci_cfg.lock().unwrap_or_else(|e| e.into_inner());
        match offset {
            0x3c => cfg.interrupt_line = val as u8,
            0x44 => {
                let keep = cfg.pm_csr & !PCI_PM_CTRL_STATE_MASK;
                cfg.pm_csr = keep | ((val as u16) & PCI_PM_CTRL_STATE_MASK);
            }
            _ => {}
        }
    }

    fn on_command_changed(&self, command: u16) {
        let disabled = (command & PCI_COMMAND_INTX_DISABLE) != 0;
        self.intx_disabled.store(disabled, Ordering::Release);
        if disabled {
            self.deassert_intx();
        }
    }

    fn bar_defs(&self) -> &[BarDef] {
        &self.bars
    }

    fn bar_read(&self, bar: u8, offset: u64, size: usize) -> u64 {
        if bar != 0 || offset >= BAR0_SIZE {
            return 0;
        }
        if offset >= u64::from(MSIX_TABLE_OFF) && offset < u64::from(MSIX_PBA_OFF) {
            return self.msix.table_read(offset - u64::from(MSIX_TABLE_OFF), size);
        }
        if offset >= u64::from(MSIX_PBA_OFF) {
            return self.msix.pba_read(offset - u64::from(MSIX_PBA_OFF), size);
        }
        if (XECP_OFFSET..RTSOFF).contains(&offset) {
            return u64::from(read_ext_caps(offset - XECP_OFFSET));
        }
        let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let val: u64 = match offset {
            CAP_CAPLENGTH => CAPLENGTH | (u64::from(HCIVERSION_1_1) << 16),
            0x02 => u64::from(HCIVERSION_1_1),
            CAP_HCSPARAMS1 => {
                (MAX_SLOTS as u64) | (1u64 << 8) | ((MAX_PORTS as u64) << 24) // 1 interrupter
            }
            CAP_HCSPARAMS2 => 0x40, // ERST Max = 2^4 (16 segments), IST = 0
            CAP_HCSPARAMS3 => 0,
            CAP_HCCPARAMS1 => 1 | ((XECP_OFFSET / 4) << 16), // AC64=1, CSZ=0
            CAP_DBOFF => DBOFF,
            CAP_RTSOFF => RTSOFF,
            CAP_HCCPARAMS2 => 0,
            OP_USBCMD => u64::from(st.usbcmd),
            OP_USBSTS => u64::from(st.usbsts),
            OP_PAGESIZE => 1, // 4 KiB pages
            OP_DNCTRL => u64::from(st.dnctrl),
            OP_CRCR_LO => st.crcr,
            OP_CRCR_HI => st.crcr >> 32,
            OP_DCBAAP_LO => st.dcbaap,
            OP_DCBAAP_HI => st.dcbaap >> 32,
            OP_CONFIG => u64::from(st.config),
            x if (PORT_REGS_BASE..PORT_REGS_BASE + (MAX_PORTS as u64) * PORT_REGS_STRIDE).contains(&x) => {
                let idx = ((x - PORT_REGS_BASE) / PORT_REGS_STRIDE) as usize;
                let off = (x - PORT_REGS_BASE) % PORT_REGS_STRIDE;
                match off {
                    PORT_OFF_PORTSC => u64::from(st.ports[idx].portsc),
                    PORT_OFF_PORTPMSC => u64::from(st.ports[idx].portpmsc),
                    PORT_OFF_PORTLI => u64::from(st.ports[idx].portli),
                    PORT_OFF_PORTHLPMC => 0,
                    _ => 0,
                }
            }
            RT_MFINDEX => 0,
            x if (RT_IR0_BASE..RT_IR0_BASE + 0x20).contains(&x) => match x - RT_IR0_BASE {
                IR_IMAN => u64::from(st.event_ring.iman),
                IR_IMOD => u64::from(st.event_ring.imod),
                IR_ERSTSZ => u64::from(st.event_ring.erstsz),
                IR_ERSTBA_LO => st.event_ring.erstba,
                IR_ERSTBA_HI => st.event_ring.erstba >> 32,
                IR_ERDP_LO => st.event_ring.erdp,
                IR_ERDP_HI => st.event_ring.erdp >> 32,
                _ => 0,
            },
            _ => 0,
        };
        match size {
            1 => val & 0xff,
            2 => val & 0xffff,
            4 => val & 0xffff_ffff,
            _ => val,
        }
    }

    fn bar_write(&self, bar: u8, offset: u64, size: usize, val: u64) {
        if bar != 0 || offset >= BAR0_SIZE {
            return;
        }
        if offset >= u64::from(MSIX_TABLE_OFF) && offset < u64::from(MSIX_PBA_OFF) {
            self.msix.table_write(offset - u64::from(MSIX_TABLE_OFF), size, val, self.irq_sink.as_ref());
            return;
        }
        if offset >= u64::from(MSIX_PBA_OFF) {
            return;
        }
        if offset >= DBOFF && offset < u64::from(MSIX_TABLE_OFF) {
            let slot = ((offset - DBOFF) / 4) as usize;
            self.ring_doorbell(slot, val as u32);
            return;
        }

        let mut emit_ports = false;
        let mut psc_port: Option<u8> = None;
        let mut do_deassert = false;
        {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            match offset {
                OP_USBCMD => {
                    let v = val as u32;
                    if (v & USBCMD_HCRST) != 0 {
                        st.hard_reset();
                        do_deassert = true;
                    } else {
                        let was_running = (st.usbcmd & USBCMD_RS) != 0;
                        st.usbcmd = v
                            & (USBCMD_RS | USBCMD_INTE | USBCMD_HSEE | USBCMD_CSS | USBCMD_CRS | USBCMD_EWE);
                        if (st.usbcmd & USBCMD_RS) != 0 {
                            st.usbsts &= !USBSTS_HCH;
                            if !was_running {
                                emit_ports = true;
                            }
                        } else {
                            st.usbsts |= USBSTS_HCH;
                        }
                    }
                }
                OP_USBSTS => {
                    st.usbsts &= !((val as u32) & USBSTS_W1C_MASK);
                    if (st.usbsts & USBSTS_EINT) == 0 {
                        do_deassert = true;
                    }
                }
                OP_DNCTRL => st.dnctrl = (val as u32) & 0xffff,
                OP_CRCR_LO => {
                    let full =
                        if size == 8 { val } else { (st.crcr & 0xffff_ffff_0000_0000) | (val & 0xffff_ffff) };
                    st.crcr = full & (CRCR_PTR_MASK | CRCR_RCS | CRCR_CS | CRCR_CA);
                    if (full & CRCR_PTR_MASK) != 0 {
                        st.cmd_cursor.dequeue = full & CRCR_PTR_MASK;
                        st.cmd_cursor.cycle = (full & CRCR_RCS) != 0;
                    }
                }
                OP_CRCR_HI => {
                    st.crcr = (st.crcr & 0xffff_ffff) | ((val & 0xffff_ffff) << 32);
                    if (st.crcr & CRCR_PTR_MASK) != 0 {
                        st.cmd_cursor.dequeue = st.crcr & CRCR_PTR_MASK;
                        st.cmd_cursor.cycle = (st.crcr & CRCR_RCS) != 0;
                    }
                }
                OP_DCBAAP_LO => {
                    st.dcbaap = if size == 8 {
                        val & !0x3f
                    } else {
                        ((st.dcbaap & 0xffff_ffff_0000_0000) | (val & 0xffff_ffff)) & !0x3f
                    };
                }
                OP_DCBAAP_HI => {
                    st.dcbaap = (st.dcbaap & 0xffff_ffff) | ((val & 0xffff_ffff) << 32);
                }
                OP_CONFIG => st.config = (val as u32) & 0xff,
                x if (PORT_REGS_BASE..PORT_REGS_BASE + (MAX_PORTS as u64) * PORT_REGS_STRIDE)
                    .contains(&x) =>
                {
                    let idx = ((x - PORT_REGS_BASE) / PORT_REGS_STRIDE) as usize;
                    let off = (x - PORT_REGS_BASE) % PORT_REGS_STRIDE;
                    if off == PORT_OFF_PORTSC {
                        let w = val as u32;
                        let p = &mut st.ports[idx];
                        p.portsc &= !(w & PORTSC_W1C_MASK);
                        if (w & PORTSC_PP) != 0 {
                            p.portsc |= PORTSC_PP;
                        }
                        if (w & PORTSC_LWS) != 0 {
                            p.portsc = (p.portsc & !PORTSC_PLS_MASK) | (w & PORTSC_PLS_MASK);
                        }
                        if ((w & PORTSC_PR) != 0 || (w & PORTSC_WPR) != 0) && p.connected_speed.is_some() {
                            let speed = p.connected_speed.unwrap_or(SPEED_HIGH);
                            let keep_w1c = p.portsc & PORTSC_W1C_MASK;
                            let change =
                                if (w & PORTSC_WPR) != 0 { PORTSC_WRC | PORTSC_PRC } else { PORTSC_PRC };
                            p.portsc = PORTSC_PP
                                | PORTSC_CCS
                                | PORTSC_PED
                                | PORTSC_PLS_U0
                                | keep_w1c
                                | change
                                | (speed << PORTSC_SPEED_SHIFT);
                            if let Some(dev) = st.device_mut((idx + 1) as u8) {
                                dev.reset();
                            }
                            if (st.usbsts & USBSTS_HCH) == 0 {
                                psc_port = Some((idx + 1) as u8);
                            }
                        }
                    } else if off == PORT_OFF_PORTPMSC {
                        st.ports[idx].portpmsc = val as u32;
                    }
                }
                x if (RT_IR0_BASE..RT_IR0_BASE + 0x20).contains(&x) => match x - RT_IR0_BASE {
                    IR_IMAN => {
                        let w = val as u32;
                        if (w & IMAN_IP) != 0 {
                            st.event_ring.iman &= !IMAN_IP;
                            do_deassert = true;
                        }
                        st.event_ring.iman = (st.event_ring.iman & !IMAN_IE) | (w & IMAN_IE);
                    }
                    IR_IMOD => st.event_ring.imod = val as u32,
                    IR_ERSTSZ => st.event_ring.erstsz = (val as u32) & 0xffff,
                    IR_ERSTBA_LO => {
                        let addr = if size == 8 {
                            val
                        } else {
                            (st.event_ring.erstba & 0xffff_ffff_0000_0000) | (val & 0xffff_ffff)
                        };
                        st.event_ring.set_erstba(&self.mem, addr);
                    }
                    IR_ERSTBA_HI => {
                        let addr = (st.event_ring.erstba & 0xffff_ffff) | ((val & 0xffff_ffff) << 32);
                        st.event_ring.set_erstba(&self.mem, addr);
                    }
                    IR_ERDP_LO => {
                        let cur = if size == 8 {
                            val
                        } else {
                            (st.event_ring.erdp & 0xffff_ffff_0000_0000) | (val & 0xffff_ffff)
                        };
                        if (cur & ERDP_EHB) != 0 {
                            st.event_ring.erdp = cur & ERDP_PTR_MASK;
                            do_deassert = true;
                        } else {
                            st.event_ring.erdp = cur & ERDP_PTR_MASK;
                        }
                    }
                    IR_ERDP_HI => {
                        st.event_ring.erdp = (st.event_ring.erdp & 0xffff_ffff) | ((val & 0xffff_ffff) << 32);
                    }
                    _ => {}
                },
                _ => {}
            }
        }
        if do_deassert {
            self.deassert_intx();
        }
        if emit_ports {
            self.emit_initial_port_events();
        }
        if let Some(port_id) = psc_port {
            let irq = {
                let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
                st.usbsts |= USBSTS_PCD;
                st.enqueue_event(&self.mem, Trb::port_status_change(port_id))
            };
            if irq {
                self.signal_irq();
            }
        }
    }

    fn reset(&self) {
        self.msix.reset();
        self.intx_disabled.store(false, Ordering::Release);
        self.deassert_intx();
        *self.pci_cfg.lock().unwrap_or_else(|e| e.into_inner()) = PciConfigRegs::default();
        self.state.lock().unwrap_or_else(|e| e.into_inner()).hard_reset();
    }
}

#[cfg(test)]
mod tests;
