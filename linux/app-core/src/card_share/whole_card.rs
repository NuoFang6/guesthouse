//! The whole card's figures, which count the host's desktop and every guest together. They are only
//! read while a machine runs on the card, so a sleeping card isn't woken each second to be asked.

use crate::usb::sysfs_text;
use guesthouse_backend_intel::xe_query::{self, MemoryRegion};
use guesthouse_sensors::Snapshot;
use std::fs::File;
use std::path::Path;

/// amdgpu's files in the card's PCI folder: how busy the graphics engine and the video engine were
/// over the last moment, and its video memory.
const AMD_BUSY: &str = "gpu_busy_percent";
const AMD_VIDEO_BUSY: &str = "vcn_busy_percent";
const AMD_MEMORY_USED: &str = "mem_info_vram_used";
const AMD_MEMORY_TOTAL: &str = "mem_info_vram_total";
/// xe's cumulative idle residency for the main graphics/compute GT in the card's PCI folder.
const XE_GT0_IDLE_MS: &str = "tile0/gt0/gtidle/idle_residency_ms";

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct WholeCard {
    /// How much of the last moment the card spent busy, as its driver counts it.
    pub load_percent: Option<u32>,
    /// The same for its video engine, which encodes and decodes.
    pub video_percent: Option<u32>,
    pub memory_used_bytes: Option<u64>,
    pub memory_total_bytes: Option<u64>,
}

fn number<T: std::str::FromStr>(file: &Path) -> Option<T> {
    sysfs_text(file).trim().parse().ok()
}

/// An AMD card, from its PCI folder in sysfs. A file an older kernel lacks is a reading it lacks.
pub fn amd(device: &Path) -> WholeCard {
    WholeCard {
        load_percent: number(&device.join(AMD_BUSY)),
        video_percent: number(&device.join(AMD_VIDEO_BUSY)),
        memory_used_bytes: number(&device.join(AMD_MEMORY_USED)),
        memory_total_bytes: number(&device.join(AMD_MEMORY_TOTAL)),
    }
}

/// An NVIDIA card, from the snapshot its daemons publish, which the overlay reads too. The snapshot
/// has no figure for the video engines.
pub fn nvidia(snapshot: Option<&Snapshot>) -> WholeCard {
    let Some(snapshot) = snapshot else { return WholeCard::default() };
    WholeCard {
        load_percent: snapshot.load_percent,
        video_percent: None,
        memory_used_bytes: snapshot.memory_used_bytes,
        memory_total_bytes: snapshot.memory_total_bytes,
    }
}

/// An Intel `xe` card's cumulative idle residency in milliseconds for its main GT.
pub(crate) fn intel_idle_ms(device: &Path) -> Option<u64> {
    number(&device.join(XE_GT0_IDLE_MS))
}

/// Whole-card busy percentage from two `idle_residency_ms` readings `elapsed_ms` apart.
pub(crate) fn intel_busy_percent(before_idle_ms: u64, now_idle_ms: u64, elapsed_ms: u64) -> Option<u32> {
    if elapsed_ms == 0 {
        return None;
    }
    let delta_idle = now_idle_ms.checked_sub(before_idle_ms)?;
    let busy_ms = elapsed_ms.saturating_sub(delta_idle);
    Some(((busy_ms * 100 + elapsed_ms / 2) / elapsed_ms).min(100) as u32)
}

/// Sums VRAM regions from an open Intel `xe` DRM device via `DRM_IOCTL_XE_DEVICE_QUERY`.
/// Callers must verify the card is bound to `xe` first.
pub(crate) fn intel_vram(render_node: &Path) -> Option<(u64, u64)> {
    let file = File::open(render_node).ok()?;
    let answer = xe_query::ask(&file, xe_query::kind::MEMORY_REGIONS).ok()?;
    intel_vram_from_regions(&MemoryRegion::parse_all(&answer))
}

/// Sums `(used, total)` across all `VRAM` memory regions.
pub(crate) fn intel_vram_from_regions(regions: &[MemoryRegion]) -> Option<(u64, u64)> {
    let mut used = 0u64;
    let mut total = 0u64;
    for region in regions {
        if region.class == MemoryRegion::VRAM {
            used = used.saturating_add(region.used);
            total = total.saturating_add(region.total);
        }
    }
    (total > 0).then_some((used, total))
}

/// An Intel `xe` card, from its idle residency delta and VRAM query.
pub(crate) fn intel(
    render_node: Option<&Path>,
    before_idle_ms: Option<u64>,
    now_idle_ms: Option<u64>,
    elapsed_ms: Option<u64>,
) -> WholeCard {
    let load_percent = match (before_idle_ms, now_idle_ms, elapsed_ms) {
        (Some(before), Some(now), Some(elapsed)) => intel_busy_percent(before, now, elapsed),
        _ => None,
    };
    let (memory_used_bytes, memory_total_bytes) =
        render_node.and_then(intel_vram).map_or((None, None), |(used, total)| (Some(used), Some(total)));
    WholeCard { load_percent, video_percent: None, memory_used_bytes, memory_total_bytes }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::Scratch;

    #[test]
    fn an_amd_card_is_read_from_its_files() {
        let scratch = Scratch::new();
        // As amdgpu wrote them for a Radeon 610M with a guest on it.
        scratch.write("card/gpu_busy_percent", "99\n");
        scratch.write("card/vcn_busy_percent", "0\n");
        scratch.write("card/mem_info_vram_used", "292540416\n");
        scratch.write("card/mem_info_vram_total", "2147483648\n");
        let card = amd(&scratch.path("card"));
        assert_eq!(
            card,
            WholeCard {
                load_percent: Some(99),
                video_percent: Some(0),
                memory_used_bytes: Some(292_540_416),
                memory_total_bytes: Some(2 << 30),
            }
        );
    }

    #[test]
    fn a_file_the_kernel_lacks_is_a_reading_it_lacks() {
        let scratch = Scratch::new();
        scratch.write("card/gpu_busy_percent", "12\n");
        let card = amd(&scratch.path("card"));
        assert_eq!(card, WholeCard { load_percent: Some(12), ..WholeCard::default() });
    }

    #[test]
    fn an_nvidia_card_is_the_snapshots_figures() {
        let snapshot =
            Snapshot { load_percent: Some(42), memory_used_bytes: Some(5 << 30), ..Snapshot::default() };
        let card = nvidia(Some(&snapshot));
        assert_eq!(
            (card.load_percent, card.memory_used_bytes, card.memory_total_bytes),
            (Some(42), Some(5 << 30), None)
        );
        assert_eq!(nvidia(None), WholeCard::default());
    }

    #[test]
    fn an_intel_card_computes_busy_percent_from_idle_residency() {
        let scratch = Scratch::new();
        scratch.write("card/tile0/gt0/gtidle/idle_residency_ms", "1000\n");
        let before = intel_idle_ms(&scratch.path("card")).unwrap();
        assert_eq!(before, 1000);
        // 250 ms idle out of 1000 ms elapsed => 75% busy.
        assert_eq!(intel_busy_percent(1000, 1250, 1000), Some(75));
        // Over-counted idle (timer jitter) clamps to 0%, counter reset returns None.
        assert_eq!(intel_busy_percent(1000, 2100, 1000), Some(0));
        assert_eq!(intel_busy_percent(1000, 900, 1000), None);
        assert_eq!(intel_busy_percent(1000, 1000, 0), None);
    }

    #[test]
    fn an_intel_card_sums_only_vram_regions() {
        let regions = [
            MemoryRegion {
                class: MemoryRegion::SYSTEM,
                instance: 0,
                min_page_size: 4096,
                total: 32 << 30,
                used: 1 << 30,
                cpu_visible: 0,
            },
            MemoryRegion {
                class: MemoryRegion::VRAM,
                instance: 0,
                min_page_size: 4096,
                total: 12 << 30,
                used: 3 << 30,
                cpu_visible: 12 << 30,
            },
        ];
        assert_eq!(intel_vram_from_regions(&regions), Some((3 << 30, 12 << 30)));
        assert_eq!(intel_vram_from_regions(&regions[..1]), None);
    }
}
