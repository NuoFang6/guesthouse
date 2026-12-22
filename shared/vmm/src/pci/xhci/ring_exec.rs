// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! xHCI Command Ring execution and Control/Bulk/Interrupt Transfer TD engine.

use super::XhciState;
use super::device::{ControlResult, SetupPacket, TransferResult};
use super::regs::*;
use super::trb::Trb;
use crate::mem::GuestMemory;

/// Process one Command Ring TRB. Returns `true` if an interrupt should be raised.
pub(super) fn process_command(st: &mut XhciState, mem: &GuestMemory, cmd_gpa: u64, trb: Trb) -> bool {
    let (cc, slot_out) = match trb.trb_type() {
        TRB_ENABLE_SLOT => cmd_enable_slot(st),
        TRB_DISABLE_SLOT => cmd_disable_slot(st, trb.slot_id()),
        TRB_ADDRESS_DEVICE => cmd_address_device(st, mem, trb),
        TRB_CONFIGURE_ENDPOINT => cmd_configure_endpoint(st, mem, trb),
        TRB_EVALUATE_CONTEXT => cmd_evaluate_context(st, mem, trb),
        TRB_RESET_ENDPOINT => cmd_reset_endpoint(st, mem, trb),
        TRB_STOP_ENDPOINT => cmd_stop_endpoint(st, mem, trb),
        TRB_SET_TR_DEQUEUE => cmd_set_tr_dequeue(st, mem, trb),
        TRB_RESET_DEVICE => cmd_reset_device(st, mem, trb.slot_id()),
        TRB_NOOP_CMD => (CC_SUCCESS, trb.slot_id()),
        _ => (CC_TRB_ERROR, trb.slot_id()),
    };
    st.enqueue_event(mem, Trb::cmd_completion(cmd_gpa, cc, slot_out))
}

fn cmd_enable_slot(st: &mut XhciState) -> (u32, u8) {
    let max_slots = (st.config as usize).min(MAX_SLOTS);
    for (idx, slot) in st.slots.iter_mut().enumerate().take(max_slots) {
        if !slot.enabled {
            *slot = super::SlotState { enabled: true, ..Default::default() };
            return (CC_SUCCESS, (idx + 1) as u8);
        }
    }
    (CC_NO_SLOTS_AVAILABLE, 0)
}

fn cmd_disable_slot(st: &mut XhciState, slot_id: u8) -> (u32, u8) {
    let Some(idx) = slot_idx(slot_id) else { return (CC_SLOT_NOT_ENABLED, slot_id) };
    if !st.slots[idx].enabled {
        return (CC_SLOT_NOT_ENABLED, slot_id);
    }
    st.slots[idx] = super::SlotState::default();
    (CC_SUCCESS, slot_id)
}

fn read_u32(mem: &GuestMemory, gpa: u64) -> Option<u32> {
    let mut b = [0u8; 4];
    mem.read_bytes(gpa, &mut b)?;
    Some(u32::from_le_bytes(b))
}

fn read_u64(mem: &GuestMemory, gpa: u64) -> Option<u64> {
    let mut b = [0u8; 8];
    mem.read_bytes(gpa, &mut b)?;
    Some(u64::from_le_bytes(b))
}

fn write_u32(mem: &GuestMemory, gpa: u64, val: u32) -> bool {
    mem.write_bytes(gpa, &val.to_le_bytes()).is_some()
}

fn write_u64(mem: &GuestMemory, gpa: u64, val: u64) -> bool {
    mem.write_bytes(gpa, &val.to_le_bytes()).is_some()
}

fn write_ep_state(mem: &GuestMemory, dev_ctx_gpa: u64, dci: usize, state: u32) {
    if dev_ctx_gpa == 0 {
        return;
    }
    let off = dev_ctx_gpa + (dci as u64) * 0x20;
    if let Some(dw0) = read_u32(mem, off) {
        write_u32(mem, off, (dw0 & !0x7) | (state & 0x7));
    }
}

fn copy_ctx(mem: &GuestMemory, src: u64, dst: u64) -> bool {
    let mut buf = [0u8; 32];
    mem.read_bytes(src, &mut buf).is_some() && mem.write_bytes(dst, &buf).is_some()
}

fn cmd_address_device(st: &mut XhciState, mem: &GuestMemory, trb: Trb) -> (u32, u8) {
    let slot_id = trb.slot_id();
    let Some(idx) = slot_idx(slot_id) else { return (CC_SLOT_NOT_ENABLED, slot_id) };
    if !st.slots[idx].enabled {
        return (CC_SLOT_NOT_ENABLED, slot_id);
    }
    let bsr = (trb.control & (1 << 9)) != 0;
    let input_ctx = trb.param & !0xf;
    let Some(dev_ctx_ptr) = read_u64(mem, st.dcbaap.wrapping_add(u64::from(slot_id) * 8)) else {
        return (CC_PARAMETER_ERROR, slot_id);
    };
    if input_ctx == 0 || dev_ctx_ptr == 0 {
        return (CC_PARAMETER_ERROR, slot_id);
    }
    // Input Context (CSZ=0 -> 32B): 0x00=Input Control, 0x20=Slot, 0x40=EP0.
    let Some(slot_dw1) = read_u32(mem, input_ctx + 0x24) else {
        return (CC_PARAMETER_ERROR, slot_id);
    };
    let port_id = ((slot_dw1 >> 16) & 0xff) as u8;
    if port_id == 0
        || usize::from(port_id) > MAX_PORTS
        || st.ports[usize::from(port_id) - 1].connected_speed.is_none()
    {
        return (CC_PARAMETER_ERROR, slot_id);
    }
    let Some(ep0_dw1) = read_u32(mem, input_ctx + 0x44) else {
        return (CC_PARAMETER_ERROR, slot_id);
    };
    let Some(ep0_deq_raw) = read_u64(mem, input_ctx + 0x48) else {
        return (CC_PARAMETER_ERROR, slot_id);
    };

    // Copy Slot and EP0 contexts into Output Device Context (0x00=Slot, 0x20=EP0).
    let _ = copy_ctx(mem, input_ctx + 0x20, dev_ctx_ptr);
    let _ = copy_ctx(mem, input_ctx + 0x40, dev_ctx_ptr + 0x20);
    let new_state = if bsr { SLOT_STATE_DEFAULT } else { SLOT_STATE_ADDRESSED };
    let dev_addr = if bsr { 0 } else { u32::from(slot_id) };
    let slot_dw3 = (new_state << 27) | dev_addr;
    write_u32(mem, dev_ctx_ptr + 0x0c, slot_dw3);
    write_ep_state(mem, dev_ctx_ptr, 1, EP_STATE_RUNNING);

    let slot = &mut st.slots[idx];
    slot.port_id = port_id;
    slot.dev_ctx_gpa = dev_ctx_ptr;
    slot.slot_state = new_state;
    slot.eps[1].state = EP_STATE_RUNNING;
    slot.eps[1].cursor.dequeue = ep0_deq_raw & !0xf;
    slot.eps[1].cursor.cycle = (ep0_deq_raw & 1) != 0;
    slot.eps[1].max_packet = ((ep0_dw1 >> 16) & 0xffff) as u16;
    slot.eps[1].ep_type = ((ep0_dw1 >> 3) & 0x7) as u8;
    (CC_SUCCESS, slot_id)
}

fn cmd_configure_endpoint(st: &mut XhciState, mem: &GuestMemory, trb: Trb) -> (u32, u8) {
    let slot_id = trb.slot_id();
    let Some(idx) = slot_idx(slot_id) else { return (CC_SLOT_NOT_ENABLED, slot_id) };
    if !st.slots[idx].enabled {
        return (CC_SLOT_NOT_ENABLED, slot_id);
    }
    let dc = (trb.control & (1 << 9)) != 0;
    let dev_ctx = st.slots[idx].dev_ctx_gpa;
    if dc {
        for (dci, ep) in st.slots[idx].eps.iter_mut().enumerate().skip(2) {
            *ep = super::EndpointState::default();
            if dev_ctx != 0 {
                write_u32(mem, dev_ctx + (dci as u64) * 0x20, EP_STATE_DISABLED);
            }
        }
        st.slots[idx].slot_state = SLOT_STATE_ADDRESSED;
        if dev_ctx != 0 {
            let dw3 = (SLOT_STATE_ADDRESSED << 27) | u32::from(slot_id);
            write_u32(mem, dev_ctx + 0x0c, dw3);
        }
        return (CC_SUCCESS, slot_id);
    }

    let input_ctx = trb.param & !0xf;
    let (Some(drop_flags), Some(add_flags)) = (read_u32(mem, input_ctx), read_u32(mem, input_ctx + 4)) else {
        return (CC_PARAMETER_ERROR, slot_id);
    };
    for (dci, ep) in st.slots[idx].eps.iter_mut().enumerate().skip(2) {
        if (drop_flags & (1u32 << dci)) != 0 {
            *ep = super::EndpointState::default();
            if dev_ctx != 0 {
                write_u32(mem, dev_ctx + (dci as u64) * 0x20, EP_STATE_DISABLED);
            }
        }
        if (add_flags & (1u32 << dci)) != 0 {
            let in_off = input_ctx + ((dci as u64) + 1) * 0x20;
            let out_off = dev_ctx + (dci as u64) * 0x20;
            if let (Some(dw1), Some(deq_raw)) = (read_u32(mem, in_off + 4), read_u64(mem, in_off + 8)) {
                let _ = copy_ctx(mem, in_off, out_off);
                write_ep_state(mem, dev_ctx, dci, EP_STATE_RUNNING);
                ep.state = EP_STATE_RUNNING;
                ep.cursor.dequeue = deq_raw & !0xf;
                ep.cursor.cycle = (deq_raw & 1) != 0;
                ep.max_packet = ((dw1 >> 16) & 0xffff) as u16;
                ep.ep_type = ((dw1 >> 3) & 0x7) as u8;
            }
        }
    }
    if (add_flags & 1) != 0
        && dev_ctx != 0
        && let Some(slot_dw0) = read_u32(mem, input_ctx + 0x20)
    {
        write_u32(mem, dev_ctx, slot_dw0);
    }
    let any_data_ep = st.slots[idx].eps.iter().skip(2).any(|e| e.state != EP_STATE_DISABLED);
    let new_slot_state = if any_data_ep { SLOT_STATE_CONFIGURED } else { SLOT_STATE_ADDRESSED };
    st.slots[idx].slot_state = new_slot_state;
    if dev_ctx != 0 {
        let dw3 = (new_slot_state << 27) | u32::from(slot_id);
        write_u32(mem, dev_ctx + 0x0c, dw3);
    }
    (CC_SUCCESS, slot_id)
}

fn cmd_evaluate_context(st: &mut XhciState, mem: &GuestMemory, trb: Trb) -> (u32, u8) {
    let slot_id = trb.slot_id();
    let Some(idx) = slot_idx(slot_id) else { return (CC_SLOT_NOT_ENABLED, slot_id) };
    if !st.slots[idx].enabled {
        return (CC_SLOT_NOT_ENABLED, slot_id);
    }
    let input_ctx = trb.param & !0xf;
    let dev_ctx = st.slots[idx].dev_ctx_gpa;
    let Some(add_flags) = read_u32(mem, input_ctx + 4) else {
        return (CC_PARAMETER_ERROR, slot_id);
    };
    if (add_flags & (1 << 1)) != 0
        && let Some(dw1) = read_u32(mem, input_ctx + 0x44)
    {
        let max_pkt = ((dw1 >> 16) & 0xffff) as u16;
        st.slots[idx].eps[1].max_packet = max_pkt;
        if dev_ctx != 0
            && let Some(cur) = read_u32(mem, dev_ctx + 0x24)
        {
            write_u32(mem, dev_ctx + 0x24, (cur & 0xffff) | (u32::from(max_pkt) << 16));
        }
    }
    (CC_SUCCESS, slot_id)
}

fn cmd_reset_endpoint(st: &mut XhciState, mem: &GuestMemory, trb: Trb) -> (u32, u8) {
    let slot_id = trb.slot_id();
    let dci = ((trb.control >> 16) & 0x1f) as usize;
    let Some(idx) = slot_idx(slot_id) else { return (CC_SLOT_NOT_ENABLED, slot_id) };
    if !st.slots[idx].enabled || !(1..=31).contains(&dci) {
        return (CC_CONTEXT_STATE_ERROR, slot_id);
    }
    st.slots[idx].eps[dci].state = EP_STATE_STOPPED;
    let dev_ctx = st.slots[idx].dev_ctx_gpa;
    write_ep_state(mem, dev_ctx, dci, EP_STATE_STOPPED);
    (CC_SUCCESS, slot_id)
}

fn cmd_stop_endpoint(st: &mut XhciState, mem: &GuestMemory, trb: Trb) -> (u32, u8) {
    let slot_id = trb.slot_id();
    let dci = ((trb.control >> 16) & 0x1f) as usize;
    let Some(idx) = slot_idx(slot_id) else { return (CC_SLOT_NOT_ENABLED, slot_id) };
    if !st.slots[idx].enabled || !(1..=31).contains(&dci) {
        return (CC_CONTEXT_STATE_ERROR, slot_id);
    }
    st.slots[idx].eps[dci].state = EP_STATE_STOPPED;
    let dev_ctx = st.slots[idx].dev_ctx_gpa;
    write_ep_state(mem, dev_ctx, dci, EP_STATE_STOPPED);
    (CC_SUCCESS, slot_id)
}

fn cmd_set_tr_dequeue(st: &mut XhciState, mem: &GuestMemory, trb: Trb) -> (u32, u8) {
    let slot_id = trb.slot_id();
    let dci = ((trb.control >> 16) & 0x1f) as usize;
    let Some(idx) = slot_idx(slot_id) else { return (CC_SLOT_NOT_ENABLED, slot_id) };
    if !st.slots[idx].enabled || !(1..=31).contains(&dci) {
        return (CC_CONTEXT_STATE_ERROR, slot_id);
    }
    let dev_ctx = st.slots[idx].dev_ctx_gpa;
    let ep = &mut st.slots[idx].eps[dci];
    ep.cursor.dequeue = trb.param & !0xf;
    ep.cursor.cycle = (trb.param & 1) != 0;
    let deq_raw = ep.cursor.dequeue | u64::from(ep.cursor.cycle);
    if dev_ctx != 0 {
        write_u64(mem, dev_ctx + (dci as u64) * 0x20 + 0x08, deq_raw);
    }
    if ep.state == EP_STATE_HALTED || ep.state == EP_STATE_STOPPED {
        ep.state = EP_STATE_RUNNING;
        write_ep_state(mem, dev_ctx, dci, EP_STATE_RUNNING);
    }
    (CC_SUCCESS, slot_id)
}

fn cmd_reset_device(st: &mut XhciState, mem: &GuestMemory, slot_id: u8) -> (u32, u8) {
    let Some(idx) = slot_idx(slot_id) else { return (CC_SLOT_NOT_ENABLED, slot_id) };
    if !st.slots[idx].enabled {
        return (CC_SLOT_NOT_ENABLED, slot_id);
    }
    let port_id = st.slots[idx].port_id;
    if let Some(dev) = st.device_mut(port_id) {
        dev.reset();
    }
    let dev_ctx = st.slots[idx].dev_ctx_gpa;
    for (dci, ep) in st.slots[idx].eps.iter_mut().enumerate().skip(2) {
        *ep = super::EndpointState::default();
        if dev_ctx != 0 {
            write_u32(mem, dev_ctx + (dci as u64) * 0x20, EP_STATE_DISABLED);
        }
    }
    st.slots[idx].slot_state = SLOT_STATE_DEFAULT;
    if dev_ctx != 0 {
        if let Some(dw0) = read_u32(mem, dev_ctx) {
            write_u32(mem, dev_ctx, (dw0 & !(0x1f << 27)) | (1 << 27));
        }
        write_u32(mem, dev_ctx + 0x0c, SLOT_STATE_DEFAULT << 27);
    }
    (CC_SUCCESS, slot_id)
}

/// Complete parked Transfer TDs for any enabled slot bound to `port_id` and endpoint `dci`.
pub(super) fn wake_ep(st: &mut XhciState, mem: &GuestMemory, port_id: u8, dci: usize) -> bool {
    let mut irq = false;
    for slot_i in 0..MAX_SLOTS {
        if st.slots[slot_i].enabled
            && st.slots[slot_i].port_id == port_id
            && st.slots[slot_i].eps[dci].state == EP_STATE_RUNNING
        {
            irq |= complete_transfer_td(st, mem, slot_i, dci);
        }
    }
    irq
}

/// Drain ready Transfer TDs on `(slot_idx, dci)`. Returns `true` if an interrupt should fire.
pub(super) fn complete_transfer_td(st: &mut XhciState, mem: &GuestMemory, slot_i: usize, dci: usize) -> bool {
    if !st.slots[slot_i].enabled || st.slots[slot_i].eps[dci].state == EP_STATE_DISABLED {
        return false;
    }
    if st.slots[slot_i].eps[dci].state == EP_STATE_STOPPED {
        st.slots[slot_i].eps[dci].state = EP_STATE_RUNNING;
        let dev_ctx = st.slots[slot_i].dev_ctx_gpa;
        write_ep_state(mem, dev_ctx, dci, EP_STATE_RUNNING);
    }
    if dci == 1 { drain_control_ep(st, mem, slot_i) } else { drain_data_ep(st, mem, slot_i, dci) }
}

fn drain_control_ep(st: &mut XhciState, mem: &GuestMemory, slot_i: usize) -> bool {
    let slot_id = (slot_i + 1) as u8;
    let port_id = st.slots[slot_i].port_id;
    let mut irq = false;

    for _ in 0..MAX_RING_STEPS {
        let mut cursor = st.slots[slot_i].eps[1].cursor;
        let Some((setup_gpa, setup_trb)) = cursor.next(mem) else { break };
        if setup_trb.trb_type() == TRB_NOOP {
            st.slots[slot_i].eps[1].cursor = cursor;
            if setup_trb.ioc() {
                irq |=
                    st.enqueue_event(mem, Trb::transfer_event(setup_gpa, CC_SUCCESS, 0, slot_id, 1, false));
            }
            continue;
        }
        if setup_trb.trb_type() != TRB_SETUP_STAGE {
            st.slots[slot_i].eps[1].cursor = cursor;
            irq |= st.enqueue_event(mem, Trb::transfer_event(setup_gpa, CC_TRB_ERROR, 0, slot_id, 1, false));
            continue;
        }

        let setup = SetupPacket::from_bytes(setup_trb.inline_data());
        let mut data_trbs: Vec<(u64, Trb)> = Vec::new();
        let mut data_in = false;
        let mut data_ed_item: Option<(u64, Trb)> = None;
        let mut status_item: Option<(u64, Trb)> = None;
        let mut status_ed_item: Option<(u64, Trb)> = None;

        for _ in 0..MAX_RING_STEPS {
            let Some((gpa, trb)) = cursor.peek(mem) else { break };
            match trb.trb_type() {
                TRB_DATA_STAGE => {
                    cursor.advance();
                    data_in = trb.dir_in();
                    data_trbs.push((gpa, trb));
                }
                TRB_NORMAL => {
                    cursor.advance();
                    data_trbs.push((gpa, trb));
                }
                TRB_EVENT_DATA => {
                    cursor.advance();
                    if status_item.is_some() {
                        status_ed_item = Some((gpa, trb));
                        break;
                    }
                    // Data-stage Event Data ends the Data TD; keep scanning for Status Stage.
                    data_ed_item = Some((gpa, trb));
                }
                TRB_STATUS_STAGE => {
                    cursor.advance();
                    status_item = Some((gpa, trb));
                    if !trb.chain() {
                        break;
                    }
                }
                _ => break,
            }
        }
        st.slots[slot_i].eps[1].cursor = cursor;

        let mut data_out = Vec::new();
        if !data_in {
            for &(_, trb) in &data_trbs {
                let len = trb.transfer_len();
                if trb.idt() {
                    let bytes = trb.inline_data();
                    data_out.extend_from_slice(&bytes[..len.min(8)]);
                } else if len > 0 && trb.param != 0 {
                    let mut tmp = vec![0u8; len];
                    if mem.read_bytes(trb.param, &mut tmp).is_some() {
                        data_out.extend_from_slice(&tmp);
                    }
                }
            }
        }

        let res = match st.device_mut(port_id) {
            Some(dev) => dev.handle_control(setup, &data_out),
            None => ControlResult::Stall,
        };

        if setup_trb.ioc() {
            irq |= st.enqueue_event(mem, Trb::transfer_event(setup_gpa, CC_SUCCESS, 0, slot_id, 1, false));
        }
        let total_req: usize = data_trbs.iter().map(|(_, t)| t.transfer_len()).sum();
        let mut data_transferred = 0u32;
        let mut short_pkt = false;
        let cc = match res {
            ControlResult::DataIn(bytes) if data_in => {
                let mut pos = 0usize;
                for &(gpa, trb) in &data_trbs {
                    let len = trb.transfer_len();
                    let n = bytes.len().saturating_sub(pos).min(len);
                    if n > 0 && trb.param != 0 {
                        let _ = mem.write_bytes(trb.param, &bytes[pos..pos + n]);
                    }
                    pos += n;
                    let rem = (len - n) as u32;
                    if trb.ioc() || (trb.isp() && rem > 0) {
                        let ev_cc = if rem > 0 { CC_SHORT_PACKET } else { CC_SUCCESS };
                        irq |= st.enqueue_event(mem, Trb::transfer_event(gpa, ev_cc, rem, slot_id, 1, false));
                    }
                }
                data_transferred = pos as u32;
                short_pkt = pos < total_req;
                CC_SUCCESS
            }
            ControlResult::DataIn(_) | ControlResult::Ack => {
                if !data_in {
                    for &(gpa, trb) in &data_trbs {
                        if trb.ioc() {
                            irq |= st.enqueue_event(
                                mem,
                                Trb::transfer_event(gpa, CC_SUCCESS, 0, slot_id, 1, false),
                            );
                        }
                    }
                    data_transferred = data_out.len() as u32;
                }
                CC_SUCCESS
            }
            ControlResult::Stall => CC_STALL_ERROR,
        };

        let mut terminated_in_data = false;
        if let Some((_, data_ed)) = data_ed_item {
            if cc == CC_STALL_ERROR {
                irq |= st.enqueue_event(
                    mem,
                    Trb::transfer_event(data_ed.param, CC_STALL_ERROR, 0, slot_id, 1, true),
                );
                terminated_in_data = true;
            } else if data_ed.ioc() || short_pkt {
                let ev_cc = if short_pkt { CC_SHORT_PACKET } else { CC_SUCCESS };
                irq |= st.enqueue_event(
                    mem,
                    Trb::transfer_event(data_ed.param, ev_cc, data_transferred, slot_id, 1, true),
                );
            }
        }
        if !terminated_in_data {
            if let Some((status_gpa, status_trb)) = status_item
                && (status_trb.ioc() || (cc == CC_STALL_ERROR && status_ed_item.is_none()))
            {
                irq |= st.enqueue_event(mem, Trb::transfer_event(status_gpa, cc, 0, slot_id, 1, false));
            }
            if let Some((_, status_ed)) = status_ed_item
                && (status_ed.ioc() || cc == CC_STALL_ERROR)
            {
                irq |= st.enqueue_event(mem, Trb::transfer_event(status_ed.param, cc, 0, slot_id, 1, true));
            }
        }
    }
    irq
}

fn drain_data_ep(st: &mut XhciState, mem: &GuestMemory, slot_i: usize, dci: usize) -> bool {
    let slot_id = (slot_i + 1) as u8;
    let port_id = st.slots[slot_i].port_id;
    let ep_addr = dci_to_ep_addr(dci);
    let is_in = (ep_addr & 0x80) != 0;
    let mut irq = false;

    for _ in 0..MAX_RING_STEPS {
        let mut cursor = st.slots[slot_i].eps[dci].cursor;
        let Some((first_gpa, first_trb)) = cursor.peek(mem) else { break };
        if first_trb.trb_type() == TRB_NOOP {
            cursor.advance();
            st.slots[slot_i].eps[dci].cursor = cursor;
            if first_trb.ioc() {
                irq |= st.enqueue_event(
                    mem,
                    Trb::transfer_event(first_gpa, CC_SUCCESS, 0, slot_id, dci as u8, false),
                );
            }
            continue;
        }
        if first_trb.trb_type() != TRB_NORMAL && first_trb.trb_type() != TRB_EVENT_DATA {
            cursor.advance();
            st.slots[slot_i].eps[dci].cursor = cursor;
            irq |= st.enqueue_event(
                mem,
                Trb::transfer_event(first_gpa, CC_TRB_ERROR, 0, slot_id, dci as u8, false),
            );
            continue;
        }

        // Gather one complete Transfer Descriptor (all chained TRBs).
        let mut td_trbs: Vec<(u64, Trb)> = Vec::new();
        let mut total_bytes = 0usize;
        for _ in 0..MAX_RING_STEPS {
            let Some((gpa, trb)) = cursor.next(mem) else { break };
            if trb.trb_type() == TRB_NORMAL {
                total_bytes = total_bytes.saturating_add(trb.transfer_len());
            }
            let chained = trb.chain();
            td_trbs.push((gpa, trb));
            if !chained {
                break;
            }
        }
        if td_trbs.last().is_some_and(|(_, t)| t.chain()) {
            // Incomplete chained TD: wait for producer to publish the terminating TRB.
            break;
        }

        let mut data_out = Vec::new();
        if !is_in {
            for &(_, trb) in &td_trbs {
                if trb.trb_type() != TRB_NORMAL {
                    continue;
                }
                let len = trb.transfer_len();
                if trb.idt() {
                    let bytes = trb.inline_data();
                    data_out.extend_from_slice(&bytes[..len.min(8)]);
                } else if len > 0 && trb.param != 0 {
                    let mut tmp = vec![0u8; len];
                    if mem.read_bytes(trb.param, &mut tmp).is_some() {
                        data_out.extend_from_slice(&tmp);
                    }
                }
            }
        }

        let res = match st.device_mut(port_id) {
            Some(dev) => dev.handle_transfer(ep_addr, &data_out, total_bytes),
            None => TransferResult::Stall,
        };

        match res {
            TransferResult::Nak => {
                // Leave cursor parked at the start of this TD until data/report arrives.
                break;
            }
            TransferResult::Stall => {
                st.slots[slot_i].eps[dci].cursor = cursor;
                st.slots[slot_i].eps[dci].state = EP_STATE_HALTED;
                let dev_ctx = st.slots[slot_i].dev_ctx_gpa;
                write_ep_state(mem, dev_ctx, dci, EP_STATE_HALTED);
                if let Some(&(last_gpa, last_trb)) = td_trbs.last() {
                    let is_ed = last_trb.trb_type() == TRB_EVENT_DATA;
                    let (param, len_field) =
                        if is_ed { (last_trb.param, 0) } else { (last_gpa, total_bytes as u32) };
                    irq |= st.enqueue_event(
                        mem,
                        Trb::transfer_event(param, CC_STALL_ERROR, len_field, slot_id, dci as u8, is_ed),
                    );
                }
                break;
            }
            TransferResult::Complete(in_bytes) => {
                st.slots[slot_i].eps[dci].cursor = cursor;
                let mut pos = 0usize;
                for &(gpa, trb) in &td_trbs {
                    if trb.trb_type() == TRB_EVENT_DATA {
                        let transferred = (if is_in { pos } else { total_bytes }) as u32;
                        let short_pkt = is_in && pos < total_bytes;
                        if trb.ioc() || short_pkt {
                            let cc = if short_pkt { CC_SHORT_PACKET } else { CC_SUCCESS };
                            irq |= st.enqueue_event(
                                mem,
                                Trb::transfer_event(trb.param, cc, transferred, slot_id, dci as u8, true),
                            );
                        }
                        continue;
                    }
                    let len = trb.transfer_len();
                    let rem = if is_in {
                        let n = in_bytes.len().saturating_sub(pos).min(len);
                        if n > 0 && trb.param != 0 {
                            let _ = mem.write_bytes(trb.param, &in_bytes[pos..pos + n]);
                        }
                        pos += n;
                        (len - n) as u32
                    } else {
                        0
                    };
                    if trb.ioc() || (is_in && trb.isp() && rem > 0) {
                        let cc = if is_in && rem > 0 { CC_SHORT_PACKET } else { CC_SUCCESS };
                        irq |= st
                            .enqueue_event(mem, Trb::transfer_event(gpa, cc, rem, slot_id, dci as u8, false));
                    }
                }
            }
        }
    }
    irq
}

#[inline]
fn slot_idx(slot_id: u8) -> Option<usize> {
    if slot_id == 0 || usize::from(slot_id) > MAX_SLOTS { None } else { Some(usize::from(slot_id) - 1) }
}
