// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! The questions and settings of NDIS that a driver passes on to the card. Which there are, and the answers that
//! say nothing about this card, follow OpenVMM's `netvsp`, as Windows works with those.

use super::rndis::{INVALID_DATA, NOT_SUPPORTED};
use super::{ETHERNET_HEADER, word};

const SUPPORTED_LIST: u32 = 0x0001_0101;
const HARDWARE_STATUS: u32 = 0x0001_0102;
const MEDIA_SUPPORTED: u32 = 0x0001_0103;
const MEDIA_IN_USE: u32 = 0x0001_0104;
const MAXIMUM_LOOKAHEAD: u32 = 0x0001_0105;
const MAXIMUM_FRAME_SIZE: u32 = 0x0001_0106;
const LINK_SPEED: u32 = 0x0001_0107;
const TRANSMIT_BUFFER_SPACE: u32 = 0x0001_0108;
const RECEIVE_BUFFER_SPACE: u32 = 0x0001_0109;
const TRANSMIT_BLOCK_SIZE: u32 = 0x0001_010a;
const RECEIVE_BLOCK_SIZE: u32 = 0x0001_010b;
const VENDOR_ID: u32 = 0x0001_010c;
const VENDOR_DESCRIPTION: u32 = 0x0001_010d;
const CURRENT_PACKET_FILTER: u32 = 0x0001_010e;
const CURRENT_LOOKAHEAD: u32 = 0x0001_010f;
const DRIVER_VERSION: u32 = 0x0001_0110;
const MAXIMUM_TOTAL_SIZE: u32 = 0x0001_0111;
const PROTOCOL_OPTIONS: u32 = 0x0001_0112;
const MAC_OPTIONS: u32 = 0x0001_0113;
const MEDIA_CONNECT_STATUS: u32 = 0x0001_0114;
const MAXIMUM_SEND_PACKETS: u32 = 0x0001_0115;
const VENDOR_DRIVER_VERSION: u32 = 0x0001_0116;
const NETWORK_LAYER_ADDRESSES: u32 = 0x0001_0118;
const RECEIVE_SCALE_CAPABILITIES: u32 = 0x0001_0203;
const RECEIVE_SCALE_PARAMETERS: u32 = 0x0001_0204;
const MAX_LINK_SPEED: u32 = 0x0001_0206;
const LINK_STATE: u32 = 0x0001_0207;
const LINK_PARAMETERS: u32 = 0x0001_0208;
const RNDIS_CONFIG_PARAMETER: u32 = 0x0001_021b;
const FRIENDLY_NAME: u32 = 0x0002_0216;
const BYTES_RECEIVED: u32 = 0x0002_0219;
const BYTES_SENT: u32 = 0x0002_021a;
const PERMANENT_ADDRESS: u32 = 0x0101_0101;
const CURRENT_ADDRESS: u32 = 0x0101_0102;
const MULTICAST_LIST: u32 = 0x0101_0103;
const MAXIMUM_LIST_SIZE: u32 = 0x0101_0104;
const OFFLOAD_ENCAPSULATION: u32 = 0x0101_010a;
const RECEIVE_ERROR_ALIGNMENT: u32 = 0x0102_0101;
const SEND_ONE_COLLISION: u32 = 0x0102_0102;
const SEND_MORE_COLLISIONS: u32 = 0x0102_0103;
const OFFLOAD_CURRENT_CONFIG: u32 = 0xfc01_020b;
const OFFLOAD_PARAMETERS: u32 = 0xfc01_020c;
const OFFLOAD_HARDWARE_CAPABILITIES: u32 = 0xfc01_020d;

/// OpenVMM's list, with the few that neither answers. Drivers for NDIS 6 get the second part as well, and from
/// 6.30 on the third.
const SUPPORTED: [&[u32]; 3] = [
    &[
        SUPPORTED_LIST,
        HARDWARE_STATUS,
        MEDIA_SUPPORTED,
        MEDIA_IN_USE,
        MAXIMUM_LOOKAHEAD,
        CURRENT_LOOKAHEAD,
        MAXIMUM_FRAME_SIZE,
        MAXIMUM_TOTAL_SIZE,
        TRANSMIT_BLOCK_SIZE,
        RECEIVE_BLOCK_SIZE,
        LINK_SPEED,
        TRANSMIT_BUFFER_SPACE,
        RECEIVE_BUFFER_SPACE,
        VENDOR_ID,
        VENDOR_DESCRIPTION,
        VENDOR_DRIVER_VERSION,
        DRIVER_VERSION,
        CURRENT_PACKET_FILTER,
        PROTOCOL_OPTIONS,
        MAC_OPTIONS,
        MEDIA_CONNECT_STATUS,
        MAXIMUM_SEND_PACKETS,
        NETWORK_LAYER_ADDRESSES,
        FRIENDLY_NAME,
        PERMANENT_ADDRESS,
        CURRENT_ADDRESS,
        MULTICAST_LIST,
        MAXIMUM_LIST_SIZE,
        RECEIVE_ERROR_ALIGNMENT,
        SEND_ONE_COLLISION,
        SEND_MORE_COLLISIONS,
        RNDIS_CONFIG_PARAMETER,
    ],
    &[
        LINK_PARAMETERS,
        LINK_STATE,
        MAX_LINK_SPEED,
        BYTES_RECEIVED,
        BYTES_SENT,
        OFFLOAD_PARAMETERS,
        OFFLOAD_ENCAPSULATION,
        OFFLOAD_HARDWARE_CAPABILITIES,
        OFFLOAD_CURRENT_CONFIG,
    ],
    &[RECEIVE_SCALE_CAPABILITIES, RECEIVE_SCALE_PARAMETERS],
];

/// What a virtual switch says of itself. Nothing is held to it.
const BITS_PER_SECOND: u64 = 10_000_000_000;
/// The driver may look at the data in place, needs no second call for it, and doesn't get back what it sends.
const MAC_OPTIONS_HERE: u32 = 1 | 1 << 2 | 1 << 3;
/// Encapsulation in Ethernet, in NDIS' numbers.
const IEEE_802_3: u32 = 2;

/// What the answers depend on.
#[derive(Clone, Copy, Debug)]
pub(super) struct Facts {
    pub mac: [u8; 6],
    /// With its Ethernet header.
    pub longest_frame: usize,
    pub link: bool,
    pub filter: u32,
    pub ndis: (u32, u32),
    pub joining: Joining,
}

/// Joined segments of TCP, which NDIS calls receive segment coalescing.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Joining {
    /// The driver can take them.
    pub possible: bool,
    /// It has switched them on.
    pub ipv4: bool,
    pub ipv6: bool,
}

impl Joining {
    /// For IPv4 and IPv6.
    pub fn now(self) -> [bool; 2] {
        [self.possible && self.ipv4, self.possible && self.ipv6]
    }
}

/// What a setting changes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Change {
    Nothing,
    Filter(u32),
    /// The driver waits to be told which offloads there are now. It may have switched the joining for IPv4 and
    /// IPv6 on or off.
    Offloads([Option<bool>; 2]),
}

/// An object of NDIS starts with its kind, its revision and its size.
fn object(kind: u8, revision: u8, len: usize) -> Vec<u8> {
    let mut object = vec![0; len];
    object[..4].copy_from_slice(&[kind, revision, len as u8, (len >> 8) as u8]);
    object
}

/// The offloads there are: joined segments for IPv4 and IPv6, and checksums of Ethernet frames, of which nothing is
/// done here. It has the same form for every version of NDIS, as with OpenVMM, as the later ones only add to the
/// end.
pub(super) fn offloads(joined: [bool; 2]) -> Vec<u8> {
    let mut offloads = object(0xa7, 3, 156);
    // To the network and back, for IPv4 and then IPv6. What is done of each follows it.
    for at in [4, 12, 20, 28] {
        offloads[at..at + 4].copy_from_slice(&IEEE_802_3.to_le_bytes());
    }
    offloads[144..146].copy_from_slice(&joined.map(u8::from));
    offloads
}

/// The value of an OID, or the status that says why there is none.
pub(super) fn query(facts: &Facts, oid: u32) -> Result<Vec<u8>, u32> {
    let one = |value: u32| value.to_le_bytes().to_vec();
    let longest = facts.longest_frame as u32;
    Ok(match oid {
        SUPPORTED_LIST => {
            let parts = match facts.ndis {
                (6.., 30..) | (7.., _) => 3,
                (6, _) => 2,
                _ => 1,
            };
            SUPPORTED[..parts].concat().into_iter().flat_map(u32::to_le_bytes).collect()
        }
        // Ready, Ethernet, no list of multicast addresses, and no errors ever.
        HARDWARE_STATUS | MEDIA_SUPPORTED | MEDIA_IN_USE | MAXIMUM_LIST_SIZE => one(0),
        RECEIVE_ERROR_ALIGNMENT | SEND_ONE_COLLISION | SEND_MORE_COLLISIONS => one(0),
        MAXIMUM_LOOKAHEAD | CURRENT_LOOKAHEAD | MAXIMUM_FRAME_SIZE => one(longest - ETHERNET_HEADER as u32),
        MAXIMUM_TOTAL_SIZE | TRANSMIT_BLOCK_SIZE | RECEIVE_BLOCK_SIZE => one(longest),
        LINK_SPEED => one((BITS_PER_SECOND / 100) as u32),
        MAX_LINK_SPEED => [BITS_PER_SECOND; 2].iter().flat_map(|speed| speed.to_le_bytes()).collect(),
        LINK_STATE => {
            let mut state = object(0x80, 1, 40);
            state[4..8].copy_from_slice(&(if facts.link { 1u32 } else { 2 }).to_le_bytes());
            state[16..24].copy_from_slice(&BITS_PER_SECOND.to_le_bytes());
            state[24..32].copy_from_slice(&BITS_PER_SECOND.to_le_bytes());
            state
        }
        MEDIA_CONNECT_STATUS => one(u32::from(!facts.link)),
        TRANSMIT_BUFFER_SPACE | RECEIVE_BUFFER_SPACE => one(256 << 10),
        VENDOR_ID => one(0x155d),
        VENDOR_DESCRIPTION => b"Microsoft Corporation".to_vec(),
        VENDOR_DRIVER_VERSION | DRIVER_VERSION => 0x0100u16.to_le_bytes().to_vec(),
        CURRENT_PACKET_FILTER => one(facts.filter),
        MAC_OPTIONS => one(MAC_OPTIONS_HERE),
        MAXIMUM_SEND_PACKETS => one(u32::MAX),
        FRIENDLY_NAME => {
            let mut name: Vec<u8> = "Network Device".encode_utf16().flat_map(u16::to_le_bytes).collect();
            name.resize(512, 0);
            name
        }
        PERMANENT_ADDRESS | CURRENT_ADDRESS => facts.mac.to_vec(),
        OFFLOAD_HARDWARE_CAPABILITIES => offloads([facts.joining.possible; 2]),
        OFFLOAD_CURRENT_CONFIG => offloads(facts.joining.now()),
        OFFLOAD_ENCAPSULATION => {
            let mut encapsulation = object(0xa8, 1, 28);
            let one_family = [1, IEEE_802_3, ETHERNET_HEADER as u32];
            for (at, field) in one_family.into_iter().chain(one_family).enumerate() {
                encapsulation[4 + 4 * at..][..4].copy_from_slice(&field.to_le_bytes());
            }
            encapsulation
        }
        RECEIVE_SCALE_CAPABILITIES => {
            // One queue. A table of no size confuses DPDK, as OpenVMM has found.
            let mut scale = object(0x88, 2, 18);
            let hash_of_tcp = 1u32 | 1 << 8 | 1 << 9;
            for (at, field) in [hash_of_tcp, 1, 1].into_iter().enumerate() {
                scale[4 + 4 * at..][..4].copy_from_slice(&field.to_le_bytes());
            }
            scale[16..].copy_from_slice(&128u16.to_le_bytes());
            scale
        }
        _ => return Err(NOT_SUPPORTED),
    })
}

/// Takes a setting, or says with a status why not.
pub(super) fn set(oid: u32, value: &[u8]) -> Result<Change, u32> {
    match oid {
        CURRENT_PACKET_FILTER => word(value, 0).map(Change::Filter).ok_or(INVALID_DATA),
        // It's told about every frame as a whole, whatever it asks for.
        CURRENT_LOOKAHEAD => word(value, 0).map(|_| Change::Nothing).ok_or(INVALID_DATA),
        // Of the rest there is nothing to switch on, and off is what all of it is.
        OFFLOAD_PARAMETERS => {
            const OFF: u8 = 1;
            const ON: u8 = 2;
            let switch = |at: usize| match value.get(at) {
                Some(&OFF) => Some(false),
                Some(&ON) => Some(true),
                _ => None,
            };
            // Drivers for an NDIS before 6.30 don't send as much.
            word(value, 0).map(|_| Change::Offloads([switch(22), switch(23)])).ok_or(INVALID_DATA)
        }
        OFFLOAD_ENCAPSULATION | RECEIVE_SCALE_PARAMETERS => {
            word(value, 0).map(|_| Change::Nothing).ok_or(INVALID_DATA)
        }
        NETWORK_LAYER_ADDRESSES => Ok(Change::Nothing),
        RNDIS_CONFIG_PARAMETER => config_parameter(value),
        _ => Err(NOT_SUPPORTED),
    }
}

/// A setting of the driver's by name. The rest of them are about offloads.
fn config_parameter(value: &[u8]) -> Result<Change, u32> {
    let field = |at| word(value, at).map(|field| field as usize).ok_or(INVALID_DATA);
    let (at, len) = (field(0)?, field(4)?);
    let name = at.checked_add(len).and_then(|end| value.get(at..end)).ok_or(INVALID_DATA)?;
    let name: Vec<u16> = name.as_chunks::<2>().0.iter().map(|unit| u16::from_le_bytes(*unit)).collect();
    // The net helper knows the machine by the address it has.
    if String::from_utf16_lossy(&name).trim_end_matches('\0').eq_ignore_ascii_case("NetworkAddress") {
        return Err(NOT_SUPPORTED);
    }
    Ok(Change::Nothing)
}
