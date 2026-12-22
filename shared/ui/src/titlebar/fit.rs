//! How the title bar fits the window's width: full words while they fit, then closer together, then
//! an icon for the pill at its left, and at last a strip of tabs that scrolls.

/// The space between the bar's three parts.
pub const GAP: f32 = 12.0;
/// A pill's words are this far from its ends.
pub const PILL_PAD: f32 = 13.0;
/// The chevron of the pill that lists the machines, with the space before it.
pub const CHEVRON: f32 = 17.0;
/// The widest and the narrowest a machine's name gets there.
const NAME_MOST: f32 = 180.0;
const NAME_LEAST: f32 = 70.0;

/// How close the tabs stand.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Fit {
    pub tab_pad: f32,
    pub tab_text: f32,
    /// The pill at the left shows words, not an icon.
    pub words: bool,
    /// The widest the machine's name may be there.
    pub name: f32,
    /// The tabs don't all fit, and scroll.
    pub scrolls: bool,
}

/// The widths the bar has to place.
pub struct Parts<'a> {
    pub width: f32,
    /// What stands left of the pill and right of the tabs, whatever the fit.
    pub left: f32,
    pub right: f32,
    /// The pill as an icon.
    pub icon: f32,
    /// The pill's words, and whether they are a machine's name, which can be cut short.
    pub pill: f32,
    pub named: bool,
    /// The tabs' words together, at a text size.
    pub tabs: &'a dyn Fn(f32) -> f32,
    pub tab_count: usize,
}

impl Parts<'_> {
    fn strip(&self, pad: f32, text: f32) -> f32 {
        if self.tab_count == 0 {
            return 0.0;
        }
        6.0 + (self.tabs)(text) + self.tab_count as f32 * 2.0 * pad
    }

    pub fn fit(&self) -> Fit {
        let around = if self.named { PILL_PAD + 11.0 + CHEVRON } else { 2.0 * PILL_PAD };
        for (tab_pad, tab_text) in [(13.0, 13.0), (9.0, 12.5)] {
            let left =
                self.width - self.left - self.right - 2.0 * GAP - self.strip(tab_pad, tab_text) - around;
            let whole = self.pill.min(NAME_MOST);
            // A name is cut a little before the tabs are pulled together.
            let least = if self.named { whole.min(NAME_LEAST) } else { whole };
            if left >= least {
                return Fit { tab_pad, tab_text, words: true, name: left.min(NAME_MOST), scrolls: false };
            }
        }
        let (tab_pad, tab_text) = (8.0, 12.5);
        let used = self.left + self.icon + self.right + 2.0 * GAP + self.strip(tab_pad, tab_text);
        Fit { tab_pad, tab_text, words: false, name: 0.0, scrolls: used > self.width }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// About what the system fonts draw these at.
    fn words(size: f32, labels: &[&str]) -> f32 {
        labels.iter().map(|label| label.len() as f32 * size * 0.53).sum()
    }

    const TABS: [&str; 9] =
        ["Overview", "Hardware", "Display", "Storage", "Network", "Sharing", "Osmose", "Plugins", "Advanced"];

    fn fit(width: f32, left: f32, right: f32, named: bool) -> Fit {
        let tabs = |size: f32| words(size, &TABS);
        Parts {
            width,
            left,
            right,
            icon: 32.0,
            pill: if named { 160.0 } else { 80.0 },
            named,
            tabs: &tabs,
            tab_count: TABS.len(),
        }
        .fit()
    }

    #[test]
    fn a_mac_shows_every_tab_in_the_smallest_window() {
        for named in [false, true] {
            let small = fit(900.0, 92.0, 86.0, named);
            assert!(!small.scrolls, "{small:?}");
            let usual = fit(1160.0, 92.0, 86.0, named);
            assert!(usual.words && !usual.scrolls, "{usual:?}");
        }
        assert_eq!(fit(1300.0, 92.0, 86.0, false).tab_pad, 13.0);
    }

    #[test]
    fn window_buttons_take_the_words_first() {
        let linux = fit(900.0, 14.0, 194.0, false);
        assert!(!linux.words, "{linux:?}");
        assert!(fit(700.0, 14.0, 194.0, false).scrolls);
    }

    #[test]
    fn a_long_name_is_cut_before_the_tabs_close_up() {
        let cut = fit(1040.0, 92.0, 86.0, true);
        assert_eq!(cut.tab_pad, 13.0);
        assert!(cut.name < 160.0 && cut.name >= NAME_LEAST, "{cut:?}");
    }
}
