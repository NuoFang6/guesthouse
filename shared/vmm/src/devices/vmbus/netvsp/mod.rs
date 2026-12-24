// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Hyper-V's network card on the VMBus, for guests that bring its driver along: Windows does, and Linux with
//! `hv_netvsc`. So a new Windows has a network before anything is installed in it.
//!
//! The guest's driver speaks two protocols, one in the other. NVSP is what the packets on the channel are
//! ([`nvsp`]). It agrees on a version, names the two buffers, and carries RNDIS messages ([`rndis`]), which are
//! the card itself: its start, questions and settings by OID ([`oids`]), and the frames.
//!
//! **What a driver does.** INIT, tried from the newest version down: 6.1, 6, 5, 4, 2 and 1 are all taken. Then its
//! MTU (from version 2 on), its NDIS version, the receive buffer and the send buffer. Then RNDIS' INITIALIZE,
//! queries and sets, of which the packet filter comes last and opens the card. Linux needs the MAC address, the
//! frame size, the link's state and speed, an answer on offloads and success for setting them. Windows asks for
//! more. What it gets is what OpenVMM answers, whose device Windows is known to work with. A driver that goes
//! sends HALT, takes back both buffers and closes the channel, and may open it again.
//!
//! **Buffers.** The receive buffer is the guest's memory and the host's to divide: into places of the same size,
//! each for one frame, one answer or a piece of a longer packet. The host writes there and says so with a
//! transfer page packet, and the place is the guest's until its completion comes. Some places are kept for
//! answers, so that frames can't keep the guest from stopping them. The send buffer has sections of 6 KB that the
//! guest fills. Longer messages are in pages that the packet itself names, with or without a section before them.
//!
//! **One queue, and nothing left to the host.** Subchannels are refused, and the card offers no checksums, no
//! large sends and no VLANs. The net helper computes every checksum itself, so what the guest gets is whole. Of
//! joined segments it's told that their checksums are right, as each has been looked at. More queues and large
//! sends are for when it's too slow without.
//!
//! **Joined segments.** With every second packet it has read a guest signals the host, once for the acknowledgment
//! and the place it gives back, and where the hypervisor hands each signal to this process, that takes longer than
//! the packets do. So segments of TCP that follow each other become one packet ([`join`]) for a driver that has
//! switched that on, which it can since version 6.1. Each has a place of its own, the first with the headers of
//! the whole, and one completion gives all of them back. Nothing waits for more to come: what the net helper has
//! at that moment is what's joined. OpenVMM has only the driver's flag for this. The rest is laid out as Linux'
//! `hv_netvsc` reads it.
//!
//! **Waiting.** A frame that the net helper has no room for keeps its completion back, and nothing more is read
//! from the guest, which slows it down instead of losing frames. A frame that the guest has no place for waits
//! in the same way, and the rest in the helper's ring.
//!
//! **Trust.** All that the guest writes is copied before it's looked at, and every size, offset, count and handle
//! is checked. A guest that breaks the protocol gets nothing more from this card until it opens the channel
//! again. A message of frames that makes no sense is only refused, as OpenVMM does it, and the card goes on. The
//! guest's memory isn't touched after it has closed the channel or taken a buffer back, nor after a reset.
//!
//! [`session`] is all of this for one opening of the channel. [`card`] has the thread and the net helper.

mod card;
mod join;
mod nvsp;
mod oids;
mod rndis;
mod session;
#[cfg(test)]
mod tests;

pub use card::HyperVNetCard;

use super::{VmbusChannelConfig, VmbusGuid};

pub const HV_NETWORK_CLASS_GUID: VmbusGuid =
    VmbusGuid::from_fields(0xf861_5163, 0xdf3e, 0x46c5, [0x91, 0x3f, 0xf2, 0xd2, 0xf9, 0x65, 0xed, 0x0e]);

/// The bytes before a frame's data: two addresses and its type.
const ETHERNET_HEADER: usize = 14;

/// What the guest did against the protocol.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Broken(&'static str);

/// The little-endian word at `at`, if there is a whole one.
fn word(bytes: &[u8], at: usize) -> Option<u32> {
    let bytes = bytes.get(at..at.checked_add(4)?)?;
    Some(u32::from_le_bytes(bytes.try_into().ok()?))
}

/// The card with this MAC address. A guest knows a card by its instance and keeps its settings by that, so it's
/// the same one after a restart, and another one with another address.
fn offer(mac: [u8; 6]) -> VmbusChannelConfig {
    let [a, b, c, d, e, f] = mac;
    VmbusChannelConfig {
        class_id: HV_NETWORK_CLASS_GUID,
        instance_id: VmbusGuid::from_fields(0x7c5a_90d2, 0x41be, 0x4f0e, [0xa6, 0x1d, a, b, c, d, e, f]),
        channel_flags: 0,
        mmio_size_mb: 0,
        user_data: [0; 120],
        subchannel_count: 0,
        monitor_allocated: false,
    }
}
