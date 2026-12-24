// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Hyper-V hypercalls and little-endian VMBus channel messages. Every channel
//! message starts with a u32 type and four reserved bytes.

use super::channel::OpenRequest;
use super::gpadl::read_words;
use super::ring::Rings;
use super::synic::*;
use super::{
    Binding, Bus, VMBUS_CHANNEL_ENUMERATE_DEVICE_INTERFACE, VMBUS_CHANNEL_NAMED_PIPE_MODE, VmbusBridge,
    VmbusChannelConfig, VmbusGuid, VmmError,
};

pub const VMBUS_VERSION_WIN8_1: u32 = 0x0003_0000;
pub const VMBUS_VERSION_WIN10: u32 = 0x0004_0000;
pub const VMBUS_VERSION_WIN10_V4_1: u32 = 0x0004_0001;
pub const VMBUS_VERSION_WIN10_V5: u32 = 0x0005_0000;
pub const VMBUS_VERSION_WIN10_V5_1: u32 = 0x0005_0001;
pub const VMBUS_VERSION_WIN10_V5_2: u32 = 0x0005_0002;
pub const VMBUS_VERSION_WIN10_V5_3: u32 = 0x0005_0003;

const OFFER_CHANNEL: u32 = 1;
const RESCIND: u32 = 2;
const REQUEST_OFFERS: u32 = 3;
const ALL_OFFERS_DELIVERED: u32 = 4;
const OPEN_CHANNEL: u32 = 5;
const OPEN_RESULT: u32 = 6;
const CLOSE_CHANNEL: u32 = 7;
const GPADL_HEADER: u32 = 8;
const GPADL_BODY: u32 = 9;
const GPADL_CREATED: u32 = 10;
const GPADL_TEARDOWN: u32 = 11;
const GPADL_TORNDOWN: u32 = 12;
const RELID_RELEASED: u32 = 13;
const INITIATE_CONTACT: u32 = 14;
const VERSION_RESPONSE: u32 = 15;
const UNLOAD: u32 = 16;
const UNLOAD_RESPONSE: u32 = 17;
const CONNECT_SOCKET: u32 = 21;
const MODIFY_CHANNEL: u32 = 22;
const CONNECT_RESULT: u32 = 23;
const MODIFY_RESPONSE: u32 = 24;
const FAST: u64 = 1 << 16;
pub(super) const MAX_PENDING: usize = 256;

// All use sites check the enclosing fixed-size structure before reading fields.
pub(super) fn le16(bytes: &[u8], offset: usize) -> u16 {
    u16::from_le_bytes(bytes[offset..offset + 2].try_into().unwrap())
}

pub(super) fn le32(bytes: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes(bytes[offset..offset + 4].try_into().unwrap())
}

pub(super) fn le64(bytes: &[u8], offset: usize) -> u64 {
    u64::from_le_bytes(bytes[offset..offset + 8].try_into().unwrap())
}

fn message(kind: u32, words: &[u32]) -> Vec<u8> {
    let mut bytes = vec![0; 8];
    bytes[..4].copy_from_slice(&kind.to_le_bytes());
    for word in words {
        bytes.extend(word.to_le_bytes());
    }
    bytes
}

pub(super) fn rescind(relid: u32) -> Vec<u8> {
    message(RESCIND, &[relid])
}

/// Why there is no connection from the guest's `endpoint` to `service`. Linux waits for one until its time is up,
/// whatever it's told.
pub(super) fn refused(endpoint: VmbusGuid, service: VmbusGuid) -> Vec<u8> {
    // STATUS_CONNECTION_REFUSED.
    const NOBODY_LISTENS: u32 = 0xC000_0236;
    let mut msg = message(CONNECT_RESULT, &[]);
    msg.extend(endpoint.0);
    msg.extend(service.0);
    msg.extend(NOBODY_LISTENS.to_le_bytes());
    msg
}

fn offer(relid: u32, cfg: VmbusChannelConfig) -> Vec<u8> {
    // The public device flag is 0x2000. On the wire this would
    // denote a Hyper-V socket, whereas ENUMERATE_DEVICE_INTERFACE is bit 0.
    let mut flags = cfg.channel_flags;
    if flags & VMBUS_CHANNEL_ENUMERATE_DEVICE_INTERFACE != 0 {
        flags = (flags & !VMBUS_CHANNEL_ENUMERATE_DEVICE_INTERFACE) | 1;
    }
    offer_with(relid, cfg, flags)
}

/// A connection that the guest has asked for, from its `endpoint`.
pub(super) fn socket_offer(relid: u32, endpoint: VmbusGuid, cfg: VmbusChannelConfig) -> Vec<u8> {
    // No user data: a pipe of bytes, and one that the guest has asked for, not the host.
    offer_socket(relid, endpoint, cfg, [0; 120])
}

/// A connection that the host asks for, from its `endpoint` to the guest's service.
pub(super) fn called_offer(relid: u32, endpoint: VmbusGuid, cfg: VmbusChannelConfig) -> Vec<u8> {
    // Behind the pipe's mode.
    const FROM_HOST: usize = 4;
    let mut user_data = [0; 120];
    user_data[FROM_HOST] = 1;
    offer_socket(relid, endpoint, cfg, user_data)
}

fn offer_socket(relid: u32, endpoint: VmbusGuid, cfg: VmbusChannelConfig, user_data: [u8; 120]) -> Vec<u8> {
    const SOCKET: u16 = 0x2000;
    let flags = SOCKET | VMBUS_CHANNEL_NAMED_PIPE_MODE | 1;
    offer_with(relid, VmbusChannelConfig { instance_id: endpoint, user_data, ..cfg }, flags)
}

fn offer_with(relid: u32, cfg: VmbusChannelConfig, flags: u16) -> Vec<u8> {
    let mut msg = message(OFFER_CHANNEL, &[]);
    msg.extend(cfg.class_id.0);
    msg.extend(cfg.instance_id.0);
    msg.extend([0; 16]);
    msg.extend(flags.to_le_bytes());
    msg.extend(cfg.mmio_size_mb.to_le_bytes());
    msg.extend(cfg.user_data);
    msg.extend([0; 4]); // primary channel, reserved
    msg.extend(relid.to_le_bytes());
    msg.extend([0, 0, 1, 0]); // no monitor, dedicated interrupt
    msg.extend(relid.to_le_bytes());
    msg
}

#[derive(Clone, Copy)]
pub(super) struct Contact {
    pub(super) version: u32,
    pub(super) target: u32,
    connection: u32,
    // Dedicated interrupts don't require polling the legacy pages.
    _interrupt_page: u64,
    _monitor_pages: [u64; 2],
}

impl Bus {
    /// Send what waits for the guest, as far as there is room. No call of the guest fails for what is left: its own
    /// message was carried out before this. Says whether the guest has the interrupt masked or turned off. It won't
    /// tell when it takes messages again, so somebody has to try later. After [`VmmError::Busy`] it does tell.
    #[must_use]
    pub fn drain(&mut self, synic: &dyn SynicBackend) -> bool {
        while let Some((vp, msg)) = self.pending.front() {
            match synic.post_message(*vp, VMBUS_MESSAGE_SINT, HV_MESSAGE_TYPE_VMBUS, msg) {
                Err(VmmError::Busy) => return false,
                Err(VmmError::NoDevice) => return true,
                _ => drop(self.pending.pop_front()),
            }
        }
        false
    }

    fn offered(&self, relid: u32) -> bool {
        self.offers.get(relid.wrapping_sub(1) as usize).is_some_and(|o| o.offered)
    }

    fn initiate(&mut self, connection: u32, msg: &[u8], num_vcpus: u32) -> Result<(), u16> {
        if msg.len() < 40 {
            return Err(HV_STATUS_INVALID_PARAMETER);
        }
        let version = le32(msg, 8);
        let target = le32(msg, 12);
        if target >= num_vcpus {
            return Err(HV_STATUS_INVALID_PARAMETER);
        }
        let supported = matches!(
            version,
            VMBUS_VERSION_WIN8_1
                | VMBUS_VERSION_WIN10
                | VMBUS_VERSION_WIN10_V4_1
                | VMBUS_VERSION_WIN10_V5
                | VMBUS_VERSION_WIN10_V5_1
                | VMBUS_VERSION_WIN10_V5_2
                | VMBUS_VERSION_WIN10_V5_3
        );
        // From version 5 on the guest goes on with the connection we name:
        // the one it asked on.
        let connection =
            if version >= VMBUS_VERSION_WIN10_V5 { connection } else { VMBUS_MESSAGE_CONNECTION_ID };
        if supported {
            // Version 5 replaced the interrupt-page field with a SINT
            // selector, for a contact on connection 4 only. Windows asks on
            // connection 1 and leaves it zero, which means SINT 2. Only
            // SINT 2 has a message resampler on each VP.
            if connection == VMBUS_MESSAGE_CONNECTION_ID_4 && msg[16] != VMBUS_MESSAGE_SINT {
                return Err(HV_STATUS_INVALID_PARAMETER);
            }
            self.disconnect(false);
            self.contact = Some(Contact {
                version,
                target,
                connection,
                _interrupt_page: if version < VMBUS_VERSION_WIN10 { le64(msg, 16) } else { 0 },
                _monitor_pages: [le64(msg, 24), le64(msg, 32)],
            });
        } else if self.pending.len() >= MAX_PENDING {
            // An unsupported version leaves the current connection intact.
            return Err(HV_STATUS_INSUFFICIENT_BUFFERS);
        }
        // Byte 8 is version_supported. Byte 9 is connection_state (SUCCESSFUL = 0).
        let reply = message(VERSION_RESPONSE, &[u32::from(supported), connection]);
        self.pending.push_back((target, reply));
        Ok(())
    }

    fn open(&mut self, bridge: &VmbusBridge, msg: &[u8], num_vcpus: u32) -> Result<(), VmmError> {
        let relid = le32(msg, 8);
        let gpadl = le32(msg, 16);
        let vp = le32(msg, 20);
        if !self.offered(relid) || vp >= num_vcpus {
            return Err(VmmError::bad_argument("invalid VMBus relid or VP"));
        }
        let offer = &mut self.offers[(relid - 1) as usize];
        if offer.open.is_some() || offer.rescinded {
            return Err(VmmError::Busy);
        }
        let list = self.gpadls.get(relid, gpadl).ok_or(VmmError::NoDevice)?;
        let rings = Rings::new(list, le32(msg, 24) as usize)?;
        let request = OpenRequest {
            relid,
            open_id: le32(msg, 12),
            gpadl,
            vp,
            buffers: self.gpadls.ready(),
            late: self.late.clone(),
            user_data: msg[28..148].try_into().unwrap(),
        };
        offer.open = Some(Binding::open(
            request,
            rings,
            offer.device.clone(),
            bridge.synic.clone(),
            self.worker.as_ref(),
        )?);
        Ok(())
    }

    fn control(&mut self, bridge: &VmbusBridge, connection: u32, msg: &[u8]) -> Result<(), u16> {
        if msg.len() < 8 || self.stopped {
            return Err(HV_STATUS_INVALID_PARAMETER);
        }
        let kind = le32(msg, 0);
        let num_vcpus = bridge.synic.num_vcpus().unwrap_or(self.observed_vcpus).min(256);
        // A successful contact and UNLOAD discard all stale replies before
        // queuing their response. They must work even when the FIFO is full.
        if kind == INITIATE_CONTACT {
            return self.initiate(connection, msg, num_vcpus);
        }
        // Reserve all replies before changing channel state so a full queue
        // never leaves a half-open channel or a truncated set of offers.
        let replies = match kind {
            REQUEST_OFFERS => self.offers.len() + 1,
            // The offer, or that there is none.
            CONNECT_SOCKET => 1,
            CLOSE_CHANNEL | RESCIND | RELID_RELEASED | UNLOAD => 0,
            MODIFY_CHANNEL if self.contact.is_some_and(|c| c.version < VMBUS_VERSION_WIN10_V5_3) => 0,
            _ => 1,
        };
        if self.pending.len() + replies > MAX_PENDING {
            return Err(HV_STATUS_INSUFFICIENT_BUFFERS);
        }
        let contact = self.contact.ok_or(HV_STATUS_INVALID_CONNECTION_ID)?;
        let vp = contact.target;
        let reply = match kind {
            REQUEST_OFFERS => {
                let fixed = self.offers.iter_mut().enumerate().filter(|(_, entry)| !entry.device.is_socket());
                for (i, entry) in fixed {
                    self.pending.push_back((vp, offer(i as u32 + 1, entry.device.config())));
                    entry.offered = true;
                }
                message(ALL_OFFERS_DELIVERED, &[])
            }
            GPADL_HEADER | GPADL_BODY if msg.len() >= 16 => {
                let handle = le32(msg, 12);
                let (relid, result) = if kind == GPADL_HEADER {
                    let relid = le32(msg, 8);
                    let result = if self.offered(relid) && msg.len() >= 20 {
                        self.gpadls.header(&bridge.mem, msg)
                    } else {
                        Err(VmmError::NoDevice)
                    };
                    (relid, result)
                } else {
                    let relid = self.gpadls.pending_relid(handle).ok_or(HV_STATUS_INVALID_PARAMETER)?;
                    (relid, self.gpadls.body(&bridge.mem, msg))
                };
                if matches!(result, Ok(false)) {
                    return Ok(());
                }
                message(GPADL_CREATED, &[relid, handle, u32::from(result.is_err())])
            }
            GPADL_TEARDOWN if msg.len() >= 16 => {
                let relid = le32(msg, 8);
                let handle = le32(msg, 12);
                if self.binding(relid).is_some_and(|b| b.gpadl == handle) {
                    self.close(relid);
                }
                self.gpadls.remove(relid, handle);
                message(GPADL_TORNDOWN, &[handle])
            }
            OPEN_CHANNEL if msg.len() >= 148 => {
                let failed = self.open(bridge, msg, num_vcpus).is_err();
                message(OPEN_RESULT, &[le32(msg, 8), le32(msg, 12), u32::from(failed)])
            }
            CONNECT_SOCKET if contact.version >= VMBUS_VERSION_WIN10 && msg.len() >= 40 => {
                let guid = |at: usize| VmbusGuid(msg[at..at + 16].try_into().unwrap());
                self.connect(guid(8), guid(24))
            }
            CLOSE_CHANNEL | RELID_RELEASED | RESCIND if msg.len() >= 12 => {
                let relid = le32(msg, 8);
                self.close(relid);
                if kind != CLOSE_CHANNEL && self.offered(relid) {
                    let offer = &mut self.offers[(relid - 1) as usize];
                    offer.offered = false;
                    offer.rescinded = false;
                    self.gpadls.release(relid);
                }
                // A socket that the guest has closed isn't opened again. The guest waits for us to say so.
                self.take_back(relid);
                return Ok(());
            }
            MODIFY_CHANNEL if contact.version >= VMBUS_VERSION_WIN10_V4_1 && msg.len() >= 16 => {
                let relid = le32(msg, 8);
                let target = le32(msg, 12);
                let mut status = 1;
                if target < num_vcpus
                    && let Some(binding) = self.binding(relid)
                {
                    binding.set_vp(target);
                    status = 0;
                }
                if contact.version < VMBUS_VERSION_WIN10_V5_3 {
                    return Ok(());
                }
                message(MODIFY_RESPONSE, &[relid, status])
            }
            UNLOAD => {
                self.disconnect(false);
                message(UNLOAD_RESPONSE, &[])
            }
            _ => return Err(HV_STATUS_INVALID_PARAMETER),
        };
        self.pending.push_back((vp, reply));
        // A socket is opened once or not at all.
        if matches!(kind, OPEN_CHANNEL | GPADL_TEARDOWN) && self.binding(le32(msg, 8)).is_none() {
            self.take_back(le32(msg, 8));
        }
        Ok(())
    }
}

impl VmbusBridge {
    fn input<const N: usize>(&self, gpa: u64) -> Result<[u8; N], u16> {
        if gpa & 7 != 0 || (gpa & 4095) + N as u64 > 4096 {
            return Err(HV_STATUS_INVALID_ALIGNMENT);
        }
        let mut bytes = [0; N];
        read_words(&self.mem, gpa, &mut bytes).map_err(|_| HV_STATUS_INVALID_PARAMETER)?;
        Ok(bytes)
    }

    pub(super) fn hypercall(&self, call: HypercallInfo) -> Result<(), u16> {
        let fast = call.input & FAST != 0;
        match call.input as u16 {
            // Only for the calls there are. Any other is unknown, whatever else its input says.
            HVCALL_POST_MESSAGE | HVCALL_SIGNAL_EVENT if call.input >> 17 != 0 => {
                Err(HV_STATUS_INVALID_HYPERCALL_INPUT)
            }
            HVCALL_POST_MESSAGE => {
                if fast {
                    return Err(HV_STATUS_INVALID_HYPERCALL_INPUT);
                }
                let post = self.input::<HV_MESSAGE_SIZE>(call.params[0])?;
                let connection = le32(&post, 0);
                let size = le32(&post, 12) as usize;
                if size > HV_SYNIC_MAX_MSG_PAYLOAD || le32(&post, 8) != HV_MESSAGE_TYPE_VMBUS {
                    return Err(HV_STATUS_INVALID_PARAMETER);
                }
                let mut bus = self.bus.lock().unwrap();
                bus.observe_vp(call.vcpu_idx);
                if !matches!(connection, VMBUS_MESSAGE_CONNECTION_ID | VMBUS_MESSAGE_CONNECTION_ID_4)
                    && !bus.contact.is_some_and(|c| c.connection == connection)
                {
                    return Err(HV_STATUS_INVALID_CONNECTION_ID);
                }
                bus.control(self, connection, &post[16..16 + size])?;
                if bus.drain(self.synic.as_ref()) {
                    bus.late.ask();
                }
                Ok(())
            }
            HVCALL_SIGNAL_EVENT => {
                let input = if fast || call.signal_event_inlined {
                    call.params[0]
                } else {
                    u64::from_le_bytes(self.input(call.params[0])?)
                };
                if input >> 32 >= (HV_EVENT_FLAGS_BYTE_COUNT * 8) as u64 {
                    return Err(HV_STATUS_INVALID_PARAMETER);
                }
                let binding =
                    self.bus.lock().unwrap().binding(input as u32).ok_or(HV_STATUS_INVALID_CONNECTION_ID)?;
                // KVM normally consumes registered events in-kernel. Any
                // signal exiting to userspace still needs to reach the device.
                binding.signal();
                Ok(())
            }
            _ => Err(HV_STATUS_INVALID_HYPERCALL_CODE),
        }
    }
}
