// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Bounded TCPv4/TCPv6 GSO/TSO validation and segmentation for Service 5 (`KOSM_BUS_SVC_NET`).

use crate::net::ring::TxFrameMeta;
use guesthouse_kosm_bus_proto::{KOSM_NET_DESC_F_GSO_TCPV4, KOSM_NET_DESC_F_GSO_TCPV6};

/// Minimum allowed TCP GSO/TSO MSS (RFC 879 standard floor; rejects small-MSS amplification).
pub(crate) const MIN_GSO_MSS: usize = 536;

/// Maximum TCP segments permitted from a single GSO/TSO super-frame.
pub(crate) const MAX_GSO_SEGMENTS: usize = 64;

/// Maximum total frames/segments emitted in a single `drain_guest_tx_batch()` turn.
pub(crate) const MAX_BATCH_SEGMENTS: usize = 256;

/// Reason a GSO/TSO descriptor was dropped before segmentation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum GsoError {
    /// `gso_size == 0` or `gso_size < MIN_GSO_MSS` while a GSO flag is set.
    SmallMss,
    /// Super-frame would expand into more than `MAX_GSO_SEGMENTS` segments.
    TooManySegments,
    /// Descriptor carries conflicting GSO flags or invalid IP/TCP header framing.
    MalformedFrame,
}

impl TxFrameMeta {
    pub(super) fn small_mss(self) -> bool {
        self.flags & (KOSM_NET_DESC_F_GSO_TCPV4 | KOSM_NET_DESC_F_GSO_TCPV6) != 0
            && usize::from(self.gso_size) < MIN_GSO_MSS
    }
}

/// Validates a GSO/TSO descriptor and computes the exact number of Ethernet segments it
/// will produce, without performing any allocations.
pub(crate) fn validate_gso_segment_count(frame: &[u8], meta: TxFrameMeta) -> Result<usize, GsoError> {
    let is_v4 = (meta.flags & KOSM_NET_DESC_F_GSO_TCPV4) != 0;
    let is_v6 = (meta.flags & KOSM_NET_DESC_F_GSO_TCPV6) != 0;
    if !is_v4 && !is_v6 {
        return Ok(1);
    }
    if is_v4 && is_v6 {
        return Err(GsoError::MalformedFrame);
    }
    if meta.small_mss() {
        return Err(GsoError::SmallMss);
    }
    if frame.len() < 14 {
        return Err(GsoError::MalformedFrame);
    }

    let hdr_len = if is_v4 {
        if frame.len() < 14 + 20 + 20 || u16::from_be_bytes([frame[12], frame[13]]) != 0x0800 {
            return Err(GsoError::MalformedFrame);
        }
        let ihl = usize::from(frame[14] & 0x0f) * 4;
        if ihl < 20 || frame.len() < 14 + ihl + 20 || frame[23] != 6 {
            return Err(GsoError::MalformedFrame);
        }
        let tcp_off = 14 + ihl;
        let tcp_hdr_len = usize::from(frame[tcp_off + 12] >> 4) * 4;
        if tcp_hdr_len < 20 || tcp_off + tcp_hdr_len > frame.len() {
            return Err(GsoError::MalformedFrame);
        }
        tcp_off + tcp_hdr_len
    } else {
        if frame.len() < 14 + 40 + 20 || u16::from_be_bytes([frame[12], frame[13]]) != 0x86dd {
            return Err(GsoError::MalformedFrame);
        }
        if frame[20] != 6 {
            return Err(GsoError::MalformedFrame);
        }
        let tcp_off = 14 + 40;
        let tcp_hdr_len = usize::from(frame[tcp_off + 12] >> 4) * 4;
        if tcp_hdr_len < 20 || tcp_off + tcp_hdr_len > frame.len() {
            return Err(GsoError::MalformedFrame);
        }
        tcp_off + tcp_hdr_len
    };

    let mss = usize::from(meta.gso_size);
    let payload_len = frame.len() - hdr_len;
    if payload_len <= mss {
        return Ok(1);
    }
    let segments = payload_len.div_ceil(mss);
    if segments > MAX_GSO_SEGMENTS {
        return Err(GsoError::TooManySegments);
    }
    Ok(segments)
}

/// Splits a Linux GSO/TSO TCPv4 or TCPv6 super-frame into MSS-sized Ethernet frames,
/// invoking `emit(segment)` for each segment.
///
/// Enforces `gso_size >= MIN_GSO_MSS` and `<= MAX_GSO_SEGMENTS` segments per super-frame.
/// Violating GSO descriptors return `Err(GsoError)` with zero segments emitted.
///
/// If the descriptor does not carry GSO flags or the TCP payload already fits in a single
/// segment (`<= gso_size`), `emit(frame)` is called directly with zero copying.
///
/// Because `smoltcp` runs with `tcp: Checksum::None` and `ipv4: Checksum::Tx`, segmenting
/// does not need software payload checksumming.
pub(crate) fn segment_gso_frame<F>(
    frame: &[u8],
    meta: TxFrameMeta,
    seg_buf: &mut Vec<u8>,
    mut emit: F,
) -> Result<usize, GsoError>
where
    F: FnMut(&[u8]),
{
    let is_v4 = (meta.flags & KOSM_NET_DESC_F_GSO_TCPV4) != 0;
    let is_v6 = (meta.flags & KOSM_NET_DESC_F_GSO_TCPV6) != 0;

    if !is_v4 && !is_v6 {
        emit(frame);
        return Ok(1);
    }

    let expected_segments = validate_gso_segment_count(frame, meta)?;
    let mss = usize::from(meta.gso_size);

    if is_v4 {
        let ihl = usize::from(frame[14] & 0x0f) * 4;
        let tcp_off = 14 + ihl;
        let tcp_hdr_len = usize::from(frame[tcp_off + 12] >> 4) * 4;
        let hdr_len = tcp_off + tcp_hdr_len;
        let payload = &frame[hdr_len..];

        if payload.len() <= mss {
            // Ensure IPv4 total_len reflects actual frame size (Linux TSO may leave it 0).
            if let Ok(ip_total) = u16::try_from(frame.len() - 14) {
                if u16::from_be_bytes([frame[16], frame[17]]) == ip_total {
                    emit(frame);
                    return Ok(1);
                }
                seg_buf.clear();
                seg_buf.extend_from_slice(frame);
                seg_buf[16..18].copy_from_slice(&ip_total.to_be_bytes());
                emit(seg_buf.as_slice());
            } else {
                emit(frame);
            }
            return Ok(1);
        }

        let base_ip_id = u16::from_be_bytes([frame[18], frame[19]]);
        let base_seq = u32::from_be_bytes([
            frame[tcp_off + 4],
            frame[tcp_off + 5],
            frame[tcp_off + 6],
            frame[tcp_off + 7],
        ]);
        let orig_flags = frame[tcp_off + 13];

        let mut offset = 0usize;
        let mut seg_idx = 0u16;
        while offset < payload.len() {
            let chunk = (payload.len() - offset).min(mss);
            let is_last = offset + chunk == payload.len();
            let ip_total = (ihl + tcp_hdr_len + chunk) as u16;

            seg_buf.clear();
            seg_buf.reserve(hdr_len + chunk);
            seg_buf.extend_from_slice(&frame[..hdr_len]);
            seg_buf.extend_from_slice(&payload[offset..offset + chunk]);

            seg_buf[16..18].copy_from_slice(&ip_total.to_be_bytes());
            seg_buf[18..20].copy_from_slice(&base_ip_id.wrapping_add(seg_idx).to_be_bytes());
            let seq = base_seq.wrapping_add(offset as u32);
            seg_buf[tcp_off + 4..tcp_off + 8].copy_from_slice(&seq.to_be_bytes());

            let mut seg_flags = orig_flags;
            if !is_last {
                // Clear FIN (0x01) and PSH (0x08) on intermediate segments.
                seg_flags &= !(0x01 | 0x08);
            }
            if seg_idx > 0 {
                // Clear CWR (0x80) on subsequent segments.
                seg_flags &= !0x80;
            }
            seg_buf[tcp_off + 13] = seg_flags;

            emit(seg_buf.as_slice());
            offset += chunk;
            seg_idx = seg_idx.wrapping_add(1);
        }
        return Ok(expected_segments);
    }

    // IPv6 TCP GSO/TSO
    let tcp_off = 14 + 40;
    let tcp_hdr_len = usize::from(frame[tcp_off + 12] >> 4) * 4;
    let hdr_len = tcp_off + tcp_hdr_len;
    let payload = &frame[hdr_len..];

    if payload.len() <= mss {
        if let Ok(ip6_plen) = u16::try_from(frame.len() - 54) {
            if u16::from_be_bytes([frame[18], frame[19]]) == ip6_plen {
                emit(frame);
                return Ok(1);
            }
            seg_buf.clear();
            seg_buf.extend_from_slice(frame);
            seg_buf[18..20].copy_from_slice(&ip6_plen.to_be_bytes());
            emit(seg_buf.as_slice());
        } else {
            emit(frame);
        }
        return Ok(1);
    }

    let base_seq =
        u32::from_be_bytes([frame[tcp_off + 4], frame[tcp_off + 5], frame[tcp_off + 6], frame[tcp_off + 7]]);
    let orig_flags = frame[tcp_off + 13];

    let mut offset = 0usize;
    let mut seg_idx = 0u16;
    while offset < payload.len() {
        let chunk = (payload.len() - offset).min(mss);
        let is_last = offset + chunk == payload.len();
        let ip6_plen = (tcp_hdr_len + chunk) as u16;

        seg_buf.clear();
        seg_buf.reserve(hdr_len + chunk);
        seg_buf.extend_from_slice(&frame[..hdr_len]);
        seg_buf.extend_from_slice(&payload[offset..offset + chunk]);

        seg_buf[18..20].copy_from_slice(&ip6_plen.to_be_bytes());
        let seq = base_seq.wrapping_add(offset as u32);
        seg_buf[tcp_off + 4..tcp_off + 8].copy_from_slice(&seq.to_be_bytes());

        let mut seg_flags = orig_flags;
        if !is_last {
            seg_flags &= !(0x01 | 0x08);
        }
        if seg_idx > 0 {
            seg_flags &= !0x80;
        }
        seg_buf[tcp_off + 13] = seg_flags;

        emit(seg_buf.as_slice());
        offset += chunk;
        seg_idx = seg_idx.wrapping_add(1);
    }
    Ok(expected_segments)
}
