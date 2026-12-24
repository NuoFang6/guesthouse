// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Datagrams longer than the guest's MTU. The host's sockets send and receive whole ones, so the NAT puts the
//! guest's pieces together and takes apart what is for the guest.

use super::ConnectionInstant;
use crate::net::dhcp_dns::{
    ETH_HLEN, ETH_P_IP, ETH_P_IPV6, IPPROTO_ICMP, IPPROTO_ICMPV6, IPPROTO_UDP, internet_checksum,
};
use std::time::Duration;

const IPV6_HEADER: usize = 40;
const FRAGMENT_HEADER: usize = 8;
pub(super) const IPPROTO_FRAGMENT: u8 = 44;
/// The first bit after the place of an IPv4 piece: there is another one behind it.
const MORE: u16 = 0x2000;

/// How many datagrams a guest may have under way in pieces. With [`LONGEST`] this bounds the memory.
const MOST_WAITING: usize = 8;
const LONGEST: usize = u16::MAX as usize;
/// Enough for the longest one with the smallest MTU a guest would use.
const MOST_PIECES: usize = 128;
/// How long the rest is waited for.
const PATIENCE: Duration = Duration::from_secs(15);

/// Hands `frame` on, in pieces if it is longer than the MTU.
pub(super) fn send_in_pieces(frame: &[u8], mtu: usize, id: &mut u32, mut send: impl FnMut(&[u8])) {
    let ethertype = frame.get(12..ETH_HLEN).map_or(0, |t| u16::from_be_bytes([t[0], t[1]]));
    // What comes before the data of a piece.
    let (header, extra) = match ethertype {
        ETH_P_IP if frame.len() > ETH_HLEN => (ETH_HLEN + usize::from(frame[ETH_HLEN] & 0x0f) * 4, 0),
        ETH_P_IPV6 => (ETH_HLEN + IPV6_HEADER, FRAGMENT_HEADER),
        _ => return send(frame),
    };
    let room = (ETH_HLEN + mtu).saturating_sub(header + extra) & !7;
    if frame.len() <= ETH_HLEN + mtu || frame.len() <= header || room == 0 {
        return send(frame);
    }
    *id = id.wrapping_add(1);
    let count = (frame.len() - header).div_ceil(room);
    for (index, data) in frame[header..].chunks(room).enumerate() {
        let (at, more) = (index * room, index + 1 < count);
        let mut piece = frame[..header].to_vec();
        let ip = &mut piece[ETH_HLEN..];
        if extra == 0 {
            let len = (ip.len() + data.len()) as u16;
            ip[2..4].copy_from_slice(&len.to_be_bytes());
            let place = (at / 8) as u16 | if more { MORE } else { 0 };
            ip[6..8].copy_from_slice(&place.to_be_bytes());
            ip[10..12].fill(0);
            let sum = internet_checksum(ip);
            ip[10..12].copy_from_slice(&sum.to_be_bytes());
        } else {
            ip[4..6].copy_from_slice(&((extra + data.len()) as u16).to_be_bytes());
            let next = std::mem::replace(&mut ip[6], IPPROTO_FRAGMENT);
            piece.extend_from_slice(&[next, 0]);
            piece.extend_from_slice(&(at as u16 | u16::from(more)).to_be_bytes());
            piece.extend_from_slice(&id.to_be_bytes());
        }
        piece.extend_from_slice(data);
        send(&piece);
    }
}

/// One piece of a datagram, as a guest sent it.
struct Piece<'a> {
    /// The addresses, the protocol and the number that all pieces of a datagram share.
    key: ([u8; 32], u8, u32),
    /// Up to the data, without a fragment header.
    header: &'a [u8],
    at: usize,
    more: bool,
    data: &'a [u8],
}

impl<'a> Piece<'a> {
    fn read(frame: &'a [u8]) -> Option<Self> {
        let ip = frame.get(ETH_HLEN..)?;
        let number = |at: usize| Some(u16::from_be_bytes([*ip.get(at)?, *ip.get(at + 1)?]));
        let mut addresses = [0; 32];
        let piece = match u16::from_be_bytes([frame[12], frame[13]]) {
            ETH_P_IP => {
                let header = usize::from(ip.first()? & 0x0f) * 4;
                addresses[..8].copy_from_slice(ip.get(12..20)?);
                let place = number(6)?;
                Self {
                    key: (addresses, ip[9], number(4)?.into()),
                    header: frame.get(..ETH_HLEN + header)?,
                    at: usize::from(place & 0x1fff) * 8,
                    more: place & MORE != 0,
                    data: ip.get(header..number(2)?.into())?,
                }
            }
            ETH_P_IPV6 => {
                addresses.copy_from_slice(ip.get(8..IPV6_HEADER)?);
                let place = number(IPV6_HEADER + 2)?;
                let id = ip.get(IPV6_HEADER + 4..IPV6_HEADER + FRAGMENT_HEADER)?.try_into().ok()?;
                Self {
                    key: (addresses, ip[IPV6_HEADER], u32::from_be_bytes(id)),
                    header: frame.get(..ETH_HLEN + IPV6_HEADER)?,
                    at: usize::from(place & !7),
                    more: place & 1 != 0,
                    data: ip.get(IPV6_HEADER + FRAGMENT_HEADER..IPV6_HEADER + usize::from(number(4)?))?,
                }
            }
            _ => return None,
        };
        // No system cuts TCP into pieces that has the right MTU, and nothing else gets out of here.
        let wanted = matches!(piece.key.1, IPPROTO_UDP | IPPROTO_ICMP | IPPROTO_ICMPV6);
        let fits = !piece.data.is_empty()
            && (!piece.more || piece.data.len().is_multiple_of(8))
            && piece.header.len() - ETH_HLEN + piece.at + piece.data.len() <= LONGEST;
        (wanted && fits).then_some(piece)
    }
}

struct Waiting {
    key: ([u8; 32], u8, u32),
    since: ConnectionInstant,
    /// The first piece's.
    header: Vec<u8>,
    data: Vec<u8>,
    /// Where each piece that has come begins and ends.
    got: Vec<(usize, usize)>,
    /// Known once the last piece has come.
    len: Option<usize>,
}

impl Waiting {
    /// Whether the datagram can still become whole.
    fn add(&mut self, piece: &Piece) -> bool {
        let (start, end) = (piece.at, piece.at + piece.data.len());
        if self.got.contains(&(start, end)) {
            return true;
        }
        if self.got.len() >= MOST_PIECES || self.got.iter().any(|&(from, to)| start < to && from < end) {
            return false;
        }
        if !piece.more && self.len.replace(end).is_some() {
            return false;
        }
        if self.data.len() < end {
            self.data.resize(end, 0);
        }
        if self.len.is_some_and(|len| self.data.len() > len) {
            return false;
        }
        self.data[start..end].copy_from_slice(piece.data);
        self.got.push((start, end));
        if start == 0 {
            self.header = piece.header.to_vec();
        }
        true
    }

    fn is_whole(&self) -> bool {
        // They don't overlap.
        self.len == Some(self.got.iter().map(|(start, end)| end - start).sum())
    }

    fn frame(self) -> Option<Vec<u8>> {
        let mut frame = self.header;
        let ip = frame.get_mut(ETH_HLEN..)?;
        if ip[0] >> 4 == 4 {
            let len = u16::try_from(ip.len() + self.data.len()).ok()?;
            ip[2..4].copy_from_slice(&len.to_be_bytes());
            ip[6..8].fill(0);
            ip[10..12].fill(0);
            let sum = internet_checksum(ip);
            ip[10..12].copy_from_slice(&sum.to_be_bytes());
        } else {
            ip[4..6].copy_from_slice(&u16::try_from(self.data.len()).ok()?.to_be_bytes());
            ip[6] = self.key.1;
        }
        frame.extend_from_slice(&self.data);
        Some(frame)
    }
}

/// The guest's datagrams of which not every piece has come.
#[derive(Default)]
pub(super) struct Fragments(Vec<Waiting>);

impl Fragments {
    /// Takes a piece, and gives the whole datagram's frame if it was the last one missing.
    pub(super) fn take(&mut self, frame: &[u8]) -> Option<Vec<u8>> {
        self.0.retain(|waiting| waiting.since.elapsed() < PATIENCE);
        let piece = Piece::read(frame)?;
        let index = self.0.iter().position(|waiting| waiting.key == piece.key).unwrap_or_else(|| {
            if self.0.len() >= MOST_WAITING {
                // They are in the order in which they began.
                self.0.remove(0);
            }
            self.0.push(Waiting {
                key: piece.key,
                since: ConnectionInstant::now(),
                header: Vec::new(),
                data: Vec::new(),
                got: Vec::new(),
                len: None,
            });
            self.0.len() - 1
        });
        if !self.0[index].add(&piece) {
            self.0.remove(index);
            return None;
        }
        if self.0[index].is_whole() { self.0.remove(index).frame() } else { None }
    }

    pub(super) fn clear(&mut self) {
        self.0.clear();
    }
}

#[cfg(test)]
#[path = "fragments_tests.rs"]
mod tests;
