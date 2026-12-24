// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Whether windows find room on the guest's one desktop. The helper places them (`place.rs` in
//! guest/windows/app), and this is its rule: a window goes to the first free corner beside those
//! before it, from the top and the left.

/// The pixels the helper leaves between two windows.
const GAP: i32 = 2;

pub(super) fn packs_into(sizes: &[(i32, i32)], w: i32, h: i32) -> bool {
    let mut placed: Vec<(i32, i32, i32, i32)> = Vec::new();
    for &(sw, sh) in sizes {
        let mut xs = vec![0];
        let mut ys = vec![0];
        for &(x, y, bw, bh) in &placed {
            xs.push(x + bw + GAP);
            ys.push(y + bh + GAP);
        }
        xs.sort_unstable();
        ys.sort_unstable();
        let free = |x: i32, y: i32| {
            placed.iter().all(|&(px, py, pw, ph)| {
                x >= px + pw + GAP || px >= x + sw + GAP || y >= py + ph + GAP || py >= y + sh + GAP
            })
        };
        let spot = ys
            .iter()
            .filter(|&&y| y + sh <= h)
            .flat_map(|&y| xs.iter().filter(|&&x| x + sw <= w).map(move |&x| (x, y)))
            .find(|&(x, y)| free(x, y));
        let Some((x, y)) = spot else { return false };
        placed.push((x, y, sw, sh));
    }
    true
}

/// A window as the fit sees it. One that `may` give way can be made smaller for the others.
#[derive(Clone, Copy)]
pub(super) struct Window {
    pub w: i32,
    pub h: i32,
    pub may: bool,
}

/// The largest (width, height) those that may give way can keep so that all find room, no narrower
/// than `least`. Their height gives way too where that leaves them larger, but not below `low`.
pub(super) fn largest(windows: &[Window], w: i32, h: i32, least: i32, low: i32) -> Option<(i32, i32)> {
    const STEPS: i32 = 32;
    let givers = || windows.iter().filter(|one| one.may);
    let (most, tallest) = (givers().map(|one| one.w).max()?.min(w), givers().map(|one| one.h).max()?);
    let mut heights = vec![tallest, (h - GAP) / 2];
    // The room below each other window. The guest says how many there are, so not for all of a crowd.
    heights.extend(windows.iter().filter(|one| !one.may).take(6).map(|one| h - GAP - one.h));
    let widest = |tall: i32| {
        (0..=STEPS).map(|step| most - (most - least) * step / STEPS).filter(|&cap| cap >= least).find(
            |&cap| {
                let sizes: Vec<_> = windows
                    .iter()
                    .map(|one| if one.may { (one.w.min(cap), one.h.min(tall)) } else { (one.w, one.h) })
                    .collect();
                packs_into(&sizes, w, h)
            },
        )
    };
    heights
        .into_iter()
        .filter(|&tall| tall == tallest || (low..tallest).contains(&tall))
        .filter_map(|tall| Some((widest(tall)?, tall)))
        .max_by_key(|&(w, h)| i64::from(w) * i64::from(h))
}

#[cfg(test)]
mod tests {
    use super::*;

    // The same cases as the helper's own test. The two have to agree.
    #[test]
    fn app_windows_pack_by_the_helpers_rule() {
        assert!(packs_into(&[(500, 400), (498, 400)], 1000, 400));
        assert!(!packs_into(&[(500, 400), (499, 400)], 1000, 400));
        assert!(packs_into(&[(600, 300), (600, 300)], 600, 602));
        assert!(!packs_into(&[(600, 300), (600, 300)], 600, 601));
        assert!(packs_into(&[], 0, 0));
    }

    #[test]
    fn app_windows_give_way_no_more_than_needed() {
        let may = |w, h| Window { w, h, may: true };
        let stays = |w, h| Window { w, h, may: false };
        let small = stays(1292, 1184);
        assert!(packs_into(&[(1292, 1184); 4], 5120, 2784));
        // Two small windows lie one above the other beside the large one, which keeps the rest.
        let (w, h) = largest(&[may(3900, 2600), small, small], 5120, 2784, 640, 960).unwrap();
        assert!((3700..=3826).contains(&w) && h == 2600, "{w}x{h}");
        // A maximized newcomer takes half the height before it becomes a narrow column.
        let open = [stays(3000, 1500), stays(1300, 1880)];
        let (w, h) = largest(&[open[0], open[1], may(5120, 2664)], 5120, 2784, 640, 960).unwrap();
        assert!(w > 2000 && h == 1282, "{w}x{h}");
        let (w, h) = largest(&[open[0], open[1], may(5120, 2664)], 5120, 2784, 640, 1400).unwrap();
        assert!(w < 820 && h == 2664, "{w}x{h}");
        assert_eq!(largest(&[stays(3900, 2600), stays(1300, 1184)], 5120, 2784, 640, 960), None);
        let above = largest(&[may(3900, 2600), stays(4600, 1184)], 5120, 2784, 640, 960);
        assert_eq!(above, Some((3900, 1598)));
        assert_eq!(largest(&[may(3900, 2600), stays(4600, 2000)], 5120, 2784, 640, 960), None);
    }
}
