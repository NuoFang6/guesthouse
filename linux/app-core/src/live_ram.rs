//! Windows preview. The daemon translates guest addresses to offsets in one sealed RAM file.
//! A second anonymous backend would give GPU-PV a different view of the added pages.

use crate::host::GIB;
use guesthouse_daemon::guest_memory::{ram_offset, window_base};
use std::path::Path;

const ALIGN_GIB: u64 = 32;
const PCI_HOLE_GIB: u64 = 2;
// QEMU pc_memory_init relocates high RAM on AMD if the end of the Q35 PCI aperture
// crosses the HyperTransport range. The daemon expects high RAM to stay at 4 GiB.
const HT_START_GIB: u64 = 0xfd_0000_0000 / GIB;
const PCI64_GIB: u64 = 32;
pub(crate) const DEVICE: &str = "hv-balloon,id=ghram,status-report=on";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Layout {
    initial: u32,
    pub(crate) ceiling: u32,
    slots: u64,
    address: u64,
    offset: u64,
}

impl Layout {
    pub(crate) fn new(initial: u32, ceiling: u32) -> Option<Self> {
        Self::for_window(initial, ceiling, window_base())
    }

    fn for_window(initial: u32, ceiling: u32, window: u64) -> Option<Self> {
        if initial == 0 || ceiling < initial {
            return None;
        }
        let base = u64::from(initial) + PCI_HOLE_GIB;
        let aligned = base.next_multiple_of(ALIGN_GIB);
        let address = aligned.checked_mul(GIB)?;
        let offset = ram_offset(address)?;
        if offset < u64::from(initial) * GIB || address > window {
            return None;
        }
        // pc_get_device_memory_range allows one GiB of padding per slot. Ask only for
        // the gap to the aligned hv-balloon range, with one slot even for a zero gap.
        let slots = (aligned - base).max(1);
        let pci_bound = HT_START_GIB - PCI64_GIB - slots - PCI_HOLE_GIB;
        let gpu_bound = u64::from(initial) + (window - address) / GIB;
        let limit = pci_bound.min(gpu_bound).max(u64::from(initial));
        let ceiling = ceiling.min(u32::try_from(limit).ok()?);
        Some(Self { initial, ceiling, slots, address, offset })
    }

    pub(crate) fn file_bytes(self) -> u64 {
        if self.initial == self.ceiling {
            return u64::from(self.initial) * GIB;
        }
        self.offset + u64::from(self.ceiling - self.initial) * GIB
    }

    pub(crate) fn add_device(self, args: &mut Vec<String>, path: &Path) {
        // A guest reset otherwise retakes pages without admission. This preview deliberately
        // turns a reboot into a stop. A fresh start has to pass the normal launch guards.
        args.push("-no-reboot".to_owned());
        if self.initial == self.ceiling {
            args.extend(["-device".to_owned(), DEVICE.to_owned()]);
            return;
        }
        let index = args.iter().position(|word| word == "-m").expect("GPU plan has RAM");
        args[index + 1] = format!("{}G,slots={},maxmem={}G", self.initial, self.slots, self.ceiling);
        args.extend([
            "-global".to_owned(),
            "ICH9-LPC.disable_s4=1".to_owned(),
            "-object".to_owned(),
            format!(
                "memory-backend-file,id=more,size={}G,mem-path={},offset={},share=on,align=2M",
                self.ceiling - self.initial,
                path.display(),
                self.offset
            ),
            "-device".to_owned(),
            format!("{DEVICE},memdev=more,addr={}", self.address),
        ]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn growth_uses_the_same_sealed_file_with_the_gpu_offset_and_stops_on_guest_reset() {
        assert_eq!(Layout::new(8, 16).unwrap().file_bytes(), 38 * GIB);
        assert_eq!(Layout::new(12, 24).unwrap().file_bytes(), 42 * GIB);
        let layout = Layout::new(12, 16).unwrap();
        assert_eq!(layout.file_bytes(), 34 * GIB);
        let mut args = vec!["-m".to_owned(), "12G".to_owned()];
        layout.add_device(&mut args, Path::new("/proc/self/fd/42"));
        assert_eq!(args[1], "12G,slots=18,maxmem=16G");
        assert!(args.iter().any(|a| a == "-no-reboot"));
        assert!(args.iter().any(|a| a.contains("mem-path=/proc/self/fd/42,offset=32212254720,")));
        assert!(args.iter().any(|a| a.contains("memdev=more,addr=34359738368")));
        assert!(Layout::new(16, 12).is_none());
        let capped = Layout::new(16, u32::MAX).unwrap();
        assert!(capped.address + u64::from(capped.ceiling - 16) * GIB <= window_base());
        assert!(Layout::new(u32::MAX, u32::MAX).is_none());
    }

    #[test]
    fn a_tebibyte_host_keeps_high_ram_below_the_q35_relocation_boundary() {
        let layout = Layout::for_window(16, 1024, 1024 * GIB).unwrap();
        let mut args = vec!["-m".to_owned(), "16G".to_owned()];
        layout.add_device(&mut args, Path::new("/proc/self/fd/42"));
        assert_eq!(args[1], "16G,slots=14,maxmem=964G");
        assert!(args.iter().any(|arg| arg.contains("id=more,size=948G,")));
        assert_eq!(Layout::for_window(16, 1024, 256 * GIB).unwrap().ceiling, 240);
        for start in 4..=32 {
            let layout = Layout::for_window(start, 1024, 1024 * GIB).unwrap();
            let end = u64::from(layout.ceiling) + PCI_HOLE_GIB + layout.slots;
            assert!(layout.address / GIB + u64::from(layout.ceiling - start) <= end);
            assert_eq!(end + PCI64_GIB, HT_START_GIB);
            assert!(layout.slots >= 1);
        }
    }

    #[test]
    fn no_extension_needs_neither_a_hole_nor_a_hibernation_change() {
        let layout = Layout::new(8, 8).unwrap();
        let mut args = vec!["-m".to_owned(), "8G".to_owned()];
        layout.add_device(&mut args, Path::new("unused"));
        assert_eq!(layout.file_bytes(), 8 * GIB);
        assert_eq!(args, ["-m", "8G", "-no-reboot", "-device", DEVICE]);
    }
}
