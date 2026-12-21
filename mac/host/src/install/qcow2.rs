// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.0
//! Hardened pure-Rust qcow2 (v2 & v3) to sparse raw disk image converter.
//!
//! Strictly rejects backing files, external data files, encryption, corrupt images, unknown
//! incompatible features, zstd compression, and any out-of-bounds or overflowing table offsets.
//! Unallocated, zero-flagged, and all-zero clusters are skipped so APFS keeps sparse holes.

use super::inflate::inflate_raw;
use std::fs::{self, File, OpenOptions};
use std::io;
use std::os::unix::fs::FileExt;
use std::path::Path;

const QCOW2_MAGIC: [u8; 4] = *b"QFI\xfb";
const MIN_CLUSTER_BITS: u32 = 9;
const MAX_CLUSTER_BITS: u32 = 21;
const MIN_EXTENDED_L2_CLUSTER_BITS: u32 = 14;
/// Default upper bound on virtual disk size (2 TiB) to guard arithmetic and disk bounds.
pub const DEFAULT_MAX_VIRTUAL_BYTES: u64 = 2 * 1024 * 1024 * 1024 * 1024;
/// Minimum cap on cumulative non-zero written bytes (64 GiB) when scaling by source image size.
const MIN_EXPANSION_CAP_BYTES: u64 = 64 * 1024 * 1024 * 1024;
/// Maximum default expansion factor from source qcow2 size to written raw bytes.
const MAX_EXPANSION_RATIO: u64 = 64;
/// Free-space headroom left untouched on the destination volume (256 MiB).
const VOLUME_HEADROOM_BYTES: u64 = 256 * 1024 * 1024;
/// Number of L1 entries read per chunk (32 KiB on stack/heap, constant memory).
const L1_CHUNK_ENTRIES: usize = 4096;

/// Hard output limits bounding virtual disk size and cumulative non-zero written bytes during
/// qcow2-to-raw conversion.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Qcow2Limits {
    pub max_virtual_bytes: u64,
    pub max_written_bytes: u64,
}

impl Default for Qcow2Limits {
    fn default() -> Self {
        Self { max_virtual_bytes: DEFAULT_MAX_VIRTUAL_BYTES, max_written_bytes: DEFAULT_MAX_VIRTUAL_BYTES }
    }
}

fn default_max_written_bytes(src_len: u64, virtual_size: u64, available_volume_bytes: Option<u64>) -> u64 {
    let expansion_cap = src_len.saturating_mul(MAX_EXPANSION_RATIO).max(MIN_EXPANSION_CAP_BYTES);
    let mut budget = virtual_size.min(expansion_cap);
    if let Some(avail) = available_volume_bytes {
        budget = budget.min(avail.saturating_sub(VOLUME_HEADROOM_BYTES));
    }
    budget
}

const INCOMPAT_DIRTY: u64 = 1 << 0;
const INCOMPAT_CORRUPT: u64 = 1 << 1;
const INCOMPAT_DATA_FILE: u64 = 1 << 2;
const INCOMPAT_COMPRESSION_TYPE: u64 = 1 << 3;
const INCOMPAT_EXTENDED_L2: u64 = 1 << 4;
const INCOMPAT_KNOWN_MASK: u64 =
    INCOMPAT_DIRTY | INCOMPAT_CORRUPT | INCOMPAT_DATA_FILE | INCOMPAT_COMPRESSION_TYPE | INCOMPAT_EXTENDED_L2;

const L1_OFFSET_MASK: u64 = 0x00ff_ffff_ffff_fe00;
const L1_COPIED_FLAG: u64 = 1 << 63;
const L1_RESERVED_MASK: u64 = !(L1_OFFSET_MASK | L1_COPIED_FLAG);

const L2_COMPRESSED_FLAG: u64 = 1 << 62;
const L2_COPIED_FLAG: u64 = 1 << 63;
const L2_ZERO_FLAG: u64 = 1 << 0;
const L2_OFFSET_MASK: u64 = 0x00ff_ffff_ffff_fe00;

const COMPRESSION_ZLIB: u8 = 0;
const COMPRESSION_ZSTD: u8 = 1;

/// Validated qcow2 v2/v3 header fields needed for read-only raw extraction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Qcow2Header {
    pub version: u32,
    pub cluster_bits: u32,
    pub cluster_size: u64,
    pub virtual_size: u64,
    pub l1_size: u32,
    pub l1_table_offset: u64,
    pub extended_l2: bool,
}

fn read_u32_be(buf: &[u8], off: usize) -> Option<u32> {
    let bytes: [u8; 4] = buf.get(off..off + 4)?.try_into().ok()?;
    Some(u32::from_be_bytes(bytes))
}

fn read_u64_be(buf: &[u8], off: usize) -> Option<u64> {
    let bytes: [u8; 8] = buf.get(off..off + 8)?.try_into().ok()?;
    Some(u64::from_be_bytes(bytes))
}

/// Parses and strictly validates a qcow2 v2/v3 header against `file_len` and `max_virtual_bytes`.
pub(crate) fn parse_header_with_limit(
    source: &Path,
    header: &[u8],
    file_len: u64,
    max_virtual_bytes: u64,
) -> Result<Qcow2Header, String> {
    if header.len() < 20 {
        return Err(format!("{} is too short for a disk image.", source.display()));
    }
    if header[..4] != QCOW2_MAGIC {
        return Err(format!("{} is not a qcow2 disk image.", source.display()));
    }
    let version =
        read_u32_be(header, 4).ok_or_else(|| format!("{} has a truncated header.", source.display()))?;
    if version != 2 && version != 3 {
        return Err(format!("{} uses unsupported qcow2 version {version}.", source.display()));
    }
    if let Some(what) = super::names_another_file(header) {
        return Err(format!(
            "{} names {what}. Guesthouse opens only images that are whole in one file.",
            source.display()
        ));
    }

    let min_header_len = if version == 2 { 72 } else { 104 };
    if header.len() < min_header_len {
        return Err(format!("{} has a truncated qcow2 v{version} header.", source.display()));
    }

    let cluster_bits = read_u32_be(header, 20).ok_or("Missing cluster_bits.")?;
    if !(MIN_CLUSTER_BITS..=MAX_CLUSTER_BITS).contains(&cluster_bits) {
        return Err(format!("{} has unsupported cluster_bits {cluster_bits}.", source.display()));
    }
    let cluster_size = 1u64 << cluster_bits;

    let virtual_size = read_u64_be(header, 24).ok_or("Missing virtual size.")?;
    if virtual_size > max_virtual_bytes {
        return Err(format!(
            "{} declares an oversized virtual disk ({virtual_size} bytes > limit {max_virtual_bytes} bytes).",
            source.display()
        ));
    }

    let crypt_method = read_u32_be(header, 32).ok_or("Missing crypt_method.")?;
    if crypt_method != 0 {
        return Err(format!("{} is encrypted; encrypted qcow2 images are not supported.", source.display()));
    }

    let l1_size = read_u32_be(header, 36).ok_or("Missing l1_size.")?;
    let l1_table_offset = read_u64_be(header, 40).ok_or("Missing l1_table_offset.")?;
    if l1_size > 0 {
        let l1_bytes = u64::from(l1_size)
            .checked_mul(8)
            .ok_or_else(|| format!("{} has an overflowing L1 table size.", source.display()))?;
        if l1_table_offset < cluster_size || !l1_table_offset.is_multiple_of(cluster_size) {
            return Err(format!("{} has an unaligned or invalid L1 table offset.", source.display()));
        }
        let l1_end = l1_table_offset
            .checked_add(l1_bytes)
            .ok_or_else(|| format!("{} has an overflowing L1 table offset.", source.display()))?;
        if l1_end > file_len {
            return Err(format!("{} L1 table extends past the end of the image.", source.display()));
        }
    }

    let mut extended_l2 = false;
    if version == 3 {
        let incompat = read_u64_be(header, 72).ok_or("Missing incompatible_features.")?;
        if (incompat & INCOMPAT_CORRUPT) != 0 {
            return Err(format!("{} is marked corrupt in its qcow2 header.", source.display()));
        }
        if (incompat & INCOMPAT_DATA_FILE) != 0 {
            return Err(format!(
                "{} names an external data file. Guesthouse opens only images that are whole in one file.",
                source.display()
            ));
        }
        if (incompat & !INCOMPAT_KNOWN_MASK) != 0 {
            return Err(format!(
                "{} requires unsupported qcow2 incompatible features (0x{incompat:x}).",
                source.display()
            ));
        }

        let refcount_order = read_u32_be(header, 96).ok_or("Missing refcount_order.")?;
        if refcount_order > 6 {
            return Err(format!("{} has an invalid refcount_order ({refcount_order}).", source.display()));
        }

        let header_length = read_u32_be(header, 100).ok_or("Missing header_length.")?;
        if header_length < 104
            || u64::from(header_length) > cluster_size
            || u64::from(header_length) > file_len
        {
            return Err(format!(
                "{} has an invalid qcow2 v3 header_length ({header_length}).",
                source.display()
            ));
        }

        let has_comp_type_bit = (incompat & INCOMPAT_COMPRESSION_TYPE) != 0;
        if has_comp_type_bit {
            if header_length < 105 {
                return Err(format!(
                    "{} sets the compression-type feature bit but header_length is {header_length}.",
                    source.display()
                ));
            }
            let comp_type = *header.get(104).ok_or_else(|| {
                format!("{} is truncated before the qcow2 compression_type field.", source.display())
            })?;
            validate_compression_type(source, comp_type)?;
        } else if header_length >= 105
            && let Some(&comp_type) = header.get(104)
            && comp_type != COMPRESSION_ZLIB
        {
            return Err(format!(
                "{} sets compression_type={comp_type} without the compression-type feature bit.",
                source.display()
            ));
        }

        if (incompat & INCOMPAT_EXTENDED_L2) != 0 {
            if cluster_bits < MIN_EXTENDED_L2_CLUSTER_BITS {
                return Err(format!(
                    "{} enables extended L2 entries with cluster_bits={cluster_bits} (< {MIN_EXTENDED_L2_CLUSTER_BITS}).",
                    source.display()
                ));
            }
            extended_l2 = true;
        }
    }

    Ok(Qcow2Header {
        version,
        cluster_bits,
        cluster_size,
        virtual_size,
        l1_size,
        l1_table_offset,
        extended_l2,
    })
}

fn validate_compression_type(source: &Path, comp_type: u8) -> Result<(), String> {
    match comp_type {
        COMPRESSION_ZLIB => Ok(()),
        COMPRESSION_ZSTD => {
            Err(format!("{} uses zstd-compressed qcow2 clusters, which are not supported.", source.display()))
        }
        other => Err(format!("{} uses unsupported qcow2 compression type {other}.", source.display())),
    }
}

/// Converts a self-contained qcow2 v2/v3 image at `source` into a sparse raw disk image at
/// `target` using the default 2 TiB virtual size cap and volume/expansion-capped write budget.
/// Fails without overwriting if `target` already exists, and removes any partial `target` file on
/// error.
pub fn convert_qcow2_to_raw(source: &Path, target: &Path) -> Result<(), String> {
    let src_len = fs::metadata(source).map(|m| m.len()).unwrap_or(0);
    let volume_dir = target.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or_else(|| Path::new("."));
    let avail = crate::install::fetch::free_bytes(volume_dir);
    let max_written_bytes = default_max_written_bytes(src_len, DEFAULT_MAX_VIRTUAL_BYTES, avail);
    convert_qcow2_to_raw_with_limits(
        source,
        target,
        Qcow2Limits { max_virtual_bytes: DEFAULT_MAX_VIRTUAL_BYTES, max_written_bytes },
    )
}

/// Converts a self-contained qcow2 v2/v3 image at `source` into a sparse raw disk image at
/// `target`, enforcing `limits.max_virtual_bytes` and aborting cleanly (removing any partial
/// `target`) if cumulative non-zero written bytes exceed `limits.max_written_bytes`.
pub fn convert_qcow2_to_raw_with_limits(
    source: &Path,
    target: &Path,
    limits: Qcow2Limits,
) -> Result<(), String> {
    if target.exists() {
        return Err(format!("{} is there already.", target.display()));
    }

    let src = File::open(source).map_err(|e| format!("Cannot read {}: {e}", source.display()))?;
    let file_len = src.metadata().map_err(|e| format!("Cannot inspect {}: {e}", source.display()))?.len();

    let hdr_read_len = usize::try_from(file_len.min(112)).unwrap_or(112);
    let mut header_bytes = vec![0u8; hdr_read_len];
    if hdr_read_len > 0 {
        src.read_exact_at(&mut header_bytes, 0)
            .map_err(|e| format!("Cannot read {}: {e}", source.display()))?;
    }
    let hdr = parse_header_with_limit(source, &header_bytes, file_len, limits.max_virtual_bytes)?;

    let dst = OpenOptions::new().write(true).create_new(true).open(target).map_err(|e| {
        if e.kind() == io::ErrorKind::AlreadyExists {
            format!("{} is there already.", target.display())
        } else {
            format!("Cannot make {}: {e}", target.display())
        }
    })?;

    let effective_write_limit = limits.max_written_bytes.min(hdr.virtual_size);
    let result = extract_clusters(&src, file_len, &hdr, &dst, effective_write_limit);
    if result.is_err() {
        drop(dst);
        let _ = fs::remove_file(target);
    }
    result
}

fn extract_clusters(
    src: &File,
    file_len: u64,
    hdr: &Qcow2Header,
    dst: &File,
    max_written_bytes: u64,
) -> Result<(), String> {
    dst.set_len(hdr.virtual_size).map_err(|e| format!("Cannot size raw disk image: {e}"))?;
    if hdr.virtual_size == 0 || hdr.l1_size == 0 {
        return Ok(());
    }

    let cluster_size = hdr.cluster_size;
    let cluster_size_usize =
        usize::try_from(cluster_size).map_err(|_| "Cluster size exceeds addressable range.")?;
    let l2_entry_bytes: u64 = if hdr.extended_l2 { 16 } else { 8 };
    let l2_entries = cluster_size / l2_entry_bytes;
    let l2_coverage = l2_entries.checked_mul(cluster_size).ok_or("L2 cluster coverage overflowed.")?;

    let needed_l1 = hdr.virtual_size.div_ceil(l2_coverage);
    let active_l1 = u64::from(hdr.l1_size).min(needed_l1);

    let mut l1_chunk = vec![0u8; L1_CHUNK_ENTRIES * 8];
    let mut l2_buf = vec![0u8; cluster_size_usize];
    let mut cluster_buf = vec![0u8; cluster_size_usize];
    let mut comp_buf: Vec<u8> = Vec::new();
    let mut written_bytes: u64 = 0;

    let mut l1_base: u64 = 0;
    while l1_base < active_l1 {
        let count =
            usize::try_from((active_l1 - l1_base).min(L1_CHUNK_ENTRIES as u64)).unwrap_or(L1_CHUNK_ENTRIES);
        let byte_len = count * 8;
        let l1_off = hdr
            .l1_table_offset
            .checked_add(l1_base.checked_mul(8).ok_or("L1 offset overflow.")?)
            .ok_or("L1 offset overflow.")?;
        src.read_exact_at(&mut l1_chunk[..byte_len], l1_off)
            .map_err(|e| format!("Cannot read qcow2 L1 table: {e}"))?;

        for i in 0..count {
            let l1_idx = l1_base + (i as u64);
            let l1_entry = u64::from_be_bytes(l1_chunk[i * 8..i * 8 + 8].try_into().expect("8 bytes"));
            if (l1_entry & L1_RESERVED_MASK) != 0 {
                return Err(format!("Corrupt qcow2 L1 entry {l1_idx} (reserved bits set: 0x{l1_entry:x})."));
            }
            let l2_off = l1_entry & L1_OFFSET_MASK;
            if l2_off == 0 {
                continue;
            }
            validate_aligned_cluster(l2_off, cluster_size, file_len, "L2 table")?;
            src.read_exact_at(&mut l2_buf, l2_off)
                .map_err(|e| format!("Cannot read qcow2 L2 table at 0x{l2_off:x}: {e}"))?;

            process_l2_table(
                src,
                file_len,
                hdr,
                dst,
                l1_idx,
                l2_entries,
                &l2_buf,
                &mut cluster_buf,
                &mut comp_buf,
                &mut written_bytes,
                max_written_bytes,
            )?;
        }

        l1_base += count as u64;
    }

    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn process_l2_table(
    src: &File,
    file_len: u64,
    hdr: &Qcow2Header,
    dst: &File,
    l1_idx: u64,
    l2_entries: u64,
    l2_buf: &[u8],
    cluster_buf: &mut [u8],
    comp_buf: &mut Vec<u8>,
    written_bytes: &mut u64,
    max_written_bytes: u64,
) -> Result<(), String> {
    let cluster_size = hdr.cluster_size;
    let stride = if hdr.extended_l2 { 16usize } else { 8usize };

    for l2_idx in 0..l2_entries {
        let cluster_num = l1_idx
            .checked_mul(l2_entries)
            .and_then(|v| v.checked_add(l2_idx))
            .ok_or("Guest cluster index overflow.")?;
        let guest_off = cluster_num.checked_mul(cluster_size).ok_or("Guest byte offset overflow.")?;
        if guest_off >= hdr.virtual_size {
            break;
        }
        let write_len = usize::try_from((hdr.virtual_size - guest_off).min(cluster_size))
            .map_err(|_| "Cluster write length overflow.")?;

        let pos = (l2_idx as usize) * stride;
        let l2_entry = u64::from_be_bytes(l2_buf[pos..pos + 8].try_into().expect("8 bytes"));

        if (l2_entry & L2_COMPRESSED_FLAG) != 0 {
            extract_compressed_cluster(src, file_len, hdr, l2_entry, write_len, cluster_buf, comp_buf)?;
            write_budgeted(dst, &cluster_buf[..write_len], guest_off, written_bytes, max_written_bytes)?;
            continue;
        }

        if hdr.extended_l2 {
            let sub_bitmap = u64::from_be_bytes(l2_buf[pos + 8..pos + 16].try_into().expect("8 bytes"));
            extract_extended_cluster(
                src,
                file_len,
                hdr,
                dst,
                l2_entry,
                sub_bitmap,
                guest_off,
                cluster_buf,
                written_bytes,
                max_written_bytes,
            )?;
            continue;
        }

        let allowed_mask = if hdr.version >= 3 {
            L2_OFFSET_MASK | L2_COPIED_FLAG | L2_ZERO_FLAG
        } else {
            L2_OFFSET_MASK | L2_COPIED_FLAG
        };
        if (l2_entry & !allowed_mask) != 0 {
            return Err(format!("Corrupt qcow2 L2 entry (reserved bits set: 0x{l2_entry:x})."));
        }

        let zero_flag = hdr.version >= 3 && (l2_entry & L2_ZERO_FLAG) != 0;
        let host_off = l2_entry & L2_OFFSET_MASK;
        if zero_flag || host_off == 0 {
            continue;
        }

        validate_aligned_cluster(host_off, cluster_size, file_len, "data cluster")?;
        src.read_exact_at(&mut cluster_buf[..write_len], host_off)
            .map_err(|e| format!("Cannot read qcow2 cluster at 0x{host_off:x}: {e}"))?;
        write_budgeted(dst, &cluster_buf[..write_len], guest_off, written_bytes, max_written_bytes)?;
    }

    Ok(())
}

fn extract_compressed_cluster(
    src: &File,
    file_len: u64,
    hdr: &Qcow2Header,
    l2_entry: u64,
    write_len: usize,
    cluster_buf: &mut [u8],
    comp_buf: &mut Vec<u8>,
) -> Result<(), String> {
    let csize_bits = hdr.cluster_bits - 8;
    let csize_shift = 62 - csize_bits;
    let coffset_mask = (1u64 << csize_shift) - 1;
    let csize_mask = (1u64 << csize_bits) - 1;

    let coffset = l2_entry & coffset_mask;
    let nb_csectors = ((l2_entry >> csize_shift) & csize_mask) + 1;
    let csize = nb_csectors
        .checked_mul(512)
        .and_then(|v| v.checked_sub(coffset & 511))
        .ok_or("Compressed cluster size overflow.")?;

    if coffset < hdr.cluster_size || coffset >= file_len || csize == 0 {
        return Err(format!("Compressed qcow2 cluster offset 0x{coffset:x} is out of bounds."));
    }

    let avail = usize::try_from(csize.min(file_len - coffset))
        .map_err(|_| "Compressed cluster buffer length overflow.")?;
    comp_buf.resize(avail, 0);
    src.read_exact_at(comp_buf, coffset)
        .map_err(|e| format!("Cannot read compressed qcow2 cluster at 0x{coffset:x}: {e}"))?;

    let produced = inflate_raw(comp_buf, cluster_buf)?;
    if produced < write_len {
        return Err(format!(
            "Compressed qcow2 cluster decompressed to {produced} bytes (expected at least {write_len})."
        ));
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn extract_extended_cluster(
    src: &File,
    file_len: u64,
    hdr: &Qcow2Header,
    dst: &File,
    l2_entry: u64,
    sub_bitmap: u64,
    guest_off: u64,
    cluster_buf: &mut [u8],
    written_bytes: &mut u64,
    max_written_bytes: u64,
) -> Result<(), String> {
    let allowed_mask = L2_OFFSET_MASK | L2_COPIED_FLAG;
    if (l2_entry & !allowed_mask) != 0 {
        return Err(format!("Corrupt extended qcow2 L2 entry (reserved bits set: 0x{l2_entry:x})."));
    }
    let alloc_mask = (sub_bitmap & 0xffff_ffff) as u32;
    let zero_mask = (sub_bitmap >> 32) as u32;
    if (alloc_mask & zero_mask) != 0 {
        return Err("Corrupt extended qcow2 L2 subcluster bitmap (both allocated and zero).".into());
    }
    if alloc_mask == 0 {
        return Ok(());
    }

    let host_off = l2_entry & L2_OFFSET_MASK;
    validate_aligned_cluster(host_off, hdr.cluster_size, file_len, "extended data cluster")?;

    let sub_size = hdr.cluster_size / 32;
    for s in 0..32u64 {
        if (alloc_mask & (1u32 << s)) == 0 {
            continue;
        }
        let sub_guest = guest_off.checked_add(s * sub_size).ok_or("Subcluster guest offset overflow.")?;
        if sub_guest >= hdr.virtual_size {
            break;
        }
        let sub_len = usize::try_from((hdr.virtual_size - sub_guest).min(sub_size))
            .map_err(|_| "Subcluster length overflow.")?;
        let sub_host = host_off.checked_add(s * sub_size).ok_or("Subcluster host offset overflow.")?;
        src.read_exact_at(&mut cluster_buf[..sub_len], sub_host)
            .map_err(|e| format!("Cannot read qcow2 subcluster at 0x{sub_host:x}: {e}"))?;
        write_budgeted(dst, &cluster_buf[..sub_len], sub_guest, written_bytes, max_written_bytes)?;
    }
    Ok(())
}

fn write_budgeted(
    dst: &File,
    buf: &[u8],
    guest_off: u64,
    written_bytes: &mut u64,
    max_written_bytes: u64,
) -> Result<(), String> {
    if is_all_zero(buf) {
        return Ok(());
    }
    let next =
        written_bytes.checked_add(buf.len() as u64).ok_or("qcow2 conversion output size overflowed.")?;
    if next > max_written_bytes {
        return Err(format!(
            "qcow2 image exceeds output write budget ({next} bytes > limit {max_written_bytes} bytes)."
        ));
    }
    dst.write_all_at(buf, guest_off).map_err(|e| format!("Cannot write raw disk at 0x{guest_off:x}: {e}"))?;
    *written_bytes = next;
    Ok(())
}

fn validate_aligned_cluster(offset: u64, cluster_size: u64, file_len: u64, kind: &str) -> Result<(), String> {
    if offset < cluster_size || !offset.is_multiple_of(cluster_size) {
        return Err(format!("qcow2 {kind} offset 0x{offset:x} is invalid or unaligned."));
    }
    let end = offset
        .checked_add(cluster_size)
        .ok_or_else(|| format!("qcow2 {kind} offset 0x{offset:x} overflows."))?;
    if end > file_len {
        return Err(format!("qcow2 {kind} at 0x{offset:x} extends past end of file ({file_len} bytes)."));
    }
    Ok(())
}

#[inline]
fn is_all_zero(buf: &[u8]) -> bool {
    let (chunks, rem) = buf.as_chunks::<8>();
    chunks.iter().all(|c| u64::from_ne_bytes(*c) == 0) && rem.iter().all(|&b| b == 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Builds a minimal qcow2 v3 image whose first `num_clusters` L2 entries all alias a single
    /// data cluster containing `fill_byte`.
    fn make_aliased_qcow2(cluster_bits: u32, num_clusters: usize, fill_byte: u8) -> Vec<u8> {
        let cs = 1usize << cluster_bits;
        let virtual_size = (num_clusters as u64) * (cs as u64);
        // Cluster 0: header, Cluster 1: L1 table, Cluster 2: L2 table, Cluster 3: shared data cluster.
        let mut data = vec![0u8; cs * 4];
        data[0..4].copy_from_slice(&QCOW2_MAGIC);
        data[4..8].copy_from_slice(&3u32.to_be_bytes());
        data[20..24].copy_from_slice(&cluster_bits.to_be_bytes());
        data[24..32].copy_from_slice(&virtual_size.to_be_bytes());
        data[36..40].copy_from_slice(&1u32.to_be_bytes()); // l1_size = 1
        let l1_off = cs as u64;
        let l2_off = (cs * 2) as u64;
        let data_off = (cs * 3) as u64;
        data[40..48].copy_from_slice(&l1_off.to_be_bytes());
        data[96..100].copy_from_slice(&4u32.to_be_bytes()); // refcount_order = 4
        data[100..104].copy_from_slice(&104u32.to_be_bytes()); // header_length
        data[cs..cs + 8].copy_from_slice(&(L1_COPIED_FLAG | l2_off).to_be_bytes());
        for i in 0..num_clusters {
            let pos = (l2_off as usize) + i * 8;
            data[pos..pos + 8].copy_from_slice(&(L2_COPIED_FLAG | data_off).to_be_bytes());
        }
        data[data_off as usize..(data_off as usize) + cs].fill(fill_byte);
        data
    }

    #[test]
    fn aliased_l2_bomb_aborts_cleanly_on_output_budget_and_removes_partial_target() {
        let dir = tempfile::tempdir().unwrap();
        // 16 KiB qcow2 (4 KiB clusters) whose 256 L2 entries all alias 1 non-zero cluster (1 MiB output).
        let bomb = make_aliased_qcow2(12, 256, 0xa5);
        assert_eq!(bomb.len(), 16 * 1024);
        let src = dir.path().join("bomb.qcow2");
        let dst = dir.path().join("bomb.raw");
        fs::write(&src, &bomb).unwrap();

        let limits = Qcow2Limits { max_virtual_bytes: 16 << 20, max_written_bytes: 32 * 1024 };
        let err = convert_qcow2_to_raw_with_limits(&src, &dst, limits).unwrap_err();
        assert!(err.contains("output write budget"), "unexpected error: {err}");
        assert!(!dst.exists(), "partial output file must be removed on budget abort");

        // All-zero aliased clusters stay sparse and consume zero write budget.
        let sparse = make_aliased_qcow2(12, 256, 0x00);
        let sparse_src = dir.path().join("sparse.qcow2");
        let sparse_dst = dir.path().join("sparse.raw");
        fs::write(&sparse_src, &sparse).unwrap();
        convert_qcow2_to_raw_with_limits(
            &sparse_src,
            &sparse_dst,
            Qcow2Limits { max_virtual_bytes: 16 << 20, max_written_bytes: 0 },
        )
        .unwrap();
        assert_eq!(fs::metadata(&sparse_dst).unwrap().len(), 256 * 4096);
    }

    #[test]
    fn default_limits_enforce_2_tib_virtual_cap_and_expansion_and_volume_budgets() {
        let dir = tempfile::tempdir().unwrap();
        let mut oversized = make_aliased_qcow2(12, 1, 0x11);
        let three_tib = 3u64 << 40;
        oversized[24..32].copy_from_slice(&three_tib.to_be_bytes());
        let src = dir.path().join("3tib.qcow2");
        let dst = dir.path().join("3tib.raw");
        fs::write(&src, &oversized).unwrap();
        let err = convert_qcow2_to_raw(&src, &dst).unwrap_err();
        assert!(err.contains("oversized virtual disk"), "expected 2 TiB cap error, got: {err}");
        assert!(!dst.exists());

        // Tiny 1 MiB source with 1 TiB virtual disk and plenty of disk space is capped at 64 GiB.
        assert_eq!(
            default_max_written_bytes(1 << 20, 1u64 << 40, Some(500u64 << 30)),
            MIN_EXPANSION_CAP_BYTES
        );
        // 2 GiB source allows up to 128 GiB expansion when volume has room.
        assert_eq!(default_max_written_bytes(2 << 30, 1u64 << 40, Some(500u64 << 30)), 128u64 << 30);
        // Tight destination volume clamps to available minus 256 MiB headroom.
        assert_eq!(
            default_max_written_bytes(2 << 30, 100u64 << 30, Some(2u64 << 30)),
            (2u64 << 30) - VOLUME_HEADROOM_BYTES
        );
    }
}
