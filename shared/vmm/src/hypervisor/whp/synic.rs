// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Hyper-V's synthetic interrupt controller (SynIC), which carries a VMBus.
//!
//! The hypervisor has all of it: the registers, the pages with the messages and events, which only the guest
//! sees, the page it makes hypercalls through, and the events it signals to us. So nothing here can disagree
//! with it about their state, nor has to put it back at a reset. What it leaves to us is one hypercall, the
//! guest's HvPostMessage. It hands that on with all others it doesn't know, see [`answer`].

use std::collections::HashMap;
use std::ffi::c_void;
use std::sync::{Arc, Mutex, MutexGuard};

use windows_sys::Win32::System::Hypervisor::*;
use windows_sys::core::HRESULT;

use super::api::{Aligned, check};
use super::partition::WhpPartition;
use super::vcpu::{after, raise};
use crate::devices::vmbus::{
    HV_EVENT_FLAGS_BYTE_COUNT, HV_MESSAGE_SIZE, HV_MESSAGE_TYPE_NONE, HV_STATUS_INVALID_HYPERCALL_CODE,
    HV_SYNIC_MAX_MSG_PAYLOAD, HV_SYNIC_SINT_COUNT, HV_X64_MSR_EOM, HypercallInfo, SynicBackend,
    SynicMsrUpdate, VmbusExitHandler,
};
use crate::error::VmmError;
use crate::os::RawObject;

#[cfg(test)]
mod tests;

/// Where `WHvX64RegisterDeliverabilityNotifications` has its 16 bits for the SINTs.
const SINTS_SHIFT: u32 = 48;

/// A connection whose signals from the guest set an event object of ours.
struct Port {
    event: RawObject,
    handle: *mut c_void,
}

// SAFETY: the handle is a name that only Windows gives a meaning, and may be used on any thread.
unsafe impl Send for Port {}

/// Sends messages and events to a guest, and connects its signals to event objects.
pub struct WhpSynic {
    partition: Arc<WhpPartition>,
    /// For each processor the SINTs that had no room for a message. Always what its register says, so that
    /// one more doesn't take the place of the others.
    full: Vec<Mutex<u16>>,
    ports: Mutex<HashMap<u32, Port>>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

/// Tell apart what a guest may bring about by itself.
fn delivered(call: &str, result: HRESULT) -> Result<(), VmmError> {
    const ERROR_HV_INVALID_SYNIC_STATE: HRESULT = 0xc035_0018_u32 as HRESULT;
    const ERROR_HV_OBJECT_IN_USE: HRESULT = 0xc035_0019_u32 as HRESULT;
    match result {
        // The guest hasn't set up this SINT, or turned it off, or masked it. The message is lost in each case,
        // while KVM leaves one for a masked SINT in its place, where the guest may still look for it.
        ERROR_HV_INVALID_SYNIC_STATE => Err(VmmError::NoDevice),
        // The last message is still in its place.
        ERROR_HV_OBJECT_IN_USE => Err(VmmError::Busy),
        other => check(call, other),
    }
}

impl WhpSynic {
    pub fn new(partition: Arc<WhpPartition>) -> Self {
        let full = (0..partition.num_vcpus()).map(|_| Mutex::default()).collect();
        Self { partition, full, ports: Mutex::default() }
    }

    fn check_target(&self, vp: u32, sint: u8) -> Result<(), VmmError> {
        if vp >= self.partition.num_vcpus() || usize::from(sint) >= HV_SYNIC_SINT_COUNT {
            return Err(VmmError::bad_argument(format!("no SINT {sint} on processor {vp}")));
        }
        Ok(())
    }

    /// Have `vp` leave the guest once there is room in one of `sints`. The hypervisor asks the guest to say
    /// when it is done with the message in the way. If it is already, the processor leaves at once.
    fn watch(&self, vp: u32, sints: u16) -> Result<(), VmmError> {
        let value = WHV_REGISTER_VALUE { Reg64: u64::from(sints) << SINTS_SHIFT };
        self.partition.set_registers(vp, &[WHvX64RegisterDeliverabilityNotifications], &[value])
    }
}

impl SynicBackend for WhpSynic {
    fn num_vcpus(&self) -> Option<u32> {
        Some(self.partition.num_vcpus())
    }

    fn post_message(&self, vp_index: u32, sint: u8, msg_type: u32, payload: &[u8]) -> Result<(), VmmError> {
        if msg_type == HV_MESSAGE_TYPE_NONE || payload.len() > HV_SYNIC_MAX_MSG_PAYLOAD {
            return Err(VmmError::bad_argument("invalid SynIC message type or payload length"));
        }
        self.check_target(vp_index, sint)?;
        // The type, the length, flags for the hypervisor to set, the sender, and what it says.
        let mut message = Aligned([0u8; HV_MESSAGE_SIZE]);
        message.0[..4].copy_from_slice(&msg_type.to_le_bytes());
        message.0[4] = payload.len() as u8;
        message.0[8..16].copy_from_slice(&u64::from(vp_index).to_le_bytes());
        message.0[16..16 + payload.len()].copy_from_slice(payload);
        // SAFETY: the partition is live, and `message` has the size said, which Windows only reads.
        let result = unsafe {
            (self.partition.api.WHvPostVirtualProcessorSynicMessage)(
                self.partition.handle,
                vp_index,
                u32::from(sint),
                message.0.as_ptr().cast(),
                HV_MESSAGE_SIZE as u32,
            )
        };
        let result = delivered("WHvPostVirtualProcessorSynicMessage", result);
        if result == Err(VmmError::Busy) {
            let mut full = lock(&self.full[vp_index as usize]);
            *full |= 1 << sint;
            self.watch(vp_index, *full)?;
        }
        result
    }

    fn signal_event_flag(&self, vp_index: u32, sint: u8, flag: u16) -> Result<(), VmmError> {
        if usize::from(flag) >= HV_EVENT_FLAGS_BYTE_COUNT * 8 {
            return Err(VmmError::bad_argument("SynIC event flag out of range"));
        }
        self.check_target(vp_index, sint)?;
        let event = WHV_SYNIC_EVENT_PARAMETERS {
            VpIndex: vp_index,
            TargetSint: sint,
            FlagNumber: flag,
            ..Default::default()
        };
        // SAFETY: the partition is live. Whether the flag was set before is of no interest, and may be left out.
        let result = unsafe {
            (self.partition.api.WHvSignalVirtualProcessorSynicEvent)(
                self.partition.handle,
                event,
                std::ptr::null_mut(),
            )
        };
        delivered("WHvSignalVirtualProcessorSynicEvent", result)
    }

    fn register_eventfd(&self, conn_id: u32, event: RawObject) -> Result<(), VmmError> {
        let mut ports = lock(&self.ports);
        if ports.contains_key(&conn_id) {
            return Err(VmmError::Exists);
        }
        let parameters = Aligned(WHV_NOTIFICATION_PORT_PARAMETERS {
            NotificationPortType: WHvNotificationPortTypeEvent,
            Reserved: 0,
            Anonymous: WHV_NOTIFICATION_PORT_PARAMETERS_0 {
                Event: WHV_NOTIFICATION_PORT_PARAMETERS_0_0 { ConnectionId: conn_id },
            },
        });
        let mut handle = std::ptr::null_mut();
        // SAFETY: the partition is live, `parameters` is complete and `handle` a valid place. Windows checks
        // the event, and keeps a reference of its own to it.
        let result = unsafe {
            (self.partition.api.WHvCreateNotificationPort)(
                self.partition.handle,
                &parameters.0,
                event as _,
                &mut handle,
            )
        };
        check("WHvCreateNotificationPort", result)?;
        ports.insert(conn_id, Port { event, handle });
        Ok(())
    }

    fn unregister_eventfd(&self, conn_id: u32, event: RawObject) -> Result<(), VmmError> {
        let mut ports = lock(&self.ports);
        // One that was opened again since is not the caller's any more.
        let Some(port) = ports.get(&conn_id).filter(|port| port.event == event) else {
            return Err(VmmError::bad_argument("no such event for a connection"));
        };
        self.delete(port)?;
        ports.remove(&conn_id);
        Ok(())
    }

    /// Only a processor that left for [`Self::watch`] says something here, with the SINTs in `control`. The
    /// caller tries again to send what waits, and hears [`VmmError::Busy`] again where there is no room yet.
    fn on_synic_msr(&self, update: SynicMsrUpdate) {
        let Some(full) = self.full.get(update.vcpu_idx as usize) else { return };
        let mut full = lock(full);
        *full &= !(update.control as u16);
        if let Err(err) = self.watch(update.vcpu_idx, *full) {
            eprintln!("guesthouse-vmm: watch the messages of processor {}: {err}", update.vcpu_idx);
        }
    }

    /// The hypervisor resets the rest, but not what a processor is to leave for.
    fn reset(&self) {
        for (vp, full) in self.full.iter().enumerate() {
            let mut full = lock(full);
            *full = 0;
            if let Err(err) = self.watch(vp as u32, 0) {
                eprintln!("guesthouse-vmm: forget the messages of processor {vp}: {err}");
            }
        }
    }
}

impl WhpSynic {
    fn delete(&self, port: &Port) -> Result<(), VmmError> {
        // SAFETY: the partition is live, and the port one of its own that is deleted once.
        let result =
            unsafe { (self.partition.api.WHvDeleteNotificationPort)(self.partition.handle, port.handle) };
        check("WHvDeleteNotificationPort", result)
    }
}

impl Drop for WhpSynic {
    fn drop(&mut self) {
        for port in lock(&self.ports).values() {
            let _ = self.delete(port);
        }
    }
}

/// Tell the VMBus that processor `vp` has room for messages again.
pub(super) fn room_for_messages(vmbus: &dyn VmbusExitHandler, vp: u32, sints: u16) {
    vmbus.on_synic_msr(SynicMsrUpdate {
        vcpu_idx: vp,
        msr: HV_X64_MSR_EOM,
        control: u64::from(sints),
        ..Default::default()
    });
}

/// Carry out a hypercall that the hypervisor doesn't know, and put its result in the guest's registers.
/// They are as in the TLFS, "Hypercall Interface". All of these calls leave the other registers alone.
pub(super) fn answer(
    partition: &WhpPartition,
    vp: u32,
    vmbus: Option<&dyn VmbusExitHandler>,
    context: &WHV_VP_EXIT_CONTEXT,
    call: &WHV_HYPERCALL_CONTEXT,
) -> Result<(), VmmError> {
    const CPL: u16 = 3;
    const PROTECTED: u16 = 1 << 2;
    const LMA: u16 = 1 << 4;
    const LONG: u16 = 1 << 13;
    let number = |value| WHV_REGISTER_VALUE { Reg64: value };
    // SAFETY: every bit pattern of both is a valid number.
    let (state, code) = unsafe { (context.ExecutionState.AsUINT16, context.Cs.Anonymous.Attributes) };
    // SAFETY: every bit pattern is a valid number.
    let enabled = unsafe { partition.registers(vp, &[WHvX64RegisterHypercall])?[0].Reg64 } & 1 != 0;
    // Windows hands on calls that are none as well: only the guest's system may make one, not its programs, and
    // only after it has turned them on.
    if state & (CPL | PROTECTED) != PROTECTED || !enabled {
        const INVALID_OPCODE: u32 = 6;
        return raise(partition, vp, INVALID_OPCODE, false);
    }
    let longmode = state & LMA != 0 && code & LONG != 0;
    let pair = |high: u64, low: u64| (high & 0xffff_ffff) << 32 | low & 0xffff_ffff;
    let (input, params) = if longmode {
        (call.Rcx, [call.Rdx, call.R8])
    } else {
        (pair(call.Rdx, call.Rax), [pair(call.Rbx, call.Rcx), pair(call.Rdi, call.Rsi)])
    };
    let info = HypercallInfo { vcpu_idx: vp, input, params, longmode, signal_event_inlined: false };
    let result = match vmbus {
        Some(vmbus) => vmbus.on_hypercall(info),
        None => u64::from(HV_STATUS_INVALID_HYPERCALL_CODE),
    };
    let next = number(after(context));
    if longmode {
        partition.set_registers(vp, &[WHvX64RegisterRax, WHvX64RegisterRip], &[number(result), next])
    } else {
        let names = [WHvX64RegisterRax, WHvX64RegisterRdx, WHvX64RegisterRip];
        partition.set_registers(vp, &names, &[number(result & 0xffff_ffff), number(result >> 32), next])
    }
}
