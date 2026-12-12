//! What the compositor says it would take for one surface, through linux-dmabuf's feedback. A tranche
//! marked for scanout lists the formats it could put straight on the display, which is the only way a
//! frame skips the compositor's own drawing.

use guesthouse_frame_socket::Format;
use rustix::io::pread;
use std::os::fd::OwnedFd;

use super::surface_formats::opaque_twin;

/// Each entry of the format table: the fourcc, four bytes of padding, then the modifier.
const ENTRY_BYTES: usize = 16;

/// One group of formats the compositor would take, in its order of preference.
#[derive(Debug, Clone, Default)]
pub struct Tranche {
    pub scanout: bool,
    pub formats: Vec<(u32, u64)>,
}

/// The feedback as it comes in, a piece at a time, until `done`.
#[derive(Default)]
pub struct Reading {
    table: Vec<(u32, u64)>,
    tranches: Vec<Tranche>,
    current: Tranche,
}

impl Reading {
    pub fn format_table(&mut self, file: &OwnedFd, size: u32) {
        let mut bytes = vec![0; size as usize];
        let mut read = 0;
        while read < bytes.len() {
            match pread(file, &mut bytes[read..], read as u64) {
                Ok(0) | Err(_) => break,
                Ok(count) => read += count,
            }
        }
        let (entries, _) = bytes[..read].as_chunks::<ENTRY_BYTES>();
        self.table = entries
            .iter()
            .map(|entry| {
                let fourcc = u32::from_le_bytes([entry[0], entry[1], entry[2], entry[3]]);
                let modifier = u64::from_le_bytes([
                    entry[8], entry[9], entry[10], entry[11], entry[12], entry[13], entry[14], entry[15],
                ]);
                (fourcc, modifier)
            })
            .collect();
    }

    /// The tranche's formats, as two-byte indices into the table.
    pub fn tranche_formats(&mut self, indices: &[u8]) {
        let (pairs, _) = indices.as_chunks::<2>();
        let found =
            pairs.iter().filter_map(|index| self.table.get(u16::from_le_bytes(*index) as usize).copied());
        self.current.formats.extend(found);
    }

    pub fn tranche_scanout(&mut self, scanout: bool) {
        self.current.scanout = scanout;
    }

    pub fn tranche_done(&mut self) {
        self.tranches.push(std::mem::take(&mut self.current));
    }

    /// The whole feedback, and a fresh start for the next.
    pub fn done(&mut self) -> Vec<Tranche> {
        self.current = Tranche::default();
        std::mem::take(&mut self.tranches)
    }
}

pub fn fourcc_name(fourcc: u32) -> String {
    fourcc.to_le_bytes().iter().map(|byte| char::from(*byte)).collect()
}

/// A line for the log: what could go straight to the screen, and whether `ours` is among it.
pub fn describe(tranches: &[Tranche], ours: Option<(u32, u64)>) -> String {
    let scanout: Vec<&(u32, u64)> =
        tranches.iter().filter(|tranche| tranche.scanout).flat_map(|tranche| &tranche.formats).collect();
    let ours_text = match ours {
        Some((fourcc, modifier)) => {
            let taken = scanout.contains(&&(fourcc, modifier));
            format!("ours {} {modifier:#x} {}", fourcc_name(fourcc), if taken { "is" } else { "is not" })
        }
        None => "ours not known yet".to_owned(),
    };
    let mut names: Vec<String> =
        scanout.iter().map(|(fourcc, modifier)| format!("{} {modifier:#x}", fourcc_name(*fourcc))).collect();
    names.sort();
    names.dedup();
    format!(
        "{} tranches, {} for scanout with {} formats ({ours_text} among them): {}",
        tranches.len(),
        tranches.iter().filter(|tranche| tranche.scanout).count(),
        scanout.len(),
        names.join(", ")
    )
}

/// Whether the compositor lists a frame of this format and layout, as it is or without its alpha, which is
/// how a frame is put on a surface. A compositor that has said nothing yet, or whose table couldn't be read,
/// isn't taken to refuse anything.
pub fn lists(tranches: &[Tranche], fourcc: u32, modifier: u64) -> bool {
    if tranches.iter().all(|tranche| tranche.formats.is_empty()) {
        return true;
    }
    let opaque = opaque_twin(fourcc);
    tranches
        .iter()
        .any(|t| t.formats.contains(&(opaque, modifier)) || t.formats.contains(&(fourcc, modifier)))
}

/// What of the compositor's list to offer the daemon. A compositor on another card than the guest's
/// lists its own card's tiles, which the guest's card can't lay a frame out in, so only rows count.
pub fn offered_to_daemon(tranches: &[Tranche], on_another_card: bool) -> Vec<Format> {
    let mut all = offered_formats(tranches);
    all.retain(|format| !on_another_card || format.modifier == 0);
    all
}

/// Flattens compositor dmabuf feedback tranches into a deduplicated list of offered formats.
pub fn offered_formats(tranches: &[Tranche]) -> Vec<Format> {
    let mut out = Vec::new();
    for tranche in tranches {
        for &(fourcc, modifier) in &tranche.formats {
            let fmt = Format { fourcc, modifier };
            if !out.contains(&fmt) {
                out.push(fmt);
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_compositor_that_lists_only_tiles_doesnt_list_rows() {
        // Hyprland 0.57.2 on an RTX 5090: every format in the card's tiles and with no layout said, none in rows.
        const XR24: u32 = 0x3432_5258;
        const AR24: u32 = 0x3432_5241;
        const TILES: u64 = 0x0300_0000_0060_6014;
        const UNSAID: u64 = 0x00ff_ffff_ffff_ffff;
        let hyprland = [Tranche { scanout: false, formats: vec![(XR24, TILES), (XR24, UNSAID)] }];
        assert!(lists(&hyprland, XR24, TILES));
        assert!(lists(&hyprland, AR24, TILES), "shown without its alpha");
        assert!(!lists(&hyprland, XR24, 0), "rows: asking for these ends the program");
        assert!(lists(&[], XR24, 0), "nothing said yet");
        assert!(lists(&[Tranche::default()], XR24, 0), "a table that couldn't be read");
    }

    #[test]
    fn another_cards_tiles_are_not_offered_to_the_daemon() {
        let tranches = [
            Tranche { scanout: true, formats: vec![(1, 7), (1, 0)] },
            Tranche { scanout: false, formats: vec![(1, 0), (2, 7)] },
        ];
        let row = |fourcc| Format { fourcc, modifier: 0 };
        let tile = |fourcc| Format { fourcc, modifier: 7 };
        assert_eq!(offered_to_daemon(&tranches, false), vec![tile(1), row(1), tile(2)]);
        assert_eq!(offered_to_daemon(&tranches, true), vec![row(1)]);
    }
}
